// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#![cfg(feature = "async")]

use std::io::Read;
use std::io::Write;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use qubit_atomic::atomic::primitive::AtomicUsize;
use qubit_io::AsyncInput;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::operation::LocalExecutionConfig;
use qubit_local_files::operation::LocalIoExecutor;
use qubit_local_files::operation::handoff::LocalStageFailure;
use qubit_local_files::operation::handoff::LocalStageOptions;
use qubit_local_files::operation::handoff::stage_bytes;
use qubit_local_files::operation::handoff::stage_stream;
use qubit_local_files::operation::temp::LocalCreateFailure;
use qubit_local_files::options::LocalTempDirectoryOptions;
use qubit_local_files::options::LocalTempFileOptions;
use qubit_operation::ManagerOptions;
use qubit_operation::OperationManager;
use qubit_operation::OperationOptions;
use qubit_operation::OperationOutcome;
use qubit_operation::StopReason;

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::sync::Arc;
    use std::sync::Condvar;
    use std::sync::Mutex;
    use std::task::Context;
    use std::task::Poll;
    use std::task::Wake;
    use std::task::Waker;

    struct Signal((Mutex<bool>, Condvar));
    impl Wake for Signal {
        fn wake(self: Arc<Self>) {
            let (lock, signal) = &self.0;
            *lock.lock().unwrap() = true;
            signal.notify_one();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            let (lock, signal) = &self.0;
            *lock.lock().unwrap() = true;
            signal.notify_one();
        }
    }

    let signal = Arc::new(Signal((Mutex::new(false), Condvar::new())));
    let waker = Waker::from(Arc::clone(&signal));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        let (lock, condvar) = &signal.0;
        let mut ready = lock.lock().unwrap();
        while !*ready {
            ready = condvar.wait(ready).unwrap();
        }
        *ready = false;
    }
}

fn setup() -> (OperationManager, LocalIoExecutor, LocalFileSystem) {
    let manager = OperationManager::new(ManagerOptions::default()).unwrap();
    let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
    let filesystem = LocalFileSystem::host().unwrap();
    (manager, executor, filesystem)
}

#[test]
fn test_async_temp_directory_creation_completes_and_reports_native_failure() {
    let (manager, executor, filesystem) = setup();
    let parent = tempfile::tempdir().expect("temporary parent should be created");
    let mut created = qubit_local_files::operation::temp::submit_temp_directory(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        LocalTempDirectoryOptions::new().with_parent(parent.path()),
    )
    .expect("directory creation should be admitted");
    let access = match block_on(created.wait_outcome()).expect("creation outcome should arrive") {
        OperationOutcome::Succeeded(access) => access,
        _ => panic!("directory creation should succeed"),
    };
    assert_eq!(1, std::fs::read_dir(parent.path()).expect("read parent").count());
    drop(access);
    let settlement = block_on(created.wait_settlement());
    assert_eq!(0, settlement.recovery_count);
    assert!(settlement.cleanup_failures.is_empty());
    assert_eq!(0, std::fs::read_dir(parent.path()).expect("read parent").count());

    let missing_parent = parent.path().join("missing");
    let mut failed = qubit_local_files::operation::temp::submit_temp_directory(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        LocalTempDirectoryOptions::new().with_parent(&missing_parent),
    )
    .expect("directory failure is reported after admission");
    assert!(matches!(
        block_on(failed.wait_outcome()).expect("failure outcome should arrive"),
        OperationOutcome::Failed(LocalCreateFailure::Local(_))
    ));
    let settlement = block_on(failed.wait_settlement());
    assert_eq!(0, settlement.recovery_count);
    assert!(settlement.cleanup_failures.is_empty());
    assert!(!missing_parent.exists());

    let mut failed_file = qubit_local_files::operation::temp::submit_temp_file(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        LocalTempFileOptions::new().with_parent(&missing_parent),
    )
    .expect("file failure is reported after admission");
    assert!(matches!(
        block_on(failed_file.wait_outcome()).expect("failure outcome should arrive"),
        OperationOutcome::Failed(LocalCreateFailure::Local(_))
    ));
    let settlement = block_on(failed_file.wait_settlement());
    assert_eq!(0, settlement.recovery_count);
    assert!(settlement.cleanup_failures.is_empty());

    let (closed_manager, closed_executor, closed_filesystem) = setup();
    closed_manager.close_admission();
    let rejected_options = LocalTempDirectoryOptions::new().with_parent(parent.path());
    let rejected = qubit_local_files::operation::temp::submit_temp_directory(
        closed_filesystem,
        closed_executor,
        &closed_manager.as_async(),
        OperationOptions::default(),
        rejected_options.clone(),
    )
    .err()
    .expect("closed manager rejects directory admission");
    assert_eq!(rejected_options, rejected.into_request());
}

