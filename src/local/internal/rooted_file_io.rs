// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Unix descriptor-relative rooted ordinary-file operations.
// Inline tests cover contracts that require this module's restricted access.

use std::ffi::CString;
use std::ffi::OsStr;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;

use super::io_result_context::with_path_context;
use super::path_operations::add_path_context;
use super::rooted_io_result::missing_rooted_entry;
use super::rooted_io_result::normalize_mkdirat_result;
use super::rooted_io_result::normalize_opened_directory_metadata;
use super::rooted_io_result::normalize_opened_regular_file_metadata;
use super::rooted_parent::RootedParent;
use super::rooted_parent_mode::RootedParentMode;
use super::unix_nonblocking::clear_nonblocking;
use super::unix_nonblocking::open_with_nonblocking_retry;
use crate::LocalRelativePath;
use crate::read;
use crate::write;

/// Opens a directory handle for a root path using ordinary final-link
/// semantics exactly once during construction.
///
/// # Parameters
///
/// * `path` - Absolute diagnostic path to open and anchor.
///
/// # Returns
///
/// An open directory descriptor used as rooted authority.
///
/// # Errors
///
/// Returns a contextual I/O error when the resolved path is missing, is not a
/// directory, or cannot be opened.
#[inline]
pub(crate) fn open_root_directory(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC);
    let directory = options
        .open(path)
        .map_err(|error| add_path_context(error, "open root directory", path))?;
    verify_opened_directory(&directory, "inspect root directory", path)
        .map_err(|error| {
            if error.kind() == ErrorKind::InvalidInput {
                Error::new(ErrorKind::NotADirectory, error)
            } else {
                error
            }
        })
        .map(|()| directory)
}

/// Reads metadata for a final rooted entry without following a symbolic link.
///
/// The traversal opens every parent through directory descriptors before using
/// `fstatat` with `AT_SYMLINK_NOFOLLOW` for the final entry. It therefore
/// preserves the rooted authority while observing directories, links, and
/// special files without opening them as regular files.
///
/// # Parameters
///
/// * `root` - Open directory descriptor that authorizes the lookup.
/// * `diagnostic_root` - Path used only to contextualize I/O errors.
/// * `path` - Validated non-empty relative entry path.
///
/// # Returns
///
/// The initialized native `stat` structure for the final entry.
///
/// # Errors
///
/// Returns a contextual I/O error when a parent cannot be securely traversed
/// or when the final entry cannot be inspected.
pub(crate) fn read_rooted_symlink_metadata(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
) -> Result<libc::stat> {
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::record_native_metadata();
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _parent_dirs_to_sync) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?
            .into_parts();
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the live parent descriptor and final component remain valid for
    // the duration of this non-retaining call, and `status` provides writable
    // storage for the complete kernel result.
    let result = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            status.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result == -1 {
        return Err(add_path_context(
            Error::last_os_error(),
            "inspect rooted entry",
            &diagnostic_path,
        ));
    }
    // SAFETY: a successful `fstatat` fully initializes `status`.
    Ok(unsafe { status.assume_init() })
}

