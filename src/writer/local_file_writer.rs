// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::io;
use std::io::IoSlice;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use qubit_io::ExactWriteProgress;
use qubit_io::Output;
use qubit_io::TransferResult;

use super::internal::LocalCommitSyncObserver;
use super::internal::LocalFileWriterBackend;
use super::internal::WriterByteCount;
use crate::LocalDurabilityRequirement;
use crate::LocalFileCommitError;
use crate::LocalFileError;
use crate::LocalFileErrorKind;
use crate::LocalFileOperation;
use crate::LocalResult;
use crate::LocalWriteFailureState;
use crate::LocalWriteOptions;
use crate::LocalWriteOutcome;
use crate::LocalWritePublicationMethod;
use crate::LocalWriterState;
use crate::local::LocalAtomicDestinationState;
use crate::local::LocalAtomicWriteError;
use crate::policy::LocalFileSyncRequirement;

/// Stateful native byte output and destination publication session.
///
/// # Examples
///
/// This writer implements [`Output`], not `std::io::Write`.
///
/// ```compile_fail
/// fn require_write<T: std::io::Write>() {}
/// require_write::<qubit_local_files::LocalFileWriter>();
/// ```
///
/// ```no_run
/// use std::path::Path;
/// use qubit_io::Output;
///
/// use qubit_local_files::LocalFileSystem;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let filesystem = LocalFileSystem::host()?;
/// let mut writer = filesystem.open_writer(Path::new("output.txt"))?;
/// writer.write_fully(b"hello")?;
/// let _outcome = writer.commit()?;
/// # Ok(())
/// # }
/// ```
#[must_use = "commit or abort the writer to observe its terminal outcome"]
pub struct LocalFileWriter {
    /// Reusable namespace-absolute destination path.
    path: PathBuf,
    /// Non-authoritative destination path captured for diagnostics.
    diagnostic_path: Option<PathBuf>,
    /// Namespace-absolute PWD captured when the writer was opened.
    current_directory: Option<PathBuf>,
    /// Selected native write backend while the session is open.
    backend: Option<LocalFileWriterBackend>,
    /// Policy fixed when the writer is opened.
    options: LocalWriteOptions,
    /// Current observable session state.
    state: LocalWriterState,
    /// Bytes accepted by successful stream writes.
    bytes_written: WriterByteCount,
    /// Publication certainty retained after a non-retryable stream failure.
    failure_state: Option<LocalWriteFailureState>,
    /// Per-writer synchronization observer used by focused crate tests.
    sync_observer: Option<Arc<LocalCommitSyncObserver>>,
}

impl std::fmt::Debug for LocalFileWriter {
    /// Formats writer state while redacting paths that may contain sensitive
    /// data.
    ///
    /// # Parameters
    ///
    /// - `f`: Formatter receiving the debug representation.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the debug representation was written.
    ///
    /// # Errors
    ///
    /// Returns the formatter's error when it cannot accept more output.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backend = self.backend.as_ref().map(|backend| match backend {
            LocalFileWriterBackend::Staged(_) => "Staged",
            LocalFileWriterBackend::Rooted(_) => "Rooted",
            LocalFileWriterBackend::Append(_) => "Append",
        });
        f.debug_struct("LocalFileWriter")
            .field("path", &crate::local_file_system::redacted_path(&self.path))
            .field(
                "diagnostic_path",
                &self
                    .diagnostic_path
                    .as_deref()
                    .map(crate::local_file_system::redacted_path),
            )
            .field(
                "current_directory",
                &self
                    .current_directory
                    .as_deref()
                    .map(crate::local_file_system::redacted_path),
            )
            .field("backend", &backend)
            .field("options", &self.options)
            .field("state", &self.state)
            .field("bytes_written", &self.bytes_written)
            .field("failure_state", &self.failure_state)
            .finish()
    }
}

impl LocalFileWriter {
    /// Creates a writer around a selected native backend.
    ///
    /// # Parameters
    ///
    /// - `diagnostic_path`: Destination path captured for diagnostics.
    /// - `backend`: Staged or append backend.
    /// - `options`: Writer policy.
    ///
    /// # Returns
    ///
    /// An open writer initialized with the supplied backend and policy.
    #[inline]
    pub(crate) fn new(diagnostic_path: PathBuf, backend: LocalFileWriterBackend, options: LocalWriteOptions) -> Self {
        Self {
            path: diagnostic_path.clone(),
            diagnostic_path: Some(diagnostic_path),
            current_directory: None,
            backend: Some(backend),
            options,
            state: LocalWriterState::Open,
            bytes_written: WriterByteCount::default(),
            failure_state: None,
            sync_observer: None,
        }
    }

