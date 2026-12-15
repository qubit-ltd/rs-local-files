// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Linux and Android atomic extended-metadata preservation.
// Private behavior is covered through public integration tests.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::File;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result;
use std::os::fd::AsRawFd;

/// Maximum number of attempts for one xattr size race.
const XATTR_SIZE_RACE_ATTEMPTS: usize = 8;

/// Copies the complete descriptor-visible xattr set to staging.
///
/// Ordinary attributes are copied before security attributes so permission
/// changes cannot prevent the remaining metadata from being preserved.
///
/// # Parameters
/// - `source`: Open file whose extended attributes are copied.
/// - `staging`: Open file that receives the source attribute set.
///
/// # Errors
/// Returns an I/O error if listing, reading, writing, or removing an attribute
/// fails. Filesystems without xattr support are treated as exposing no
/// attributes.
pub(super) fn preserve_extended_metadata(source: &File, staging: &File) -> Result<()> {
    let source_names = list_xattrs(source)?;
    #[cfg(feature = "test-support")]
    let source_names = {
        let mut source_names = source_names;
        if super::super::test_support::is_enabled("atomic-metadata-security-name") {
            let _ = source_names.insert(b"security.coverage-missing".to_vec());
        }
        source_names
    };
    #[cfg(feature = "test-support")]
    let staging_names = if super::super::test_support::is_enabled("atomic-metadata-staging-list") {
        Err(crate::local::test_fault_error())
    } else {
        list_xattrs(staging)
    }?;
    #[cfg(not(feature = "test-support"))]
    let staging_names = list_xattrs(staging)?;
    #[cfg(feature = "test-support")]
    let staging_names = {
        let mut staging_names = staging_names;
        if super::super::test_support::is_enabled("atomic-metadata-remove") {
            let _ = staging_names.insert(b"user.coverage-remove".to_vec());
        }
        staging_names
    };
    for name in staging_names.difference(&source_names) {
        remove_xattr(staging, name)?;
    }
    for name in ordered_names(&source_names) {
        let source_value = get_xattr(source, name)?;
        if get_optional_xattr(staging, name)?.as_deref() != Some(source_value.as_slice()) {
            set_xattr(staging, name, &source_value)?;
        }
    }
    Ok(())
}

