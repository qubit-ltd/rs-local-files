// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::task::Context;
use std::task::Poll;

use qubit_atomic::atomic::primitive::AtomicBool;
use qubit_operation::ResourceRef;

use super::LocalWalkDriver;
use super::LocalWalkResource;
use super::WorkerCleanup;
use super::stream_state::resource_limit;
use super::worker_walk_close_state::WorkerWalkCloseState;
use super::worker_walk_command::WorkerWalkCommand;
use super::worker_walk_cursor::WorkerWalkCursor;
#[cfg(test)]
use super::worker_walk_inner::WalkBatchTransferObservation;
use super::worker_walk_inner::WorkerWalkInner;
use super::worker_walk_inner::dispose_panic_payload;

#[cfg(test)]
fn pause_walk_batch_transfer_test_gate(
    inner: &WorkerWalkInner,
    request_id: u64,
    observation: WalkBatchTransferObservation,
) {
    let gate = {
        let mut gate = inner
            .batch_transfer_test_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if gate.as_ref().is_some_and(|(target, _, _)| *target == request_id) {
            gate.take()
        } else {
            None
        }
    };
    if let Some((_, entered, resume)) = gate {
        entered
            .send(observation)
            .expect("batch transfer observer remains connected");
        resume
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("batch transfer test resumes worker");
    }
}

#[cfg(test)]
fn assert_nonempty_generated_batch(batch_len: usize) {
    assert!(batch_len > 0, "target request must hold a nonempty generated batch");
}

/// Collects one batch, preserving an iterator error that follows valid paths.
///
/// # Parameters
/// - `pending_entry` — path deferred by the previous byte-bounded batch.
/// - `pending_error` — error deferred after a nonempty successful prefix.
/// - `max_entries` — maximum paths to return in this batch.
/// - `max_bytes` — maximum encoded path bytes to return in this batch.
/// - `next` — source of the next native path or iterator error.
fn collect_walk_batch(
    pending_entry: &mut Option<PathBuf>,
    pending_error: &mut Option<io::Error>,
    max_entries: usize,
    max_bytes: usize,
    mut next: impl FnMut() -> Option<io::Result<PathBuf>>,
) -> (io::Result<Option<Vec<PathBuf>>>, bool) {
    if let Some(error) = pending_error.take() {
        return (Err(error), false);
    }
    let mut entries = Vec::new();
    let mut total_bytes = 0usize;
    let mut exhausted = false;
    for _ in 0..max_entries {
        let next_entry = pending_entry.take().map(Ok).or_else(&mut next);
        match next_entry {
            None => {
                exhausted = true;
                break;
            }
            Some(Err(error)) if entries.is_empty() => return (Err(error), false),
            Some(Err(error)) => {
                *pending_error = Some(error);
                break;
            }
            Some(Ok(path)) => {
                let size = path.as_os_str().as_encoded_bytes().len();
                // A path deferred to the next batch is retained lookahead.
                // Bound it separately and preserve the successful prefix
                // before reporting an oversized entry.
                if size > super::LOCAL_WALK_BATCH_BYTES {
                    let error = resource_limit("single walker path exceeds 256 KiB lookahead limit");
                    if entries.is_empty() {
                        return (Err(error), false);
                    }
                    *pending_error = Some(error);
                    break;
                }
                if size > max_bytes {
                    if entries.is_empty() {
                        // Preserve the public validator's oversized-path error.
                        entries.push(path);
                    } else {
                        *pending_entry = Some(path);
                    }
                    break;
                }
                let Some(next_total) = total_bytes.checked_add(size) else {
                    *pending_entry = Some(path);
                    break;
                };
                if next_total > max_bytes {
                    *pending_entry = Some(path);
                    break;
                }
                total_bytes = next_total;
                entries.push(path);
            }
        }
    }
    let result = if entries.is_empty() && exhausted {
        Ok(None)
    } else {
        Ok(Some(entries))
    };
    (result, exhausted)
}

/// Worker-backed batch driver for one native directory iterator.
pub(crate) struct WorkerWalkDriver(
    /// Shared iterator, request table, and cleanup state for this driver.
    Arc<WorkerWalkInner>,
);

impl WorkerWalkDriver {
    /// Registers a directory iterator and its budgets with the operation scope.
    ///
    /// # Parameters
    ///
    /// * `scope` - Operation scope that owns iterator cleanup.
    /// * `executor` - Serial I/O executor used by this walker.
    /// * `walker` - Exclusive native iterator to be advanced by the worker.
    /// * `buffer_budget` - 512 KiB reservation for one batch and one deferred
    ///   lookahead, each bounded by `LOCAL_WALK_BATCH_BYTES` (256 KiB).
    /// * `handle_budget` - Reservation retained while the iterator is open.
    pub(crate) fn managed(
        scope: &qubit_operation::OperationScope,
        executor: super::super::LocalIoExecutor,
        walker: crate::LocalDirectoryWalker,
        buffer_budget: Arc<Mutex<super::super::internal::permits::Permit>>,
        handle_budget: Arc<super::super::internal::permits::Permit>,
    ) -> io::Result<ResourceRef<LocalWalkResource>> {
        #[cfg(feature = "test-support")]
        let cleanup_test_path = walker.root().to_path_buf();
        let resources = scope
            .resource_scope(qubit_operation::ResourceScopeOptions { capacity: 1 })
            .map_err(|error| {
                release_buffer_budget(&buffer_budget);
                io::Error::other(error)
            })?;
        let cleanup_permit = executor.reserve_cleanup().ok_or_else(|| {
            release_buffer_budget(&buffer_budget);
            io::Error::new(io::ErrorKind::WouldBlock, "local cleanup capacity is full")
        })?;
        let cleanup = WorkerCleanup::<LocalWalkResource>::policy();
        let close_state = Arc::new(Mutex::new(WorkerWalkCloseState::default()));
        let driver = Self(Arc::new(WorkerWalkInner {
            executor,
            walker: Mutex::new(WorkerWalkCursor {
                walker: Some(walker),
                pending_entry: None,
                pending_error: None,
            }),
            commands: Mutex::new(HashMap::new()),
            stop_requested: AtomicBool::new(false),
            close_state: Arc::clone(&close_state),
            cleanup_permit: Mutex::new(Some(cleanup_permit)),
            #[cfg(feature = "test-support")]
            cleanup_test_path,
            _buffer_budget: buffer_budget,
            _handle_budget: Mutex::new(Some(handle_budget)),
            #[cfg(test)]
            batch_transfer_test_gate: Mutex::new(None),
            #[cfg(test)]
            panic_next_batch: AtomicBool::new(false),
            #[cfg(test)]
            cleanup_cursor_test_probe: Mutex::new(None),
        }));
        let retry_inner = Arc::clone(&driver.0);
        let resource = LocalWalkResource::new_native(
            driver,
            close_state,
            Arc::new(move || schedule_cleanup_attempt(Arc::clone(&retry_inner))),
        );
        match resources.manage_with(resource, Arc::clone(&cleanup)) {
            Ok(reference) => {
                *reference.resource_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(reference.id());
                Ok(reference)
            }
            Err(error) => {
                let (reason, resource, _) = error.into_parts();
                WorkerCleanup::<LocalWalkResource>::dispose(resource);
                Err(io::Error::other(format!("failed to register local walker: {reason:?}")))
            }
        }
    }
}

/// Returns byte capacity when native walker ownership was rejected before a
/// worker cleanup task could take responsibility for it.
///
/// # Parameters
///
/// * `budget` - Shared byte permit to release after native ownership is
///   dropped.
fn release_buffer_budget(budget: &Arc<Mutex<super::super::internal::permits::Permit>>) {
    let mut budget = budget.lock().unwrap_or_else(|error| error.into_inner());
    let reserved = budget.amount();
    budget.shrink(reserved);
}

