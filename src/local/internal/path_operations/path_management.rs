// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Private path resolution, preparation, and cleanup operations.

#[cfg(feature = "digest")]
use std::error::Error as StdError;
use std::ffi::OsString;
#[cfg(feature = "digest")]
use std::fmt;
use std::fs;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result;
#[cfg(windows)]
use std::os::windows::fs::FileTypeExt;
use std::path::Path;
use std::path::PathBuf;

#[cfg(windows)]
use super::super::file_move::remove_directory_symlink;
use super::super::path_io_error::PathIoError;

/// Native I/O failure retaining the source error after parent creation.
///
/// This wrapper lets an API boundary distinguish a failed parent preparation
/// that already changed the namespace from one that failed without changes.
#[derive(Debug)]
#[cfg(feature = "digest")]
pub(crate) struct ParentCreationError {
    /// Original native error, preserving its kind and causal chain.
    source: Error,
}

#[cfg(feature = "digest")]
impl fmt::Display for ParentCreationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.source.fmt(formatter)
    }
}

#[cfg(feature = "digest")]
impl StdError for ParentCreationError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.source)
    }
}

/// Retains an I/O error with evidence of confirmed parent creation.
///
/// When `created` is false, the original error is returned unchanged. When it
/// is true, the wrapper preserves the I/O kind and source chain for conversion
/// into a structured local file error.
///
/// # Parameters
///
/// - `error`: Native error produced after parent preparation.
/// - `created`: Whether this operation confirmed creating at least one parent.
///
/// # Returns
///
/// The original error or a wrapper that preserves it and marks parent progress.
#[cfg(feature = "digest")]
pub(crate) fn with_parent_creation_progress(error: Error, created: bool) -> Error {
    if created {
        let kind = error.kind();
        Error::new(kind, ParentCreationError { source: error })
    } else {
        error
    }
}

/// Reports whether a native error retains confirmed parent creation.
///
/// # Parameters
///
/// - `error`: Native I/O error to inspect.
///
/// # Returns
///
/// `true` when the error contains the parent-progress wrapper created by
/// [`with_parent_creation_progress`]; otherwise `false`.
#[cfg(feature = "digest")]
pub(crate) fn error_created_parent(error: &Error) -> bool {
    error
        .get_ref()
        .and_then(|source| source.downcast_ref::<ParentCreationError>())
        .is_some()
}

/// Resolves `path` to a lexical absolute path at the current point in time.
///
/// # Parameters
/// - `path`: Path to bind to the current working directory when relative.
///
/// # Returns
/// An absolute path suitable for operations that may occur after the process
/// current directory changes.
///
/// # Errors
/// Returns an I/O error when a relative path is supplied and the current
/// working directory cannot be read.
#[inline]
pub(crate) fn absolute_path(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path)
}

/// Canonicalizes the existing prefix of a path while preserving missing tail
/// components.
///
/// # Parameters
/// - `path`: Path that may not exist yet.
///
/// # Returns
/// A canonicalized path for the existing prefix with missing components
/// appended.
///
/// # Errors
/// Returns an I/O error when the existing prefix cannot be canonicalized.
#[cfg(test)]
pub(crate) fn canonicalize_existing_prefix(path: &Path) -> Result<PathBuf> {
    if path.try_exists()? {
        return fs::canonicalize(path);
    }
    if path.as_os_str().is_empty() {
        return fs::canonicalize(path);
    }
    let mut missing = Vec::<OsString>::new();
    let mut current = absolute_path(path)?;
    while !current.try_exists()? {
        let Some(name) = current.file_name() else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("path has no existing prefix: {}", path.display()),
            ));
        };
        missing.push(name.to_os_string());
        if !current.pop() {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("path has no existing prefix: {}", path.display()),
            ));
        }
    }
    let mut canonical = fs::canonicalize(current)?;
    for component in missing.into_iter().rev() {
        canonical.push(component);
    }
    Ok(canonical)
}

