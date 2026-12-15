// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Regular-file staging and commit for recursive directory copies.
// Private behavior is covered through public integration tests.

#![allow(clippy::items_after_test_module)]

use std::io::ErrorKind;
#[cfg(windows)]
use std::os::windows::fs::FileTypeExt;
use std::path::Path;

use super::copy_dir_result::CopyDirResult;
use super::destination::destination_metadata_if_exists;
use super::destination::existing_file_destination_should_be_skipped;
use super::destination::remove_destination_directory_if_unchanged;
use super::error::copy_dir_error;
use super::error::copy_dir_error_with_staging;
use super::error::record_copied_file;
use super::error::record_copied_symlink;
use super::error::record_overwritten_entry;
use super::error::record_skipped_file;
use super::error::with_copy_context;
use super::opened_copy_source::OpenedCopySource;
use super::source::is_real_directory;
use super::staged_copy_commit_options::StagedCopyCommitOptions;
use super::staging_io::copy_into_staging;
use super::staging_io::preserve_staged_permissions;
use crate::LocalCopyConflictPolicy;
use crate::LocalCopyDirOptions;
use crate::LocalCopyDirStage;
use crate::LocalCopyDirStats;
use crate::LocalDurabilityRequirement;
use crate::local::CopyBudget;
use crate::local::CopyDestinationAction;
use crate::local::decide_copy_destination;
use crate::local::internal::StagedFile;
use crate::local::internal::file_move::move_file_without_replacing;
use crate::local::internal::file_move::parent_dir_for;
use crate::local::internal::file_move::replace_file;
#[cfg(windows)]
use crate::local::internal::file_move::wide_path;
use crate::local::internal::temp_entry::create_temp_file_in_dir;

/// Prefix used by recursive-copy staging files.
const COPY_FILE_TEMP_PREFIX: &str = ".copy-file-";

/// Suffix used by recursive-copy staging files.
const COPY_FILE_TEMP_SUFFIX: &str = ".tmp";

