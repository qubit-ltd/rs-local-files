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
static ASYNC_NATIVE_STAGE_OBSERVATION_FAULT: qubit_atomic::atomic::primitive::AtomicBool =
    qubit_atomic::atomic::primitive::AtomicBool::const_new(false);
use std::sync::MutexGuard;

use qubit_io::Output;
use qubit_operation::EffectFact;
use qubit_operation::OperationOptions;
use qubit_operation::OperationOutcome;

use super::super::LocalDurabilityState;
use super::super::LocalFactObserver;
use super::super::LocalOperation;
use super::super::LocalOperationOptions;
use super::super::LocalPublicationState;
use super::super::LocalSubmitError;
use super::super::internal::permits::Permit;
#[cfg(feature = "digest")]
use super::super::publish::LocalConditionalWriterCommandError;
#[cfg(feature = "digest")]
use super::super::publish::LocalConditionalWriterCommitRequest;
#[cfg(feature = "digest")]
use super::super::publish::LocalConditionalWriterOperation;
use super::super::publish::LocalManagedAbortCleanup;
use super::super::publish::LocalManagedAbortResource;
use super::super::publish::LocalStagedTreeDiskReservation;
use super::super::publish::LocalStagedTreeFile;
use super::super::publish::LocalStagedTreePublishError;
use super::super::publish::LocalStagedTreePublishRequest;
use super::super::publish::LocalStagedTreeRecovery;
use super::super::publish::LocalStagedTreeReservedError;
use super::super::publish::LocalTempLifecycleCommand;
use super::super::publish::LocalTempLifecycleError;
use super::super::publish::LocalTempLifecycleOperation;
use super::super::publish::LocalTempLifecycleRequest;
use super::super::publish::LocalWriterCommandError;
use super::super::publish::LocalWriterCommitRequest;
use super::super::publish::release_owned_byte_budget::ReleaseOwnedByteBudget;
use super::AsyncLocalFileSystem;
use super::OwnedSubmission;
use crate::LocalFileError;
use crate::LocalWriteOutcome;
#[cfg(feature = "digest")]
use crate::operation::publish::abort_conditional_writer;
#[cfg(feature = "digest")]
use crate::operation::publish::abort_managed_conditional_after_error;
#[cfg(feature = "digest")]
use crate::operation::publish::abort_managed_conditional_after_stop;
use crate::operation::publish::abort_managed_file_writer;
use crate::operation::publish::abort_managed_writer_after_error;
use crate::operation::publish::abort_managed_writer_after_stop;
use crate::operation::publish::map_temp_command_error;
use crate::operation::publish::record_append_writer_bytes;
use crate::operation::publish::record_local_effect;
use crate::operation::publish::record_stage_write;
use crate::operation::publish::record_temp_failure;
use crate::operation::publish::record_writer_effect;
use crate::operation::publish::record_writer_parent_creation;
use crate::operation::publish::stop_report;
use crate::operation::publish::transition_temp_native;
use crate::operation::publish::update_writer_effect_observer;

#[path = "write_all_retrying_interrupted.rs"]
mod write_all_retrying_interrupted;
use write_all_retrying_interrupted::WriteRetryError;
use write_all_retrying_interrupted::write_all_retrying_interrupted;

/// Locks publication state while recovering its value after a prior panic.
///
/// Poisoning records that a thread unwound while holding the mutex, but these
/// slots only protect ownership transfer bookkeeping; retaining the contained
/// state allows the operation's cleanup path to settle the native resource.
///
/// # Type Parameters
///
/// * `T` is the publication state protected by the mutex.
///
/// # Parameters
///
/// * `mutex` protects the ownership-transfer state being recovered.
fn lock_publication_state<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Shrinks the peak staged-publish reservation to the handles still retained
/// by its recovery owner after transient worker handles have been released.
///
/// # Parameters
///
/// * `quota` is the staged publish reservation to shrink.
/// * `retained_handles` is the number of handles that remain with recovery.
fn shrink_staged_handle_quota(quota: &Mutex<Permit>, retained_handles: usize) {
    let mut permit = quota.lock().unwrap_or_else(|error| error.into_inner());
    let release = permit.amount().saturating_sub(retained_handles);
    permit.shrink(release);
}

/// Computes the peak owned-memory reservation for one staged-tree request.
///
/// # Parameters
///
/// * `request` — staged-tree request whose retained allocations are measured.
/// * `parent_path` — resolved parent path retained during submission.
fn staged_tree_owned_bytes(request: &LocalStagedTreePublishRequest, parent_path: &std::path::PathBuf) -> Option<usize> {
    let mut owned_bytes = request
        .files
        .capacity()
        .checked_mul(std::mem::size_of::<LocalStagedTreeFile>())
        .and_then(|bytes| bytes.checked_add(parent_path.capacity()))
        .and_then(|bytes| bytes.checked_add(request.parent.capacity()))
        .and_then(|bytes| bytes.checked_add(request.name.capacity()))
        .and_then(|bytes| bytes.checked_add(request.stage_options.owned_path_bytes()?));
    for file in &request.files {
        owned_bytes = owned_bytes
            .and_then(|bytes| bytes.checked_add(file.bytes.capacity()))
            .and_then(|bytes| bytes.checked_add(file.path.capacity()));
    }
    let generated_manifest_bytes = request
        .files
        .len()
        .checked_mul(std::mem::size_of::<crate::directory::LocalTreeEntry>())
        .and_then(|bytes| {
            request.files.iter().try_fold(bytes, |total, file| {
                total.checked_add(file.path.capacity().checked_mul(2)?)
            })
        });
    owned_bytes = owned_bytes.and_then(|bytes| bytes.checked_add(generated_manifest_bytes?));
    if let Some(exact_entries) = request
        .publish_options
        .validation()
        .and_then(crate::directory::LocalTreeValidationOptions::exact_entries)
    {
        let exact_capacity = request
            .publish_options
            .validation()
            .and_then(crate::directory::LocalTreeValidationOptions::exact_entries_capacity)
            .unwrap_or_default();
        let exact_bytes = exact_capacity
            .checked_mul(std::mem::size_of::<crate::directory::LocalTreeEntry>())
            .and_then(|bytes| {
                exact_entries
                    .iter()
                    .try_fold(bytes, |total, entry| total.checked_add(entry.relative_path_capacity()))
            });
        owned_bytes = owned_bytes.and_then(|bytes| bytes.checked_add(exact_bytes?));
    }
    owned_bytes
}

/// Maps writer failure certainty to publication and durability facts.
///
/// # Parameters
///
/// * `state` is the writer failure certainty to map.
fn writer_failure_facts(state: crate::LocalWriteFailureState) -> (LocalPublicationState, LocalDurabilityState) {
    match state {
        crate::LocalWriteFailureState::NotPublished => {
            (LocalPublicationState::NotPublished, LocalDurabilityState::Unknown)
        }
        crate::LocalWriteFailureState::Published => (LocalPublicationState::Published, LocalDurabilityState::Failed),
        crate::LocalWriteFailureState::Indeterminate => (LocalPublicationState::Unknown, LocalDurabilityState::Unknown),
    }
}

impl AsyncLocalFileSystem {
    /// Sets the default symlink policy on this facade's owned filesystem value.
    ///
    /// This changes only the filesystem value retained by this facade; it does
    /// not modify the manager or any other facade. Conditional publication
    /// requires [`crate::policy::LocalSymlinkPolicy::Reject`] because it
    /// validates the destination without following symbolic links.
    ///
    /// # Parameters
    ///
    /// * `policy` - Symlink traversal policy stored on the returned facade.
    pub fn with_symlink_policy(mut self, policy: crate::policy::LocalSymlinkPolicy) -> crate::LocalResult<Self> {
        self.filesystem.set_symlink_policy(policy)?;
        Ok(self)
    }

