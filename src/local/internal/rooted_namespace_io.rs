// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Unix descriptor-relative rooted namespace operations.
// Private behavior is covered through public integration tests.

use std::ffi::CString;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::File;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::path::PathBuf;

use rustix::fs::Dir;
use rustix::fs::symlinkat;

use super::path_operations::add_path_context;
use super::rooted_directory_entry::RootedDirectoryEntry;
use super::rooted_directory_entry::stat_child;
use super::rooted_directory_reader::RootedDirectoryReader;
use super::rooted_file_io::open_rooted_parent;
use super::rooted_parent_mode::RootedParentMode;
use crate::LocalRelativePath;
use crate::temp::types::NativePrivateCreateError;
use crate::temp::types::NativePrivateEntry;

/// Creates one temporary child relative to a retained directory handle.
///
/// Files use the normal `0666` creation mode subject to the process umask;
/// directories keep the rooted sandbox's `0700` mode. If a new directory
/// cannot be opened after `mkdirat`, the error retains the parent/name with an
/// unknown identity.
///
/// # Parameters
///
/// * `parent` is the retained parent directory authority.
/// * `name` is the native child name to create.
/// * `directory` selects directory creation instead of file creation.
pub(crate) fn create_rooted_temp_child(
    parent: &File,
    name: &OsStr,
    directory: bool,
) -> std::result::Result<File, NativePrivateCreateError> {
    let retained_parent = parent
        .try_clone()
        .map_err(|source| NativePrivateCreateError { source, retained: None })?;
    let name_c = CString::new(name.as_bytes()).map_err(|_| NativePrivateCreateError {
        source: Error::new(ErrorKind::InvalidInput, "temporary name contains NUL"),
        retained: None,
    })?;
    if directory {
        // Keep the same 0700 sandbox mode used by Root::create_dir.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name_c.as_ptr(), 0o700) } != 0 {
            return Err(NativePrivateCreateError {
                source: Error::last_os_error(),
                retained: None,
            });
        }
        let descriptor = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if descriptor < 0 {
            let source = Error::last_os_error();
            return Err(NativePrivateCreateError {
                source,
                retained: Some(NativePrivateEntry {
                    parent: std::sync::Arc::new(retained_parent),
                    name: name.to_os_string(),
                    file: None,
                    identity: None,
                    directory: true,
                }),
            });
        }
        return Ok(unsafe { File::from_raw_fd(descriptor) });
    }
    let descriptor = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name_c.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o666,
        )
    };
    if descriptor < 0 {
        return Err(NativePrivateCreateError {
            source: Error::last_os_error(),
            retained: None,
        });
    }
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

/// Opens a lazy reader over the opened root directory.
///
/// Returns an I/O error when the root descriptor cannot be enumerated.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize reader errors.
pub(crate) fn open_root_directory_reader(root: &File, diagnostic_root: &Path) -> Result<RootedDirectoryReader> {
    RootedDirectoryReader::open(root.try_clone()?, diagnostic_root)
}

/// Opens a lazy reader over one rooted descendant directory.
///
/// Returns an I/O error when secure traversal or directory opening fails.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the descendant directory relative to `root`.
pub(crate) fn open_rooted_directory_reader(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
) -> Result<RootedDirectoryReader> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?.into_parts();
    let directory = match open_directory_component(&parent, &name) {
        Ok(directory) => directory,
        Err(error) => {
            return Err(add_path_context(
                error,
                "open rooted directory for listing",
                &diagnostic_path,
            ));
        }
    };
    RootedDirectoryReader::open(directory, &diagnostic_path)
}

/// Reads immediate entries from a rooted descendant directory.
///
/// Returns children sorted by native name, with no-follow metadata. Traversal,
/// enumeration, and metadata errors are propagated; no partial list is
/// returned.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the directory relative to `root`.
pub(crate) fn read_rooted_directory(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
) -> Result<Vec<RootedDirectoryEntry>> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?.into_parts();
    let directory = open_directory_component(&parent, &name)
        .map_err(|error| add_path_context(error, "open rooted directory for listing", &diagnostic_path))?;
    read_directory_handle(&directory, &diagnostic_path)
}

