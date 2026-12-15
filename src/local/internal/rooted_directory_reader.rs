// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Platform-specific state for lazy Rooted directory enumeration.

// Implements Unix descriptor-relative directory enumeration.
#[cfg(unix)]
mod unix;
// Implements Windows handle-relative directory enumeration.
#[cfg(windows)]
mod windows;

use std::fs::File;
#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
use rustix::fs::Dir;

/// Lazily reads children from one already-opened Rooted directory.
#[derive(Debug)]
pub(crate) struct RootedDirectoryReader {
    /// Descriptor or handle retained for enumeration and child inspection.
    pub(super) directory: File,
    /// Native Unix directory stream.
    #[cfg(unix)]
    pub(super) stream: Dir,
    /// Path used only to enrich Unix native I/O errors.
    #[cfg(unix)]
    pub(super) diagnostic_path: PathBuf,
    /// Aligned storage for Windows native directory records.
    #[cfg(windows)]
    pub(super) buffer: Vec<u64>,
    /// Number of valid bytes currently in the Windows buffer.
    #[cfg(windows)]
    pub(super) used: usize,
    /// Offset of the next Windows native record within the buffer.
    #[cfg(windows)]
    pub(super) offset: usize,
    /// Whether the next Windows request must restart enumeration.
    #[cfg(windows)]
    pub(super) restart: bool,
    /// Whether Windows reported that enumeration is complete.
    #[cfg(windows)]
    pub(super) exhausted: bool,
}

impl RootedDirectoryReader {
    /// Duplicates the directory handle retained by this reader.
    ///
    /// # Returns
    ///
    /// The duplicated directory handle.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the underlying handle cannot be duplicated.
    #[inline]
    pub(crate) fn try_clone_directory(&self) -> std::io::Result<File> {
        self.directory.try_clone()
    }
}

/// Byte offset of `FileName` in `FILE_DIRECTORY_INFORMATION`.
#[cfg(any(windows, test))]
const FILE_DIRECTORY_INFORMATION_NAME_OFFSET: usize = 64;

/// Parses a Windows directory record from unaligned native bytes.
///
/// # Parameters
///
/// - `bytes` is the valid portion of the native result buffer.
/// - `offset` is the byte offset of the record within `bytes`.
///
/// # Returns
///
/// The decoded UTF-16 name and absolute offset of the next record.
///
/// # Errors
///
/// Returns an error for truncated headers or names and invalid record offsets.
#[cfg(any(windows, test))]
fn parse_directory_entry_utf16(bytes: &[u8], offset: usize) -> std::io::Result<(Vec<u16>, usize)> {
    use std::io::Error;

    if offset > bytes.len() || bytes.len() - offset < FILE_DIRECTORY_INFORMATION_NAME_OFFSET {
        return Err(Error::other("truncated directory record header"));
    }
    let next_entry_offset = u32::from_ne_bytes(bytes[offset..offset + 4].try_into().expect("fixed header slice"));
    let name_length =
        u32::from_ne_bytes(bytes[offset + 60..offset + 64].try_into().expect("fixed header slice")) as usize;
    if !name_length.is_multiple_of(2) {
        return Err(Error::other("directory record name has an invalid length"));
    }
    let name_start = offset + FILE_DIRECTORY_INFORMATION_NAME_OFFSET;
    let name_end = name_start
        .checked_add(name_length)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| Error::other("truncated directory record name"))?;
    let name = bytes[name_start..name_end]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[low, high]| u16::from_le_bytes([*low, *high]))
        .collect();
    let next = if next_entry_offset == 0 {
        bytes.len()
    } else {
        offset
            .checked_add(next_entry_offset as usize)
            .filter(|next| *next > offset && *next <= bytes.len())
            .ok_or_else(|| Error::other("directory record offset overflowed"))?
    };
    Ok((name, next))
}

#[cfg(test)]
mod parser_tests {
    use super::parse_directory_entry_utf16;

    fn record(size: usize, next: u32, name: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; size];
        bytes[..4].copy_from_slice(&next.to_ne_bytes());
        bytes[60..64].copy_from_slice(&(name.len() as u32).to_ne_bytes());
        let available = size.saturating_sub(64).min(name.len());
        bytes[64..64 + available].copy_from_slice(&name[..available]);
        bytes
    }

    #[test]
    fn test_parses_name_at_non_eight_byte_aligned_next_offset() {
        let first = record(68, 69, &[b'a', 0]);
        let mut bytes = first;
        bytes.extend_from_slice(&record(69, 0, &[b'b', 0]));
        assert_eq!(parse_directory_entry_utf16(&bytes, 0).unwrap(), (vec![97], 69));
    }

    #[test]
    fn test_rejects_truncated_header_and_filename_and_odd_length() {
        assert!(parse_directory_entry_utf16(&[0; 63], 0).is_err());
        assert!(parse_directory_entry_utf16(&record(65, 0, &[1, 0]), 0).is_err());
        assert!(parse_directory_entry_utf16(&record(65, 0, &[1]), 0).is_err());
        assert!(parse_directory_entry_utf16(&record(65, 66, &[]), 0).is_err());
    }

    #[test]
    fn test_accepts_buffer_tails_of_sixty_four_and_sixty_six_bytes() {
        let mut bytes = vec![0_u8; 65_536];
        let empty_name_offset = 65_536 - 64;
        bytes[empty_name_offset..].copy_from_slice(&record(64, 0, &[]));
        let (empty_name, next) = parse_directory_entry_utf16(&bytes, empty_name_offset).unwrap();
        assert!(empty_name.is_empty());
        assert_eq!(65_536, next);

        let one_unit_offset = 65_536 - 66;
        bytes[one_unit_offset..].copy_from_slice(&record(66, 0, &[b'a', 0]));
        let (one_unit_name, next) = parse_directory_entry_utf16(&bytes, one_unit_offset).unwrap();
        assert_eq!(vec![b'a' as u16], one_unit_name);
        assert_eq!(65_536, next);
    }
}