impl LocalWalkDriver for WorkerWalkDriver {
    /// Advances the iterator once for the stable request and returns its batch.
    ///
    /// # Parameters
    ///
    /// * `cx` - Task context to wake when the worker produces a batch.
    /// * `request_id` - Stable identifier reused while polling the same batch.
    /// * `max_entries` - Maximum entries allowed in the returned batch.
    /// * `max_bytes` - Maximum encoded path bytes allowed in the batch.
    fn poll_batch(
        &self,
        cx: &mut Context<'_>,
        request_id: u64,
        max_entries: usize,
        max_bytes: usize,
    ) -> Poll<io::Result<Option<Vec<PathBuf>>>> {
        let completed = {
            let mut commands = self.0.commands.lock().unwrap_or_else(|e| e.into_inner());
            let result = commands.get_mut(&request_id).and_then(|command| command.result.take());
            let removed = result.as_ref().and_then(|_| commands.remove(&request_id));
            (result, removed)
        };
        if let Some(result) = completed.0 {
            if let Some(mut command) = completed.1 {
                drop_walk_waker(command.waker.take());
                drop(command);
            }
            return Poll::Ready(result);
        }

        let mut schedule = false;
        let (mut unused_waker, mut clone_panic) = match super::clone_poll_waker(cx.waker()) {
            Ok(waker) => (Some(waker), None),
            Err(payload) => (None, Some(payload)),
        };
        let mut discarded_command = None;
        let mut discarded_waker = None;
        {
            let mut commands = self.0.commands.lock().unwrap_or_else(|e| e.into_inner());
            if self.0.stop_requested.load() {
                drop(commands);
                drop_walk_waker(unused_waker.take());
                if let Some(payload) = clone_panic.take() {
                    dispose_panic_payload(payload);
                }
                return Poll::Ready(Ok(None));
            }
            if let Some(command) = commands.get_mut(&request_id) {
                if let Some(result) = command.result.take() {
                    discarded_command = commands.remove(&request_id);
                    drop(commands);
                    drop_walk_waker(unused_waker.take());
                    if let Some(mut command) = discarded_command.take() {
                        drop_walk_waker(command.waker.take());
                        drop(command);
                    }
                    if let Some(payload) = clone_panic.take() {
                        dispose_panic_payload(payload);
                    }
                    return Poll::Ready(result);
                }
                if let Some(waker) = unused_waker.take() {
                    discarded_waker = command.waker.replace(waker);
                }
            } else if let Some(waker) = unused_waker.take() {
                commands.insert(
                    request_id,
                    WorkerWalkCommand {
                        result: None,
                        waker: Some(waker),
                    },
                );
                schedule = true;
            }
        }
        drop(discarded_command);
        drop_walk_waker(discarded_waker);
        if let Some(payload) = clone_panic.take() {
            std::panic::resume_unwind(payload);
        }
        if schedule {
            let inner = Arc::clone(&self.0);
            let job = move || {
                let mut cursor_guard = None;
                let (result, panic_payload) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if inner.stop_requested.load() {
                        return Ok(None);
                    }
                    cursor_guard = Some(inner.walker.lock().unwrap_or_else(|e| e.into_inner()));
                    #[cfg(test)]
                    if inner
                        .panic_next_batch
                        .rmw(qubit_atomic::atomic::RmwOrder::SeqCst)
                        .swap(false)
                    {
                        std::panic::panic_any(super::WalkerWorkerPanicPayload);
                    }
                    let cursor = &mut **cursor_guard.as_mut().expect("walker cursor guard was acquired");
                    if cursor.walker.is_none() {
                        if let Some(error) = cursor.pending_error.take() {
                            return Err(error);
                        }
                        return Ok(None);
                    }
                    let WorkerWalkCursor {
                        walker,
                        pending_entry,
                        pending_error,
                    } = &mut *cursor;
                    let (result, exhausted) =
                        collect_walk_batch(pending_entry, pending_error, max_entries, max_bytes, || {
                            walker
                                .as_mut()
                                .and_then(Iterator::next)
                                .map(|result| result.map(|entry| entry.path().to_path_buf()).map_err(io::Error::other))
                        });
                    if exhausted {
                        walker.take();
                    }
                    result
                })) {
                    Ok(result) => (result, None),
                    Err(payload) => (
                        Err(io::Error::other("Unconfirmed: local walker worker panicked")),
                        Some(payload),
                    ),
                };
                #[cfg(test)]
                pause_walk_batch_transfer_test_gate(
                    &inner,
                    request_id,
                    WalkBatchTransferObservation {
                        batch_entries: result.as_ref().map_or(0, |batch| batch.as_ref().map_or(0, Vec::len)),
                        #[cfg(unix)]
                        batch_bytes: result.as_ref().ok().and_then(Option::as_ref).map_or(0, |entries| {
                            entries
                                .iter()
                                .map(|path| path.as_os_str().as_encoded_bytes().len())
                                .sum()
                        }),
                        #[cfg(unix)]
                        lookahead_bytes: cursor_guard
                            .as_ref()
                            .and_then(|cursor| cursor.pending_entry.as_ref())
                            .map_or(0, |path| path.as_os_str().as_encoded_bytes().len()),
                    },
                );
                let wake = {
                    let mut commands = inner.commands.lock().unwrap_or_else(|e| e.into_inner());
                    if inner.stop_requested.load() {
                        drop(result);
                        None
                    } else if let Some(command) = commands.get_mut(&request_id) {
                        command.result = Some(result);
                        command.waker.take()
                    } else {
                        drop(result);
                        None
                    }
                };
                drop(cursor_guard);
                if let Some(payload) = panic_payload {
                    dispose_panic_payload(payload);
                }
                if let Some(waker) = wake {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker.wake()));
                }
            };
            if self.0.executor.enqueue_task(job).is_err() {
                let removed = self
                    .0
                    .commands
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                if let Some(mut command) = removed {
                    drop_walk_waker(command.waker.take());
                    drop(command);
                }
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "local worker queue is full",
                )));
            }
        }
        Poll::Pending
    }

    /// Requests that the worker stop traversal and close the native iterator.
    fn request_stop(&self) {
        let first_request = !self.0.stop_requested.fetch_set();
        if !first_request {
            return;
        }
        let mut commands = self.0.commands.lock().unwrap_or_else(|e| e.into_inner());
        let abandoned_commands = std::mem::take(&mut *commands);
        drop(commands);
        drop_abandoned_walk_commands(abandoned_commands);
        schedule_cleanup_attempt(Arc::clone(&self.0));
    }

    /// Waits for confirmation that the native iterator has been closed.
    ///
    /// # Parameters
    ///
    /// * `cx` - Task context to wake when native closure completes.
    fn poll_closed(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.poll_closed(cx.waker())
    }
}

/// Schedules a fresh cleanup attempt while preserving the first close result.
///
/// # Parameters
///
/// * `inner` - Shared walker state that owns the cursor and cleanup permits.
fn schedule_cleanup_attempt(inner: Arc<WorkerWalkInner>) {
    let attempt_id = inner
        .close_state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .begin_attempt();
    let Some(attempt_id) = attempt_id else {
        return;
    };
    let cleanup_permit = inner
        .cleanup_permit
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .or_else(|| inner.executor.reserve_cleanup());
    let Some(cleanup_permit) = cleanup_permit else {
        let error = io::Error::new(
            io::ErrorKind::WouldBlock,
            "local walker cleanup capacity is unavailable",
        );
        inner.publish_close(Err(io::Error::new(error.kind(), error.to_string())));
        inner.finish_cleanup_attempt(attempt_id, Err(error));
        return;
    };

    let completion_result = Arc::new(Mutex::new(None));
    let job_result = Arc::clone(&completion_result);
    let job_inner = Arc::clone(&inner);
    let job: Box<dyn FnOnce() + Send> = Box::new(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
            #[cfg(feature = "test-support")]
            if crate::local::take_test_support_for_path("walker-cleanup-panic", &job_inner.cleanup_test_path) {
                panic!("injected walker cleanup task panic");
            }
            {
                #[cfg(test)]
                if let Some(probe) = job_inner
                    .cleanup_cursor_test_probe
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take()
                {
                    let cursor_was_locked = job_inner.walker.try_lock().is_err();
                    let _ = probe.send(cursor_was_locked);
                }
                let mut cursor = job_inner.walker.lock().unwrap_or_else(|error| error.into_inner());
                cursor.walker.take();
                cursor.pending_entry.take();
                cursor.pending_error.take();
            }
            job_inner.release_handle_budget();
            let mut buffer_budget = job_inner
                ._buffer_budget
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let reserved_bytes = buffer_budget.amount();
            buffer_budget.shrink(reserved_bytes);
            Ok(())
        }))
        .unwrap_or_else(|_| Err(io::Error::other("Unconfirmed: local walker cleanup task panicked")));
        *job_result.lock().unwrap_or_else(|error| error.into_inner()) = Some(result);
    });
    let completion_inner = Arc::clone(&inner);
    let completion: Box<dyn FnOnce() + Send> = Box::new(move || {
        let result = cleanup_job_result(
            completion_result
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take(),
        );
        completion_inner.publish_close(
            result
                .as_ref()
                .map(|_| ())
                .map_err(|error| io::Error::new(error.kind(), error.to_string())),
        );
        completion_inner.finish_cleanup_attempt(attempt_id, result);
    });

    let mut permit = Some(cleanup_permit);
    let mut job = Some(job);
    let mut completion = Some(completion);
    for _ in 0..8 {
        match inner.executor.enqueue_cleanup_with_completion(
            job.take().expect("cleanup job retained after enqueue rejection"),
            permit.take().expect("cleanup permit retained after enqueue rejection"),
            completion
                .take()
                .expect("cleanup completion retained after enqueue rejection"),
        ) {
            Ok(()) => return,
            Err((retry_job, retry_permit, retry_completion)) => {
                job = Some(retry_job);
                permit = Some(retry_permit);
                completion = Some(retry_completion);
            }
        }
    }
    *inner.cleanup_permit.lock().unwrap_or_else(|error| error.into_inner()) = permit;
    let error = io::Error::new(
        io::ErrorKind::WouldBlock,
        "reserved local walker cleanup queue is unavailable",
    );
    inner.publish_close(Err(io::Error::new(error.kind(), error.to_string())));
    inner.finish_cleanup_attempt(attempt_id, Err(error));
}

/// Returns a recorded cleanup result or a safe error for a missing result.
///
/// # Parameters
///
/// * `result` - Result recorded by the cleanup worker, if it completed.
///
/// # Returns
///
/// The worker result or an `Other` error that preserves the unconfirmed state.
///
/// # Errors
///
/// Returns the worker's error unchanged, or an `Other` error if no result was
/// recorded.
fn cleanup_job_result(result: Option<io::Result<()>>) -> io::Result<()> {
    result.unwrap_or_else(|| {
        Err(io::Error::other(
            "Unconfirmed: local walker cleanup result was not recorded",
        ))
    })
}

/// Drops a user-provided walker waiter without allowing its destructor panic
/// to replace a result that has already been removed from the command queue.
///
/// # Parameters
///
/// * `waker` - Optional waiter to destroy outside the command lock.
fn drop_walk_waker(waker: Option<std::task::Waker>) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(waker))) {
        dispose_panic_payload(payload);
    }
}