    /// Commits owned bytes through the local writer on a bounded I/O worker.
    ///
    /// The operation checks cancellation immediately before opening and
    /// writing. Submit it through an [`qubit_operation::OperationManager`];
    /// this returns a [`crate::operation::LocalOperation`]. Once the native
    /// commit begins, the worker waits for it to finish. The returned
    /// operation's `wait_outcome()` may still report `Stopped`. To determine
    /// publication, successfully call `wait_settlement()` on that same
    /// operation, then read the observer's snapshot and inspect its
    /// `publication` and `effect_record_error`; a stopped outcome or
    /// effect-registration failure can coexist with a published destination.
    ///
    /// # Parameters
    ///
    /// * `manager` - Operation manager that owns the submission.
    /// * `operation` - Cancellation and deadline policy for this commit.
    /// * `request` - Owned destination, write options, and bytes to publish.
    /// * `limits` - Per-operation memory, I/O, and resource limits.
    pub fn submit_writer_commit(
        &self,
        manager: &qubit_operation::OperationManager,
        operation: OperationOptions,
        request: LocalWriterCommitRequest,
        limits: LocalOperationOptions,
    ) -> Result<
        (
            LocalOperation<LocalWriteOutcome, LocalWriterCommandError>,
            LocalFactObserver,
        ),
        LocalSubmitError<LocalWriterCommitRequest>,
    > {
        let relative = request.path.is_relative();
        let destination = match (&self.host_base, relative) {
            (Some(base), true) => base.join(&request.path),
            _ => request.path.clone(),
        };
        let filesystem = self.filesystem.clone();
        #[cfg(feature = "test-support")]
        let test_gate_authority = Arc::as_ptr(&filesystem.core) as usize;
        let executor = self.executor.clone();
        let owned_capacity = request.bytes.capacity();
        self.submit_owned_with_bytes(
            manager,
            operation,
            request,
            OwnedSubmission {
                path_is_relative: relative,

                required_handles: 1,

                limits,

                initial_owned_bytes: owned_capacity,
            },
            move |request, scope, observer, budget, _maximum| {
                let _release_budget = ReleaseOwnedByteBudget(Arc::clone(&budget));
                if let Some(stop) = stop_report(scope) {
                    return OperationOutcome::Stopped(stop);
                }
                let reservation = match scope.reserve_resource() {
                    Ok(reservation) => reservation,
                    Err(qubit_operation::ResourceCapacityError::Stopped) => {
                        return OperationOutcome::Stopped(
                            stop_report(scope).expect("scope stopped before writer reservation"),
                        );
                    }
                    Err(error) => {
                        return OperationOutcome::Failed(LocalWriterCommandError::ResourceCapacity(error));
                    }
                };
                let Some(cleanup_permit) = executor.reserve_cleanup() else {
                    return OperationOutcome::Failed(LocalWriterCommandError::Open(LocalFileError::new(
                        crate::LocalFileErrorKind::ResourceLimit,
                        crate::LocalFileOperation::OpenWriter,
                    )));
                };
                let resource = LocalManagedAbortResource::new(cleanup_permit, abort_managed_file_writer);
                let writer_resource = match reservation.commit_with(
                    resource,
                    LocalManagedAbortCleanup::<crate::LocalFileWriter>::new(executor.cleanup_executor()),
                ) {
                    Ok(resource) => resource,
                    Err(error) => {
                        let (reason, _resource, _cleanup, _reservation) = error.into_parts();
                        return match reason {
                            qubit_operation::ResourceManageErrorKind::Stopped => {
                                OperationOutcome::Stopped(stop_report(scope).expect("scope stopped before writer open"))
                            }
                            reason => OperationOutcome::Failed(LocalWriterCommandError::ResourceCommit(reason)),
                        };
                    }
                };
                let resource_id = writer_resource.id();
                *lock_publication_state(&writer_resource.id) = Some(resource_id);
                let writer = match filesystem.open_writer_with_options(&destination, &request.options) {
                    Ok(writer) => writer,
                    Err(error) => {
                        let created_parent = matches!(
                            error.effect_state(),
                            Some(
                                crate::error::LocalFileEffectState::PartiallyApplied
                                    | crate::error::LocalFileEffectState::Applied
                            )
                        );
                        if created_parent {
                            record_writer_parent_creation(scope, &observer);
                        }
                        return OperationOutcome::Failed(LocalWriterCommandError::Open(error));
                    }
                };
                let created_parent = writer.created_parent();
                if created_parent {
                    record_writer_parent_creation(scope, &observer);
                }
                let parent_effect_recorded = created_parent;
                *lock_publication_state(&writer_resource.native) = Some(writer);
                let submitted_bytes = request.bytes.len() as u64;
                let append_mode = request.options.mode() == crate::LocalWriteMode::Append;
                let mut append_effect_recorded = false;
                let mut offset = 0;
                let write_result = write_all_retrying_interrupted(
                    &request.bytes,
                    |remaining| {
                        let mut native = lock_publication_state(&writer_resource.native);
                        Output::write(native.as_mut().expect("managed writer is available"), remaining)
                            .map_err(crate::transfer::transfer_error_to_io)
                    },
                    || stop_report(scope).is_some(),
                    |written| {
                        offset += written;
                        if append_mode {
                            record_append_writer_bytes(scope, &observer, written as u64, &mut append_effect_recorded);
                        }
                    },
                );
                match write_result {
                    Ok(()) => {}
                    Err(WriteRetryError::Stopped) => {
                        let stop = stop_report(scope).expect("write stopped after cooperative checkpoint");
                        return abort_managed_writer_after_stop(
                            &writer_resource,
                            stop,
                            offset as u64,
                            scope,
                            &observer,
                            append_effect_recorded || parent_effect_recorded,
                        );
                    }
                    Err(WriteRetryError::Io(error)) => {
                        let error = LocalFileError::from_io(
                            crate::LocalFileOperation::Commit,
                            Some(destination.clone()),
                            None,
                            error,
                        );
                        return OperationOutcome::Failed(abort_managed_writer_after_error(
                            &writer_resource,
                            error,
                            offset as u64,
                            scope,
                            &observer,
                            append_effect_recorded || parent_effect_recorded,
                        ));
                    }
                }
                let flush_result = loop {
                    let mut native = lock_publication_state(&writer_resource.native);
                    match Output::flush(native.as_mut().expect("managed writer is available")) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                            if let Some(stop) = stop_report(scope) {
                                return abort_managed_writer_after_stop(
                                    &writer_resource,
                                    stop,
                                    offset as u64,
                                    scope,
                                    &observer,
                                    append_effect_recorded || parent_effect_recorded,
                                );
                            }
                        }
                        result => break result,
                    }
                };
                if let Err(source) = flush_result {
                    let error = LocalFileError::from_io(
                        crate::LocalFileOperation::Commit,
                        Some(destination.clone()),
                        None,
                        crate::transfer::transfer_error_to_io(source),
                    );
                    return OperationOutcome::Failed(abort_managed_writer_after_error(
                        &writer_resource,
                        error,
                        submitted_bytes,
                        scope,
                        &observer,
                        append_effect_recorded || parent_effect_recorded,
                    ));
                }
                #[cfg(feature = "test-support")]
                if append_effect_recorded
                    && crate::local::test_support_enabled_for_path("lf7-append-panic-after-write", &destination)
                {
                    let _ = crate::local::test_fault_error();
                    panic!("injected panic after direct append");
                }
                // Cancellation is honored up to this gate. There is no stop
                // check after entering commit: the native publication result is
                // authoritative.
                #[cfg(feature = "test-support")]
                crate::test_support::hit_test_gate_for_authority_path(
                    "lf7-writer-before-publish",
                    test_gate_authority,
                    &destination,
                );
                #[cfg(feature = "test-support")]
                crate::test_support::hit_test_gate_for_authority("lf7-writer-before-publish", test_gate_authority);
                if let Some(stop) = stop_report(scope) {
                    return abort_managed_writer_after_stop(
                        &writer_resource,
                        stop,
                        submitted_bytes,
                        scope,
                        &observer,
                        append_effect_recorded || parent_effect_recorded,
                    );
                }
                let writer = lock_publication_state(&writer_resource.native)
                    .take()
                    .expect("managed writer is available at publication");
                match writer.commit() {
                    Ok(outcome) => {
                        let durability = if outcome.durable() {
                            LocalDurabilityState::Durable
                        } else {
                            LocalDurabilityState::Unknown
                        };
                        if parent_effect_recorded && !append_mode {
                            record_writer_effect(
                                scope,
                                &observer,
                                outcome.bytes_written(),
                                LocalPublicationState::Published,
                                durability,
                            );
                        } else if append_effect_recorded || parent_effect_recorded {
                            update_writer_effect_observer(
                                &observer,
                                0,
                                if append_mode { 0 } else { outcome.bytes_written() },
                                LocalPublicationState::Published,
                                durability,
                            );
                        } else {
                            record_writer_effect(
                                scope,
                                &observer,
                                outcome.bytes_written(),
                                LocalPublicationState::Published,
                                durability,
                            );
                        }
                        OperationOutcome::Succeeded(outcome)
                    }
                    Err(error) => {
                        let (publication, writer_durability) = writer_failure_facts(error.state());
                        if append_effect_recorded && append_mode {
                            let durability = match error.state() {
                                crate::LocalWriteFailureState::Published => LocalDurabilityState::Failed,
                                crate::LocalWriteFailureState::NotPublished
                                | crate::LocalWriteFailureState::Indeterminate => LocalDurabilityState::Unknown,
                            };
                            update_writer_effect_observer(
                                &observer,
                                0,
                                0,
                                LocalPublicationState::Published,
                                durability,
                            );
                        } else if parent_effect_recorded && publication == LocalPublicationState::Published {
                            record_local_effect(
                                scope,
                                &observer,
                                1,
                                if append_mode { 0 } else { submitted_bytes },
                                publication,
                                writer_durability,
                            );
                        } else if parent_effect_recorded && publication == LocalPublicationState::Unknown {
                            record_writer_effect(scope, &observer, 0, publication, writer_durability);
                        } else if parent_effect_recorded {
                            update_writer_effect_observer(&observer, 0, 0, publication, writer_durability);
                        } else if publication != LocalPublicationState::NotPublished {
                            record_writer_effect(scope, &observer, 0, publication, writer_durability);
                        }
                        OperationOutcome::Failed(LocalWriterCommandError::Commit(error))
                    }
                }
            },
        )
    }
}

