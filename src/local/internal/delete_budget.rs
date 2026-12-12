// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Shared cooperative resource accounting for recursive deletion.
// Covered by public Host and Rooted deletion-budget integration tests.

use std::io;
use std::path::Path;
use std::time::Instant;

use qubit_budget::InsufficientBudgetError;
use qubit_budget::ResourceBudget;

use crate::LocalDeleteOptions;
use crate::LocalResourceKind;
use crate::LocalResourceLimitError;

/// Resource state for one recursive deletion, including pending work paths.
#[derive(Debug)]
pub(crate) struct DeleteBudget {
    /// Immutable caller-selected limits.
    options: LocalDeleteOptions,
    /// Monotonic operation start used by cooperative deadline checks.
    started: Instant,
    /// Discovered entries remaining in the operation budget.
    entries: Option<ResourceBudget<LocalResourceKind, usize>>,
    /// Encoded native bytes retained by pending work paths.
    pending_bytes: usize,
}

impl DeleteBudget {
    /// Creates a fresh budget; no filesystem access or mutation is performed.
    ///
    /// # Parameters
    ///
    /// - `options`: Caller-selected limits for recursive deletion.
    /// - `started`: Monotonic start time used for cooperative deadline checks.
    ///
    /// # Returns
    ///
    /// A budget initialized with the selected limits and an empty pending-path
    /// queue.
    #[must_use]
    pub(crate) fn new(options: LocalDeleteOptions, started: Instant) -> Self {
        Self {
            options,
            started,
            entries: options
                .max_entries()
                .map(|limit| ResourceBudget::new(LocalResourceKind::Entry, limit)),
            pending_bytes: 0,
        }
    }

    /// Stops work when its configured elapsed-time limit has been reached.
    ///
    /// Returns `TimedOut` before the next native call; in-flight I/O cannot
    /// be interrupted by this cooperative deadline.
    ///
    /// # Returns
    ///
    /// `Ok(())` while the deadline has not expired.
    ///
    /// # Errors
    ///
    /// Returns `TimedOut` when the configured deadline has elapsed.
    pub(crate) fn check_deadline(&self) -> io::Result<()> {
        // Exercise expiry between native calls without timing-dependent tests.
        #[cfg(feature = "test-support")]
        let forced_expiry = [
            ("local-delete-deadline-2", 2),
            ("local-delete-deadline-3", 3),
            ("local-delete-deadline-6", 6),
            ("local-delete-deadline-7", 7),
            ("local-delete-deadline-8", 8),
            ("local-delete-deadline-9", 9),
        ]
        .into_iter()
        .any(|(name, occurrence)| crate::local::take_test_support_on_nth(name, occurrence))
            || crate::test_support::temp_cleanup_deadline_expired();
        #[cfg(not(feature = "test-support"))]
        let forced_expiry = false;
        if forced_expiry {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "recursive deletion deadline exceeded",
            ));
        }
        self.check_clock_deadline()
    }

    /// Checks elapsed-time expiry without consuming scheduler fault
    /// checkpoints.
    pub(crate) fn check_clock_deadline(&self) -> io::Result<()> {
        check_absolute_deadline(self.absolute_deadline()?)
    }

    /// Returns the absolute monotonic deadline shared with path resolution.
    pub(crate) fn absolute_deadline(&self) -> io::Result<Option<Instant>> {
        self.options.deadline().map_or(Ok(None), |duration| {
            self.started.checked_add(duration).map(Some).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "delete deadline exceeds the monotonic clock range",
                )
            })
        })
    }

    /// Charges a newly discovered entry before it is queued or inspected.
    ///
    /// `depth` is zero for the requested directory. Returns typed depth or
    /// entry budget facts, or `TimedOut`, without permitting unbudgeted work.
    ///
    /// # Parameters
    ///
    /// - `depth`: Depth of the discovered entry, with the requested directory
    ///   at zero.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the entry is within the configured budgets.
    ///
    /// # Errors
    ///
    /// Returns a quota error when the depth or entry limit is exceeded, or
    /// `TimedOut` when the configured deadline has elapsed.
    pub(crate) fn discover(&mut self, depth: usize) -> io::Result<()> {
        self.check_deadline()?;
        if let Some(limit) = self.options.max_depth()
            && depth > limit
        {
            return Err(resource_error(LocalResourceLimitError::new(
                LocalResourceKind::Depth,
                limit,
                0,
                depth,
            )));
        }
        if let Some(entries) = self.entries.as_mut() {
            entries.try_consume(1).map_err(|error| {
                let InsufficientBudgetError {
                    resource,
                    limit,
                    remaining,
                    requested,
                } = error;
                resource_error(LocalResourceLimitError::new(resource, limit, remaining, requested))
            })?;
        }
        Ok(())
    }

    /// Reserves encoded path bytes before adding `path` to pending work.
    ///
    /// Returns structured memory-budget facts on exhaustion or accounting
    /// overflow. The actively inspected path is not part of this queue limit.
    ///
    /// # Parameters
    ///
    /// - `path`: Path whose encoded native bytes are being reserved.
    ///
    /// # Returns
    ///
    /// `Ok(())` after the path's encoded native bytes have been reserved.
    ///
    /// # Errors
    ///
    /// Returns a quota error when the pending-path byte limit is exceeded or
    /// the byte counter would overflow.
    pub(crate) fn reserve_path(&mut self, path: &Path) -> io::Result<()> {
        let requested = path.as_os_str().len();
        let limit = self.options.max_pending_path_bytes().unwrap_or(usize::MAX);
        let remaining = limit.saturating_sub(self.pending_bytes);
        if requested > remaining {
            return Err(resource_error(LocalResourceLimitError::new(
                LocalResourceKind::PendingPathBytes,
                limit,
                remaining,
                requested,
            )));
        }
        self.pending_bytes += requested;
        Ok(())
    }

    /// Releases a previously reserved path when its work item is popped.
    ///
    /// # Parameters
    ///
    /// - `path`: Previously reserved path whose encoded native bytes are
    ///   released.
    ///
    /// # Panics
    ///
    /// Panics if `path` was not reserved or its encoded length exceeds the
    /// remaining pending-byte count.
    pub(crate) fn release_path(&mut self, path: &Path) {
        self.pending_bytes -= path.as_os_str().len();
    }
}

