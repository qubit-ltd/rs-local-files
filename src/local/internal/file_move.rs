// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Private platform-specific file moves and parent synchronization.
// Private behavior is covered through public integration tests.
//!
//! Windows paths reject interior NULs and retain explicit verbatim spelling.
//! Ordinary long paths receive native absolute normalization and an extended
//! prefix before direct Win32 calls, matching std filesystem path handling.

#![allow(clippy::items_after_test_module)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::ffi::CString;
#[cfg(not(windows))]
use std::fs;
use std::fs::File;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::os::windows::io::FromRawHandle;
use std::path::Path;

#[cfg(windows)]
use windows_sys::Win32::Foundation::GENERIC_READ;
#[cfg(windows)]
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::DELETE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_DISPOSITION_INFO;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FileAttributeTagInfo;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FileDispositionInfo;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandleEx;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::OPEN_EXISTING;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle;

/// Windows reparse-tag bit identifying name-surrogate tags.
#[cfg(windows)]
const IO_REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;
/// macOS flag that prevents replacement during `renamex_np`.
#[cfg(target_os = "macos")]
const RENAME_EXCL: std::os::raw::c_uint = 0x0000_0004;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// Renames a path using macOS-specific flags.
    ///
    /// # Parameters
    /// - `from`: NUL-terminated source path.
    /// - `to`: NUL-terminated destination path.
    /// - `flags`: Native rename behavior flags.
    ///
    /// # Safety
    /// Both pointers must remain valid and point to NUL-terminated C strings
    /// for the duration of the call.
    fn renamex_np(
        from: *const std::os::raw::c_char,
        to: *const std::os::raw::c_char,
        flags: std::os::raw::c_uint,
    ) -> std::os::raw::c_int;
}

/// Replaces `destination` with `source`.
///
/// # Parameters
/// - `source`: Existing temporary file path.
/// - `destination`: Destination file path.
///
/// # Errors
/// Returns the platform I/O error reported while replacing the destination.
#[cfg(not(windows))]
#[inline]
pub(crate) fn replace_file(source: &Path, destination: &Path) -> Result<()> {
    fs::rename(source, destination)
}

/// Replaces `destination` with `source`.
///
/// # Parameters
/// - `source`: Existing temporary file path.
/// - `destination`: Destination file path.
///
/// # Errors
/// Returns the platform I/O error reported while replacing the destination.
#[cfg(windows)]
pub(crate) fn replace_file(source: &Path, destination: &Path) -> Result<()> {
    let source = wide_path(source)?;
    let destination = wide_path(destination)?;
    // SAFETY: both UTF-16 buffers are NUL-terminated, contain no interior NUL,
    // and remain alive for the call. The flags are documented MoveFileExW
    // values and no aliasing or retained-pointer contract is involved.
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Moves `source` to `destination` without replacing an existing destination.
///
/// # Parameters
/// - `source`: Existing source path.
/// - `destination`: Destination path.
///
/// # Errors
/// Returns the platform I/O error reported while moving the path.
#[cfg(target_os = "macos")]
pub(crate) fn move_path_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(feature = "test-support")]
    if crate::local::test_support_enabled("persist-install-indeterminate") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "test-support-injected persistence install failure",
        ));
    }
    let source = c_path(source)?;
    let destination = c_path(destination)?;
    // SAFETY: both CString buffers are NUL-terminated and remain alive for the
    // call. `RENAME_EXCL` is a valid renamex_np flag and the function does not
    // retain either pointer.
    let result = unsafe { renamex_np(source.as_ptr(), destination.as_ptr(), RENAME_EXCL) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Moves `source` to `destination` without replacing an existing destination.
///
/// # Parameters
/// - `source`: Existing source path.
/// - `destination`: Destination path.
///
/// # Errors
/// Returns the platform I/O error reported while moving the path.
#[cfg(target_os = "linux")]
pub(crate) fn move_path_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(feature = "test-support")]
    if crate::local::test_support_enabled("persist-install-indeterminate") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "test-support-injected persistence install failure",
        ));
    }
    let source = c_path(source)?;
    let destination = c_path(destination)?;
    // SAFETY: both CString pointers are valid and live for the syscall;
    // AT_FDCWD makes each path relative to the process current directory, and
    // RENAME_NOREPLACE is a valid renameat2 flag on Linux.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Moves `source` to `destination` without replacing an existing destination.