/// Reads one final symbolic-link target through its opened parent authority.
///
/// Returns the stored target without resolving it. Parent traversal and
/// `readlinkat` errors, including a final entry that is not a link, propagate.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the link relative to `root`.
/// * `maximum_bytes` limits retained target bytes; `None` permits any target
///   size.
pub(crate) fn read_rooted_link(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    maximum_bytes: Option<usize>,
) -> Result<(Option<PathBuf>, usize)> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?.into_parts();
    let maximum_capacity = maximum_bytes.and_then(|maximum| maximum.checked_add(1));
    let initial_capacity = maximum_capacity.map_or(256, |maximum| maximum.min(256)).max(1);
    let mut capacity = initial_capacity;
    loop {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|error| Error::new(ErrorKind::OutOfMemory, error))?;
        bytes.resize(capacity, 0);
        // SAFETY: `parent` is a live directory descriptor, `name` is a
        // validated NUL-terminated entry name, and `bytes` is writable for
        // `capacity` bytes. `readlinkat` does not append a NUL terminator.
        let read = unsafe {
            libc::readlinkat(
                parent.as_raw_fd(),
                name.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if read < 0 {
            return Err(add_path_context(
                Error::last_os_error(),
                "read rooted symbolic link",
                &diagnostic_path,
            ));
        }
        let read = read as usize;
        if read < capacity {
            bytes.truncate(read);
            return Ok((Some(PathBuf::from(OsString::from_vec(bytes))), read));
        }
        if let Some(maximum) = maximum_bytes {
            // The one-byte probe distinguishes an exact limit from L+1
            // without retaining the rest of an over-limit target.
            if read > maximum {
                return Ok((None, read));
            }
        }
        capacity = capacity
            .checked_mul(2)
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "symbolic-link target length overflow"))?;
        if let Some(maximum) = maximum_capacity {
            capacity = capacity.min(maximum);
        }
    }
}

/// Creates one final symbolic link through its opened parent authority.
///
/// Stores `target` as supplied, without opening its referent or creating
/// missing parents. Returns parent traversal or native creation errors.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `target` is stored verbatim as the link target.
/// * `path` identifies the link to create relative to `root`.
pub(crate) fn create_rooted_symlink(
    root: &File,
    diagnostic_root: &Path,
    target: &Path,
    path: &LocalRelativePath,
) -> Result<()> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?.into_parts();
    match symlinkat(target, &parent, &name) {
        Ok(()) => Ok(()),
        Err(error) => Err(add_path_context(
            Error::from(error),
            "create rooted symbolic link",
            &diagnostic_path,
        )),
    }
}

/// Creates one rooted directory, optionally creating missing parents.
///
/// `exists_ok` accepts an existing real directory, never a final link.
/// Traversal, inspection, or creation failures propagate. In recursive mode,
/// ancestors created before an error remain in place.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the directory to create relative to `root`.
/// * `recursive` permits creation of missing ancestors.
/// * `exists_ok` accepts an existing real directory.
pub(crate) fn create_rooted_directory(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    recursive: bool,
    exists_ok: bool,
) -> Result<()> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let mode = if recursive {
        RootedParentMode::CreateMissing
    } else {
        RootedParentMode::OpenExisting
    };
    let (parent, name, _) = open_rooted_parent(root, &diagnostic_path, path, mode)?.into_parts();
    // SAFETY: `parent` and `name` remain live for this non-retaining call.
    let result = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
    if result == 0 {
        return Ok(());
    }
    let error = Error::last_os_error();
    if error.kind() == ErrorKind::AlreadyExists && exists_ok {
        let status = stat_child(&parent, &name, &diagnostic_path)?;
        if is_directory(status.st_mode as libc::mode_t) {
            return Ok(());
        }
    }
    Err(add_path_context(error, "create rooted directory", &diagnostic_path))
}