/// Checks an absolute deadline at a native-operation boundary.
///
/// This shares the scheduler's clock, including its deterministic test clock,
/// so platform preparation can recheck immediately before mutation.
///
/// # Parameters
///
/// * `deadline` is the absolute deadline to check, or `None` when unlimited.
///
/// # Errors
///
/// Returns `TimedOut` when the deadline has expired.
pub(crate) fn check_absolute_deadline(deadline: Option<Instant>) -> io::Result<()> {
    #[cfg(test)]
    let now = crate::tests::rooted::support::resolution_observation_tests::copy_budget_now(deadline);
    #[cfg(not(test))]
    let now = Instant::now();
    if deadline.is_some_and(|deadline| now >= deadline) {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "recursive deletion deadline exceeded",
        ));
    }
    Ok(())
}

/// Wraps typed budget facts for conversion by the public filesystem facade.
///
/// # Parameters
///
/// - `error`: Structured facts describing the exhausted resource budget.
///
/// # Returns
///
/// An I/O error with quota-exceeded kind and the supplied resource facts.
#[must_use]
fn resource_error(error: LocalResourceLimitError) -> io::Error {
    io::Error::new(io::ErrorKind::QuotaExceeded, error)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::Path;
    use std::time::Instant;

    use super::DeleteBudget;
    use crate::LocalDeleteOptions;
    use crate::LocalResourceKind;
    use crate::LocalResourceLimitError;

    #[test]
    fn test_rejected_pending_path_reservation_does_not_consume_reusable_capacity() {
        let mut budget = DeleteBudget::new(LocalDeleteOptions::new().with_max_pending_path_bytes(5), Instant::now());
        let first = Path::new("abc");
        budget.reserve_path(first).expect("first pending path should fit");

        let error = budget
            .reserve_path(Path::new("xyz"))
            .expect_err("second path must exceed remaining capacity");
        assert_eq!(error.kind(), io::ErrorKind::QuotaExceeded);
        let facts = error
            .get_ref()
            .and_then(|source| source.downcast_ref::<LocalResourceLimitError>())
            .expect("pending-path exhaustion must retain resource facts");
        assert_eq!(facts.resource(), LocalResourceKind::PendingPathBytes);
        assert_eq!(facts.limit(), 5);
        assert_eq!(facts.remaining(), 2);
        assert_eq!(facts.requested(), 3);
        assert_eq!(budget.pending_bytes, 3);

        budget
            .reserve_path(Path::new("de"))
            .expect("a rejected reservation must leave exact remaining capacity available");
        budget.release_path(first);
        budget
            .reserve_path(Path::new("xyz"))
            .expect("popping a path must return its capacity");
        assert_eq!(budget.pending_bytes, 5);
    }

    #[test]
    fn test_unbounded_pending_paths_reject_accounting_overflow_without_wrapping() {
        let mut budget = DeleteBudget::new(LocalDeleteOptions::new(), Instant::now());
        // Exercise a representable accumulated queue size without allocating an
        // enormous queue.
        budget.pending_bytes = usize::MAX;

        let error = budget
            .reserve_path(Path::new("x"))
            .expect_err("unbounded queues must reject counter overflow");
        assert_eq!(error.kind(), io::ErrorKind::QuotaExceeded);
        let facts = error
            .get_ref()
            .and_then(|source| source.downcast_ref::<LocalResourceLimitError>())
            .expect("overflow rejection must retain pending-path facts");
        assert_eq!(facts.resource(), LocalResourceKind::PendingPathBytes);
        assert_eq!(facts.limit(), usize::MAX);
        assert_eq!(facts.remaining(), 0);
        assert_eq!(facts.requested(), 1);
        assert_eq!(budget.pending_bytes, usize::MAX);
        budget
            .reserve_path(Path::new(""))
            .expect("an empty pending path must remain admissible at exact capacity");
    }

    #[test]
    fn test_depth_rejection_does_not_charge_entry_capacity() {
        let options = LocalDeleteOptions::new().with_max_depth(1).with_max_entries(1);
        let mut budget = DeleteBudget::new(options, Instant::now());

        let error = budget
            .discover(2)
            .expect_err("out-of-depth work must be rejected before charging an entry");
        let facts = error
            .get_ref()
            .and_then(|source| source.downcast_ref::<LocalResourceLimitError>())
            .expect("depth rejection must retain resource facts");
        assert_eq!(facts.resource(), LocalResourceKind::Depth);
        assert_eq!(facts.limit(), 1);
        assert_eq!(facts.remaining(), 0);
        assert_eq!(facts.requested(), 2);

        budget
            .discover(1)
            .expect("depth rejection must leave the entry budget intact");
        let error = budget
            .discover(0)
            .expect_err("the successful discovery must consume the sole entry");
        let facts = error
            .get_ref()
            .and_then(|source| source.downcast_ref::<LocalResourceLimitError>())
            .expect("entry rejection must retain resource facts");
        assert_eq!(facts.resource(), LocalResourceKind::Entry);
        assert_eq!(facts.limit(), 1);
        assert_eq!(facts.remaining(), 0);
        assert_eq!(facts.requested(), 1);
    }
}
