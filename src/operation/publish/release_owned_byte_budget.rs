// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::sync::Arc;
use std::sync::Mutex;

/// Releases an operation's owned-byte reservation when its worker closure
/// exits.
pub(crate) struct ReleaseOwnedByteBudget(
    /// Shared owned-byte permit released when the guard is dropped.
    pub(crate) Arc<Mutex<crate::operation::internal::permits::Permit>>,
);

/// Returns the owned-byte capacity as soon as the worker closure ends.
impl Drop for ReleaseOwnedByteBudget {
    /// Shrinks the shared reservation to zero.
    fn drop(&mut self) {
        let mut permit = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let amount = permit.amount();
        permit.shrink(amount);
    }
}
