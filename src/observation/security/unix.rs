// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

use crate::LocalResult;
use crate::error::LocalFileError;
use crate::error::LocalFileErrorKind;
use crate::error::LocalFileOperation;
#[cfg(target_os = "linux")]
use crate::error::LocalResourceKind;
#[cfg(target_os = "linux")]
use crate::error::LocalResourceLimitError;
use crate::observation::LocalAccessObservation;
#[cfg(target_os = "linux")]
use crate::observation::LocalAclPresence;
use crate::observation::LocalFileIdentity;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::observation::LocalFileSystemLocality;
use crate::observation::LocalFileSystemObservation;
use crate::observation::LocalObservationRequirement;
use crate::observation::LocalSecurityObservation;
use crate::observation::LocalSecurityObservationOptions;
#[cfg(target_os = "linux")]
use crate::observation::LocalUnixAccessObservation;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::observation::LocalUnixFileSystemObservation;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::observation::LocalUnixPlatform;
#[cfg(target_os = "linux")]
const ACL_RETRIES: usize = 8;
#[cfg(target_os = "linux")]
const LINUX_ACL_VERSION: u32 = 2;
#[cfg(target_os = "linux")]
const LINUX_ACL_ENTRY_SIZE: usize = 8;

/// Collects security metadata from one retained Unix file descriptor.
///
/// The descriptor is checked before and after the queries so a changed file
/// identity is reported instead of combining observations from different files.
///
/// # Parameters
///
/// * `file` is the retained descriptor whose metadata is observed.
/// * `options` selects required facts and bounds ACL data.
pub(crate) fn query_security(
    file: &File,
    options: &LocalSecurityObservationOptions,
) -> LocalResult<LocalSecurityObservation> {
    let before = stat(file)?;
    #[allow(clippy::useless_conversion)]
    let device = u64::try_from(before.st_dev).map_err(|_| invalid_native_metadata())?;
    #[allow(clippy::useless_conversion)]
    let inode = u64::try_from(before.st_ino).map_err(|_| invalid_native_metadata())?;
    let identity = LocalFileIdentity::unix(device, inode);
    #[allow(clippy::unnecessary_fallible_conversions)]
    #[allow(clippy::useless_conversion)]
    let link_count = u64::try_from(before.st_nlink)
        .map(Some)
        .map_err(|_| invalid_native_metadata())?;
    let filesystem = query_filesystem(file, options.filesystem())?;
    let access = query_access(file, &before, options)?;
    let after = stat(file)?;
    if before.st_dev != after.st_dev || before.st_ino != after.st_ino {
        return Err(LocalFileError::new(
            LocalFileErrorKind::ChangedDuringRead,
            LocalFileOperation::Metadata,
        ));
    }
    Ok(LocalSecurityObservation::new(
        Some(identity),
        filesystem,
        access,
        link_count,
    ))
}

/// Reads metadata for the object referenced by `file` without resolving its
/// path.
///
/// # Parameters
///
/// * `file` is the open descriptor whose metadata is read.
fn stat(file: &File) -> LocalResult<libc::stat> {
    // SAFETY: `stat` is initialized by fstat on success and `file` owns a valid
    // descriptor.
    let mut stat = unsafe { std::mem::zeroed::<libc::stat>() };
    // SAFETY: the descriptor is borrowed for the duration of this call and the
    // output is writable.
    if unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } == -1 {
        return Err(io_error(io::Error::last_os_error()));
    }
    Ok(stat)
}

/// Applies a requested metadata query while preserving real I/O failures.
///
/// Unsupported native operations become absent values when optional and
/// requirement errors when required.
///
/// # Type Parameters
///
/// * `T` is the native fact returned by the query.
///
/// # Parameters
///
/// * `requirement` determines whether explicit lack of support is tolerated.
/// * `query` performs the native operation and returns its result.
///
/// # Returns
///
/// Returns a value when the query succeeds, `None` when an optional query is
/// explicitly unsupported, or an error for unsupported required facts.
///
/// # Errors
///
/// Returns a metadata error when a required fact is unsupported or the query
/// fails for another reason.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn requested_value<T>(
    requirement: LocalObservationRequirement,
    query: impl FnOnce() -> io::Result<T>,
) -> LocalResult<Option<T>> {
    match query() {
        Ok(value) => Ok(Some(value)),
        Err(error) if explicitly_unsupported(&error) => {
            if requirement == LocalObservationRequirement::Required {
                Err(LocalFileError::new(
                    LocalFileErrorKind::RequirementNotMet,
                    LocalFileOperation::Metadata,
                ))
            } else {
                Ok(None)
            }
        }
        Err(error) => Err(io_error(error)),
    }
}