/// Copies one regular source file into a destination path.
///
/// # Parameters
///
/// * `src` - Source file path.
/// * `dst` - Destination file path.
/// * `options` - Recursive-copy behavior options.
/// * `stats` - Mutable statistics accumulator.
/// * `budget` - Shared resource state for the complete copy.
///
/// # Returns
///
/// Returns success after copying the source file or applying the skip policy.
///
/// # Errors
///
/// Returns a structured error when policy rejects the destination, staging or
/// commit fails, or exact statistics cannot be represented.
pub(crate) fn copy_file_with_options(
    src: &Path,
    dst: &Path,
    options: LocalCopyDirOptions,
    stats: &mut LocalCopyDirStats,
    budget: &mut CopyBudget,
) -> CopyDirResult<()> {
    #[cfg(feature = "test-support")]
    let target_recreated_as_file = crate::local::take_test_support("copy-file-target-recreated-as-file");
    #[cfg(feature = "test-support")]
    if target_recreated_as_file || crate::local::take_test_support("copy-file-target-becomes-directory") {
        std::fs::remove_file(dst)
            .map_err(|source| copy_dir_error(LocalCopyDirStage::PrepareDestination, src, dst, stats, source))?;
        if target_recreated_as_file {
            std::fs::write(dst, b"competing entry")
                .map_err(|source| copy_dir_error(LocalCopyDirStage::PrepareDestination, src, dst, stats, source))?;
        } else {
            std::fs::create_dir(dst)
                .map_err(|source| copy_dir_error(LocalCopyDirStage::PrepareDestination, src, dst, stats, source))?;
        }
    }
    let destination_metadata_result = destination_metadata_if_exists(dst, budget);
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyFileDestinationMetadataInspected,
    );
    let destination_metadata = with_copy_context(
        destination_metadata_result,
        LocalCopyDirStage::PrepareDestination,
        src,
        dst,
        stats,
    )?;
    if let Some(destination_metadata) = destination_metadata.as_ref()
        && !is_real_directory(destination_metadata)
    {
        let source_metadata_result = std::fs::symlink_metadata(src);
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyFileSourceAliasMetadata,
        );
        budget
            .check_deadline()
            .map_err(|source| copy_dir_error(LocalCopyDirStage::PrepareDestination, src, dst, stats, source))?;
        let source_metadata = with_copy_context(
            source_metadata_result,
            LocalCopyDirStage::PrepareDestination,
            src,
            dst,
            stats,
        )?;
        if with_copy_context(
            same_native_entry(&source_metadata, destination_metadata, src, dst, budget),
            LocalCopyDirStage::PrepareDestination,
            src,
            dst,
            stats,
        )? {
            return Err(copy_dir_error(
                LocalCopyDirStage::PrepareDestination,
                src,
                dst,
                stats,
                std::io::Error::new(
                    ErrorKind::InvalidInput,
                    "copy source and destination identify the same entry",
                ),
            ));
        }
    }
    let destination_existed = destination_metadata.is_some();
    #[cfg(feature = "test-support")]
    let destination_was_directory = destination_metadata.as_ref().is_some_and(is_real_directory);
    let destination_directory_requires_removal = match destination_metadata {
        Some(metadata) if is_real_directory(&metadata) => {
            let action = decide_copy_destination(
                false,
                Some(true),
                options.conflict_policy(),
                options.type_conflict_policy(),
            );
            match action {
                Some(CopyDestinationAction::Replace) => true,
                Some(CopyDestinationAction::Skip) => {
                    return with_copy_context(
                        record_skipped_file(stats),
                        LocalCopyDirStage::UpdateStatistics,
                        src,
                        dst,
                        stats,
                    );
                }
                _ => {
                    return Err(copy_dir_error(
                        LocalCopyDirStage::PrepareDestination,
                        src,
                        dst,
                        stats,
                        std::io::Error::new(
                            std::io::ErrorKind::AlreadyExists,
                            format!("destination type conflicts with source file: {}", dst.display(),),
                        ),
                    ));
                }
            }
        }
        Some(_) => {
            if existing_file_destination_should_be_skipped(src, dst, options.conflict_policy(), stats)? {
                return with_copy_context(
                    record_skipped_file(stats),
                    LocalCopyDirStage::UpdateStatistics,
                    src,
                    dst,
                    stats,
                );
            }
            false
        }
        None => false,
    };
    if destination_directory_requires_removal && options.atomicity() == crate::LocalAtomicityRequirement::Required {
        return Err(copy_dir_error(
            LocalCopyDirStage::PrepareDestination,
            src,
            dst,
            stats,
            std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "required atomic replacement is unavailable for a directory destination",
            ),
        )
        .with_local_kind(crate::LocalFileErrorKind::RequirementNotMet));
    }

    let (staged_file, copied, file_durable) = stage_copy_file(src, dst, options, stats, budget)?;
    #[cfg(feature = "test-support")]
    let mut staged_file = staged_file;
    #[cfg(feature = "test-support")]
    if destination_existed && crate::local::take_test_support("copy-file-target-disappears-after-inspection") {
        let removal = if destination_was_directory {
            std::fs::remove_dir(dst)
        } else {
            std::fs::remove_file(dst)
        };
        removal.map_err(|source| {
            copy_dir_error_with_staging(
                LocalCopyDirStage::PrepareDestination,
                src,
                dst,
                stats,
                source,
                &mut staged_file,
            )
        })?;
    }
    if !commit_staged_copy_file(
        src,
        dst,
        StagedCopyCommitOptions {
            conflict: options.conflict_policy(),
            remove_destination_directory: destination_directory_requires_removal,
            symlink_policy: options.symlink_policy(),
        },
        stats,
        staged_file,
        budget,
    )? {
        return with_copy_context(
            record_skipped_file(stats),
            LocalCopyDirStage::UpdateStatistics,
            src,
            dst,
            stats,
        );
    }

    with_copy_context(
        record_copied_file(stats, copied),
        LocalCopyDirStage::UpdateStatistics,
        src,
        dst,
        stats,
    )?;
    if destination_existed {
        with_copy_context(
            record_overwritten_entry(stats),
            LocalCopyDirStage::UpdateStatistics,
            src,
            dst,
            stats,
        )?;
    }
    if options.preserves_permissions() {
        stats.permissions_applied = stats.permissions_applied.saturating_add(1);
    }
    if destination_directory_requires_removal {
        stats.non_atomic_publication = true;
    }
    stats.files_durable &= file_durable;
    Ok(())
}

/// Compares identities for two already inspected filesystem entries.
///
/// # Parameters
///
/// - `left`: Metadata for the first filesystem entry.
/// - `right`: Metadata for the second filesystem entry.
/// - `_left_path`: Path used for the first native identity probe.
/// - `_right_path`: Path used for the second native identity probe.
/// - `budget`: Shared deadline checked after each identity probe.
pub(super) fn same_native_entry(
    _left: &std::fs::Metadata,
    _right: &std::fs::Metadata,
    _left_path: &Path,
    _right_path: &Path,
    budget: &CopyBudget,
) -> std::io::Result<bool> {
    #[cfg(test)]
    crate::tests::native_io_fault_tests::check(
        crate::tests::native_io_fault_tests::NativeIoPoint::HostTreeEntryIdentity,
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let same = _left.dev() == _right.dev() && _left.ino() == _right.ino();
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostTreeEntryIdentityInspected,
        );
        budget.check_deadline()?;
        Ok(same)
    }
    #[cfg(windows)]
    {
        let left_result = windows_entry_identity(_left_path);
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostTreeEntryIdentityInspected,
        );
        budget.check_deadline()?;
        let left_identity = left_result?;
        let right_result = windows_entry_identity(_right_path);
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostTreeEntryIdentityInspected,
        );
        budget.check_deadline()?;
        let right_identity = match right_result {
            Ok(identity) => identity,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        Ok(left_identity == right_identity)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (_left, _right);
        Ok(false)
    }
}

