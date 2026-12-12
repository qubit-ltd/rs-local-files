// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

// Rooted delete operations.

use std::time::Instant;

use super::LocalDeleteOptions;
use super::LocalDeleteOutcome;
use super::LocalFileError;
use super::LocalFileErrorKind;
use super::LocalFileOperation;
use super::LocalResult;
use super::LocalSymlinkPolicy;
use super::Path;
use super::RootedLocalFileSystem;
use super::io;
use super::resolve_rooted_path;
use super::resolve_rooted_path_with_deadline;
use super::rooted_io_error;
use crate::local::DeleteBackend;
use crate::local::LocalRelativePath;
use crate::local::remove_directory_tree;

impl RootedLocalFileSystem {
    /// Deletes a rooted file or final symbolic-link entry.
    ///
    /// # Parameters
    ///
    /// - `path`: Validated relative entry path.
    /// - `options`: Missing-entry policy.
    ///
    /// # Returns
    ///
    /// An outcome indicating whether an entry was removed.
    ///
    /// # Errors
    ///
    /// Returns `LocalFileError` for invalid descendants, directory type
    /// conflicts, or native removal failures.
    pub fn delete_file(
        &self,
        path: &Path,
        options: &LocalDeleteOptions,
        symlink_policy: LocalSymlinkPolicy,
    ) -> LocalResult<LocalDeleteOutcome> {
        let relative = resolve_rooted_path(&self.root, path, symlink_policy, false, LocalFileOperation::DeleteFile)?;
        let result = self.root.remove_file(&relative);
        match result {
            Ok(()) => Ok(LocalDeleteOutcome::new(true)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && options.missing_ok() => {
                Ok(LocalDeleteOutcome::new(false))
            }
            Err(error) => Err(rooted_io_error(LocalFileOperation::DeleteFile, path, error)),
        }
    }

    /// Deletes a rooted directory without following a final link.
    ///
    /// # Parameters
    ///
    /// - `path`: Validated relative directory path.
    /// - `options`: Recursion and missing-entry policy.
    ///
    /// # Returns
    ///
    /// An outcome indicating whether a directory was removed.
    ///
    /// # Errors
    ///
    /// Returns `LocalFileError` for invalid descendants, type conflicts, or
    /// native removal failures.
    pub fn delete_directory(
        &self,
        path: &Path,
        options: &LocalDeleteOptions,
        symlink_policy: LocalSymlinkPolicy,
        started_at: Instant,
    ) -> LocalResult<LocalDeleteOutcome> {
        let budget = crate::local::DeleteBudget::new(*options, started_at);
        budget
            .check_clock_deadline()
            .map_err(|error| rooted_io_error(LocalFileOperation::DeleteDirectory, path, error))?;
        let deadline = budget
            .absolute_deadline()
            .map_err(|error| rooted_io_error(LocalFileOperation::DeleteDirectory, path, error))?;
        let relative = resolve_rooted_path_with_deadline(
            &self.root,
            path,
            symlink_policy,
            false,
            LocalFileOperation::DeleteDirectory,
            deadline,
        )?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedDeletePathResolved,
        );
        budget
            .check_clock_deadline()
            .map_err(|error| rooted_io_error(LocalFileOperation::DeleteDirectory, path, error))?;
        let metadata = match self.root.symlink_metadata(&relative) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound && options.missing_ok() => {
                return Ok(LocalDeleteOutcome::new(false));
            }
            Err(error) => {
                return Err(rooted_io_error(LocalFileOperation::DeleteDirectory, path, error));
            }
        };
        budget
            .check_clock_deadline()
            .map_err(|error| rooted_io_error(LocalFileOperation::DeleteDirectory, path, error))?;
        if metadata.kind() != crate::rooted::EntryKind::Directory {
            return Err(
                LocalFileError::new(LocalFileErrorKind::NotDirectory, LocalFileOperation::DeleteDirectory)
                    .with_path(path.to_path_buf()),
            );
        }
        if options.recursive() {
            return match remove_directory_tree(self, &relative, *options, started_at) {
                Ok(()) => Ok(LocalDeleteOutcome::new(true)),
                Err(error)
                    if options.missing_ok()
                        && matches!(
                            error.effect_state(),
                            None | Some(crate::error::LocalFileEffectState::Unchanged)
                        )
                        && error.cause_kind() == Some(LocalFileErrorKind::NotFound)
                        && error.path() == Some(relative.as_path()) =>
                {
                    Ok(LocalDeleteOutcome::new(false))
                }
                Err(error) => Err(error),
            };
        }
        let result = self.root.remove_empty_dir_with_deadline(&relative, deadline);
        match result {
            Ok(()) => Ok(LocalDeleteOutcome::new(true)),
            Err(error) if error.kind() == io::ErrorKind::NotFound && options.missing_ok() => {
                Ok(LocalDeleteOutcome::new(false))
            }
            Err(error) => Err(rooted_io_error(LocalFileOperation::DeleteDirectory, path, error)),
        }
    }
}