struct SliceInput {
    bytes: Vec<u8>,
    position: usize,
    polls: Arc<AtomicUsize>,
}

impl AsyncInput for SliceInput {
    type Item = u8;

    unsafe fn poll_read_unchecked(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut [u8],
        index: usize,
        count: usize,
    ) -> Poll<qubit_io::TransferResult<usize>> {
        let this = self.get_mut();
        this.polls.seq_cst().fetch_add(1);
        let count = count.min(this.bytes.len().saturating_sub(this.position));
        output[index..index + count].copy_from_slice(&this.bytes[this.position..this.position + count]);
        this.position += count;
        Poll::Ready(Ok(count))
    }
}

fn slice_input(bytes: &[u8]) -> (SliceInput, Arc<AtomicUsize>) {
    let polls = Arc::new(AtomicUsize::new(0));
    (
        SliceInput {
            bytes: bytes.to_vec(),
            position: 0,
            polls: Arc::clone(&polls),
        },
        polls,
    )
}

#[test]
fn test_external_manager_view_accepts_byte_and_stream_stages_after_group_drain() {
    let manager = OperationManager::new(ManagerOptions::default()).unwrap();
    let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
    let report = executor
        .request_shutdown(qubit_operation::ShutdownMode::Drain)
        .wait()
        .unwrap();
    assert_eq!(report.snapshot.active_operations, 0);
    let filesystem = LocalFileSystem::host().unwrap();
    let async_manager = manager.as_async();

    let mut bytes = stage_bytes(
        filesystem.clone(),
        executor.clone(),
        &async_manager,
        OperationOptions::default(),
        b"after drain".to_vec(),
        LocalStageOptions::default(),
    )
    .expect("external manager view accepts byte stage");
    let lease = match block_on(bytes.wait_outcome()).unwrap() {
        OperationOutcome::Succeeded(lease) => lease,
        _ => panic!("byte stage should succeed"),
    };
    drop(lease);
    let settlement = block_on(bytes.wait_settlement());
    assert_eq!(settlement.recovery_count, 0);
    assert!(settlement.cleanup_failures.is_empty());

    let (input, _) = slice_input(b"stream after drain");
    let mut stream = stage_stream(
        filesystem,
        executor,
        &async_manager,
        OperationOptions::default(),
        input,
        LocalStageOptions::default(),
    )
    .expect("external manager view accepts stream stage");
    let lease = match block_on(stream.wait_outcome()).unwrap() {
        OperationOutcome::Succeeded(lease) => lease,
        _ => panic!("stream stage should succeed"),
    };
    drop(lease);
    let settlement = block_on(stream.wait_settlement());
    assert_eq!(settlement.recovery_count, 0);
    assert!(settlement.cleanup_failures.is_empty());
}

#[test]
fn test_stage_bytes_rejects_over_limit_and_returns_the_original_vec_before_admission() {
    let manager = OperationManager::new(ManagerOptions::default()).unwrap();
    let executor = LocalIoExecutor::new(
        manager.clone(),
        LocalExecutionConfig {
            max_owned_bytes: 16,
            ..LocalExecutionConfig::default()
        },
    )
    .unwrap();
    let filesystem = LocalFileSystem::host().unwrap();
    let bytes = Vec::with_capacity(32);
    let pointer = bytes.as_ptr();
    let result = stage_bytes(
        filesystem,
        executor,
        &manager.as_async(),
        OperationOptions::default(),
        bytes,
        LocalStageOptions::default(),
    );
    let returned = match result {
        Err(error) => error.into_bytes(),
        Ok(_) => panic!("over-limit stage must be rejected before admission"),
    };
    assert_eq!(returned.capacity(), 32);
    assert_eq!(returned.as_ptr(), pointer);
}

