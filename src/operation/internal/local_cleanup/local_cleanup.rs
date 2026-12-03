// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::sync::Arc;
use std::sync::Mutex;
#[cfg(test)]
use std::sync::mpsc::SyncSender;

use qubit_operation::AsyncCleanup;
use qubit_operation::CleanupContext;
use qubit_operation::CleanupFuture;
use qubit_operation::CleanupOutcome;

#[cfg(test)]
use super::CleanupPanicObservation;
use super::CleanupState;
use super::CleanupWait;
use super::cleanup_failure;
use super::cleanup_resource_with;
use super::publish_cleanup_result;
use crate::operation::executor::LocalCleanupExecutor;
use crate::operation::temp::LocalTempResource;

/// Runs native temporary-resource cleanup on the executor's reserved cleanup
/// queue.
///
/// The reservation keeps cleanup capacity available even when ordinary work has
/// filled the executor queue, so dropping an operation does not need to perform
/// filesystem I/O on the caller's thread.
pub struct LocalCleanup {
    /// Cleanup-only handle that owns the dedicated cleanup worker and queue.
    pub(in crate::operation) executor: LocalCleanupExecutor,
    /// One-shot panic injection attached to this cleanup policy instance.
    #[cfg(test)]
    pub(super) panic_during_cleanup: Mutex<Option<SyncSender<CleanupPanicObservation>>>,
    /// Poisons worker state locks once to exercise recovery paths.
    #[cfg(test)]
    pub(super) poison_state_locks: Mutex<bool>,
}

impl LocalCleanup {
    /// Creates a cleanup policy for the supplied executor.
    ///
    /// # Parameters
    ///
    /// * `executor` — executor that owns the cleanup worker and queue.
    pub(crate) fn new(executor: LocalCleanupExecutor) -> Self {
        Self {
            executor,
            #[cfg(test)]
            panic_during_cleanup: Mutex::new(None),
            #[cfg(test)]
            poison_state_locks: Mutex::new(false),
        }
    }

    /// Arms one synthetic panic while this instance borrows its owner.
    ///
    /// # Parameters
    ///
    /// * `sender` — receives observations from the injected panic path.
    #[cfg(test)]
    pub(super) fn inject_panic_during_cleanup(&self, sender: SyncSender<CleanupPanicObservation>) {
        *self
            .panic_during_cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(sender);
    }
}

impl AsyncCleanup<LocalTempResource> for LocalCleanup {
    /// Transfers the resource to the cleanup worker and waits for its result.
    ///
    /// If no cleanup permit is available or enqueueing fails, the original
    /// resource is returned in a failed outcome so the caller can recover it.
    ///
    /// # Parameters
    ///
    /// * `self` — shared cleanup policy used to access the executor.
    /// * `resource` — registered owner whose native handle must be released.
    /// * `_context` — framework cleanup context; cleanup does not depend on
    ///   cancellation state.
    fn cleanup(
        self: Arc<Self>,
        resource: LocalTempResource,
        _context: CleanupContext,
    ) -> CleanupFuture<LocalTempResource> {
        let reserved = resource.cleanup_permit.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(permit) = reserved.or_else(|| self.executor.reserve_cleanup()) else {
            let failure = cleanup_failure(&resource, "local cleanup queue capacity exhausted", None);
            return Box::pin(async move { CleanupOutcome::Failed { failure, resource } });
        };
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(Some(resource)),
        });
        #[cfg(test)]
        if std::mem::take(
            &mut *self
                .poison_state_locks
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        ) {
            crate::operation::poison_test_mutex(&state.result);
            crate::operation::poison_test_mutex(&state.pending_result);
            crate::operation::poison_test_mutex(&state.waker);
            crate::operation::poison_test_mutex(&state.owner);
        }
        #[cfg(test)]
        let panic_during_cleanup = self
            .panic_during_cleanup
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let worker_state = Arc::clone(&state);
        let job = Box::new(move || {
            let result = {
                let mut owner = worker_state.owner.lock().unwrap_or_else(|e| e.into_inner());
                let Some(resource) = owner.as_ref() else {
                    return;
                };
                let cleanup = cleanup_resource_with(resource, || {
                    #[cfg(test)]
                    if let Some(sender) = panic_during_cleanup {
                        let observation = CleanupPanicObservation {
                            owner_removed: false,
                            pending_result_empty: worker_state
                                .pending_result
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .is_none(),
                            result_empty: worker_state.result.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
                        };
                        let _ = sender.send(observation);
                        panic!("injected LocalCleanup panic while borrowing owner");
                    }
                });
                match cleanup {
                    Ok(()) => {
                        owner.take();
                        None
                    }
                    Err(error) => owner.take().map(|resource| (error, resource)),
                }
            };
            *worker_state.pending_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        });
        let completion_state = Arc::clone(&state);
        let completion = Box::new(move || publish_cleanup_result(&completion_state));
        if let Err((_job, _permit, _completion)) =
            self.executor.enqueue_cleanup_with_completion(job, permit, completion)
        {
            let resource = state
                .owner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("cleanup owner remains reserved when enqueue is rejected");
            let failure = cleanup_failure(&resource, "local cleanup worker is unavailable", None);
            return Box::pin(async move { CleanupOutcome::Failed { failure, resource } });
        }
        Box::pin(CleanupWait {
            state,
            marker: std::marker::PhantomData,
        })
    }
}