/// Reads a Windows entry's volume serial and file index without following a
/// final reparse point.
///
/// # Parameters
///
/// - `path`: Entry whose native identity is requested.
///
/// # Returns
///
/// The volume serial and 64-bit file index reported for the opened entry.
///
/// # Errors
///
/// Returns an I/O error when the entry cannot be opened or inspected. A
/// destination that disappeared after metadata inspection is treated as a
/// distinct entry so normal race reconciliation can proceed.
#[cfg(windows)]
fn windows_entry_identity(path: &Path) -> std::io::Result<(u64, [u8; 16])> {
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::null;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::CreateFileW;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    use windows_sys::Win32::Storage::FileSystem::FILE_ID_INFO;
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
    use windows_sys::Win32::Storage::FileSystem::FileIdInfo;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandleEx;
    use windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING;

    let wide = wide_path(path)?;
    // SAFETY: `wide` is a live, NUL-terminated path and optional pointers are
    // null. The returned handle is validated before ownership transfers.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: CreateFileW returned a valid uniquely owned handle.
    let file = unsafe { File::from_raw_handle(handle) };
    let mut information = FILE_ID_INFO::default();
    // SAFETY: `file` owns a live handle and `information` is a correctly sized
    // writable output buffer for FileIdInfo.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut information).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok((information.VolumeSerialNumber, information.FileId.Identifier))
}

/// Copies a symbolic-link entry without dereferencing its final target.
///
/// Applies destination conflict policy and counts a copied link as one file
/// with zero bytes. Returns inspection, removal, link-read, publication, or
/// accounting errors. A removed conflicting destination is not restored when
/// a later step fails.
///
/// # Parameters
///
/// * `src` - Source symbolic-link path.
/// * `dst` - Destination path for the new symbolic link.
/// * `options` - Recursive-copy conflict and symlink policies.
/// * `stats` - Mutable statistics accumulator.
/// * `budget` - Shared deadline and resource budget for the copy.
///
/// # Returns
///
/// Returns success after copying or skipping the symbolic-link entry.
///
/// # Errors
///
/// Returns a structured error when inspection, link reading, publication, or
/// accounting fails. A conflicting destination removed before a later error
/// is not restored.
pub(crate) fn copy_symlink_with_options(
    src: &Path,
    dst: &Path,
    options: LocalCopyDirOptions,
    stats: &mut LocalCopyDirStats,
    budget: &CopyBudget,
) -> CopyDirResult<()> {
    budget
        .check_deadline()
        .map_err(|source| copy_dir_error(LocalCopyDirStage::PublishSymlinkUnchanged, src, dst, stats, source))?;
    let destination_metadata_result = destination_metadata_if_exists(dst, budget);
    let destination_metadata = with_copy_context(
        destination_metadata_result,
        LocalCopyDirStage::PrepareDestination,
        src,
        dst,
        stats,
    )?;
    if let Some(destination_metadata) = destination_metadata.as_ref() {
        let source_metadata_result = std::fs::symlink_metadata(src);
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopySymlinkSourceAliasMetadata,
        );
        budget
            .check_deadline()
            .map_err(|source| copy_dir_error(LocalCopyDirStage::PrepareDestination, src, dst, stats, source))?;
        let source_metadata = with_copy_context(
            source_metadata_result,
            LocalCopyDirStage::PrepareDestination,
            src,
            dst,
            stats,
        )?;
        if with_copy_context(
            same_native_entry(&source_metadata, destination_metadata, src, dst, budget),
            LocalCopyDirStage::PrepareDestination,
            src,
            dst,
            stats,
        )? {
            return Err(copy_dir_error(
                LocalCopyDirStage::PrepareDestination,
                src,
                dst,
                stats,
                std::io::Error::new(
                    ErrorKind::InvalidInput,
                    "copy source and destination identify the same link entry",
                ),
            ));
        }
    }
    let action = decide_copy_destination(
        false,
        destination_metadata.as_ref().map(is_real_directory),
        options.conflict_policy(),
        options.type_conflict_policy(),
    );
    let Some(action) = action else {
        return Err(copy_dir_error(
            LocalCopyDirStage::PrepareDestination,
            src,
            dst,
            stats,
            std::io::Error::from(ErrorKind::AlreadyExists),
        ));
    };
    if action == CopyDestinationAction::Skip {
        return with_copy_context(
            record_skipped_file(stats),
            LocalCopyDirStage::UpdateStatistics,
            src,
            dst,
            stats,
        );
    }
    let link_target_result = std::fs::read_link(src);
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostTreeSymlinkTargetRead,
    );
    budget
        .check_deadline()
        .map_err(|source| copy_dir_error(LocalCopyDirStage::PublishSymlinkUnchanged, src, dst, stats, source))?;
    let link_target = with_copy_context(link_target_result, LocalCopyDirStage::CopyFileContents, src, dst, stats)?;
    #[cfg(windows)]
    let source_is_directory_result =
        std::fs::symlink_metadata(src).map(|metadata| metadata.file_type().is_symlink_dir());
    #[cfg(windows)]
    budget
        .check_deadline()
        .map_err(|source| copy_dir_error(LocalCopyDirStage::CopyFileContents, src, dst, stats, source))?;
    #[cfg(windows)]
    let source_is_directory = with_copy_context(
        source_is_directory_result,
        LocalCopyDirStage::CopyFileContents,
        src,
        dst,
        stats,
    )?;
    #[cfg(not(windows))]
    let source_is_directory = false;
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostSymlinkKindInspected,
    );
    budget
        .check_deadline()
        .map_err(|source| copy_dir_error(LocalCopyDirStage::PublishSymlinkUnchanged, src, dst, stats, source))?;
    let mut destination_removed = false;
    if action == CopyDestinationAction::Replace {
        let (delete_options, started_at) = budget.deletion_options();
        let removal = match destination_metadata.as_ref() {
            Some(metadata) if is_real_directory(metadata) => remove_destination_directory_if_unchanged(
                dst,
                &delete_options,
                options.symlink_policy(),
                started_at,
                budget,
            ),
            #[cfg(windows)]
            Some(metadata) if metadata.file_type().is_symlink_dir() => {
                crate::local::internal::file_move::remove_directory_symlink(dst).map_err(|error| (error, None))
            }
            _ => std::fs::remove_file(dst).map_err(|error| (error, None)),
        };
        removal.map_err(|(source, state)| {
            let error = copy_dir_error(LocalCopyDirStage::PrepareDestination, src, dst, stats, source);
            if let Some(state) = state {
                error.with_failure_state(state)
            } else {
                error
            }
        })?;
        destination_removed = true;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostTreeSymlinkDestinationRemoved,
        );
    }
    let stage = if destination_removed {
        LocalCopyDirStage::PublishSymlinkPartially
    } else {
        LocalCopyDirStage::PublishSymlinkUnchanged
    };
    budget
        .check_deadline()
        .map_err(|source| copy_dir_error(stage, src, dst, stats, source))?;
    with_copy_context(
        create_symlink_entry(&link_target, source_is_directory, dst),
        stage,
        src,
        dst,
        stats,
    )?;
    with_copy_context(
        record_copied_symlink(stats),
        LocalCopyDirStage::UpdateStatistics,
        src,
        dst,
        stats,
    )?;
    if destination_metadata.is_some() {
        with_copy_context(
            record_overwritten_entry(stats),
            LocalCopyDirStage::UpdateStatistics,
            src,
            dst,
            stats,
        )?;
    }
    stats.non_atomic_publication = true;
    stats.files_durable = false;
    Ok(())
}