/// Lists all extended-attribute names visible through a file descriptor.
///
/// # Parameters
/// - `file`: Open file whose attributes should be listed.
///
/// # Returns
/// A sorted set of attribute names, or an empty set when xattrs are
/// unsupported.
///
/// # Errors
/// Returns an I/O error when the native list operation fails.
fn list_xattrs(file: &File) -> Result<BTreeSet<Vec<u8>>> {
    let mut remaining_attempts = XATTR_SIZE_RACE_ATTEMPTS;
    loop {
        let length = match query_xattr_list_length(file) {
            Ok(0) => return Ok(BTreeSet::new()),
            Ok(length) => length,
            Err(error) if is_not_supported(&error) => {
                return Ok(BTreeSet::new());
            }
            Err(error) => return Err(error),
        };
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(length)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
        buffer.resize(length, 0);
        match read_xattr_list(file, &mut buffer) {
            Ok(read) => {
                buffer.truncate(read);
                return parse_xattr_names(&buffer);
            }
            Err(error) if error.raw_os_error() == Some(libc::ERANGE) && remaining_attempts > 1 => {
                remaining_attempts -= 1;
                continue;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Queries the buffer length required for descriptor-based xattr names.
///
/// # Parameters
/// - `file`: Open file whose extended attributes should be listed.
///
/// # Returns
/// Required buffer length in bytes, including zero for an empty list.
///
/// # Errors
/// Returns the native `flistxattr` error or a selected test fault.
fn query_xattr_list_length(file: &File) -> Result<usize> {
    #[cfg(feature = "test-support")]
    let forced_error = if super::super::test_support::is_enabled("atomic-metadata-not-supported") {
        Some(libc::ENOTSUP)
    } else if super::super::test_support::is_enabled("atomic-metadata-list") {
        Some(libc::EIO)
    } else {
        None
    };
    #[cfg(not(feature = "test-support"))]
    let forced_error = None;
    // SAFETY: the file descriptor is live and null output requests the current
    // list length without retaining pointers.
    let length = match forced_error {
        Some(_) => -1,
        None => unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0) },
    };
    xattr_size_result(length, forced_error)
}

/// Reads descriptor-based xattr names into a caller-provided buffer.
///
/// # Parameters
/// - `file`: Open file whose extended attributes should be listed.
/// - `buffer`: Writable storage sized by [`query_xattr_list_length`].
///
/// # Returns
/// Number of initialized bytes in `buffer`.
///
/// # Errors
/// Returns the native `flistxattr` error or a selected test fault.
fn read_xattr_list(file: &File, buffer: &mut [u8]) -> Result<usize> {
    #[cfg(feature = "test-support")]
    let forced_error = if super::super::test_support::is_enabled("atomic-metadata-list-read") {
        Some(libc::EIO)
    } else if super::super::test_support::is_enabled("atomic-metadata-list-range-persistent")
        || super::super::test_support::take("atomic-metadata-list-range")
    {
        Some(libc::ERANGE)
    } else if super::super::test_support::is_enabled("atomic-metadata-list-range") {
        Some(libc::EIO)
    } else {
        None
    };
    #[cfg(not(feature = "test-support"))]
    let forced_error = None;
    // SAFETY: `buffer` is writable for the requested length and the live
    // descriptor and buffer are not retained by the system call.
    let read = match forced_error {
        Some(_) => -1,
        None => unsafe { libc::flistxattr(file.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) },
    };
    xattr_size_result(read, forced_error)
}

/// Parses the NUL-separated name list returned by `flistxattr`.
///
/// # Parameters
/// - `buffer`: Initialized bytes containing zero-terminated attribute names.
///
/// # Returns
/// The distinct attribute names in sorted order; empty segments are ignored.
///
/// # Errors
/// This function currently cannot fail; the result type keeps parsing
/// composable with the native list operation.
fn parse_xattr_names(buffer: &[u8]) -> Result<BTreeSet<Vec<u8>>> {
    let mut names = BTreeSet::new();
    for name in buffer.split(|byte| *byte == 0) {
        if name.is_empty() {
            continue;
        }
        let _ = names.insert(name.to_vec());
    }
    Ok(names)
}

/// Returns names in deterministic order with security attributes last.
///
/// # Parameters
/// - `names`: Attribute names to order without modifying the source set.
///
/// # Returns
/// Borrowed names ordered with ordinary attributes before security ones.
#[must_use]
fn ordered_names(names: &BTreeSet<Vec<u8>>) -> Vec<&[u8]> {
    let mut ordinary = Vec::new();
    let mut security = Vec::new();
    for name in names {
        if name.starts_with(b"security.") {
            security.push(name.as_slice());
        } else {
            ordinary.push(name.as_slice());
        }
    }
    ordinary.extend(security);
    ordinary
}

/// Gets one required extended-attribute value, retrying size races.
///
/// # Parameters
/// - `file`: Open file containing the attribute.
/// - `name`: Attribute name as raw bytes.
///
/// # Returns
/// The attribute value read from the file.
///
/// # Errors
/// Returns `NotFound` if the source attribute disappears, or the underlying
/// I/O error if the name is invalid or a native lookup/read fails.
fn get_xattr(file: &File, name: &[u8]) -> Result<Vec<u8>> {
    #[cfg(feature = "test-support")]
    let name = if super::super::test_support::is_enabled("atomic-metadata-invalid-name") {
        b"user.coverage\0invalid".as_slice()
    } else {
        name
    };
    match get_xattr_inner(file, name)? {
        Some(value) => Ok(value),
        None => Err(Error::new(
            ErrorKind::NotFound,
            "source extended attribute disappeared during preservation",
        )),
    }
}

/// Gets an optional extended-attribute value, retrying size races.
///
/// # Parameters
/// - `file`: Open file containing the attribute.
/// - `name`: Attribute name as raw bytes.
///
/// # Returns
/// `Some(value)` when the attribute exists, or `None` when it is absent.
///
/// # Errors
/// Returns an I/O error when the name is invalid or a native lookup/read fails
/// for a reason other than the attribute being absent.
#[inline]
fn get_optional_xattr(file: &File, name: &[u8]) -> Result<Option<Vec<u8>>> {
    #[cfg(feature = "test-support")]
    if super::super::test_support::is_enabled("atomic-metadata-equal-value") {
        return Ok(Some(b"value".to_vec()));
    }
    get_xattr_inner(file, name)
}

/// Implements descriptor-based xattr lookup while retrying size races.
///
/// # Parameters
/// - `file`: Open file whose attribute is read.
/// - `name`: Native attribute name without an interior NUL byte.
///
/// # Returns
/// `Some(value)` if the attribute is read, or `None` if it disappears.
///
/// # Errors
/// Returns an I/O error for invalid names, native failures, or exhausted size
/// race retries.
fn get_xattr_inner(file: &File, name: &[u8]) -> Result<Option<Vec<u8>>> {
    let name = native_name(name)?;
    let mut remaining_attempts = XATTR_SIZE_RACE_ATTEMPTS;
    loop {
        let length = match query_xattr_value_length(file, &name) {
            Ok(length) => length,
            Err(error) if is_missing_xattr(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut value = Vec::new();
        value
            .try_reserve_exact(length)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?;
        value.resize(length, 0);
        #[cfg(feature = "test-support")]
        {
            if super::super::test_support::take("atomic-metadata-value-disappears") {
                remove_xattr(file, name.as_bytes())?;
            } else if super::super::test_support::take("atomic-metadata-value-growth-once") {
                set_xattr(file, name.as_bytes(), b"grown once")?;
            } else if super::super::test_support::take("atomic-metadata-zero-growth") && value.is_empty() {
                set_xattr(file, name.as_bytes(), b"grew")?;
            } else if super::super::test_support::is_enabled("atomic-metadata-value-growth-persistent") {
                let grown = vec![b'x'; length + 1];
                set_xattr(file, name.as_bytes(), &grown)?;
            }
        }
        match read_xattr_value(file, &name, &mut value) {
            Ok(read) if read <= value.len() => {
                value.truncate(read);
                return Ok(Some(value));
            }
            Ok(_) if remaining_attempts > 1 => {
                remaining_attempts -= 1;
                continue;
            }
            Ok(_) => return Err(Error::from_raw_os_error(libc::ERANGE)),
            Err(error) if error.raw_os_error() == Some(libc::ERANGE) && remaining_attempts > 1 => {
                remaining_attempts -= 1;
                continue;
            }
            Err(error) if is_missing_xattr(&error) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use std::fs::File;

    use super::get_xattr_inner;
    use super::remove_xattr;
    use super::set_xattr;

    #[test]
    fn test_get_xattr_retries_zero_capacity_growth() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let file = File::create(directory.path().join("fixture")).expect("fixture should be created");
        let name = b"user.qubit_q01_growth";
        if let Err(error) = set_xattr(&file, name, b"") {
            if super::is_not_supported(&error) {
                eprintln!("xattr growth path unavailable: {error}");
                return;
            }
            panic!("empty xattr setup failed: {error}");
        }
        let _fault = super::super::super::test_support::install_test_fault("atomic-metadata-zero-growth")
            .expect("growth checkpoint should install");
        assert_eq!(
            Some(b"grew".to_vec()),
            get_xattr_inner(&file, name).expect("xattr read should retry")
        );
    }

    #[test]
    fn test_get_xattr_handles_empty_value_growth_and_disappearance() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let file = File::create(directory.path().join("fixture")).expect("fixture should be created");
        let name = b"user.qubit_q01_states";
        if let Err(error) = set_xattr(&file, name, b"") {
            if super::is_not_supported(&error) {
                eprintln!("xattr state tests unavailable: {error}");
                return;
            }
            panic!("empty xattr setup failed: {error}");
        }
        assert_eq!(
            Some(Vec::new()),
            get_xattr_inner(&file, name).expect("empty xattr should read")
        );
        set_xattr(&file, name, b"longer value").expect("xattr should grow");
        assert_eq!(
            Some(b"longer value".to_vec()),
            get_xattr_inner(&file, name).expect("grown xattr should read")
        );
        remove_xattr(&file, name).expect("xattr should be removed");
        assert_eq!(
            None,
            get_xattr_inner(&file, name).expect("missing xattr should be absent")
        );
    }

    #[test]
    fn test_get_xattr_retries_nonzero_value_growth() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let file = File::create(directory.path().join("fixture")).expect("fixture should be created");
        let name = b"user.qubit_q01_nonzero_growth";
        if let Err(error) = set_xattr(&file, name, b"small") {
            if super::is_not_supported(&error) {
                eprintln!("xattr nonzero growth test unavailable: {error}");
                return;
            }
            panic!("xattr setup failed: {error}");
        }
        let _fault = super::super::super::test_support::install_test_fault("atomic-metadata-value-growth-once")
            .expect("nonzero growth fault should install");
        assert_eq!(
            Some(b"grown once".to_vec()),
            get_xattr_inner(&file, name).expect("nonzero xattr growth should retry")
        );
    }

    #[test]
    fn test_get_xattr_reports_disappearance_between_query_and_read() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let file = File::create(directory.path().join("fixture")).expect("fixture should be created");
        let name = b"user.qubit_q01_disappears";
        if let Err(error) = set_xattr(&file, name, b"value") {
            if super::is_not_supported(&error) {
                eprintln!("xattr disappearance test unavailable: {error}");
                return;
            }
            panic!("xattr setup failed: {error}");
        }
        let _fault = super::super::super::test_support::install_test_fault("atomic-metadata-value-disappears")
            .expect("disappearance fault should install");
        assert_eq!(
            None,
            get_xattr_inner(&file, name).expect("disappearing xattr should be absent")
        );
    }

    #[test]
    fn test_get_xattr_returns_erange_when_size_race_budget_is_exhausted() {
        let directory = tempfile::tempdir().expect("temporary directory should be created");
        let file = File::create(directory.path().join("fixture")).expect("fixture should be created");
        let name = b"user.qubit_q01_budget";
        if let Err(error) = set_xattr(&file, name, b"value") {
            if super::is_not_supported(&error) {
                eprintln!("xattr budget test unavailable: {error}");
                return;
            }
            panic!("xattr setup failed: {error}");
        }
        let _fault = super::super::super::test_support::install_test_fault("atomic-metadata-value-growth-persistent")
            .expect("persistent race fault should install");
        let error = get_xattr_inner(&file, name).expect_err("exhausted size races must fail");
        assert_eq!(Some(libc::ERANGE), error.raw_os_error());
    }
}

/// Queries the buffer length required for one descriptor-based xattr value.
///
/// # Parameters
/// - `file`: Open file containing the attribute.
/// - `name`: Native attribute name.
///
/// # Returns
/// Required value-buffer length in bytes.
///
/// # Errors
/// Returns the native `fgetxattr` error or a selected test fault.
fn query_xattr_value_length(file: &File, name: &CString) -> Result<usize> {
    #[cfg(feature = "test-support")]
    let forced_error = if super::super::test_support::is_enabled("atomic-metadata-source-missing") {
        Some(libc::ENODATA)
    } else if super::super::test_support::is_enabled("atomic-metadata-read") {
        Some(libc::EIO)
    } else {
        None
    };
    #[cfg(not(feature = "test-support"))]
    let forced_error = None;
    // SAFETY: the descriptor and name remain live, and null output asks only
    // for the current value length.
    let length = match forced_error {
        Some(_) => -1,
        None => unsafe { libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), std::ptr::null_mut(), 0) },
    };
    xattr_size_result(length, forced_error)
}