/// Queries filesystem locality and native filesystem details when available.
///
/// # Parameters
///
/// * `file` is the retained descriptor used for the filesystem query.
/// * `requirement` determines whether unsupported facts are tolerated.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn query_filesystem(
    file: &File,
    requirement: LocalObservationRequirement,
) -> LocalResult<Option<LocalFileSystemObservation>> {
    requested_value(requirement, || filesystem_facts(file))
}

/// Reports the unsupported filesystem observation according to its requirement.
///
/// # Parameters
///
/// * `_file` is unused on targets without a filesystem query implementation.
/// * `requirement` determines whether unavailable facts are tolerated.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn query_filesystem(
    _file: &File,
    requirement: LocalObservationRequirement,
) -> LocalResult<Option<LocalFileSystemObservation>> {
    match requirement {
        LocalObservationRequirement::Optional => Ok(None),
        LocalObservationRequirement::Required => Err(LocalFileError::new(
            LocalFileErrorKind::RequirementNotMet,
            LocalFileOperation::Metadata,
        )
        .with_reason("filesystem facts are not implemented on this Unix target")),
    }
}

/// Reads Linux filesystem metadata and maps known filesystem identifiers to
/// locality.
///
/// # Parameters
///
/// * `file` is the retained descriptor whose filesystem is inspected.
#[cfg(target_os = "linux")]
fn filesystem_facts(file: &File) -> io::Result<LocalFileSystemObservation> {
    // SAFETY: `statfs` is initialized by fstatfs on success and the descriptor
    // is valid.
    let mut stats = unsafe { std::mem::zeroed::<libc::statfs>() };
    // SAFETY: the descriptor and writable output are valid for this call.
    if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stats) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let native_type = libc::c_ulong::from_ne_bytes(stats.f_type.to_ne_bytes());
    let locality = match u32::try_from(native_type).ok() {
        Some(fs_type) => match fs_type {
            0x6969 | 0x517B | 0xFF53 | 0xFE534D42 => LocalFileSystemLocality::Remote,
            0xEF53 | 0x58465342 | 0x01021994 | 0x794C7630 | 0x9123683E => LocalFileSystemLocality::Local,
            _ => LocalFileSystemLocality::Unknown,
        },
        None => LocalFileSystemLocality::Unknown,
    };
    // `c_ulong` is 32-bit on 32-bit Linux and 64-bit on 64-bit Linux.
    #[allow(clippy::useless_conversion)]
    let type_id = u64::from(native_type);
    Ok(LocalFileSystemObservation::new(
        locality,
        Some(LocalUnixFileSystemObservation::new(
            LocalUnixPlatform::Linux,
            type_id,
            None,
        )),
        None,
    ))
}