#[cfg(test)]
mod symlink_source_read_tests {
    use super::CopyBudget;
    use super::LocalCopyConflictPolicy;
    use super::LocalCopyDirOptions;
    use super::LocalCopyDirStage;
    use super::LocalCopyDirStats;
    use super::copy_file_with_options;
    use super::copy_symlink_with_options;
    use crate::LocalCopyTypeConflictPolicy;

    #[test]
    fn test_source_alias_metadata_deadline_wins_before_alias_interpretation() {
        let fixture = tempfile::tempdir().expect("fixture");
        let file = fixture.path().join("file");
        std::fs::write(&file, b"source").expect("source file");
        let options = LocalCopyDirOptions::new()
            .with_conflict(LocalCopyConflictPolicy::Overwrite)
            .with_deadline(std::time::Duration::from_secs(60));
        let mut stats = LocalCopyDirStats::default();
        let mut budget = CopyBudget::new(options);
        let _clock = crate::tests::rooted::support::resolution_observation_tests::DeadlineClockGuard::expire_at(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyFileSourceAliasMetadata,
        );

        let error = copy_file_with_options(&file, &file, options, &mut stats, &mut budget)
            .expect_err("deadline must precede native-entry alias diagnosis");

        assert_eq!(std::io::ErrorKind::TimedOut, error.error().kind());
        assert_eq!(LocalCopyDirStage::PrepareDestination, error.stage());
    }

    #[cfg(unix)]
    #[test]
    fn test_symlink_source_alias_metadata_deadline_wins_before_alias_interpretation() {
        let fixture = tempfile::tempdir().expect("fixture");
        let link = fixture.path().join("link");
        std::os::unix::fs::symlink("target", &link).expect("source link");
        let options = LocalCopyDirOptions::new()
            .with_conflict(LocalCopyConflictPolicy::Overwrite)
            .with_deadline(std::time::Duration::from_secs(60));
        let mut stats = LocalCopyDirStats::default();
        let budget = CopyBudget::new(options);
        let _clock = crate::tests::rooted::support::resolution_observation_tests::DeadlineClockGuard::expire_at(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopySymlinkSourceAliasMetadata,
        );

        let error = copy_symlink_with_options(&link, &link, options, &mut stats, &budget)
            .expect_err("deadline must precede native-link alias diagnosis");

        assert_eq!(std::io::ErrorKind::TimedOut, error.error().kind());
        assert_eq!(LocalCopyDirStage::PrepareDestination, error.stage());
    }