/// Removes one rooted leaf or empty directory without following symbolic links.
/// Traversal, inspection and unlink errors propagate. Recursive callers use
/// the shared deletion scheduler before reaching this native boundary.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the entry to remove relative to `root`.
#[cfg(feature = "test-support")]
pub(crate) fn remove_rooted_entry(root: &File, diagnostic_root: &Path, path: &LocalRelativePath) -> Result<()> {
    let status = rooted_status(root, diagnostic_root, path)?;
    unlink_rooted_entry(
        root,
        diagnostic_root,
        path,
        is_directory(status.st_mode as libc::mode_t),
    )
}

/// Removes an entry using the caller's fixed leaf-versus-directory request.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the entry to remove relative to `root`.
/// * `directory` selects directory removal and requires an empty directory.
pub(crate) fn remove_rooted_entry_typed(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    directory: bool,
) -> Result<()> {
    remove_rooted_entry_typed_with_deadline(root, diagnostic_root, path, directory, None)
}

/// Removes a rooted entry of the requested type before an absolute deadline.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the entry relative to `root`.
/// * `directory` selects empty-directory removal when `true`.
/// * `deadline` is the absolute operation deadline, or `None` when unlimited.
///
/// # Errors
///
/// Returns an I/O error if the deadline expires, secure traversal fails, the
/// entry type differs from the request, or native removal fails.
pub(crate) fn remove_rooted_entry_typed_with_deadline(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    directory: bool,
    deadline: Option<std::time::Instant>,
) -> Result<()> {
    unlink_rooted_entry_with_deadline(root, diagnostic_root, path, directory, deadline)
}

/// Removes one rooted entry whose observed type is already known.
///
/// # Errors
///
/// Returns an I/O error when the parent cannot be opened securely or the
/// entry cannot be removed.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the entry to remove relative to `root`.
/// * `directory` selects directory removal and requires an empty directory.
pub(crate) fn unlink_rooted_entry(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    directory: bool,
) -> Result<()> {
    unlink_rooted_entry_with_deadline(root, diagnostic_root, path, directory, None)
}

/// Removes one rooted entry whose observed type is known before a deadline.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the entry relative to `root`.
/// * `directory` selects empty-directory removal when `true`.
/// * `deadline` is the absolute operation deadline, or `None` when unlimited.
///
/// # Errors
///
/// Returns an I/O error if the deadline expires, secure traversal fails, or
/// native removal fails.
pub(crate) fn unlink_rooted_entry_with_deadline(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    directory: bool,
    deadline: Option<std::time::Instant>,
) -> Result<()> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?.into_parts();
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedDeleteNativePreparationComplete,
    );
    crate::local::check_absolute_deadline(deadline)
        .map_err(|error| add_path_context(error, "remove rooted entry", &diagnostic_path))?;
    let flags = if directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: `parent` and `name` remain live for this non-retaining call.
    let result = unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if result == 0 {
        Ok(())
    } else {
        Err(add_path_context(
            Error::last_os_error(),
            "remove rooted entry",
            &diagnostic_path,
        ))
    }
}

