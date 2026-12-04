// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Private path resolution, preparation, and cleanup operations.

use std::ffi::OsString;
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
#[cfg(feature = "digest")]
use super::parent_creation_error::ParentCreationError;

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

/// Removes the owned parent-progress wrapper while retaining native error data.
///
/// Ordinary I/O errors are returned unchanged with no confirmed progress.
///
/// # Parameters
///
/// - `error`: Native I/O failure returned by a parent-aware operation.
///
/// # Returns
///
/// The original I/O error and whether this call created a parent directory.
#[cfg(feature = "digest")]
pub(crate) fn into_parent_creation_progress(error: Error) -> (Error, bool) {
    let contains_parent_progress = error
        .get_ref()
        .and_then(|source| source.downcast_ref::<ParentCreationError>())
        .is_some();
    if !contains_parent_progress {
        return (error, false);
    }

    let source = error
        .into_inner()
        .expect("a recognized ParentCreationError is stored as the I/O error source");
    let parent_error = source
        .downcast::<ParentCreationError>()
        .expect("the owned I/O error source remains the recognized ParentCreationError");
    parent_error.into_parts()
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
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support("host-sync-parent-created-after-preflight")
            && let Err(error) = fs::create_dir(&directory)
        {
            return Err((error, created.clone()));
        }
        match fs::create_dir(&directory) {
            Ok(()) => {
                created.push(directory);
                #[cfg(feature = "test-support")]
                if crate::local::take_test_support_for_path("host-atomic-parent-after-create", path) {
                    return Err((Error::other("injected failure after host parent creation"), created));
                }
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let metadata_is_directory = match fs::metadata(&directory) {
                    Ok(metadata) => metadata.is_dir(),
                    Err(_) => false,
                };
                if !metadata_is_directory {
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
        #[cfg(feature = "test-support")]
        if crate::local::take_repeated_test_support("host-copy-parent-created-after-preflight")
            && let Err(error) = fs::create_dir(directory)
        {
            return Err((error, created.clone()));
        }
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
                let post_race_deadline = budget.check_deadline();
                if let Err(error) = post_race_deadline {
                    return Err((error, created.clone()));
                }
                #[cfg(feature = "test-support")]
                let post_inspection_deadline =
                    if crate::local::take_repeated_test_support("host-copy-parent-created-after-preflight") {
                        Err(Error::new(ErrorKind::TimedOut, "local copy deadline exceeded"))
                    } else {
                        budget.check_deadline_with_test_fault("host-copy-parent-preflight-after-inspection")
                    };
                #[cfg(not(feature = "test-support"))]
                let post_inspection_deadline =
                    budget.check_deadline_with_test_fault("host-copy-parent-preflight-after-inspection");
                post_inspection_deadline.map_err(|error| (error, created.clone()))?;
                let metadata_is_directory = match metadata {
                    Ok(metadata) => metadata.is_dir(),
                    Err(_) => false,
                };
                if !metadata_is_directory {
                    return Err((error, created));
                }
            }
            Err(error) => return Err((error, created)),
        }
        #[cfg(test)]
        if matches!(created.last(), Some(created_path) if created_path == directory) {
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
    fn test_parent_preflight_timeout_precedes_metadata_inspection() {
        let fixture = tempfile::tempdir().expect("fixture");
        let target = fixture.path().join("missing").join("target");
        let _fault = crate::test_support::install_test_fault("host-copy-parent-preflight-before-inspection")
            .expect("fault should install");
        let budget = CopyBudget::new(LocalCopyDirOptions::new());

        let (error, created) = ensure_parent_path_with_budget(&target, &budget)
            .expect_err("preflight timeout should stop before inspecting the parent");

        assert_eq!(ErrorKind::TimedOut, error.kind());
        assert!(created.is_empty());
        assert!(!fixture.path().join("missing").exists());
    }

    #[test]
    fn test_parent_creation_timeout_reports_confirmed_directory() {
        let fixture = tempfile::tempdir().expect("fixture");
        let parent = fixture.path().join("created");
        let target = parent.join("target");
        let _fault = crate::test_support::install_test_fault("host-copy-parent-after-first-create")
            .expect("fault should install");
        let budget = CopyBudget::new(LocalCopyDirOptions::new());

        let (error, created) = ensure_parent_path_with_budget(&target, &budget)
            .expect_err("timeout after creation should preserve the native failure");

        assert_eq!(ErrorKind::TimedOut, error.kind());
        assert_eq!(
            created.iter().map(std::path::PathBuf::as_path).collect::<Vec<_>>(),
            [parent.as_path()]
        );
        assert!(parent.is_dir(), "confirmed directory creation should remain visible");
    }

    #[test]
    fn test_parent_metadata_timeout_precedes_non_directory_error() {
        let fixture = tempfile::tempdir().expect("fixture");
        let parent = fixture.path().join("file");
        std::fs::write(&parent, b"not a directory").expect("parent file");
        let target = parent.join("target");
        let _fault = crate::test_support::install_test_fault("host-copy-parent-preflight-after-inspection")
            .expect("fault should install");
        let budget = CopyBudget::new(LocalCopyDirOptions::new());

        let (error, created) = ensure_parent_path_with_budget(&target, &budget)
            .expect_err("timeout after metadata must precede non-directory interpretation");

        assert_eq!(ErrorKind::TimedOut, error.kind());
        assert!(created.is_empty());
    }
}

#[cfg(all(test, feature = "digest"))]
mod parent_creation_progress_tests {
    use std::io::Error;

    use super::error_created_parent;
    use super::into_parent_creation_progress;
    use super::with_parent_creation_progress;

    #[test]
    fn test_parent_creation_progress_marks_only_confirmed_changes() {
        let unchanged = with_parent_creation_progress(Error::other("native failure"), false);
        assert!(!error_created_parent(&unchanged));
        assert_eq!("native failure", unchanged.to_string());

        let changed = with_parent_creation_progress(Error::other("native failure"), true);
        assert!(error_created_parent(&changed));
        assert_eq!("native failure", changed.to_string());
        assert_eq!(
            "native failure",
            std::error::Error::source(&changed)
                .expect("wrapped error should retain the native source")
                .to_string()
        );
    }

    #[test]
    fn test_unwrap_parent_creation_progress_restores_owned_native_error() {
        let original = Error::from_raw_os_error(36);
        let wrapped = with_parent_creation_progress(original, true);

        let (error, created) = into_parent_creation_progress(wrapped);

        assert!(created);
        assert_eq!(Some(36), error.raw_os_error());
    }

    #[test]
    fn test_unwrap_parent_creation_progress_leaves_ordinary_error_unchanged() {
        let original = Error::from_raw_os_error(13);

        let (error, created) = into_parent_creation_progress(original);

        assert!(!created);
        assert_eq!(Some(13), error.raw_os_error());
    }
}

#[cfg(test)]
mod path_management_tests {
    use super::clean_dir_path;
    use super::ensure_dir_path;
    use super::ensure_parent_path;
    use super::ensure_parent_path_with_sync_dirs;
    use super::remove_any_path;

    #[test]
    fn test_parent_creation_failure_does_not_claim_created_directories() {
        let fixture = tempfile::tempdir().expect("fixture should be created");
        let parent = fixture.path().join("not-a-directory");
        std::fs::write(&parent, b"file").expect("parent file should be created");
        let target = parent.join("payload");

        let error =
            ensure_parent_path_with_sync_dirs(&target).expect_err("a file cannot be used as a parent directory");

        assert_eq!(std::io::ErrorKind::AlreadyExists, error.kind());
        assert_eq!(
            b"file",
            std::fs::read(parent).expect("parent file should remain").as_slice()
        );

        #[cfg(feature = "test-support")]
        {
            let raced_root = fixture.path().join("raced-parent");
            let raced_parent = raced_root.join("nested");
            let raced_target = raced_parent.join("payload");
            let _race = crate::local::install_test_fault_repeated("host-copy-parent-created-after-preflight", 1)
                .expect("race should install");
            let budget = crate::local::CopyBudget::new(crate::LocalCopyDirOptions::new());
            let created = super::ensure_parent_path_with_budget(&raced_target, &budget)
                .expect("a concurrently created directory should be accepted");
            assert_eq!(
                created,
                vec![raced_parent.clone()],
                "the helper must claim only the nested directory it created itself"
            );
            assert!(raced_root.is_dir(), "the externally created parent should remain");
            assert!(raced_parent.is_dir());
            drop(_race);

            let timed_parent = fixture.path().join("timed-race-parent");
            let timed_target = timed_parent.join("payload");
            let _race_and_timeout =
                crate::local::install_test_fault_repeated("host-copy-parent-created-after-preflight", 2)
                    .expect("race and post-inspection timeout should install");
            let budget = crate::local::CopyBudget::new(crate::LocalCopyDirOptions::new());
            let (error, created) = super::ensure_parent_path_with_budget(&timed_target, &budget)
                .expect_err("deadline after race inspection should be returned");
            assert_eq!(std::io::ErrorKind::TimedOut, error.kind());
            assert!(
                created.is_empty(),
                "external creation must not be reported as local progress"
            );
            assert!(timed_parent.is_dir());
            drop(_race_and_timeout);

            let sync_parent = fixture.path().join("sync-race-parent");
            let sync_target = sync_parent.join("payload");
            let _sync_race = crate::test_support::install_test_fault("host-sync-parent-created-after-preflight")
                .expect("sync race should install");
            let created = ensure_parent_path_with_sync_dirs(&sync_target)
                .expect("sync helper should accept a concurrently created directory");
            assert!(created.is_empty(), "sync helper must not claim external creation");
            assert!(sync_parent.is_dir());
        }
    }

    #[test]
    fn test_path_creation_and_cleanup_helpers() {
        let fixture = tempfile::tempdir().expect("fixture should be created");
        let nested = fixture.path().join("nested").join("directory");
        ensure_dir_path(&nested).expect("nested directory should be created");

        let target = nested.join("target");
        ensure_parent_path(&target).expect("target parent should exist");
        std::fs::write(&target, b"temporary").expect("target should be written");
        clean_dir_path(&nested).expect("nested directory should be emptied");
        assert_eq!(
            0,
            std::fs::read_dir(&nested)
                .expect("nested directory should remain")
                .count()
        );

        let removable = fixture.path().join("removable");
        std::fs::write(&removable, b"temporary").expect("removable file should be written");
        remove_any_path(&removable).expect("file should be removed");
        assert!(!removable.exists());
    }
}