/// Drops command results before independently isolating each user waker's
/// destructor, so one panic cannot prevent the reserved cleanup task enqueue.
///
/// # Parameters
/// - `commands` — command results and waiters abandoned by a stop request.
fn drop_abandoned_walk_commands(commands: HashMap<u64, WorkerWalkCommand>) {
    let (results, wakers): (Vec<_>, Vec<_>) = commands
        .into_values()
        .map(|command| (command.result, command.waker))
        .unzip();
    drop(results);
    for waker in wakers.into_iter().flatten() {
        drop_walk_waker(Some(waker));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::future::Future;
    use std::io;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::task::Context;
    use std::task::Poll;
    use std::task::RawWaker;
    use std::task::RawWakerVTable;
    use std::task::Wake;
    use std::task::Waker;

    use qubit_atomic::atomic::primitive::AtomicBool;
    use qubit_atomic::atomic::primitive::AtomicUsize;
    use qubit_operation::ManagerOptions;
    use qubit_operation::OperationManager;
    use qubit_operation::OperationOutcome;

    use super::LocalWalkDriver;
    use super::WorkerWalkCloseState;
    use super::WorkerWalkCursor;
    use super::WorkerWalkDriver;
    use super::WorkerWalkInner;
    use super::assert_nonempty_generated_batch;
    use super::cleanup_job_result;
    use super::collect_walk_batch;
    use super::release_buffer_budget;
    use crate::LocalListOptions;
    use crate::operation::AsyncLocalFileSystem;
    use crate::operation::LocalExecutionConfig;
    use crate::operation::LocalIoExecutor;
    use crate::operation::internal::permits::PermitPool;
    #[cfg(unix)]
    use crate::operation::stream::LOCAL_WALK_BATCH_BYTES;

    #[test]
    fn test_rejected_walker_budget_release_recovers_poisoned_mutex() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(
            manager,
            LocalExecutionConfig {
                max_owned_bytes: 128,
                ..Default::default()
            },
        )
        .unwrap();
        let budget = Arc::new(Mutex::new(executor.reserve_bytes(128).unwrap()));
        let poison = Arc::clone(&budget);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = poison.lock().unwrap();
            panic!("poison rejected walker budget");
        }));

        release_buffer_budget(&budget);

        let amount = match budget.lock() {
            Ok(_) => panic!("budget mutex should remain poisoned"),
            Err(error) => error.into_inner().amount(),
        };
        assert_eq!(0, amount);
    }

    #[test]
    fn test_walker_cleanup_recovers_poisoned_owned_state() {
        fn poison<T>(mutex: &Mutex<T>) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = mutex.lock().unwrap();
                panic!("poison walker cleanup state");
            }));
        }

        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("entry"), b"x").unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let driver = direct_driver(&directory, executor);
        poison(driver.0.close_state.as_ref());
        poison(&driver.0.cleanup_permit);
        poison(&driver.0.cleanup_cursor_test_probe);
        poison(&driver.0.walker);
        poison(&driver.0._buffer_budget);

        driver.request_stop();
        block_on(poll_closed(&driver)).expect("cleanup recovers each poisoned owned-state lock");
    }

    #[test]
    fn test_missing_walker_cleanup_result_remains_unconfirmed() {
        let error = cleanup_job_result(None).expect_err("missing worker result is not confirmed");

        assert_eq!(io::ErrorKind::Other, error.kind());
        assert_eq!(
            "Unconfirmed: local walker cleanup result was not recorded",
            error.to_string()
        );
    }

    struct BatchWakerProbe {
        inner: Arc<WorkerWalkInner>,
        clones: AtomicUsize,
        drops: AtomicUsize,
        locked_callbacks: AtomicUsize,
    }

    struct PublishCloseDuringCloneProbe {
        state: Arc<Mutex<WorkerWalkCloseState>>,
    }

    unsafe fn publish_close_then_panic_clone(data: *const ()) -> RawWaker {
        // SAFETY: the probe outlives the compatibility close poll.
        let probe = unsafe { &*(data.cast::<PublishCloseDuringCloneProbe>()) };
        let waiters = probe
            .state
            .lock()
            .unwrap()
            .publish(Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "worker close failed during waker clone",
            )))
            .expect("close result must publish once");
        for waiter in waiters {
            waiter.wake();
        }
        crate::operation::poison_test_mutex(&probe.state);
        panic!("injected close waker clone panic after publication");
    }

    unsafe fn no_op_waker_callback(_: *const ()) {}

    static PUBLISH_CLOSE_THEN_PANIC_VTABLE: RawWakerVTable = RawWakerVTable::new(
        publish_close_then_panic_clone,
        no_op_waker_callback,
        no_op_waker_callback,
        no_op_waker_callback,
    );

    fn publish_close_then_panic_waker(probe: &PublishCloseDuringCloneProbe) -> Waker {
        // SAFETY: the probe remains alive until after the synchronous poll.
        unsafe {
            Waker::from_raw(RawWaker::new(
                probe as *const _ as *const (),
                &PUBLISH_CLOSE_THEN_PANIC_VTABLE,
            ))
        }
    }

    fn record_batch_waker_callback(probe: &BatchWakerProbe) {
        if probe.inner.commands.try_lock().is_err() {
            probe
                .locked_callbacks
                .rmw(qubit_atomic::atomic::RmwOrder::Relaxed)
                .fetch_add(1);
        }
    }

    unsafe fn batch_waker_clone(data: *const ()) -> RawWaker {
        // SAFETY: each raw waker owns one Arc reference; this callback
        // preserves it.
        let probe = std::mem::ManuallyDrop::new(unsafe { Arc::<BatchWakerProbe>::from_raw(data.cast()) });
        probe.clones.rmw(qubit_atomic::atomic::RmwOrder::Relaxed).fetch_add(1);
        record_batch_waker_callback(&probe);
        RawWaker::new(Arc::into_raw(Arc::clone(&probe)).cast(), &BATCH_WAKER_VTABLE)
    }

    unsafe fn batch_waker_wake(data: *const ()) {
        // SAFETY: wake consumes the Arc reference owned by this raw waker.
        let probe = unsafe { Arc::<BatchWakerProbe>::from_raw(data.cast()) };
        record_batch_waker_callback(&probe);
    }

    unsafe fn batch_waker_wake_by_ref(data: *const ()) {
        // SAFETY: ManuallyDrop preserves the Arc reference owned by this waker.
        let probe = std::mem::ManuallyDrop::new(unsafe { Arc::<BatchWakerProbe>::from_raw(data.cast()) });
        record_batch_waker_callback(&probe);
    }

    unsafe fn batch_waker_drop(data: *const ()) {
        // SAFETY: drop consumes the Arc reference owned by this raw waker.
        let probe = unsafe { Arc::<BatchWakerProbe>::from_raw(data.cast()) };
        probe.drops.rmw(qubit_atomic::atomic::RmwOrder::Relaxed).fetch_add(1);
        record_batch_waker_callback(&probe);
    }

    static BATCH_WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(
        batch_waker_clone,
        batch_waker_wake,
        batch_waker_wake_by_ref,
        batch_waker_drop,
    );

    fn batch_waker(probe: Arc<BatchWakerProbe>) -> Waker {
        // SAFETY: the callback vtable maintains one Arc reference per raw
        // waker.
        unsafe { Waker::from_raw(RawWaker::new(Arc::into_raw(probe).cast(), &BATCH_WAKER_VTABLE)) }
    }

    fn batch_waker_probe(inner: Arc<WorkerWalkInner>) -> Arc<BatchWakerProbe> {
        Arc::new(BatchWakerProbe {
            inner,
            clones: AtomicUsize::new(0),
            drops: AtomicUsize::new(0),
            locked_callbacks: AtomicUsize::new(0),
        })
    }

    struct PanicDropWakerProbe {
        drops: AtomicUsize,
        panic_on_drop: AtomicBool,
    }

    unsafe fn panic_drop_waker_clone(data: *const ()) -> RawWaker {
        let probe = std::mem::ManuallyDrop::new(unsafe { Arc::<PanicDropWakerProbe>::from_raw(data.cast()) });
        RawWaker::new(Arc::into_raw(Arc::clone(&probe)).cast(), &PANIC_DROP_WAKER_VTABLE)
    }

    unsafe fn panic_drop_waker_wake(data: *const ()) {
        unsafe { drop(Arc::<PanicDropWakerProbe>::from_raw(data.cast())) };
    }

    unsafe fn panic_drop_waker_wake_by_ref(data: *const ()) {
        let _probe = std::mem::ManuallyDrop::new(unsafe { Arc::<PanicDropWakerProbe>::from_raw(data.cast()) });
    }

    unsafe fn panic_drop_waker_drop(data: *const ()) {
        let probe = unsafe { Arc::<PanicDropWakerProbe>::from_raw(data.cast()) };
        probe.drops.rmw(qubit_atomic::atomic::RmwOrder::SeqCst).fetch_add(1);
        if probe
            .panic_on_drop
            .rmw(qubit_atomic::atomic::RmwOrder::SeqCst)
            .swap(false)
        {
            panic!("injected waiter destructor panic");
        }
    }

    static PANIC_DROP_WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(
        panic_drop_waker_clone,
        panic_drop_waker_wake,
        panic_drop_waker_wake_by_ref,
        panic_drop_waker_drop,
    );

    fn panic_drop_waker(probe: Arc<PanicDropWakerProbe>) -> Waker {
        // SAFETY: the callback vtable maintains one Arc reference per raw
        // waker.
        unsafe { Waker::from_raw(RawWaker::new(Arc::into_raw(probe).cast(), &PANIC_DROP_WAKER_VTABLE)) }
    }

    fn direct_driver(directory: &tempfile::TempDir, executor: LocalIoExecutor) -> WorkerWalkDriver {
        let handle_budget = Arc::new(PermitPool::new(1).try_acquire(1).unwrap());
        direct_driver_with_handle_budget(directory, executor, handle_budget)
    }

    fn direct_driver_with_handle_budget(
        directory: &tempfile::TempDir,
        executor: LocalIoExecutor,
        handle_budget: Arc<super::super::super::internal::permits::Permit>,
    ) -> WorkerWalkDriver {
        direct_driver_at(directory, &PathBuf::from("."), executor, handle_budget)
    }

    fn direct_driver_at(
        directory: &tempfile::TempDir,
        list_path: &Path,
        executor: LocalIoExecutor,
        handle_budget: Arc<super::super::super::internal::permits::Permit>,
    ) -> WorkerWalkDriver {
        let filesystem = crate::LocalFileSystem::rooted(directory.path()).unwrap();
        let walker = filesystem
            .list_with_options(list_path, &LocalListOptions::default())
            .unwrap();
        #[cfg(feature = "test-support")]
        let cleanup_test_path = walker.root().to_path_buf();
        let cleanup_permit = executor.reserve_cleanup().unwrap();
        let buffer_budget = Arc::new(Mutex::new(PermitPool::new(1).try_acquire(1).unwrap()));
        WorkerWalkDriver(Arc::new(WorkerWalkInner {
            executor,
            walker: Mutex::new(WorkerWalkCursor {
                walker: Some(walker),
                pending_entry: None,
                pending_error: None,
            }),
            commands: Mutex::new(HashMap::new()),
            stop_requested: AtomicBool::new(false),
            close_state: Arc::new(Mutex::new(WorkerWalkCloseState::default())),
            cleanup_permit: Mutex::new(Some(cleanup_permit)),
            #[cfg(feature = "test-support")]
            cleanup_test_path,
            _buffer_budget: buffer_budget,
            _handle_budget: Mutex::new(Some(handle_budget)),
            batch_transfer_test_gate: Mutex::new(None),
            panic_next_batch: AtomicBool::new(false),
            cleanup_cursor_test_probe: Mutex::new(None),
        }))
    }

    async fn poll_batch(
        driver: &WorkerWalkDriver,
        request_id: u64,
        max_entries: usize,
        max_bytes: usize,
    ) -> io::Result<Option<Vec<PathBuf>>> {
        std::future::poll_fn(|cx| driver.poll_batch(cx, request_id, max_entries, max_bytes)).await
    }

    fn poll_batch_bounded(
        driver: &WorkerWalkDriver,
        request_id: u64,
        max_entries: usize,
        max_bytes: usize,
    ) -> Option<io::Result<Option<Vec<PathBuf>>>> {
        let mut future = std::pin::pin!(poll_batch(driver, request_id, max_entries, max_bytes));
        let mut context = Context::from_waker(Waker::noop());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Poll::Ready(result) = future.as_mut().poll(&mut context) {
                return Some(result);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    async fn poll_closed(driver: &WorkerWalkDriver) -> io::Result<()> {
        std::future::poll_fn(|cx| driver.poll_closed(cx)).await
    }

    fn stop_driver(driver: &WorkerWalkDriver) {
        driver.request_stop();
        block_on(poll_closed(driver)).unwrap();
    }

    #[test]
    fn test_walk_batch_preserves_prefix_before_error() {
        let a = PathBuf::from("A");
        let b = PathBuf::from("B");
        let error = io::Error::new(io::ErrorKind::PermissionDenied, "E");
        let mut sequence = [Some(Ok(a.clone())), Some(Err(error)), Some(Ok(b.clone())), None].into_iter();
        let mut pending_entry = None;
        let mut pending_error = None;
        let mut consumed = 0;
        let next = || {
            consumed += 1;
            sequence.next().flatten()
        };

        let (first, exhausted) = collect_walk_batch(&mut pending_entry, &mut pending_error, 8, 1024, next);
        assert!(!exhausted);
        assert_eq!(first.unwrap(), Some(vec![a]));
        assert_eq!(consumed, 2, "the iterator must stop at the deferred error");

        let (second, exhausted) = collect_walk_batch(&mut pending_entry, &mut pending_error, 8, 1024, || {
            consumed += 1;
            sequence.next().flatten()
        });
        assert!(!exhausted);
        let error = second.expect_err("the cached error is the next result");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "E");
        assert_eq!(consumed, 2, "do not advance past an undelivered error");

        let (third, exhausted) = collect_walk_batch(&mut pending_entry, &mut pending_error, 1, 1024, || {
            consumed += 1;
            sequence.next().flatten()
        });
        assert!(!exhausted);
        assert_eq!(third.unwrap(), Some(vec![b]));
        assert_eq!(consumed, 3);

        let (last, exhausted) = collect_walk_batch(&mut pending_entry, &mut pending_error, 8, 1024, || {
            consumed += 1;
            sequence.next().flatten()
        });
        assert!(exhausted);
        assert_eq!(last.unwrap(), None);

        let mut pending_entry = None;
        let mut pending_error = None;
        let mut sequence = [Some(Err(io::Error::other("first"))), Some(Ok(PathBuf::from("after")))].into_iter();
        let (first_error, exhausted) = collect_walk_batch(&mut pending_entry, &mut pending_error, 8, 1024, || {
            sequence.next().flatten()
        });
        assert!(!exhausted);
        assert_eq!(first_error.unwrap_err().to_string(), "first");
        let (continued, exhausted) = collect_walk_batch(&mut pending_entry, &mut pending_error, 8, 1024, || {
            sequence.next().flatten()
        });
        assert!(exhausted);
        assert_eq!(continued.unwrap(), Some(vec![PathBuf::from("after")]));
    }

    #[cfg(unix)]
    #[test]
    fn test_walk_batch_does_not_retain_oversized_lookahead_path() {
        use std::os::unix::ffi::OsStringExt;

        let prefix = PathBuf::from("prefix");
        let oversized = PathBuf::from(std::ffi::OsString::from_vec(vec![b'x'; LOCAL_WALK_BATCH_BYTES + 1]));
        let mut sequence = [Some(Ok(prefix.clone())), Some(Ok(oversized))].into_iter();
        let mut pending_entry = None;
        let mut pending_error = None;
        let (first, exhausted) = collect_walk_batch(&mut pending_entry, &mut pending_error, 8, 6, || {
            sequence.next().flatten()
        });

        assert!(!exhausted);
        assert_eq!(first.unwrap(), Some(vec![prefix]));
        assert!(pending_entry.is_none(), "oversized path allocation is discarded");
        assert!(pending_error.is_some(), "error follows the successful prefix");
    }

    #[cfg(unix)]
    #[test]
    fn test_walk_batch_and_lookahead_each_allow_their_full_byte_limit() {
        use std::os::unix::ffi::OsStringExt;

        let batch_path = PathBuf::from(std::ffi::OsString::from_vec(vec![b'b'; LOCAL_WALK_BATCH_BYTES]));
        let lookahead_path = PathBuf::from(std::ffi::OsString::from_vec(vec![b'l'; LOCAL_WALK_BATCH_BYTES]));
        let mut sequence = [Some(Ok(batch_path.clone())), Some(Ok(lookahead_path.clone()))].into_iter();
        let mut pending_entry = None;
        let mut pending_error = None;
        let (batch, exhausted) = collect_walk_batch(
            &mut pending_entry,
            &mut pending_error,
            8,
            LOCAL_WALK_BATCH_BYTES,
            || sequence.next().flatten(),
        );

        assert!(!exhausted);
        assert_eq!(batch.unwrap(), Some(vec![batch_path.clone()]));
        assert_eq!(
            pending_entry.as_ref().unwrap().as_os_str().as_encoded_bytes().len(),
            LOCAL_WALK_BATCH_BYTES,
            "lookahead may use its complete independent limit"
        );
        assert_eq!(
            batch_path.as_os_str().as_encoded_bytes().len()
                + pending_entry.as_ref().unwrap().as_os_str().as_encoded_bytes().len(),
            LOCAL_WALK_BATCH_BYTES * 2,
            "batch and lookahead together reach the walker's 512 KiB reservation"
        );

        let (next_batch, exhausted) = collect_walk_batch(
            &mut pending_entry,
            &mut pending_error,
            8,
            LOCAL_WALK_BATCH_BYTES,
            || sequence.next().flatten(),
        );
        assert!(exhausted);
        assert_eq!(next_batch.unwrap(), Some(vec![lookahead_path]));
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn test_worker_batch_delivers_panic_error_then_allows_next_batch_and_close() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor.clone());
        super::super::WALKER_WORKER_PANIC_PAYLOAD_DROPS.store_seq_cst(0);
        driver.0.panic_next_batch.store_seq_cst(true);
        let unrelated_directory = tempfile::tempdir().unwrap();
        let unrelated = direct_driver(&unrelated_directory, executor.clone());
        assert_eq!(None, poll_batch_bounded(&unrelated, 110, 8, 1024).unwrap().unwrap());
        assert!(driver.0.panic_next_batch.load_seq_cst());
        assert_eq!(0, super::super::WALKER_WORKER_PANIC_PAYLOAD_DROPS.load_seq_cst());
        stop_driver(&unrelated);

        let error = poll_batch_bounded(&driver, 111, 8, 1024)
            .expect("worker panic completion is delivered")
            .expect_err("worker panic is delivered to the request");
        assert_eq!(io::ErrorKind::Other, error.kind());
        assert_eq!("Unconfirmed: local walker worker panicked", error.to_string());
        assert_eq!(1, super::super::WALKER_WORKER_PANIC_PAYLOAD_DROPS.load_seq_cst());
        assert!(
            !driver.0.commands.lock().unwrap().contains_key(&111),
            "the failed request result must be consumed rather than left pending"
        );

        assert_eq!(
            None,
            poll_batch_bounded(&driver, 112, 8, 1024)
                .expect("later batch completes")
                .unwrap()
        );
        stop_driver(&driver);
    }

    #[test]
    fn test_walker_returns_handle_before_close_confirmation() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(
            manager,
            LocalExecutionConfig {
                max_open_handles: 1,
                ..LocalExecutionConfig::default()
            },
        )
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let handle_budget = Arc::new(executor.reserve_handle().unwrap());
        let driver = direct_driver_with_handle_budget(&directory, executor.clone(), handle_budget);
        assert!(executor.reserve_handle().is_none());
        {
            let mut cursor = driver.0.walker.lock().unwrap();
            cursor.pending_entry = Some(PathBuf::from("deferred"));
            cursor.pending_error = Some(io::Error::other("deferred"));
        }

        driver.request_stop();
        block_on(poll_closed(&driver)).unwrap();
        let cursor = driver.0.walker.lock().unwrap();
        assert!(cursor.pending_entry.is_none());
        assert!(cursor.pending_error.is_none());
        drop(cursor);
        assert!(
            executor.reserve_handle().is_some(),
            "close confirmation follows handle release"
        );

        let held = executor.reserve_handle().expect("the released slot can be reused");
        driver.request_stop();
        assert!(
            executor.reserve_handle().is_none(),
            "repeated stop must not over-release the handle slot"
        );
        drop(held);
        assert!(executor.reserve_handle().is_some());
    }

    #[test]
    fn test_close_wakes_all_waiters() {
        struct CountWake(AtomicUsize, std::sync::mpsc::Sender<()>);
        impl Wake for CountWake {
            fn wake(self: Arc<Self>) {
                self.0.rmw(qubit_atomic::atomic::RmwOrder::SeqCst).fetch_add(1);
                let _ = self.1.send(());
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.rmw(qubit_atomic::atomic::RmwOrder::SeqCst).fetch_add(1);
                let _ = self.1.send(());
            }
        }

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        executor
            .enqueue_task(Box::new(move || release_rx.recv().unwrap()))
            .unwrap();

        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let (notified_tx, notified_rx) = std::sync::mpsc::channel();
        let first = Arc::new(CountWake(AtomicUsize::new(0), notified_tx.clone()));
        let second = Arc::new(CountWake(AtomicUsize::new(0), notified_tx));
        let first_waker = Waker::from(Arc::clone(&first));
        let second_waker = Waker::from(Arc::clone(&second));
        let mut first_context = Context::from_waker(&first_waker);
        let mut second_context = Context::from_waker(&second_waker);

        assert!(driver.poll_closed(&mut first_context).is_pending());
        assert!(driver.poll_closed(&mut second_context).is_pending());
        let mut canceled = Box::pin(std::future::poll_fn(|cx| driver.poll_closed(cx)));
        let mut canceled_context = Context::from_waker(Waker::noop());
        assert!(canceled.as_mut().poll(&mut canceled_context).is_pending());
        drop(canceled);
        driver.request_stop();
        release_tx.send(()).unwrap();
        notified_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        notified_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(first.0.load_seq_cst() > 0, "first waiter is notified");
        assert!(second.0.load_seq_cst() > 0, "second waiter is notified");
        assert!(matches!(driver.poll_closed(&mut first_context), Poll::Ready(Ok(()))));
        assert!(matches!(driver.poll_closed(&mut second_context), Poll::Ready(Ok(()))));
        assert!(matches!(driver.poll_closed(&mut first_context), Poll::Ready(Ok(()))));
    }

    #[test]
    fn test_close_notifies_outside_lock_and_survives_panicking_waker() {
        struct LockCheckingWake {
            inner: Arc<WorkerWalkInner>,
            notified: AtomicBool,
        }
        impl Wake for LockCheckingWake {
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.notified.store_seq_cst(self.inner.close_state.try_lock().is_ok());
            }
        }
        struct PanicWake;
        impl Wake for PanicWake {
            fn wake(self: Arc<Self>) {
                panic!("waker panic is isolated");
            }
        }

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let checking = Arc::new(LockCheckingWake {
            inner: Arc::clone(&driver.0),
            notified: AtomicBool::new(false),
        });
        let panic_waker = Waker::from(Arc::new(PanicWake));
        let checking_waker = Waker::from(Arc::clone(&checking));
        let mut panic_context = Context::from_waker(&panic_waker);
        let mut checking_context = Context::from_waker(&checking_waker);
        assert!(driver.poll_closed(&mut panic_context).is_pending());
        assert!(driver.poll_closed(&mut checking_context).is_pending());

        driver.0.publish_close(Ok(()));

        assert!(
            checking.notified.load_seq_cst(),
            "waiters are woken after unlocking close state"
        );
        assert!(matches!(driver.poll_closed(&mut checking_context), Poll::Ready(Ok(()))));
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn test_close_broadcast_continues_after_panicking_wake_payload_drop() {
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("panic payload destructor panicked");
            }
        }
        struct WakePanics;
        impl Wake for WakePanics {
            fn wake(self: Arc<Self>) {
                std::panic::panic_any(PanicOnDrop);
            }
        }
        struct CountWake(AtomicUsize);
        impl Wake for CountWake {
            fn wake(self: Arc<Self>) {
                self.0.rmw(qubit_atomic::atomic::RmwOrder::SeqCst).fetch_add(1);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.rmw(qubit_atomic::atomic::RmwOrder::SeqCst).fetch_add(1);
            }
        }

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let panicking_waker = Waker::from(Arc::new(WakePanics));
        let first = Arc::new(CountWake(AtomicUsize::new(0)));
        let second = Arc::new(CountWake(AtomicUsize::new(0)));
        let first_waker = Waker::from(Arc::clone(&first));
        let second_waker = Waker::from(Arc::clone(&second));
        let mut contexts = [
            Context::from_waker(&panicking_waker),
            Context::from_waker(&first_waker),
            Context::from_waker(&second_waker),
        ];
        for context in &mut contexts {
            assert!(driver.poll_closed(context).is_pending());
        }

        driver.0.publish_close(Ok(()));

        assert_eq!(1, first.0.load_seq_cst());
        assert_eq!(1, second.0.load_seq_cst());
    }

    struct ClosePollCallbackProbe {
        state: Arc<Mutex<WorkerWalkCloseState>>,
        clones: AtomicUsize,
        drops: AtomicUsize,
        locked_callbacks: AtomicUsize,
    }

    fn record_close_poll_callback(probe: &ClosePollCallbackProbe) {
        if probe.state.try_lock().is_err() {
            probe
                .locked_callbacks
                .rmw(qubit_atomic::atomic::RmwOrder::Relaxed)
                .fetch_add(1);
        }
    }

    unsafe fn close_poll_callback_clone(data: *const ()) -> RawWaker {
        // SAFETY: each raw waker owns one Arc reference, and ManuallyDrop keeps
        // the original reference alive while this callback creates its clone.
        let probe = std::mem::ManuallyDrop::new(unsafe { Arc::<ClosePollCallbackProbe>::from_raw(data.cast()) });
        probe.clones.rmw(qubit_atomic::atomic::RmwOrder::Relaxed).fetch_add(1);
        record_close_poll_callback(&probe);
        RawWaker::new(Arc::into_raw(Arc::clone(&probe)).cast(), &CLOSE_POLL_CALLBACK_VTABLE)
    }

    unsafe fn close_poll_callback_wake(data: *const ()) {
        // SAFETY: wake consumes the Arc reference owned by this raw waker.
        let probe = unsafe { Arc::<ClosePollCallbackProbe>::from_raw(data.cast()) };
        record_close_poll_callback(&probe);
    }

    unsafe fn close_poll_callback_wake_by_ref(data: *const ()) {
        // SAFETY: ManuallyDrop preserves the Arc reference owned by this waker.
        let probe = std::mem::ManuallyDrop::new(unsafe { Arc::<ClosePollCallbackProbe>::from_raw(data.cast()) });
        record_close_poll_callback(&probe);
    }

    unsafe fn close_poll_callback_drop(data: *const ()) {
        // SAFETY: drop consumes the Arc reference owned by this raw waker.
        let probe = unsafe { Arc::<ClosePollCallbackProbe>::from_raw(data.cast()) };
        probe.drops.rmw(qubit_atomic::atomic::RmwOrder::Relaxed).fetch_add(1);
        record_close_poll_callback(&probe);
    }

    static CLOSE_POLL_CALLBACK_VTABLE: RawWakerVTable = RawWakerVTable::new(
        close_poll_callback_clone,
        close_poll_callback_wake,
        close_poll_callback_wake_by_ref,
        close_poll_callback_drop,
    );

    fn close_poll_callback_waker(probe: Arc<ClosePollCallbackProbe>) -> Waker {
        // SAFETY: the callback vtable maintains one Arc reference per raw
        // waker.
        unsafe { Waker::from_raw(RawWaker::new(Arc::into_raw(probe).cast(), &CLOSE_POLL_CALLBACK_VTABLE)) }
    }

    #[test]
    fn test_compatibility_close_poll_clones_and_drops_wakers_outside_lock() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let probe = Arc::new(ClosePollCallbackProbe {
            state: Arc::clone(&driver.0.close_state),
            clones: AtomicUsize::new(0),
            drops: AtomicUsize::new(0),
            locked_callbacks: AtomicUsize::new(0),
        });
        let waker = close_poll_callback_waker(Arc::clone(&probe));
        {
            let _guard = driver.0.close_state.lock().unwrap();
            drop(waker.clone());
        }
        assert!(probe.locked_callbacks.load_relaxed() >= 2);
        probe.locked_callbacks.store_relaxed(0);

        let mut context = Context::from_waker(&waker);
        assert!(driver.poll_closed(&mut context).is_pending());
        assert!(driver.poll_closed(&mut context).is_pending());
        driver.0.publish_close(Ok(()));
        assert!(matches!(driver.poll_closed(&mut context), Poll::Ready(Ok(()))));

        assert!(probe.clones.load_relaxed() >= 3);
        assert!(probe.drops.load_relaxed() >= 2);
        assert_eq!(0, probe.locked_callbacks.load_relaxed());
    }

    #[test]
    #[cfg(panic = "unwind")]
    fn test_compatibility_close_poll_delivers_ready_result_without_cloning_waker() {
        for (result, is_error) in [
            (Ok(()), false),
            (
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "original close failure",
                )),
                true,
            ),
        ] {
            let manager = OperationManager::new(ManagerOptions::default()).unwrap();
            let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
            let directory = tempfile::tempdir().unwrap();
            let driver = direct_driver(&directory, executor);
            let waker = super::super::panic_clone_waker();
            let mut context = Context::from_waker(&waker);
            driver.0.publish_close(result);

            let polled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| driver.poll_closed(&mut context)));
            assert!(
                polled.is_ok(),
                "compatibility poll must preserve published close result"
            );
            match polled.unwrap() {
                Poll::Ready(Ok(())) if !is_error => {}
                Poll::Ready(Err(error)) if is_error => {
                    assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
                    assert_eq!("original close failure", error.to_string());
                }
                result => panic!("unexpected compatibility close result: {result:?}"),
            }
        }
    }

    #[test]
    fn test_compatibility_close_poll_recovers_result_published_during_panicking_clone() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let probe = PublishCloseDuringCloneProbe {
            state: Arc::clone(&driver.0.close_state),
        };
        let waker = publish_close_then_panic_waker(&probe);
        let mut context = Context::from_waker(&waker);

        let polled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| driver.poll_closed(&mut context)));
        assert!(polled.is_ok(), "published close result must survive waker clone panic");
        match polled.unwrap() {
            Poll::Ready(Err(error)) => {
                assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
                assert_eq!("worker close failed during waker clone", error.to_string());
            }
            result => panic!("unexpected compatibility close result: {result:?}"),
        }
        assert!(driver.0.close_state.is_poisoned());
    }

    #[test]
    fn test_close_releases_byte_budget_before_notifying_waiters() {
        struct GateWake {
            notified: std::sync::mpsc::SyncSender<()>,
            resume: Mutex<std::sync::mpsc::Receiver<()>>,
        }
        impl Wake for GateWake {
            fn wake(self: Arc<Self>) {
                self.notified.send(()).unwrap();
                self.resume.lock().unwrap().recv().unwrap();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.notified.send(()).unwrap();
                self.resume.lock().unwrap().recv().unwrap();
            }
        }

        let byte_pool = PermitPool::new(crate::operation::stream::LOCAL_WALK_BATCH_BYTES);
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        *driver.0._buffer_budget.lock().unwrap() = byte_pool
            .try_acquire(crate::operation::stream::LOCAL_WALK_BATCH_BYTES)
            .unwrap();

        let (notified_tx, notified_rx) = std::sync::mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(1);
        let waker = Waker::from(Arc::new(GateWake {
            notified: notified_tx,
            resume: Mutex::new(resume_rx),
        }));
        let mut context = Context::from_waker(&waker);
        assert!(driver.poll_closed(&mut context).is_pending());
        driver.request_stop();

        notified_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let available = byte_pool.try_acquire(crate::operation::stream::LOCAL_WALK_BATCH_BYTES);
        resume_tx.send(()).unwrap();
        assert!(available.is_some(), "close notification follows byte permit release");
        drop(available);
        assert!(matches!(driver.poll_closed(&mut context), Poll::Ready(Ok(()))));
    }

    #[test]
    fn test_close_discards_undelivered_batches() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        driver.0.commands.lock().unwrap().insert(
            7,
            super::WorkerWalkCommand {
                result: Some(Ok(Some(vec![PathBuf::from("not-delivered")]))),
                waker: None,
            },
        );

        driver.request_stop();
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(
            driver.poll_batch(&mut context, 7, 1, 1024),
            Poll::Ready(Ok(None))
        ));
        block_on(poll_closed(&driver)).unwrap();
    }

    #[test]
    fn test_batch_waker_callbacks_run_outside_command_lock() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let probe = batch_waker_probe(Arc::clone(&driver.0));
        let old_probe = batch_waker_probe(Arc::clone(&driver.0));
        driver.0.commands.lock().unwrap().insert(
            88,
            super::WorkerWalkCommand {
                result: None,
                waker: Some(batch_waker(Arc::clone(&old_probe))),
            },
        );
        let waker = batch_waker(Arc::clone(&probe));
        let mut context = Context::from_waker(&waker);
        assert!(driver.poll_batch(&mut context, 88, 1, 1024).is_pending());
        assert_eq!(probe.clones.load_relaxed(), 1);
        assert_eq!(old_probe.drops.load_relaxed(), 1);
        assert_eq!(0, old_probe.locked_callbacks.load_relaxed());

        let ready_probe = batch_waker_probe(Arc::clone(&driver.0));
        driver.0.commands.lock().unwrap().insert(
            89,
            super::WorkerWalkCommand {
                result: Some(Ok(Some(vec![PathBuf::from("ready")]))),
                waker: Some(batch_waker(Arc::clone(&ready_probe))),
            },
        );
        assert!(matches!(
            driver.poll_batch(&mut context, 89, 1, 1024),
            Poll::Ready(Ok(Some(entries))) if entries == [PathBuf::from("ready")]
        ));
        assert_eq!(ready_probe.drops.load_relaxed(), 1);
        assert_eq!(0, ready_probe.locked_callbacks.load_relaxed());
        assert_eq!(0, probe.locked_callbacks.load_relaxed());

        drop(waker);
        drop(probe);
        drop(old_probe);
        drop(ready_probe);
        stop_driver(&driver);
    }

    #[test]
    fn test_close_waits_for_generated_batch_transfer_to_finish() {
        use std::sync::mpsc;
        use std::time::Duration;

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(
            manager,
            LocalExecutionConfig {
                worker_count: 2,
                ..Default::default()
            },
        )
        .unwrap();
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("real-entry"), b"x").unwrap();
        std::fs::write(directory.path().join("second-entry"), b"y").unwrap();
        let driver = direct_driver(&directory, executor);
        let unrelated_driver = direct_driver(&directory, driver.0.executor.clone());
        let byte_pool = Arc::new(PermitPool::new(crate::operation::stream::LOCAL_WALK_BATCH_BYTES));
        *driver.0._buffer_budget.lock().unwrap() = byte_pool
            .try_acquire(crate::operation::stream::LOCAL_WALK_BATCH_BYTES)
            .expect("reserve the walk batch bytes");

        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        *driver.0.batch_transfer_test_gate.lock().unwrap() = Some((73, entered_tx, resume_rx));
        let (cleanup_probe_tx, cleanup_probe_rx) = mpsc::sync_channel(1);
        *driver.0.cleanup_cursor_test_probe.lock().unwrap() = Some(cleanup_probe_tx);
        let mut context = Context::from_waker(Waker::noop());

        assert!(driver.poll_batch(&mut context, 74, 1, 1024).is_pending());
        let preconsumed = block_on(poll_batch(&driver, 74, 1, 1024))
            .expect("different request can read its batch")
            .expect("directory has an entry for the earlier request");
        assert_eq!(preconsumed.len(), 1);
        assert_eq!(
            Some(73),
            driver
                .0
                .batch_transfer_test_gate
                .lock()
                .unwrap()
                .as_ref()
                .map(|(request_id, _, _)| *request_id),
            "another request on the same driver must not consume the gate"
        );
        assert!(unrelated_driver.poll_batch(&mut context, 73, 8, 1024).is_pending());
        assert!(block_on(poll_batch(&unrelated_driver, 73, 8, 1024)).is_ok());
        assert_eq!(
            Some(73),
            driver
                .0
                .batch_transfer_test_gate
                .lock()
                .unwrap()
                .as_ref()
                .map(|(request_id, _, _)| *request_id),
            "another driver must not consume this driver's gate"
        );

        assert!(driver.poll_batch(&mut context, 73, 8, 1024).is_pending());
        let generated_batch = entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker generated a real batch");
        assert_nonempty_generated_batch(generated_batch.batch_entries);

        driver.request_stop();
        assert!(
            cleanup_probe_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("cleanup reaches cursor lock acquisition"),
            "in-flight batch still owns the cursor lock"
        );
        let reserved_while_transfer_is_paused = byte_pool.used();
        let close_completed_while_transfer_is_paused = driver.poll_closed(&mut context).is_ready();
        let budget_reused_while_transfer_is_paused = byte_pool
            .try_acquire(crate::operation::stream::LOCAL_WALK_BATCH_BYTES)
            .is_some();
        resume_tx.send(()).unwrap();
        block_on(poll_closed(&driver)).unwrap();

        assert!(
            !close_completed_while_transfer_is_paused,
            "close cannot publish while a generated batch is still owned by the worker"
        );
        assert!(
            !budget_reused_while_transfer_is_paused,
            "close cannot refund the walker reservation before generated batch ownership is resolved"
        );
        assert_eq!(
            reserved_while_transfer_is_paused,
            crate::operation::stream::LOCAL_WALK_BATCH_BYTES,
            "close must not refund the walker reservation before generated batch ownership is resolved"
        );
        assert!(
            byte_pool
                .try_acquire(crate::operation::stream::LOCAL_WALK_BATCH_BYTES)
                .is_some()
        );
        assert!(matches!(
            driver.poll_batch(&mut context, 73, 8, 1024),
            Poll::Ready(Ok(None))
        ));
    }

    #[test]
    fn test_close_regression_rejects_empty_generated_batch_negative_control() {
        use std::sync::mpsc;
        use std::time::Duration;

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        *driver.0.batch_transfer_test_gate.lock().unwrap() = Some((91, entered_tx, resume_rx));
        let mut context = Context::from_waker(Waker::noop());

        assert!(driver.poll_batch(&mut context, 91, 8, 1024).is_pending());
        let generated_batch = entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("empty directory batch reaches the transfer gate");
        let result = std::panic::catch_unwind(|| assert_nonempty_generated_batch(generated_batch.batch_entries));
        driver.request_stop();
        resume_tx.send(()).expect("worker remains paused until resumed");
        block_on(poll_closed(&driver)).expect("negative-control walker closes");

        assert_eq!(
            generated_batch.batch_entries, 0,
            "empty fixture must generate an empty batch"
        );
        assert!(result.is_err(), "the regression must reject an empty generated batch");
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn test_ready_batch_is_delivered_without_cloning_hostile_poll_waker() {
        use std::sync::mpsc;
        use std::time::Duration;

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let expected = PathBuf::from("/real-entry");
        std::fs::write(directory.path().join("real-entry"), b"entry").unwrap();
        let driver = direct_driver(&directory, executor);
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        *driver.0.batch_transfer_test_gate.lock().unwrap() = Some((92, entered_tx, resume_rx));

        let mut ordinary_context = Context::from_waker(Waker::noop());
        assert!(driver.poll_batch(&mut ordinary_context, 92, 8, 1024).is_pending());
        let generated_batch = entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker publishes a generated batch before polling it");
        assert_nonempty_generated_batch(generated_batch.batch_entries);
        resume_tx.send(()).expect("worker resumes to publish its batch");

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while driver
            .0
            .commands
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&92)
            .is_none_or(|command| command.result.is_none())
        {
            assert!(std::time::Instant::now() < deadline, "worker did not publish the batch");
            std::thread::yield_now();
        }

        let hostile_waker = super::super::panic_clone_waker();
        let mut hostile_context = Context::from_waker(&hostile_waker);
        let batch = match driver.poll_batch(&mut hostile_context, 92, 8, 1024) {
            Poll::Ready(Ok(Some(entries))) => entries,
            other => {
                panic!("ready batch was not delivered after waiter destructor panic: {other:?}")
            }
        };
        assert_eq!(batch.as_slice(), std::slice::from_ref(&expected));

        let mut delivered = batch;
        while let Some(next) = block_on(poll_batch(&driver, 92, 8, 1024)).unwrap() {
            delivered.extend(next);
        }
        assert_eq!(
            delivered,
            [expected],
            "each walker entry must be delivered exactly once"
        );
        assert!(driver.0.commands.lock().unwrap().is_empty());
        stop_driver(&driver);
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn test_ready_iterator_error_is_delivered_without_cloning_hostile_poll_waker() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        driver.0.commands.lock().unwrap().insert(
            93,
            super::WorkerWalkCommand {
                result: Some(Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected walk error",
                ))),
                waker: None,
            },
        );
        let hostile_waker = super::super::panic_clone_waker();
        let mut context = Context::from_waker(&hostile_waker);

        let error = match driver.poll_batch(&mut context, 93, 8, 1024) {
            Poll::Ready(Err(error)) => error,
            other => panic!("original walk error was not returned: {other:?}"),
        };
        assert_eq!(io::ErrorKind::PermissionDenied, error.kind());
        assert_eq!("injected walk error", error.to_string());
        stop_driver(&driver);
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn test_stop_isolates_each_abandoned_waker_destructor_panic() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let driver = direct_driver(&directory, executor);
        let byte_pool = Arc::new(PermitPool::new(crate::operation::stream::LOCAL_WALK_BATCH_BYTES));
        *driver.0._buffer_budget.lock().unwrap() = byte_pool
            .try_acquire(crate::operation::stream::LOCAL_WALK_BATCH_BYTES)
            .unwrap();

        let panicking = Arc::new(PanicDropWakerProbe {
            drops: AtomicUsize::new(0),
            panic_on_drop: AtomicBool::new(true),
        });
        let ordinary = Arc::new(PanicDropWakerProbe {
            drops: AtomicUsize::new(0),
            panic_on_drop: AtomicBool::new(false),
        });
        driver.0.commands.lock().unwrap().insert(
            21,
            super::WorkerWalkCommand {
                result: Some(Ok(Some(vec![PathBuf::from("abandoned-result")]))),
                waker: Some(panic_drop_waker(Arc::clone(&panicking))),
            },
        );
        driver.0.commands.lock().unwrap().insert(
            22,
            super::WorkerWalkCommand {
                result: None,
                waker: Some(panic_drop_waker(Arc::clone(&ordinary))),
            },
        );

        driver.request_stop();
        block_on(poll_closed(&driver)).expect("cleanup is scheduled after the waker panic");
        driver.request_stop();
        assert_eq!(1, panicking.drops.load_seq_cst());
        assert_eq!(1, ordinary.drops.load_seq_cst());
        assert!(driver.0.walker.lock().unwrap().walker.is_none());
        assert!(driver.0._handle_budget.lock().unwrap().is_none());
        assert!(
            byte_pool
                .try_acquire(crate::operation::stream::LOCAL_WALK_BATCH_BYTES)
                .is_some()
        );
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(driver.poll_closed(&mut context), Poll::Ready(Ok(()))));
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        struct ThreadWake(std::thread::Thread);
        impl Wake for ThreadWake {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(value) => return value,
                Poll::Pending => std::thread::park(),
            }
        }
    }

    #[test]
    fn test_managed_walker_yields_all_entries_then_reports_end_of_stream() {
        let directory = tempfile::tempdir().unwrap();
        let expected: Vec<_> = (0..130).map(|index| format!("entry-{index:03}")).collect();
        for name in &expected {
            std::fs::write(directory.path().join(name), name).unwrap();
        }

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = block_on(AsyncLocalFileSystem::rooted(executor, directory.path().to_path_buf())).unwrap();
        let mut operation = filesystem
            .submit_open_walker(
                &manager,
                Default::default(),
                PathBuf::from("."),
                LocalListOptions::default(),
            )
            .unwrap();
        let mut walker = match operation.wait_outcome().unwrap() {
            OperationOutcome::Succeeded(walker) => walker,
            _ => panic!("expected the managed walker to open"),
        };

        let mut paths = Vec::new();
        let mut batch_sizes = Vec::new();
        while let Some(batch) = block_on(walker.next_batch()).unwrap() {
            batch_sizes.push(batch.len());
            paths.extend(batch);
        }
        let mut names: Vec<_> = paths.iter().map(|path| path.file_name().unwrap().to_owned()).collect();
        names.sort();
        assert_eq!(
            names,
            expected.into_iter().map(std::ffi::OsString::from).collect::<Vec<_>>()
        );
        assert_eq!(
            batch_sizes,
            [128, 2],
            "the entry limit should split the final two paths into a second batch"
        );
        operation.wait_settlement().unwrap();
    }

    #[test]
    fn test_managed_walker_close_stops_iteration_and_confirms_native_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        for index in 0..4 {
            std::fs::write(directory.path().join(format!("entry-{index}")), b"x").unwrap();
        }

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = block_on(AsyncLocalFileSystem::rooted(executor, directory.path().to_path_buf())).unwrap();
        let mut operation = filesystem
            .submit_open_walker(
                &manager,
                Default::default(),
                PathBuf::from("."),
                LocalListOptions::default(),
            )
            .unwrap();
        let mut walker = match operation.wait_outcome().unwrap() {
            OperationOutcome::Succeeded(walker) => walker,
            _ => panic!("expected the managed walker to open"),
        };

        assert!(block_on(walker.next_batch()).unwrap().is_some());
        let observer = walker.close_observer();
        block_on(walker.close()).unwrap();
        block_on(observer.wait_closed()).unwrap();
        drop(observer);
        operation.wait_settlement().unwrap();
    }

    #[test]
    fn test_managed_walker_empty_directory_returns_end_of_stream() {
        let directory = tempfile::tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = block_on(AsyncLocalFileSystem::rooted(executor, directory.path().to_path_buf())).unwrap();
        let mut operation = filesystem
            .submit_open_walker(
                &manager,
                Default::default(),
                PathBuf::from("."),
                LocalListOptions::default(),
            )
            .unwrap();
        let mut walker = match operation.wait_outcome().unwrap() {
            OperationOutcome::Succeeded(walker) => walker,
            _ => panic!("expected the managed walker to open"),
        };

        assert_eq!(block_on(walker.next_batch()).unwrap(), None);
        operation.wait_settlement().unwrap();
    }

    #[test]
    fn test_managed_walker_close_before_first_batch_confirms_cleanup() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("unread-entry"), b"x").unwrap();

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = block_on(AsyncLocalFileSystem::rooted(executor, directory.path().to_path_buf())).unwrap();
        let mut operation = filesystem
            .submit_open_walker(
                &manager,
                Default::default(),
                PathBuf::from("."),
                LocalListOptions::default(),
            )
            .unwrap();
        let mut walker = match operation.wait_outcome().unwrap() {
            OperationOutcome::Succeeded(walker) => walker,
            _ => panic!("expected the managed walker to open"),
        };

        let observer = walker.close_observer();
        block_on(walker.close()).unwrap();
        block_on(observer.wait_closed()).unwrap();
        drop(observer);
        operation.wait_settlement().unwrap();
    }

    #[test]
    fn test_managed_walker_drop_requests_cleanup_and_observer_confirms_close() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("unread-entry"), b"x").unwrap();

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = block_on(AsyncLocalFileSystem::rooted(executor, directory.path().to_path_buf())).unwrap();
        let mut operation = filesystem
            .submit_open_walker(
                &manager,
                Default::default(),
                PathBuf::from("."),
                LocalListOptions::default(),
            )
            .unwrap();
        let walker = match operation.wait_outcome().unwrap() {
            OperationOutcome::Succeeded(walker) => walker,
            _ => panic!("expected the managed walker to open"),
        };

        let observer = walker.close_observer();
        drop(walker);
        block_on(observer.wait_closed()).unwrap();
        drop(observer);
        operation.wait_settlement().unwrap();
    }

    #[test]
    fn test_worker_walk_driver_carries_entry_across_byte_limited_batches() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("first"), b"x").unwrap();
        std::fs::write(directory.path().join("other"), b"x").unwrap();

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let driver = direct_driver(&directory, executor);
        #[cfg(panic = "unwind")]
        {
            use crate::operation::poison_test_mutex;

            poison_test_mutex(&driver.0.commands);
            poison_test_mutex(&driver.0.walker);
            poison_test_mutex(&driver.0.close_state);
            poison_test_mutex(&driver.0.cleanup_permit);
            poison_test_mutex(&driver.0._handle_budget);
        }
        let byte_limit = PathBuf::from("first").as_os_str().as_encoded_bytes().len();
        let first = block_on(poll_batch(&driver, 41, 8, byte_limit)).unwrap().unwrap();
        assert_eq!(first.len(), 1, "the byte limit should admit one equal-sized path");
        let second = block_on(poll_batch(&driver, 42, 8, byte_limit)).unwrap().unwrap();
        assert_eq!(
            second.len(),
            1,
            "the carried path should be returned on the next request"
        );
        let names = [first[0].file_name().unwrap(), second[0].file_name().unwrap()];
        assert!(names.contains(&std::ffi::OsStr::new("first")));
        assert!(names.contains(&std::ffi::OsStr::new("other")));
        stop_driver(&driver);
    }

    #[cfg(unix)]
    #[test]
    fn test_worker_batch_delivery_reports_bounded_batch_and_lookahead_bytes() {
        use std::sync::mpsc;
        use std::time::Duration;

        let directory = tempfile::tempdir().unwrap();
        let mut nested = directory.path().to_path_buf();
        while nested.as_os_str().as_encoded_bytes().len() < 700 {
            nested.push("d".repeat(100));
            std::fs::create_dir(&nested).unwrap();
        }
        let expected: Vec<_> = (0..100).map(|index| format!("entry-{index:03}")).collect();
        for name in &expected {
            std::fs::write(nested.join(name), b"x").unwrap();
        }

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let list_path = nested.strip_prefix(directory.path()).unwrap().to_path_buf();
        let driver = direct_driver_at(
            &directory,
            &list_path,
            executor,
            Arc::new(PermitPool::new(1).try_acquire(1).unwrap()),
        );
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = mpsc::sync_channel(1);
        *driver.0.batch_transfer_test_gate.lock().unwrap() = Some((93, entered_tx, resume_rx));
        let mut context = Context::from_waker(Waker::noop());
        let byte_limit = 4_096;

        assert!(
            driver
                .poll_batch(
                    &mut context,
                    93,
                    crate::operation::stream::LOCAL_WALK_BATCH_ENTRIES,
                    byte_limit,
                )
                .is_pending()
        );
        let observation = entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker reports encoded batch and lookahead sizes");
        resume_tx.send(()).unwrap();
        let first = block_on(poll_batch(
            &driver,
            93,
            crate::operation::stream::LOCAL_WALK_BATCH_ENTRIES,
            byte_limit,
        ))
        .unwrap()
        .expect("first batch contains entries");
        let first_encoded_bytes: usize = first.iter().map(|path| path.as_os_str().as_encoded_bytes().len()).sum();
        let mut delivered_paths = first;
        let mut request_id = 94;
        while let Some(batch) = block_on(poll_batch(
            &driver,
            request_id,
            crate::operation::stream::LOCAL_WALK_BATCH_ENTRIES,
            byte_limit,
        ))
        .unwrap()
        {
            delivered_paths.extend(batch);
            request_id += 1;
        }
        stop_driver(&driver);

        assert!(observation.batch_entries > 0);
        assert!(observation.batch_entries < crate::operation::stream::LOCAL_WALK_BATCH_ENTRIES);
        assert!(observation.batch_bytes > 0);
        assert_eq!(
            observation.batch_bytes, first_encoded_bytes,
            "reported batch bytes count encoded paths, not requests"
        );
        assert!(
            observation.batch_bytes < byte_limit,
            "ordinary batch must fit the 4,096-byte request"
        );
        assert!(
            observation.batch_bytes <= crate::operation::stream::LOCAL_WALK_BATCH_BYTES,
            "returned batch has {} encoded bytes",
            observation.batch_bytes
        );
        assert!(observation.lookahead_bytes > 0, "fixture must retain one deferred path");
        assert!(observation.lookahead_bytes <= crate::operation::stream::LOCAL_WALK_BATCH_BYTES);
        let mut delivered_names: Vec<_> = delivered_paths
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        delivered_names.sort();
        assert_eq!(
            delivered_names, expected,
            "every expected path, including lookahead, is delivered exactly once"
        );
    }

    #[test]
    fn test_worker_walk_driver_returns_one_path_larger_than_byte_budget() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("oversized"), b"x").unwrap();

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let driver = direct_driver(&directory, executor);
        let batch = block_on(poll_batch(&driver, 43, 8, 0)).unwrap().unwrap();
        assert_eq!(batch.len(), 1, "a first path cannot be split across batches");
        assert!(!batch[0].as_os_str().as_encoded_bytes().is_empty());
        stop_driver(&driver);
    }

    #[test]
    fn test_walker_is_exclusive_and_cleanup_capacity_is_required_for_admission() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                max_open_handles: 1,
                ..Default::default()
            },
        )
        .expect("executor");
        let driver = direct_driver(&directory, executor.clone());
        let walker = crate::LocalFileSystem::rooted(directory.path())
            .expect("rooted filesystem")
            .list_with_options(std::path::Path::new("."), &LocalListOptions::new())
            .expect("native walker");
        let port = super::LocalWalkResource::new(driver);
        port.claim().expect("first handle claims the walker");
        assert_eq!(
            port.claim().expect_err("second claim must fail").kind(),
            io::ErrorKind::AlreadyExists
        );

        let outcome = manager
            .run(Default::default(), move |scope| {
                let buffer_budget = Arc::new(Mutex::new(executor.reserve_bytes(128).expect("buffer permit")));
                let worker_budget = Arc::clone(&buffer_budget);
                let probe_executor = executor.clone();
                let handle_budget = Arc::new(executor.reserve_handle().expect("handle permit"));
                let result = WorkerWalkDriver::managed(&scope, executor, walker, worker_budget, handle_budget);
                assert_eq!(
                    result.err().expect("cleanup permit already in use").kind(),
                    io::ErrorKind::WouldBlock
                );
                assert_eq!(buffer_budget.lock().unwrap().amount(), 0);
                assert!(probe_executor.reserve_bytes(128).is_some());
                Ok::<(), ()>(())
            })
            .expect("run operation");
        assert!(matches!(outcome, OperationOutcome::Succeeded(())));
        port.request_stop();
        block_on(std::future::poll_fn(|cx| port.poll_closed(cx, None))).expect("first walker closes");
    }

    #[test]
    fn test_stopped_worker_rejects_batch_without_consuming_walker() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).expect("executor");
        let driver = direct_driver(&directory, executor.clone());
        executor.inner.queue.stop();
        #[cfg(panic = "unwind")]
        crate::operation::poison_test_mutex(&driver.0.commands);

        let error = block_on(poll_batch(&driver, 1, 1, 1024)).expect_err("stopped queue rejects traversal");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        let commands = driver
            .0
            .commands
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(commands.is_empty());
        assert!(driver.0.walker.lock().expect("walker lock").walker.is_some());
        assert!(driver.0.cleanup_permit.lock().expect("permit lock").is_some());
    }

    #[test]
    fn test_stopped_worker_drops_rejected_batch_waker_outside_command_lock() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).expect("executor");
        let driver = direct_driver(&directory, executor.clone());
        let probe = batch_waker_probe(Arc::clone(&driver.0));
        let waker = batch_waker(Arc::clone(&probe));
        let mut context = Context::from_waker(&waker);
        executor.inner.queue.stop();

        let Poll::Ready(Err(error)) = driver.poll_batch(&mut context, 1, 1, 1024) else {
            panic!("a stopped worker queue rejects traversal");
        };
        assert_eq!(io::ErrorKind::WouldBlock, error.kind());
        assert!(driver.0.commands.lock().unwrap().is_empty());
        assert_eq!(1, probe.drops.load_relaxed());
        assert_eq!(0, probe.locked_callbacks.load_relaxed());
        drop(waker);
        assert_eq!(0, probe.locked_callbacks.load_relaxed());
    }

    #[test]
    fn test_stopped_worker_reports_cleanup_rejection_without_losing_walker() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).expect("executor");
        let driver = direct_driver(&directory, executor.clone());
        executor.inner.queue.stop();
        #[cfg(panic = "unwind")]
        {
            use crate::operation::poison_test_mutex;

            poison_test_mutex(&driver.0.close_state);
            poison_test_mutex(&driver.0.cleanup_permit);
        }

        let (finished, completion) = std::sync::mpsc::channel();
        let stopper = std::thread::spawn(move || {
            driver.request_stop();
            finished.send(driver).expect("test is waiting for stop to return");
        });
        let driver = completion
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("stop must return when the cleanup queue rejects every attempt");
        stopper.join().expect("stop thread should complete");

        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(Err(error)) = driver.poll_closed(&mut context) else {
            panic!("close must report rejection immediately");
        };
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(error.to_string(), "reserved local walker cleanup queue is unavailable");
        assert!(driver.0.walker.lock().expect("walker lock").walker.is_some());
        assert!(
            driver
                .0
                .cleanup_permit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
        );
        assert!(driver.0._handle_budget.lock().unwrap().is_some());
    }

    #[test]
    fn test_worker_walk_driver_reports_close_error() {
        let directory = tempfile::tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager, LocalExecutionConfig::default()).unwrap();
        let driver = direct_driver(&directory, executor);
        driver
            .0
            .publish_close(Err(io::Error::new(io::ErrorKind::WouldBlock, "cleanup unavailable")));
        let error = block_on(poll_closed(&driver)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(error.to_string(), "cleanup unavailable");
        driver.0.walker.lock().unwrap().walker.take();
    }

    #[test]
    fn test_managed_walker_operation_cancellation_closes_native_iterator() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("unread-entry"), b"x").unwrap();

        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = block_on(AsyncLocalFileSystem::rooted(executor, directory.path().to_path_buf())).unwrap();
        let mut operation = filesystem
            .submit_open_walker(
                &manager,
                Default::default(),
                PathBuf::from("."),
                LocalListOptions::default(),
            )
            .unwrap();
        let walker = match operation.wait_outcome().unwrap() {
            OperationOutcome::Succeeded(walker) => walker,
            _ => panic!("expected the managed walker to open"),
        };
        let observer = walker.close_observer();

        operation.request_stop(qubit_operation::StopReason::UserCancelled);
        drop(walker);
        block_on(observer.wait_closed()).unwrap();
        drop(observer);
        operation.wait_settlement().unwrap();
    }

    #[test]
    fn test_managed_walker_reports_full_worker_queue_without_blocking() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct ReleaseOnDrop(Option<mpsc::Sender<()>>);
        impl Drop for ReleaseOnDrop {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }

        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("entry"), b"x").unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                worker_count: 1,
                queue_capacity: 1,
                waiter_capacity: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let filesystem = block_on(AsyncLocalFileSystem::rooted(
            executor.clone(),
            directory.path().to_path_buf(),
        ))
        .unwrap();
        let mut operation = filesystem
            .submit_open_walker(
                &manager,
                Default::default(),
                PathBuf::from("."),
                LocalListOptions::default(),
            )
            .unwrap();
        let mut walker = match operation.wait_outcome().unwrap() {
            OperationOutcome::Succeeded(walker) => walker,
            _ => panic!("expected the managed walker to open"),
        };

        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_guard = ReleaseOnDrop(Some(release_tx));
        executor
            .enqueue_task(move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        executor.enqueue_task(|| {}).unwrap();
        executor.enqueue_task(|| {}).unwrap();

        let error = block_on(walker.next_batch()).expect_err("a saturated worker queue must reject traversal");
        assert_eq!(error.kind(), crate::LocalFileErrorKind::Io);
        assert!(error.to_string().contains("local worker queue is full"));

        drop(release_guard);
        block_on(walker.close()).unwrap();
        operation.wait_settlement().unwrap();
    }
}