/// Renames one rooted entry without abandoning either parent descriptor.
///
/// `overwrite` selects native replacement; otherwise the platform must offer
/// atomic no-replace rename. Returns traversal or native rename errors, or
/// `Unsupported` when no no-replace implementation is compiled.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `source` identifies the entry to move relative to `root`.
/// * `destination` identifies its destination relative to `root`.
/// * `overwrite` selects replacement instead of no-replace behavior.
pub(crate) fn rename_rooted_entry(
    root: &File,
    diagnostic_root: &Path,
    source: &LocalRelativePath,
    destination: &LocalRelativePath,
    overwrite: bool,
) -> Result<()> {
    let source_path = diagnostic_root.join(source.as_path());
    let destination_path = diagnostic_root.join(destination.as_path());
    let (source_parent, source_name, _) =
        open_rooted_parent(root, &source_path, source, RootedParentMode::OpenExisting)?.into_parts();
    let (destination_parent, destination_name, _) =
        open_rooted_parent(root, &destination_path, destination, RootedParentMode::OpenExisting)?.into_parts();
    #[cfg(feature = "test-support")]
    if super::test_support::is_enabled_for_path("rooted-rename-indeterminate", &destination_path) {
        return Err(add_path_context(
            crate::local::test_fault_error(),
            "rename rooted entry",
            &destination_path,
        ));
    }
    let result = if overwrite {
        // SAFETY: both parent descriptors and names remain live for this
        // non-retaining call.
        unsafe {
            libc::renameat(
                source_parent.as_raw_fd(),
                source_name.as_ptr(),
                destination_parent.as_raw_fd(),
                destination_name.as_ptr(),
            )
        }
    } else {
        rename_without_replacing(&source_parent, &source_name, &destination_parent, &destination_name)?
    };
    if result == 0 {
        Ok(())
    } else {
        Err(add_path_context(
            Error::last_os_error(),
            "rename rooted entry",
            &destination_path,
        ))
    }
}

/// Applies portable permission bits to one rooted file or directory.
///
/// Masks `mode` to `0o7777` and applies it through a no-follow opened handle.
/// Returns parent traversal, metadata, open, or `fchmod` errors.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the entry whose permissions are changed.
/// * `mode` supplies portable permission bits; other bits are ignored.
pub(crate) fn set_rooted_permissions(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    mode: u32,
) -> Result<()> {
    let diagnostic_path = diagnostic_root.join(path.as_path());
    let (parent, name, _) =
        open_rooted_parent(root, &diagnostic_path, path, RootedParentMode::OpenExisting)?.into_parts();
    let status = stat_child(&parent, &name, &diagnostic_path)?;
    let flags = if is_directory(status.st_mode as libc::mode_t) {
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC
    } else {
        libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC
    };
    let entry = match super::rooted_file_io::open_file_at(&parent, &name, flags, 0) {
        Ok(entry) => entry,
        Err(error) => {
            return Err(add_path_context(
                error,
                "open rooted entry for permission update",
                &diagnostic_path,
            ));
        }
    };
    let native_mode = libc::mode_t::try_from(mode & 0o7777).expect("portable permission bits fit native mode");
    // SAFETY: `entry` owns a valid descriptor for this non-retaining call.
    let result = unsafe { libc::fchmod(entry.as_raw_fd(), native_mode) };
    if result == 0 {
        Ok(())
    } else {
        Err(add_path_context(
            Error::last_os_error(),
            "set rooted entry permissions",
            &diagnostic_path,
        ))
    }
}

/// Reads a directory through an already-open descriptor.
///
/// Returns children sorted by native name, excluding `.` and `..`.
/// Enumeration and no-follow child metadata failures discard the partial list.
///
/// # Parameters
///
/// * `directory` is the already-open directory descriptor to enumerate.
/// * `diagnostic_path` identifies that directory for child metadata errors.
fn read_directory_handle(directory: &File, diagnostic_path: &Path) -> Result<Vec<RootedDirectoryEntry>> {
    let mut stream = Dir::read_from(directory).map_err(Error::from)?;
    let mut entries = Vec::new();
    for entry in &mut stream {
        let entry = entry.map_err(Error::from)?;
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let name = OsString::from_vec(name.to_vec());
        let c_name = CString::new(name.as_bytes()).expect("directory entry names never contain NUL");
        let status = stat_child(directory, &c_name, diagnostic_path)?;
        entries.push((name, status));
    }
    entries.sort_unstable_by(|(left_name, _), (right_name, _)| left_name.cmp(right_name));
    Ok(entries)
}

/// Opens a no-follow child directory from an already-open parent.
///
/// Returns `openat` errors, including missing, non-directory, and link entries.
///
/// # Parameters
///
/// * `parent` is the already-open parent directory descriptor.
/// * `name` is the NUL-terminated child name to open.
#[inline]
fn open_directory_component(parent: &File, name: &CString) -> Result<File> {
    super::rooted_file_io::open_file_at(
        parent,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0,
    )
}