impl AsyncLocalFileSystem {
    /// Creates files beneath a private stage, verifies the generated manifest
    /// against the observed paths and entry kinds, then publishes it. A
    /// configured exact manifest must describe the same entries or the
    /// operation fails with `InvalidOptions`; a mismatch between either
    /// manifest and the observed tree fails with `RequirementNotMet`. With
    /// default synchronous validation options, publication checks the stage
    /// root without a recursive tree walk. Async publication always validates
    /// its generated exact manifest, including when that manifest is empty.
    /// `limits.max_disk_bytes` applies to this operation: it must be nonzero,
    /// no greater than the executor's disk limit, and large enough for the
    /// complete staged tree (at least one byte for an empty tree). An invalid
    /// limit or insufficient shared disk capacity rejects submission and
    /// returns the original request.
    /// Its handle reservation covers the
    /// parent and stage roots,
    /// one transient tree-validation handle, retained entry handles needed by
    /// access mutation, and the additional Windows root handle. Validation's
    /// transient check handle is included in the peak reservation even though
    /// it is released before access mutation begins.
    ///
    /// # Parameters
    ///
    /// * `manager` - Operation manager that owns the staged publication.
    /// * `operation` - Cancellation and deadline policy for this publication.
    /// * `request` - Parent, stage policy, file contents, and publish policy.
    /// * `limits` - Per-operation memory, disk, I/O, and resource limits.
    pub fn submit_staged_tree_publish(
        &self,
        manager: &qubit_operation::OperationManager,
        operation: OperationOptions,
        request: LocalStagedTreePublishRequest,
        limits: LocalOperationOptions,
    ) -> Result<
        (
            LocalOperation<crate::outcome::LocalTreePublishOutcome, LocalStagedTreePublishError>,
            LocalFactObserver,
        ),
        LocalSubmitError<LocalStagedTreePublishRequest>,
    > {
        let relative = request.parent.is_relative();
        let parent_path = match (&self.host_base, relative) {
            (Some(base), true) => base.join(&request.parent),
            _ => request.parent.clone(),
        };
        let owned_bytes = staged_tree_owned_bytes(&request, &parent_path);
        let Some(owned_bytes) = owned_bytes else {
            return Err(LocalSubmitError::new(
                request,
                super::super::LocalSubmitRejection::CapacityExceeded,
            ));
        };
        let disk_bytes = request.files.iter().fold(0u64, |sum, file| {
            sum.saturating_add(u64::try_from(file.bytes.len()).unwrap_or(u64::MAX))
        });
        let disk_bytes = disk_bytes.max(1);
        let needs_entry_handles = request.publish_options.owner_access_policy().is_some()
            || request.publish_options.access() != crate::policy::LocalTreeFinalAccess::Preserve;
        let extra_handles = if needs_entry_handles {
            request.files.len().saturating_add(usize::from(cfg!(windows)))
        } else {
            0
        };
        // The peak includes the parent and stage roots plus one transient
        // validation handle; access mutation may instead retain every staged
        // entry and the additional Windows root handle.
        // Private creation uses a root and parent authority plus transient
        // clone/create/verification handles; five is its minimum peak.
        let required_handles = 2_usize.saturating_add(extra_handles).max(5);
        let handle_limit = limits
            .max_open_handles
            .unwrap_or(self.executor.inner.config.max_open_handles);
        if handle_limit == 0
            || handle_limit > self.executor.inner.config.max_open_handles
            || required_handles > handle_limit
        {
            return Err(LocalSubmitError::new(
                request,
                super::super::LocalSubmitRejection::CapacityExceeded,
            ));
        }
        let Some(handle_quota) = self.executor.reserve_handles(required_handles) else {
            return Err(LocalSubmitError::new(
                request,
                super::super::LocalSubmitRejection::CapacityExceeded,
            ));
        };
        let handle_quota = Arc::new(Mutex::new(handle_quota));
        let disk_limit = limits
            .max_disk_bytes
            .unwrap_or(self.executor.inner.config.max_disk_bytes);
        if disk_limit == 0 || disk_limit > self.executor.inner.config.max_disk_bytes || disk_bytes > disk_limit {
            return Err(LocalSubmitError::new(
                request,
                super::super::LocalSubmitRejection::CapacityExceeded,
            ));
        }
        let Some(disk) = self.executor.reserve_disk(disk_bytes) else {
            return Err(LocalSubmitError::new(
                request,
                super::super::LocalSubmitRejection::CapacityExceeded,
            ));
        };
        let reservation = LocalStagedTreeDiskReservation(Arc::new(disk));
        let filesystem = self.filesystem.clone();
        let executor = self.executor.clone();
        #[cfg(feature = "test-support")]
        let authority_identity = Arc::as_ptr(&filesystem.core) as usize;
        self.submit_owned_with_bytes(
            manager,
            operation,
            request,
            OwnedSubmission {
                path_is_relative: relative,

                // The staged tree's complete reservation is acquired above
                // and shared with its native recovery owner when necessary.
                required_handles: 0,

                limits,

                initial_owned_bytes: owned_bytes,
            },
            move |request, scope, observer, budget, _maximum| {
                let _release_budget = ReleaseOwnedByteBudget(Arc::clone(&budget));
                if let Some(stop) = stop_report(scope) {
                    return OperationOutcome::Stopped(stop);
                }
                // Async publication requires direct children. Validate all
                // paths before opening the destination parent or creating a
                // stage.
                let invalid_path = request.files.iter().find(|file| {
                    crate::LocalRelativePath::new(file.path.as_path()).is_err() || file.path.components().count() != 1
                });
                if let Some(file) = invalid_path {
                    shrink_staged_handle_quota(&handle_quota, 0);
                    drop(reservation);
                    let cause = LocalFileError::new(
                        crate::error::LocalFileErrorKind::InvalidPath,
                        crate::LocalFileOperation::ValidateName,
                    )
                    .with_path(file.path.clone());
                    let error = crate::directory::LocalTreeCreateError::new(
                        cause,
                        None,
                        Vec::new(),
                        crate::LocalTreeMutationState::NotStarted,
                    );
                    let empty = executor
                        .reserve_disk(0)
                        .expect("zero-byte disk reservation is available");
                    let zero = LocalStagedTreeDiskReservation(Arc::new(empty));
                    return OperationOutcome::Failed(LocalStagedTreePublishError::Create(
                        LocalStagedTreeReservedError::new(error, zero),
                    ));
                }
                #[cfg(feature = "test-support")]
                crate::test_support::hit_test_gate_for_authority(
                    "lf10-staged-publish-after-admission",
                    authority_identity,
                );
                let parent = match filesystem
                    .open_directory_with_options(&parent_path, &crate::options::LocalDirectoryOpenOptions::new())
                {
                    Ok(parent) => parent,
                    Err(error) => {
                        return OperationOutcome::Failed(LocalStagedTreePublishError::Parent(error));
                    }
                };
                let mut request = request;
                let stage_options = std::mem::take(&mut request.stage_options)
                    .with_privacy(crate::policy::LocalPrivacyRequirement::Required);
                let mut stage = match parent.create_staged_directory(&stage_options) {
                    Ok(stage) => stage,
                    Err(mut error) => {
                        let no_recovery_owner = error.mutation_state() == crate::LocalTreeMutationState::NotStarted
                            && error.stage_name().is_none()
                            && error.retained_resources().is_empty()
                            && error.cause().temp_recovery().is_none();
                        let retained_owners = error.retain_handle_quota(handle_quota.clone());
                        shrink_staged_handle_quota(&handle_quota, retained_owners);
                        if no_recovery_owner {
                            drop(reservation);
                            let empty = executor
                                .reserve_disk(0)
                                .expect("zero-byte disk reservation is available");
                            let zero = LocalStagedTreeDiskReservation(Arc::new(empty));
                            return OperationOutcome::Failed(LocalStagedTreePublishError::Create(
                                LocalStagedTreeReservedError::new(error, zero),
                            ));
                        }
                        return OperationOutcome::Failed(LocalStagedTreePublishError::Create(
                            LocalStagedTreeReservedError::new(error, reservation.clone()),
                        ));
                    }
                };
                stage.retain_handle_quota(handle_quota.clone());
                let mut expected = Vec::with_capacity(request.files.len());
                for file in &request.files {
                    if let Some(stop) = stop_report(scope) {
                        return match stage.cleanup() {
                            Ok(()) => OperationOutcome::Stopped(stop),
                            Err(error) => OperationOutcome::Failed(LocalStagedTreePublishError::Cleanup({
                                shrink_staged_handle_quota(&handle_quota, 2);
                                LocalStagedTreeReservedError::new(error, reservation.clone())
                            })),
                        };
                    }
                    let entry =
                        match crate::directory::LocalTreeEntry::new(file.path.clone(), crate::LocalFileKind::File) {
                            Ok(entry) => entry,
                            Err(mut cause) => {
                                let retained =
                                    2_usize.saturating_add(cause.retain_recovery_handle_quota(handle_quota.clone()));
                                shrink_staged_handle_quota(&handle_quota, retained);
                                return OperationOutcome::Failed(LocalStagedTreePublishError::Write {
                                    cause,
                                    stage: LocalStagedTreeRecovery::new(stage, reservation.clone()),
                                });
                            }
                        };
                    let mut input = file.bytes.as_slice();
                    #[cfg(test)]
                    let _native_observation_fault = if request.name == "native-observation-failure"
                        && ASYNC_NATIVE_STAGE_OBSERVATION_FAULT.seq_cst().fetch_clear()
                    {
                        Some(crate::tests::native_io_fault_tests::NativeIoFaultGuard::fail_on(
                            crate::tests::native_io_fault_tests::NativeIoPoint::Observation,
                            2,
                        ))
                    } else {
                        None
                    };
                    let write_result = stage.write_file_new(&file.path, &mut input, file.bytes.len() as u64);
                    #[cfg(test)]
                    drop(_native_observation_fault);
                    if let Err(mut cause) = write_result {
                        let retained = 2_usize.saturating_add(cause.retain_recovery_handle_quota(handle_quota.clone()));
                        shrink_staged_handle_quota(&handle_quota, retained);
                        if matches!(
                            cause.effect_state(),
                            Some(
                                crate::error::LocalFileEffectState::PartiallyApplied
                                    | crate::error::LocalFileEffectState::Applied
                            )
                        ) {
                            let bytes = if cause.effect_state() == Some(crate::error::LocalFileEffectState::Applied) {
                                file.bytes.len() as u64
                            } else {
                                0
                            };
                            record_stage_write(scope, &observer, bytes, EffectFact::Known);
                        } else if cause.effect_state().is_none()
                            || cause.effect_state() == Some(crate::error::LocalFileEffectState::Indeterminate)
                        {
                            record_stage_write(scope, &observer, 0, EffectFact::Unknown);
                        }
                        return OperationOutcome::Failed(LocalStagedTreePublishError::Write {
                            cause,
                            stage: LocalStagedTreeRecovery::new(stage, reservation.clone()),
                        });
                    }
                    record_stage_write(scope, &observer, file.bytes.len() as u64, EffectFact::Known);
                    #[cfg(feature = "test-support")]
                    crate::test_support::hit_test_gate_for_authority(
                        "lf10-staged-publish-after-stage-write",
                        authority_identity,
                    );
                    expected.push(entry);
                }
                let publish_options = std::mem::take(&mut request.publish_options).with_generated_entries(expected);
                if let Some(stop) = stop_report(scope) {
                    return match stage.cleanup() {
                        Ok(()) => OperationOutcome::Stopped(stop),
                        Err(error) => OperationOutcome::Failed(LocalStagedTreePublishError::Cleanup({
                            shrink_staged_handle_quota(&handle_quota, 2);
                            LocalStagedTreeReservedError::new(error, reservation.clone())
                        })),
                    };
                }
                match stage.publish_new(&parent, &request.name, &publish_options) {
                    Ok(outcome) => {
                        if outcome.publication() == crate::outcome::LocalTreePublication::Published {
                            record_local_effect(
                                scope,
                                &observer,
                                1,
                                0,
                                LocalPublicationState::Published,
                                if outcome.durable() {
                                    LocalDurabilityState::Durable
                                } else {
                                    LocalDurabilityState::Unknown
                                },
                            );
                        }
                        OperationOutcome::Succeeded(outcome)
                    }
                    Err(mut error) => {
                        match error.publication() {
                            crate::outcome::LocalTreePublication::Published => record_local_effect(
                                scope,
                                &observer,
                                1,
                                0,
                                LocalPublicationState::Published,
                                LocalDurabilityState::Failed,
                            ),
                            crate::outcome::LocalTreePublication::Indeterminate => record_local_effect(
                                scope,
                                &observer,
                                0,
                                0,
                                LocalPublicationState::Unknown,
                                LocalDurabilityState::Unknown,
                            ),
                            _ => {}
                        }
                        let retained_owners = error.retain_handle_quota(handle_quota.clone());
                        shrink_staged_handle_quota(&handle_quota, retained_owners);
                        OperationOutcome::Failed(LocalStagedTreePublishError::Publish(
                            LocalStagedTreeReservedError::new(error, reservation.clone()),
                        ))
                    }
                }
            },
        )
    }
}

