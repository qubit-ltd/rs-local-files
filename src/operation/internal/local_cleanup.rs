// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::sync::Arc;
use std::task::Waker;

use qubit_operation::CleanupOutcome;

use super::LocalTempCleanupAnchor;
use super::LocalTempNative;
use super::LocalTempResource;
use super::safe_clone_waker;
use super::safe_drop_waker;
use crate::operation::stream::dispose_panic_payload;

#[path = "local_cleanup/local_cleanup.rs"]
mod cleanup_runner;
#[path = "local_cleanup/cleanup_state.rs"]
mod cleanup_state;
#[path = "local_cleanup/cleanup_wait.rs"]
mod cleanup_wait;

pub(crate) use cleanup_runner::LocalCleanup;
use cleanup_state::CleanupState;
pub(super) use cleanup_wait::CleanupWait;

/// State observed by the per-instance cleanup panic test hook.
#[cfg(test)]
#[derive(Debug)]
pub(super) struct CleanupPanicObservation {
    /// Whether the worker removed the owner from shared cleanup state.
    pub(super) owner_removed: bool,
    /// No worker result has reached the permit-release handoff.
    pub(super) pending_result_empty: bool,
    /// No result has been published to the cleanup future.
    pub(super) result_empty: bool,
}

/// Removes and safely drops the task waker after the future becomes ready.
///
/// # Parameters
///
/// * `state` — shared completion state containing the registered waker.
fn clear_waker(state: &CleanupState) {
    let waker = state.waker.lock().unwrap_or_else(|e| e.into_inner()).take();
    safe_drop_waker(waker);
}

/// Publishes a completed native cleanup after its queue permit is returned.
///
/// # Parameters
///
/// * `state` — worker result and waiter state shared with the cleanup future.
fn publish_cleanup_result(state: &CleanupState) {
    let result = {
        state
            .pending_result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    };
    if let Some(result) = result {
        *state.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
    }
    let waker = state.waker.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(waker) = waker {
        safe_wake(waker);
    }
}

/// Wakes a task without allowing a hostile waker panic to unwind the worker.
///
/// # Parameters
///
/// * `waker` — task notification handle obtained from the waiting future.
fn safe_wake(waker: Waker) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker.wake())) {
        // The shared bounded disposer contains a payload whose destructor panics.
        dispose_panic_payload(payload);
    }
}

/// Converts the native cleanup result into the public outcome while preserving
/// the resource when native cleanup reports an error.
///
/// # Parameters
///
/// * `result` — absent on successful release, or the native error and owner.
fn cleanup_outcome(
    result: Option<(crate::LocalFileError, LocalTempResource)>,
) -> CleanupOutcome<LocalTempResource> {
    match result {
        None => CleanupOutcome::Released,
        Some((error, resource)) => {
            let failure = cleanup_failure(
                &resource,
                "native temporary cleanup failed",
                Some(Arc::new(error)),
            );
            CleanupOutcome::Failed { failure, resource }
        }
    }
}

/// Cleans the currently owned native resource and returns it with any error.
///
/// The mutex serializes cleanup against other queued commands; successful
/// cleanup clears the native value so the owner cannot attempt it twice.
///
/// # Parameters
///
/// * `resource` — owner containing the native temporary object to release.
#[cfg(test)]
fn cleanup_resource(resource: &LocalTempResource) -> Result<(), crate::LocalFileError> {
    cleanup_resource_with(resource, || {})
}

/// Runs cleanup while borrowing the original native owner, so a panic cannot
/// consume it before the caller has built a recoverable outcome.
///
/// # Parameters
///
/// * `resource` — owner containing the native temporary object to release.
/// * `before_cleanup` — callback run while holding the owner lock and before
///   native cleanup begins.
fn cleanup_resource_with(
    resource: &LocalTempResource,
    before_cleanup: impl FnOnce(),
) -> Result<(), crate::LocalFileError> {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut native = resource.native.lock().unwrap_or_else(|e| e.into_inner());
        before_cleanup();
        match native.as_mut() {
            Some(LocalTempNative::File(value)) => value.cleanup().map(|()| {
                native.take();
            }),
            Some(LocalTempNative::Sealed(value)) => value.cleanup().map(|()| {
                native.take();
            }),
            Some(LocalTempNative::Directory(value)) => value.cleanup().map(|()| {
                native.take();
            }),
            Some(LocalTempNative::Recovery(value)) => value.cleanup().map(|()| {
                native.take();
            }),
            Some(LocalTempNative::Unconfirmed(LocalTempCleanupAnchor::File(anchor))) => {
                anchor.cleanup().map(|()| {
                    native.take();
                })
            }
            Some(LocalTempNative::Unconfirmed(LocalTempCleanupAnchor::Directory(anchor))) => {
                anchor.cleanup().map(|()| {
                    native.take();
                })
            }
            None => Ok(()),
        }
    }));
    match result {
        Ok(result) => result,
        Err(payload) => {
            dispose_panic_payload(payload);
            Err(crate::LocalFileError::new(
                crate::LocalFileErrorKind::Indeterminate,
                crate::LocalFileOperation::Cleanup,
            ))
        }
    }
}