    /// Reports whether opening this staged writer created a parent directory.
    ///
    /// The result is forwarded from the active backend's recorded creation
    /// facts; it does not infer ownership from the path's current existence.
    ///
    /// # Returns
    ///
    /// `true` when opening the staged writer actually created a parent.
    #[cfg(feature = "async")]
    pub(crate) fn created_parent(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(LocalFileWriterBackend::created_parent)
    }

    /// Returns the reusable namespace-absolute destination path.
    ///
    /// # Returns
    ///
    /// The namespace-absolute destination path retained by this writer.
    #[must_use]
    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the non-authoritative destination path captured for diagnostics.
    ///
    /// Rooted writers retain descriptor authority, so this path can refer to a
    /// replacement after the opened root is renamed.
    ///
    /// # Returns
    ///
    /// `Some(path)` when a diagnostic path was captured, or `None` when no
    /// diagnostic path is available.
    #[inline]
    pub fn diagnostic_path(&self) -> Option<&Path> {
        self.diagnostic_path.as_deref()
    }

    /// Returns the current writer state.
    ///
    /// # Returns
    ///
    /// The lifecycle state currently retained by this writer.
    #[inline]
    pub const fn state(&self) -> LocalWriterState {
        self.state
    }

    /// Returns publication certainty after a non-retryable stream failure.
    ///
    /// `Some` carries the publication state recorded by the writer. `None`
    /// means that no failure conclusion is retained; it does not prove that
    /// the destination is unchanged. Inspect commit or abort outcomes for
    /// their operation-specific conclusions.
    ///
    /// # Returns
    ///
    /// `Some(state)` when a failure conclusion is retained, or `None` when no
    /// failure conclusion is available.
    #[inline]
    pub const fn failure_state(&self) -> Option<LocalWriteFailureState> {
        self.failure_state
    }

    #[cfg(all(test, feature = "async", feature = "test-support", unix))]
    pub(crate) fn set_failure_state_for_test(&mut self, state: LocalWriteFailureState) {
        self.failure_state = Some(state);
    }

