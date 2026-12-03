// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

// Rooted copy operations.

use std::time::Instant;

use super::LocalCopyFailure;
use super::LocalCopyMethod;
use super::LocalCopyOptions;
use super::LocalCopyOutcome;
use super::LocalCopyResult;
use super::LocalCopyStats;
use super::LocalFileError;
use super::LocalFileErrorKind;
use super::LocalFileOperation;
use super::LocalSymlinkPolicy;
use super::Path;
use super::RootedLocalFileSystem;
use super::copy_failure_published;
use super::copy_failure_unchanged;
use super::ensure_required_directory_durability;
use super::io;
use super::published_durability;
use super::resolve_rooted_path_with_deadline;
use super::rooted_io_error;
use super::sync_rooted_copy_parent_chain;

impl RootedLocalFileSystem {
    /// Copies one rooted regular file, symbolic-link entry, or directory tree.
    ///
    /// # Parameters
    ///
    /// - `source`: Validated relative source path.
    /// - `target`: Validated relative destination path.
    /// - `options`: Unified copy policy.
    /// - `symlink_policy`: Inherited policy used without an explicit override.
    /// - `started_at`: Original operation start used for deadline accounting.
    ///
    /// # Returns
    ///
    /// Structured copy statistics and achieved atomicity and durability.
    ///
    /// # Errors
    ///
    /// Returns `LocalCopyFailure` for invalid descendants, forbidden link
    /// traversal, source-mode mismatches, conflicts, exhausted budgets,
    /// unsupported required guarantees, or native copy failures. Final links
    /// are copied as entries. Initial same-entry paths and hard-link aliases
    /// fail as `InvalidPath` with `Unchanged` state, retaining source and
    /// target context. A runtime identity recheck can reject a raced alias
    /// after parent creation or recursive progress; inspect the returned
    /// state, partial statistics, and cleanup details. Fixed-directory
    /// wrappers and async operations propagate this structured failure.
    /// Other failures retain recorded partial publication.
    /// Directory-overlap preflight uses identities observed through the
    /// opened Rooted authority, including aliases whose path spellings
    /// differ.
    #[allow(clippy::result_large_err)]
    pub fn copy(
        &self,
        source: &Path,
        target: &Path,
        options: &LocalCopyOptions,
        symlink_policy: LocalSymlinkPolicy,
        started_at: Instant,
    ) -> LocalCopyResult {
        ensure_required_directory_durability(
            options.durability(),
            LocalFileOperation::Copy,
            source,
            target,
            self.capabilities.supports_durable_file_copy(),
            "required directory durability is unavailable for this rooted authority",
        )
        .map_err(copy_failure_unchanged)?;
        let symlink_policy = options.symlink_policy_override().unwrap_or(symlink_policy);
        let mut internal_options = crate::local::internal_copy_options(options, symlink_policy, started_at);
        let mut budget = crate::local::CopyBudget::new(internal_options);
        budget
            .check_deadline()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, source, error)))?;
        budget
            .charge_entry()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, source, error)))?;
        if let Some(max_entries) = internal_options.max_entries() {
            internal_options = internal_options.with_max_entries(max_entries - 1);
        }
        let deadline = budget
            .absolute_deadline()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, source, error)))?;
        let source_path = resolve_rooted_path_with_deadline(
            &self.root,
            source,
            symlink_policy,
            false,
            LocalFileOperation::Copy,
            deadline,
        )
        .map_err(copy_failure_unchanged)?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::SourceResolved,
        );
        budget
            .check_deadline()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, source, error)))?;
        let target_path = resolve_rooted_path_with_deadline(
            &self.root,
            target,
            symlink_policy,
            false,
            LocalFileOperation::Copy,
            deadline,
        )
        .map_err(copy_failure_unchanged)?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::TargetResolved,
        );
        budget
            .check_deadline()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, target, error)))?;
        let source_metadata_result = self.root.symlink_metadata(&source_path);
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopySourceIdentityInspected,
        );
        budget
            .check_deadline()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, source, error)))?;
        let source_metadata = source_metadata_result
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, source, error)))?;
        let source_kind = super::rooted_metadata(source_metadata).kind();
        let directory = source_kind == crate::LocalFileKind::Directory;
        if directory {
            internal_options = internal_options.with_source_mode(crate::LocalCopySourceMode::Tree);
        }
        if source_path == target_path {
            return Err(copy_failure_unchanged(
                LocalFileError::new(LocalFileErrorKind::InvalidPath, LocalFileOperation::Copy)
                    .with_reason("source and destination must differ")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            ));
        }
        crate::local::validate_copy_source_kind(source_kind, options.source_mode()).map_err(|kind| {
            copy_failure_unchanged(
                LocalFileError::new(kind, LocalFileOperation::Copy)
                    .with_reason("copy source kind is unsupported or does not satisfy the selected source mode")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            )
        })?;
        if directory
            && (target_path.as_path().starts_with(source_path.as_path())
                || source_path.as_path().starts_with(target_path.as_path()))
        {
            return Err(copy_failure_unchanged(
                LocalFileError::new(LocalFileErrorKind::InvalidPath, LocalFileOperation::Copy)
                    .with_reason("source and destination directories must not overlap")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            ));
        }
        if crate::local::copy_source_guarantee_unavailable(source_kind, options.atomicity(), options.durability()) {
            return Err(copy_failure_unchanged(
                LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::Copy)
                    .with_reason("required copy guarantees are unavailable for this rooted authority")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            ));
        }
        let target_metadata_result = self.root.symlink_metadata(&target_path);
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopyTargetIdentityInspected,
        );
        budget
            .check_deadline()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, target, error)))?;
        let target_metadata = match target_metadata_result {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(copy_failure_unchanged(rooted_io_error(
                    LocalFileOperation::Copy,
                    target,
                    error,
                )));
            }
        };
        let target_is_directory = target_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.kind() == crate::rooted::EntryKind::Directory);
        if target_metadata
            .as_ref()
            .is_some_and(|target| source_metadata.is_same_file(target))
        {
            return Err(copy_failure_unchanged(
                LocalFileError::new(LocalFileErrorKind::InvalidPath, LocalFileOperation::Copy)
                    .with_reason("copy source and destination identify the same filesystem entry")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            ));
        }
        budget
            .check_deadline()
            .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, target, error)))?;
        if directory {
            reject_rooted_copy_identity_overlap(&self.root, &source_path, &target_path, target_is_directory, &budget)
                .map_err(|error| copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, target, error)))?;
        }
        let destination_action = crate::local::decide_copy_destination(
            directory,
            target_metadata
                .as_ref()
                .map(|metadata| metadata.kind() == crate::rooted::EntryKind::Directory),
            options.conflict(),
            options.type_conflict(),
        );
        let Some(destination_action) = destination_action else {
            return Err(copy_failure_unchanged(rooted_io_error(
                LocalFileOperation::Copy,
                target,
                io::Error::from(io::ErrorKind::AlreadyExists),
            )));
        };
        if destination_action == crate::local::CopyDestinationAction::Skip {
            return Ok(LocalCopyOutcome::new(
                LocalCopyStats::skipped_one(),
                if directory {
                    LocalCopyMethod::Recursive
                } else {
                    LocalCopyMethod::StagedFile
                },
                false,
                false,
                crate::LocalMetadataPreservePolicy::None,
            ));
        }
        if crate::local::copy_metadata_guarantee_unavailable(source_kind, options.preserve_metadata()) {
            return Err(copy_failure_unchanged(
                LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::Copy)
                    .with_reason("portable permission metadata cannot be preserved for a symbolic-link source")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            ));
        }
        if crate::local::copy_file_replace_requires_atomicity(
            directory,
            options.atomicity(),
            options.type_conflict(),
            target_is_directory,
        ) {
            return Err(copy_failure_unchanged(
                LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::Copy)
                    .with_reason("required atomic replacement is unavailable for this copy")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            ));
        }
        let parent_created = if options.creates_parent()
            && let Some(parent) = target_path
                .as_path()
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
        {
            match prepare_rooted_copy_parent(&self.root, parent, &budget) {
                Ok(created) => created,
                Err((error, created)) => {
                    let failure = copy_failure_unchanged(rooted_io_error(LocalFileOperation::Copy, target, error));
                    return Err(if created {
                        failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
                    } else {
                        failure
                    });
                }
            }
        } else {
            false
        };
        let stats = self
            .root
            .copy_with_durability(&source_path, &target_path, internal_options, options.durability())
            .map_err(|error| {
                let failure = copy_failure_from_dir_error(source, target, error, directory);
                if parent_created && failure.state() == crate::LocalCopyFailureState::Unchanged {
                    failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
                } else {
                    failure
                }
            })?;
        let selected_source_kind = stats.source_kind.unwrap_or(source_kind);
        let directory = selected_source_kind == crate::LocalFileKind::Directory;
        if stats.was_fully_skipped() {
            return Ok(LocalCopyOutcome::new(
                LocalCopyStats::from_internal(stats),
                if directory {
                    LocalCopyMethod::Recursive
                } else {
                    LocalCopyMethod::StagedFile
                },
                false,
                false,
                crate::LocalMetadataPreservePolicy::None,
            ));
        }
        let parent_durable = published_durability(
            options.durability(),
            || {
                self.root.sync_parent(&target_path)?;
                if options.creates_parent() {
                    sync_rooted_copy_parent_chain(&self.root, &target_path)?;
                }
                Ok(())
            },
            LocalFileOperation::Copy,
            source,
            target,
        )
        .map_err(|error| copy_failure_published(error, LocalCopyStats::from_internal(stats)))?;
        let content_durable = selected_source_kind == crate::LocalFileKind::Symlink || stats.files_durable();
        let durable = !directory && content_durable && parent_durable;
        Ok(LocalCopyOutcome::new(
            LocalCopyStats::from_internal(stats),
            if directory {
                LocalCopyMethod::Recursive
            } else {
                LocalCopyMethod::StagedFile
            },
            !directory && stats.atomic_publication(),
            durable,
            if stats.permissions_applied > 0 {
                options.preserve_metadata()
            } else {
                crate::LocalMetadataPreservePolicy::None
            },
        ))
    }
}