#[test]
fn test_stage_bytes_returns_original_allocation_for_content_and_disk_budget_rejections() {
    let manager = OperationManager::new(ManagerOptions::default()).unwrap();
    let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
    let filesystem = LocalFileSystem::host().unwrap();

    for stage in [
        LocalStageOptions {
            max_content_bytes: 1,
            ..LocalStageOptions::default()
        },
        LocalStageOptions {
            disk_reservation_bytes: 1,
            ..LocalStageOptions::default()
        },
    ] {
        let mut bytes = Vec::with_capacity(16);
        bytes.extend_from_slice(b"ab");
        let pointer = bytes.as_ptr();
        let returned = match stage_bytes(
            filesystem.clone(),
            executor.clone(),
            &manager.as_async(),
            OperationOptions::default(),
            bytes,
            stage,
        ) {
            Err(error) => error.into_bytes(),
            Ok(_) => panic!("invalid payload or disk budget must be rejected"),
        };
        assert_eq!(returned, b"ab");
        assert_eq!(returned.capacity(), 16);
        assert_eq!(returned.as_ptr(), pointer);
    }
}

#[test]
fn test_stage_stream_returns_unpolled_input_when_disk_budget_is_too_small() {
    let (manager, executor, filesystem) = setup();
    let (input, polls) = slice_input(b"payload");
    let result = stage_stream(
        filesystem,
        executor,
        &manager.as_async(),
        OperationOptions::default(),
        input,
        LocalStageOptions {
            max_content_bytes: 8,
            disk_reservation_bytes: 7,
            ..LocalStageOptions::default()
        },
    );
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("disk reservation below the content limit must be rejected"),
    };
    let qubit_local_files::operation::handoff::LocalStageStreamSubmitError::Budget { input } = error else {
        panic!("the original input must be returned as a budget rejection");
    };
    assert_eq!(input.bytes, b"payload");
    assert_eq!(input.position, 0);
    assert_eq!(polls.load_seq_cst(), 0);
}

#[test]
fn test_stage_reserves_full_disk_budget_before_admission_and_retries_after_release() {
    let short_manager = OperationManager::new(ManagerOptions::default()).unwrap();
    let short_executor = LocalIoExecutor::new(
        short_manager.clone(),
        LocalExecutionConfig {
            max_disk_bytes: 7,
            ..LocalExecutionConfig::default()
        },
    )
    .unwrap();
    let mut short_bytes = Vec::with_capacity(24);
    short_bytes.extend_from_slice(b"12345678");
    let short_pointer = short_bytes.as_ptr();
    let short_capacity = short_bytes.capacity();
    let short_error = stage_bytes(
        LocalFileSystem::host().unwrap(),
        short_executor.clone(),
        &short_manager.as_async(),
        OperationOptions::default(),
        short_bytes,
        LocalStageOptions {
            max_content_bytes: 8,
            disk_reservation_bytes: 8,
            ..LocalStageOptions::default()
        },
    );
    let short_returned = match short_error {
        Err(error) => error.into_bytes(),
        Ok(_) => panic!("a stage one byte larger than the shared limit must be rejected"),
    };
    assert_eq!(short_returned.as_ptr(), short_pointer);
    assert_eq!(short_returned.capacity(), short_capacity);
    assert_eq!(short_returned, b"12345678");
    let (short_input, short_polls) = slice_input(b"12345678");
    assert!(matches!(
        stage_stream(
            LocalFileSystem::host().unwrap(),
            short_executor,
            &short_manager.as_async(),
            OperationOptions::default(),
            short_input,
            LocalStageOptions {
                max_content_bytes: 8,
                disk_reservation_bytes: 8,
                ..LocalStageOptions::default()
            },
        ),
        Err(qubit_local_files::operation::handoff::LocalStageStreamSubmitError::Budget { .. })
    ));
    assert_eq!(short_polls.load_seq_cst(), 0);

    let manager = OperationManager::new(ManagerOptions::default()).unwrap();
    let executor = LocalIoExecutor::new(
        manager.clone(),
        LocalExecutionConfig {
            max_disk_bytes: 8,
            ..LocalExecutionConfig::default()
        },
    )
    .unwrap();
    let filesystem = LocalFileSystem::host().unwrap();
    let stage = LocalStageOptions {
        max_content_bytes: 8,
        disk_reservation_bytes: 8,
        ..LocalStageOptions::default()
    };

    let mut first = stage_bytes(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        b"12345678".to_vec(),
        stage,
    )
    .expect("exact shared disk capacity is admitted");
    let mut rejected_bytes = Vec::with_capacity(12);
    rejected_bytes.push(b'x');
    let rejected_pointer = rejected_bytes.as_ptr();
    let rejected_capacity = rejected_bytes.capacity();
    let rejected_bytes = match stage_bytes(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        rejected_bytes,
        LocalStageOptions {
            max_content_bytes: 1,
            disk_reservation_bytes: 1,
            ..LocalStageOptions::default()
        },
    ) {
        Err(error) => error.into_bytes(),
        Ok(_) => panic!("an occupied shared disk pool must reject a second stage"),
    };
    assert_eq!(rejected_bytes.as_ptr(), rejected_pointer);
    assert_eq!(rejected_bytes.capacity(), rejected_capacity);
    assert_eq!(rejected_bytes, b"x");

    let (input, polls) = slice_input(b"x");
    let error = match stage_stream(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        input,
        LocalStageOptions {
            max_content_bytes: 1,
            disk_reservation_bytes: 1,
            ..LocalStageOptions::default()
        },
    ) {
        Err(error) => error,
        Ok(_) => panic!("occupied disk capacity rejects stream before admission"),
    };
    let qubit_local_files::operation::handoff::LocalStageStreamSubmitError::Budget { input } = error else {
        panic!("shared disk exhaustion is a budget rejection");
    };
    assert_eq!(input.position, 0);
    assert_eq!(polls.load_seq_cst(), 0);

    let OperationOutcome::Succeeded(lease) = block_on(first.wait_outcome()).unwrap() else {
        panic!("exact-capacity stage should complete");
    };
    assert!(
        matches!(
            stage_bytes(
                filesystem.clone(),
                executor.clone(),
                &manager.as_async(),
                OperationOptions::default(),
                b"x".to_vec(),
                LocalStageOptions {
                    max_content_bytes: 1,
                    disk_reservation_bytes: 1,
                    ..LocalStageOptions::default()
                },
            ),
            Err(qubit_local_files::operation::handoff::LocalStageSubmitError::Budget { .. })
        ),
        "the returned lease keeps its owner's disk permit"
    );
    drop(lease);
    block_on(first.wait_settlement());

    let retry = stage_bytes(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        b"12345678".to_vec(),
        stage,
    );
    assert!(retry.is_ok(), "released full capacity should admit a retry");
    let mut retry = retry.unwrap();
    let OperationOutcome::Succeeded(lease) = block_on(retry.wait_outcome()).unwrap() else {
        panic!("retry should complete after capacity is released");
    };
    drop(lease);
    block_on(retry.wait_settlement());

    let (input, polls) = slice_input(b"12345678");
    let mut stream_retry = stage_stream(
        filesystem,
        executor,
        &manager.as_async(),
        OperationOptions::default(),
        input,
        stage,
    )
    .expect("stream can reserve the full shared capacity after release");
    let OperationOutcome::Succeeded(lease) = block_on(stream_retry.wait_outcome()).unwrap() else {
        panic!("full-capacity stream retry should complete");
    };
    assert_eq!(polls.load_seq_cst(), 2);
    drop(lease);
    block_on(stream_retry.wait_settlement());
}

