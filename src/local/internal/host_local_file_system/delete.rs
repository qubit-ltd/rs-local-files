// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

// Host delete operations.

#[cfg(windows)]
use std::os::windows::fs::FileTypeExt;
use std::time::Instant;

use super::HostLocalFileSystem;
use super::LocalDeleteOptions;
use super::LocalDeleteOutcome;
use super::LocalFileError;
use super::LocalFileErrorKind;
use super::LocalFileOperation;
use super::LocalResult;
use super::LocalSymlinkPolicy;
use super::Path;
use super::PathBuf;
use super::fs;
use super::io;
use super::resolve_host_path;
use super::test_io_fault;
use crate::error::LocalFileEffectState;
use crate::local::DeleteBackend;
#[cfg(windows)]
use crate::local::internal::file_move::remove_directory_symlink;
use crate::local::remove_directory_tree;

impl HostLocalFileSystem {
    /// Deletes a Host file or final symbolic-link entry using an explicit
    /// symbolic-link policy.
    ///
    /// # Parameters
    ///
    /// - `path`: Native file or symbolic-link path.
    /// - `options`: Missing-entry policy. Directory deadline and traversal
    ///   budgets do not apply to this one-entry file deletion.
    /// - `symlink_policy`: Policy for intermediate symbolic links.
    ///
    /// # Returns
    ///
    /// An outcome indicating whether an entry was removed.
    ///
    /// # Errors
    ///
    /// Returns `LocalFileError` when the entry is a directory or removal fails.
    pub fn delete_file_with_policy(
        path: &Path,
        options: &LocalDeleteOptions,
        symlink_policy: LocalSymlinkPolicy,
    ) -> LocalResult<LocalDeleteOutcome> {
        let bound = resolve_host_path(path, symlink_policy, false)?;
        let Some(metadata) = metadata_for_delete(&bound, options, LocalFileOperation::DeleteFile)? else {
            return Ok(LocalDeleteOutcome::new(false));
        };
        if metadata.file_type().is_dir() {
            return Err(
                LocalFileError::new(LocalFileErrorKind::IsDirectory, LocalFileOperation::DeleteFile).with_path(bound),
            );
        }
        match test_io_fault("local-fs-delete-file-remove")
            .map_or_else(|| remove_host_non_directory(&bound, &metadata), Err)
        {
            Ok(()) => Ok(LocalDeleteOutcome::new(true)),
            Err(source) if options.missing_ok() && source.kind() == io::ErrorKind::NotFound => {
                Ok(LocalDeleteOutcome::new(false))
            }
            Err(source) => Err(LocalFileError::from_io(
                LocalFileOperation::DeleteFile,
                Some(bound),
                None,
                source,
            )),
        }
    }