/// Reads macOS filesystem metadata and maps known filesystem names to locality.
///
/// # Parameters
///
/// * `file` is the retained descriptor whose filesystem is inspected.
#[cfg(target_os = "macos")]
fn filesystem_facts(file: &File) -> io::Result<LocalFileSystemObservation> {
    // SAFETY: `statfs` is initialized by fstatfs on success and the descriptor
    // is valid.
    let mut stats = unsafe { std::mem::zeroed::<libc::statfs>() };
    // SAFETY: the descriptor and writable output are valid for this call.
    if unsafe { libc::fstatfs(file.as_raw_fd(), &mut stats) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let type_name = unsafe { std::ffi::CStr::from_ptr(stats.f_fstypename.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let locality = match type_name.as_str() {
        "nfs" | "smbfs" | "webdav" => LocalFileSystemLocality::Remote,
        "apfs" | "hfs" | "ufs" => LocalFileSystemLocality::Local,
        _ => LocalFileSystemLocality::Unknown,
    };
    Ok(LocalFileSystemObservation::new(
        locality,
        Some(LocalUnixFileSystemObservation::new(
            LocalUnixPlatform::Darwin,
            u64::from(stats.f_type),
            Some(type_name),
        )),
        None,
    ))
}

/// Queries Linux access permissions and ACL presence from the retained
/// descriptor.
///
/// # Parameters
///
/// * `file` is the retained descriptor whose access facts are queried.
/// * `stat` is metadata already read from that same descriptor.
/// * `options` supplies the access requirement and ACL bounds.
#[cfg(target_os = "linux")]
fn query_access(
    file: &File,
    stat: &libc::stat,
    options: &LocalSecurityObservationOptions,
) -> LocalResult<Option<LocalAccessObservation>> {
    requested_value(options.access(), || query_linux_access(file, stat, options))
        .map(|value| value.map(|access| LocalAccessObservation::new(Some(access), None)))
}

/// Reports whether complete Unix ACL facts are unavailable on this target.
///
/// # Parameters
///
/// * `_file` and `_stat` retain the backend signature but are unused here.
/// * `options` determines whether unavailable ACL facts are tolerated.
#[cfg(not(target_os = "linux"))]
fn query_access(
    _file: &File,
    _stat: &libc::stat,
    options: &LocalSecurityObservationOptions,
) -> LocalResult<Option<LocalAccessObservation>> {
    match options.access() {
        LocalObservationRequirement::Optional => Ok(None),
        LocalObservationRequirement::Required => Err(LocalFileError::new(
            LocalFileErrorKind::RequirementNotMet,
            LocalFileOperation::Metadata,
        )
        .with_reason("complete Unix ACL facts cannot be queried within the configured bounds")),
    }
}

/// Reads permission bits, ownership relation, and both access and default ACLs.
///
/// # Parameters
///
/// * `file` is the retained descriptor used to read ACLs.
/// * `stat` supplies mode and owner metadata from that descriptor.
/// * `options` bounds ACL reads and decoded entries.
///
/// # Returns
///
/// Returns the mode, owner relation, and access/default ACL statuses.
///
/// # Errors
///
/// Returns an I/O error when reading or validating either ACL fails.
#[cfg(target_os = "linux")]
fn query_linux_access(
    file: &File,
    stat: &libc::stat,
    options: &LocalSecurityObservationOptions,
) -> io::Result<LocalUnixAccessObservation> {
    let access_acl = query_linux_acl(file, b"system.posix_acl_access\0", options)?;
    let default_acl = query_linux_acl(file, b"system.posix_acl_default\0", options)?;
    // SAFETY: geteuid has no preconditions.
    let owner_is_current_user = unsafe { libc::geteuid() } == stat.st_uid;
    #[allow(clippy::useless_conversion)]
    let mode = u32::try_from(stat.st_mode & 0o7777)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid native permission mode"))?;
    Ok(LocalUnixAccessObservation::new(
        mode,
        owner_is_current_user,
        access_acl,
        default_acl,
    ))
}

/// Queries one Linux POSIX ACL xattr through the retained object descriptor.
///
/// `Absent` and `NotSupported` are only returned for their corresponding
/// native statuses. Permission and ordinary I/O failures, malformed data,
/// allocation failures, and ACL resource-limit violations remain errors. The
/// bounded retry handles a size change between the length probe and read; it
/// never accepts a truncated prefix as a complete ACL.
///
/// # Parameters
///
/// * `file` is the retained file descriptor to query.
/// * `name` is a NUL-terminated Linux xattr name.
/// * `options` supplies the ACL byte and entry limits.
///
/// # Returns
///
/// Returns the ACL presence when the xattr is read successfully.
///
/// # Errors
///
/// Returns an I/O error for native query failures, malformed ACL data,
/// allocation failures, or configured resource-limit violations.
#[cfg(target_os = "linux")]
fn query_linux_acl(
    file: &File,
    name: &'static [u8],
    options: &LocalSecurityObservationOptions,
) -> io::Result<LocalAclPresence> {
    let mut buffer = Vec::new();
    for _ in 0..ACL_RETRIES {
        // SAFETY: xattr name is NUL-terminated; null output with size zero
        // requests its length.
        let length = unsafe { libc::fgetxattr(file.as_raw_fd(), name.as_ptr().cast(), std::ptr::null_mut(), 0) };
        if length == -1 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENODATA) {
                return Ok(LocalAclPresence::Absent);
            }
            if explicitly_unsupported(&error) {
                return Ok(LocalAclPresence::NotSupported);
            }
            return Err(error);
        }
        let length = usize::try_from(length).map_err(|_| invalid_acl())?;
        check_acl_length(length, options)?;
        buffer.clear();
        buffer
            .try_reserve_exact(length)
            .map_err(|_| io::Error::new(io::ErrorKind::OutOfMemory, "ACL allocation failed"))?;
        buffer.resize(length, 0);
        // SAFETY: the buffer has `length` writable bytes and the
        // descriptor/name remain valid.
        let read = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr().cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        if read == -1 {
            let error = io::Error::last_os_error();
            if acl_read_requires_retry(&error) {
                continue;
            }
            return Err(error);
        }
        if usize::try_from(read).ok() != Some(length) {
            continue;
        }
        if buffer.is_empty() {
            return Err(invalid_acl());
        }
        validate_linux_acl(&buffer, options.max_acl_entries())?;
        return Ok(LocalAclPresence::Present);
    }
    Err(io::Error::other("ACL changed during bounded read retries"))
}

/// Validates the Linux POSIX ACL v2 header, entries, and structural
/// constraints.
///
/// # Parameters
///
/// * `bytes` contains the complete ACL value, including its version header.
/// * `max_entries` optionally limits the number of ACL entries accepted.
#[cfg(target_os = "linux")]
fn validate_linux_acl(bytes: &[u8], max_entries: Option<usize>) -> io::Result<()> {
    if bytes.len() < 4 || u32::from_le_bytes(bytes[0..4].try_into().map_err(|_| invalid_acl())?) != LINUX_ACL_VERSION {
        return Err(invalid_acl());
    }
    let entries_bytes = bytes.len() - 4;
    if !entries_bytes.is_multiple_of(LINUX_ACL_ENTRY_SIZE) {
        return Err(invalid_acl());
    }
    let entries = entries_bytes / LINUX_ACL_ENTRY_SIZE;
    if let Some(max) = max_entries
        && entries > max
    {
        return Err(io::Error::other(
            LocalResourceLimitError::new(LocalResourceKind::AclEntries, max, max, entries).with_observed(entries),
        ));
    }
    let mut user_obj = 0;
    let mut group_obj = 0;
    let mut other = 0;
    let mut mask = 0;
    let mut named_entries = 0;
    for entry in bytes[4..].as_chunks::<LINUX_ACL_ENTRY_SIZE>().0 {
        let tag = u16::from_le_bytes(entry[0..2].try_into().map_err(|_| invalid_acl())?);
        let perm = u16::from_le_bytes(entry[2..4].try_into().map_err(|_| invalid_acl())?);
        let id = u32::from_le_bytes(entry[4..8].try_into().map_err(|_| invalid_acl())?);
        if !matches!(tag, 0x01 | 0x02 | 0x04 | 0x08 | 0x10 | 0x20) || perm & !0x7 != 0 {
            return Err(invalid_acl());
        }
        match tag {
            0x01 => {
                user_obj += 1;
                if id != u32::MAX {
                    return Err(invalid_acl());
                }
            }
            0x02 | 0x08 => {
                named_entries += 1;
                if id == u32::MAX {
                    return Err(invalid_acl());
                }
            }
            0x04 => {
                group_obj += 1;
                if id != u32::MAX {
                    return Err(invalid_acl());
                }
            }
            0x10 => {
                mask += 1;
                if id != u32::MAX {
                    return Err(invalid_acl());
                }
            }
            0x20 => {
                other += 1;
                if id != u32::MAX {
                    return Err(invalid_acl());
                }
            }
            _ => unreachable!(),
        }
    }
    if user_obj != 1 || group_obj != 1 || other != 1 || mask > 1 || (named_entries > 0 && mask != 1) {
        return Err(invalid_acl());
    }
    Ok(())
}

/// Converts a native metadata I/O error into the crate's metadata error type.
///
/// # Parameters
///
/// * `error` is the native failure to preserve in the crate error.
fn io_error(error: io::Error) -> LocalFileError {
    LocalFileError::from_io(LocalFileOperation::Metadata, None, None, error)
}

/// Creates the invalid-data error used for malformed Linux ACL values.
#[cfg(target_os = "linux")]
fn invalid_acl() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed POSIX ACL")
}