#[test]
fn test_stage_submit_error_debug_hides_payload_and_preserves_vec_allocation() {
    use qubit_local_files::operation::handoff::LocalStageSubmitError;

    for (error, expected_reason) in [
        (LocalStageSubmitError::Budget { bytes: vec![123; 16] }, None),
        (
            LocalStageSubmitError::Admission {
                reason: qubit_operation::AdmissionError::CapacityExceeded,
                bytes: vec![123; 16],
            },
            Some("CapacityExceeded"),
        ),
    ] {
        let pointer = match &error {
            LocalStageSubmitError::Budget { bytes } | LocalStageSubmitError::Admission { bytes, .. } => bytes.as_ptr(),
        };
        let capacity = match &error {
            LocalStageSubmitError::Budget { bytes } | LocalStageSubmitError::Admission { bytes, .. } => {
                bytes.capacity()
            }
        };
        for formatted in [format!("{error:?}"), format!("{error:#?}")] {
            assert!(!formatted.contains("123"), "payload leaked: {formatted}");
            if let Some(reason) = expected_reason {
                assert!(formatted.contains(reason), "reason omitted: {formatted}");
            }
        }
        let bytes = error.into_bytes();
        assert_eq!(bytes.as_ptr(), pointer);
        assert_eq!(bytes.capacity(), capacity);
        assert_eq!(bytes, vec![123; 16]);
    }
}