///
/// # Parameters
/// - `source`: Existing source path.
/// - `destination`: Destination path.
///
/// # Errors
/// Returns the platform I/O error reported while moving the path.
#[cfg(windows)]
pub(crate) fn move_path_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(feature = "test-support")]
    if crate::local::test_support_enabled("persist-install-indeterminate") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "test-support-injected persistence install failure",
        ));
    }
    let source = wide_path(source)?;
    let destination = wide_path(destination)?;
    // SAFETY: both UTF-16 buffers are NUL-terminated, contain no interior NUL,
    // and remain alive for the call. MOVEFILE_WRITE_THROUGH is a documented
    // MoveFileExW flag and the function does not retain either pointer.
    let result = unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Moves `source` to `destination` without replacing an existing file.
///
/// # Parameters
/// - `source`: Existing source file path.
/// - `destination`: Destination file path.
///
/// # Errors
/// Returns the platform I/O error reported while moving the file.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[inline]
pub(crate) fn move_file_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    move_path_without_replacing(source, destination)
}

/// Rejects no-replace file persistence on unsupported targets.
///
/// # Parameters
/// - `source`: Existing source file path.
/// - `destination`: Destination file path.
///
/// # Errors
/// Always returns [`ErrorKind::Unsupported`] because this target has no native
/// no-replace file move implementation.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
#[inline]
pub(crate) fn move_file_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    Err(Error::new(
        ErrorKind::Unsupported,
        format!(
            "native no-replace installation from '{}' to '{}' is unsupported",
            source.display(),
            destination.display(),
        ),
    ))
}

/// Moves a directory without replacing an existing destination.
///
/// # Parameters
/// - `source`: Existing source directory path.
/// - `destination`: Destination directory path.
///
/// # Errors
/// Returns the platform I/O error reported while moving the directory.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[inline]
pub(crate) fn move_directory_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    move_path_without_replacing(source, destination)
}

