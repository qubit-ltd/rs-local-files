// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::sync::Arc;

use super::permit_state::PermitState;

/// Owns a portion of the capacity reserved from a permit pool.
pub(crate) struct Permit {
    /// Shared counter that enforces the pool capacity.
    pub(super) state: Arc<PermitState>,
    /// Number of units currently owned by this permit.
    pub(super) amount: usize,
}

impl Permit {
    /// Reports the number of units currently owned by this permit.
    pub(crate) fn amount(&self) -> usize {
        self.amount
    }

    /// Grows this reservation if the shared pool has enough remaining capacity.
    /// # Parameters
    /// - `amount` — additional units requested from the shared pool.
    pub(crate) fn grow(&mut self, amount: usize) -> bool {
        self.try_grow(amount).is_ok()
    }

    /// Grows the reservation and returns the pool facts observed on rejection.
    ///
    /// # Parameters
    /// - `amount` — additional units requested from the shared pool.
    ///
    /// # Returns
    /// `Ok(())` when acquired, otherwise the pool limit, available amount, and
    /// request.
    pub(crate) fn try_grow(&mut self, amount: usize) -> Result<(), (usize, usize, usize)> {
        if amount == 0 {
            return Ok(());
        }
        let Some(next_amount) = self.amount.checked_add(amount) else {
            return Err((self.state.limit, 0, amount));
        };
        let limit = self.state.limit;
        match self
            .state
            .used
            .try_fetch_update(|current| current.checked_add(amount).filter(|&next| next <= limit))
        {
            Ok(_) => {
                self.amount = next_amount;
                Ok(())
            }
            Err(observed) => Err((limit, limit.saturating_sub(observed), amount)),
        }
    }

    /// Releases up to the requested amount while keeping the remaining units.
    /// # Parameters
    /// - `amount` — maximum number of units to release.
    pub(crate) fn shrink(&mut self, amount: usize) {
        let released = amount.min(self.amount);
        self.amount -= released;
        self.state.used.fetch_sub(released);
    }
}

impl Drop for Permit {
    /// Returns all units still held when the permit is dropped.
    fn drop(&mut self) {
        self.state.used.fetch_sub(self.amount);
    }
}

#[cfg(test)]
mod tests {
    use super::super::permit_pool::PermitPool;

    #[test]
    fn test_try_grow_reports_capacity_from_rejected_observation() {
        let pool = PermitPool::new(3);
        let mut permit = pool.try_acquire(2).unwrap();

        assert_eq!(permit.try_grow(2), Err((3, 1, 2)));
        assert_eq!(pool.used(), 2);
    }
}