/// Rejects rooted tree overlap using identities read from opened directory
/// handles, including aliases whose path spellings differ.
///
/// # Parameters
///
/// - `root`: Open authority used for directory identity checks.
/// - `source`: Source directory path beneath the authority.
/// - `target`: Destination path beneath the authority.
/// - `target_is_directory`: Whether the destination already names a directory.
///
/// # Errors
///
/// Returns an I/O error when identity cannot be established or paths overlap.
fn reject_rooted_copy_identity_overlap(
    root: &crate::rooted::Root,
    source: &crate::local::LocalRelativePath,
    target: &crate::local::LocalRelativePath,
    target_is_directory: bool,
    budget: &crate::local::CopyBudget,
) -> io::Result<()> {
    let source_directories = rooted_directory_ancestors(root, source.as_path(), budget)?;
    let target_directories = rooted_directory_ancestors(root, target.as_path(), budget)?;
    let source_identity = source_directories
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "source directory identity is unavailable"))?;
    if target_directories
        .iter()
        .any(|target| source_identity.is_same_file(target))
        || (target_is_directory
            && target_directories
                .first()
                .is_some_and(|target| source_directories.iter().any(|source| target.is_same_file(source))))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source and destination directories overlap by native identity",
        ));
    }
    Ok(())
}