/// Creates a data-corruption error for unrepresentable native metadata.
fn invalid_native_metadata() -> LocalFileError {
    LocalFileError::new(LocalFileErrorKind::DataCorruption, LocalFileOperation::Metadata)
}

/// Recognizes native error codes that explicitly indicate an unsupported
/// operation.
///
/// # Parameters
///
/// * `error` is the native error whose status code is inspected.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn explicitly_unsupported(error: &io::Error) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| code == libc::ENOTSUP || code == libc::EOPNOTSUPP || code == libc::ENOSYS)
}

/// Identifies ACL read errors that indicate the value changed after its length
/// probe.
///
/// # Parameters
///
/// * `error` is the native ACL read error to classify.
#[cfg(any(target_os = "linux", test))]
fn acl_read_requires_retry(error: &io::Error) -> bool {
    let Some(code) = error.raw_os_error() else {
        return false;
    };
    if code == libc::ERANGE {
        return true;
    }
    #[cfg(target_os = "linux")]
    if code == libc::ENODATA {
        return true;
    }
    false
}

/// Enforces the configured byte limit for a Linux ACL xattr.
///
/// # Parameters
///
/// * `length` is the probed ACL size in bytes.
/// * `options` supplies the optional maximum ACL byte count.
#[cfg(target_os = "linux")]
fn check_acl_size_io(length: usize, options: &LocalSecurityObservationOptions) -> io::Result<()> {
    if let Some(max) = options.max_acl_bytes()
        && length > max
    {
        return Err(io::Error::other(
            LocalResourceLimitError::new(LocalResourceKind::AclBytes, max, max, length).with_observed(length),
        ));
    }
    Ok(())
}

