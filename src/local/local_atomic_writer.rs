// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Streaming durable atomic file replacement.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

use qubit_io::Output;

use super::internal::AtomicInstallRecovery;
use super::internal::LocalAtomicPublicationMode;
#[cfg(unix)]
use super::internal::OpenedAtomicDestination;
use super::internal::StagedFile;
use super::internal::absolute_path;
use super::internal::add_path_context;
use super::internal::commit_recoverably;
use super::internal::create_temp_file_in_dir;
use super::internal::ensure_parent_path_with_sync_dirs_and_progress;
use super::internal::install_atomic_file;
#[cfg(unix)]
use super::internal::open_atomic_destination;
use super::internal::parent_dir_for;
#[cfg(unix)]
use super::internal::preserve_atomic_metadata;
use super::internal::recover_atomic_install_error;
use super::internal::sync_parent_dir;
use super::internal::synchronize_staging_file;
#[cfg(feature = "test-support")]
use super::internal::test_support;
#[cfg(unix)]
use super::internal::verify_atomic_destination_identity;
use crate::LocalAtomicCommitError;
use crate::LocalAtomicDestinationState;
use crate::LocalAtomicWriteError;
use crate::LocalAtomicWriteOptions;
use crate::LocalAtomicWriteStage;
use crate::LocalDurabilityRequirement;
#[cfg(feature = "test-support")]
use crate::local::test_fault_error;
use crate::options::LocalWriteMetadataPolicy;
use crate::policy::LocalFileSyncRequirement;
#[cfg(windows)]
use crate::rooted::EntryKind;
#[cfg(windows)]
use crate::rooted::Metadata;
#[cfg(test)]
use crate::tests::native_io_fault_tests::NativeIoPoint;
#[cfg(test)]
use crate::tests::native_io_fault_tests::check as check_native_io_fault;
use crate::vectored::byte_slices;
use crate::writer::internal::LocalCommitSyncObserver;
use crate::writer::internal::LocalCommitSyncOutcome;

/// Default suffix used by atomic-write temporary files.
const ATOMIC_WRITE_TEMP_SUFFIX: &str = ".tmp";

/// Prefix used by atomic-write temporary files.
const ATOMIC_WRITE_TEMP_PREFIX: &str = ".atomic-write-";

/// A streaming same-directory atomic file writer.
///
/// Bytes written through [`qubit_io::Output`] remain in a private staging file
/// until commit installs them. A later synchronization failure can report an
/// error after publication. Before installation, [`Self::abort`] or dropping
/// the writer leaves the destination unchanged and attempts staging cleanup.
/// This API does not implement [`std::io::Seek`]. A relative destination
/// is bound to the process current directory when the writer is created, so
/// later current-directory changes do not redirect commit or cleanup
/// operations.
///
/// The destination must be absent or a regular file when this writer is
/// created, except that internal copy options can allow replacement of a final
/// symbolic-link entry. Directories, sockets, FIFOs, devices, and other special
/// files are rejected. Commit observes the current regular destination and
/// rechecks its identity before replacement. `PreserveExisting` opens and
/// copies strict Unix metadata, or uses Windows `ReplaceFileW` metadata
/// merging. `UseStaging` retains staging metadata and does not require old
/// content read access; Windows uses native replacement without metadata
/// merging. A metadata read, copy, ACL merge, or attribute merge failure aborts
/// the operation instead of silently reducing the protection of the
/// destination. A destination that was absent when this writer began is
/// installed with a native no-replace operation, so a concurrent creator is not
/// overwritten.
///
/// The final inspection and replacement remain separate path-based operations.
/// This writer is therefore not a sandbox boundary against an actor that can
/// replace path entries concurrently. Use [`crate::rooted::Root`] when
/// filesystem containment must be anchored to an opened directory capability.
#[must_use = "atomic writes have no effect unless the writer is committed"]
#[derive(Debug)]
pub(crate) struct LocalAtomicWriter {
    /// Captured filesystem authority used to scope deterministic test gates.
    #[cfg(feature = "test-support")]
    authority_identity: usize,
    /// Controls metadata copying independently of regular-destination identity.
    metadata_policy: LocalWriteMetadataPolicy,
    /// Requested destination path.
    path: PathBuf,
    /// Absolute destination path used by filesystem operations.
    operation_path: PathBuf,
    /// Newly created parent directories that require synchronization.
    parent_dirs_to_sync: Vec<PathBuf>,
    /// Whether a destination entry existed when this writer began.
    destination_existed: bool,
    /// Whether commit must observe and verify an existing regular file.
    destination_is_regular: bool,
    /// Durability requested for this publication.
    durability: LocalDurabilityRequirement,
    /// Requirement for synchronizing staged file contents.
    file_sync: LocalFileSyncRequirement,
    /// Optional limit for retrying a nonblocking destination open.
    #[cfg(unix)]
    open_retry_timeout: Option<Duration>,
    /// Owned same-directory staging file.
    staged_file: StagedFile,
}