/// Removes a Windows directory reparse point through a verified handle.
///
/// Opening the final component with `FILE_FLAG_OPEN_REPARSE_POINT` prevents
/// path traversal. The handle is then verified as both a directory and a
/// reparse point before it is marked for deletion, so a real directory that
/// replaces an earlier-observed link cannot be deleted by a path-level race.
///
/// # Parameters
/// - `path`: Directory symbolic link or directory reparse point to remove.
///
/// # Errors
/// Returns an I/O error when the path cannot be opened, inspected, or deleted.
/// Returns [`ErrorKind::AlreadyExists`] when the opened object is no longer a
/// directory reparse point.
#[cfg(windows)]
pub(crate) fn remove_directory_symlink(path: &Path) -> Result<()> {
    let path = wide_path(path)?;
    // SAFETY: `path` is a live NUL-terminated UTF-16 buffer without interior
    // NULs. The constants are documented CreateFileW access, share,
    // disposition, and reparse-point flags; null optional pointers are valid.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            DELETE | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(Error::last_os_error());
    }
    // SAFETY: the handle was checked against INVALID_HANDLE_VALUE and is a
    // uniquely owned CreateFileW result. File closes it exactly once.
    let entry = unsafe { File::from_raw_handle(handle) };
    let mut attributes = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `entry` owns a valid handle, `attributes` is a live writable
    // buffer of the advertised size, and FileAttributeTagInfo is the matching
    // structure for FILE_ATTRIBUTE_TAG_INFO_CLASS.
    let inspected = unsafe {
        GetFileInformationByHandleEx(
            entry.as_raw_handle(),
            FileAttributeTagInfo,
            std::ptr::from_mut(&mut attributes).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    if inspected == 0 {
        return Err(Error::last_os_error());
    }
    let is_directory = attributes.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let is_reparse_point = attributes.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    let is_name_surrogate = attributes.ReparseTag & IO_REPARSE_TAG_NAME_SURROGATE != 0;
    if !is_directory || !is_reparse_point || !is_name_surrogate {
        return Err(Error::new(
            ErrorKind::AlreadyExists,
            "path no longer refers to a directory name-surrogate reparse point",
        ));
    }

    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: `entry` owns a valid handle opened with DELETE access;
    // `disposition` is a live readable buffer of the advertised size and is
    // the matching structure for FILE_DISPOSITION_INFO_CLASS.
    let removed = unsafe {
        SetFileInformationByHandle(
            entry.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if removed == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Rejects no-replace directory persistence on unsupported targets.
///
/// # Parameters
/// - `source`: Existing source directory path.
/// - `destination`: Destination directory path.
///
/// # Errors
/// Always returns [`ErrorKind::Unsupported`] because this target has no native
/// no-replace directory move implementation.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
#[inline]
pub(crate) fn move_directory_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    Err(Error::new(
        ErrorKind::Unsupported,
        format!(
            "moving directory '{}' to '{}' without replacement is unsupported",
            source.display(),
            destination.display()
        ),
    ))
}

/// Converts a Unix path to a C string.
///
/// # Parameters
/// - `path`: Path to convert.
///
/// # Returns
/// A nul-terminated C path string.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] when the path contains an interior NUL.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[inline]
fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("path contains an interior NUL byte: {}", path.display()),
        )
    })
}

/// Syncs the parent directory for `path`.
///
/// # Parameters
/// - `path`: File path whose parent directory should be synced.
///
/// # Errors
/// Returns an I/O error when opening or syncing the parent directory fails.
#[cfg(not(windows))]
#[inline]
pub(crate) fn sync_parent_dir(path: &Path) -> Result<()> {
    let parent_dir = parent_dir_for(path);
    let parent = File::open(parent_dir)?;
    parent.sync_all()
}