    #[cfg(unix)]
    #[test]
    fn test_expired_symlink_copy_preserves_existing_destination() {
        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("source");
        let destination = fixture.path().join("destination");
        std::os::unix::fs::symlink("stored-target", &source).expect("source link");
        std::fs::write(&destination, b"existing").expect("existing destination");
        let options = LocalCopyDirOptions::new()
            .with_conflict(LocalCopyConflictPolicy::Overwrite)
            .with_deadline(std::time::Duration::ZERO);
        let budget = CopyBudget::new(options);
        let mut stats = LocalCopyDirStats::default();
        let failure = copy_symlink_with_options(&source, &destination, options, &mut stats, &budget)
            .expect_err("deadline must stop the link copy before destination inspection");
        assert_eq!(failure.stage(), LocalCopyDirStage::PublishSymlinkUnchanged);
        assert_eq!(std::fs::read(&destination).expect("preserved destination"), b"existing");
        assert_eq!(
            std::fs::read_link(&source).expect("preserved link"),
            std::path::Path::new("stored-target")
        );
        assert_eq!(stats, LocalCopyDirStats::default());
    }

    #[test]
    fn test_symlink_source_read_failure_keeps_destination() {
        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("ordinary-file");
        std::fs::write(&source, b"not a link").expect("ordinary source file");
        let options = LocalCopyDirOptions::new()
            .with_conflict(LocalCopyConflictPolicy::Overwrite)
            .with_type_conflict(LocalCopyTypeConflictPolicy::Replace);

        for directory_destination in [false, true] {
            let destination = fixture
                .path()
                .join(if directory_destination { "old-dir" } else { "old-file" });
            if directory_destination {
                std::fs::create_dir(&destination).expect("old destination directory");
                std::fs::write(destination.join("old"), b"old child").expect("old child");
            } else {
                std::fs::write(&destination, b"old").expect("old destination file");
            }
            let mut stats = LocalCopyDirStats::default();
            let before = stats;
            let budget = CopyBudget::new(options);
            let failure = copy_symlink_with_options(&source, &destination, options, &mut stats, &budget)
                .expect_err("ordinary source is not a link");

            assert_eq!(LocalCopyDirStage::CopyFileContents, failure.stage());
            assert_eq!(before, stats);
            if directory_destination {
                assert_eq!(
                    b"old child",
                    std::fs::read(destination.join("old"))
                        .expect("old child retained")
                        .as_slice()
                );
            } else {
                assert_eq!(
                    b"old",
                    std::fs::read(&destination).expect("old file retained").as_slice()
                );
            }
        }

        for (conflict, expected_stage) in [
            (
                LocalCopyConflictPolicy::Fail,
                Some(LocalCopyDirStage::PrepareDestination),
            ),
            (LocalCopyConflictPolicy::Skip, None),
        ] {
            let destination = fixture.path().join("existing");
            std::fs::write(&destination, b"old").expect("existing destination");
            let options = LocalCopyDirOptions::new().with_conflict(conflict);
            let mut stats = LocalCopyDirStats::default();
            let budget = CopyBudget::new(options);
            match expected_stage {
                Some(stage) => {
                    let failure = copy_symlink_with_options(&source, &destination, options, &mut stats, &budget)
                        .expect_err("Fail policy rejects existing destination");
                    assert_eq!(stage, failure.stage());
                    assert_eq!(0, stats.skipped());
                }
                None => {
                    copy_symlink_with_options(&source, &destination, options, &mut stats, &budget)
                        .expect("Skip policy does not inspect source link");
                    assert_eq!(1, stats.skipped());
                }
            }
            assert_eq!(
                b"old",
                std::fs::read(&destination).expect("destination retained").as_slice()
            );
        }
    }
}

#[cfg(test)]
mod destination_identity_failure_tests {
    use super::CopyBudget;
    use super::LocalCopyDirOptions;
    use super::LocalCopyDirStage;
    use super::LocalCopyDirStats;
    use super::copy_file_with_options;
    use crate::LocalCopyOptions;
    use crate::LocalFileSystem;
    use crate::tests::native_io_fault_tests::NativeIoFaultGuard;
    use crate::tests::native_io_fault_tests::NativeIoPoint;

    #[test]
    fn test_host_copy_deadline_after_destination_metadata_preserves_target() {
        use crate::tests::rooted::support::resolution_observation_tests as observations;
        use crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary;

        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("source");
        let target = fixture.path().join("target");
        std::fs::write(&source, b"source").expect("source file");
        std::fs::write(&target, b"existing").expect("destination file");
        let options = LocalCopyDirOptions::new().with_deadline(std::time::Duration::from_secs(60));
        let mut budget = CopyBudget::new(options);
        let mut stats = LocalCopyDirStats::default();
        let _clock =
            observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyFileDestinationMetadataInspected);

        let error = copy_file_with_options(&source, &target, options, &mut stats, &mut budget)
            .expect_err("deadline must be checked after inspecting the existing destination");