/// Reads one child entry relative to an already-opened directory descriptor.
///
/// This primitive is intentionally limited to one component. It is used by
/// the rooted resolution cursor so a deep path is not repeatedly traversed
/// from the root descriptor.
/// `name` must be one validated component without NUL or path separators.
/// Returns native no-follow metadata errors; an interior NUL violates the
/// caller invariant and panics during conversion.
///
/// # Parameters
///
/// * `root` - Open directory descriptor that authorizes the lookup.
/// * `name` - One validated child component to inspect without following links.
///
/// # Returns
///
/// The native metadata for the child entry.
///
/// # Errors
///
/// Returns the operating-system error reported by `fstatat`.
///
/// # Panics
///
/// Panics if `name` contains an interior NUL despite the validated-component
/// invariant.
pub(crate) fn read_rooted_component_metadata(root: &File, name: &OsStr) -> Result<libc::stat> {
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::record_native_metadata();
    let name = component_c_string(name);
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `status` is writable storage and the descriptor/name remain live
    // for this non-retaining syscall.
    let result = unsafe {
        libc::fstatat(
            root.as_raw_fd(),
            name.as_ptr(),
            status.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result == -1 {
        return Err(Error::last_os_error());
    }
    // SAFETY: successful `fstatat` initialized the complete structure.
    Ok(unsafe { status.assume_init() })
}

/// Opens one child directory relative to an already-opened directory
/// descriptor without following a symbolic link.
///
/// `name` has the same validated-component requirement as
/// [`read_rooted_component_metadata`]. Returns native open or metadata errors,
/// or `InvalidInput` when the opened handle is not a directory.
///
/// # Parameters
///
/// * `root` - Open directory descriptor that authorizes the lookup.
/// * `name` - One validated child component to open without following links.
///
/// # Returns
///
/// An open handle for the verified child directory.
///
/// # Errors
///
/// Returns native open or metadata errors, or `InvalidInput` if the child is
/// not a directory.
pub(crate) fn open_rooted_component_directory(root: &File, name: &OsStr) -> Result<File> {
    let directory = open_directory_at(root, name)?;
    verify_opened_directory(
        &directory,
        "inspect rooted resolution directory",
        Path::new(name),
    )?;
    Ok(directory)
}

/// Opens a native file reader relative to an anchored root descriptor.
///
/// Requires a regular final entry and opens it without following links.
/// Returns traversal, type, open, or descriptor-configuration errors. A
/// positive retry timeout bounds nonblocking-open retries; the returned
/// handle is restored to blocking mode.
///
/// # Parameters
///
/// * `root` - Open directory descriptor that authorizes the lookup.
/// * `diagnostic_root` - Path used only to contextualize I/O errors.
/// * `path` - Validated non-empty relative path to the regular file.
/// * `options` - Reader configuration, including its nonblocking retry timeout.
///
/// # Returns
///
/// An owned blocking-mode handle for the opened regular file.
///
/// # Errors
///
/// Returns a contextual error when traversal, type validation, opening, or
/// descriptor normalization fails.
pub(crate) fn open_rooted_native_reader(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    options: &read::OpenOptions,
) -> Result<File> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _parent_dirs_to_sync) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?
            .into_parts();
    reject_existing_non_file(&parent, &name, &diagnostic_path)?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    let file = rooted_open_result(
        open_with_nonblocking_retry(options.open_retry_timeout(), || {
            open_file_at(&parent, &name, flags, 0)
        }),
        "open rooted native file reader",
        &diagnostic_path,
    )?;
    prepare_opened_rooted_regular_file(
        &file,
        "restore blocking rooted native file reader",
        &diagnostic_path,
    )?;
    Ok(file)
}

/// Opens a native file writer relative to an anchored root descriptor.
///
/// Applies the requested create/append mode without following final links.
/// Truncation occurs only after validating the opened regular-file handle.
/// Returns traversal, type, open, descriptor-configuration, or truncation
/// errors. Created parents or a newly created file can remain after failure.
/// A positive retry timeout bounds nonblocking-open retries.
///
/// # Parameters
///
/// * `root` - Open directory descriptor that authorizes the lookup.
/// * `diagnostic_root` - Path used only to contextualize I/O errors.
/// * `path` - Validated non-empty relative target path.
/// * `options` - Writer mode, parent-creation policy, and retry timeout.
///
/// # Returns
///
/// An owned blocking-mode handle for the opened regular file.
///
/// # Errors
///
/// Returns a contextual error when traversal, type validation, opening,
/// descriptor normalization, or requested truncation fails.
pub(crate) fn open_rooted_native_writer(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    options: &write::OpenOptions,
) -> Result<File> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let parent_mode = if options.creates_parents() {
        RootedParentMode::CreateMissing
    } else {
        RootedParentMode::OpenExisting
    };
    let (parent, name, _parent_dirs_to_sync) =
        open_rooted_parent(root, &diagnostic_path, path, parent_mode)?.into_parts();
    reject_existing_non_file(&parent, &name, &diagnostic_path)?;
    let mode = options.mode();
    let should_truncate = mode == write::Mode::CreateOrTruncate;
    let mut flags = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
    match mode {
        write::Mode::OpenExistingAtStart => flags |= libc::O_WRONLY,
        write::Mode::CreateNew => flags |= libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        write::Mode::CreateOrTruncate => flags |= libc::O_WRONLY | libc::O_CREAT,
        write::Mode::AppendExisting => flags |= libc::O_WRONLY | libc::O_APPEND,
        write::Mode::AppendOrCreate => {
            flags |= libc::O_WRONLY | libc::O_APPEND | libc::O_CREAT;
        }
    }
    let file = rooted_open_result(
        open_with_nonblocking_retry(options.open_retry_timeout(), || {
            open_file_at(&parent, &name, flags, 0o600)
        }),
        "open rooted native file writer",
        &diagnostic_path,
    )?;
    prepare_opened_rooted_regular_file(
        &file,
        "restore blocking rooted native file writer",
        &diagnostic_path,
    )?;
    if should_truncate {
        with_path_context(
            file.set_len(0),
            "truncate opened rooted native file writer",
            &diagnostic_path,
        )?;
    }
    Ok(file)
}