/// Reads identities for existing directory ancestors through opened handles.
///
/// # Parameters
///
/// - `root`: Open authority used to inspect ancestors.
/// - `path`: Validated relative path whose ancestors are inspected.
///
/// # Errors
///
/// Returns an I/O error when an existing ancestor cannot be opened or
/// inspected.
fn rooted_directory_ancestors(
    root: &crate::rooted::Root,
    path: &std::path::Path,
    budget: &crate::local::CopyBudget,
) -> io::Result<Vec<crate::rooted::Metadata>> {
    let mut identities = Vec::new();
    for ancestor in path.ancestors() {
        budget.check_deadline()?;
        let metadata = if ancestor.as_os_str().is_empty() {
            let result = root.metadata();
            budget.check_deadline()?;
            result?
        } else {
            let relative = crate::local::LocalRelativePath::new(ancestor)
                .expect("rooted ancestor preserves validated relative components");
            let result = {
                #[cfg(test)]
                if let Err(error) = crate::tests::native_io_fault_tests::check(
                    crate::tests::native_io_fault_tests::NativeIoPoint::RootedCopyAncestorLstat,
                ) {
                    Err(error)
                } else {
                    root.symlink_metadata(&relative)
                }
                #[cfg(not(test))]
                {
                    root.symlink_metadata(&relative)
                }
            };
            #[cfg(test)]
            crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
                crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopyDestinationAncestorLstatInspected,
            );
            budget.check_deadline()?;
            match result {
                Ok(metadata) if metadata.kind() == crate::rooted::EntryKind::Directory => {
                    let handle_result = root.open_probe_file(&relative);
                    budget.check_deadline()?;
                    let handle = handle_result?;
                    let metadata_result = crate::rooted::Metadata::from_open_file(&handle);
                    budget.check_deadline()?;
                    metadata_result?
                }
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        };
        budget.check_deadline()?;
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support("rooted-copy-directory-identity-unavailable") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native directory identity is unavailable for rooted copy overlap checks",
            ));
        }
        if metadata.native_identity().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native directory identity is unavailable for rooted copy overlap checks",
            ));
        }
        identities.push(metadata);
    }
    Ok(identities)
}