/// Syncs the parent directory for `path`.
///
/// # Parameters
/// - `path`: File path whose parent directory should be synced.
///
/// # Errors
/// Returns an I/O error when opening or syncing the parent directory fails.
#[cfg(windows)]
pub(crate) fn sync_parent_dir(path: &Path) -> Result<()> {
    sync_parent_directory_with(
        path,
        |parent_dir| {
            let parent = wide_path(parent_dir)?;
            // SAFETY: `parent` is a live NUL-terminated UTF-16 buffer without
            // interior NULs; the remaining constants are documented CreateFileW
            // access, share, disposition, and directory flags. Null optional
            // pointers are permitted.
            let handle = unsafe {
                CreateFileW(
                    parent.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: the handle was checked against INVALID_HANDLE_VALUE and
            // is a uniquely owned CreateFileW result. Transferring it to File
            // ensures it is closed exactly once when `directory` is dropped.
            Ok(unsafe { File::from_raw_handle(handle) })
        },
        |directory| directory.sync_all(),
    )
}

/// Opens and synchronizes the parent directory through supplied operations.
///
/// This helper keeps platform-specific directory opening separate from error
/// propagation so both stages preserve their original I/O errors.
///
/// # Parameters
/// - `path`: File path whose parent directory should be synchronized.
/// - `open_directory`: Operation that opens the parent directory.
/// - `sync_directory`: Operation that synchronizes the opened directory.
///
/// # Errors
/// Returns the error from opening or synchronizing the parent directory.
#[cfg(any(windows, test))]
fn sync_parent_directory_with(
    path: &Path,
    open_directory: impl FnOnce(&Path) -> Result<File>,
    sync_directory: impl FnOnce(File) -> Result<()>,
) -> Result<()> {
    let directory = open_directory(parent_dir_for(path))?;
    sync_directory(directory)
}

/// Gets the parent directory that should be synced for `path`.
///
/// # Parameters
/// - `path`: File path whose parent directory is needed.
///
/// # Returns
/// The parent directory, or the current directory for parentless paths.
#[must_use]
#[inline]
pub(crate) fn parent_dir_for(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[cfg(test)]
mod tests {
    use std::io::Error;
    use std::io::ErrorKind;
    use std::path::Path;

    use super::sync_parent_directory_with;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn test_native_rename_path_rejects_an_interior_nul() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(OsStr::from_bytes(b"entry\0suffix"));
        let error = super::c_path(path).expect_err("native path must not be truncated at NUL");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(error.to_string().contains("interior NUL byte"));
    }

    #[test]
    fn test_parent_directory_open_errors_are_preserved() {
        for error in [
            Error::new(ErrorKind::PermissionDenied, "denied"),
            Error::from_raw_os_error(32),
            Error::other("other open error"),
        ] {
            let expected_kind = error.kind();
            let expected_raw = error.raw_os_error();
            let result = sync_parent_directory_with(Path::new("parent/file"), |_| Err(error), |_| Ok(()));
            let actual = result.expect_err("directory open error must propagate");
            assert_eq!(actual.kind(), expected_kind);
            assert_eq!(actual.raw_os_error(), expected_raw);
        }
    }

    #[test]
    fn test_parent_directory_sync_errors_are_preserved() {
        for error in [
            Error::new(ErrorKind::PermissionDenied, "denied"),
            Error::from_raw_os_error(32),
            Error::other("other sync error"),
        ] {
            let expected_kind = error.kind();
            let expected_raw = error.raw_os_error();
            let result = sync_parent_directory_with(
                Path::new("parent/file"),
                |_| Ok(std::fs::File::open("Cargo.toml").expect("crate manifest opens")),
                |_| Err(error),
            );
            let actual = result.expect_err("directory sync error must propagate");
            assert_eq!(actual.kind(), expected_kind);
            assert_eq!(actual.raw_os_error(), expected_raw);
        }
    }
}

/// Converts a path into a null-terminated Windows wide string.
///
/// # Parameters
/// - `path`: Path to convert.
///
/// # Returns
/// Null-terminated UTF-16 path buffer, with an extended prefix when needed to
/// avoid legacy Win32 path-length limits. Explicit verbatim paths are
/// unchanged.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] when `path` contains an interior NUL,
/// or a native error if an ordinary path cannot be made absolute.
#[cfg(windows)]
#[inline]
pub(in crate::local::internal) fn wide_path(path: &Path) -> Result<Vec<u16>> {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("path contains an interior NUL: {}", path.display()),
        ));
    }
    let verbatim: Vec<u16> = "\\\\?\\".encode_utf16().collect();
    let nt: Vec<u16> = "\\??\\".encode_utf16().collect();
    if units.is_empty()
        || units.starts_with(&verbatim)
        || units.starts_with(&nt)
        || (path.is_absolute() && units.len() + 1 < 248)
    {
        return Ok(units.into_iter().chain(Some(0)).collect());
    }
    let absolute = std::path::absolute(path)?;
    let absolute: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    let mut result = Vec::new();
    let mut tail = absolute.as_slice();
    if absolute.len() + 1 >= 248 {
        match tail {
            [_, 58, 92, ..] => result.extend_from_slice(&verbatim),
            [92, 92, 46, 92, ..] => {
                result.extend_from_slice(&verbatim);
                tail = &tail[4..];
            }
            [92, 92, 63, 92, ..] | [92, 63, 63, 92, ..] => {}
            [92, 92, ..] => {
                result.extend("\\\\?\\UNC\\".encode_utf16());
                tail = &tail[2..];
            }
            _ => {}
        }
    }
    result.extend_from_slice(tail);
    result.push(0);
    Ok(result)
}
