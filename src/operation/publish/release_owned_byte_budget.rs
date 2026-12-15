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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use super::ReleaseOwnedByteBudget;
    use crate::operation::internal::permits::PermitPool;

    #[test]
    fn test_release_owned_byte_budget_returns_all_reserved_capacity() {
        let pool = PermitPool::new(5);
        let permit = pool.try_acquire(5).expect("full reservation should succeed");
        assert_eq!(5, pool.used());

        drop(ReleaseOwnedByteBudget(Arc::new(Mutex::new(permit))));

        assert_eq!(0, pool.used());
    }
}