impl LocalAtomicWriter {
    /// Reports whether parent preparation created any directory for this writer.
    ///
    /// The result comes from the successful directory-creation calls retained
    /// by this writer and does not inspect the destination path afterward.
    ///
    /// # Returns
    ///
    /// `true` when parent preparation created at least one directory.
    pub(crate) fn created_parent(&self) -> bool {
        !self.parent_dirs_to_sync.is_empty()
    }

    /// Creates a streaming atomic writer for `path`.
    ///
    /// # Parameters
    /// - `path`: Destination path to replace on commit.
    /// - `options`: Parent preparation, publication, durability, and open-retry
    ///   policy, including the internal final-link replacement option.
    ///
    /// # Returns
    /// A writer owning a same-directory staging file.
    ///
    /// # Errors
    /// Returns a structured error when parent preparation, destination
    /// inspection, or staging-file creation fails.
    #[cfg(test)]
    pub(crate) fn new(
        path: &Path,
        options: LocalAtomicWriteOptions,
    ) -> Result<Self, LocalAtomicWriteError> {
        Self::new_with_authority(path, options, 0)
    }

    /// Creates an atomic writer retaining the initiating filesystem identity.
    ///
    /// # Parameters
    ///
    /// * `path` is the destination path for the atomic write.
    /// * `options` configures staging and durability behavior.
    /// * `_authority_identity` identifies the initiating filesystem instance.
    pub(crate) fn new_with_authority(
        path: &Path,
        options: LocalAtomicWriteOptions,
        _authority_identity: usize,
    ) -> Result<Self, LocalAtomicWriteError> {
        let operation_path = with_atomic_context(
            absolute_path(path),
            LocalAtomicWriteStage::PrepareParent,
            path,
            None,
            LocalAtomicDestinationState::Unchanged,
        )?;
        let parent_dirs_to_sync = if options.creates_parent() {
            match ensure_parent_path_with_sync_dirs_and_progress(&operation_path) {
                Ok(paths) => paths,
                Err((source, created)) => {
                    let error = with_atomic_context(
                        Err::<Vec<PathBuf>, _>(source),
                        LocalAtomicWriteStage::PrepareParent,
                        path,
                        None,
                        LocalAtomicDestinationState::Unchanged,
                    )
                    .expect_err("parent preparation returned an error");
                    return Err(error.with_created_parent(!created.is_empty()));
                }
            }
        } else {
            let parent = parent_dir_for(&operation_path);
            let metadata = with_atomic_context(
                fs::metadata(parent),
                LocalAtomicWriteStage::PrepareParent,
                path,
                None,
                LocalAtomicDestinationState::Unchanged,
            )?;
            if !metadata.is_dir() {
                return Err(LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::PrepareParent,
                    path.to_path_buf(),
                    None,
                    LocalAtomicDestinationState::Unchanged,
                    io::Error::new(
                        ErrorKind::NotADirectory,
                        "atomic write parent must be a directory",
                    ),
                ));
            }
            Vec::new()
        };
        let (destination_existed, destination_is_regular) =
            if options.publication_mode() == LocalAtomicPublicationMode::CreateNew {
                match fs::symlink_metadata(&operation_path) {
                    Ok(_) => {
                        return Err(LocalAtomicWriteError::new(
                            LocalAtomicWriteStage::InspectDestination,
                            path.to_path_buf(),
                            None,
                            LocalAtomicDestinationState::Unchanged,
                            io::Error::new(
                                ErrorKind::AlreadyExists,
                                "atomic create-new destination already exists",
                            ),
                        )
                        .with_created_parent(!parent_dirs_to_sync.is_empty()));
                    }
                    Err(error) if error.kind() == ErrorKind::NotFound => (false, false),
                    Err(error) => {
                        return Err(LocalAtomicWriteError::new(
                            LocalAtomicWriteStage::InspectDestination,
                            path.to_path_buf(),
                            None,
                            LocalAtomicDestinationState::Unchanged,
                            error,
                        )
                        .with_created_parent(!parent_dirs_to_sync.is_empty()));
                    }
                }
            } else {
                with_atomic_context(
                    existing_file_metadata(&operation_path, options.replaces_target_symlink()),
                    LocalAtomicWriteStage::InspectDestination,
                    path,
                    None,
                    LocalAtomicDestinationState::Unchanged,
                )
                .map_err(|error| error.with_created_parent(!parent_dirs_to_sync.is_empty()))?
            };
        let parent = parent_dir_for(&operation_path);
        let (temp_path, file) = with_atomic_context(
            create_temp_file_in_dir(
                parent,
                Some(ATOMIC_WRITE_TEMP_PREFIX),
                Some(ATOMIC_WRITE_TEMP_SUFFIX),
                None,
            ),
            LocalAtomicWriteStage::CreateTemporaryFile,
            path,
            None,
            LocalAtomicDestinationState::Unchanged,
        )
        .map_err(|error| error.with_created_parent(!parent_dirs_to_sync.is_empty()))?;
        Ok(Self {
            #[cfg(feature = "test-support")]
            authority_identity: _authority_identity,
            path: path.to_path_buf(),
            operation_path,
            parent_dirs_to_sync,
            destination_existed,
            destination_is_regular,
            metadata_policy: options.metadata_policy(),
            durability: options.durability(),
            file_sync: options.file_sync(),
            #[cfg(unix)]
            open_retry_timeout: options.open_retry_timeout(),
            staged_file: StagedFile::new(temp_path, file),
        })
    }

    /// Attempts to commit and reports whether requested durability completed.
    ///
    /// # Returns
    ///
    /// `true` only when both staging data and the destination namespace were
    /// synchronized. Preferred durability may return `false` after publication.
    ///
    /// # Errors
    ///
    /// Returns a recoverable error when publication did not begin, or a
    /// terminal error after destination state may have changed.
    #[allow(dead_code)]
    pub(crate) fn commit_recoverable_with_durability(
        self,
    ) -> Result<bool, LocalAtomicCommitError<Self>> {
        self.commit_recoverable_with_sync(None)
            .map(|outcome| outcome.durable)
    }

    /// Commits the staged file and reports synchronization observations.
    ///
    /// The observer, when present, receives synchronization events as they
    /// occur. This method takes ownership of the writer; a recoverable failure
    /// retains it in the returned error.
    ///
    /// # Parameters
    /// - `observer`: Optional receiver for file and parent-directory sync
    ///   events.
    ///
    /// # Returns
    /// The commit outcome, including whether requested durability completed.
    ///
    /// # Errors
    /// Returns the writer with a recoverable error when publication did not
    /// begin, or a terminal error when destination state may have changed.
    pub(crate) fn commit_recoverable_with_sync(
        self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<LocalCommitSyncOutcome, LocalAtomicCommitError<Self>> {
        commit_recoverably(
            self,
            |writer| writer.commit_attempt(observer),
            |writer| writer.staged_file.is_open(),
        )
    }

    /// Aborts the staged replacement and removes its temporary file.
    ///
    /// The destination remains unchanged. If explicit cleanup fails, the
    /// caller can retry; the internal guard attempts cleanup again on drop.
    ///
    /// # Returns
    /// `Ok(())` when the temporary file is removed.
    ///
    /// # Errors
    /// Returns a structured cleanup error when the temporary file cannot be
    /// removed.
    pub(crate) fn abort(&mut self) -> Result<(), LocalAtomicWriteError> {
        let temporary_path = self.staged_file.path().to_path_buf();
        match self.staged_file.cleanup() {
            Ok(()) => Ok(()),
            Err(source) => Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::CleanupTemporaryFile,
                self.path.clone(),
                Some(temporary_path),
                LocalAtomicDestinationState::Unchanged,
                source,
            )),
        }
    }

    /// Runs one commit attempt without consuming recoverable staging state.
    ///
    /// # Parameters
    /// - `observer`: Optional receiver for synchronization events.
    ///
    /// # Returns
    /// The observed synchronization outcome for this commit attempt.
    ///
    /// # Errors
    ///
    /// Returns the structured commit failure. Errors raised before installation
    /// leave the staging handle open for the public recoverable commit API.
    fn commit_attempt(
        &mut self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<LocalCommitSyncOutcome, LocalAtomicWriteError> {
        #[cfg(unix)]
        let destination = self.open_destination_for_commit()?;
        #[cfg(unix)]
        self.apply_destination_metadata(destination.as_ref())?;
        #[cfg(not(any(unix, windows)))]
        self.reject_unsupported_metadata_preservation()?;
        #[cfg(windows)]
        let windows_destination = if self.destination_is_regular {
            Some(with_atomic_context(
                observe_windows_atomic_destination(&self.operation_path),
                LocalAtomicWriteStage::ReadDestinationMetadata,
                &self.path,
                Some(self.staged_file.path().to_path_buf()),
                LocalAtomicDestinationState::Unchanged,
            )?)
        } else {
            None
        };
        let file_synced = self.sync_temporary_file(observer)?;
        #[cfg(unix)]
        self.verify_destination_for_commit(destination.as_ref())?;
        #[cfg(not(unix))]
        self.verify_non_unix_destination_for_commit()?;
        #[cfg(windows)]
        if let Some((_handle, observed)) = windows_destination.as_ref() {
            let (_current_handle, current) = with_atomic_context(
                observe_windows_atomic_destination(&self.operation_path),
                LocalAtomicWriteStage::ReplaceDestination,
                &self.path,
                Some(self.staged_file.path().to_path_buf()),
                LocalAtomicDestinationState::Unchanged,
            )?;
            if !observed.is_same_file(&current) {
                return Err(LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::ReplaceDestination,
                    self.path.clone(),
                    Some(self.staged_file.path().to_path_buf()),
                    LocalAtomicDestinationState::Unchanged,
                    io::Error::new(
                        ErrorKind::InvalidInput,
                        "atomic write destination changed before replacement",
                    ),
                ));
            }
        }
        // Keep the observation alive through the identity check, then release
        // it before path-based replacement of the old Windows directory entry.
        #[cfg(windows)]
        drop(windows_destination);
        let parent_durable = self.install_and_sync_parent(observer)?;
        let durable = self.durability != LocalDurabilityRequirement::NotRequired
            && file_synced
            && parent_durable;
        Ok(LocalCommitSyncOutcome {
            durable,
            file_synced,
        })
    }

    /// Observes commit-time destination identity and optional metadata.
    ///
    /// # Returns
    ///
    /// The observed regular destination, with a readable handle only for
    /// `PreserveExisting`,
    /// or `None` for a new entry or an allowed final-link replacement.
    ///
    /// # Errors
    ///
    /// Returns a structured metadata-stage error when the destination cannot
    /// be opened or disappeared before commit. The staging writer remains
    /// available for retry or explicit abort.
    #[cfg(unix)]
    fn open_destination_for_commit(
        &mut self,
    ) -> Result<Option<OpenedAtomicDestination>, LocalAtomicWriteError> {
        if !self.destination_is_regular {
            return Ok(None);
        }
        let temporary_path = Some(self.staged_file.path().to_path_buf());
        let opened = with_atomic_context(
            open_atomic_destination(
                &self.operation_path,
                self.open_retry_timeout,
                self.metadata_policy,
            ),
            LocalAtomicWriteStage::ReadDestinationMetadata,
            &self.path,
            temporary_path,
            LocalAtomicDestinationState::Unchanged,
        )?;
        match opened {
            Some(destination) => Ok(Some(destination)),
            None => Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ReadDestinationMetadata,
                self.path.clone(),
                Some(self.staged_file.path().to_path_buf()),
                LocalAtomicDestinationState::Missing,
                io::Error::new(ErrorKind::NotFound, "atomic write destination disappeared"),
            )),
        }
    }

    /// Copies strict metadata from an opened destination to staging.
    ///
    /// # Parameters
    ///
    /// * `destination` - Observed destination, or `None` for a new file.
    ///
    /// # Returns
    /// `Ok(())` when metadata copying is unnecessary or succeeds.
    ///
    /// # Errors
    ///
    /// Returns a structured metadata-application error while retaining staging
    /// when platform metadata cannot be preserved.
    #[cfg(unix)]
    fn apply_destination_metadata(
        &mut self,
        destination: Option<&OpenedAtomicDestination>,
    ) -> Result<(), LocalAtomicWriteError> {
        let Some(destination) = destination else {
            return Ok(());
        };
        let Some(file) = destination.file() else {
            return Ok(());
        };
        let result = preserve_atomic_metadata(file, self.staged_file.file());
        with_atomic_context(
            result,
            LocalAtomicWriteStage::ApplyDestinationMetadata,
            &self.path,
            Some(self.staged_file.path().to_path_buf()),
            LocalAtomicDestinationState::Unchanged,
        )
    }

    /// Rejects an existing destination without strict metadata support.
    ///
    /// # Returns
    /// `Ok(())` when there is no existing destination to preserve.
    ///
    /// # Errors
    ///
    /// Returns a structured unsupported metadata-application error while
    /// retaining staging when the destination already exists.
    #[cfg(not(any(unix, windows)))]
    fn reject_unsupported_metadata_preservation(&mut self) -> Result<(), LocalAtomicWriteError> {
        if !self.destination_is_regular {
            return Ok(());
        }
        with_atomic_context(
            Err(io::Error::new(
                ErrorKind::Unsupported,
                "strict atomic metadata preservation is unsupported on this target",
            )),
            LocalAtomicWriteStage::ApplyDestinationMetadata,
            &self.path,
            Some(self.staged_file.path().to_path_buf()),
            LocalAtomicDestinationState::Unchanged,
        )
    }

    /// Synchronizes staged contents and metadata before installation.
    ///
    /// # Parameters
    /// - `observer`: Optional receiver for the staging-file sync event.
    ///
    /// # Returns
    /// `true` when the requested staging-file synchronization completed;
    /// otherwise `false` when synchronization was not requested or was
    /// optional and unavailable.
    ///
    /// # Errors
    ///
    /// Returns a structured staging synchronization error while retaining
    /// staging when the native synchronization fails.
    fn sync_temporary_file(
        &mut self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<bool, LocalAtomicWriteError> {
        synchronize_staging_file(
            self.staged_file.file(),
            self.durability,
            self.file_sync,
            observer,
            |result| {
                with_atomic_context(
                    result,
                    LocalAtomicWriteStage::SyncTemporaryFile,
                    &self.path,
                    Some(self.staged_file.path().to_path_buf()),
                    LocalAtomicDestinationState::Unchanged,
                )
            },
        )
    }

    /// Verifies that the observed destination still names the final entry.
    ///
    /// # Parameters
    ///
    /// * `destination` - Observed destination, or `None` for a new file.
    ///
    /// # Returns
    /// `Ok(())` when the observed destination still has the same identity.
    ///
    /// # Errors
    ///
    /// Returns the structured namespace-race error produced by the identity
    /// verifier while retaining staging for retry or explicit abort.
    #[cfg(unix)]
    #[inline]
    fn verify_destination_for_commit(
        &mut self,
        destination: Option<&OpenedAtomicDestination>,
    ) -> Result<(), LocalAtomicWriteError> {
        let Some(destination) = destination else {
            return Ok(());
        };
        verify_atomic_destination_identity(
            &self.operation_path,
            destination,
            &self.path,
            self.staged_file.path(),
        )
    }

    /// Verifies that an existing non-Unix destination remains present.
    ///
    /// # Returns
    /// `Ok(())` when the destination still satisfies the observed presence
    /// contract.
    ///
    /// # Errors
    ///
    /// Returns a structured replacement-stage error when destination
    /// inspection fails or the destination disappeared before installation.
    #[cfg(not(unix))]
    fn verify_non_unix_destination_for_commit(&mut self) -> Result<(), LocalAtomicWriteError> {
        if !self.destination_existed {
            return Ok(());
        }
        let exists = if self.destination_is_regular {
            let (exists, _metadata_preservation_required) = with_atomic_context(
                existing_file_metadata(&self.operation_path, false),
                LocalAtomicWriteStage::ReplaceDestination,
                &self.path,
                Some(self.staged_file.path().to_path_buf()),
                LocalAtomicDestinationState::Unchanged,
            )?;
            exists
        } else {
            with_atomic_context(
                fs::symlink_metadata(&self.operation_path).map(|_| true),
                LocalAtomicWriteStage::ReplaceDestination,
                &self.path,
                Some(self.staged_file.path().to_path_buf()),
                LocalAtomicDestinationState::Unchanged,
            )?
        };
        if !exists {
            return Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ReplaceDestination,
                self.path.clone(),
                Some(self.staged_file.path().to_path_buf()),
                LocalAtomicDestinationState::Missing,
                io::Error::new(ErrorKind::NotFound, "atomic write destination disappeared"),
            ));
        }
        Ok(())
    }

    /// Installs staging and synchronizes the destination parent chain.
    ///
    /// # Parameters
    /// - `observer`: Optional receiver for the parent-directory sync event.
    ///
    /// # Returns
    /// Whether the parent chain was synchronized when durability was requested.
    ///
    /// # Errors
    ///
    /// Returns the structured installation or recovery error, or a parent
    /// synchronization error after the destination has been replaced.
    fn install_and_sync_parent(
        &mut self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<bool, LocalAtomicWriteError> {
        self.staged_file.close();
        let install_result = install_atomic_file(
            self.staged_file.path(),
            &self.operation_path,
            self.destination_existed,
            self.metadata_policy,
        );
        if let Err((source, destination_state, staging_state)) = install_result {
            return recover_atomic_install_error(
                AtomicInstallRecovery {
                    path: &self.path,
                    temporary_path: self.staged_file.path().to_path_buf(),
                    source,
                    destination_state,
                    staging_state,
                },
                &mut self.staged_file,
                self.durability,
                StagedFile::cleanup,
                |staged_file: &mut StagedFile| {
                    staged_file.close();
                    staged_file.disarm();
                },
                |_: &StagedFile| {
                    sync_atomic_parent_chain_observed(
                        &self.operation_path,
                        &self.parent_dirs_to_sync,
                        observer,
                    )
                },
            );
        }
        #[cfg(feature = "test-support")]
        crate::test_support::hit_test_gate_for_authority_path(
            "atomic-writer-after-install-before-parent-sync",
            self.authority_identity,
            &self.operation_path,
        );
        if self.durability == LocalDurabilityRequirement::NotRequired {
            self.staged_file.disarm();
            return Ok(false);
        }
        let temporary_path = self.staged_file.path().to_path_buf();
        self.staged_file.disarm();
        match sync_atomic_parent_chain_observed(
            &self.operation_path,
            &self.parent_dirs_to_sync,
            observer,
        ) {
            Ok(()) => Ok(true),
            Err(_) if self.durability == LocalDurabilityRequirement::Preferred => Ok(false),
            Err(error) => with_atomic_context(
                Err(error),
                LocalAtomicWriteStage::SyncParent,
                &self.path,
                Some(temporary_path),
                LocalAtomicDestinationState::Replaced,
            )
            .map(|()| true),
        }
    }
}