/// Synchronizes the parent directory of a rooted descendant.
///
/// The parent is reopened solely through the root descriptor, so the
/// synchronization remains within the established rooted authority.
///
/// # Parameters
///
/// * `root` - Open directory descriptor that authorizes the lookup.
/// * `diagnostic_root` - Path used only to contextualize I/O errors.
/// * `path` - Validated non-empty relative path whose parent directory is
///   synchronized.
///
/// # Returns
///
/// `Ok(())` after synchronizing the parent directory.
///
/// # Errors
///
/// Returns an error when the parent cannot be opened securely or synchronized.
pub(crate) fn sync_rooted_parent(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
) -> Result<()> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, _name, _parent_dirs_to_sync) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?
            .into_parts();
    with_path_context(
        parent.sync_all(),
        "synchronize rooted parent directory",
        &diagnostic_path,
    )
}

/// Opens the destination parent by traversing only from `root`.
///
/// # Parameters
///
/// * `root` - Open root directory authority.
/// * `diagnostic_path` - Full diagnostic target path.
/// * `path` - Validated relative target path.
/// * `mode` - Missing-parent creation and durability-tracking behavior.
///
/// # Returns
///
/// The open parent directory, final entry name, and ancestor descriptors whose
/// newly created child entries require synchronization.
///
/// # Errors
///
/// Returns a contextual error when a parent cannot be cloned, created, opened
/// without following a link, or verified as a directory.
///
/// # Panics
///
/// Panics if `path` violates the validated relative-path invariant and has no
/// final component.
pub(in crate::local) fn open_rooted_parent(
    root: &File,
    diagnostic_path: &Path,
    path: &LocalRelativePath,
    mode: RootedParentMode,
) -> Result<RootedParent> {
    let mut created_parent = false;
    let result = (|| {
        let final_name = path
            .as_path()
            .file_name()
            .expect("validated relative paths always have a final component");
        let final_name = component_c_string(final_name);
        let mut directory =
            with_path_context(root.try_clone(), "clone root directory", diagnostic_path)?;
        let parent = path.as_path().parent().unwrap_or(Path::new(""));
        let mut diagnostic_root = diagnostic_path.to_path_buf();
        for _ in path.as_path().components() {
            let _ = diagnostic_root.pop();
        }
        let mut traversed = PathBuf::new();
        let mut parent_dirs_to_sync = Vec::new();
        for component in parent.components() {
            let name = component.as_os_str();
            traversed.push(name);
            let component_path = diagnostic_root.join(&traversed);
            directory = match open_directory_at(&directory, name) {
                Ok(next) => next,
                Err(error) if mode.creates_missing() && error.kind() == ErrorKind::NotFound => {
                    let parent_to_sync = if mode.tracks_sync() {
                        Some(with_path_context(
                            directory.try_clone(),
                            "clone rooted parent for synchronization",
                            &component_path,
                        )?)
                    } else {
                        None
                    };
                    let created = create_directory_at(&directory, name, &component_path)?;
                    created_parent |= created;
                    if created {
                        parent_dirs_to_sync.extend(parent_to_sync);
                    }
                    #[cfg(feature = "test-support")]
                    if created_parent
                        && crate::local::take_test_support_for_path(
                            "rooted-parent-after-create",
                            diagnostic_path,
                        )
                    {
                        return Err(Error::other(
                            "injected failure after rooted parent creation",
                        ));
                    }
                    rooted_open_result(
                        open_directory_at(&directory, name),
                        "open created rooted directory",
                        &component_path,
                    )?
                }
                Err(error) => {
                    return Err(rooted_open_error(
                        error,
                        "open rooted directory component",
                        &component_path,
                    ));
                }
            };
            verify_opened_directory(
                &directory,
                "inspect rooted directory component",
                &component_path,
            )?;
        }
        Ok(RootedParent::new(
            directory,
            final_name,
            parent_dirs_to_sync,
            created_parent,
        ))
    })();
    result.map_err(|error| {
        if created_parent {
            super::rooted_parent_creation_error::RootedParentCreationError::wrap(error)
        } else {
            error
        }
    })
}