        assert_eq!(std::io::ErrorKind::TimedOut, error.error().kind());
        assert_eq!(LocalCopyDirStage::PrepareDestination, error.stage());
        assert_eq!(b"existing", std::fs::read(target).unwrap().as_slice());
    }

    #[test]
    fn test_host_tree_destination_identity_failure_keeps_cause_and_coordinates() {
        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("source");
        let target = fixture.path().join("target");
        std::fs::create_dir(&source).expect("source tree");
        std::fs::create_dir(&target).expect("destination tree");
        std::fs::write(source.join("item"), b"source").expect("source item");
        std::fs::write(target.join("item"), b"existing").expect("destination item");
        let fault = NativeIoFaultGuard::fail_on(NativeIoPoint::HostTreeEntryIdentity, 1);

        let failure = LocalFileSystem::host()
            .expect("host filesystem")
            .copy_with_options(&source, &target, &LocalCopyOptions::new().with_tree_source())
            .expect_err("destination identity probe failure must propagate");

        assert!(fault.fired());
        assert_eq!(Some(source.join("item").as_path()), failure.failed_source_path());
        assert_eq!(Some(target.join("item").as_path()), failure.failed_target_path());
        assert_eq!(std::io::ErrorKind::Other, failure.error().io_error_kind());
        assert!(
            failure
                .error()
                .to_string()
                .contains("injected native I/O contract failure")
        );
        assert_eq!(b"existing", std::fs::read(target.join("item")).unwrap().as_slice());
    }
}

/// Creates a symbolic link at `target` using its stored target and source kind.
///
/// # Parameters
///
/// * `link_target` - Path stored in the new symbolic-link entry.
/// * `source_is_directory` - Whether the source is a Windows directory link.
/// * `target` - Path where the new symbolic link is created.
///
/// # Errors
///
/// Returns a native link-creation error, or `Unsupported` on platforms that do
/// not expose symbolic links.
fn create_symlink_entry(link_target: &Path, source_is_directory: bool, target: &Path) -> std::io::Result<()> {
    #[cfg(not(windows))]
    let _ = source_is_directory;
    #[cfg(unix)]
    {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::HostTreeSymlinkCreate,
        )?;
        std::os::unix::fs::symlink(link_target, target)
    }
    #[cfg(windows)]
    {
        if source_is_directory {
            #[cfg(test)]
            crate::tests::native_io_fault_tests::check(
                crate::tests::native_io_fault_tests::NativeIoPoint::HostTreeSymlinkCreate,
            )?;
            std::os::windows::fs::symlink_dir(link_target, target)
        } else {
            #[cfg(test)]
            crate::tests::native_io_fault_tests::check(
                crate::tests::native_io_fault_tests::NativeIoPoint::HostTreeSymlinkCreate,
            )?;
            std::os::windows::fs::symlink_file(link_target, target)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (link_target, source_is_directory, target);
        Err(std::io::Error::new(
            ErrorKind::Unsupported,
            "symbolic links are unsupported on this platform",
        ))
    }
}

/// Copies a source file into a private same-directory staging file.
///
/// # Parameters
///
/// * `src` - Regular source file path.
/// * `dst` - Final destination file path.
/// * `options` - Recursive-copy behavior options.
/// * `stats` - Statistics accumulated before staging.
/// * `budget` - Shared byte and deadline budget charged while copying.
///
/// # Returns
///
/// An armed guard with its file handle closed, the copied byte count, and
/// whether staging-file synchronization succeeded. The durability flag does
/// not include the later destination-parent synchronization.
///
/// # Errors
///
/// Returns a structured error when staging creation, copying, permission
/// preservation, or failure cleanup fails.
fn stage_copy_file(
    src: &Path,
    dst: &Path,
    options: LocalCopyDirOptions,
    stats: &LocalCopyDirStats,
    budget: &mut CopyBudget,
) -> CopyDirResult<(StagedFile, u64, bool)> {
    let staging_result = create_temp_file_in_dir(
        parent_dir_for(dst),
        Some(COPY_FILE_TEMP_PREFIX),
        Some(COPY_FILE_TEMP_SUFFIX),
        None,
    );
    let (temp_path, temp_file) = match staging_result {
        Ok(staging) => staging,
        Err(native_error) => {
            let source = budget.check_deadline().err().unwrap_or(native_error);
            return Err(copy_dir_error(
                LocalCopyDirStage::PrepareDestination,
                src,
                dst,
                stats,
                source,
            ));
        }
    };
    let mut staged_file = StagedFile::new(temp_path, temp_file);
    if let Err(source) = budget.check_deadline_with_test_fault("host-copy-staging-created") {
        return Err(copy_dir_error_with_staging(
            LocalCopyDirStage::PrepareDestination,
            src,
            dst,
            stats,
            source,
            &mut staged_file,
        ));
    }
    let source_result = OpenedCopySource::open(src, options.symlink_policy(), options.open_retry_timeout(), budget);
    let opened_source = match source_result {
        Ok(source) => source,
        Err(source) => {
            return Err(copy_dir_error_with_staging(
                LocalCopyDirStage::CopyFileContents,
                src,
                dst,
                stats,
                source,
                &mut staged_file,
            ));
        }
    };
    let (mut source_file, source_metadata) = opened_source.into_parts();
    let copied = copy_into_staging(src, dst, stats, &mut source_file, &mut staged_file, budget)?;
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyDataFinished,
    );
    if let Err(source) = budget.check_deadline() {
        return Err(copy_dir_error_with_staging(
            LocalCopyDirStage::CopyFileContents,
            src,
            dst,
            stats,
            source,
            &mut staged_file,
        )
        .with_atomic_destination_state(crate::LocalAtomicDestinationState::Unchanged));
    }
    if options.preserves_permissions() {
        preserve_staged_permissions(src, dst, &source_metadata, stats, &mut staged_file)?;
    }
    let file_durable = match options.durability() {
        LocalDurabilityRequirement::NotRequired => false,
        LocalDurabilityRequirement::Preferred => sync_staged_file(&staged_file).is_ok(),
        LocalDurabilityRequirement::Required => {
            if let Err(source) = sync_staged_file(&staged_file) {
                return Err(copy_dir_error_with_staging(
                    LocalCopyDirStage::SynchronizeFile,
                    src,
                    dst,
                    stats,
                    source,
                    &mut staged_file,
                ));
            }
            true
        }
    };
    staged_file.close();
    Ok((staged_file, copied, file_durable))
}

