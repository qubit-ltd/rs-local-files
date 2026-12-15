// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Windows native conditional publication operations.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

use super::namespace::Namespace;
use crate::local::internal::file_move::wide_path as encode_wide_path;

/// Calls `ReplaceFileW` with a nonempty same-volume backup path.
///
/// # Parameters
///
/// * `target` is the existing destination path.
/// * `replacement` is the candidate file path.
/// * `backup` is the path where the displaced target is retained.
///
/// # Errors
///
/// Returns an error if a path contains an interior NUL or the Windows API
/// fails.
pub(super) fn replace_with_backup(target: &Path, replacement: &Path, backup: &Path) -> io::Result<()> {
    let target = encode_wide_path(target)?;
    let replacement = encode_wide_path(replacement)?;
    let backup = encode_wide_path(backup)?;
    // SAFETY: every path is a live, NUL-terminated UTF-16 buffer; all are
    // absolute paths in the same parent volume and remain live for the call.
    // Flags are zero: REPLACEFILE_WRITE_THROUGH is explicitly unsupported.
    let result = unsafe {
        ReplaceFileW(
            target.as_ptr(),
            replacement.as_ptr(),
            backup.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Installs a candidate only when the destination name is absent.
///
/// # Parameters
///
/// * `namespace` identifies the destination and its publication scope.
/// * `candidate` is the candidate's private filename.
///
/// # Errors
///
/// Returns an error if path conversion or publication fails, including when
/// the destination already exists.
pub(super) fn install_absent(namespace: &Namespace, candidate: &OsStr) -> io::Result<()> {
    if namespace.is_rooted() {
        return namespace.rename(candidate, namespace.target_name(), false);
    }
    let source = encode_wide_path(&namespace.private_file_path(candidate)?)?;
    let destination = encode_wide_path(namespace.target_path())?;
    // Omitting MOVEFILE_REPLACE_EXISTING makes the same-volume move an atomic
    // no-replace publication: a concurrently created target is left intact.
    // SAFETY: both paths are live, NUL-terminated UTF-16 buffers for the call.
    let result = unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