/// Canonicalizes an existing prefix while sharing the copy operation budget.
///
/// # Parameters
/// - `path`: Path whose existing prefix is canonicalized.
/// - `budget`: Copy budget checked around native path operations.
///
/// # Errors
/// Returns the native path error or a budget timeout.
pub(crate) fn canonicalize_existing_prefix_with_budget(
    path: &Path,
    budget: &crate::local::CopyBudget,
) -> Result<PathBuf> {
    budget.check_deadline()?;
    let path_exists = path.try_exists();
    budget.check_deadline()?;
    if path_exists? {
        budget.check_deadline()?;
        let canonical_result = fs::canonicalize(path);
        budget.check_deadline()?;
        let canonical = canonical_result?;
        return Ok(canonical);
    }
    if path.as_os_str().is_empty() {
        budget.check_deadline()?;
        let canonical_result = fs::canonicalize(path);
        budget.check_deadline()?;
        let canonical = canonical_result?;
        return Ok(canonical);
    }
    let mut missing = Vec::<OsString>::new();
    let mut current = absolute_path(path)?;
    budget.check_deadline()?;
    loop {
        let exists = current.try_exists();
        budget.check_deadline()?;
        if exists? {
            break;
        }
        let Some(name) = current.file_name() else {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("path has no existing prefix: {}", path.display()),
            ));
        };
        missing.push(name.to_os_string());
        if !current.pop() {
            return Err(Error::new(
                ErrorKind::NotFound,
                format!("path has no existing prefix: {}", path.display()),
            ));
        }
    }
    budget.check_deadline()?;
    let canonical_result = fs::canonicalize(current);
    budget.check_deadline()?;
    let mut canonical = canonical_result?;
    for component in missing.into_iter().rev() {
        canonical.push(component);
    }
    Ok(canonical)
}

/// Ensures that the directory at `path` exists.
///
/// # Parameters
/// - `path`: Directory path to create.
///
/// # Errors
/// Returns an I/O error when the directory or one of its ancestors cannot be
/// created.
pub(crate) fn ensure_dir_path(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
}

/// Ensures that the parent directory of `path` exists.
///
/// # Parameters
/// - `path`: File path whose parent directory should be created.
///
/// # Errors
/// Returns an I/O error when the parent directory or one of its ancestors
/// cannot be created.
pub(crate) fn ensure_parent_path(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_dir_path(parent)?;
    }
    Ok(())
}

/// Ensures the parent directory of `path` and records directories whose parent
/// entries require synchronization.
///
/// Only directories created by this call are returned for synchronization.
///
/// # Parameters
/// - `path`: File path whose parent directory should be created.
///
/// # Returns
/// Directories created by this call, ordered from shallowest to deepest.
///
/// # Errors
/// Returns an I/O error when a parent component cannot be inspected or
/// created, or an existing component is not a directory.
#[cfg(test)]
pub(crate) fn ensure_parent_path_with_sync_dirs(path: &Path) -> Result<Vec<PathBuf>> {
    ensure_parent_path_with_sync_dirs_and_progress(path).map_err(|(error, _)| error)
}

/// Ensures parent directories and retains only directories created by this
/// call, including partial progress when a later component cannot be created.
///
/// The returned progress remains available when a later directory creation
/// fails, allowing the caller to report partial effects without inferring
/// ownership from path existence.
///
/// # Parameters
/// - `path`: Target whose parent hierarchy should be prepared.
///
/// # Returns
/// The paths of parent directories created by this call, in creation order.
///
/// # Errors
/// Returns the creation error and the successfully created prefix.
pub(crate) fn ensure_parent_path_with_sync_dirs_and_progress(
    path: &Path,
) -> std::result::Result<Vec<PathBuf>, (Error, Vec<PathBuf>)> {
    let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) else {
        return Ok(Vec::new());
    };
    let mut missing = Vec::new();
    let mut current = parent;
    loop {
        match fs::metadata(current) {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) => {
                return Err((
                    Error::new(
                        ErrorKind::AlreadyExists,
                        format!("parent path component is not a directory: {}", current.display()),
                    ),
                    Vec::new(),
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                missing.push(current.to_path_buf());
            }
            Err(error) => return Err((error, Vec::new())),
        }
        match current.parent() {
            Some(next) if !next.as_os_str().is_empty() => current = next,
            _ => break,
        }
    }

    missing.reverse();
    let mut created = Vec::new();
    for directory in missing {
        match fs::create_dir(&directory) {
            Ok(()) => {
                created.push(directory);
                #[cfg(feature = "test-support")]
                if crate::local::take_test_support_for_path("host-atomic-parent-after-create", path) {
                    return Err((Error::other("injected failure after host parent creation"), created));
                }
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                if !fs::metadata(&directory).is_ok_and(|metadata| metadata.is_dir()) {
                    return Err((error, created));
                }
            }
            Err(error) => return Err((error, created)),
        }
    }
    Ok(created)
}

