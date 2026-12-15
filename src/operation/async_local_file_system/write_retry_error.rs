// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;

/// Failure from a cooperative write-all loop, including completed progress.
#[derive(Debug)]
pub enum WriteRetryError {
    /// The operation requested a stop between write attempts.
    Stopped,
    /// A non-interruption write error ended the operation.
    Io(#[doc = "The underlying non-interruption write error."] io::Error),
}