/// Reads one descriptor-based xattr value into a caller-provided buffer.
///
/// # Parameters
/// - `file`: Open file containing the attribute.
/// - `name`: Native attribute name.
/// - `value`: Writable storage sized by [`query_xattr_value_length`].
///
/// # Returns
/// Number of initialized bytes in `value`.
///
/// # Errors
/// Returns the native `fgetxattr` error or a selected test fault.
fn read_xattr_value(file: &File, name: &CString, value: &mut [u8]) -> Result<usize> {
    #[cfg(feature = "test-support")]
    let forced_error = if super::super::test_support::is_enabled("atomic-metadata-value-range-persistent") {
        Some(libc::ERANGE)
    } else if super::super::test_support::is_enabled("atomic-metadata-value-read") {
        Some(libc::EIO)
    } else {
        None
    };
    #[cfg(not(feature = "test-support"))]
    let forced_error = None;
    // SAFETY: `value` is writable for its full length and the descriptor and
    // name remain live for this non-retaining system call.
    let read = match forced_error {
        Some(_) => -1,
        None => unsafe { libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), value.as_mut_ptr().cast(), value.len()) },
    };
    xattr_size_result(read, forced_error)
}

/// Converts one size-returning xattr syscall result to an I/O result.
///
/// # Parameters
/// - `result`: Native byte count or `-1` on failure.
/// - `forced_error`: Test-support-only native error code selected for this
///   call.
///
/// # Returns
/// Nonnegative byte count returned by the native syscall.
///
/// # Errors
/// Returns the injected error or the operating system's last error when the
/// native syscall returns `-1`.
#[inline]
fn xattr_size_result(result: isize, forced_error: Option<i32>) -> Result<usize> {
    if result == -1 {
        Err(forced_error.map_or_else(Error::last_os_error, Error::from_raw_os_error))
    } else {
        Ok(result as usize)
    }
}