impl LocalAtomicWriter {
    /// Writes bytes from multiple buffers into the private staging file.
    ///
    /// # Parameters
    /// - `buffers`: Ordered byte slices to write.
    ///
    /// # Returns
    /// The number of bytes accepted. A successful write can be short; it does
    /// not roll back bytes accepted before a later error.
    ///
    /// # Errors
    /// Returns an error if vectored input conversion or staging output fails.
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn write_vectored(&mut self, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
        let slices = byte_slices(buffers)?;
        Output::write_vectored(self, &slices)
    }
}

impl Output for LocalAtomicWriter {
    /// The byte type accepted by this writer.
    type Item = u8;

    /// Writes from the supplied byte slices into the staging file.
    ///
    /// # Parameters
    /// - `buffers`: Ordered byte slices to write.
    ///
    /// # Returns
    /// The number of bytes accepted from the requested range. A successful
    /// call may be short and leaves any accepted prefix in staging.
    ///
    /// # Errors
    /// Returns an error when the staging file cannot accept the bytes.
    fn write_vectored(&mut self, buffers: &[&[u8]]) -> io::Result<usize> {
        Output::write_vectored(self.staged_file.file_mut(), buffers)
    }

    /// Writes a range of `input` into the staging file without checking bounds.
    ///
    /// # Parameters
    /// - `input`: Source byte slice.
    /// - `index`: First byte to write.
    /// - `count`: Number of bytes to write.
    ///
    /// # Returns
    /// The number of bytes accepted from the requested range. A successful
    /// call can be short and leaves any accepted prefix in staging.
    ///
    /// # Errors
    /// Returns an error when the staging file cannot accept the bytes.
    ///
    /// # Safety
    /// `index + count` must not overflow and must be within `input`.
    unsafe fn write_unchecked(
        &mut self,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> io::Result<usize> {
        #[cfg(test)]
        check_native_io_fault(NativeIoPoint::FileWrite)?;
        Output::write(self.staged_file.file_mut(), &input[index..index + count])
    }

    /// Flushes userspace data into the private staging file.
    ///
    /// # Returns
    /// `Ok(())` after the staging file's userspace buffer is flushed.
    ///
    /// # Errors
    /// Returns the staging file's flush error.
    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        Output::flush(self.staged_file.file_mut())
    }
}