/// Opens one no-follow directory entry relative to `parent`.
///
/// # Parameters
///
/// * `parent` - Open parent directory descriptor.
/// * `name` - Single child component to open.
///
/// # Returns
///
/// An owned child directory handle.
///
/// # Errors
///
/// Returns the operating-system error reported by `openat`.
///
/// # Panics
///
/// Panics if `name` violates the validated-component invariant by containing
/// an interior NUL.
#[inline]
fn open_directory_at(parent: &File, name: &OsStr) -> Result<File> {
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::record_native_directory_open();
    let name = component_c_string(name);
    open_file_at(
        parent,
        &name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )
}

/// Creates one private directory entry relative to `parent`.
///
/// # Parameters
///
/// * `parent` - The open parent-directory handle used by `mkdirat`.
/// * `name` - The single native path component to create.
/// * `diagnostic_path` - The path attached to a creation error.
///
/// # Returns
///
/// `Ok(())` after creating the directory or observing that it already exists.
///
/// # Errors
///
/// Returns a contextual operating-system error when `mkdirat` fails for a
/// reason other than an existing entry.
///
/// # Panics
///
/// Panics if `name` violates the validated-component invariant by containing
/// an interior NUL.
#[inline]
/// Creates one child directory relative to an opened parent handle.
///
/// Existing-directory races return `false`; `true` means this call's
/// `mkdirat` succeeded and created the entry.
///
/// # Parameters
///
/// * `parent` is the opened directory containing the child.
/// * `name` is the validated child name.
/// * `diagnostic_path` identifies the child in any returned error.
///
/// # Returns
///
/// Whether this operation created the child directory.
///
/// # Errors
///
/// Returns path-contextualized native creation errors.
fn create_directory_at(parent: &File, name: &OsStr, diagnostic_path: &Path) -> Result<bool> {
    let name = component_c_string(name);
    #[cfg(feature = "test-support")]
    if crate::local::take_test_support_for_path("rooted-mkdir-error", diagnostic_path) {
        return Err(add_path_context(
            crate::local::test_fault_error(),
            "create rooted directory",
            diagnostic_path,
        ));
    }
    // SAFETY: the parent descriptor and NUL-terminated component remain live;
    // `mkdirat` does not retain either value.
    let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
    normalize_mkdirat_result(result, diagnostic_path)
}

/// Opens one entry relative to an open directory descriptor.
///
/// # Parameters
///
/// * `parent` - Open parent directory descriptor.
/// * `name` - NUL-terminated single entry name.
/// * `flags` - Native `openat` flags.
/// * `mode` - Creation permissions used when `O_CREAT` is present.
///
/// # Returns
///
/// An owned file handle for the opened entry.
///
/// # Errors
///
/// Returns the operating-system error reported by `openat`.
pub(super) fn open_file_at(
    parent: &File,
    name: &CString,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> Result<File> {
    // SAFETY: the parent descriptor and component string remain live for the
    // call. A successful descriptor is transferred immediately into `File`.
    // Variadic integer arguments require default C promotion. This cast is a
    // no-op on Linux and promotes narrower `mode_t` definitions on macOS.
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags,
            libc::c_uint::from(mode),
        )
    };
    if descriptor == -1 {
        return Err(Error::last_os_error());
    }
    // SAFETY: `openat` returned a new owned descriptor that has not been
    // wrapped elsewhere.
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

/// Rejects an existing final entry unless it is a regular file.
///
/// # Parameters
///
/// * `parent` - Open destination parent descriptor.
/// * `name` - Final entry name.
/// * `diagnostic_path` - Path used only for error context.
///
/// # Errors
///
/// Returns `InvalidInput` for stable links and non-files, or a contextual
/// inspection error other than `NotFound`.
fn reject_existing_non_file(parent: &File, name: &CString, diagnostic_path: &Path) -> Result<()> {
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `status` points to writable storage, and the live parent and name
    // values remain valid for this non-retaining call.
    let result = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            status.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result == -1 {
        return missing_rooted_entry(Error::last_os_error(), diagnostic_path);
    }
    // SAFETY: successful `fstatat` initialized the complete `stat` value.
    let status = unsafe { status.assume_init() };
    if !super::unix_stat::is_regular_file_mode(status.st_mode) {
        return Err(rooted_type_error(diagnostic_path, "regular file"));
    }
    Ok(())
}

/// Verifies that an opened handle is a directory.
///
/// # Parameters
///
/// * `directory` - The open handle to inspect.
/// * `operation` - The operation label attached to metadata errors.
/// * `diagnostic_path` - The path attached to errors and type diagnostics.
///
/// # Returns
///
/// `Ok(())` when the open handle refers to a directory.
///
/// # Errors
///
/// Returns a contextual metadata error or `InvalidInput` for a non-directory.
#[inline]
fn verify_opened_directory(
    directory: &File,
    operation: &'static str,
    diagnostic_path: &Path,
) -> Result<()> {
    normalize_opened_directory_metadata(directory.metadata(), operation, diagnostic_path)
}