impl DeleteBackend for RootedLocalFileSystem {
    /// Validated root-relative coordinates for queued deletion work.
    type Path = LocalRelativePath;
    /// No-follow metadata used to distinguish directories from removable
    /// leaves.
    type Metadata = crate::rooted::Metadata;
    /// Lazy native directory reader owned by the deletion scheduler.
    type Reader = crate::rooted::DirectoryReader;

    /// Borrows diagnostic coordinates without allocating or resolving the
    /// entry.
    ///
    /// # Parameters
    ///
    /// - `value`: Root-relative coordinate whose path is borrowed.
    ///
    /// # Returns
    ///
    /// The filesystem path represented by `value`.
    #[inline]
    fn path<'a>(&self, value: &'a Self::Path) -> &'a std::path::Path {
        value.as_path()
    }

    /// Inspects the final entry without following its symbolic-link target.
    ///
    /// # Parameters
    ///
    /// - `path`: Root-relative entry to inspect.
    ///
    /// # Errors
    ///
    /// Returns native inspection errors, including disappearance during
    /// traversal.
    fn metadata(&self, path: &Self::Path) -> io::Result<Self::Metadata> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(crate::tests::native_io_fault_tests::NativeIoPoint::DeleteMetadata)?;
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support_on_nth("rooted-delete-directory-root-not-found", 1) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support_on_nth("rooted-delete-directory-child-not-found", 2) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        self.root.symlink_metadata(path)
    }

    /// Tests whether inspected metadata denotes a real directory rather than a
    /// link.
    ///
    /// # Parameters
    ///
    /// - `metadata`: Metadata returned by the no-follow inspection.
    #[inline]
    fn is_directory(&self, metadata: &Self::Metadata) -> bool {
        metadata.kind() == crate::rooted::EntryKind::Directory
    }

    /// Opens a lazy reader whose lifetime is controlled by the scheduler.
    ///
    /// # Parameters
    ///
    /// - `path`: Root-relative directory to enumerate.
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
        self.root.open_dir_reader(path)
    }

    /// Produces one child coordinate, or `None` when the reader is exhausted.
    ///
    /// # Parameters
    ///
    /// - `parent`: Root-relative coordinate used to form child paths.
    /// - `reader`: Open directory reader to advance.
    ///
    /// # Errors
    ///
    /// Returns enumeration or relative-coordinate validation failures.
    fn next_child(&self, parent: &Self::Path, reader: &mut Self::Reader) -> io::Result<Option<Self::Path>> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::DeleteReadDirectory,
        )?;
        reader
            .next_entry()
            .and_then(|entry| entry.map_or(Ok(None), |entry| parent.join_component(entry.name()).map(Some)))
    }

    /// Removes an inspected leaf after carrying the invocation deadline
    /// through platform-specific native preparation.
    ///
    /// # Parameters
    ///
    /// * `path` identifies the rooted leaf entry.
    /// * `_metadata` is the no-follow metadata used to classify the leaf.
    /// * `deadline` is the absolute operation deadline, or `None` when
    ///   unlimited.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the deadline expires or native removal fails.
    fn remove_non_directory(
        &self,
        path: &Self::Path,
        _metadata: &Self::Metadata,
        deadline: Option<std::time::Instant>,
    ) -> io::Result<()> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::DeleteRemoveFile,
        )?;
        self.root.remove_file_with_deadline(path, deadline)
    }

    /// Removes a processed directory after carrying the invocation deadline
    /// to the final native mutation boundary.
    ///
    /// # Parameters
    ///
    /// * `path` identifies the processed rooted directory.
    /// * `deadline` is the absolute operation deadline, or `None` when
    ///   unlimited.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the deadline expires or native removal fails.
    fn remove_empty_directory(&self, path: &Self::Path, deadline: Option<std::time::Instant>) -> io::Result<()> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::DeleteRemoveDirectory,
        )?;
        self.root.remove_empty_dir_with_deadline(path, deadline)
    }

    /// Runs the deterministic test-support fault boundary before native
    /// removal.
    ///
    /// Production calls have no side effects; an enabled test fault returns an
    /// I/O error before the scheduler can count this entry as removed.
    ///
    /// # Parameters
    ///
    /// - `path`: Root-relative entry about to be removed.
    fn before_remove(&self, path: &Self::Path) -> io::Result<()> {
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support_on_nth("rooted-delete-directory-entry-second", 2) {
            return Err(crate::local::test_fault_error());
        }
        let _ = path;
        Ok(())
    }
}
