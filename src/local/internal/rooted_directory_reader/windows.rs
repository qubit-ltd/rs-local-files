// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Windows handle-relative lazy directory enumeration.

use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::File;
use std::io::Error;
use std::io::Result;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::ptr::null;
use std::ptr::null_mut;

use windows_sys::Wdk::Storage::FileSystem::FILE_OPEN;
use windows_sys::Wdk::Storage::FileSystem::FileDirectoryInformation;
use windows_sys::Wdk::Storage::FileSystem::NtQueryDirectoryFile;
use windows_sys::Win32::Foundation::STATUS_NO_MORE_FILES;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::RootedDirectoryReader;
use crate::local::internal::RootedDirectoryReadError;
use crate::local::internal::windows_rooted::native::nt_open_at;
use crate::local::internal::windows_rooted::native::nt_result;

/// Byte capacity used for each native directory-enumeration request.
const DIRECTORY_READ_BUFFER_SIZE: usize = 64 * 1024;

impl RootedDirectoryReader {
    /// Creates a lazy enumerator for an already-opened directory handle.
    ///
    /// # Parameters
    ///
    /// * `directory` - An open handle to the directory whose children will be
    ///   enumerated.
    pub(in crate::local::internal) fn new(directory: File) -> Self {
        Self {
            directory,
            buffer: vec![0_u64; DIRECTORY_READ_BUFFER_SIZE.div_ceil(size_of::<u64>())],
            used: 0,
            offset: 0,
            restart: true,
            exhausted: false,
        }
    }

    /// Reads the next child without following a final reparse point.
    ///
    /// Returns the next child name and opened handle in `Some`, or `None` after
    /// all native records are consumed. Returns an I/O error when native
    /// enumeration or child inspection fails.
    pub(crate) fn next_entry(&mut self) -> Result<Option<(OsString, File)>> {
        self.next_entry_with_context()
            .map_err(RootedDirectoryReadError::into_io_error)
    }

    /// Reads the next child while retaining whether a failure followed cursor
    /// advancement.
    pub(crate) fn next_entry_with_context(
        &mut self,
    ) -> std::result::Result<Option<(OsString, File)>, RootedDirectoryReadError> {
        #[cfg(feature = "test-support")]
        if crate::local::take_test_support("rooted-stream-read") {
            return Err(RootedDirectoryReadError::stream(crate::local::test_fault_error()));
        }
        loop {
            if self.offset >= self.used {
                self.read_next_buffer().map_err(RootedDirectoryReadError::stream)?;
                if self.exhausted {
                    return Ok(None);
                }
            }
            let (name, next_offset) = self.current_name().map_err(RootedDirectoryReadError::stream)?;
            self.offset = next_offset;
            if name == OsStr::new(".") || name == OsStr::new("..") {
                continue;
            }
            #[cfg(feature = "test-support")]
            if crate::local::take_test_support_on_nth("rooted-child-inspection-first", 1)
                || crate::local::take_test_support_on_nth("rooted-child-inspection", 2)
            {
                return Err(RootedDirectoryReadError::entry(name, crate::local::test_fault_error()));
            }
            let child = nt_open_at(&self.directory, &name, FILE_READ_ATTRIBUTES | SYNCHRONIZE, FILE_OPEN, 0)
                .map_err(|error| RootedDirectoryReadError::entry(name.clone(), error))?;
            return Ok(Some((name, child)));
        }
    }

    /// Requests the next batch of native directory records.
    /// Updates buffer bounds and marks exhaustion on `STATUS_NO_MORE_FILES`.
    /// Propagates native errors and rejects an unexpectedly empty result batch.
    fn read_next_buffer(&mut self) -> Result<()> {
        let mut status_block = IO_STATUS_BLOCK::default();
        // SAFETY: `buffer` and `status_block` are writable for this synchronous
        // request. All optional callback and filter pointers are null.
        let status = unsafe {
            NtQueryDirectoryFile(
                self.directory.as_raw_handle(),
                null_mut(),
                None,
                null(),
                &raw mut status_block,
                self.buffer.as_mut_ptr().cast(),
                DIRECTORY_READ_BUFFER_SIZE as u32,
                FileDirectoryInformation,
                false,
                null(),
                self.restart,
            )
        };
        if status == STATUS_NO_MORE_FILES {
            self.exhausted = true;
            self.used = 0;
            self.offset = 0;
            return Ok(());
        }
        nt_result(status)?;
        self.restart = false;
        self.used = status_block.Information.min(DIRECTORY_READ_BUFFER_SIZE);
        self.offset = 0;
        if self.used == 0 {
            return Err(Error::other("NtQueryDirectoryFile returned an empty record batch"));
        }
        Ok(())
    }

    /// Parses the current record and returns its name and next byte offset.
    /// Does not mutate iterator state. Rejects truncated headers/names, odd
    /// UTF-16 byte lengths, and invalid or overflowing next-record offsets.
    fn current_name(&self) -> Result<(OsString, usize)> {
        let (name, next) = super::parse_directory_entry_utf16(self.initialized_bytes(), self.offset)?;
        Ok((OsString::from_wide(&name), next))
    }

    /// Borrows the initialized bytes in the aligned native record buffer.
    fn initialized_bytes(&self) -> &[u8] {
        debug_assert!(self.used <= self.buffer.len() * std::mem::size_of::<u64>());
        // SAFETY: `buffer` is initialized `u64` storage and `used` is bounded
        // by its byte capacity. Its alignment is sufficient for byte access.
        unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), self.used) }
    }
}