/// Verifies an opened rooted file and restores blocking behavior.
///
/// # Parameters
///
/// * `file` - The opened rooted file handle to inspect and normalize.
/// * `restore_operation` - The operation label attached to descriptor errors.
/// * `diagnostic_path` - The path attached to metadata and descriptor errors.
///
/// # Returns
///
/// `Ok(())` after a regular file handle has been verified and normalized to
/// blocking mode.
///
/// # Errors
///
/// Returns a contextual metadata or descriptor error, or `InvalidInput` for a
/// non-regular handle.
#[inline]
fn prepare_opened_rooted_regular_file(
    file: &File,
    restore_operation: &'static str,
    diagnostic_path: &Path,
) -> Result<()> {
    normalize_opened_regular_file_metadata(file.metadata(), diagnostic_path).and_then(|()| {
        with_path_context(
            clear_nonblocking(file.as_raw_fd()),
            restore_operation,
            diagnostic_path,
        )
    })
}

/// Converts a validated normal component to a native C string.
///
/// # Parameters
///
/// * `component` - Single validated path component.
///
/// # Returns
///
/// A NUL-terminated native component.
///
/// # Panics
///
/// Panics if the validated component unexpectedly contains an interior NUL.
#[must_use]
#[inline]
fn component_c_string(component: &OsStr) -> CString {
    CString::new(component.as_bytes()).expect("LocalRelativePath guarantees components without NUL")
}

/// Adds rooted-open normalization and path context to an open result.
///
/// # Type Parameters
///
/// * `T` - The successful value carried through unchanged.
///
/// # Parameters
///
/// * `result` - The rooted-open result to return or normalize.
/// * `operation` - The operation description attached to an error.
/// * `path` - The diagnostic path attached to an error.
///
/// # Returns
///
/// The original success value, or a normalized and contextualized error.
///
/// # Errors
///
/// Returns a contextual error when `result` is `Err`, normalizing stable link
/// and wrong-directory failures to `InvalidInput`.
#[inline]
fn rooted_open_result<T>(result: Result<T>, operation: &'static str, path: &Path) -> Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => Err(rooted_open_error(error, operation, path)),
    }
}

/// Normalizes link and wrong-directory open failures to `InvalidInput`.
///
/// # Parameters
///
/// * `error` - Native open error to contextualize.
/// * `operation` - Human-readable operation description.
/// * `path` - Diagnostic path associated with the operation.
///
/// # Returns
///
/// A contextual error preserving ordinary kinds and making link denial
/// deterministic across Unix implementations.
#[must_use]
fn rooted_open_error(error: Error, operation: &'static str, path: &Path) -> Error {
    let error = match error.raw_os_error() {
        Some(code) if code == libc::ELOOP || code == libc::ENOTDIR => {
            Error::new(ErrorKind::InvalidInput, error)
        }
        _ => error,
    };
    add_path_context(error, operation, path)
}

/// Creates the canonical error for a rooted resource of the wrong type.
///
/// # Parameters
///
/// * `path` - Diagnostic path for the rejected entry.
/// * `expected` - Expected resource type description.
///
/// # Returns
///
/// An invalid-input error naming the required type.
#[must_use]
#[inline]
pub(super) fn rooted_type_error(path: &Path, expected: &str) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        format!("rooted path is not a {expected}: {}", path.display(),),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::open_root_directory;
    use super::rooted_type_error;
    use super::sync_rooted_parent;
    use crate::local::LocalRelativePath;

    #[test]
    fn test_rooted_parent_sync_and_type_error_preserve_native_contracts() {
        let directory = tempdir().expect("temporary directory should be created");
        let target = directory.path().join("target");
        fs::write(&target, b"payload").expect("target should be written");
        let root = open_root_directory(directory.path()).expect("root directory should open");
        let relative = LocalRelativePath::new(std::path::Path::new("target"))
            .expect("target should be a validated relative path");

        sync_rooted_parent(&root, directory.path(), &relative)
            .expect("rooted parent should synchronize");
        let error = rooted_type_error(std::path::Path::new("target"), "directory");
        assert_eq!(std::io::ErrorKind::InvalidInput, error.kind());
        assert!(error.to_string().contains("not a directory"));
    }
}
