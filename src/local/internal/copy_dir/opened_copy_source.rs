// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Handle-authoritative regular-file opening for recursive copy.
// Private behavior is covered through public integration tests.

use std::fs::File;
use std::fs::Metadata;
use std::fs::OpenOptions;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result;
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::time::Duration;

#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TAG_INFO;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FileAttributeTagInfo;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandleEx;

use crate::LocalSymlinkPolicy;
use crate::local::CopyBudget;
#[cfg(unix)]
use crate::local::internal::clear_nonblocking;
#[cfg(unix)]
use crate::local::internal::open_with_nonblocking_retry;

/// Open regular-file source and metadata read from the same handle.
#[must_use = "the opened source handle and its authoritative metadata must be consumed together"]
pub(super) struct OpenedCopySource {
    /// Open source file used for byte copying.
    file: File,
    /// Metadata loaded from the open source handle.
    metadata: Metadata,
}

impl OpenedCopySource {
    /// Opens a regular-file copy source according to the symbolic-link policy.
    ///
    /// # Parameters
    ///
    /// * `path` - Source entry to open.
    /// * `symlink_policy` - Symbolic-link policy for the final component.
    /// * `open_retry_timeout` - Maximum time to retry opening a busy source on
    ///   Unix; unused on other platforms.
    /// * `budget` - Shared copy budget checked after each platform-specific
    ///   native operation.
    ///
    /// # Returns
    ///
    /// An open regular-file handle and metadata for that exact handle.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` for a symbolic link that must not be followed or
    /// for an opened non-regular resource. A budget check after a native
    /// operation can return `TimedOut`, taking precedence over that operation's
    /// error. Otherwise, open and metadata errors are returned unchanged.
    #[inline]
    pub(super) fn open(
        path: &Path,
        symlink_policy: LocalSymlinkPolicy,
        open_retry_timeout: Option<Duration>,
        budget: &CopyBudget,
    ) -> Result<Self> {
        open_copy_source(path, symlink_policy, open_retry_timeout, budget)
    }

    /// Splits this source into its open handle and authoritative metadata.
    ///
    /// # Returns
    ///
    /// Open source file followed by metadata read from that handle.
    #[must_use = "the opened source handle and authoritative metadata must both be retained"]
    #[inline]
    pub(super) fn into_parts(self) -> (File, Metadata) {
        (self.file, self.metadata)
    }
}

/// Opens a Unix source without blocking on special files or following a
/// forbidden final symbolic link.
///
/// # Parameters
///
/// * `path` - Source entry to open.
/// * `symlink_policy` - Whether to follow the final symbolic link.
/// * `open_retry_timeout` - Maximum time to retry acquiring the source when
///   opening encounters a lease; this governs lease retry only.
/// * `budget` - Shared copy budget checked after the native open, metadata, and
///   nonblocking-flag operations.
///
/// # Returns
///
/// The opened regular file and metadata read from that file handle.
///
/// # Errors
///
/// Performs native operations in this order: open with nonblocking mode,
/// read handle metadata, then clear nonblocking mode. The shared budget is
/// enforced by checks after each operation; `open_retry_timeout` governs lease
/// retry during open and does not replace those checks. A budget check can
/// return `TimedOut` in preference to the preceding native operation's error.
/// Otherwise, returns an I/O error if an operation fails, or if the opened
/// source is not a regular file.
#[cfg(unix)]
fn open_copy_source(
    path: &Path,
    symlink_policy: LocalSymlinkPolicy,
    open_retry_timeout: Option<Duration>,
    budget: &CopyBudget,
) -> Result<OpenedCopySource> {
    let mut options = OpenOptions::new();
    let mut flags = libc::O_NONBLOCK;
    if !symlink_policy.follows() {
        flags |= libc::O_NOFOLLOW;
    }
    options.read(true).custom_flags(flags);
    let file_result = open_with_nonblocking_retry(open_retry_timeout, || options.open(path));
    budget.check_deadline_with_test_fault("host-copy-source-open-complete")?;
    let file = file_result.map_err(|error| normalize_unix_source_open_error(path, error))?;
    let metadata_result = file.metadata();
    budget.check_deadline_with_test_fault("host-copy-source-metadata-complete")?;
    let metadata = metadata_result?;
    reject_non_regular_source(path, &metadata)?;
    let clear_result = clear_nonblocking(file.as_raw_fd());
    budget.check_deadline_with_test_fault("host-copy-source-flags-complete")?;
    clear_result?;
    Ok(OpenedCopySource { file, metadata })
}

/// Normalizes final-link and non-openable special-file errors.
///
/// # Parameters
///
/// * `path` - Source path used to construct a stable invalid-source error.
/// * `error` - Error returned while opening the source.
///
/// # Returns
///
/// A stable `InvalidInput` error for rejected final links and special files;
/// otherwise, the original error.
#[cfg(unix)]
#[inline]
fn normalize_unix_source_open_error(path: &Path, error: Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ELOOP | libc::ENXIO | libc::ENODEV) => invalid_copy_source(path),
        _ => error,
    }
}