/// Adds atomic-write context to a native I/O result.
///
/// # Type Parameters
/// - `T`: Successful value preserved from the native result.
///
/// # Parameters
/// - `result`: Native operation result to contextualize.
/// - `stage`: Atomic-write stage associated with the operation.
/// - `path`: User-visible destination path.
/// - `temporary_path`: Optional staging path associated with the operation.
/// - `destination_state`: Destination state known when the error occurred.
///
/// # Returns
/// The successful value, or a structured error retaining the supplied context.
///
/// # Errors
/// Returns a contextualized atomic-write error when the native operation fails.
#[inline]
fn with_atomic_context<T>(
    result: io::Result<T>,
    stage: LocalAtomicWriteStage,
    path: &Path,
    temporary_path: Option<PathBuf>,
    destination_state: LocalAtomicDestinationState,
) -> Result<T, LocalAtomicWriteError> {
    result.map_err(|source| {
        LocalAtomicWriteError::new(
            stage,
            path.to_path_buf(),
            temporary_path,
            destination_state,
            source,
        )
    })
}

/// Synchronizes the destination and every newly created parent entry.
///
/// # Parameters
/// - `path`: Destination whose containing directory must be synchronized.
/// - `parent_dirs_to_sync`: Newly created ancestor directories, ordered from
///   nearest to farthest from the destination.
///
/// # Returns
/// `Ok(())` after all required directory sync operations complete.
///
/// # Errors
/// Returns the first native synchronization error.
fn sync_atomic_parent_chain(path: &Path, parent_dirs_to_sync: &[PathBuf]) -> io::Result<()> {
    #[cfg(feature = "test-support")]
    if test_support::is_enabled("atomic-install-unlink-recover-sync")
        || test_support::is_enabled("atomic-install-unlink-persistent-sync")
        || test_support::is_enabled("atomic-install-unlink-indeterminate-sync")
    {
        return Err(test_fault_error());
    }
    sync_parent_dir(path)?;
    for directory in parent_dirs_to_sync.iter().rev() {
        #[cfg(feature = "test-support")]
        if test_support::is_enabled("atomic-writer-created-parent-sync") {
            return Err(test_fault_error());
        }
        sync_parent_dir(directory)?;
    }
    Ok(())
}

