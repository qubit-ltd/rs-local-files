// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;

use qubit_io::TransferError;
use qubit_io::TransferProgress;

/// Wraps an I/O error at a byte-oriented transfer boundary.
///
/// # Parameters
///
/// - `error`: I/O failure to retain as the transfer cause.
pub(crate) fn io_error_to_transfer(error: io::Error) -> TransferError {
    TransferError::from_io(error, TransferProgress::AtLeast(0))
}

/// Converts a failed standard operation whose contract confirms no bytes
/// transferred.
///
/// # Parameters
///
/// - `error`: I/O failure to retain with an exact zero-byte progress claim.
pub(crate) fn io_exact_error_to_transfer(error: io::Error) -> TransferError {
    TransferError::from_io(error, TransferProgress::Exact(0))
}

/// Converts a failed standard read whose contract confirms no bytes
/// transferred.
///
/// # Parameters
///
/// - `error`: I/O failure to retain with an exact zero-byte progress claim.
#[cfg(any(test, windows))]
pub(crate) fn io_read_error_to_transfer(error: io::Error) -> TransferError {
    io_exact_error_to_transfer(error)
}

/// Keeps structured transfer diagnostics when an API returns `io::Error`.
///
/// # Parameters
///
/// - `error`: Structured transfer failure to retain as the I/O error payload.
pub(crate) fn transfer_error_to_io(error: TransferError) -> io::Error {
    io::Error::new(error.kind(), error)
}