    /// Commits bytes and destination publication.
    ///
    /// # Returns
    ///
    /// Achieved atomicity, durability, and byte count.
    ///
    /// # Errors
    ///
    /// Returns `LocalFileCommitError` with a retryable writer only when staged
    /// publication has not started. A `Published` state means the destination
    /// changed before a later durability failure.
    #[allow(clippy::result_large_err)]
    pub fn commit(mut self) -> Result<LocalWriteOutcome, LocalFileCommitError> {
        if self.state != LocalWriterState::Open || self.failure_state.is_some() {
            let failure_state = self.failure_state.unwrap_or(LocalWriteFailureState::NotPublished);
            return Err(LocalFileCommitError::new(
                self.contextualize_error(publication_error(
                    writer_state_error(&self.path, LocalFileOperation::Commit, self.state),
                    failure_state,
                )),
                failure_state,
                None,
            ));
        }
        let backend = self.backend.take().expect("open writer must retain one backend");
        match backend {
            backend @ (LocalFileWriterBackend::Staged(_) | LocalFileWriterBackend::Rooted(_)) => {
                self.commit_staged_backend(backend)
            }
            LocalFileWriterBackend::Append(mut file) => {
                #[cfg(feature = "test-support")]
                let flush_result = if crate::local::test_support_enabled("writer-append-commit-flush") {
                    Err(crate::local::test_fault_error())
                } else {
                    Output::flush(&mut file).map_err(crate::transfer::transfer_error_to_io)
                };
                #[cfg(not(feature = "test-support"))]
                let flush_result = Output::flush(&mut file).map_err(crate::transfer::transfer_error_to_io);
                if let Err(error) = flush_result {
                    return Err(LocalFileCommitError::new(
                        self.contextualize_error(publication_error(
                            writer_io_error(&self.path, LocalFileOperation::Commit, error),
                            LocalWriteFailureState::Indeterminate,
                        )),
                        LocalWriteFailureState::Indeterminate,
                        None,
                    ));
                }
                let sync_requirement = match (self.options.durability(), self.options.file_sync()) {
                    (LocalDurabilityRequirement::Required, _) | (_, LocalFileSyncRequirement::Required) => {
                        LocalFileSyncRequirement::Required
                    }
                    (LocalDurabilityRequirement::Preferred, _) | (_, LocalFileSyncRequirement::Preferred) => {
                        LocalFileSyncRequirement::Preferred
                    }
                    _ => LocalFileSyncRequirement::NotRequired,
                };
                let (durable, file_synced) = match sync_requirement {
                    LocalFileSyncRequirement::NotRequired => (false, false),
                    LocalFileSyncRequirement::Preferred => {
                        if let Some(observer) = &self.sync_observer {
                            observer.record_file_sync();
                        }
                        let synced = sync_append_file(&file).is_ok();
                        (
                            self.options.durability() == LocalDurabilityRequirement::Preferred && synced,
                            synced,
                        )
                    }
                    LocalFileSyncRequirement::Required => {
                        if let Some(observer) = &self.sync_observer {
                            observer.record_file_sync();
                        }
                        #[cfg(feature = "test-support")]
                        let sync_result = if crate::local::test_support_enabled("writer-append-required-sync") {
                            Err(crate::local::test_fault_error())
                        } else {
                            sync_append_file(&file)
                        };
                        #[cfg(not(feature = "test-support"))]
                        let sync_result = sync_append_file(&file);
                        if let Err(error) = sync_result {
                            let failure_state = if self.bytes_written.get() == 0 {
                                LocalWriteFailureState::NotPublished
                            } else {
                                LocalWriteFailureState::Published
                            };
                            return Err(LocalFileCommitError::new(
                                self.contextualize_error(publication_error(
                                    writer_io_error(&self.path, LocalFileOperation::Commit, error),
                                    failure_state,
                                )),
                                failure_state,
                                None,
                            ));
                        }
                        (
                            self.options.durability() != LocalDurabilityRequirement::NotRequired,
                            true,
                        )
                    }
                };
                self.state = LocalWriterState::Committed;
                Ok(LocalWriteOutcome::new(
                    self.state,
                    false,
                    LocalWritePublicationMethod::DirectAppend,
                    durable,
                    self.bytes_written.get(),
                    self.failure_state,
                )
                .with_file_synced(file_synced))
            }
        }
    }

    /// Aborts staged publication or flushes and ends a direct append session.
    ///
    /// Direct append retains its native handle until this writer is dropped.
    ///
    /// # Returns
    ///
    /// An `Aborted` lifecycle outcome. Staged cleanup proves the destination
    /// unchanged; append with accepted bytes records `Published` because
    /// direct writes cannot be rolled back.
    ///
    /// # Errors
    ///
    /// Returns `LocalFileError` when the writer is terminal, staging cleanup
    /// fails, or append flushing fails. After staged cleanup fails, only
    /// another abort may be attempted; stream operations and commit fail.
    /// Retrying abort remains available so cleanup can complete.
    pub fn abort(&mut self) -> LocalResult<LocalWriteOutcome> {
        if self.state != LocalWriterState::Open {
            return Err(self.contextualize_error(writer_state_error(
                &self.path,
                LocalFileOperation::Abort,
                self.state,
            )));
        }
        let previous_failure_state = self.failure_state;
        #[cfg(feature = "test-support")]
        if crate::local::test_support_enabled_for_path("writer-staged-abort-cleanup", &self.path)
            && matches!(
                self.backend.as_ref(),
                Some(LocalFileWriterBackend::Staged(_) | LocalFileWriterBackend::Rooted(_))
            )
        {
            self.failure_state.get_or_insert(LocalWriteFailureState::NotPublished);
            return Err(self.contextualize_error(writer_io_error(
                &self.path,
                LocalFileOperation::Abort,
                crate::local::test_fault_error(),
            )));
        }
        let backend = self.backend.as_mut().expect("open writer must retain one backend");
        match backend {
            backend @ (LocalFileWriterBackend::Staged(_) | LocalFileWriterBackend::Rooted(_)) => {
                if let Err(error) = backend.abort_staged() {
                    self.failure_state.get_or_insert(LocalWriteFailureState::NotPublished);
                    return Err(self.contextualize_error(atomic_write_error(
                        &self.path,
                        LocalFileOperation::Abort,
                        error,
                    )));
                }
                self.state = LocalWriterState::Aborted;
                Ok(LocalWriteOutcome::new(
                    self.state,
                    false,
                    LocalWritePublicationMethod::AtomicRename,
                    false,
                    self.bytes_written.get(),
                    self.failure_state,
                ))
            }
            LocalFileWriterBackend::Append(file) => {
                #[cfg(feature = "test-support")]
                let flush_result = if crate::local::test_support_enabled("writer-append-abort-flush") {
                    Err(crate::local::test_fault_error())
                } else {
                    Output::flush(file).map_err(crate::transfer::transfer_error_to_io)
                };
                #[cfg(not(feature = "test-support"))]
                let flush_result = Output::flush(file).map_err(crate::transfer::transfer_error_to_io);
                if let Err(error) = flush_result {
                    return Err(self.contextualize_error(writer_io_error(
                        &self.path,
                        LocalFileOperation::Abort,
                        error,
                    )));
                }
                self.state = LocalWriterState::Aborted;
                self.failure_state = previous_failure_state
                    .or_else(|| (self.bytes_written.get() > 0).then_some(LocalWriteFailureState::Published));
                Ok(LocalWriteOutcome::new(
                    self.state,
                    false,
                    LocalWritePublicationMethod::DirectAppend,
                    false,
                    self.bytes_written.get(),
                    self.failure_state,
                ))
            }
        }
    }