/// Sets one descriptor-based extended attribute, replacing any existing value.
///
/// # Parameters
/// - `file`: Open file that receives the attribute.
/// - `name`: Attribute name without an interior NUL byte.
/// - `value`: Attribute value bytes; an empty slice represents an empty value.
///
/// # Errors
/// Returns an I/O error if the name is invalid or the native write fails.
fn set_xattr(file: &File, name: &[u8], value: &[u8]) -> Result<()> {
    #[cfg(feature = "test-support")]
    let forced_error = super::super::test_support::is_enabled("atomic-metadata-write");
    #[cfg(not(feature = "test-support"))]
    let forced_error = false;
    let name = native_name(name)?;
    // SAFETY: the descriptor, name, and value remain live for the call, and
    // the supplied length matches the value buffer.
    let result = if forced_error {
        -1
    } else {
        unsafe { libc::fsetxattr(file.as_raw_fd(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0) }
    };
    if result == -1 {
        return Err(if forced_error {
            crate::local::test_fault_error()
        } else {
            Error::last_os_error()
        });
    }
    Ok(())
}

/// Removes one descriptor-based extended attribute if it is present.
///
/// # Parameters
/// - `file`: Open file from which the attribute is removed.
/// - `name`: Attribute name without an interior NUL byte.
///
/// # Errors
/// Returns an I/O error if the name is invalid or removal fails for a reason
/// other than the attribute already being absent.
fn remove_xattr(file: &File, name: &[u8]) -> Result<()> {
    #[cfg(feature = "test-support")]
    let forced_error = super::super::test_support::is_enabled("atomic-metadata-remove");
    #[cfg(not(feature = "test-support"))]
    let forced_error = false;
    let name = native_name(name)?;
    // SAFETY: the descriptor and name remain live for this non-retaining call.
    let result = if forced_error {
        -1
    } else {
        unsafe { libc::fremovexattr(file.as_raw_fd(), name.as_ptr()) }
    };
    if result == -1 {
        let error = if forced_error {
            crate::local::test_fault_error()
        } else {
            Error::last_os_error()
        };
        if is_missing_xattr(&error) {
            return Ok(());
        }
        return Err(error);
    }
    Ok(())
}

/// Converts an xattr name to a native C string for libc calls.
///
/// # Parameters
/// - `name`: Raw attribute name bytes.
///
/// # Returns
/// The NUL-terminated native name.
///
/// # Errors
/// Returns `InvalidData` when the name contains an interior NUL byte.
#[inline]
fn native_name(name: &[u8]) -> Result<CString> {
    match CString::new(name) {
        Ok(name) => Ok(name),
        Err(_) => Err(Error::new(
            ErrorKind::InvalidData,
            "extended-attribute name contains NUL",
        )),
    }
}

/// Reports whether an error indicates that the attribute is absent.
///
/// # Parameters
/// - `error`: Native or synthesized I/O error to inspect.
///
/// # Returns
/// `true` when the platform error code is `ENODATA`.
#[must_use]
#[inline]
fn is_missing_xattr(error: &Error) -> bool {
    error.raw_os_error() == Some(libc::ENODATA)
}

/// Reports whether the filesystem exposes no extended-attribute interface.
///
/// # Parameters
/// - `error`: Native or synthesized I/O error to inspect.
///
/// # Returns
/// `true` when the error code is `ENOTSUP` or `EOPNOTSUPP`.
#[must_use]
#[inline]
fn is_not_supported(error: &Error) -> bool {
    let code = error.raw_os_error();
    code == Some(libc::ENOTSUP) || code == Some(libc::EOPNOTSUPP)
}