/// Records a parent-sync event and synchronizes the destination parent chain.
///
/// # Parameters
/// - `path`: Destination whose containing directory must be synchronized.
/// - `parent_dirs_to_sync`: Newly created ancestor directories to synchronize.
/// - `observer`: Optional receiver notified before synchronization begins.
///
/// # Returns
/// `Ok(())` after all required directory sync operations complete.
///
/// # Errors
/// Returns the first native synchronization error.
fn sync_atomic_parent_chain_observed(
    path: &Path,
    parent_dirs_to_sync: &[PathBuf],
    observer: Option<&LocalCommitSyncObserver>,
) -> io::Result<()> {
    if let Some(observer) = observer {
        observer.record_parent_sync();
    }
    sync_atomic_parent_chain(path, parent_dirs_to_sync)
}

/// Returns destination existence and metadata-preservation requirements.
/// A missing entry returns `(false, false)`; a regular file returns
/// `(true, true)`; an allowed final-link replacement returns `(true, false)`.
/// Other kinds return `InvalidInput`, and native inspection failures propagate.
///
/// # Parameters
/// - `path`: Destination entry to inspect without following its final link.
/// - `replace_target_symlink`: Whether a final symbolic-link entry is allowed.
///
/// # Returns
/// A tuple of destination existence and whether existing metadata must be
/// preserved.
///
/// # Errors
/// Returns `InvalidInput` for unsupported entry kinds and propagates inspection
/// errors other than `NotFound`.
fn existing_file_metadata(path: &Path, replace_target_symlink: bool) -> io::Result<(bool, bool)> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok((true, true)),
        Ok(metadata) if replace_target_symlink && metadata.file_type().is_symlink() => {
            Ok((true, false))
        }
        Ok(_) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "atomic write destination must be absent or a regular file",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok((false, false)),
        Err(error) => Err(add_path_context(error, "read destination metadata", path)),
    }
}

/// Opens a Windows entry for attributes only and captures its stable identity.
///
/// Does not follow a final reparse point or require content read access.
/// Returns native open/identity errors, or `InvalidInput` for a non-regular
/// entry. The returned handle pins the observed file through the commit-time
/// check; the subsequent path-based installation still has a check/install
/// race.
///
/// # Parameters
/// - `path`: Windows destination entry to observe.
///
/// # Returns
/// The opened entry handle and its stable metadata identity.
///
/// # Errors
/// Returns native open/identity errors, or `InvalidInput` for non-regular
/// entries.
#[cfg(windows)]
fn observe_windows_atomic_destination(path: &Path) -> io::Result<(fs::File, Metadata)> {
    use std::os::windows::fs::OpenOptionsExt;

    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_WRITE;
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_DELETE | FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let metadata = Metadata::from_open_file(&file)?;
    if metadata.kind() != EntryKind::File {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "atomic destination must remain a regular file",
        ));
    }
    Ok((file, metadata))
}