    /// Replaces the public identity with its normalized namespace path.
    ///
    /// # Parameters
    ///
    /// - `path`: Normalized namespace-absolute destination path.
    /// - `current_directory`: Namespace-absolute working directory captured
    ///   when the writer was opened, if available.
    ///
    /// # Returns
    ///
    /// The writer with its namespace identity updated.
    pub(crate) fn bind_namespace(mut self, path: PathBuf, current_directory: Option<PathBuf>) -> Self {
        self.path = path;
        self.current_directory = current_directory;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_sync_observer(mut self, observer: Arc<LocalCommitSyncObserver>) -> Self {
        self.sync_observer = Some(observer);
        self
    }

    /// Commits either staged backend through the shared publication contract.
    ///
    /// Consumes `backend` and marks this writer committed on success. On
    /// failure, returns publication certainty and an optional rebuilt writer
    /// retaining the backend only when retry or explicit abort remains safe.
    ///
    /// # Parameters
    ///
    /// - `backend`: Staged backend whose publication is being committed.
    ///
    /// # Returns
    ///
    /// The committed outcome, or an error with publication state and any safe
    /// retry writer.
    ///
    /// # Errors
    ///
    /// Returns a commit error when publication or its required synchronization
    /// fails.
    #[allow(clippy::result_large_err)]
    fn commit_staged_backend(
        &mut self,
        backend: LocalFileWriterBackend,
    ) -> Result<LocalWriteOutcome, LocalFileCommitError> {
        match backend.commit_staged(self.sync_observer.as_deref()) {
            Ok(sync_outcome) => {
                self.state = LocalWriterState::Committed;
                Ok(LocalWriteOutcome::new(
                    self.state,
                    true,
                    LocalWritePublicationMethod::AtomicRename,
                    sync_outcome.durable,
                    self.bytes_written.get(),
                    self.failure_state,
                )
                .with_file_synced(sync_outcome.file_synced))
            }
            Err(commit_error) => {
                let (error, retained) = commit_error.into_parts();
                let state = atomic_destination_state(error.destination_state());
                let retained = retained.map(|backend| self.retain_backend(backend));
                Err(LocalFileCommitError::new(
                    self.contextualize_error(publication_error(
                        atomic_write_error(&self.path, LocalFileOperation::Commit, error),
                        state,
                    )),
                    state,
                    retained,
                ))
            }
        }
    }

    /// Rebuilds a retryable writer without losing stream accounting.
    ///
    /// # Parameters
    ///
    /// - `backend`: Retained staged backend.
    ///
    /// # Returns
    ///
    /// A writer carrying the original path, options, state, and byte count.
    #[inline]
    fn retain_backend(&self, backend: LocalFileWriterBackend) -> Self {
        Self {
            path: self.path.clone(),
            diagnostic_path: self.diagnostic_path.clone(),
            current_directory: self.current_directory.clone(),
            backend: Some(backend),
            options: self.options,
            state: self.state,
            bytes_written: self.bytes_written,
            failure_state: self.failure_state,
            sync_observer: self.sync_observer.clone(),
        }
    }

    /// Records a fatal stream failure without losing known publication state.
    ///
    /// Interrupted and would-block errors leave the writer retryable. Staged
    /// bytes have not reached the destination; append bytes already accepted
    /// remain published even when a later write fails.
    ///
    /// # Type Parameters
    ///
    /// - `T`: Successful value carried by the backend result.
    ///
    /// # Parameters
    ///
    /// - `result`: Backend stream result.
    ///
    /// # Returns
    ///
    /// The original result.
    #[inline]
    fn observe_stream_result<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if let Err(error) = &result
            && !matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock)
        {
            self.failure_state = Some(match &self.backend {
                Some(LocalFileWriterBackend::Append(_)) if self.bytes_written.get() > 0 => {
                    LocalWriteFailureState::Published
                }
                _ => LocalWriteFailureState::NotPublished,
            });
        }
        result
    }

    /// Attaches the creation-time PWD to one structured session error.
    ///
    /// # Parameters
    ///
    /// - `error`: Structured error produced by the writer operation.
    ///
    /// # Returns
    ///
    /// The error augmented with the captured working directory when present.
    fn contextualize_error(&self, error: LocalFileError) -> LocalFileError {
        match &self.current_directory {
            Some(current_directory) => error.with_current_directory(current_directory.clone()),
            None => error,
        }
    }

    /// Performs one state-checked native write and records accepted bytes.
    ///
    /// # Parameters
    ///
    /// - `buffer`: Bytes offered to one native write operation.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted by the backend.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the writer is not writable, the request
    /// exceeds accounting limits, or the backend write fails.
    fn write_once(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.state != LocalWriterState::Open || self.failure_state.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "local file writer is not open",
            ));
        }
        self.bytes_written.check_request(buffer.len())?;
        #[cfg(feature = "test-support")]
        for (fault, kind) in [
            ("local-writer-interrupted", io::ErrorKind::Interrupted),
            ("local-writer-would-block", io::ErrorKind::WouldBlock),
            ("local-writer-write-failed", io::ErrorKind::Other),
        ] {
            if crate::local::take_test_support(fault) {
                return self.observe_stream_result(Err(io::Error::from(kind)));
            }
        }
        let result = match self.backend.as_mut() {
            Some(LocalFileWriterBackend::Staged(writer)) => Output::write(writer, buffer),
            Some(LocalFileWriterBackend::Rooted(writer)) => Output::write(writer, buffer),
            Some(LocalFileWriterBackend::Append(file)) => Output::write(file, buffer),
            None => unreachable!("open writer must retain one backend"),
        };
        let result = self.observe_stream_result(result.map_err(crate::transfer::transfer_error_to_io));
        let written = self.bytes_written.record_result(result)?;
        Ok(written)
    }
}