/// Opens a Windows source and rejects name-surrogate reparse points when links
/// are disabled.
///
/// # Parameters
///
/// * `path` - Source entry to open.
/// * `symlink_policy` - Whether to follow the final symbolic link.
/// * `_open_retry_timeout` - Unused on Windows.
/// * `budget` - Shared copy budget checked after each native operation.
///
/// # Returns
///
/// The opened regular file and metadata read from that file handle.
///
/// # Errors
///
/// Performs native operations in this order: open, query the reparse tag, then
/// read handle metadata. A budget check after each operation can return
/// `TimedOut` in preference to that operation's error. Otherwise, returns an
/// I/O error if an operation fails, or if the opened source is not a regular
/// file.
#[cfg(windows)]
fn open_copy_source(
    path: &Path,
    symlink_policy: LocalSymlinkPolicy,
    _open_retry_timeout: Option<Duration>,
    budget: &CopyBudget,
) -> Result<OpenedCopySource> {
    const IO_REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;

    let mut options = OpenOptions::new();
    options.read(true);
    if !symlink_policy.follows() {
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file_result = options.open(path);
    budget.check_deadline_with_test_fault("host-copy-source-open-complete")?;
    let file = file_result?;
    let mut tag_info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the raw handle is live for the call, `tag_info` is a correctly
    // sized writable output buffer, and the API does not retain either value.
    let result = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut tag_info).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    };
    let tag_error = (result == 0).then(Error::last_os_error);
    budget.check_deadline_with_test_fault("host-copy-source-tag-complete")?;
    if let Some(error) = tag_error {
        return Err(error);
    }
    if !symlink_policy.follows() && tag_info.ReparseTag & IO_REPARSE_TAG_NAME_SURROGATE != 0 {
        return Err(invalid_copy_source(path));
    }
    let metadata_result = file.metadata();
    budget.check_deadline_with_test_fault("host-copy-source-metadata-complete")?;
    let metadata = metadata_result?;
    reject_non_regular_source(path, &metadata)?;
    Ok(OpenedCopySource { file, metadata })
}

/// Opens a regular source on targets without specialized open flags.
///
/// # Parameters
///
/// * `path` - Source entry to open.
/// * `_symlink_policy` - Unused on targets without specialized open flags.
/// * `_open_retry_timeout` - Unused on targets without specialized open flags.
/// * `budget` - Shared copy budget checked after each native operation.
///
/// # Returns
///
/// The opened regular file and metadata read from that file handle.
///
/// # Errors
///
/// Performs native operations in this order: open, then read handle metadata.
/// A budget check after each operation can return `TimedOut` in preference to
/// that operation's error. Otherwise, returns an I/O error if an operation
/// fails, or if the opened source is not a regular file.
#[cfg(not(any(unix, windows)))]
fn open_copy_source(
    path: &Path,
    _symlink_policy: LocalSymlinkPolicy,
    _open_retry_timeout: Option<Duration>,
    budget: &CopyBudget,
) -> Result<OpenedCopySource> {
    let file_result = File::open(path);
    budget.check_deadline_with_test_fault("host-copy-source-open-complete")?;
    let file = file_result?;
    let metadata_result = file.metadata();
    budget.check_deadline_with_test_fault("host-copy-source-metadata-complete")?;
    let metadata = metadata_result?;
    reject_non_regular_source(path, &metadata)?;
    Ok(OpenedCopySource { file, metadata })
}

/// Rejects metadata that does not represent a regular file.
///
/// # Parameters
///
/// * `path` - Source path used in the invalid-source error.
/// * `metadata` - Metadata to check.
///
/// # Errors
///
/// Returns `InvalidInput` if the metadata does not describe a regular file.
#[inline]
fn reject_non_regular_source(path: &Path, metadata: &Metadata) -> Result<()> {
    if metadata.is_file() {
        Ok(())
    } else {
        Err(invalid_copy_source(path))
    }
}

/// Creates the stable error used for a non-regular copy source.
///
/// # Parameters
///
/// * `path` - Path included in the error message.
///
/// # Returns
///
/// An `InvalidInput` error identifying the rejected source path.
#[must_use]
#[inline]
fn invalid_copy_source(path: &Path) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        format!("copy source is not a regular file: {}", path.display()),
    )
}

#[cfg(all(test, unix))]
mod error_contract_tests {
    use std::io::ErrorKind;

    use super::OpenedCopySource;
    use crate::LocalCopyDirOptions;
    use crate::LocalSymlinkPolicy;
    use crate::local::CopyBudget;

    #[test]
    fn test_opened_source_normalizes_final_link_but_preserves_missing_cause() {
        let fixture = tempfile::tempdir().expect("fixture");
        let file = fixture.path().join("file");
        std::fs::write(&file, b"source").expect("file");
        let link = fixture.path().join("link");
        std::os::unix::fs::symlink(&file, &link).expect("link");
        let budget = CopyBudget::new(LocalCopyDirOptions::new());
        let error = OpenedCopySource::open(&link, LocalSymlinkPolicy::Reject, None, &budget)
            .err()
            .expect("final link must not open");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(error.to_string().contains("copy source is not a regular file"));
        let error = OpenedCopySource::open(
            &fixture.path().join("missing"),
            LocalSymlinkPolicy::Reject,
            None,
            &budget,
        )
        .err()
        .expect("missing source");
        assert_eq!(error.kind(), ErrorKind::NotFound);
        let error = OpenedCopySource::open(fixture.path(), LocalSymlinkPolicy::Reject, None, &budget)
            .err()
            .expect("directory is not a regular file");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(std::fs::read(&file).expect("source intact"), b"source");
    }
}