    /// Deletes a Host directory without following a final symbolic link.
    ///
    /// # Parameters
    ///
    /// - `path`: Native directory path.
    /// - `options`: Recursion, missing-entry, and directory deadline policy.
    /// - `symlink_policy`: Policy for intermediate symbolic links.
    /// - `started_at`: Start time used to account for the cooperative directory
    ///   deletion deadline.
    ///
    /// # Returns
    ///
    /// An outcome indicating whether a directory was removed.
    ///
    /// # Errors
    ///
    /// Returns `LocalFileError` when the entry is not a directory, the
    /// cooperative deadline expires, or removal fails. A strict deletion
    /// checks the deadline before removing the directory, including when it
    /// is empty; recursive traversal budgets apply only when recursion is
    /// enabled.
    pub fn delete_directory_with_policy(
        path: &Path,
        options: &LocalDeleteOptions,
        symlink_policy: LocalSymlinkPolicy,
        started_at: Instant,
    ) -> LocalResult<LocalDeleteOutcome> {
        let budget = crate::local::DeleteBudget::new(*options, started_at);
        let deadline = budget.absolute_deadline().map_err(|error| {
            LocalFileError::from_io(
                LocalFileOperation::DeleteDirectory,
                Some(path.to_path_buf()),
                None,
                error,
            )
        })?;
        budget.check_clock_deadline().map_err(|error| {
            LocalFileError::from_io(
                LocalFileOperation::DeleteDirectory,
                Some(path.to_path_buf()),
                None,
                error,
            )
        })?;
        let bound = super::resolve_host_path_with_deadline(path, symlink_policy, false, deadline)?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostDeletePathResolved,
        );
        budget.check_clock_deadline().map_err(|error| {
            LocalFileError::from_io(LocalFileOperation::DeleteDirectory, Some(bound.clone()), None, error)
        })?;
        let Some(metadata) = metadata_for_delete(&bound, options, LocalFileOperation::DeleteDirectory)? else {
            return Ok(LocalDeleteOutcome::new(false));
        };
        budget.check_clock_deadline().map_err(|error| {
            LocalFileError::from_io(LocalFileOperation::DeleteDirectory, Some(bound.clone()), None, error)
        })?;
        if !metadata.file_type().is_dir() {
            return Err(
                LocalFileError::new(LocalFileErrorKind::NotDirectory, LocalFileOperation::DeleteDirectory)
                    .with_path(bound),
            );
        }
        if options.recursive() {
            return match remove_directory_tree(&HostLocalFileSystem { _private: () }, &bound, *options, started_at) {
                Ok(()) => Ok(LocalDeleteOutcome::new(true)),
                Err(error)
                    if options.missing_ok()
                        && matches!(error.effect_state(), None | Some(LocalFileEffectState::Unchanged))
                        && error.cause_kind() == Some(LocalFileErrorKind::NotFound)
                        && error.path() == Some(bound.as_path()) =>
                {
                    Ok(LocalDeleteOutcome::new(false))
                }
                Err(error) => Err(error),
            };
        }
        let result = { test_io_fault("local-fs-delete-directory-remove").map_or_else(|| fs::remove_dir(&bound), Err) };
        match result {
            Ok(()) => Ok(LocalDeleteOutcome::new(true)),
            Err(source) if options.missing_ok() && source.kind() == io::ErrorKind::NotFound => {
                Ok(LocalDeleteOutcome::new(false))
            }
            Err(source) => Err(LocalFileError::from_io(
                LocalFileOperation::DeleteDirectory,
                Some(bound),
                None,
                source,
            )),
        }
    }
}

/// Removes one Host entry already known not to be a real directory.
///
/// # Parameters
///
/// - `path`: Entry to unlink without following its final symbolic link.
/// - `metadata`: No-follow metadata used to identify Windows directory links.
///
/// # Returns
///
/// Returns `Ok(())` after unlinking the entry.
///
/// # Errors
///
/// Returns the native unlink error when the entry cannot be removed.
pub(crate) fn remove_host_non_directory(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        if metadata.file_type().is_symlink_dir() {
            return remove_directory_symlink(path);
        }
    }
    let _ = metadata;
    fs::remove_file(path)
}

impl DeleteBackend for HostLocalFileSystem {
    /// Bound native coordinates for queued deletion work.
    type Path = PathBuf;
    /// No-follow metadata used to distinguish directories from removable
    /// leaves.
    type Metadata = fs::Metadata;
    /// Lazy native directory reader owned by the deletion scheduler.
    type Reader = fs::ReadDir;