impl AsyncLocalFileSystem {
    /// Commits bytes only when the digest precondition still holds.
    ///
    /// # Type Parameters
    ///
    /// * `D` - Digest algorithm used to validate the destination contents.
    ///
    /// # Parameters
    ///
    /// * `manager` - Operation manager that owns the conditional commit.
    /// * `operation` - Cancellation and deadline policy for the commit.
    /// * `request` - Destination precondition, options, and owned candidate
    ///   bytes.
    /// * `limits` - Per-operation memory, I/O, and resource limits.
    #[cfg(feature = "digest")]
    pub fn submit_conditional_writer_commit<D: digest::Digest + Send + 'static>(
        &self,
        manager: &qubit_operation::OperationManager,
        operation: OperationOptions,
        request: LocalConditionalWriterCommitRequest<D>,
        limits: LocalOperationOptions,
    ) -> LocalConditionalWriterOperation<D> {
        let relative = request.path.is_relative();
        let destination = match (&self.host_base, relative) {
            (Some(base), true) => base.join(&request.path),
            _ => request.path.clone(),
        };
        let owned_capacity = request.bytes.capacity();
        let filesystem = self.filesystem.clone();
        #[cfg(feature = "test-support")]
        let test_gate_authority = Arc::as_ptr(&filesystem.core) as usize;
        let executor = self.executor.clone();
        self.submit_owned_with_bytes(
            manager,
            operation,
            request,
            OwnedSubmission {
                path_is_relative: relative,

                required_handles: 1,

                limits,

                initial_owned_bytes: owned_capacity,
            },
            move |request, scope, observer, budget, _maximum| {
                let _release_budget = ReleaseOwnedByteBudget(Arc::clone(&budget));
                if let Some(stop) = stop_report(scope) {
                    return OperationOutcome::Stopped(stop);
                }
                let reservation = match scope.reserve_resource() {
                    Ok(reservation) => reservation,
                    Err(qubit_operation::ResourceCapacityError::Stopped) => {
                        return OperationOutcome::Stopped(
                            stop_report(scope).expect("scope stopped before conditional writer"),
                        );
                    }
                    Err(error) => {
                        return OperationOutcome::Failed(LocalConditionalWriterCommandError::ResourceCapacity(error));
                    }
                };
                let Some(cleanup_permit) = executor.reserve_cleanup() else {
                    return OperationOutcome::Failed(LocalConditionalWriterCommandError::Open(LocalFileError::new(
                        crate::LocalFileErrorKind::ResourceLimit,
                        crate::LocalFileOperation::OpenWriter,
                    )));
                };
                let resource = LocalManagedAbortResource::new(cleanup_permit, abort_conditional_writer::<D>);
                let writer_resource = match reservation.commit_with(
                    resource,
                    LocalManagedAbortCleanup::<crate::LocalConditionalWriter<D>>::new(executor.cleanup_executor()),
                ) {
                    Ok(resource) => resource,
                    Err(error) => {
                        let (reason, _resource, _cleanup, _reservation) = error.into_parts();
                        return match reason {
                            qubit_operation::ResourceManageErrorKind::Stopped => {
                                OperationOutcome::Stopped(stop_report(scope).expect("scope stopped before writer open"))
                            }
                            reason => {
                                OperationOutcome::Failed(LocalConditionalWriterCommandError::ResourceCommit(reason))
                            }
                        };
                    }
                };
                let resource_id = writer_resource.id();
                *lock_publication_state(&writer_resource.id) = Some(resource_id);
                let writer =
                    match filesystem.open_conditional_writer::<D>(&destination, request.precondition, &request.options)
                    {
                        Ok(writer) => writer,
                        Err(error) => {
                            let created_parent = matches!(
                                error.effect_state(),
                                Some(
                                    crate::error::LocalFileEffectState::PartiallyApplied
                                        | crate::error::LocalFileEffectState::Applied
                                )
                            );
                            if created_parent {
                                record_writer_parent_creation(scope, &observer);
                            }
                            return OperationOutcome::Failed(LocalConditionalWriterCommandError::Open(error));
                        }
                    };
                let parent_effect_recorded = writer.created_parent();
                if parent_effect_recorded {
                    record_writer_parent_creation(scope, &observer);
                }
                *lock_publication_state(&writer_resource.native) = Some(writer);
                let mut offset = 0;
                let write_result = write_all_retrying_interrupted(
                    &request.bytes,
                    |remaining| {
                        let mut native = lock_publication_state(&writer_resource.native);
                        Output::write(
                            native.as_mut().expect("managed conditional writer is available"),
                            remaining,
                        )
                        .map_err(crate::transfer::transfer_error_to_io)
                    },
                    || stop_report(scope).is_some(),
                    |written| offset += written,
                );
                match write_result {
                    Ok(()) => {}
                    Err(WriteRetryError::Stopped) => {
                        let stop = stop_report(scope).expect("write stopped after cooperative checkpoint");
                        return abort_managed_conditional_after_stop(&writer_resource, stop);
                    }
                    Err(WriteRetryError::Io(error)) => {
                        let error = LocalFileError::from_io(
                            crate::LocalFileOperation::Commit,
                            Some(destination.clone()),
                            None,
                            error,
                        );
                        return OperationOutcome::Failed(abort_managed_conditional_after_error(
                            &writer_resource,
                            error,
                        ));
                    }
                }
                let flush_result = loop {
                    let mut native = lock_publication_state(&writer_resource.native);
                    match Output::flush(native.as_mut().expect("managed conditional writer is available")) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                            if let Some(stop) = stop_report(scope) {
                                return abort_managed_conditional_after_stop(&writer_resource, stop);
                            }
                        }
                        result => break result,
                    }
                };
                if let Err(source) = flush_result {
                    let error = LocalFileError::from_io(
                        crate::LocalFileOperation::Commit,
                        Some(destination.clone()),
                        None,
                        crate::transfer::transfer_error_to_io(source),
                    );
                    return OperationOutcome::Failed(abort_managed_conditional_after_error(&writer_resource, error));
                }
                if let Some(stop) = stop_report(scope) {
                    return abort_managed_conditional_after_stop(&writer_resource, stop);
                }
                #[cfg(feature = "test-support")]
                crate::test_support::hit_test_gate_for_authority("lf7-conditional-before-publish", test_gate_authority);
                if let Some(stop) = stop_report(scope) {
                    return abort_managed_conditional_after_stop(&writer_resource, stop);
                }
                let writer = lock_publication_state(&writer_resource.native)
                    .take()
                    .expect("managed conditional writer is available before commit");
                match writer.commit() {
                    Ok(outcome) => {
                        let durability = if outcome.write_outcome().durable() {
                            LocalDurabilityState::Durable
                        } else {
                            LocalDurabilityState::Unknown
                        };
                        record_writer_effect(
                            scope,
                            &observer,
                            outcome.write_outcome().bytes_written(),
                            LocalPublicationState::Published,
                            durability,
                        );
                        OperationOutcome::Succeeded(outcome)
                    }
                    Err(error) => {
                        match error.publication() {
                            crate::outcome::LocalConditionalPublicationState::Published => {
                                if parent_effect_recorded {
                                    record_writer_effect(
                                        scope,
                                        &observer,
                                        request.bytes.len() as u64,
                                        LocalPublicationState::Published,
                                        LocalDurabilityState::Failed,
                                    );
                                } else {
                                    record_local_effect(
                                        scope,
                                        &observer,
                                        1,
                                        0,
                                        LocalPublicationState::Published,
                                        LocalDurabilityState::Failed,
                                    );
                                }
                            }
                            crate::outcome::LocalConditionalPublicationState::Indeterminate => {
                                if parent_effect_recorded {
                                    record_writer_effect(
                                        scope,
                                        &observer,
                                        0,
                                        LocalPublicationState::Unknown,
                                        LocalDurabilityState::Unknown,
                                    );
                                } else {
                                    record_local_effect(
                                        scope,
                                        &observer,
                                        0,
                                        0,
                                        LocalPublicationState::Unknown,
                                        LocalDurabilityState::Unknown,
                                    );
                                }
                            }
                            _ => {}
                        }
                        OperationOutcome::Failed(LocalConditionalWriterCommandError::Commit(error))
                    }
                }
            },
        )
    }
}

impl AsyncLocalFileSystem {
    /// Serializes temporary keep/persist/seal work on the local worker and
    /// awaits it from the operation future, keeping the resource's existing
    /// identity.
    ///
    /// # Parameters
    ///
    /// * `manager` - Operation manager that owns the transition.
    /// * `operation` - Cancellation and deadline policy for the transition.
    /// * `request` - Existing access token and serialized lifecycle command.
    pub fn submit_temp_lifecycle(
        &self,
        manager: &qubit_operation::OperationManager,
        operation: OperationOptions,
        request: LocalTempLifecycleRequest,
    ) -> Result<
        (
            LocalTempLifecycleOperation,
            super::super::temp::LocalTempFileAccess,
            LocalFactObserver,
        ),
        LocalSubmitError<LocalTempLifecycleRequest>,
    > {
        let scoped = match manager.with_group(&self.executor.inner.group) {
            Ok(scoped) => scoped,
            Err(error) => {
                let rejection = match error {
                    qubit_operation::GroupBindingError::WrongManager => {
                        super::super::LocalSubmitRejection::WrongManager
                    }
                    qubit_operation::GroupBindingError::ScopeEnded => super::super::LocalSubmitRejection::ScopeEnded,
                    qubit_operation::GroupBindingError::Closed => super::super::LocalSubmitRejection::Closed,
                    qubit_operation::GroupBindingError::CapacityExceeded => {
                        super::super::LocalSubmitRejection::CapacityExceeded
                    }
                };
                return Err(LocalSubmitError::new(request, rejection));
            }
        };
        let Some(fact_permit) = self.executor.reserve_fact() else {
            return Err(LocalSubmitError::new(
                request,
                super::super::LocalSubmitRejection::CapacityExceeded,
            ));
        };
        let fact_permit: Arc<dyn Send + Sync> = Arc::new(fact_permit);
        let observer = LocalFactObserver::with_permit(Arc::clone(&fact_permit));
        let observer_for_task = observer.clone();
        let returned_access = request.access.clone_access();
        let request_owner = Arc::new(Mutex::new(Some(request)));
        let request_for_body = Arc::clone(&request_owner);
        let executor = self.executor.clone();
        let submit = scoped.as_async().try_submit(operation, move |scope| async move {
            let request = lock_publication_state(&request_for_body)
                .take()
                .expect("accepted local temp command retains its request");
            if scope.context().stop_reason().is_some() {
                return Err(LocalTempLifecycleError::Stopped);
            }
            let lease_access = request.access.clone_access();
            #[cfg(feature = "test-support")]
            let gate_resource = request.access.resource_id();
            let context = scope.context();
            let unsupported_operation = match request.command {
                LocalTempLifecycleCommand::Seal { .. } => crate::LocalFileOperation::Commit,
                LocalTempLifecycleCommand::Keep | LocalTempLifecycleCommand::Persist { .. } => {
                    crate::LocalFileOperation::PersistTemp
                }
            };
            let command = request.command;
            let receiver = request.access.enqueue_native_transition(&executor, move |native| {
                #[cfg(feature = "test-support")]
                crate::test_support::hit_test_gate_for_resource("lf7-temp-before-persist-primitive", gate_resource);
                transition_temp_native(native, command, lease_access, context)
            });
            let receiver = match receiver {
                Ok(receiver) => receiver,
                Err(error) => {
                    return Err(map_temp_command_error(error, unsupported_operation));
                }
            };
            match receiver.await {
                Err(error) => Err(map_temp_command_error(error, unsupported_operation)),
                Ok(Err(error)) => {
                    record_temp_failure(&scope, &observer_for_task, &error);
                    Err(error)
                }
                Ok(Ok((result, publication, durability))) => {
                    record_writer_effect(&scope, &observer_for_task, 0, publication, durability);
                    Ok(result)
                }
            }
        });
        match submit {
            Ok(handle) => Ok((handle, returned_access, observer)),
            Err(error) => {
                let (reason, _body) = error.into_parts();
                let request = lock_publication_state(&request_owner)
                    .take()
                    .expect("rejected temp command returns its original request");
                let rejection = match reason {
                    qubit_operation::AdmissionError::Closed | qubit_operation::AdmissionError::ExecutorUnavailable => {
                        super::super::LocalSubmitRejection::Closed
                    }
                    qubit_operation::AdmissionError::CapacityExceeded | qubit_operation::AdmissionError::Busy => {
                        super::super::LocalSubmitRejection::CapacityExceeded
                    }
                    qubit_operation::AdmissionError::ScopeEnded => super::super::LocalSubmitRejection::ScopeEnded,
                    qubit_operation::AdmissionError::Stopped => super::super::LocalSubmitRejection::Stopped,
                    _ => super::super::LocalSubmitRejection::Closed,
                };
                Err(LocalSubmitError::new(request, rejection))
            }
        }
    }
}