/// Synchronizes staged file data before its namespace publication.
///
/// Returns native synchronization errors. The caller must keep the staging
/// handle open; accessing a closed handle panics.
///
/// # Parameters
///
/// * `staged_file` - Open staging guard whose contents must be synchronized.
///
/// # Returns
///
/// Returns `Ok(())` after synchronization, or the native synchronization error.
///
/// # Panics
///
/// Panics if the guard's file handle has already been closed.
fn sync_staged_file(staged_file: &StagedFile) -> std::io::Result<()> {
    #[cfg(feature = "test-support")]
    if crate::local::test_support_enabled("copy-staging-file-sync") {
        return Err(crate::local::test_fault_error());
    }
    staged_file.file().sync_all()
}

/// Commits an already staged regular file according to destination policies.
///
/// # Parameters
///
/// * `src` - Source file associated with the staged contents.
/// * `dst` - Final destination file path.
/// * `options` - Destination conflict, directory-removal, and symlink policies.
/// * `stats` - Statistics accumulated before commit.
/// * `staged_file` - Armed staging guard to commit or clean up.
/// * `budget` - Copy budget carrying the original operation deadline.
///
/// # Returns
///
/// `true` when committed, or `false` when a racing destination was skipped.
///
/// # Errors
///
/// Returns a structured error when the deadline expires, destination removal
/// or installation fails, or staging cleanup fails. A failure after removing a
/// conflicting destination reports the resulting partial publication state.
fn commit_staged_copy_file(
    src: &Path,
    dst: &Path,
    options: StagedCopyCommitOptions,
    stats: &LocalCopyDirStats,
    mut staged_file: StagedFile,
    budget: &CopyBudget,
) -> CopyDirResult<bool> {
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyBeforeInstall,
    );
    if let Err(source) = budget.check_deadline() {
        return Err(copy_dir_error_with_staging(
            if options.remove_destination_directory {
                LocalCopyDirStage::PrepareDestination
            } else {
                LocalCopyDirStage::CommitFile
            },
            src,
            dst,
            stats,
            source,
            &mut staged_file,
        )
        .with_atomic_destination_state(crate::LocalAtomicDestinationState::Unchanged));
    }
    if options.remove_destination_directory {
        // Stage source bytes before deleting a conflicting directory. The
        // second type check ensures a racing file is left for file policy.
        let (delete_options, started_at) = budget.deletion_options();
        if let Err((source, state)) =
            remove_destination_directory_if_unchanged(dst, &delete_options, options.symlink_policy, started_at, budget)
        {
            let error = copy_dir_error_with_staging(
                LocalCopyDirStage::PrepareDestination,
                src,
                dst,
                stats,
                source,
                &mut staged_file,
            );
            return Err(if let Some(state) = state {
                error.with_failure_state(state)
            } else {
                error
            });
        }
    }

    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyAfterConflictRemoval,
    );
    if let Err(source) = budget.check_deadline() {
        let mut error =
            copy_dir_error_with_staging(LocalCopyDirStage::CommitFile, src, dst, stats, source, &mut staged_file);
        if options.remove_destination_directory {
            error = error.with_failure_state(crate::LocalCopyFailureState::PartiallyPublished);
        } else {
            error = error.with_atomic_destination_state(crate::LocalAtomicDestinationState::Unchanged);
        }
        return Err(error);
    }

    let commit_result = match options.conflict {
        LocalCopyConflictPolicy::Fail | LocalCopyConflictPolicy::Skip => {
            move_file_without_replacing(staged_file.path(), dst)
        }
        LocalCopyConflictPolicy::Overwrite => replace_file(staged_file.path(), dst),
    };
    match commit_result {
        Ok(()) => {
            staged_file.disarm();
            Ok(true)
        }
        Err(error) if options.conflict == LocalCopyConflictPolicy::Skip && error.kind() == ErrorKind::AlreadyExists => {
            let temporary_path = staged_file.path().to_path_buf();
            if let Err(source) = staged_file.cleanup() {
                return Err(
                    copy_dir_error(LocalCopyDirStage::CleanupTemporaryFile, src, dst, stats, source)
                        .with_staging_context(temporary_path, None),
                );
            }
            Ok(false)
        }
        Err(error) => Err(copy_dir_error_with_staging(
            LocalCopyDirStage::CommitFile,
            src,
            dst,
            stats,
            error,
            &mut staged_file,
        )),
    }
}