/// Builds diagnostics tied to the registered resource identity.
///
/// # Parameters
///
/// * `resource` — owner whose stable identifier is included in the failure.
/// * `summary` — concise description of the cleanup failure stage.
/// * `source` — optional underlying native error retained for diagnostics.
fn cleanup_failure(
    resource: &LocalTempResource,
    summary: &str,
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
) -> qubit_operation::CleanupFailure {
    qubit_operation::CleanupFailure {
        resource_id: resource
            .id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expect("managed temp resource has an id before cleanup"),
        stage: qubit_operation::CleanupStage::Drop,
        summary: qubit_operation::DiagnosticSummary::new(summary),
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::task::Context;
    use std::task::Poll;
    use std::task::RawWaker;
    use std::task::RawWakerVTable;
    use std::task::Waker;

    use qubit_operation::AsyncCleanup;
    use qubit_operation::CleanupContext;
    use qubit_operation::CleanupOutcome;
    use qubit_operation::ManagerOptions;
    use qubit_operation::OperationManager;
    use qubit_operation::OperationOptions;
    use qubit_operation::OperationOutcome;

    use super::CleanupState;
    use super::CleanupWait;
    use super::LocalCleanup;
    use super::cleanup_resource;
    use super::publish_cleanup_result;
    use super::safe_wake;
    use crate::LocalFileOperation;
    use crate::LocalFileSystem;
    use crate::operation::LocalExecutionConfig;
    use crate::operation::LocalIoExecutor;
    use crate::operation::LocalTempResource;
    #[cfg(feature = "test-support")]
    use crate::operation::temp::LocalTempCleanupAnchor;
    use crate::operation::temp::LocalTempNative;
    #[cfg(feature = "test-support")]
    use crate::options::LocalTempDirectoryOptions;
    use crate::options::LocalTempFileOptions;

    struct DropPanics;
    struct ThreadWake(std::thread::Thread);
    struct CountingWake(Arc<qubit_atomic::atomic::primitive::AtomicUsize>);
    struct BlockingWake {
        entered: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl std::task::Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    impl std::task::Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.0.seq_cst().fetch_add(1);
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.seq_cst().fetch_add(1);
        }
    }
    impl std::task::Wake for BlockingWake {
        fn wake(self: Arc<Self>) {
            let _ = self.entered.send(());
            let _ = self.release.lock().expect("wake release lock").recv();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            let _ = self.entered.send(());
            let _ = self.release.lock().expect("wake release lock").recv();
        }
    }
    impl std::task::Wake for DropPanics {
        fn wake(self: Arc<Self>) {
            std::thread::current().unpark();
        }
    }
    impl Drop for DropPanics {
        fn drop(&mut self) {
            std::panic::panic_any(());
        }
    }

    unsafe fn clone_panics(_: *const ()) -> RawWaker {
        std::panic::panic_any(())
    }
    unsafe fn raw_noop(_: *const ()) {}
    unsafe fn publish_completion_on_clone(data: *const ()) -> RawWaker {
        let state = unsafe { &*(data.cast::<CleanupState>()) };
        *state.result.lock().expect("cleanup result lock") = Some(None);
        unsafe { Arc::increment_strong_count(data.cast::<CleanupState>()) };
        RawWaker::new(data, &COMPLETION_ON_CLONE_VTABLE)
    }
    unsafe fn publish_completion_then_panic_on_clone(data: *const ()) -> RawWaker {
        let state = unsafe { &*(data.cast::<CleanupState>()) };
        *state.result.lock().expect("cleanup result lock") = Some(None);
        std::panic::panic_any(());
    }
    unsafe fn drop_state_waker(data: *const ()) {
        unsafe { Arc::decrement_strong_count(data.cast::<CleanupState>()) };
    }
    unsafe fn wake_panics(_: *const ()) {
        std::panic::panic_any(())
    }
    static CLONE_PANIC_VTABLE: RawWakerVTable =
        RawWakerVTable::new(clone_panics, raw_noop, raw_noop, raw_noop);
    static WAKE_PANIC_VTABLE: RawWakerVTable =
        RawWakerVTable::new(raw_clone, wake_panics, wake_panics, raw_noop);
    static COMPLETION_ON_CLONE_VTABLE: RawWakerVTable = RawWakerVTable::new(
        publish_completion_on_clone,
        raw_noop,
        raw_noop,
        drop_state_waker,
    );
    static COMPLETION_THEN_CLONE_PANIC_VTABLE: RawWakerVTable = RawWakerVTable::new(
        publish_completion_then_panic_on_clone,
        raw_noop,
        raw_noop,
        drop_state_waker,
    );

    unsafe fn raw_clone(data: *const ()) -> RawWaker {
        RawWaker::new(data, &WAKE_PANIC_VTABLE)
    }

    fn clone_panic_waker() -> Waker {
        // The raw pointer is never dereferenced; all operations are explicit
        // no-ops except clone, which intentionally panics for this regression.
        unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &CLONE_PANIC_VTABLE)) }
    }

    fn plain_waker() -> Waker {
        Waker::from(Arc::new(ThreadWake(std::thread::current())))
    }

    #[test]
    fn test_hostile_and_thread_waker_test_helpers_cover_wake_paths() {
        let thread_wake = Arc::new(ThreadWake(std::thread::current()));
        std::task::Wake::wake_by_ref(&thread_wake);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        release_tx
            .send(())
            .expect("release is ready before the wake");
        let blocking_wake = Arc::new(BlockingWake {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        });
        std::task::Wake::wake_by_ref(&blocking_wake);
        entered_rx.recv().expect("by-reference wake is observed");

        let panic_waker =
            unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &WAKE_PANIC_VTABLE)) };
        let cloned_panic_waker = panic_waker.clone();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || cloned_panic_waker.wake_by_ref()
            ))
            .is_err()
        );

        safe_wake(Waker::from(Arc::new(DropPanics)));
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        let wake_count = Arc::new(qubit_atomic::atomic::primitive::AtomicUsize::new(0));
        let waker = Waker::from(Arc::new(CountingWake(Arc::clone(&wake_count))));
        let mut context = Context::from_waker(&waker);
        let mut future = Box::pin(future);
        loop {
            match future.as_mut().poll(&mut context) {
                Poll::Ready(value) => return value,
                Poll::Pending => std::thread::park_timeout(std::time::Duration::from_millis(1)),
            }
        }
    }

    fn poll_for<F: Future>(
        mut future: Pin<&mut F>,
        timeout: std::time::Duration,
    ) -> Option<F::Output> {
        let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
        let mut context = Context::from_waker(&waker);
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                return Some(value);
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return None;
            }
            std::thread::park_timeout(deadline.saturating_duration_since(now));
        }
    }

    fn test_owner(
        manager: &OperationManager,
        executor: &LocalIoExecutor,
        parent: &std::path::Path,
    ) -> LocalTempResource {
        let id = match manager
            .run(OperationOptions::default(), |scope| {
                let reservation = scope.reserve_resource().expect("identity reservation");
                let reference = match reservation.commit(()) {
                    Ok(reference) => reference,
                    Err(_) => panic!("identity resource commits"),
                };
                Ok::<_, ()>(reference.id())
            })
            .expect("identity operation")
        {
            OperationOutcome::Succeeded(id) => id,
            _ => panic!("identity operation succeeds"),
        };
        let file = LocalFileSystem::host()
            .expect("filesystem")
            .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent))
            .expect("native temp file");
        let owner = LocalTempResource::new(
            LocalTempNative::File(file),
            executor.reserve_disk(1).expect("disk permit"),
            executor.reserve_handle().expect("handle permit"),
            executor.reserve_cleanup().expect("cleanup permit"),
        );
        *owner.id.lock().expect("resource id lock") = Some(id);
        owner
    }

    #[cfg(feature = "test-support")]
    fn assert_cleanup_dispatch_retries(
        resource: LocalTempResource,
        parent: &std::path::Path,
        fault: &str,
    ) {
        let _fault = crate::test_support::install_test_fault(fault).expect("cleanup fault");
        let Err(_error) = cleanup_resource(&resource) else {
            panic!("first cleanup should retain the owner after injected failure");
        };
        drop(_fault);
        assert!(cleanup_resource(&resource).is_ok());
        assert_eq!(std::fs::read_dir(parent).unwrap().count(), 0);
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_local_cleanup_dispatch_retries_file_and_directory_anchors() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())
            .expect("executor");

        let file_resource = test_owner(&manager, &executor, parent.path());
        {
            let mut native = file_resource.native.lock().expect("native lock");
            let Some(LocalTempNative::File(mut file)) = native.take() else {
                panic!("test owner should contain a file");
            };
            let anchor = file.cleanup_anchor();
            file.disarm_cleanup_on_drop();
            drop(file);
            *native = Some(LocalTempNative::Unconfirmed(LocalTempCleanupAnchor::File(
                anchor,
            )));
        }
        assert_cleanup_dispatch_retries(file_resource, parent.path(), "temp-file-sandbox-remove");

        let directory_resource = test_owner(&manager, &executor, parent.path());
        {
            let mut native = directory_resource.native.lock().expect("native lock");
            let Some(LocalTempNative::File(file)) = native.take() else {
                panic!("test owner should contain a file");
            };
            drop(file);
            let mut directory = LocalFileSystem::host()
                .expect("filesystem")
                .create_temp_directory_with_options(
                    &LocalTempDirectoryOptions::new().with_parent(parent.path()),
                )
                .expect("temporary directory");
            let anchor = directory.cleanup_anchor();
            directory.disarm_cleanup_on_drop();
            drop(directory);
            *native = Some(LocalTempNative::Unconfirmed(
                LocalTempCleanupAnchor::Directory(anchor),
            ));
        }
        assert_cleanup_dispatch_retries(
            directory_resource,
            parent.path(),
            "temp-directory-sandbox-remove",
        );
    }

    #[test]
    fn test_cleanup_panic_releases_native_lock_and_retries_same_resource_id() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())
            .expect("executor");
        let resource = test_owner(&manager, &executor, parent.path());
        let resource_id = resource
            .id
            .lock()
            .expect("resource id lock")
            .expect("registered id");

        let error = super::cleanup_resource_with(&resource, || panic!("injected cleanup panic"))
            .expect_err("panic becomes an indeterminate cleanup error");
        assert_eq!(crate::LocalFileErrorKind::Indeterminate, error.kind());
        assert_eq!(crate::LocalFileOperation::Cleanup, error.operation());
        assert_eq!(
            resource_id,
            resource
                .id
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .unwrap()
        );
        assert!(
            cleanup_resource(&resource).is_ok(),
            "poisoned native lock remains retryable"
        );
        assert_eq!(
            0,
            std::fs::read_dir(parent.path())
                .expect("temp parent")
                .count()
        );
    }

    #[test]
    fn test_local_cleanup_falls_back_to_reserving_capacity_and_recovers_poisoned_permit_lock() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())
            .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        let context = || {
            CleanupContext::new(qubit_operation::ContextOptions::default())
                .expect("cleanup context")
        };

        let owner = test_owner(&manager, &executor, parent.path());
        drop(
            owner
                .cleanup_permit
                .lock()
                .expect("cleanup permit lock")
                .take(),
        );
        assert!(matches!(
            block_on(Arc::clone(&cleanup).cleanup(owner, context())),
            CleanupOutcome::Released
        ));

        let owner = test_owner(&manager, &executor, parent.path());
        let poisoned = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _permit = owner.cleanup_permit.lock().expect("cleanup permit lock");
                    panic!("poison cleanup permit mutex");
                })
                .join()
        });
        assert!(poisoned.is_err());
        #[cfg(panic = "unwind")]
        crate::operation::poison_test_mutex(&owner.native);
        assert!(matches!(
            block_on(cleanup.cleanup(owner, context())),
            CleanupOutcome::Released
        ));
        assert_eq!(
            0,
            std::fs::read_dir(parent.path())
                .expect("temp parent")
                .count()
        );
    }

    #[test]
    fn test_cleanup_result_is_published_after_its_permit_is_returned() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                worker_count: 1,
                max_open_handles: 1,
                ..LocalExecutionConfig::default()
            },
        )
        .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (gate_release_tx, gate_release_rx) = std::sync::mpsc::channel();
        assert!(
            executor
                .inner
                .queue
                .push(
                    Box::new(move || {
                        started_tx.send(()).expect("test receiver remains open");
                        gate_release_rx.recv().expect("test releases worker gate");
                    }),
                    false,
                    1,
                )
                .is_ok()
        );
        started_rx.recv().expect("worker reaches the gate");
        let owner = test_owner(&manager, &executor, parent.path());
        let context = CleanupContext::new(qubit_operation::ContextOptions::default())
            .expect("cleanup context");
        let mut future = Box::pin(cleanup.cleanup(owner, context));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let waker = Waker::from(Arc::new(BlockingWake {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        }));
        let mut context = Context::from_waker(&waker);

        assert!(matches!(future.as_mut().poll(&mut context), Poll::Pending));
        gate_release_tx.send(()).expect("release worker gate");
        entered_rx
            .recv()
            .expect("worker starts publishing cleanup result");
        assert!(matches!(
            future.as_mut().poll(&mut context),
            Poll::Ready(CleanupOutcome::Released)
        ));
        let permit_available_before_wake_returns = executor.reserve_cleanup().is_some();
        release_tx.send(()).expect("release blocked worker wake");
        assert!(
            permit_available_before_wake_returns,
            "cleanup result became visible before its permit was returned"
        );
    }

    #[test]
    fn test_dropping_pending_cleanup_wait_does_not_cancel_worker_cleanup() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                worker_count: 1,
                ..LocalExecutionConfig::default()
            },
        )
        .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        let (gate_started_tx, gate_started_rx) = std::sync::mpsc::channel();
        let (gate_release_tx, gate_release_rx) = std::sync::mpsc::channel();
        assert!(
            executor
                .inner
                .queue
                .push(
                    Box::new(move || {
                        gate_started_tx
                            .send(())
                            .expect("gate receiver remains open");
                        gate_release_rx.recv().expect("test releases worker gate");
                    }),
                    false,
                    1,
                )
                .is_ok()
        );
        gate_started_rx.recv().expect("worker reaches the gate");

        let owner = test_owner(&manager, &executor, parent.path());
        let path = {
            let native = owner.native.lock().expect("native lock");
            let Some(LocalTempNative::File(file)) = native.as_ref() else {
                panic!("test owner should contain a temporary file");
            };
            file.path().to_path_buf()
        };
        let context = CleanupContext::new(qubit_operation::ContextOptions::default())
            .expect("cleanup context");
        let mut wait = Box::pin(Arc::clone(&cleanup).cleanup(owner, context));
        let waker = plain_waker();
        let mut task_context = Context::from_waker(&waker);
        assert!(matches!(
            wait.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        drop(wait);

        let (following_tx, following_rx) = std::sync::mpsc::channel();
        assert!(
            executor
                .inner
                .queue
                .push(
                    Box::new(move || {
                        following_tx
                            .send(())
                            .expect("test observes following worker task");
                    }),
                    false,
                    1,
                )
                .is_ok()
        );
        gate_release_tx.send(()).expect("release worker gate");
        following_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker continues after detached cleanup wait");
        assert!(
            !path.exists(),
            "detaching the wait does not cancel native cleanup"
        );
        assert!(
            executor.reserve_cleanup().is_some(),
            "cleanup permit returns after completion"
        );
    }

    #[test]
    fn test_local_cleanup_panic_preserves_owner_and_publishes_indeterminate_settlement() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                worker_count: 1,
                max_open_handles: 1,
                ..LocalExecutionConfig::default()
            },
        )
        .expect("executor");

        let (gate_started_tx, gate_started_rx) = std::sync::mpsc::channel();
        let (gate_release_tx, gate_release_rx) = std::sync::mpsc::channel();
        assert!(
            executor
                .inner
                .queue
                .push(
                    Box::new(move || {
                        gate_started_tx
                            .send(())
                            .expect("gate receiver remains open");
                        gate_release_rx
                            .recv_timeout(std::time::Duration::from_secs(2))
                            .expect("test releases the worker gate");
                    }),
                    false,
                    1,
                )
                .is_ok()
        );
        gate_started_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker reaches the gate");

        let (observation_tx, observation_rx) = std::sync::mpsc::sync_channel(1);
        let (body_done_tx, body_done_rx) = std::sync::mpsc::channel();
        let (resource_id_tx, resource_id_rx) = std::sync::mpsc::channel();
        let parent_path = parent.path().to_path_buf();
        let body_executor = executor.clone();
        let mut operation = match block_on(manager.as_async().submit(
            OperationOptions::default(),
            move |scope| async move {
                let reservation = scope.reserve_resource().expect("resource reservation");
                let file = LocalFileSystem::host()
                    .expect("filesystem")
                    .create_temp_file_with_options(
                        &LocalTempFileOptions::new().with_parent(&parent_path),
                    )
                    .expect("native temp file");
                let owner = LocalTempResource::new(
                    LocalTempNative::File(file),
                    body_executor.reserve_disk(1).expect("disk permit"),
                    body_executor.reserve_handle().expect("handle permit"),
                    body_executor.reserve_cleanup().expect("cleanup permit"),
                );
                let id_slot = Arc::clone(&owner.id);
                let cleanup = LocalCleanup::new(body_executor.cleanup_executor());
                #[cfg(panic = "unwind")]
                crate::operation::poison_test_mutex(&cleanup.panic_during_cleanup);
                cleanup.inject_panic_during_cleanup(observation_tx);
                let reference = reservation
                    .commit_with(owner, cleanup)
                    .expect("managed temporary resource");
                *id_slot.lock().unwrap_or_else(|error| error.into_inner()) = Some(reference.id());
                resource_id_tx
                    .send(reference.id())
                    .expect("test records resource identity");
                drop(reference);
                body_done_tx
                    .send(())
                    .expect("test observes body completion");
                Ok::<(), ()>(())
            },
        )) {
            Ok(operation) => operation,
            Err(_) => panic!("operation submission succeeds"),
        };
        assert!(matches!(
            block_on(operation.wait_outcome()).expect("operation outcome"),
            OperationOutcome::Succeeded(())
        ));
        body_done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("operation dropped the resource reference");
        assert!(
            executor.reserve_cleanup().is_none(),
            "queued cleanup holds the only cleanup permit"
        );

        let mut settlement = Box::pin(operation.wait_settlement());
        assert!(poll_for(settlement.as_mut(), std::time::Duration::from_millis(25)).is_none());

        let (following_tx, following_rx) = std::sync::mpsc::channel();
        let following_executor = executor.clone();
        assert!(
            executor
                .inner
                .queue
                .push(
                    Box::new(move || {
                        let permit = following_executor.reserve_cleanup();
                        let permit_returned = permit.is_some();
                        drop(permit);
                        following_tx
                            .send(permit_returned)
                            .expect("test observes following task");
                    }),
                    false,
                    1,
                )
                .is_ok()
        );
        gate_release_tx.send(()).expect("release worker gate");

        let observation = observation_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("LocalCleanup reaches its instance-scoped panic seam");
        assert!(!observation.owner_removed);
        assert!(observation.pending_result_empty);
        assert!(observation.result_empty);
        assert!(
            following_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("worker runs the queued task after cleanup panic"),
            "cleanup permit is returned before the following task runs"
        );
        let report = poll_for(settlement.as_mut(), std::time::Duration::from_secs(2))
            .expect("cleanup panic is settled as a failure");
        assert_eq!(1, report.cleanup_failures_total);
        let failure = report
            .cleanup_failures
            .first()
            .expect("indeterminate cleanup failure");
        assert_eq!("native temporary cleanup failed", failure.summary.as_str());
        let resource_id = resource_id_rx.recv().expect("recorded resource identity");
        assert_eq!(resource_id, failure.resource_id);
        let source = failure
            .source
            .as_ref()
            .expect("indeterminate error diagnostic");
        let error = source
            .downcast_ref::<crate::LocalFileError>()
            .expect("local file error");
        assert_eq!(crate::LocalFileErrorKind::Indeterminate, error.kind());
        assert_eq!(crate::LocalFileOperation::Cleanup, error.operation());
        assert_eq!(
            1,
            std::fs::read_dir(parent.path())
                .expect("temp parent")
                .count()
        );

        let recovery = report
            .recoveries
            .first()
            .expect("indeterminate cleanup retains a recovery handle")
            .clone();
        assert_eq!(
            recovery.snapshot().resources.as_ref(),
            &[resource_id],
            "recovery handle retains the same resource"
        );
        let retry = recovery
            .try_retry()
            .expect("cleanup recovery retry is admitted")
            .wait()
            .expect("cleanup recovery retry completes");
        assert_eq!(
            qubit_operation::RecoveryPhase::Resolved,
            retry.recovery.phase
        );
        assert_eq!(
            0,
            std::fs::read_dir(parent.path())
                .expect("temp parent")
                .count()
        );
    }

    #[test]
    fn test_cleanup_completion_recovers_poisoned_publication_locks() {
        let state = CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(None),
        };
        #[cfg(panic = "unwind")]
        {
            crate::operation::poison_test_mutex(&state.pending_result);
            crate::operation::poison_test_mutex(&state.result);
            crate::operation::poison_test_mutex(&state.waker);
        }
        *state
            .pending_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(None);
        let wake_count = Arc::new(qubit_atomic::atomic::primitive::AtomicUsize::new(0));
        let waker = Waker::from(Arc::new(CountingWake(Arc::clone(&wake_count))));
        *state
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(waker);

        publish_cleanup_result(&state);

        assert!(
            state
                .result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some()
        );
        assert!(
            state
                .waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
        );
        assert_eq!(1, wake_count.load_seq_cst());
    }

    fn cleanup_error() -> crate::LocalFileError {
        crate::LocalFileError::from_io(
            LocalFileOperation::Cleanup,
            None,
            None,
            std::io::Error::other("injected cleanup failure"),
        )
    }

    #[test]
    fn test_panicking_waker_clone_and_drop_do_not_lose_failed_cleanup_owner() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())
            .expect("executor");
        let owner = test_owner(&manager, &executor, parent.path());
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(Some(owner)),
        });
        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });

        let clone_panicking = clone_panic_waker();
        let mut clone_context = Context::from_waker(&clone_panicking);
        assert!(matches!(
            wait.as_mut().poll(&mut clone_context),
            Poll::Pending
        ));
        assert!(state.owner.lock().expect("owner lock").is_some());

        *state.waker.lock().expect("waker lock") =
            Some(unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &WAKE_PANIC_VTABLE)) });
        safe_wake(
            state
                .waker
                .lock()
                .expect("waker lock")
                .take()
                .expect("wake waker"),
        );

        let owner = state
            .owner
            .lock()
            .expect("owner lock")
            .take()
            .expect("owner retained after clone panic");
        *state.result.lock().expect("result lock") = Some(Some((cleanup_error(), owner)));
        *state.waker.lock().expect("waker lock") = Some(Waker::from(Arc::new(DropPanics)));
        let normal = plain_waker();
        let mut normal_context = Context::from_waker(&normal);
        let outcome = wait.as_mut().poll(&mut normal_context);
        let CleanupOutcome::Failed { resource, .. } = (match outcome {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("completed cleanup result remains observable"),
        }) else {
            panic!("simulated cleanup failure remains retryable");
        };

        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        let context = CleanupContext::new(qubit_operation::ContextOptions::default())
            .expect("cleanup context");
        assert!(matches!(
            block_on(cleanup.cleanup(resource, context)),
            CleanupOutcome::Released
        ));
        assert_eq!(
            std::fs::read_dir(parent.path())
                .expect("read temp parent")
                .count(),
            0
        );
    }

    #[test]
    fn test_cleanup_wait_observes_completion_during_waker_registration() {
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(None),
        });
        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });
        let raw = RawWaker::new(
            Arc::into_raw(Arc::clone(&state)).cast(),
            &COMPLETION_ON_CLONE_VTABLE,
        );
        let waker = unsafe { Waker::from_raw(raw) };
        let mut context = Context::from_waker(&waker);

        assert!(matches!(
            wait.as_mut().poll(&mut context),
            Poll::Ready(CleanupOutcome::Released)
        ));
        assert!(state.waker.lock().expect("cleanup waker lock").is_none());
    }

    #[test]
    fn test_cleanup_wait_returns_published_result_before_cloning_waker() {
        let state = Arc::new(CleanupState {
            result: Mutex::new(Some(None)),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(None),
        });
        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });
        let panicking_waker = clone_panic_waker();
        let mut context = Context::from_waker(&panicking_waker);

        assert!(matches!(
            wait.as_mut().poll(&mut context),
            Poll::Ready(CleanupOutcome::Released)
        ));
        assert!(state.result.lock().expect("cleanup result lock").is_none());
        assert!(state.waker.lock().expect("cleanup waker lock").is_none());
    }

    #[test]
    fn test_cleanup_wait_rechecks_result_after_waker_clone_panics() {
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(None),
        });
        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });
        let raw = RawWaker::new(
            Arc::into_raw(Arc::clone(&state)).cast(),
            &COMPLETION_THEN_CLONE_PANIC_VTABLE,
        );
        let waker = unsafe { Waker::from_raw(raw) };
        let mut context = Context::from_waker(&waker);

        assert!(matches!(
            wait.as_mut().poll(&mut context),
            Poll::Ready(CleanupOutcome::Released)
        ));
        assert!(state.waker.lock().expect("cleanup waker lock").is_none());
        assert!(state.result.lock().expect("cleanup result lock").is_none());
    }

    #[test]
    fn test_cleanup_wait_recovers_poisoned_result_lock_after_waker_clone_panics() {
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(None),
        });
        let poisoned = std::thread::scope(|scope| {
            let state = Arc::clone(&state);
            scope
                .spawn(move || {
                    let _result = state.result.lock().expect("result lock before poisoning");
                    panic!("poison cleanup result mutex");
                })
                .join()
        });
        assert!(poisoned.is_err());
        assert!(state.result.is_poisoned());

        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });
        let panicking_waker = clone_panic_waker();
        let mut context = Context::from_waker(&panicking_waker);

        assert!(matches!(wait.as_mut().poll(&mut context), Poll::Pending));
        assert!(state.result.is_poisoned());
    }

    #[test]
    fn test_cleanup_wait_recovers_poisoned_waker_lock_while_pending() {
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(None),
        });
        let poisoned = std::thread::scope(|scope| {
            let state = Arc::clone(&state);
            scope
                .spawn(move || {
                    let _waker = state.waker.lock().expect("waker lock before poisoning");
                    panic!("poison cleanup waker mutex");
                })
                .join()
        });
        assert!(poisoned.is_err());
        assert!(state.waker.is_poisoned());

        #[cfg(panic = "unwind")]
        crate::operation::poison_test_mutex(&state.result);

        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });
        let wake_count = Arc::new(qubit_atomic::atomic::primitive::AtomicUsize::new(0));
        let waker = Waker::from(Arc::new(CountingWake(Arc::clone(&wake_count))));
        let mut context = Context::from_waker(&waker);

        assert!(matches!(wait.as_mut().poll(&mut context), Poll::Pending));
        assert!(state.waker.is_poisoned());
        state
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .expect("pending cleanup registers its waker")
            .wake_by_ref();
        assert_eq!(1, wake_count.load_seq_cst());
        *state
            .result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(None);
        assert!(matches!(
            wait.as_mut().poll(&mut context),
            Poll::Ready(CleanupOutcome::Released)
        ));
        assert!(
            state
                .waker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
        );
    }

    #[test]
    fn test_cleanup_wait_replaces_and_safely_drops_the_previous_waker() {
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(Some(Waker::from(Arc::new(DropPanics)))),
            owner: Mutex::new(None),
        });
        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });
        let wake_count = Arc::new(qubit_atomic::atomic::primitive::AtomicUsize::new(0));
        let current_waker = Waker::from(Arc::new(CountingWake(Arc::clone(&wake_count))));
        let mut context = Context::from_waker(&current_waker);

        assert!(matches!(wait.as_mut().poll(&mut context), Poll::Pending));
        let stored_waker = state.waker.lock().expect("cleanup waker lock");
        stored_waker
            .as_ref()
            .expect("current waker is stored")
            .wake_by_ref();
        assert_eq!(1, wake_count.load_seq_cst());
    }

    #[test]
    fn test_cleanup_wait_replaces_waker_on_repeated_pending_poll() {
        let state = Arc::new(CleanupState {
            result: Mutex::new(None),
            pending_result: Mutex::new(None),
            waker: Mutex::new(None),
            owner: Mutex::new(None),
        });
        let mut wait = Box::pin(CleanupWait {
            state: Arc::clone(&state),
            marker: std::marker::PhantomData,
        });
        let first_wake_count = Arc::new(qubit_atomic::atomic::primitive::AtomicUsize::new(0));
        let second_wake_count = Arc::new(qubit_atomic::atomic::primitive::AtomicUsize::new(0));
        let first_waker = Waker::from(Arc::new(CountingWake(Arc::clone(&first_wake_count))));
        let second_waker = Waker::from(Arc::new(CountingWake(Arc::clone(&second_wake_count))));
        let mut first_context = Context::from_waker(&first_waker);
        let mut second_context = Context::from_waker(&second_waker);

        assert!(matches!(
            wait.as_mut().poll(&mut first_context),
            Poll::Pending
        ));
        assert!(state.waker.lock().expect("cleanup waker lock").is_some());

        assert!(matches!(
            wait.as_mut().poll(&mut second_context),
            Poll::Pending
        ));
        let stored_waker = state.waker.lock().expect("cleanup waker lock");
        let stored_waker = stored_waker.as_ref().expect("second poll retains a waker");
        stored_waker.wake_by_ref();
        assert_eq!(0, first_wake_count.load_seq_cst());
        assert_eq!(1, second_wake_count.load_seq_cst());
    }

    #[test]
    fn test_cleanup_runs_on_reserved_worker_and_returns_the_owner_on_capacity_failure() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                max_open_handles: 1,
                ..Default::default()
            },
        )
        .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        let context = || {
            CleanupContext::new(qubit_operation::ContextOptions::default())
                .expect("cleanup context")
        };

        let owner = test_owner(&manager, &executor, parent.path());
        let cleanup_future = Arc::clone(&cleanup).cleanup(owner, context());
        let outcome = block_on(cleanup_future);
        assert!(matches!(outcome, CleanupOutcome::Released));
        assert_eq!(0, std::fs::read_dir(parent.path()).unwrap().count());

        let owner = test_owner(&manager, &executor, parent.path());
        drop(
            owner
                .cleanup_permit
                .lock()
                .expect("cleanup permit lock")
                .take(),
        );
        #[cfg(panic = "unwind")]
        crate::operation::poison_test_mutex(&owner.id);
        let held = executor
            .reserve_cleanup()
            .expect("consume the only cleanup slot");
        let outcome = block_on(Arc::clone(&cleanup).cleanup(owner, context()));
        let CleanupOutcome::Failed { failure, resource } = outcome else {
            panic!("cleanup without a reservation returns the recoverable owner");
        };
        assert_eq!(
            "local cleanup queue capacity exhausted",
            failure.summary.as_str()
        );
        assert!(resource.native.lock().expect("native lock").is_some());
        drop(held);
        assert!(matches!(
            block_on(cleanup.cleanup(resource, context())),
            CleanupOutcome::Released
        ));
        assert_eq!(0, std::fs::read_dir(parent.path()).unwrap().count());
    }

    #[test]
    fn test_cleanup_returns_owner_when_reserved_job_cannot_be_enqueued() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())
            .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        let owner = test_owner(&manager, &executor, parent.path());
        let path = {
            let native = owner.native.lock().expect("native lock");
            let Some(LocalTempNative::File(file)) = native.as_ref() else {
                panic!("test owner should contain a temporary file");
            };
            file.path().to_path_buf()
        };

        // Stopping the shared queue simulates the worker disappearing between
        // reservation and enqueue. The rejected job must leave ownership with
        // the caller so it can diagnose or recover the still-existing file.
        executor.inner.queue.stop();
        let context = CleanupContext::new(qubit_operation::ContextOptions::default())
            .expect("cleanup context");
        let cleanup_future = cleanup.cleanup(owner, context);
        let outcome = block_on(cleanup_future);
        let CleanupOutcome::Failed { failure, resource } = outcome else {
            panic!("rejected cleanup enqueue should return the resource");
        };
        assert_eq!(
            "local cleanup worker is unavailable",
            failure.summary.as_str()
        );
        assert!(
            path.exists(),
            "rejected enqueue must not release the native resource"
        );
        assert!(resource.native.lock().expect("native lock").is_some());
        drop(resource);
        assert!(
            !path.exists(),
            "dropping the returned owner still cleans up the file"
        );
    }

    #[test]
    fn test_cleanup_recovers_poisoned_worker_state_locks() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())
            .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        *cleanup.poison_state_locks.lock().expect("poison hook lock") = true;
        let owner = test_owner(&manager, &executor, parent.path());

        let outcome = block_on(
            cleanup.cleanup(
                owner,
                CleanupContext::new(qubit_operation::ContextOptions::default())
                    .expect("cleanup context"),
            ),
        );

        assert!(matches!(outcome, CleanupOutcome::Released));
        assert_eq!(
            0,
            std::fs::read_dir(parent.path())
                .expect("read parent")
                .count()
        );
    }

    #[test]
    fn test_dropping_unpolled_cleanup_failures_releases_the_native_owner() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                max_open_handles: 1,
                ..LocalExecutionConfig::default()
            },
        )
        .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));
        let context = || {
            CleanupContext::new(qubit_operation::ContextOptions::default())
                .expect("cleanup context")
        };

        let owner = test_owner(&manager, &executor, parent.path());
        let path = {
            let native = owner.native.lock().expect("native lock");
            let Some(LocalTempNative::File(file)) = native.as_ref() else {
                panic!("test owner should contain a temporary file");
            };
            file.path().to_path_buf()
        };
        drop(
            owner
                .cleanup_permit
                .lock()
                .expect("cleanup permit lock")
                .take(),
        );
        let held = executor
            .reserve_cleanup()
            .expect("consume cleanup capacity");
        drop(Arc::clone(&cleanup).cleanup(owner, context()));
        drop(held);
        assert!(
            !path.exists(),
            "dropping the unpolled capacity failure releases the owner"
        );

        let owner = test_owner(&manager, &executor, parent.path());
        let path = {
            let native = owner.native.lock().expect("native lock");
            let Some(LocalTempNative::File(file)) = native.as_ref() else {
                panic!("test owner should contain a temporary file");
            };
            file.path().to_path_buf()
        };
        executor.inner.queue.stop();
        drop(cleanup.cleanup(owner, context()));
        assert!(
            !path.exists(),
            "dropping the unpolled enqueue failure releases the owner"
        );
    }

    #[test]
    fn test_cleanup_wait_observes_pending_then_returns_worker_error_owner() {
        let parent = tempfile::tempdir().expect("temp parent");
        let manager = OperationManager::new(ManagerOptions::default()).expect("manager");
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                worker_count: 1,
                ..LocalExecutionConfig::default()
            },
        )
        .expect("executor");
        let cleanup = Arc::new(LocalCleanup::new(executor.cleanup_executor()));

        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate_permit = executor.reserve_cleanup().expect("cleanup worker permit");
        if executor
            .enqueue_cleanup(
                Box::new(move || {
                    started_tx.send(()).expect("test receiver remains open");
                    release_rx.recv().expect("test releases cleanup worker");
                }),
                gate_permit,
            )
            .is_err()
        {
            panic!("gate job should queue");
        }
        started_rx.recv().expect("cleanup worker reaches gate");

        let owner = test_owner(&manager, &executor, parent.path());
        let source = {
            let native = owner.native.lock().expect("native lock");
            let Some(LocalTempNative::File(file)) = native.as_ref() else {
                panic!("test owner should contain a temporary file");
            };
            file.path().to_path_buf()
        };
        let blocker = source
            .parent()
            .expect("temporary file has a sandbox")
            .join("cleanup-blocker");
        std::fs::write(&blocker, b"keep sandbox nonempty").expect("block sandbox release");
        let context = CleanupContext::new(qubit_operation::ContextOptions::default())
            .expect("cleanup context");
        let mut wait = Box::pin(Arc::clone(&cleanup).cleanup(owner, context));
        let waker = plain_waker();
        let mut task_context = Context::from_waker(&waker);
        assert!(matches!(
            wait.as_mut().poll(&mut task_context),
            Poll::Pending
        ));

        release_tx.send(()).expect("release cleanup worker");
        let outcome = loop {
            match wait.as_mut().poll(&mut task_context) {
                Poll::Ready(outcome) => break outcome,
                Poll::Pending => std::thread::park_timeout(std::time::Duration::from_millis(1)),
            }
        };
        let CleanupOutcome::Failed { resource, .. } = outcome else {
            panic!("native worker error should return the cleanup owner");
        };
        std::fs::remove_file(blocker).expect("allow sandbox recovery");
        let retry_context =
            CleanupContext::new(qubit_operation::ContextOptions::default()).expect("retry context");
        assert!(matches!(
            block_on(cleanup.cleanup(resource, retry_context)),
            CleanupOutcome::Released
        ));
        assert_eq!(
            0,
            std::fs::read_dir(parent.path())
                .expect("temp parent remains")
                .count()
        );
    }
}