/// Creates missing parent components with a deadline check between native
/// inspections and each individual directory creation. Progress contains only
/// directories this call successfully created.
///
/// # Parameters
/// - `path`: Destination path whose parent components may need creation.
/// - `budget`: Copy budget checked between inspections and creations.
///
/// # Returns
/// Returns created parent paths, or the error and paths created before it.
pub(crate) fn ensure_parent_path_with_budget(
    path: &Path,
    budget: &crate::local::CopyBudget,
) -> std::result::Result<Vec<PathBuf>, (Error, Vec<PathBuf>)> {
    let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) else {
        return Ok(Vec::new());
    };
    let mut missing = Vec::new();
    let mut current = parent;
    loop {
        budget
            .check_deadline_with_test_fault("host-copy-parent-preflight-before-inspection")
            .map_err(|error| (error, Vec::new()))?;
        let metadata = fs::metadata(current);
        budget
            .check_deadline_with_test_fault("host-copy-parent-preflight-after-inspection")
            .map_err(|error| (error, Vec::new()))?;
        match metadata {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) => {
                return Err((
                    Error::new(ErrorKind::AlreadyExists, "copy parent component is not a directory"),
                    Vec::new(),
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => missing.push(current.to_path_buf()),
            Err(error) => return Err((error, Vec::new())),
        }
        let Some(next) = current.parent().filter(|next| !next.as_os_str().is_empty()) else {
            break;
        };
        current = next;
    }
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyParentPreflightComplete,
    );
    budget
        .check_deadline_with_test_fault("host-copy-parent-before-create")
        .map_err(|error| (error, Vec::new()))?;
    missing.reverse();
    let mut created = Vec::new();
    for directory in &missing {
        budget.check_deadline().map_err(|error| (error, created.clone()))?;
        let creation = fs::create_dir(directory);
        if creation.is_ok() {
            created.push(directory.clone());
        }
        budget
            .check_deadline_with_test_fault("host-copy-parent-after-first-create")
            .map_err(|error| (error, created.clone()))?;
        match creation {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let metadata = fs::metadata(directory);
                budget
                    .check_deadline_with_test_fault("host-copy-parent-preflight-after-inspection")
                    .map_err(|error| (error, created.clone()))?;
                if !metadata.is_ok_and(|metadata| metadata.is_dir()) {
                    return Err((error, created));
                }
            }
            Err(error) => return Err((error, created)),
        }
        #[cfg(test)]
        if created.last().is_some_and(|created_path| created_path == directory) {
            crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
                crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyParentCreated,
            );
        }
    }
    Ok(created)
}

/// Adds path context to an I/O error while preserving its kind and source.
///
/// # Parameters
/// - `error`: Original I/O error.
/// - `operation`: Operation that failed.
/// - `path`: Path involved in the operation.
///
/// # Returns
/// A new I/O error with the same [`ErrorKind`] and a more descriptive message.
#[must_use]
pub(crate) fn add_path_context(error: Error, operation: &'static str, path: &Path) -> Error {
    Error::new(error.kind(), PathIoError::new(operation, path, error))
}

/// Removes all children from a directory while keeping the directory itself.
///
/// # Parameters
/// - `path`: Directory path to clean.
///
/// # Errors
/// Returns an I/O error when `path` is not a directory, cannot be read, or a
/// child cannot be removed.
#[allow(dead_code)]
pub(crate) fn clean_dir_path(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("path is not a directory: {}", path.display()),
        ));
    }
    for entry in fs::read_dir(path)? {
        remove_any_path(&entry?.path())?;
    }
    Ok(())
}

/// Removes a path regardless of whether it is a file, directory, or symlink.
///
/// # Parameters
/// - `path`: Path to remove.
///
/// # Errors
/// Returns an I/O error when `path` cannot be inspected or removed.
#[allow(dead_code)]
pub(crate) fn remove_any_path(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        #[cfg(windows)]
        if metadata.file_type().is_symlink_dir() {
            return remove_directory_symlink(path);
        }
        fs::remove_file(path)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod deadline_tests {
    use std::io::ErrorKind;

    use super::ensure_parent_path_with_budget;
    use crate::LocalCopyDirOptions;
    use crate::local::CopyBudget;

    #[test]
    fn test_parent_metadata_timeout_precedes_non_directory_error() {
        let fixture = tempfile::tempdir().expect("fixture");
        let parent = fixture.path().join("file");
        std::fs::write(&parent, b"not a directory").expect("parent file");
        let target = parent.join("target");
        let _fault = crate::test_support::install_test_fault(
            "host-copy-parent-preflight-after-inspection",
        )
        .expect("fault should install");
        let budget = CopyBudget::new(LocalCopyDirOptions::new());

        let (error, created) = ensure_parent_path_with_budget(&target, &budget)
            .expect_err("timeout after metadata must precede non-directory interpretation");

        assert_eq!(ErrorKind::TimedOut, error.kind());
        assert!(created.is_empty());
    }
}