impl LocalFileWriter {
    /// Writes vectored bytes to staging or directly appends to the destination.
    ///
    /// Uses the same lifecycle and error contract as
    /// [`Output::write`], while preserving the native short-write
    /// result of one vectored operation.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Ordered byte slices offered to one vectored write.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted, which may be less than the total length.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the writer is terminal, a fatal stream
    /// failure was recorded, or the backend rejects the write.
    pub fn write_vectored(&mut self, buffers: &[IoSlice<'_>]) -> io::Result<usize> {
        if self.state != LocalWriterState::Open || self.failure_state.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "local file writer is not open",
            ));
        }
        if let [buffer] = buffers {
            let slices = [&buffer[..]];
            return qubit_io::Output::write_vectored(self, &slices).map_err(crate::transfer::transfer_error_to_io);
        }
        let slices = crate::vectored::byte_slices(buffers)?;
        Output::write_vectored(self, &slices).map_err(crate::transfer::transfer_error_to_io)
    }
}

impl Output for LocalFileWriter {
    /// Byte type accepted by the native writer.
    type Item = u8;

    /// Writes from ordered byte slices with one backend vectored operation.
    ///
    /// # Parameters
    ///
    /// - `buffers`: Ordered byte slices offered to one backend operation.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted, which may be less than the total length.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the writer is terminal, accounting rejects
    /// the request, or the backend write fails.
    fn write_vectored(&mut self, buffers: &[&[u8]]) -> TransferResult<usize> {
        if self.state != LocalWriterState::Open || self.failure_state.is_some() {
            return Err(crate::transfer::io_exact_error_to_transfer(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "local file writer is not open",
            )));
        }
        self.bytes_written
            .check_vectored_request(buffers.iter().copied())
            .map_err(crate::transfer::io_exact_error_to_transfer)?;
        let result = match self.backend.as_mut() {
            Some(LocalFileWriterBackend::Staged(writer)) => Output::write_vectored(writer, buffers),
            Some(LocalFileWriterBackend::Rooted(writer)) => Output::write_vectored(writer, buffers),
            Some(LocalFileWriterBackend::Append(file)) => Output::write_vectored(file, buffers),
            None => unreachable!("open writer must retain one backend"),
        };
        let result = self.observe_stream_result(result.map_err(crate::transfer::transfer_error_to_io));
        let written = self
            .bytes_written
            .record_result(result)
            .map_err(crate::transfer::io_exact_error_to_transfer)?;
        Ok(written)
    }

    /// Writes one indexed input range after the trait's caller-side validation.
    ///
    /// # Safety
    ///
    /// `index..index + count` must be a valid range within `input`, and the
    /// addition must not overflow.
    ///
    /// # Parameters
    ///
    /// - `input`: Source byte storage.
    /// - `index`: Start of the requested range.
    /// - `count`: Number of bytes in the requested range.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted, which may be less than `count`.
    ///
    /// # Errors
    ///
    /// Returns the backend I/O error or an accounting error.
    unsafe fn write_unchecked(&mut self, input: &[u8], index: usize, count: usize) -> TransferResult<usize> {
        self.write_once(&input[index..index + count])
            .map_err(crate::transfer::io_exact_error_to_transfer)
    }

    /// Flushes userspace buffers without publishing staged content.
    ///
    /// Returns `BrokenPipe` after termination or a fatal stream failure, and
    /// otherwise propagates the backend flush result. This is not a durability
    /// synchronization operation.
    ///
    /// # Returns
    ///
    /// `Ok(())` when backend buffers were flushed.
    ///
    /// # Errors
    ///
    /// Returns `BrokenPipe` when the writer is not open or the backend flush
    /// error when flushing fails.
    fn flush(&mut self) -> TransferResult<()> {
        if self.state != LocalWriterState::Open || self.failure_state.is_some() {
            return Err(crate::transfer::io_exact_error_to_transfer(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "local file writer is not open",
            )));
        }
        let result = match self.backend.as_mut() {
            Some(LocalFileWriterBackend::Staged(writer)) => Output::flush(writer),
            Some(LocalFileWriterBackend::Rooted(writer)) => Output::flush(writer),
            Some(LocalFileWriterBackend::Append(file)) => Output::flush(file),
            None => unreachable!("open writer must retain one backend"),
        };
        self.observe_stream_result(result.map_err(crate::transfer::transfer_error_to_io))
            .map_err(crate::transfer::io_exact_error_to_transfer)
    }
}

