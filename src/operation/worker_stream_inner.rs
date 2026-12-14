// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;

use qubit_atomic::atomic::primitive::AtomicBool;
use qubit_atomic::atomic::primitive::AtomicU64;

use super::LocalNativeStream;
use super::worker_stream_queued_request::WorkerStreamQueuedRequest;
use super::worker_stream_state::WorkerStreamState;

/// Shared executor, native handle, and budgets for one stream worker.
pub(super) struct WorkerStreamInner {
    /// Executor that serializes native I/O and cleanup.
    pub(super) executor: super::super::LocalIoExecutor,
    /// Optional native reader or writer owned by this worker.
    ///
    /// `None` is valid after an empty owner is registered and before
    /// `install_native` transfers in a writer. Once installed, the handle
    /// remains owned here until terminal cleanup confirms its closure.
    pub(super) native: Mutex<Option<LocalNativeStream>>,
    /// Results exposed to polling resource handles.
    pub(super) state: Mutex<WorkerStreamState>,
    /// FIFO commands waiting for native execution.
    pub(super) queue: Mutex<VecDeque<WorkerStreamQueuedRequest>>,
    /// Maps each parent write and payload offset to one worker request ID.
    pub(super) native_write_ids: Mutex<std::collections::HashMap<(u64, usize), u64>>,
    /// Next ID reserved for an internal native write attempt.
    pub(super) next_internal_request_id: AtomicU64,
    /// Whether a drain task currently owns the queue.
    pub(super) active: AtomicBool,
    /// Reserved capacity for worker-side cleanup.
    pub(super) cleanup_permit: Mutex<Option<super::super::internal::permits::Permit>>,
    /// Budget retained while buffered stream data is in use.
    pub(super) _buffer_budget: Arc<Mutex<super::super::internal::permits::Permit>>,
    /// Budget retained while the native stream handle is open.
    pub(super) _handle_budget: Mutex<Option<Arc<super::super::internal::permits::Permit>>>,
    /// Optional effect observer updated after each successful append write.
    pub(super) observer: Option<super::super::LocalFactObserver>,
    /// Total bytes confirmed written through this worker.
    pub(super) written_bytes: AtomicU64,
    /// Whether successful writes publish append-specific facts.
    pub(super) append_mode: bool,
    /// Captured filesystem authority used to scope deterministic test gates.
    #[cfg(feature = "test-support")]
    pub(super) authority_identity: usize,
    /// One-shot panic injection scoped to this worker instance.
    #[cfg(test)]
    pub(super) panic_next_command: AtomicBool,
}

impl WorkerStreamInner {
    /// Returns the native handle reservation after confirmed stream closure.
    pub(super) fn release_handle_budget(&self) {
        self._handle_budget
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }

    /// Returns the stream buffer reservation after confirmed stream closure.
    pub(super) fn release_buffer_budget(&self) {
        let mut budget = self._buffer_budget.lock().unwrap_or_else(|error| error.into_inner());
        let reserved_bytes = budget.amount();
        budget.shrink(reserved_bytes);
    }
}