/// Creates missing parent directories through the rooted authority.
///
/// # Parameters
/// - `root`: Rooted namespace used to inspect and create parent components.
/// - `parent`: Relative destination parent path.
/// - `budget`: Copy budget shared with the enclosing operation.
///
/// # Errors
/// Returns the native error and whether this call created any parent.
fn prepare_rooted_copy_parent(
    root: &crate::rooted::Root,
    parent: &Path,
    budget: &crate::local::CopyBudget,
) -> Result<bool, (io::Error, bool)> {
    let mut prefixes = Vec::new();
    let mut prefix = std::path::PathBuf::new();
    for component in parent.components() {
        prefix.push(component.as_os_str());
        prefixes.push(prefix.clone());
    }
    let mut missing = Vec::new();
    for prefix in prefixes {
        let relative = crate::local::LocalRelativePath::new(&prefix).expect("rooted parent prefix is valid");
        budget.check_deadline().map_err(|error| (error, false))?;
        match root.symlink_metadata(&relative) {
            Ok(metadata) if metadata.kind() == crate::rooted::EntryKind::Directory => {}
            Ok(_) => return Err((io::Error::from(io::ErrorKind::NotADirectory), false)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing.push(prefix),
            Err(error) => return Err((error, false)),
        }
        budget.check_deadline().map_err(|error| (error, false))?;
    }
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopyParentPreflightComplete,
    );
    budget.check_deadline().map_err(|error| (error, false))?;
    let mut created = false;
    for prefix in missing {
        let relative = crate::local::LocalRelativePath::new(&prefix).expect("rooted parent prefix is valid");
        budget.check_deadline().map_err(|error| (error, created))?;
        match root.create_dir(&relative) {
            Ok(()) => created = true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                budget.check_deadline().map_err(|error| (error, created))?;
                if !root
                    .symlink_metadata(&relative)
                    .is_ok_and(|metadata| metadata.kind() == crate::rooted::EntryKind::Directory)
                {
                    return Err((error, created));
                }
            }
            Err(error) => return Err((error, created)),
        }
        #[cfg(test)]
        if created {
            crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
                crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopyParentCreated,
            );
        }
        budget.check_deadline().map_err(|error| (error, created))?;
    }
    Ok(created)
}

/// Preserves copy failure details while adjusting publication state for a
/// directory request.
///
/// A child file may already be published when a recursive directory copy
/// fails. In that case, the directory operation reports partial publication;
/// single-file requests retain the state established by the underlying error.
///
/// # Parameters
///
/// - `source`: Validated source path used to describe the failed operation.
/// - `target`: Validated destination path used to describe the failed
///   operation.
/// - `error`: Directory-copy failure, including its publication state.
/// - `directory`: Whether the original request copied a directory tree.
///
/// # Returns
///
/// A copy failure whose state reflects any child file already published by a
/// failed directory operation.
fn copy_failure_from_dir_error(
    source: &Path,
    target: &Path,
    error: crate::local::LocalCopyDirError,
    directory: bool,
) -> LocalCopyFailure {
    let installed_file = error.failure_state() == Some(crate::LocalCopyFailureState::Published);
    let directory = error
        .stats()
        .source_kind
        .map_or(directory, |kind| kind == crate::LocalFileKind::Directory);
    let failure = LocalCopyFailure::from_copy_dir_error(source, target, error);
    if directory && installed_file {
        failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
    } else {
        failure
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::Path;
    use std::path::PathBuf;

    use super::copy_failure_from_dir_error;

    #[test]
    fn test_directory_copy_reports_partial_publication_after_child_install() {
        let error = || {
            crate::local::LocalCopyDirError::new(
                crate::LocalCopyDirStage::CommitFile,
                PathBuf::from("/source/first"),
                PathBuf::from("/target/first"),
                crate::LocalCopyDirStats {
                    files: 1,
                    bytes: 7,
                    ..crate::LocalCopyDirStats::default()
                },
                io::Error::from(io::ErrorKind::Other),
            )
            .with_failure_state(crate::LocalCopyFailureState::Published)
        };
        let source = Path::new("source");
        let target = Path::new("target");

        let directory_failure = copy_failure_from_dir_error(source, target, error(), true);
        assert_eq!(
            crate::LocalCopyFailureState::PartiallyPublished,
            directory_failure.state()
        );
        assert_eq!(1, directory_failure.partial_stats().files());
        assert_eq!(7, directory_failure.partial_stats().bytes());
        assert_eq!(Some(Path::new("/source/first")), directory_failure.failed_source_path());
        assert_eq!(Some(Path::new("/target/first")), directory_failure.failed_target_path());

        let file_failure = copy_failure_from_dir_error(source, target, error(), false);
        assert_eq!(crate::LocalCopyFailureState::Published, file_failure.state());
    }
}