#[test]
fn test_stage_admission_rejection_returns_owned_payloads() {
    use qubit_operation::ShutdownMode;

    let (manager, executor, filesystem) = setup();
    let shutdown = manager.request_shutdown(ShutdownMode::Drain).wait().unwrap();
    assert_eq!(shutdown.snapshot.active_operations, 0);

    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(b"owned bytes");
    let pointer = bytes.as_ptr();
    let capacity = bytes.capacity();
    let error = match stage_bytes(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        bytes,
        LocalStageOptions::default(),
    ) {
        Err(error) => error,
        Ok(_) => panic!("a closed manager must reject stage admission"),
    };
    let qubit_local_files::operation::handoff::LocalStageSubmitError::Admission { bytes, .. } = error else {
        panic!("closed manager rejection must preserve the admission reason and payload");
    };
    assert_eq!(bytes, b"owned bytes");
    assert_eq!(bytes.as_ptr(), pointer);
    assert_eq!(bytes.capacity(), capacity);

    let (input, polls) = slice_input(b"owned input");
    let error = match stage_stream(
        filesystem,
        executor,
        &manager.as_async(),
        OperationOptions::default(),
        input,
        LocalStageOptions::default(),
    ) {
        Err(error) => error,
        Ok(_) => panic!("a closed manager must reject stream admission"),
    };
    let qubit_local_files::operation::handoff::LocalStageStreamSubmitError::Admission { input, .. } = error else {
        panic!("closed manager rejection must return the original input");
    };
    assert_eq!(input.bytes, b"owned input");
    assert_eq!(input.position, 0);
    assert_eq!(polls.load_seq_cst(), 0);
}

#[test]
fn test_sealed_export_is_read_only_and_keeps_same_resource_until_last_helper_releases() {
    let (manager, executor, filesystem) = setup();
    let mut operation = stage_bytes(
        filesystem,
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        b"staged payload".to_vec(),
        LocalStageOptions::default(),
    )
    .expect("stage should be admitted");
    let OperationOutcome::Succeeded(lease) = block_on(operation.wait_outcome()).unwrap() else {
        panic!("stage should seal successfully");
    };
    let helper = lease.clone();
    let helper_two = lease.clone();
    assert_eq!(lease.resource_id(), helper.resource_id());
    let export = block_on(helper.export_read_handle(&executor)).expect("sealed handle export");
    let mut file = export.file.try_clone().unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"staged payload");
    assert!(file.write_all(b"x").is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(file.metadata().unwrap().mode() & 0o077, 0);
    }
    drop(file);

    let mut settlement = Box::pin(operation.wait_settlement());
    let waker = std::task::Waker::noop();
    let mut context = Context::from_waker(waker);
    assert!(
        matches!(
            std::future::Future::poll(settlement.as_mut(), &mut context),
            Poll::Pending
        ),
        "outcome readiness must not end helper-held resource lifetime"
    );
    drop(lease);
    drop(export);
    drop(helper);
    assert!(matches!(
        std::future::Future::poll(settlement.as_mut(), &mut context),
        Poll::Pending
    ));
    drop(helper_two);
    assert_eq!(block_on(settlement).recovery_count, 0);
}

#[test]
fn test_stream_uses_one_sentinel_read_for_exact_eof_and_rejects_over_limit() {
    let (manager, executor, filesystem) = setup();
    let (input, polls) = slice_input(b"abc");
    let mut exact = stage_stream(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        input,
        LocalStageOptions {
            max_content_bytes: 3,
            disk_reservation_bytes: 3,
            ..LocalStageOptions::default()
        },
    )
    .unwrap();
    let OperationOutcome::Succeeded(lease) = block_on(exact.wait_outcome()).unwrap() else {
        panic!("exact EOF at the limit should stage successfully");
    };
    assert_eq!(polls.load_seq_cst(), 2, "one full read plus the EOF sentinel");
    let export = block_on(lease.export_read_handle(&executor)).unwrap();
    let mut contents = Vec::new();
    export.file.try_clone().unwrap().read_to_end(&mut contents).unwrap();
    assert_eq!(contents, b"abc");
    drop(export);
    drop(lease);
    block_on(exact.wait_settlement());

    let (input, polls) = slice_input(b"abcd");
    let mut over = stage_stream(
        filesystem,
        executor,
        &manager.as_async(),
        OperationOptions::default(),
        input,
        LocalStageOptions {
            max_content_bytes: 3,
            disk_reservation_bytes: 3,
            ..LocalStageOptions::default()
        },
    )
    .unwrap();
    assert!(matches!(
        block_on(over.wait_outcome()).unwrap(),
        OperationOutcome::Failed(LocalStageFailure::ContentTooLarge)
    ));
    assert_eq!(polls.load_seq_cst(), 2, "the second read is the sentinel");
    assert_eq!(block_on(over.wait_settlement()).recovery_count, 0);
}