#[cfg(all(test, unix))]
mod error_contract_tests {
    use std::io::ErrorKind;

    use super::StagedCopyCommitOptions;
    use super::commit_staged_copy_file;
    use super::stage_copy_file;
    use crate::LocalCopyConflictPolicy;
    use crate::LocalCopyDirOptions;
    use crate::LocalCopyDirStage;
    use crate::LocalCopyDirStats;
    use crate::LocalSymlinkPolicy;
    use crate::local::CopyBudget;

    #[cfg(feature = "test-support")]
    #[test]
    fn test_source_open_timeout_overrides_native_error_and_cleans_staging() {
        let fixture = tempfile::tempdir().expect("fixture");
        let root = std::fs::canonicalize(fixture.path()).expect("fixture path should canonicalize");
        let source = root.join("missing-source");
        let destination = root.join("destination");
        let options = LocalCopyDirOptions::new();
        let stats = LocalCopyDirStats::default();
        let mut budget = CopyBudget::new(options);
        let _fault =
            crate::test_support::install_test_fault("host-copy-source-open-complete").expect("fault should install");

        let error = stage_copy_file(&source, &destination, options, &stats, &mut budget)
            .expect_err("open checkpoint timeout must precede missing-source interpretation");

        assert_eq!(ErrorKind::TimedOut, error.error().kind());
        assert_eq!(LocalCopyDirStage::CopyFileContents, error.stage());
        assert_eq!(
            0,
            std::fs::read_dir(root)
                .expect("fixture remains readable")
                .filter_map(std::result::Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(".copy-file-"))
                .count()
        );
    }

    #[test]
    fn test_racing_destination_skip_cleans_real_staging_and_keeps_winner() {
        let fixture = tempfile::tempdir().expect("fixture");
        let root = std::fs::canonicalize(fixture.path()).expect("fixture path should canonicalize");
        let source = root.join("source");
        let destination = root.join("destination");
        std::fs::write(&source, b"candidate").expect("source");
        let options = LocalCopyDirOptions::new().with_conflict(LocalCopyConflictPolicy::Skip);
        let stats = LocalCopyDirStats::default();
        let mut budget = CopyBudget::new(options);
        let (staged, copied, _) = stage_copy_file(&source, &destination, options, &stats, &mut budget)
            .expect("source staged before competing actor");
        assert_eq!(copied, 9);
        let staging_path = staged.path().to_path_buf();
        std::fs::write(&destination, b"winner").expect("racing publisher");
        let committed = commit_staged_copy_file(
            &source,
            &destination,
            StagedCopyCommitOptions {
                conflict: LocalCopyConflictPolicy::Skip,
                remove_destination_directory: false,
                symlink_policy: LocalSymlinkPolicy::Reject,
            },
            &stats,
            staged,
            &budget,
        )
        .expect("racing winner skipped");
        assert!(!committed);
        assert!(!staging_path.exists());
        assert_eq!(std::fs::read(destination).expect("winner intact"), b"winner");
        assert_eq!(std::fs::read(source).expect("source intact"), b"candidate");
    }

    #[test]
    fn test_expired_replacement_budget_keeps_destination_tree_and_cleans_staging() {
        let fixture = tempfile::tempdir().expect("fixture");
        let root = std::fs::canonicalize(fixture.path()).expect("fixture path should canonicalize");
        let source = root.join("source");
        let destination = root.join("destination");
        std::fs::write(&source, b"candidate").expect("source");
        std::fs::create_dir(&destination).expect("destination directory");
        std::fs::write(destination.join("kept"), b"old").expect("old child");
        let options = LocalCopyDirOptions::new();
        let stats = LocalCopyDirStats::default();
        let mut staging_budget = CopyBudget::new(options);
        let (staged, _, _) = stage_copy_file(&source, &destination, options, &stats, &mut staging_budget)
            .expect("source staged before deadline");
        let staging_path = staged.path().to_path_buf();
        let expired = CopyBudget::new(options.with_deadline(std::time::Duration::ZERO));
        let error = commit_staged_copy_file(
            &source,
            &destination,
            StagedCopyCommitOptions {
                conflict: LocalCopyConflictPolicy::Overwrite,
                remove_destination_directory: true,
                symlink_policy: LocalSymlinkPolicy::Reject,
            },
            &stats,
            staged,
            &expired,
        )
        .expect_err("replacement deletion deadline expired");
        assert_eq!(error.stage(), LocalCopyDirStage::PrepareDestination);
        assert_eq!(error.error().kind(), ErrorKind::TimedOut);
        assert_eq!(error.source_path(), source);
        assert_eq!(error.destination_path(), destination);
        assert_eq!(std::fs::read(destination.join("kept")).expect("tree preserved"), b"old");
        assert!(!staging_path.exists());
    }
}