// SAFETY: Each write checks writer state and accounting before I/O, then
// delegates one write to a regular file backend. Failed std writes accept no
// bytes; a failed flush also carries zero progress for that flush operation.
unsafe impl ExactWriteProgress for LocalFileWriter {}

/// Maps the existing atomic destination state to the unified writer state.
///
/// # Parameters
///
/// - `state`: Atomic writer destination state.
///
/// # Returns
///
/// Unified publication state.
fn atomic_destination_state(state: LocalAtomicDestinationState) -> LocalWriteFailureState {
    match state {
        LocalAtomicDestinationState::Unchanged | LocalAtomicDestinationState::Missing => {
            LocalWriteFailureState::NotPublished
        }
        LocalAtomicDestinationState::Replaced => LocalWriteFailureState::Published,
        LocalAtomicDestinationState::Indeterminate => LocalWriteFailureState::Indeterminate,
    }
}

/// Converts the existing atomic writer error into the unified error domain.
///
/// # Parameters
///
/// - `path`: Bound destination path.
/// - `operation`: Commit or abort operation being performed.
/// - `error`: Existing structured atomic-write error.
///
/// # Returns
///
/// Unified local filesystem error retaining the atomic error as its source.
#[inline]
fn atomic_write_error(path: &Path, operation: LocalFileOperation, error: LocalAtomicWriteError) -> LocalFileError {
    let kind = error.kind();
    writer_io_error(path, operation, io::Error::new(kind, error))
}