#[cfg(test)]
mod relative_host_publish_tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::task::Context;
    use std::task::Poll;
    use std::task::Wake;
    use std::task::Waker;

    use qubit_operation::ManagerOptions;
    use qubit_operation::OperationManager;
    use qubit_operation::OperationOutcome;

    use super::AsyncLocalFileSystem;
    use super::lock_publication_state;
    use super::writer_failure_facts;
    use crate::operation::LocalExecutionConfig;
    use crate::operation::LocalIoExecutor;
    use crate::operation::LocalOperationOptions;
    use crate::operation::LocalPublicationState;
    #[cfg(feature = "digest")]
    use crate::operation::publish::LocalConditionalWriterCommitRequest;
    use crate::operation::publish::LocalStagedTreeFile;
    use crate::operation::publish::LocalStagedTreePublishRequest;
    use crate::operation::publish::LocalTempLifecycleCommand;
    use crate::operation::publish::LocalTempLifecycleError;
    use crate::operation::publish::LocalTempLifecycleRequest;
    use crate::operation::publish::LocalTempLifecycleResult;
    use crate::operation::publish::LocalWriterCommitRequest;
    use crate::operation::submit_temp_file;
    use crate::options::LocalPersistOptions;
    use crate::options::LocalTempDirectoryOptions;
    use crate::options::LocalTempFileOptions;
    use crate::options::LocalTreePublishOptions;
    use crate::options::LocalWriteMode;
    use crate::options::LocalWriteOptions;
    #[cfg(feature = "digest")]
    use crate::options::LocalWritePrecondition;

    fn filesystem(manager: &OperationManager, root: &std::path::Path) -> AsyncLocalFileSystem {
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host().unwrap(),
            executor,
            Some(root.to_path_buf()),
        )
    }

    #[test]
    fn test_writer_indeterminate_publication_has_unknown_durability() {
        assert_eq!(
            (
                LocalPublicationState::Unknown,
                crate::operation::LocalDurabilityState::Unknown,
            ),
            writer_failure_facts(crate::LocalWriteFailureState::Indeterminate),
        );
        assert_eq!(
            (
                LocalPublicationState::Published,
                crate::operation::LocalDurabilityState::Failed,
            ),
            writer_failure_facts(crate::LocalWriteFailureState::Published),
        );
    }

    #[test]
    fn test_writer_commit_releases_owned_budget_at_settlement() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                max_owned_bytes: 4,
                ..LocalExecutionConfig::default()
            },
        )
        .unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let filesystem = AsyncLocalFileSystem::new(crate::LocalFileSystem::host().unwrap(), executor, Some(root))
            .with_symlink_policy(crate::policy::LocalSymlinkPolicy::Reject)
            .unwrap();
        let request = |name: &str| {
            let mut bytes = Vec::with_capacity(4);
            bytes.extend_from_slice(b"data");
            LocalWriterCommitRequest {
                path: PathBuf::from(name),
                options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                bytes,
            }
        };

        let (mut first, _) = filesystem
            .submit_writer_commit(
                &manager,
                Default::default(),
                request("one"),
                LocalOperationOptions::default(),
            )
            .unwrap();
        assert!(matches!(first.wait_outcome().unwrap(), OperationOutcome::Succeeded(_)));
        first.wait_settlement().unwrap();

        let (mut second, _) = filesystem
            .submit_writer_commit(
                &manager,
                Default::default(),
                request("two"),
                LocalOperationOptions::default(),
            )
            .expect("settlement releases bytes while first result handle remains alive");
        assert!(matches!(second.wait_outcome().unwrap(), OperationOutcome::Succeeded(_)));
        second.wait_settlement().unwrap();
    }

    #[test]
    fn test_staged_tree_publish_releases_owned_budget_at_settlement() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let request = |name: &str| LocalStagedTreePublishRequest {
            parent: directory.path().to_path_buf(),
            name: name.into(),
            stage_options: LocalTempDirectoryOptions::new(),
            files: vec![LocalStagedTreeFile {
                path: PathBuf::from("entry"),
                bytes: vec![1, 2, 3, 4],
            }],
            publish_options: LocalTreePublishOptions::new(),
        };
        let first_request = request("treeA");
        let amount = super::staged_tree_owned_bytes(&first_request, &first_request.parent).unwrap();
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                max_owned_bytes: amount,
                ..LocalExecutionConfig::default()
            },
        )
        .unwrap();
        let filesystem = AsyncLocalFileSystem::new(crate::LocalFileSystem::host().unwrap(), executor, None);

        let (mut first, _) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                first_request,
                LocalOperationOptions::default(),
            )
            .unwrap();
        assert!(matches!(first.wait_outcome().unwrap(), OperationOutcome::Succeeded(_)));
        first.wait_settlement().unwrap();

        let (mut second, _) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                request("treeB"),
                LocalOperationOptions::default(),
            )
            .expect("settlement releases bytes while first result handle remains alive");
        assert!(matches!(second.wait_outcome().unwrap(), OperationOutcome::Succeeded(_)));
        second.wait_settlement().unwrap();
    }

    #[cfg(feature = "digest")]
    #[test]
    fn test_conditional_writer_releases_owned_budget_at_settlement() {
        use sha2::Sha256;

        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(
            manager.clone(),
            LocalExecutionConfig {
                max_owned_bytes: 4,
                ..LocalExecutionConfig::default()
            },
        )
        .unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let filesystem = AsyncLocalFileSystem::new(crate::LocalFileSystem::host().unwrap(), executor, Some(root))
            .with_symlink_policy(crate::policy::LocalSymlinkPolicy::Reject)
            .unwrap();
        let request = |name: &str| {
            let mut bytes = Vec::with_capacity(4);
            bytes.extend_from_slice(b"data");
            LocalConditionalWriterCommitRequest::<Sha256> {
                path: PathBuf::from(name),
                precondition: LocalWritePrecondition::Absent,
                options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                bytes,
            }
        };

        let (mut first, _) = filesystem
            .submit_conditional_writer_commit(
                &manager,
                Default::default(),
                request("one"),
                LocalOperationOptions::default(),
            )
            .unwrap();
        assert!(matches!(first.wait_outcome().unwrap(), OperationOutcome::Succeeded(_)));
        first.wait_settlement().unwrap();

        let (mut second, _) = filesystem
            .submit_conditional_writer_commit(
                &manager,
                Default::default(),
                request("two"),
                LocalOperationOptions::default(),
            )
            .expect("settlement releases bytes while first result handle remains alive");
        assert!(matches!(second.wait_outcome().unwrap(), OperationOutcome::Succeeded(_)));
        second.wait_settlement().unwrap();
    }

    #[test]
    fn test_staged_publish_handle_reservations_compete_atomically() {
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(
            manager,
            LocalExecutionConfig {
                max_open_handles: 5,
                ..LocalExecutionConfig::default()
            },
        )
        .unwrap();
        let gate = Arc::new(std::sync::Barrier::new(3));
        let attempts = (0..2)
            .map(|_| {
                let executor = executor.clone();
                let gate = Arc::clone(&gate);
                std::thread::spawn(move || {
                    gate.wait();
                    executor.reserve_handles(3)
                })
            })
            .collect::<Vec<_>>();
        gate.wait();
        let permits = attempts
            .into_iter()
            .map(|attempt| attempt.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(1, permits.iter().filter(|permit| permit.is_some()).count());
        drop(permits);
        assert!(executor.reserve_handles(5).is_some());
    }

    #[test]
    fn test_staged_publish_quota_shrink_recovers_poisoned_mutex() {
        let pool = Arc::new(crate::operation::internal::permits::PermitPool::new(4));
        let quota = Arc::new(Mutex::new(pool.try_acquire(4).expect("reserve staged handles")));
        let quota_to_poison = Arc::clone(&quota);
        let poison = std::thread::spawn(move || {
            let _guard = quota_to_poison.lock().expect("quota mutex starts healthy");
            panic!("simulate a worker panic while holding the staged quota");
        });
        assert!(poison.join().is_err(), "the worker panic poisons the quota mutex");
        assert_eq!(4, pool.used());

        super::shrink_staged_handle_quota(&quota, 1);
        assert_eq!(1, pool.used(), "only handles retained for recovery stay charged");
        drop(quota);
        assert_eq!(0, pool.used(), "dropping the reservation releases its remainder");
    }

    fn create_temp_file_access(
        manager: &OperationManager,
        root: &std::path::Path,
    ) -> (crate::operation::temp::LocalTempFileAccess, LocalIoExecutor) {
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let mut creation = submit_temp_file(
            crate::LocalFileSystem::host().unwrap(),
            executor.clone(),
            &manager.as_async(),
            Default::default(),
            LocalTempFileOptions::new().with_parent(root),
        )
        .unwrap();
        let access = match block_on(creation.wait_outcome()).unwrap() {
            OperationOutcome::Succeeded(access) => access,
            _ => panic!("temporary file creation failed"),
        };
        (access, executor)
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
    fn test_temp_lifecycle_persist_failure_retains_resource_for_keep() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let target = directory.path().join("occupied");
        std::fs::write(&target, b"keep existing target").unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let (access, executor) = create_temp_file_access(&manager, directory.path());
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host().unwrap(),
            executor,
            Some(directory.path().to_path_buf()),
        );

        let (mut persist, access, facts) = filesystem
            .submit_temp_lifecycle(
                &manager,
                Default::default(),
                LocalTempLifecycleRequest {
                    access,
                    command: LocalTempLifecycleCommand::Persist {
                        target: target.clone(),
                        options: LocalPersistOptions::new(),
                    },
                },
            )
            .unwrap();
        assert!(matches!(
            block_on(persist.wait_outcome()).unwrap(),
            OperationOutcome::Failed(LocalTempLifecycleError::Persist(_))
        ));
        assert_eq!(std::fs::read(&target).unwrap(), b"keep existing target");
        assert_eq!(facts.snapshot().publication, LocalPublicationState::NotPublished);

        let (mut keep, _, facts) = filesystem
            .submit_temp_lifecycle(
                &manager,
                Default::default(),
                LocalTempLifecycleRequest {
                    access,
                    command: LocalTempLifecycleCommand::Keep,
                },
            )
            .unwrap();
        let kept = match block_on(keep.wait_outcome()).unwrap() {
            OperationOutcome::Succeeded(LocalTempLifecycleResult::Persisted(outcome)) => outcome,
            _ => panic!("temporary resource should remain available for keep"),
        };
        assert!(kept.path().exists());
        assert_eq!(facts.snapshot().publication, LocalPublicationState::Published);
        std::fs::remove_file(kept.path()).unwrap();
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_temp_persist_after_install_failure_keeps_published_facts() {
        use crate::test_support::install_test_fault_shared_for_path;

        let directory = crate::test_fixture_tempdir().unwrap();
        let requested_parent = directory.path().join("private-parent");
        std::fs::create_dir(&requested_parent).unwrap();
        let resolved_parent = requested_parent.canonicalize().unwrap();
        #[cfg(target_os = "linux")]
        let requested_parent = {
            let alias = directory.path().join("parent-alias");
            std::os::unix::fs::symlink(&resolved_parent, &alias).unwrap();
            alias
        };
        let target = requested_parent.join("published-before-sync-error");
        let resolved_target = resolved_parent.join("published-before-sync-error");
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let (access, executor) = create_temp_file_access(&manager, &requested_parent);
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host().unwrap(),
            executor.clone(),
            Some(directory.path().to_path_buf()),
        );
        let supports_required = crate::LocalFileSystem::host()
            .unwrap()
            .capabilities()
            .supports_durable_temp_file_persist();
        if supports_required {
            let unrelated_target = requested_parent.join("unrelated-target");
            let unrelated_fault_target = resolved_parent.join("selector-coordinate");
            let unrelated_fault = install_test_fault_shared_for_path("temp-file-parent-sync", &unrelated_fault_target)
                .expect("unrelated persistence coordinate accepts fault");
            let unrelated_persist = crate::LocalFileSystem::host()
                .unwrap()
                .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(&requested_parent))
                .unwrap();
            let unrelated_outcome = unrelated_persist
                .persist_with(
                    &unrelated_target,
                    LocalPersistOptions::new().with_durability(crate::policy::LocalDurabilityRequirement::Required),
                )
                .expect("a selector for another target must not intercept this persist");
            assert!(unrelated_outcome.path().exists());
            drop(unrelated_fault);
            std::fs::remove_file(unrelated_outcome.path()).unwrap();
        }
        let fault = supports_required.then(|| {
            install_test_fault_shared_for_path("temp-file-parent-sync", &resolved_target)
                .expect("resolved persistence coordinate accepts fault")
        });
        let (mut persist, returned_access, facts) = filesystem
            .submit_temp_lifecycle(
                &manager,
                Default::default(),
                LocalTempLifecycleRequest {
                    access,
                    command: LocalTempLifecycleCommand::Persist {
                        target: target.clone(),
                        options: LocalPersistOptions::new()
                            .with_durability(crate::policy::LocalDurabilityRequirement::Required),
                    },
                },
            )
            .unwrap();
        let outcome = block_on(persist.wait_outcome()).unwrap();
        if supports_required {
            match outcome {
                OperationOutcome::Failed(LocalTempLifecycleError::Persist(error)) => {
                    assert_eq!(error.state, crate::outcome::LocalPersistFailureState::Published);
                    assert_eq!(error.stage, crate::outcome::LocalPersistStage::SynchronizeDestination);
                }
                _ => {
                    panic!("supported Required durability must reach injected post-install failure")
                }
            }
        } else {
            assert!(matches!(
                outcome,
                OperationOutcome::Failed(LocalTempLifecycleError::Persist(error))
                    if error.state == crate::outcome::LocalPersistFailureState::NotPublished
            ));
        }
        drop(fault);
        assert_eq!(resolved_target.exists(), supports_required);
        let snapshot = facts.snapshot();
        assert_eq!(snapshot.modified_count, u64::from(supports_required));
        assert_eq!(
            snapshot.publication,
            if supports_required {
                LocalPublicationState::Published
            } else {
                LocalPublicationState::NotPublished
            }
        );
        assert_eq!(
            snapshot.durability,
            if supports_required {
                crate::operation::LocalDurabilityState::Failed
            } else {
                crate::operation::LocalDurabilityState::Unknown
            }
        );
        let settlement = block_on(persist.wait_settlement());
        assert_eq!(settlement.effects.len(), usize::from(supports_required));
        if supports_required {
            assert_eq!(settlement.effects[0].fact, qubit_operation::EffectFact::Known);
        }
        drop(returned_access);
        drop(persist);
        drop(filesystem);
        drop(executor);
        let shutdown = manager
            .request_shutdown(qubit_operation::ShutdownMode::Drain)
            .wait()
            .expect("manager cleanup should finish after the returned temp access is dropped");
        assert_eq!(shutdown.snapshot.active_operations, 0);
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_temp_persist_indeterminate_keeps_only_unknown_facts() {
        use crate::operation::publish::LocalTempPersistFailure;
        use crate::test_support::install_test_fault_shared_for_path;

        let directory = crate::test_fixture_tempdir().unwrap();
        let target = directory.path().join("indeterminate-install");
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let temporary = crate::LocalFileSystem::host()
            .unwrap()
            .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(directory.path()))
            .unwrap();
        let fault = install_test_fault_shared_for_path("temp-persist-install-indeterminate", &target).unwrap();
        let error = temporary
            .persist_with(&target, LocalPersistOptions::new())
            .expect_err("injected install failure is indeterminate");
        drop(fault);
        let parts = error.into_parts();
        assert_eq!(parts.state, crate::outcome::LocalPersistFailureState::Indeterminate);
        assert_eq!(parts.source_state, crate::outcome::LocalTempSourceState::Indeterminate);
        drop(parts.resource);
        let failure = LocalTempPersistFailure {
            error: parts.error,
            requested_target: parts.requested_target,
            resolved_target: parts.resolved_target,
            stage: parts.stage,
            state: parts.state,
            source_state: parts.source_state,
        };
        let error = LocalTempLifecycleError::Persist(failure);
        let observer = super::LocalFactObserver::new();
        let observer_for_task = observer.clone();
        let completion = manager
            .run_and_settle(Default::default(), move |scope| {
                super::record_temp_failure(&scope, &observer_for_task, &error);
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        let snapshot = observer.snapshot();
        assert_eq!(snapshot.modified_count, 0);
        assert_eq!(snapshot.modified_bytes, 0);
        assert_eq!(snapshot.publication, LocalPublicationState::Unknown);
        assert!(snapshot.range_unknown);
        assert_eq!(completion.settlement.effects.len(), 1);
        assert_eq!(
            completion.settlement.effects[0].fact,
            qubit_operation::EffectFact::Unknown
        );
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_seal_failure_facts_track_the_access_transition() {
        use crate::test_support::install_test_fault_shared_for_path;

        let cases = [
            (
                "temp-seal-file-sync-before",
                crate::LocalTempAccessState::Writable,
                None,
            ),
            (
                "temp-seal-access-change",
                crate::LocalTempAccessState::Indeterminate,
                Some(qubit_operation::EffectFact::Unknown),
            ),
            (
                "temp-seal-file-sync-after-access",
                crate::LocalTempAccessState::ReadOnly,
                Some(qubit_operation::EffectFact::Known),
            ),
        ];

        for (fault_name, expected_access, expected_fact) in cases {
            let directory = crate::test_fixture_tempdir().unwrap();
            let resolved_parent = directory.path().canonicalize().unwrap();
            #[cfg(target_os = "linux")]
            let requested_parent = {
                let alias = directory.path().join("parent-alias");
                std::os::unix::fs::symlink(&resolved_parent, &alias).unwrap();
                alias
            };
            #[cfg(not(target_os = "linux"))]
            let requested_parent = resolved_parent.clone();
            let manager = OperationManager::new(ManagerOptions::default()).unwrap();
            let (access, executor) = create_temp_file_access(&manager, &requested_parent);
            fn find_file(root: &std::path::Path) -> Option<PathBuf> {
                for entry in std::fs::read_dir(root).ok()? {
                    let entry = entry.ok()?;
                    let path = entry.path();
                    if entry.file_type().ok()?.is_file() {
                        return Some(path);
                    }
                    if entry.file_type().ok()?.is_dir()
                        && let Some(path) = find_file(&path)
                    {
                        return Some(path);
                    }
                }
                None
            }
            let unrelated_directory = crate::test_fixture_tempdir().unwrap();
            let unrelated_resolved_parent = unrelated_directory.path().canonicalize().unwrap();
            #[cfg(target_os = "linux")]
            let unrelated_requested_parent = {
                let alias = unrelated_directory.path().join("parent-alias");
                std::os::unix::fs::symlink(&unrelated_resolved_parent, &alias).unwrap();
                alias
            };
            #[cfg(not(target_os = "linux"))]
            let unrelated_requested_parent = unrelated_resolved_parent.clone();
            let (unrelated_access, unrelated_executor) = create_temp_file_access(&manager, &unrelated_requested_parent);
            let unrelated_temp_path = find_file(&unrelated_resolved_parent).expect("created unrelated temp file path");
            let unrelated_filesystem = AsyncLocalFileSystem::new(
                crate::LocalFileSystem::host().unwrap(),
                unrelated_executor,
                Some(unrelated_requested_parent),
            );
            let unrelated_fault_path = unrelated_temp_path.with_file_name("unrelated-seal-coordinate");
            let unrelated_fault = install_test_fault_shared_for_path(fault_name, &unrelated_fault_path).unwrap();
            let (mut unrelated_seal, unrelated_returned_access, _) = unrelated_filesystem
                .submit_temp_lifecycle(
                    &manager,
                    Default::default(),
                    LocalTempLifecycleRequest {
                        access: unrelated_access,
                        command: LocalTempLifecycleCommand::Seal {
                            options: crate::LocalSealOptions::default()
                                .with_file_sync(crate::policy::LocalFileSyncRequirement::Required),
                        },
                    },
                )
                .unwrap();
            assert!(matches!(
                block_on(unrelated_seal.wait_outcome()).unwrap(),
                OperationOutcome::Succeeded(LocalTempLifecycleResult::Sealed(_))
            ));
            drop(unrelated_fault);
            drop(unrelated_returned_access);
            block_on(unrelated_seal.wait_settlement());
            let temp_path = find_file(&resolved_parent).expect("created temp file path");
            let filesystem = AsyncLocalFileSystem::new(
                crate::LocalFileSystem::host().unwrap(),
                executor,
                Some(requested_parent),
            );
            let fault = install_test_fault_shared_for_path(fault_name, &temp_path).unwrap();
            let (mut seal, returned_access, facts) = filesystem
                .submit_temp_lifecycle(
                    &manager,
                    Default::default(),
                    LocalTempLifecycleRequest {
                        access,
                        command: LocalTempLifecycleCommand::Seal {
                            options: crate::LocalSealOptions::default()
                                .with_file_sync(crate::policy::LocalFileSyncRequirement::Required),
                        },
                    },
                )
                .unwrap();
            match block_on(seal.wait_outcome()).unwrap() {
                OperationOutcome::Failed(LocalTempLifecycleError::Seal { access_state, .. }) => {
                    assert_eq!(access_state, expected_access);
                }
                _ => panic!("expected injected seal failure for {fault_name}"),
            }
            drop(fault);
            let snapshot = facts.snapshot();
            assert_eq!(snapshot.modified_count, 0);
            assert_eq!(snapshot.publication, LocalPublicationState::NotPublished);
            assert_eq!(snapshot.durability, crate::operation::LocalDurabilityState::Unknown);
            if expected_fact == Some(qubit_operation::EffectFact::Unknown) {
                assert!(snapshot.range_unknown);
            }
            let settlement = block_on(seal.wait_settlement());
            match expected_fact {
                None => assert!(settlement.effects.is_empty()),
                Some(expected) => {
                    assert_eq!(settlement.effects.len(), 1);
                    assert_eq!(settlement.effects[0].fact, expected);
                    assert!(settlement.effects[0].description.as_str().contains("temporary"));
                }
            }
            let returned_access = if expected_access == crate::LocalTempAccessState::ReadOnly {
                let fault = install_test_fault_shared_for_path("temp-seal-file-sync-before", &temp_path).unwrap();
                let (mut retry, retry_access, retry_facts) = filesystem
                    .submit_temp_lifecycle(
                        &manager,
                        Default::default(),
                        LocalTempLifecycleRequest {
                            access: returned_access,
                            command: LocalTempLifecycleCommand::Seal {
                                options: crate::LocalSealOptions::default()
                                    .with_file_sync(crate::policy::LocalFileSyncRequirement::Required),
                            },
                        },
                    )
                    .unwrap();
                assert!(matches!(
                    block_on(retry.wait_outcome()).unwrap(),
                    OperationOutcome::Failed(LocalTempLifecycleError::Seal {
                        access_state: crate::LocalTempAccessState::ReadOnly,
                        ..
                    })
                ));
                drop(fault);
                assert_eq!(retry_facts.snapshot().modified_count, 0);
                let settlement = block_on(retry.wait_settlement());
                assert_eq!(settlement.effects.len(), 1);
                assert_eq!(settlement.effects[0].fact, qubit_operation::EffectFact::Known);
                retry_access
            } else {
                returned_access
            };
            drop(returned_access);

            // Resource cleanup runs asynchronously after the last access token
            // is dropped. Keep both parent fixtures alive until it finishes.
            let shutdown = manager.request_shutdown(qubit_operation::ShutdownMode::Drain);
            let result = shutdown.wait_for(std::time::Duration::from_secs(5)).unwrap();
            let qubit_operation::ShutdownWait::Completed(report) = result else {
                panic!("temporary file cleanup did not settle for {fault_name}: {result:?}");
            };
            assert_eq!(
                report.snapshot.recovery_groups, 0,
                "temporary file cleanup required recovery for {fault_name}"
            );
            assert!(!temp_path.try_exists().unwrap());
            assert!(!unrelated_temp_path.try_exists().unwrap());
        }
    }

    #[test]
    fn test_temp_lifecycle_seal_preserves_resource_identity_for_read_lease() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let (access, executor) = create_temp_file_access(&manager, directory.path());
        let resource_id = access.resource_id();
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host().unwrap(),
            executor.clone(),
            Some(directory.path().to_path_buf()),
        );
        let (mut seal, access, _) = filesystem
            .submit_temp_lifecycle(
                &manager,
                Default::default(),
                LocalTempLifecycleRequest {
                    access,
                    command: LocalTempLifecycleCommand::Seal {
                        options: crate::LocalSealOptions::default(),
                    },
                },
            )
            .unwrap();
        let lease = match block_on(seal.wait_outcome()).unwrap() {
            OperationOutcome::Succeeded(LocalTempLifecycleResult::Sealed(lease)) => lease,
            _ => panic!("temporary file sealing failed"),
        };
        assert_eq!(lease.resource_id(), resource_id);

        let (mut repeated, _, _) = filesystem
            .submit_temp_lifecycle(
                &manager,
                Default::default(),
                LocalTempLifecycleRequest {
                    access,
                    command: LocalTempLifecycleCommand::Keep,
                },
            )
            .unwrap();
        assert!(matches!(
            block_on(repeated.wait_outcome()).unwrap(),
            OperationOutcome::Failed(LocalTempLifecycleError::Unsupported(_))
        ));
        let exported = block_on(lease.export_read_handle(&executor)).unwrap();
        assert_eq!(exported.lease.resource_id(), resource_id);

        drop(exported);
        drop(lease);
        drop(filesystem);
        drop(executor);
        let manager_shutdown = manager
            .request_shutdown(qubit_operation::ShutdownMode::Drain)
            .wait()
            .expect("manager cleanup should finish after the exported lease is dropped");
        assert_eq!(manager_shutdown.snapshot.active_operations, 0);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn test_temp_lifecycle_closed_executor_returns_original_resource_request() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let (access, executor) = create_temp_file_access(&manager, directory.path());
        let resource_id = access.resource_id();
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host().unwrap(),
            executor.clone(),
            Some(directory.path().to_path_buf()),
        );
        let executor_shutdown = executor
            .request_shutdown(qubit_operation::ShutdownMode::Drain)
            .wait()
            .expect("executor group should drain before lifecycle submission");
        assert_eq!(executor_shutdown.snapshot.active_operations, 0);

        let rejection = match filesystem.submit_temp_lifecycle(
            &manager,
            Default::default(),
            LocalTempLifecycleRequest {
                access,
                command: LocalTempLifecycleCommand::Keep,
            },
        ) {
            Err(rejection) => rejection,
            Ok(_) => panic!("a drained executor must reject temp lifecycle work"),
        };
        assert_eq!(rejection.rejection(), crate::operation::LocalSubmitRejection::Closed);
        let request = rejection.into_request();
        assert_eq!(request.access.resource_id(), resource_id);
        drop(request);
        drop(filesystem);
        drop(executor);
        let manager_shutdown = manager
            .request_shutdown(qubit_operation::ShutdownMode::Drain)
            .wait()
            .expect("manager cleanup should finish after rejected resource is dropped");
        assert_eq!(manager_shutdown.snapshot.active_operations, 0);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn test_temp_lifecycle_manager_capacity_rejection_returns_original_request() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let mut manager_options = ManagerOptions::default();
        manager_options.limits.active_operations = 1;
        manager_options.limits.queued_operations = 1;
        let manager = OperationManager::new(manager_options).unwrap();
        let (access, executor) = create_temp_file_access(&manager, directory.path());
        let resource_id = access.resource_id();
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host().unwrap(),
            executor.clone(),
            Some(directory.path().to_path_buf()),
        );

        let rejection = match filesystem.submit_temp_lifecycle(
            &manager,
            Default::default(),
            LocalTempLifecycleRequest {
                access,
                command: LocalTempLifecycleCommand::Keep,
            },
        ) {
            Err(rejection) => rejection,
            Ok(_) => panic!("an exhausted manager must reject another active operation"),
        };
        assert_eq!(
            rejection.rejection(),
            crate::operation::LocalSubmitRejection::CapacityExceeded
        );
        let request = rejection.into_request();
        assert_eq!(request.access.resource_id(), resource_id);

        drop(request);
        drop(filesystem);
        drop(executor);
        let manager_shutdown = manager
            .request_shutdown(qubit_operation::ShutdownMode::Drain)
            .wait()
            .expect("manager cleanup should finish after rejected resource is dropped");
        assert_eq!(manager_shutdown.snapshot.active_operations, 0);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    #[cfg(panic = "unwind")]
    fn test_publication_state_lock_recovers_owned_state_after_panic() {
        let state = Arc::new(Mutex::new(Some(17_u8)));
        let poison_state = Arc::clone(&state);
        let poisoner = std::thread::spawn(move || {
            let _guard = poison_state.lock().expect("publication state lock");
            panic!("poison publication state lock");
        });
        assert!(poisoner.join().is_err());

        assert_eq!(Some(17), lock_publication_state(&state).take());
        assert!(lock_publication_state(&state).is_none());
    }

    #[test]
    fn test_relative_writer_commit_publishes_under_captured_host_base() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_writer_commit(
                &manager,
                Default::default(),
                LocalWriterCommitRequest {
                    path: PathBuf::from("published"),
                    options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                    bytes: b"relative writer".to_vec(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(
            operation.wait_outcome().unwrap(),
            OperationOutcome::Succeeded(_)
        ));
        assert_eq!(
            std::fs::read(directory.path().join("published")).unwrap(),
            b"relative writer"
        );
        assert_eq!(observer.snapshot().publication, LocalPublicationState::Published);
    }

    #[test]
    fn test_writer_commit_with_empty_payload_still_publishes_empty_file() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_writer_commit(
                &manager,
                Default::default(),
                LocalWriterCommitRequest {
                    path: PathBuf::from("empty"),
                    options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                    bytes: Vec::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(
            operation.wait_outcome().unwrap(),
            OperationOutcome::Succeeded(_)
        ));
        assert_eq!(std::fs::read(directory.path().join("empty")).unwrap(), b"");
        assert_eq!(observer.snapshot().publication, LocalPublicationState::Published);
    }

    #[test]
    fn test_writer_commit_appends_to_existing_file() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let destination = directory.path().join("append");
        std::fs::write(&destination, b"before:").unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_writer_commit(
                &manager,
                Default::default(),
                LocalWriterCommitRequest {
                    path: PathBuf::from("append"),
                    options: LocalWriteOptions::new(LocalWriteMode::Append),
                    bytes: b"after".to_vec(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(
            operation.wait_outcome().unwrap(),
            OperationOutcome::Succeeded(_)
        ));
        assert_eq!(std::fs::read(destination).unwrap(), b"before:after");
        assert_eq!(observer.snapshot().publication, LocalPublicationState::Published);
    }

    #[test]
    fn test_writer_commit_reports_missing_parent_without_publishing() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_writer_commit(
                &manager,
                Default::default(),
                LocalWriterCommitRequest {
                    path: PathBuf::from("missing/output"),
                    options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                    bytes: b"cannot publish".to_vec(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(operation.wait_outcome().unwrap(), OperationOutcome::Failed(_)));
        assert!(!directory.path().join("missing/output").exists());
        assert_eq!(observer.snapshot().publication, LocalPublicationState::NotPublished);
    }

    #[test]
    fn test_relative_staged_tree_publish_uses_captured_host_base_as_parent() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                LocalStagedTreePublishRequest {
                    parent: PathBuf::from("."),
                    name: "relative-tree".into(),
                    stage_options: LocalTempDirectoryOptions::new(),
                    files: vec![LocalStagedTreeFile {
                        path: PathBuf::from("item"),
                        bytes: b"relative tree".to_vec(),
                    }],
                    publish_options: LocalTreePublishOptions::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(
            operation.wait_outcome().unwrap(),
            OperationOutcome::Succeeded(_)
        ));
        assert_eq!(
            std::fs::read(directory.path().join("relative-tree/item")).unwrap(),
            b"relative tree"
        );
        assert_eq!(observer.snapshot().publication, LocalPublicationState::Published);
    }

    #[test]
    fn test_staged_tree_publish_accepts_an_empty_tree() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                LocalStagedTreePublishRequest {
                    parent: PathBuf::from("."),
                    name: "empty-tree".into(),
                    stage_options: LocalTempDirectoryOptions::new(),
                    files: Vec::new(),
                    publish_options: LocalTreePublishOptions::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(
            operation.wait_outcome().unwrap(),
            OperationOutcome::Succeeded(_)
        ));
        assert!(directory.path().join("empty-tree").is_dir());
        assert_eq!(
            std::fs::read_dir(directory.path().join("empty-tree")).unwrap().count(),
            0
        );
        assert_eq!(observer.snapshot().publication, LocalPublicationState::Published);
    }

    #[test]
    fn test_native_stage_observation_failure_keeps_applied_write_facts() {
        use super::ASYNC_NATIVE_STAGE_OBSERVATION_FAULT;
        use crate::operation::publish::LocalStagedTreePublishError;

        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        ASYNC_NATIVE_STAGE_OBSERVATION_FAULT.store_seq_cst(true);
        let (mut operation, observer) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                LocalStagedTreePublishRequest {
                    parent: PathBuf::from("."),
                    name: "native-observation-failure".into(),
                    stage_options: LocalTempDirectoryOptions::new(),
                    files: vec![LocalStagedTreeFile {
                        path: PathBuf::from("payload"),
                        bytes: b"native evidence".to_vec(),
                    }],
                    publish_options: LocalTreePublishOptions::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();
        let retained = match operation.wait_outcome().unwrap() {
            OperationOutcome::Failed(LocalStagedTreePublishError::Write { cause, stage }) => {
                assert_eq!(cause.kind(), crate::LocalFileErrorKind::Io);
                assert_eq!(cause.effect_state(), Some(crate::error::LocalFileEffectState::Applied));
                stage
            }
            outcome => panic!("expected native stage observation failure, got {outcome:?}"),
        };
        let staged_file = directory.path().join(retained.relative_name()).join("payload");
        assert_eq!(std::fs::read(staged_file).unwrap(), b"native evidence");
        let facts = observer.snapshot();
        assert_eq!(facts.modified_count, 1);
        assert_eq!(facts.modified_bytes, b"native evidence".len() as u64);
        assert!(!facts.range_unknown);
        let settlement = operation.wait_settlement().unwrap();
        assert_eq!(settlement.effects.len(), 1);
        assert_eq!(settlement.effects[0].fact, qubit_operation::EffectFact::Known);
        retained.cleanup().unwrap();
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn test_staged_publish_indeterminate_records_no_known_effect_count() {
        use crate::operation::publish::LocalStagedTreePublishError;
        use crate::test_support::install_test_fault_shared_for_path;

        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::rooted(directory.path()).unwrap(),
            executor,
            None,
        );
        let target = directory.path().join("indeterminate-tree");
        let fault = install_test_fault_shared_for_path("rooted-rename-indeterminate", &target).unwrap();
        let (mut operation, observer) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                LocalStagedTreePublishRequest {
                    parent: PathBuf::from("."),
                    name: "indeterminate-tree".into(),
                    stage_options: LocalTempDirectoryOptions::new(),
                    files: vec![LocalStagedTreeFile {
                        path: PathBuf::from("payload"),
                        bytes: b"staged bytes".to_vec(),
                    }],
                    publish_options: LocalTreePublishOptions::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();
        match operation.wait_outcome().unwrap() {
            OperationOutcome::Failed(LocalStagedTreePublishError::Publish(error)) => {
                assert_eq!(error.publication(), crate::outcome::LocalTreePublication::Indeterminate);
            }
            outcome => panic!("expected indeterminate tree publication, got {outcome:?}"),
        }
        drop(fault);
        let facts = observer.snapshot();
        assert_eq!(facts.modified_count, 1); // staged file is a confirmed change
        assert_eq!(facts.modified_bytes, b"staged bytes".len() as u64);
        assert_eq!(facts.publication, LocalPublicationState::Unknown);
        assert!(facts.range_unknown);
        let settlement = operation.wait_settlement().unwrap();
        assert_eq!(settlement.effects.len(), 2);
        assert_eq!(settlement.effects[0].fact, qubit_operation::EffectFact::Known);
        assert_eq!(settlement.effects[1].fact, qubit_operation::EffectFact::Unknown);
    }

    #[test]
    fn test_staged_tree_publish_preserves_existing_destination() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let destination = directory.path().join("existing-tree");
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(destination.join("original"), b"keep me").unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                LocalStagedTreePublishRequest {
                    parent: PathBuf::from("."),
                    name: "existing-tree".into(),
                    stage_options: LocalTempDirectoryOptions::new(),
                    files: vec![LocalStagedTreeFile {
                        path: PathBuf::from("replacement"),
                        bytes: b"must not publish".to_vec(),
                    }],
                    publish_options: LocalTreePublishOptions::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(operation.wait_outcome().unwrap(), OperationOutcome::Failed(_)));
        assert_eq!(std::fs::read(destination.join("original")).unwrap(), b"keep me");
        assert!(!destination.join("replacement").exists());
        assert_eq!(observer.snapshot().publication, LocalPublicationState::NotPublished);
    }

    #[test]
    fn test_staged_tree_publish_rejects_parent_traversal_entry() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                LocalStagedTreePublishRequest {
                    parent: PathBuf::from("."),
                    name: "tree".into(),
                    stage_options: LocalTempDirectoryOptions::new(),
                    files: vec![LocalStagedTreeFile {
                        path: PathBuf::from("../outside"),
                        bytes: b"must remain staged".to_vec(),
                    }],
                    publish_options: LocalTreePublishOptions::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(operation.wait_outcome().unwrap(), OperationOutcome::Failed(_)));
        assert!(!directory.path().join("tree").exists());
        assert!(!directory.path().join("outside").exists());
        assert_eq!(observer.snapshot().publication, LocalPublicationState::NotPublished);
    }

    #[test]
    fn test_staged_tree_publish_reports_missing_parent_without_publishing() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let missing_parent = directory.path().join("missing-parent");
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let (mut operation, observer) = filesystem
            .submit_staged_tree_publish(
                &manager,
                Default::default(),
                LocalStagedTreePublishRequest {
                    parent: missing_parent.clone(),
                    name: "tree".into(),
                    stage_options: LocalTempDirectoryOptions::new(),
                    files: vec![LocalStagedTreeFile {
                        path: PathBuf::from("item"),
                        bytes: b"must not publish".to_vec(),
                    }],
                    publish_options: LocalTreePublishOptions::new(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(operation.wait_outcome().unwrap(), OperationOutcome::Failed(_)));
        assert!(!missing_parent.exists());
        assert_eq!(observer.snapshot().publication, LocalPublicationState::NotPublished);
    }

    #[test]
    fn test_staged_tree_publish_rejects_disk_limit_before_submission() {
        let directory = crate::test_fixture_tempdir().unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path());
        let request = LocalStagedTreePublishRequest {
            parent: PathBuf::from("."),
            name: "limited-tree".into(),
            stage_options: LocalTempDirectoryOptions::new(),
            files: vec![LocalStagedTreeFile {
                path: PathBuf::from("item"),
                bytes: b"payload".to_vec(),
            }],
            publish_options: LocalTreePublishOptions::new(),
        };

        let submission = filesystem.submit_staged_tree_publish(
            &manager,
            Default::default(),
            request,
            LocalOperationOptions {
                max_disk_bytes: Some(1),
                ..LocalOperationOptions::default()
            },
        );
        let rejected = match submission {
            Err(error) => error,
            Ok(_) => panic!("disk limit below the staged payload must reject submission"),
        };

        assert_eq!(
            rejected.rejection(),
            crate::operation::LocalSubmitRejection::CapacityExceeded
        );
        assert!(!directory.path().join("limited-tree").exists());
    }

    #[cfg(feature = "digest")]
    #[test]
    fn test_relative_conditional_writer_commit_publishes_under_captured_host_base() {
        use sha2::Sha256;

        let directory = crate::test_fixture_tempdir().unwrap();
        let host_base = std::fs::canonicalize(directory.path()).unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, &host_base)
            .with_symlink_policy(crate::policy::LocalSymlinkPolicy::Reject)
            .unwrap();
        let (mut operation, observer) = filesystem
            .submit_conditional_writer_commit::<Sha256>(
                &manager,
                Default::default(),
                LocalConditionalWriterCommitRequest {
                    path: PathBuf::from("conditional"),
                    precondition: LocalWritePrecondition::Absent,
                    options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                    bytes: b"relative conditional".to_vec(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(
            operation.wait_outcome().unwrap(),
            OperationOutcome::Succeeded(_)
        ));
        assert_eq!(
            std::fs::read(host_base.join("conditional")).unwrap(),
            b"relative conditional"
        );
        assert_eq!(observer.snapshot().publication, LocalPublicationState::Published);
    }

    #[cfg(feature = "digest")]
    #[test]
    fn test_conditional_writer_rejects_absent_precondition_when_destination_exists() {
        use sha2::Sha512;

        let directory = crate::test_fixture_tempdir().unwrap();
        let destination = directory.path().join("already-present");
        std::fs::write(&destination, b"original").unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let filesystem = filesystem(&manager, directory.path())
            .with_symlink_policy(crate::policy::LocalSymlinkPolicy::Reject)
            .unwrap();
        let (mut operation, observer) = filesystem
            .submit_conditional_writer_commit::<Sha512>(
                &manager,
                Default::default(),
                LocalConditionalWriterCommitRequest {
                    path: PathBuf::from("already-present"),
                    precondition: LocalWritePrecondition::Absent,
                    options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                    bytes: b"replacement".to_vec(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(operation.wait_outcome().unwrap(), OperationOutcome::Failed(_)));
        assert_eq!(std::fs::read(destination).unwrap(), b"original");
        assert_eq!(observer.snapshot().publication, LocalPublicationState::NotPublished);
    }

    #[cfg(all(feature = "digest", feature = "test-support", unix))]
    #[test]
    fn test_indeterminate_conditional_publish_records_no_confirmed_modification() {
        use sha2::Digest;
        use sha2::Sha256;

        use crate::test_support::TestConditionalHooks;
        use crate::test_support::TestConditionalPoint;

        let directory = crate::test_fixture_tempdir().unwrap();
        let host_base = std::fs::canonicalize(directory.path()).unwrap();
        let destination = host_base.join("conditional-indeterminate");
        let external = host_base.join("conditional-external");
        let displaced = host_base.join("conditional-displaced");
        std::fs::write(&destination, b"original").unwrap();
        std::fs::write(&external, b"outside").unwrap();

        let destination_in_hook = destination.clone();
        let external_in_hook = external.clone();
        let displaced_in_hook = displaced.clone();
        let hooks = TestConditionalHooks::once(TestConditionalPoint::AfterPrecheck, move || {
            std::fs::rename(&destination_in_hook, &displaced_in_hook)?;
            std::os::unix::fs::symlink(&external_in_hook, &destination_in_hook)
        });
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host()
                .unwrap()
                .with_conditional_test_hooks(hooks),
            executor,
            Some(host_base),
        )
        .with_symlink_policy(crate::policy::LocalSymlinkPolicy::Reject)
        .unwrap();
        let (mut operation, observer) = filesystem
            .submit_conditional_writer_commit::<Sha256>(
                &manager,
                Default::default(),
                LocalConditionalWriterCommitRequest {
                    path: PathBuf::from("conditional-indeterminate"),
                    precondition: LocalWritePrecondition::Content(Sha256::digest(b"original")),
                    options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                    bytes: b"candidate".to_vec(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        assert!(matches!(operation.wait_outcome().unwrap(), OperationOutcome::Failed(_)));
        assert_eq!(observer.snapshot().publication, LocalPublicationState::Unknown);
        assert_eq!(observer.snapshot().modified_count, 0);
        assert_eq!(observer.snapshot().modified_bytes, 0);
        assert!(observer.snapshot().range_unknown);
    }

    #[cfg(feature = "test-support")]
    #[cfg(feature = "digest")]
    #[cfg(unix)]
    #[test]
    fn test_managed_conditional_write_error_aborts_candidate_and_preserves_destination() {
        use sha2::Digest;
        use sha2::Sha256;

        use crate::test_support::TestConditionalHooks;
        use crate::test_support::TestConditionalPoint;

        let directory = crate::test_fixture_tempdir().unwrap();
        let host_base = std::fs::canonicalize(directory.path()).unwrap();
        let destination = host_base.join("conditional-write-error");
        std::fs::write(&destination, b"original").unwrap();
        let manager = OperationManager::new(ManagerOptions::default()).unwrap();
        let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).unwrap();
        let filesystem = AsyncLocalFileSystem::new(
            crate::LocalFileSystem::host()
                .unwrap()
                .with_conditional_test_hooks(TestConditionalHooks::once(TestConditionalPoint::BeforeWrite, || {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "injected write failure",
                    ))
                })),
            executor,
            Some(host_base),
        )
        .with_symlink_policy(crate::policy::LocalSymlinkPolicy::Reject)
        .unwrap();
        let (mut operation, observer) = filesystem
            .submit_conditional_writer_commit::<Sha256>(
                &manager,
                Default::default(),
                LocalConditionalWriterCommitRequest {
                    path: PathBuf::from("conditional-write-error"),
                    precondition: LocalWritePrecondition::Content(Sha256::digest(b"original")),
                    options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
                    bytes: b"replacement".to_vec(),
                },
                LocalOperationOptions::default(),
            )
            .unwrap();

        match operation.wait_outcome().unwrap() {
            OperationOutcome::Failed(crate::LocalConditionalWriterCommandError::Write {
                cause,
                cleanup_error: None,
                recovery_resource: None,
                retryable_writer: None,
            }) => {
                assert_eq!(cause.operation(), crate::LocalFileOperation::Commit);
                assert_eq!(cause.kind(), crate::LocalFileErrorKind::PermissionDenied);
            }
            other => panic!("expected managed conditional write failure, got {other:?}"),
        }
        assert_eq!(std::fs::read(destination).unwrap(), b"original");
        assert_eq!(observer.snapshot().publication, LocalPublicationState::NotPublished);
    }
}
