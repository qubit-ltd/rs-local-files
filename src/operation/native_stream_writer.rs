// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::task::Context;
use std::task::Poll;

use super::LocalStreamCompletion;
use super::LocalStreamRequest;

/// Private route for writing from an existing shared stream payload.
pub(super) trait NativeStreamWriter: Send + Sync {
    /// Installs the native handle after an empty managed owner has been
    /// admitted, while its ResourceRef still prevents cleanup from starting.
    ///
    /// Implementations transfer exclusive ownership to the managed worker.
    /// The default implementation reports that the owner has no installation
    /// route; implementations that support installation must reject a second
    /// handle.
    ///
    /// # Parameters
    ///
    /// * `native` - Exclusive native reader or writer handle to transfer.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` when the handle is installed.
    ///
    /// # Errors
    ///
    /// Returns an error when the owner does not support installation or
    /// already contains a native handle.
    fn install_native(&self, _native: super::LocalNativeStream) -> io::Result<()> {
        Err(io::Error::other(
            "local stream owner cannot accept a native handle",
        ))
    }

    /// Polls one write attempt starting at `offset` in the original payload.
    ///
    /// # Parameters
    ///
    /// * `cx` - Poll context used to register the task waker.
    /// * `request` - Original write request and shared payload.
    /// * `offset` - Number of payload bytes already confirmed written.
    fn poll_native_write(
        &self,
        cx: &mut Context<'_>,
        request: &LocalStreamRequest,
        offset: usize,
    ) -> Poll<io::Result<LocalStreamCompletion>>;
}