/// Adds writer operation context to a native I/O failure.
///
/// # Parameters
///
/// - `path`: Bound destination path.
/// - `operation`: Commit or abort operation being performed.
/// - `error`: Native I/O failure.
///
/// # Returns
///
/// Structured writer error.
#[inline]
fn writer_io_error(path: &Path, operation: LocalFileOperation, error: io::Error) -> LocalFileError {
    LocalFileError::from_io(operation, Some(path.to_path_buf()), None, error)
}

/// Builds a structured error for a forbidden writer state transition.
///
/// # Parameters
///
/// - `path`: Bound destination path.
/// - `operation`: Requested terminal operation.
/// - `state`: Current non-open state.
///
/// # Returns
///
/// An invalid-state error retaining the operation and path.
#[inline]
fn writer_state_error(path: &Path, operation: LocalFileOperation, state: LocalWriterState) -> LocalFileError {
    LocalFileError::from_io(
        operation,
        Some(path.to_path_buf()),
        None,
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("local file writer cannot transition from {state:?}"),
        ),
    )
    .with_kind(LocalFileErrorKind::InvalidState)
}

/// Adds partial-publication classification to a terminal writer failure.
///
/// # Parameters
///
/// - `error`: Original structured I/O error.
/// - `state`: Publication state established by the failed operation.
///
/// # Returns
///
/// Error classified consistently with the observable publication state.
fn publication_error(error: LocalFileError, state: LocalWriteFailureState) -> LocalFileError {
    match state {
        LocalWriteFailureState::NotPublished => error,
        LocalWriteFailureState::Published => error.with_kind(LocalFileErrorKind::PublicationIncomplete),
        LocalWriteFailureState::Indeterminate => error.with_kind(LocalFileErrorKind::Indeterminate),
    }
}

/// Synchronizes an append file's contents and metadata to stable storage.
///
/// # Parameters
///
/// - `file`: Append handle whose current contents must be synchronized.
///
/// # Errors
///
/// Returns the native synchronization error, or the configured test fault.
fn sync_append_file(file: &std::fs::File) -> io::Result<()> {
    #[cfg(feature = "test-support")]
    if crate::local::test_support_enabled("writer-append-file-sync") {
        return Err(crate::local::test_fault_error());
    }
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use qubit_io::Output;

    use crate::LocalFileSystem;
    use crate::writer::internal::WriterByteCount;

    #[test]
    fn test_local_file_writer_count_crosses_u32_on_commit() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let filesystem = LocalFileSystem::host().expect("host filesystem");
        let target = directory.path().join("target");
        let mut writer = filesystem.open_writer(&target).expect("open writer");
        writer.bytes_written = WriterByteCount::with_initial_value(u64::from(u32::MAX) - 1);
        assert_eq!(3, Output::write(&mut writer, b"abc").expect("write accepted bytes"));
        let outcome = writer.commit().expect("commit writer");
        assert_eq!(u64::from(u32::MAX) + 2, outcome.bytes_written());
    }

    #[test]
    fn test_local_file_writer_count_crosses_u32_on_abort() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let filesystem = LocalFileSystem::host().expect("host filesystem");
        let target = directory.path().join("target");
        let mut writer = filesystem.open_writer(&target).expect("open writer");
        writer.bytes_written = WriterByteCount::with_initial_value(u64::from(u32::MAX) - 1);
        assert_eq!(3, Output::write(&mut writer, b"abc").expect("write accepted bytes"));
        let outcome = writer.abort().expect("abort writer");
        assert_eq!(u64::from(u32::MAX) + 2, outcome.bytes_written());
    }
}