#[test]
fn test_rooted_export_is_denied_by_default_and_allowed_only_by_explicit_option() {
    let root = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::metadata(root.path()).unwrap();
        let mut permissions = metadata.permissions();
        permissions.set_mode(permissions.mode() & !0o7000);
        std::fs::set_permissions(root.path(), permissions).unwrap();
    }
    let filesystem = LocalFileSystem::rooted(root.path()).unwrap();
    let manager = OperationManager::new(ManagerOptions::default()).unwrap();
    let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
    let mut denied = stage_bytes(
        filesystem.clone(),
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        b"rooted".to_vec(),
        LocalStageOptions::default(),
    )
    .unwrap();
    let OperationOutcome::Succeeded(lease) = block_on(denied.wait_outcome()).unwrap() else {
        panic!("Rooted stage should succeed");
    };
    assert!(matches!(
        block_on(lease.export_read_handle(&executor)),
        Err(LocalStageFailure::RootedExportDenied)
    ));
    drop(lease);
    block_on(denied.wait_settlement());

    let mut allowed = stage_bytes(
        filesystem,
        executor.clone(),
        &manager.as_async(),
        OperationOptions::default(),
        b"rooted".to_vec(),
        LocalStageOptions {
            export_read_handle: true,
            ..LocalStageOptions::default()
        },
    )
    .unwrap();
    let OperationOutcome::Succeeded(lease) = block_on(allowed.wait_outcome()).unwrap() else {
        panic!("Rooted stage should succeed");
    };
    let export = block_on(lease.export_read_handle(&executor)).unwrap();
    assert_eq!(lease.resource_id(), export.lease.resource_id());
    drop(export);
    drop(lease);
    block_on(allowed.wait_settlement());
}

#[test]
fn test_stream_cancellation_interrupts_a_pending_owned_input() {
    struct PendingInput(std::sync::mpsc::Sender<()>);
    impl AsyncInput for PendingInput {
        type Item = u8;
        unsafe fn poll_read_unchecked(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _output: &mut [u8],
            _index: usize,
            _count: usize,
        ) -> Poll<qubit_io::TransferResult<usize>> {
            let _ = self.0.send(());
            Poll::Pending
        }
    }

    let (manager, executor, filesystem) = setup();
    let (pending_tx, pending_rx) = std::sync::mpsc::channel();
    let mut operation = stage_stream(
        filesystem,
        executor,
        &manager.as_async(),
        OperationOptions::default(),
        PendingInput(pending_tx),
        LocalStageOptions::default(),
    )
    .unwrap();
    pending_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("worker should poll the pending input before cancellation");
    assert_eq!(
        operation.request_stop(StopReason::UserCancelled),
        qubit_operation::StopRequestStatus::Accepted
    );
    let outcome = block_on(operation.wait_outcome()).unwrap();
    assert!(
        matches!(
            &outcome,
            OperationOutcome::Stopped(_) | OperationOutcome::Failed(LocalStageFailure::Stopped)
        ),
        "pending input should stop after cancellation"
    );
}

#[test]
fn test_stream_input_error_is_reported_and_releases_staged_resource() {
    struct FailingInput;
    impl AsyncInput for FailingInput {
        type Item = u8;
        unsafe fn poll_read_unchecked(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _output: &mut [u8],
            _index: usize,
            _count: usize,
        ) -> Poll<qubit_io::TransferResult<usize>> {
            Poll::Ready(Err(qubit_io::TransferError::from_io(
                std::io::Error::new(std::io::ErrorKind::InvalidData, "injected source stream failure"),
                qubit_io::TransferProgress::AtLeast(0),
            )))
        }
    }

    let (manager, executor, filesystem) = setup();
    let mut operation = stage_stream(
        filesystem,
        executor,
        &manager.as_async(),
        OperationOptions::default(),
        FailingInput,
        LocalStageOptions::default(),
    )
    .expect("stream operation should be admitted before its input is polled");

    assert!(matches!(
        block_on(operation.wait_outcome()).expect("operation outcome"),
        OperationOutcome::Failed(LocalStageFailure::Io(error))
            if error.kind() == std::io::ErrorKind::InvalidData
                && error.to_string().contains("injected source stream failure")
    ));
    let settlement = block_on(operation.wait_settlement());
    assert_eq!(0, settlement.recovery_count);
    assert!(settlement.cleanup_failures.is_empty());
}