    /// Borrows diagnostic coordinates without allocating or resolving the
    /// entry.
    ///
    /// # Parameters
    ///
    /// - `value`: Bound native coordinate whose diagnostic path is borrowed.
    ///
    /// # Returns
    ///
    /// The diagnostic path corresponding to `value`.
    #[inline]
    fn path<'a>(&self, value: &'a Self::Path) -> &'a Path {
        value
    }

    /// Inspects the final entry without following its symbolic-link target.
    ///
    /// # Parameters
    ///
    /// - `path`: Native entry whose metadata is inspected.
    ///
    /// # Returns
    ///
    /// No-follow metadata for the entry.
    ///
    /// # Errors
    ///
    /// Returns native inspection errors, including disappearance during
    /// traversal.
    fn metadata(&self, path: &Self::Path) -> io::Result<Self::Metadata> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(crate::tests::native_io_fault_tests::NativeIoPoint::DeleteMetadata)?;
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support_on_nth("host-delete-directory-root-not-found", 1) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support_on_nth("host-delete-directory-child-not-found", 2) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        fs::symlink_metadata(path)
    }

    /// Tests whether inspected metadata denotes a real directory rather than a
    /// link.
    ///
    /// # Parameters
    ///
    /// - `metadata`: No-follow metadata returned by `metadata`.
    ///
    /// # Returns
    ///
    /// `true` when the metadata describes a real directory, and `false` for
    /// other entries, including symbolic links.
    #[inline]
    fn is_directory(&self, metadata: &Self::Metadata) -> bool {
        metadata.file_type().is_dir()
    }

    /// Opens a lazy reader whose lifetime is controlled by the scheduler.
    ///
    /// # Parameters
    ///
    /// - `path`: Directory to enumerate.
    ///
    /// # Returns
    ///
    /// A lazy reader over the directory's immediate entries.
    ///
    /// # Errors
    ///
    /// Returns native directory-open errors without removing any entries.
    #[inline]
    fn open_directory(&self, path: &Self::Path) -> io::Result<Self::Reader> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::DeleteReadDirectory,
        )?;
        fs::read_dir(path)
    }

    /// Produces one child coordinate, or `None` when the reader is exhausted.
    ///
    /// # Parameters
    ///
    /// - `_parent`: Parent coordinate retained by the backend interface; the
    ///   Host reader obtains each child path directly from its directory entry.
    /// - `reader`: Open directory reader advanced by one entry.
    ///
    /// # Returns
    ///
    /// `Some(path)` for the next child, or `None` when the reader is exhausted.
    ///
    /// # Errors
    ///
    /// Returns enumeration failures.
    fn next_child(&self, _parent: &Self::Path, reader: &mut Self::Reader) -> io::Result<Option<Self::Path>> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::DeleteReadDirectory,
        )?;
        reader.next().transpose().map(|entry| entry.map(|entry| entry.path()))
    }

    /// Removes the inspected leaf itself, including a final directory link.
    ///
    /// # Parameters
    ///
    /// - `path`: Leaf entry to unlink.
    /// - `metadata`: No-follow metadata used to handle directory links on
    ///   Windows.
    /// - `_deadline`: Deadline checked by the scheduler before native unlink.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after the leaf has been unlinked.
    ///
    /// # Errors
    ///
    /// Returns native unlink errors; symbolic-link targets remain untouched.
    #[inline]
    fn remove_non_directory(
        &self,
        path: &Self::Path,
        metadata: &Self::Metadata,
        _deadline: Option<Instant>,
    ) -> io::Result<()> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::DeleteRemoveFile,
        )?;
        remove_host_non_directory(path, metadata)
    }

    /// Removes a directory after the scheduler has processed its children.
    ///
    /// # Parameters
    ///
    /// - `path`: Empty directory to remove without recursive traversal.
    /// - `_deadline`: Deadline checked by the scheduler before native removal.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` after removing the empty directory.
    ///
    /// # Errors
    ///
    /// Returns native removal errors, including concurrent child creation.
    #[inline]
    fn remove_empty_directory(&self, path: &Self::Path, _deadline: Option<Instant>) -> io::Result<()> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::DeleteRemoveDirectory,
        )?;
        fs::remove_dir(path)
    }

    /// Runs the deterministic test-support fault boundary before native
    /// removal.
    ///
    /// Production calls have no side effects; an enabled test fault returns an
    /// I/O error before the scheduler can count this entry as removed.
    ///
    /// # Parameters
    ///
    /// - `path`: Entry about to be removed, used by the backend contract even
    ///   though this Host fault hook does not inspect it.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` when no test fault is enabled.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when enabled test support injects a fault.
    fn before_remove(&self, path: &Self::Path) -> io::Result<()> {
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support_on_nth("host-delete-directory-entry-second", 2) {
            return Err(crate::local::test_fault_error());
        }
        let _ = path;
        Ok(())
    }
}

/// Reads final-entry metadata for a delete operation and handles missing
/// policy.
///
/// # Parameters
///
/// - `path`: Bound native path.
/// - `options`: Delete policy.
/// - `operation`: File or directory deletion operation.
///
/// # Returns
///
/// `Some` metadata for an existing entry or `None` for an accepted missing
/// entry.
///
/// # Errors
///
/// Returns `LocalFileError` when metadata inspection fails.
fn metadata_for_delete(
    path: &Path,
    options: &LocalDeleteOptions,
    operation: LocalFileOperation,
) -> LocalResult<Option<fs::Metadata>> {
    match test_io_fault("local-fs-delete-metadata").map_or_else(|| fs::symlink_metadata(path), Err) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound && options.missing_ok() => Ok(None),
        Err(error) => Err(LocalFileError::from_io(
            operation,
            Some(path.to_path_buf()),
            None,
            error,
        )),
    }
}