/// Checks ACL framing and configured byte and entry limits before allocation.
///
/// # Parameters
///
/// * `length` is the probed ACL size in bytes.
/// * `options` supplies the ACL byte and entry limits.
#[cfg(target_os = "linux")]
fn check_acl_length(length: usize, options: &LocalSecurityObservationOptions) -> io::Result<()> {
    check_acl_size_io(length, options)?;
    if length < 4 || !(length - 4).is_multiple_of(LINUX_ACL_ENTRY_SIZE) {
        return Err(invalid_acl());
    }
    let entries = (length - 4) / LINUX_ACL_ENTRY_SIZE;
    if let Some(max) = options.max_acl_entries()
        && entries > max
    {
        return Err(io::Error::other(
            LocalResourceLimitError::new(LocalResourceKind::AclEntries, max, max, entries).with_observed(entries),
        ));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use std::fs;

    use super::File;
    #[cfg(target_os = "linux")]
    use super::LocalAclPresence;
    use super::LocalFileErrorKind;
    use super::LocalObservationRequirement;
    #[cfg(target_os = "linux")]
    use super::LocalResourceKind;
    use super::LocalResult;
    use super::LocalSecurityObservationOptions;
    use super::acl_read_requires_retry;
    #[cfg(target_os = "linux")]
    use super::check_acl_length;
    use super::io;
    #[cfg(target_os = "linux")]
    use super::io_error;
    #[cfg(target_os = "linux")]
    use super::query_linux_acl;
    use super::query_security;
    use super::requested_value;
    #[cfg(target_os = "linux")]
    use super::validate_linux_acl;

    #[test]
    fn test_preserves_optional_permission_errors() {
        let denied = io::Error::from_raw_os_error(libc::EACCES);
        let result: LocalResult<Option<u8>> = requested_value(LocalObservationRequirement::Optional, || Err(denied));
        assert_eq!(
            result.expect_err("permission denial must propagate").kind(),
            LocalFileErrorKind::PermissionDenied
        );
    }

    #[test]
    fn test_retries_acl_length_change_errors() {
        assert!(acl_read_requires_retry(&io::Error::from_raw_os_error(libc::ERANGE)));
        #[cfg(target_os = "linux")]
        assert!(acl_read_requires_retry(&io::Error::from_raw_os_error(libc::ENODATA)));
        assert!(!acl_read_requires_retry(&io::Error::from_raw_os_error(libc::EACCES)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_zero_acl_byte_limit_rejects_nonempty_acl() {
        let acl = [
            2, 0, 0, 0, 1, 0, 7, 0, 0xff, 0xff, 0xff, 0xff, 4, 0, 5, 0, 0xff, 0xff, 0xff, 0xff, 0x20, 0, 0, 0, 0xff,
            0xff, 0xff, 0xff,
        ];
        assert!(validate_linux_acl(&acl, None).is_ok());
        assert!(validate_linux_acl(&acl, Some(0)).is_err());
        let options = LocalSecurityObservationOptions::new().with_max_acl_bytes(0);
        let result = io_error(check_acl_length(acl.len(), &options).unwrap_err());
        assert_eq!(result.kind(), LocalFileErrorKind::ResourceLimit);
        let limit = result.resource_limit_error().expect("structured ACL byte limit");
        assert_eq!(limit.resource(), LocalResourceKind::AclBytes);
        assert_eq!(limit.observed(), Some(acl.len()));

        let options = LocalSecurityObservationOptions::new().with_max_acl_entries(0);
        let result = io_error(check_acl_length(acl.len(), &options).unwrap_err());
        let limit = result.resource_limit_error().expect("structured ACL entry limit");
        assert_eq!(limit.resource(), LocalResourceKind::AclEntries);
        assert_eq!(limit.observed(), Some(3));
    }

    #[test]
    fn test_requested_values_keep_success_and_distinguish_unsupported() {
        for requirement in [
            LocalObservationRequirement::Optional,
            LocalObservationRequirement::Required,
        ] {
            assert_eq!(
                requested_value(requirement, || Ok(17)).expect("available fact"),
                Some(17)
            );
            for code in [libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS] {
                let result: LocalResult<Option<u8>> =
                    requested_value(requirement, || Err(io::Error::from_raw_os_error(code)));
                match requirement {
                    LocalObservationRequirement::Optional => {
                        assert_eq!(result.expect("optional unsupported fact"), None)
                    }
                    LocalObservationRequirement::Required => {
                        let error = result.expect_err("required unsupported fact");
                        assert_eq!(error.kind(), LocalFileErrorKind::RequirementNotMet);
                        assert_eq!(error.operation(), super::LocalFileOperation::Metadata);
                    }
                }
            }
        }
    }

    #[test]
    fn test_requested_values_preserve_real_io_failures() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let missing = directory.path().join("missing");
        for requirement in [
            LocalObservationRequirement::Optional,
            LocalObservationRequirement::Required,
        ] {
            let native = File::open(&missing).expect_err("missing file");
            let code = native.raw_os_error();
            let result: LocalResult<Option<File>> = requested_value(requirement, || Err(native));
            let error = result.expect_err("ordinary I/O failure must propagate");
            assert_eq!(error.kind(), LocalFileErrorKind::NotFound);
            assert_eq!(error.operation(), super::LocalFileOperation::Metadata);
            assert_eq!(error.io_error().expect("retained native error").raw_os_error(), code);

            let result: LocalResult<Option<u8>> = requested_value(requirement, || {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no explicit native unsupported status",
                ))
            });
            let error = result.expect_err("only native unsupported statuses may suppress a fact");
            assert_eq!(error.kind(), LocalFileErrorKind::Unsupported);
            assert_eq!(error.io_error_kind(), io::ErrorKind::Unsupported);
        }
        assert!(!acl_read_requires_retry(&io::Error::other("ordinary read failure")));
        let error = super::invalid_native_metadata();
        assert_eq!(error.kind(), LocalFileErrorKind::DataCorruption);
        assert_eq!(error.operation(), super::LocalFileOperation::Metadata);
    }

    #[cfg(target_os = "linux")]
    fn acl_bytes(entries: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut bytes = 2_u32.to_le_bytes().to_vec();
        for (tag, permissions, id) in entries {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(permissions.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        bytes
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_acl_accepts_base_mask_and_named_principals() {
        let base = [(0x01, 7, u32::MAX), (0x04, 5, u32::MAX), (0x20, 0, u32::MAX)];
        for extra in [
            vec![],
            vec![(0x10, 5, u32::MAX)],
            vec![(0x02, 6, 1000), (0x08, 4, 2000), (0x10, 7, u32::MAX)],
        ] {
            let mut entries = base.to_vec();
            entries.extend(extra);
            let bytes = acl_bytes(&entries);
            validate_linux_acl(&bytes, Some(entries.len())).expect("valid complete ACL");
            let options = LocalSecurityObservationOptions::new()
                .with_max_acl_bytes(bytes.len())
                .with_max_acl_entries(entries.len());
            check_acl_length(bytes.len(), &options).expect("exact limits are inclusive");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_acl_rejects_malformed_headers_and_entries() {
        let base = vec![(0x01, 7, u32::MAX), (0x04, 5, u32::MAX), (0x20, 0, u32::MAX)];
        let mut malformed = vec![vec![], vec![2, 0, 0], 1_u32.to_le_bytes().to_vec(), vec![2, 0, 0, 0, 1]];
        malformed.push(acl_bytes(&[]));
        for index in 0..base.len() {
            let mut entries = base.clone();
            entries.remove(index);
            malformed.push(acl_bytes(&entries));
            let mut entries = base.clone();
            entries.push(base[index]);
            malformed.push(acl_bytes(&entries));
            let mut entries = base.clone();
            entries[index].2 = 42;
            malformed.push(acl_bytes(&entries));
        }
        for extra in [
            vec![(0x40, 7, u32::MAX)],
            vec![(0x10, 8, u32::MAX)],
            vec![(0x10, 7, 42)],
            vec![(0x10, 7, u32::MAX), (0x10, 5, u32::MAX)],
            vec![(0x02, 7, u32::MAX), (0x10, 7, u32::MAX)],
            vec![(0x08, 7, u32::MAX), (0x10, 7, u32::MAX)],
            vec![(0x02, 7, 1000)],
            vec![(0x08, 7, 2000)],
        ] {
            let mut entries = base.clone();
            entries.extend(extra);
            malformed.push(acl_bytes(&entries));
        }
        for bytes in malformed {
            let error = validate_linux_acl(&bytes, None).expect_err("malformed ACL must fail");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "ACL bytes: {bytes:?}");
            assert_eq!(error.to_string(), "malformed POSIX ACL");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_acl_length_and_decoding_keep_structured_limits() {
        let options = LocalSecurityObservationOptions::new();
        for length in [0, 1, 2, 3, 5, 11, 13] {
            assert_eq!(
                check_acl_length(length, &options)
                    .expect_err("invalid ACL framing")
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
        check_acl_length(4, &options).expect("header size is valid framing, even without semantic entries");
        let bytes = acl_bytes(&[(0x01, 7, u32::MAX), (0x04, 5, u32::MAX), (0x20, 0, u32::MAX)]);
        let error = io_error(validate_linux_acl(&bytes, Some(2)).expect_err("entry limit"));
        assert_eq!(error.kind(), LocalFileErrorKind::ResourceLimit);
        let limit = error.resource_limit_error().expect("structured limit");
        assert_eq!(limit.resource(), LocalResourceKind::AclEntries);
        assert_eq!(limit.observed(), Some(3));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_queries_present_acl_and_absent_default_acl_from_retained_file() {
        use std::os::unix::ffi::OsStrExt;

        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("acl-file");
        fs::write(&path, b"acl fixture").expect("create ACL fixture");
        let native_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("path has no NUL");
        let acl_name = c"system.posix_acl_access";
        let acl = acl_bytes(&[
            (0x01, 7, u32::MAX),
            (0x02, 4, 123456),
            (0x04, 5, u32::MAX),
            (0x10, 5, u32::MAX),
            (0x20, 0, u32::MAX),
        ]);
        // SAFETY: both pointers remain valid for this call and `acl` is a valid
        // Linux POSIX ACL v2 value with a named user and mask.
        let status = unsafe {
            libc::setxattr(
                native_path.as_ptr(),
                acl_name.as_ptr(),
                acl.as_ptr().cast(),
                acl.len(),
                0,
            )
        };
        if status == -1 {
            panic!("runner must support POSIX ACL fixtures: {}", io::Error::last_os_error());
        }

        let file = File::open(&path).expect("open retained ACL file");
        let options = LocalSecurityObservationOptions::new()
            .with_max_acl_bytes(acl.len())
            .with_max_acl_entries(5);
        assert_eq!(
            query_linux_acl(&file, b"system.posix_acl_access\0", &options).expect("read access ACL"),
            LocalAclPresence::Present,
        );
        assert_eq!(
            query_linux_acl(&file, b"system.posix_acl_default\0", &options).expect("read absent default ACL"),
            LocalAclPresence::Absent,
        );

        let too_small = LocalSecurityObservationOptions::new().with_max_acl_bytes(acl.len() - 1);
        let error = io_error(
            query_linux_acl(&file, b"system.posix_acl_access\0", &too_small)
                .expect_err("configured byte bound rejects the retained ACL"),
        );
        assert_eq!(error.kind(), LocalFileErrorKind::ResourceLimit);
        let limit = error.resource_limit_error().expect("structured byte limit");
        assert_eq!(limit.resource(), LocalResourceKind::AclBytes);
        assert_eq!(limit.observed(), Some(acl.len()));

        let too_few_entries = LocalSecurityObservationOptions::new().with_max_acl_entries(4);
        let error = io_error(
            query_linux_acl(&file, b"system.posix_acl_access\0", &too_few_entries)
                .expect_err("configured entry bound rejects the retained ACL"),
        );
        assert_eq!(error.kind(), LocalFileErrorKind::ResourceLimit);
        let limit = error.resource_limit_error().expect("structured entry limit");
        assert_eq!(limit.resource(), LocalResourceKind::AclEntries);
        assert_eq!(limit.observed(), Some(5));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_query_security_satisfies_required_filesystem_and_access_facts() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("required-security");
        fs::write(&path, b"required facts").expect("create fixture");
        let file = File::open(&path).expect("open retained file");
        let options = LocalSecurityObservationOptions::new()
            .with_filesystem(LocalObservationRequirement::Required)
            .with_access(LocalObservationRequirement::Required);

        let observation = query_security(&file, &options).expect("Linux supplies required security facts");
        assert!(observation.filesystem().is_some());
        assert!(observation.access().and_then(|value| value.unix()).is_some());
    }

    #[test]
    fn test_query_security_reports_metadata_from_the_retained_file() {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("observed");
        fs::write(&path, b"security facts").expect("create fixture");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).expect("set file mode");
        let file = File::open(&path).expect("open retained file");
        let metadata = file.metadata().expect("read fixture metadata");

        let observation =
            query_security(&file, &LocalSecurityObservationOptions::new()).expect("query retained file security facts");
        assert_eq!(
            observation.identity().expect("Unix identity"),
            &crate::observation::LocalFileIdentity::unix(metadata.dev(), metadata.ino())
        );
        assert_eq!(observation.link_count(), Some(1));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        assert!(observation.filesystem().is_some());

        #[cfg(target_os = "linux")]
        {
            use crate::observation::LocalAclPresence;

            let access = observation
                .access()
                .and_then(|value| value.unix())
                .expect("Unix access facts");
            assert_eq!(access.mode(), metadata.mode() & 0o7777);
            assert_eq!(
                access.owner_is_current_user(),
                metadata.uid() == unsafe { libc::geteuid() }
            );
            assert_eq!(access.access_acl(), LocalAclPresence::Absent);
            assert_eq!(access.default_acl(), LocalAclPresence::Absent);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_query_security_preserves_descriptor_metadata_failures() {
        use std::os::fd::AsRawFd;
        use std::os::fd::FromRawFd;

        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("closed-descriptor");
        fs::write(&path, b"descriptor failure").expect("create fixture");
        let source = File::open(&path).expect("open retained file");
        // Reserve a high descriptor number before closing it. Other parallel
        // tests allocate low descriptors, so they cannot reuse this number
        // between close and the fstat exercised by query_security.
        let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
        // SAFETY: getrlimit writes the complete rlimit structure on success.
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) }, 0);
        // SAFETY: successful getrlimit initialized the structure.
        let descriptor_limit = unsafe { limit.assume_init() }.rlim_cur;
        let duplicate_at = descriptor_limit.saturating_sub(1).min(65_535) as libc::c_int;
        // SAFETY: fcntl only reads the live source descriptor and returns a
        // new owned descriptor at or above the requested minimum.
        let duplicate = unsafe { libc::fcntl(source.as_raw_fd(), libc::F_DUPFD_CLOEXEC, duplicate_at) };
        assert!(duplicate >= duplicate_at, "duplicate should use a high descriptor");
        // SAFETY: `duplicate` was returned as a newly owned descriptor above.
        let retained = unsafe { File::from_raw_fd(duplicate) };
        drop(source);
        let file = std::mem::ManuallyDrop::new(retained);
        // SAFETY: this test intentionally closes the descriptor to verify that
        // the fstat failure is preserved by the metadata query. ManuallyDrop
        // prevents File from closing the same descriptor a second time.
        assert_eq!(unsafe { libc::close(file.as_raw_fd()) }, 0);

        let error = query_security(&file, &LocalSecurityObservationOptions::new())
            .expect_err("a closed retained descriptor cannot be observed");
        assert_eq!(error.operation(), super::LocalFileOperation::Metadata);
        assert_eq!(error.io_error().and_then(io::Error::raw_os_error), Some(libc::EBADF));
    }
}