/// Reads no-follow metadata for a rooted path.
///
/// Propagates secure parent-traversal and final metadata errors.
///
/// # Parameters
///
/// * `root` is the opened root directory descriptor.
/// * `diagnostic_root` is the path used to contextualize errors.
/// * `path` identifies the entry to inspect relative to `root`.
#[cfg(feature = "test-support")]
#[inline]
fn rooted_status(root: &File, diagnostic_root: &Path, path: &LocalRelativePath) -> Result<libc::stat> {
    super::rooted_file_io::read_rooted_symlink_metadata(root, diagnostic_root, path)
}

/// Returns whether one native mode represents a directory.
///
/// # Parameters
///
/// * `mode` is the native mode value to inspect.
#[inline]
const fn is_directory(mode: libc::mode_t) -> bool {
    mode & libc::S_IFMT == libc::S_IFDIR
}

/// Performs an atomic no-replace rename where the platform supports it.
///
/// Returns the raw native status inside `Ok`; `-1` requires the caller to
/// capture `last_os_error` immediately, before another syscall.
///
/// # Parameters
///
/// * `source_parent` and `source_name` identify the source entry.
/// * `destination_parent` and `destination_name` identify the destination.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[inline]
fn rename_without_replacing(
    source_parent: &File,
    source_name: &CString,
    destination_parent: &File,
    destination_name: &CString,
) -> Result<libc::c_int> {
    // SAFETY: both parent descriptors and names remain live for this
    // non-retaining call.
    Ok(unsafe {
        libc::renameat2(
            source_parent.as_raw_fd(),
            source_name.as_ptr(),
            destination_parent.as_raw_fd(),
            destination_name.as_ptr(),
            libc::RENAME_NOREPLACE as _,
        )
    })
}

/// Performs an atomic no-replace rename on Apple platforms.
///
/// Returns the raw native status inside `Ok`; `-1` requires the caller to
/// capture `last_os_error` immediately, before another syscall.
///
/// # Parameters
///
/// * `source_parent` and `source_name` identify the source entry.
/// * `destination_parent` and `destination_name` identify the destination.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[inline]
fn rename_without_replacing(
    source_parent: &File,
    source_name: &CString,
    destination_parent: &File,
    destination_name: &CString,
) -> Result<libc::c_int> {
    // SAFETY: both parent descriptors and names remain live for this
    // non-retaining call.
    Ok(unsafe {
        libc::renameatx_np(
            source_parent.as_raw_fd(),
            source_name.as_ptr(),
            destination_parent.as_raw_fd(),
            destination_name.as_ptr(),
            libc::RENAME_EXCL,
        )
    })
}

/// Reports platforms without an atomic descriptor-relative no-replace rename.
///
/// # Parameters
///
/// * `source_parent` and `source_name` identify the source entry.
/// * `destination_parent` and `destination_name` identify the destination.
#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios",)))]
#[inline]
fn rename_without_replacing(
    _source_parent: &File,
    _source_name: &CString,
    _destination_parent: &File,
    _destination_name: &CString,
) -> Result<libc::c_int> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "atomic rooted no-replace rename is unsupported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::ffi::OsStrExt;

    use super::create_rooted_temp_child;

    #[test]
    fn test_rooted_temp_child_rejects_an_interior_nul_without_creating_a_prefix() {
        let fixture = tempfile::tempdir().expect("fixture");
        let parent = fs::File::open(fixture.path()).expect("parent authority");
        let name = OsStr::from_bytes(b"entry\0suffix");
        for directory in [false, true] {
            let Err(error) = create_rooted_temp_child(&parent, name, directory) else {
                panic!("temporary name must not be truncated at NUL");
            };
            assert_eq!(error.source.kind(), ErrorKind::InvalidInput);
            assert!(error.retained.is_none());
        }
        assert_eq!(fs::read_dir(fixture.path()).expect("read fixture").count(), 0);
    }
}
