// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Streaming descriptor-relative atomic file replacement.

#[cfg(unix)]
use std::ffi::CString;
#[cfg(any(unix, windows))]
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

use qubit_io::Output;

#[cfg(unix)]
use super::internal::AtomicInstallRecovery;
#[cfg(any(unix, windows))]
use super::internal::LocalAtomicPublicationMode;
#[cfg(unix)]
use super::internal::OpenedAtomicDestination;
#[cfg(unix)]
use super::internal::RootedParentMode;
#[cfg(unix)]
use super::internal::RootedStagedFile;
#[cfg(windows)]
use super::internal::WindowsRootedStagedFile;
use super::internal::commit_recoverably;
#[cfg(unix)]
use super::internal::create_rooted_staged_file;
use super::internal::finalize_failed_commit;
#[cfg(unix)]
use super::internal::inspect_rooted_atomic_destination;
#[cfg(unix)]
use super::internal::install_rooted_atomic_file;
#[cfg(unix)]
use super::internal::open_rooted_atomic_destination;
#[cfg(unix)]
use super::internal::open_rooted_parent;
#[cfg(unix)]
use super::internal::preserve_atomic_metadata;
#[cfg(unix)]
use super::internal::recover_atomic_install_error;
#[cfg(unix)]
use super::internal::synchronize_staging_file;
#[cfg(unix)]
use super::internal::verify_rooted_atomic_destination_identity;
use super::local_root_atomic_writer_support::map_atomic_error;
#[cfg(unix)]
use super::local_root_atomic_writer_support::sync_rooted_parent_chain;
#[cfg(not(unix))]
use super::local_root_atomic_writer_support::unsupported_atomic_error;
#[cfg(windows)]
use super::open_rooted_native_writer;
#[cfg(windows)]
use super::read_rooted_symlink_metadata;
#[cfg(windows)]
use super::rename_rooted_entry;
#[cfg(windows)]
use super::try_random_file_name;
use crate::LocalAtomicCommitError;
use crate::LocalAtomicDestinationState;
use crate::LocalAtomicWriteError;
#[cfg(any(unix, windows))]
use crate::LocalAtomicWriteOptions;
use crate::LocalAtomicWriteStage;
use crate::LocalDurabilityRequirement;
#[cfg(any(unix, windows))]
use crate::LocalRelativePath;
use crate::options::LocalWriteMetadataPolicy;
use crate::policy::LocalFileSyncRequirement;
#[cfg(windows)]
use crate::write::Mode as WriteMode;
#[cfg(windows)]
use crate::write::OpenOptions as WriteOpenOptions;
use crate::writer::internal::LocalCommitSyncObserver;
use crate::writer::internal::LocalCommitSyncOutcome;

#[cfg(all(test, windows))]
mod windows_diagnostic_tests;

/// Synchronizes the rooted parent chain after recording the commit observer
/// event.
///
/// # Parameters
///
/// * `parent` - Open descriptor for the destination parent directory.
/// * `parent_dirs_to_sync` - Newly created ancestor directories, synchronized
///   from the closest parent toward the root.
/// * `observer` - Optional observer notified before synchronization begins.
///
/// # Returns
///
/// `Ok(())` when the destination parent and tracked ancestor directories sync.
///
/// # Errors
///
/// Returns the first native directory synchronization error.
#[cfg(unix)]
fn sync_rooted_parent_chain_observed(
    parent: &File,
    parent_dirs_to_sync: &[File],
    observer: Option<&LocalCommitSyncObserver>,
) -> io::Result<()> {
    if let Some(observer) = observer {
        observer.record_parent_sync();
    }
    sync_rooted_parent_chain(parent, parent_dirs_to_sync)
}

/// A streaming atomic writer contained by an open [`crate::rooted::Root`].
///
/// Staging, replacement, synchronization, and cleanup use the destination
/// parent descriptor on Unix and rooted handles on Windows. No diagnostic path
/// is reused as authority, and no underlying file or directory handle is
/// exposed. Commit observes the current destination and verifies its identity
/// before replacement. On Unix, `PreserveExisting` opens a readable handle and
/// copies strict platform-native metadata; `UseStaging` needs only a no-follow
/// stat and leaves staging metadata intact. Metadata is captured at commit time
/// rather than when the writer begins. A metadata or ACL copy failure aborts
/// instead of silently reducing protection. A destination that was initially
/// absent is installed without replacing a concurrent creator.
/// Windows checks handle identity for both policies and copies portable
/// permissions only for `PreserveExisting`; required directory durability is
/// unsupported there. Identity checking and installation remain distinct calls.
#[must_use = "rooted atomic writes have no effect unless committed"]
#[derive(Debug)]
pub struct LocalRootAtomicWriter {
    /// Controls metadata copying independently of regular-destination identity.
    metadata_policy: LocalWriteMetadataPolicy,
    /// Optional source permission override used only by rooted file copies.
    copy_permissions: Option<crate::rooted::Permissions>,
    /// Requested relative destination retained for structured errors.
    path: PathBuf,
    /// Optional limit for retrying a nonblocking destination open.
    #[cfg(unix)]
    open_retry_timeout: Option<Duration>,
    /// Final destination entry name within the staging parent.
    #[cfg(unix)]
    final_name: CString,
    /// Parents whose newly created child entries require synchronization.
    #[cfg(unix)]
    parent_dirs_to_sync: Vec<File>,
    /// Whether a regular destination existed when this writer began.
    #[cfg(unix)]
    destination_existed: bool,
    /// Whether commit must observe and verify an existing regular file.
    #[cfg(unix)]
    destination_is_regular: bool,
    /// Durability requested for staging and parent synchronization.
    #[cfg(unix)]
    durability: LocalDurabilityRequirement,
    /// Additional policy controlling synchronization of staged file data.
    #[cfg(unix)]
    file_sync: LocalFileSyncRequirement,
    /// Descriptor-relative staging lifecycle.
    #[cfg(unix)]
    staged_file: RootedStagedFile,
    /// Final rooted destination.
    #[cfg(windows)]
    destination: LocalRelativePath,
    /// Whether a regular destination existed when this writer began.
    #[cfg(windows)]
    destination_existed: bool,
    /// Whether commit must observe and verify an existing regular file.
    #[cfg(windows)]
    destination_is_regular: bool,
    /// Whether this writer's Windows parent preparation created a directory.
    #[cfg(windows)]
    created_parent: bool,
    /// Durability requested for staging and parent synchronization.
    #[cfg(windows)]
    durability: LocalDurabilityRequirement,
    /// Additional policy controlling synchronization of staged file data.
    #[cfg(windows)]
    file_sync: LocalFileSyncRequirement,
    /// Handle-relative staging lifecycle.
    #[cfg(windows)]
    staged_file: WindowsRootedStagedFile,
}

impl LocalRootAtomicWriter {
    /// Reports whether this writer created any parent directory.
    ///
    /// Unix derives this from retained synchronization descriptors for actual
    /// successful `mkdirat` calls. Windows retains the native `FILE_CREATED`
    /// disposition result for each component opened during parent preparation.
    ///
    /// # Returns
    ///
    /// `true` when this writer's parent preparation created at least one
    /// directory.
    pub(crate) fn created_parent(&self) -> bool {
        #[cfg(unix)]
        {
            !self.parent_dirs_to_sync.is_empty()
        }
        #[cfg(windows)]
        {
            self.created_parent
        }
    }

    /// Creates a rooted atomic writer from an open root capability.
    ///
    /// # Parameters
    ///
    /// * `root` - Open root directory authority.
    /// * `diagnostic_root` - Path used only to contextualize traversal errors.
    /// * `path` - Validated relative destination.
    /// * `options` - Parent creation, publication, durability, and open-retry
    ///   policy, including the internal final-link replacement option.
    ///
    /// # Returns
    ///
    /// An armed rooted atomic writer.
    ///
    /// # Errors
    ///
    /// Returns a structured error for parent preparation, destination
    /// inspection, or staging-file creation failures.
    #[cfg(unix)]
    pub(crate) fn new(
        root: &File,
        diagnostic_root: &Path,
        path: &LocalRelativePath,
        options: LocalAtomicWriteOptions,
    ) -> Result<Self, LocalAtomicWriteError> {
        Self::new_with_copy_replacement(root, diagnostic_root, path, options, false)
    }

    /// Creates a writer that stages a replacement within the supplied root.
    ///
    /// # Parameters
    ///
    /// * `root` - Open root directory authority.
    /// * `diagnostic_root` - Path used only to contextualize traversal errors.
    /// * `path` - Validated relative destination.
    /// * `options` - Publication and staging policy for the copy replacement.
    ///
    /// # Returns
    ///
    /// An armed writer whose destination inspection is deferred to the copy
    /// flow.
    ///
    /// # Errors
    ///
    /// Returns a structured error if parent preparation or staging creation
    /// fails.
    #[cfg(unix)]
    pub(crate) fn new_for_copy_replacement(
        root: &File,
        diagnostic_root: &Path,
        path: &LocalRelativePath,
        options: LocalAtomicWriteOptions,
    ) -> Result<Self, LocalAtomicWriteError> {
        Self::new_with_copy_replacement(root, diagnostic_root, path, options, true)
    }

    /// Creates a writer, optionally postponing destination inspection for copy
    /// replacement.
    ///
    /// # Parameters
    ///
    /// * `root` - Open root directory authority.
    /// * `diagnostic_root` - Path used only to contextualize traversal errors.
    /// * `path` - Validated relative destination.
    /// * `options` - Parent creation, publication, durability, and retry
    ///   policy.
    /// * `defer_destination_check` - Whether copy replacement owns destination
    ///   inspection later in its copy flow.
    ///
    /// # Returns
    ///
    /// An armed writer configured for the requested copy replacement.
    ///
    /// # Errors
    ///
    /// Returns a structured error if parent preparation, destination
    /// inspection, or staging creation fails.
    #[cfg(unix)]
    fn new_with_copy_replacement(
        root: &File,
        diagnostic_root: &Path,
        path: &LocalRelativePath,
        options: LocalAtomicWriteOptions,
        defer_destination_check: bool,
    ) -> Result<Self, LocalAtomicWriteError> {
        let requested_path = path.as_path().to_path_buf();
        let diagnostic_path = diagnostic_root.join(path.as_path());
        let parent_mode = if options.creates_parent() {
            RootedParentMode::CreateMissingAndTrackSync
        } else {
            RootedParentMode::OpenExisting
        };
        let rooted_parent = map_atomic_error(
            open_rooted_parent(root, &diagnostic_path, path, parent_mode),
            LocalAtomicWriteStage::PrepareParent,
            &requested_path,
            None,
            LocalAtomicDestinationState::Unchanged,
        )?;
        let created_parent = rooted_parent.created_parent();
        let (parent, final_name, parent_dirs_to_sync) = rooted_parent.into_parts();
        let (destination_existed, destination_is_regular) = if defer_destination_check {
            (false, false)
        } else {
            map_atomic_error(
                inspect_rooted_atomic_destination(
                    &parent,
                    &final_name,
                    options.replaces_target_symlink()
                        || options.publication_mode() == LocalAtomicPublicationMode::CreateNew,
                ),
                LocalAtomicWriteStage::InspectDestination,
                &requested_path,
                None,
                LocalAtomicDestinationState::Unchanged,
            )
            .map_err(|error| error.with_created_parent(created_parent))?
        };
        if options.publication_mode() == LocalAtomicPublicationMode::CreateNew
            && destination_existed
        {
            return Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::InspectDestination,
                requested_path,
                None,
                LocalAtomicDestinationState::Unchanged,
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "rooted atomic create-new destination already exists",
                ),
            )
            .with_created_parent(created_parent));
        }
        let relative_parent = path.as_path().parent().unwrap_or(Path::new(""));
        let staged_file = map_atomic_error(
            create_rooted_staged_file(parent, relative_parent),
            LocalAtomicWriteStage::CreateTemporaryFile,
            &requested_path,
            None,
            LocalAtomicDestinationState::Unchanged,
        )
        .map_err(|error| error.with_created_parent(created_parent))?;
        Ok(Self {
            path: requested_path,
            copy_permissions: None,
            open_retry_timeout: options.open_retry_timeout(),
            final_name,
            parent_dirs_to_sync,
            destination_existed,
            destination_is_regular,
            metadata_policy: options.metadata_policy(),
            durability: options.durability(),
            file_sync: options.file_sync(),
            staged_file,
        })
    }

    /// Creates a Windows rooted atomic writer from an open root capability.
    ///
    /// # Parameters
    ///
    /// * `root` - Open root directory authority.
    /// * `diagnostic_root` - Path used only to contextualize traversal errors.
    /// * `path` - Validated relative destination.
    /// * `options` - Parent creation, publication, durability, and retry
    ///   policy.
    ///
    /// # Returns
    ///
    /// An armed rooted atomic writer.
    ///
    /// # Errors
    ///
    /// Returns a structured error for parent preparation, destination
    /// inspection, random-name generation, or staging-file creation failures.
    #[cfg(windows)]
    pub(crate) fn new(
        root: &File,
        diagnostic_root: &Path,
        path: &LocalRelativePath,
        options: LocalAtomicWriteOptions,
    ) -> Result<Self, LocalAtomicWriteError> {
        Self::new_with_copy_replacement(root, diagnostic_root, path, options, false)
    }

    /// Creates a writer that stages a replacement within the supplied root.
    ///
    /// # Parameters
    ///
    /// * `root` - Open root directory authority.
    /// * `diagnostic_root` - Path used only to contextualize traversal errors.
    /// * `path` - Validated relative destination.
    /// * `options` - Publication and staging policy for the copy replacement.
    ///
    /// # Returns
    ///
    /// An armed writer whose destination inspection is deferred to the copy
    /// flow.
    ///
    /// # Errors
    ///
    /// Returns a structured error if parent preparation or staging creation
    /// fails.
    #[cfg(windows)]
    pub(crate) fn new_for_copy_replacement(
        root: &File,
        diagnostic_root: &Path,
        path: &LocalRelativePath,
        options: LocalAtomicWriteOptions,
    ) -> Result<Self, LocalAtomicWriteError> {
        Self::new_with_copy_replacement(root, diagnostic_root, path, options, true)
    }

    /// Creates a writer, optionally postponing destination inspection for copy
    /// replacement.
    ///
    /// # Parameters
    ///
    /// * `root` - Open root directory authority.
    /// * `diagnostic_root` - Path used only to contextualize traversal errors.
    /// * `path` - Validated relative destination.
    /// * `options` - Parent creation, publication, durability, and retry
    ///   policy.
    /// * `defer_destination_check` - Whether copy replacement owns destination
    ///   inspection later in its copy flow.
    ///
    /// # Returns
    ///
    /// An armed writer configured for the requested copy replacement.
    ///
    /// # Errors
    ///
    /// Returns a structured error if parent preparation, destination
    /// inspection, random-name generation, or staging creation fails.
    #[cfg(windows)]
    fn new_with_copy_replacement(
        root: &File,
        diagnostic_root: &Path,
        path: &LocalRelativePath,
        options: LocalAtomicWriteOptions,
        defer_destination_check: bool,
    ) -> Result<Self, LocalAtomicWriteError> {
        let requested_path = path.as_path().to_path_buf();
        let mut created_parent = false;
        #[cfg(feature = "test-support")]
        let diagnostic_path = Some(diagnostic_root.join(path.as_path()));
        #[cfg(not(feature = "test-support"))]
        let diagnostic_path = None;
        if options.creates_parent()
            && let Some(parent) = path
                .as_path()
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
        {
            let parent = LocalRelativePath::new(parent).map_err(|source| {
                LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::PrepareParent,
                    requested_path.clone(),
                    None,
                    LocalAtomicDestinationState::Unchanged,
                    source,
                )
            })?;
            map_atomic_error(
                crate::local::internal::create_rooted_directory_with_progress(
                    root,
                    diagnostic_path,
                    &parent,
                    true,
                    true,
                    &mut created_parent,
                ),
                LocalAtomicWriteStage::PrepareParent,
                &requested_path,
                None,
                LocalAtomicDestinationState::Unchanged,
            )
            .map_err(|error| error.with_created_parent(created_parent))?;
        }
        let result = (|| {
            let (destination_existed, destination_is_regular) = if defer_destination_check {
                (false, false)
            } else {
                match read_rooted_symlink_metadata(root, diagnostic_root, path) {
                    Ok(file) => {
                        if options.publication_mode() == LocalAtomicPublicationMode::CreateNew {
                            return Err(LocalAtomicWriteError::new(
                                LocalAtomicWriteStage::InspectDestination,
                                requested_path,
                                None,
                                LocalAtomicDestinationState::Unchanged,
                                io::Error::new(
                                    io::ErrorKind::AlreadyExists,
                                    "rooted atomic create-new destination already exists",
                                ),
                            ));
                        }
                        let metadata = file.metadata().map_err(|source| {
                            LocalAtomicWriteError::new(
                                LocalAtomicWriteStage::InspectDestination,
                                requested_path.clone(),
                                None,
                                LocalAtomicDestinationState::Unchanged,
                                source,
                            )
                        })?;
                        if metadata.is_file() {
                            (true, true)
                        } else if options.replaces_target_symlink()
                            && metadata.file_type().is_symlink()
                        {
                            (true, false)
                        } else {
                            return Err(LocalAtomicWriteError::new(
                                LocalAtomicWriteStage::InspectDestination,
                                requested_path,
                                None,
                                LocalAtomicDestinationState::Unchanged,
                                io::Error::new(
                                    io::ErrorKind::InvalidInput,
                                    "rooted atomic destination is not a regular file",
                                ),
                            ));
                        }
                    }
                    Err(source) if source.kind() == io::ErrorKind::NotFound => (false, false),
                    Err(source) => {
                        return Err(LocalAtomicWriteError::new(
                            LocalAtomicWriteStage::InspectDestination,
                            requested_path,
                            None,
                            LocalAtomicDestinationState::Unchanged,
                            source,
                        ));
                    }
                }
            };
            let relative_parent = path.as_path().parent().unwrap_or(Path::new(""));
            let staging_root = root.try_clone().map_err(|source| {
                LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::CreateTemporaryFile,
                    requested_path.clone(),
                    None,
                    LocalAtomicDestinationState::Unchanged,
                    source,
                )
            })?;
            loop {
                let name = try_random_file_name(".qubit-atomic-", None, Some(".tmp")).map_err(
                    |source| {
                        LocalAtomicWriteError::new(
                            LocalAtomicWriteStage::CreateTemporaryFile,
                            requested_path.clone(),
                            None,
                            LocalAtomicDestinationState::Unchanged,
                            source,
                        )
                    },
                )?;
                let staging_path = if relative_parent.as_os_str().is_empty() {
                    LocalRelativePath::new(&name)
                } else {
                    LocalRelativePath::new(relative_parent).and_then(|parent| parent.join(&name))
                }
                .map_err(|source| {
                    LocalAtomicWriteError::new(
                        LocalAtomicWriteStage::CreateTemporaryFile,
                        requested_path.clone(),
                        None,
                        LocalAtomicDestinationState::Unchanged,
                        source,
                    )
                })?;
                let write_options = WriteOpenOptions::new(WriteMode::CreateNew);
                match open_rooted_staging_writer(
                    root,
                    diagnostic_root,
                    &staging_path,
                    &write_options,
                ) {
                    Ok(file) => {
                        return Ok(Self {
                            path: requested_path,
                            copy_permissions: None,
                            destination: path.clone(),
                            destination_existed,
                            staged_file: WindowsRootedStagedFile {
                                root: staging_root,
                                path: staging_path.clone(),
                                diagnostic_path: diagnostic_root.join(staging_path.as_path()),
                                file: Some(file),
                                armed: true,
                            },
                            destination_is_regular,
                            created_parent,
                            metadata_policy: options.metadata_policy(),
                            durability: options.durability(),
                            file_sync: options.file_sync(),
                        });
                    }
                    Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(source) => {
                        return Err(LocalAtomicWriteError::new(
                            LocalAtomicWriteStage::CreateTemporaryFile,
                            requested_path,
                            None,
                            LocalAtomicDestinationState::Unchanged,
                            source,
                        ));
                    }
                }
            }
        })();
        result.map_err(|error| error.with_created_parent(created_parent))
    }

    /// Consumes the writer and reports whether requested durability completed.
    /// Finalizes a failed commit by attempting safe staging cleanup and returns
    /// the primary error with any cleanup failure, without a retryable writer.
    ///
    /// # Returns
    ///
    /// Whether requested file and parent durability completed.
    ///
    /// # Errors
    ///
    /// Returns the commit failure enriched with any staging cleanup failure.
    #[cfg(test)]
    #[inline]
    pub(crate) fn commit_with_durability(self) -> Result<bool, LocalAtomicWriteError> {
        self.commit_recoverable_with_durability()
            .map_err(|error| error.into_final_error_with(Self::finalize_failed_commit))
    }

    /// Commits a copied file while enforcing its operation deadline at the
    /// final installation boundary.
    ///
    /// # Parameters
    ///
    /// * `budget` supplies the copy deadline checked before installation.
    pub(crate) fn commit_copy_with_durability(
        self,
        budget: &crate::local::CopyBudget,
    ) -> Result<bool, LocalAtomicWriteError> {
        self.commit_recoverable_with_sync_and_budget(None, Some(budget))
            .map(|outcome| outcome.durable)
            .map_err(|error| error.into_final_error_with(Self::finalize_failed_commit))
    }

    /// Attempts commit and reports whether requested durability completed.
    ///
    /// # Returns
    ///
    /// `true` only when both staging data and the parent namespace were
    /// synchronized. Preferred durability may publish with `false`.
    ///
    /// # Errors
    ///
    /// Returns a recoverable error before installation or a terminal error
    /// after destination state may have changed.
    #[cfg(test)]
    pub(crate) fn commit_recoverable_with_durability(
        self,
    ) -> Result<bool, LocalAtomicCommitError<Self>> {
        self.commit_recoverable_with_sync(None)
            .map(|outcome| outcome.durable)
    }

    /// Commits while retaining a retryable writer for failures before
    /// installation.
    ///
    /// # Parameters
    ///
    /// * `observer` - Optional observer notified when file or parent
    ///   synchronization is attempted.
    ///
    /// # Returns
    ///
    /// The synchronization outcome after commit, or an error containing the
    /// writer when retry is safe.
    ///
    /// # Errors
    ///
    /// Returns an error with the writer when retry remains safe. Once
    /// publication may have changed the destination, the error is terminal
    /// and has no writer.
    pub(crate) fn commit_recoverable_with_sync(
        self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<LocalCommitSyncOutcome, LocalAtomicCommitError<Self>> {
        self.commit_recoverable_with_sync_and_budget(observer, None)
    }

    /// Commits while retaining a retryable writer when failure occurs before
    /// destination installation.
    ///
    /// # Parameters
    ///
    /// * `observer` is notified when file or parent synchronization is
    ///   attempted.
    /// * `budget` supplies optional cooperative copy deadline checks.
    fn commit_recoverable_with_sync_and_budget(
        self,
        observer: Option<&LocalCommitSyncObserver>,
        budget: Option<&crate::local::CopyBudget>,
    ) -> Result<LocalCommitSyncOutcome, LocalAtomicCommitError<Self>> {
        #[cfg(unix)]
        {
            commit_recoverably(
                self,
                |writer| writer.commit_attempt(observer, budget),
                |writer| writer.staged_file.is_open(),
            )
        }
        #[cfg(windows)]
        {
            if self.durability == LocalDurabilityRequirement::Required {
                return Err(LocalAtomicCommitError::new(
                    unsupported_atomic_error(&self.path),
                    Some(self),
                ));
            }
            commit_recoverably(
                self,
                |writer| writer.commit_attempt_windows(observer, budget),
                |writer| writer.staged_file.armed,
            )
        }
        #[cfg(not(any(unix, windows)))]
        {
            let error = unsupported_atomic_error(&self.path);
            Err(LocalAtomicCommitError::new(error, None))
        }
    }

    /// Returns the diagnostic path associated with the private staging file.
    ///
    /// # Returns
    ///
    /// The diagnostic path of the staging entry, borrowed for the writer's
    /// lifetime. This path is for errors and diagnostics, not filesystem
    /// authority.
    #[must_use]
    pub(crate) fn staging_path(&self) -> &Path {
        #[cfg(unix)]
        {
            self.staged_file.diagnostic_path()
        }
        #[cfg(windows)]
        {
            &self.staged_file.diagnostic_path
        }
    }

    /// Selects source permissions to apply to copy staging before publication.
    /// Overrides staging permissions with the source mode during a rooted copy.
    ///
    /// # Parameters
    ///
    /// * `permissions` - Source permissions to apply before publication.
    pub(crate) fn set_copy_permissions(&mut self, permissions: crate::rooted::Permissions) {
        self.copy_permissions = Some(permissions);
    }

    /// Aborts replacement and removes the rooted staging entry.
    ///
    /// # Errors
    ///
    /// Returns a structured cleanup error on native staging removal or Windows
    /// attribute preparation failure; the caller may retry cleanup.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the staging entry is removed or already disarmed.
    #[cfg_attr(not(any(unix, windows)), allow(unused_mut))]
    pub(crate) fn abort(&mut self) -> Result<(), LocalAtomicWriteError> {
        #[cfg(feature = "test-support")]
        if crate::local::test_support_enabled("rooted-copy-staging-cleanup")
            || crate::local::test_support_enabled("rooted-copy-file-contents-cleanup")
        {
            return Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::CleanupTemporaryFile,
                self.path.clone(),
                Some(self.staging_path().to_path_buf()),
                LocalAtomicDestinationState::Unchanged,
                crate::local::test_fault_error(),
            ));
        }
        #[cfg(unix)]
        {
            let temporary_path = self.staged_file.diagnostic_path().to_path_buf();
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
        #[cfg(windows)]
        {
            let temporary_path = self.staged_file.diagnostic_path.clone();
            self.staged_file.cleanup().map_err(|source| {
                LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::CleanupTemporaryFile,
                    self.path.clone(),
                    Some(temporary_path),
                    LocalAtomicDestinationState::Unchanged,
                    source,
                )
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(unsupported_atomic_error(&self.path))
        }
    }

    /// Attempts handle-relative publication and returns structured native
    /// failures.
    ///
    /// # Parameters
    ///
    /// * `observer` - Optional observer notified before file synchronization.
    ///
    /// # Returns
    ///
    /// An outcome whose `durable` field is false because Windows cannot
    /// synchronize the parent namespace through this rooted API.
    ///
    /// # Errors
    ///
    /// Returns a structured failure while staging remains armed, except for a
    /// failure reported after installation has replaced the destination.
    ///
    /// The attempt copies portable destination permissions, checks identity,
    /// then installs staging. Native failures retain their stage and state.
    #[cfg(windows)]
    fn commit_attempt_windows(
        &mut self,
        observer: Option<&LocalCommitSyncObserver>,
        budget: Option<&crate::local::CopyBudget>,
    ) -> Result<LocalCommitSyncOutcome, LocalAtomicWriteError> {
        let destination = if self.destination_is_regular {
            Some(
                read_rooted_symlink_metadata(
                    &self.staged_file.root,
                    Path::new(""),
                    &self.destination,
                )
                .map_err(|source| {
                    LocalAtomicWriteError::new(
                        LocalAtomicWriteStage::ReadDestinationMetadata,
                        self.path.clone(),
                        Some(self.staged_file.diagnostic_path.clone()),
                        LocalAtomicDestinationState::Unchanged,
                        source,
                    )
                })?,
            )
        } else {
            None
        };
        if let Some(destination) = destination.as_ref() {
            let observed =
                crate::rooted::Metadata::from_open_file(destination).map_err(|source| {
                    LocalAtomicWriteError::new(
                        LocalAtomicWriteStage::ReadDestinationMetadata,
                        self.path.clone(),
                        Some(self.staged_file.diagnostic_path.clone()),
                        LocalAtomicDestinationState::Unchanged,
                        source,
                    )
                })?;
            if observed.kind() != crate::rooted::EntryKind::File {
                return Err(LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::ReadDestinationMetadata,
                    self.path.clone(),
                    Some(self.staged_file.diagnostic_path.clone()),
                    LocalAtomicDestinationState::Unchanged,
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "rooted atomic destination must remain a regular file",
                    ),
                ));
            }
        }
        if self.metadata_policy == LocalWriteMetadataPolicy::PreserveExisting
            && let Some(destination) = destination.as_ref()
        {
            let permissions = destination
                .metadata()
                .map_err(|source| {
                    LocalAtomicWriteError::new(
                        LocalAtomicWriteStage::ReadDestinationMetadata,
                        self.path.clone(),
                        Some(self.staged_file.diagnostic_path.clone()),
                        LocalAtomicDestinationState::Unchanged,
                        source,
                    )
                })?
                .permissions();
            self.staged_file
                .file()
                .set_permissions(permissions)
                .map_err(|source| {
                    LocalAtomicWriteError::new(
                        LocalAtomicWriteStage::ApplyDestinationMetadata,
                        self.path.clone(),
                        Some(self.staged_file.diagnostic_path.clone()),
                        LocalAtomicDestinationState::Unchanged,
                        source,
                    )
                })?;
        }
        self.apply_copy_permissions()?;
        let file_synced = self.sync_temporary_file(observer)?;
        if let Some(opened_destination) = destination.as_ref() {
            self.verify_windows_destination_for_commit(opened_destination)?;
        }
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedWriterIdentityVerified,
        );
        self.check_copy_deadline(budget)?;
        rename_rooted_entry(
            &self.staged_file.root,
            Path::new(""),
            &self.staged_file.path,
            &self.destination,
            self.destination_existed,
        )
        .map_err(|source| {
            LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ReplaceDestination,
                self.path.clone(),
                Some(self.staged_file.diagnostic_path.clone()),
                LocalAtomicDestinationState::Unchanged,
                source,
            )
        })?;
        self.staged_file.disarm();
        #[cfg(feature = "test-support")]
        if crate::local::test_support_enabled("rooted-writer-post-rename-error") {
            return Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ReplaceDestination,
                self.path.clone(),
                Some(self.staged_file.diagnostic_path.clone()),
                LocalAtomicDestinationState::Replaced,
                io::Error::other("injected error after rooted destination rename"),
            ));
        }
        Ok(LocalCommitSyncOutcome {
            durable: false,
            file_synced,
        })
    }

    /// Rechecks destination identity immediately before replacing it.
    ///
    /// # Parameters
    ///
    /// * `opened_destination` - Destination handle captured at commit start.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the current rooted entry still refers to the opened file.
    ///
    /// # Errors
    ///
    /// Returns a structured metadata or replacement error if the entry changes
    /// or cannot be observed. The test-support identity race is applied before
    /// this comparison when enabled.
    #[cfg(windows)]
    fn verify_windows_destination_for_commit(
        &self,
        opened_destination: &File,
    ) -> Result<(), LocalAtomicWriteError> {
        #[cfg(feature = "test-support")]
        if crate::local::test_support_enabled("rooted-writer-identity-replace") {
            use std::io::Write;

            let competitor_path = crate::LocalRelativePath::new("rooted-writer-race-competitor")
                .expect("static competitor path should be valid");
            let replace_destination = || -> io::Result<()> {
                let mut competitor = open_rooted_native_writer(
                    &self.staged_file.root,
                    Path::new(""),
                    &competitor_path,
                    &WriteOpenOptions::new(WriteMode::CreateNew),
                )?;
                competitor.write_all(b"competing destination")?;
                drop(competitor);
                rename_rooted_entry(
                    &self.staged_file.root,
                    Path::new(""),
                    &competitor_path,
                    &self.destination,
                    true,
                )
            };
            replace_destination().map_err(|source| {
                LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::ReplaceDestination,
                    self.path.clone(),
                    Some(self.staged_file.diagnostic_path.clone()),
                    LocalAtomicDestinationState::Unchanged,
                    source,
                )
            })?;
        }
        let current_destination =
            read_rooted_symlink_metadata(&self.staged_file.root, Path::new(""), &self.destination)
                .map_err(|source| {
                    LocalAtomicWriteError::new(
                        LocalAtomicWriteStage::ReadDestinationMetadata,
                        self.path.clone(),
                        Some(self.staged_file.diagnostic_path.clone()),
                        LocalAtomicDestinationState::Unchanged,
                        source,
                    )
                })?;
        let opened =
            crate::rooted::Metadata::from_open_file(opened_destination).map_err(|source| {
                LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::ReadDestinationMetadata,
                    self.path.clone(),
                    Some(self.staged_file.diagnostic_path.clone()),
                    LocalAtomicDestinationState::Unchanged,
                    source,
                )
            })?;
        let current =
            crate::rooted::Metadata::from_open_file(&current_destination).map_err(|source| {
                LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::ReadDestinationMetadata,
                    self.path.clone(),
                    Some(self.staged_file.diagnostic_path.clone()),
                    LocalAtomicDestinationState::Unchanged,
                    source,
                )
            })?;
        if !opened.is_same_file(&current) {
            return Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ReplaceDestination,
                self.path.clone(),
                Some(self.staged_file.diagnostic_path.clone()),
                LocalAtomicDestinationState::Unchanged,
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "rooted atomic destination changed during commit",
                ),
            ));
        }
        Ok(())
    }

    /// Attempts rooted publication while leaving recoverable staging armed on
    /// failure.
    ///
    /// # Parameters
    ///
    /// * `observer` - Optional observer notified before file or parent sync.
    ///
    /// # Returns
    ///
    /// The file and parent synchronization outcome after installation.
    ///
    /// # Errors
    ///
    /// Returns the structured commit failure. Errors raised before installation
    /// leave the staging handle open for the public recoverable commit API.
    #[cfg(unix)]
    fn commit_attempt(
        &mut self,
        observer: Option<&LocalCommitSyncObserver>,
        budget: Option<&crate::local::CopyBudget>,
    ) -> Result<LocalCommitSyncOutcome, LocalAtomicWriteError> {
        let destination = self.open_destination_for_commit()?;
        self.apply_destination_metadata(destination.as_ref())?;
        self.apply_copy_permissions()?;
        let file_synced = self.sync_temporary_file(observer)?;
        self.verify_destination_for_commit(destination.as_ref())?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedWriterIdentityVerified,
        );
        self.check_copy_deadline(budget)?;
        let parent_durable = self.install_and_sync_parent(observer)?;
        let durable = self.durability != LocalDurabilityRequirement::NotRequired
            && file_synced
            && parent_durable;
        Ok(LocalCommitSyncOutcome {
            durable,
            file_synced,
        })
    }

    /// Applies the copy-only permission override after destination metadata.
    ///
    /// # Returns
    ///
    /// `Ok(())` after applying source permissions, or when no override is set.
    ///
    /// # Errors
    ///
    /// Returns `ApplyDestinationMetadata` while staging is still unpublished.
    fn apply_copy_permissions(&mut self) -> Result<(), LocalAtomicWriteError> {
        let Some(permissions) = self.copy_permissions else {
            return Ok(());
        };
        #[cfg(unix)]
        let result = self
            .staged_file
            .file()
            .metadata()
            .map(|metadata| {
                let current_mode = metadata.permissions().mode();
                std::fs::Permissions::from_mode(permissions.resolve_unix_mode(current_mode))
            })
            .and_then(|permissions| self.staged_file.file().set_permissions(permissions));
        #[cfg(windows)]
        let result = self
            .staged_file
            .file()
            .metadata()
            .map(|metadata| {
                let mut native_permissions = metadata.permissions();
                native_permissions.set_readonly(permissions.is_read_only());
                native_permissions
            })
            .and_then(|permissions| self.staged_file.file().set_permissions(permissions));
        #[cfg(not(any(unix, windows)))]
        let result: io::Result<()> = Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "rooted copy permission preservation is unsupported on this target",
        ));
        #[cfg(feature = "test-support")]
        let result = if crate::local::test_support_enabled("rooted-copy-set-permissions") {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        } else if crate::local::test_support_enabled("rooted-copy-set-permissions-native") {
            Err(crate::local::test_fault_error())
        } else {
            result
        };
        result.map_err(|source| {
            LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ApplyDestinationMetadata,
                self.path.clone(),
                #[cfg(unix)]
                Some(self.staged_file.diagnostic_path().to_path_buf()),
                #[cfg(windows)]
                Some(self.staged_file.diagnostic_path.clone()),
                #[cfg(not(any(unix, windows)))]
                None,
                LocalAtomicDestinationState::Unchanged,
                source,
            )
        })
    }

    /// Checks an optional copy deadline before destination installation.
    ///
    /// # Parameters
    ///
    /// * `budget` contains the deadline to check, if one was configured.
    fn check_copy_deadline(
        &self,
        budget: Option<&crate::local::CopyBudget>,
    ) -> Result<(), LocalAtomicWriteError> {
        let Some(budget) = budget else {
            return Ok(());
        };
        budget.check_deadline().map_err(|source| {
            LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ReplaceDestination,
                self.path.clone(),
                Some(self.staged_file.diagnostic_path().to_path_buf()),
                LocalAtomicDestinationState::Unchanged,
                source,
            )
        })
    }

    /// Observes rooted commit-time identity and optional metadata.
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
        let destination_result = open_rooted_atomic_destination(
            self.staged_file.parent(),
            &self.final_name,
            self.open_retry_timeout,
            self.metadata_policy,
        );
        let opened = map_atomic_error(
            destination_result,
            LocalAtomicWriteStage::ReadDestinationMetadata,
            &self.path,
            Some(self.staged_file.diagnostic_path().to_path_buf()),
            LocalAtomicDestinationState::Unchanged,
        )?;
        match opened {
            Some(destination) => Ok(Some(destination)),
            None => Err(LocalAtomicWriteError::new(
                LocalAtomicWriteStage::ReadDestinationMetadata,
                self.path.clone(),
                Some(self.staged_file.diagnostic_path().to_path_buf()),
                LocalAtomicDestinationState::Missing,
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "rooted atomic destination disappeared",
                ),
            )),
        }
    }

    /// Copies strict metadata from a rooted destination to staging.
    ///
    /// # Parameters
    ///
    /// * `destination` - Observed destination, or `None` for a new entry.
    ///
    /// # Returns
    ///
    /// `Ok(())` when metadata is copied or no readable destination is present.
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
        map_atomic_error(
            result,
            LocalAtomicWriteStage::ApplyDestinationMetadata,
            &self.path,
            Some(self.staged_file.diagnostic_path().to_path_buf()),
            LocalAtomicDestinationState::Unchanged,
        )
    }

    /// Synchronizes staging when requested by durability or file-sync policy.
    ///
    /// # Parameters
    ///
    /// * `observer` - Optional observer notified before a native sync attempt.
    ///
    /// # Returns
    ///
    /// Whether the staging file was synchronized.
    ///
    /// # Errors
    ///
    /// Returns a structured synchronization error while staging remains
    /// available.
    #[cfg(unix)]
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
                map_atomic_error(
                    result,
                    LocalAtomicWriteStage::SyncTemporaryFile,
                    &self.path,
                    Some(self.staged_file.diagnostic_path().to_path_buf()),
                    LocalAtomicDestinationState::Unchanged,
                )
            },
        )
    }

    /// Synchronizes Windows staging according to the requested durability.
    ///
    /// # Parameters
    ///
    /// * `observer` - Optional observer notified before a native sync attempt.
    ///
    /// # Returns
    ///
    /// Whether the staging file was synchronized. Preferred synchronization
    /// failure is reported as `false`; required synchronization failure is an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns a structured staging synchronization error when synchronization
    /// is required and the native operation fails.
    #[cfg(windows)]
    fn sync_temporary_file(
        &mut self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<bool, LocalAtomicWriteError> {
        if self.durability == LocalDurabilityRequirement::Required
            || self.file_sync == LocalFileSyncRequirement::Required
        {
            if let Some(observer) = observer {
                observer.record_file_sync();
            }
            sync_rooted_staging_file(self.staged_file.file()).map_err(|source| {
                LocalAtomicWriteError::new(
                    LocalAtomicWriteStage::SyncTemporaryFile,
                    self.path.clone(),
                    Some(self.staged_file.diagnostic_path.clone()),
                    LocalAtomicDestinationState::Unchanged,
                    source,
                )
            })?;
            Ok(true)
        } else if self.durability == LocalDurabilityRequirement::Preferred
            || self.file_sync == LocalFileSyncRequirement::Preferred
        {
            if let Some(observer) = observer {
                observer.record_file_sync();
            }
            Ok(sync_rooted_staging_file(self.staged_file.file()).is_ok())
        } else {
            Ok(false)
        }
    }

    /// Verifies that the rooted destination still has the observed identity.
    ///
    /// # Parameters
    ///
    /// * `destination` - Observed destination, or `None` for a new entry.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the destination still matches its observed identity, or
    /// when no existing destination identity needs verification.
    ///
    /// # Errors
    ///
    /// Returns the structured namespace-race error produced by the rooted
    /// identity verifier.
    #[cfg(unix)]
    #[inline]
    fn verify_destination_for_commit(
        &mut self,
        destination: Option<&OpenedAtomicDestination>,
    ) -> Result<(), LocalAtomicWriteError> {
        let Some(destination) = destination else {
            return Ok(());
        };
        verify_rooted_atomic_destination_identity(
            &self.final_name,
            destination,
            &self.path,
            &self.staged_file,
        )
    }

    /// Applies the historical cleanup policy for consuming commit failures.
    ///
    /// # Parameters
    ///
    /// * `error` - Recoverable pre-installation failure to finalize.
    ///
    /// # Returns
    ///
    /// The failure enriched with any staging cleanup error.
    #[cfg(unix)]
    #[inline]
    fn finalize_failed_commit(self, error: LocalAtomicWriteError) -> LocalAtomicWriteError {
        finalize_failed_commit(
            self,
            error,
            |writer| writer.staged_file.cleanup(),
            |writer| {
                writer.staged_file.close();
                writer.staged_file.disarm();
            },
        )
    }

    /// Finalizes a consuming Windows commit failure.
    ///
    /// # Parameters
    ///
    /// * `error` - The commit failure to return after staging cleanup.
    ///
    /// # Returns
    ///
    /// The original commit failure enriched with any staging cleanup failure.
    #[cfg(windows)]
    #[inline]
    fn finalize_failed_commit(self, error: LocalAtomicWriteError) -> LocalAtomicWriteError {
        finalize_failed_commit(self, error, |writer| writer.staged_file.cleanup(), |_| {})
    }

    /// Returns an unsupported failure after a non-Unix commit attempt.
    ///
    /// # Parameters
    ///
    /// * `error` - Unsupported rooted atomic-write failure.
    ///
    /// # Returns
    ///
    /// The unchanged unsupported failure.
    #[cfg(not(any(unix, windows)))]
    #[inline]
    fn finalize_failed_commit(self, error: LocalAtomicWriteError) -> LocalAtomicWriteError {
        error
    }

    /// Installs rooted staging and synchronizes the parent descriptor chain.
    ///
    /// # Parameters
    ///
    /// * `observer` - Optional observer notified before synchronization
    ///   attempts.
    ///
    /// # Returns
    ///
    /// `true` when parent synchronization completed, or `false` when durability
    /// was not requested or preferred synchronization could not be completed.
    ///
    /// # Errors
    ///
    /// Returns the structured installation or recovery error, or a parent
    /// synchronization error after the destination has been replaced.
    #[cfg(unix)]
    fn install_and_sync_parent(
        &mut self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<bool, LocalAtomicWriteError> {
        let install_result = install_rooted_atomic_file(
            &mut self.staged_file,
            &self.final_name,
            self.destination_existed,
        );
        if let Err((source, destination_state, staging_state)) = install_result {
            return recover_atomic_install_error(
                AtomicInstallRecovery {
                    path: &self.path,
                    temporary_path: self.staged_file.diagnostic_path().to_path_buf(),
                    source,
                    destination_state,
                    staging_state,
                },
                &mut self.staged_file,
                self.durability,
                RootedStagedFile::cleanup,
                |staged_file: &mut RootedStagedFile| {
                    staged_file.close();
                    staged_file.disarm();
                },
                |staged_file: &RootedStagedFile| {
                    sync_rooted_parent_chain_observed(
                        staged_file.parent(),
                        &self.parent_dirs_to_sync,
                        observer,
                    )
                },
            );
        }
        if self.durability == LocalDurabilityRequirement::NotRequired {
            self.staged_file.disarm();
            return Ok(false);
        }
        let temporary_path = self.staged_file.diagnostic_path().to_path_buf();
        self.staged_file.disarm();
        #[cfg(feature = "test-support")]
        let parent_sync_result =
            if crate::local::test_support_enabled("rooted-copy-writer-parent-sync-after-install") {
                Err(crate::local::test_fault_error())
            } else {
                sync_rooted_parent_chain_observed(
                    self.staged_file.parent(),
                    &self.parent_dirs_to_sync,
                    observer,
                )
            };
        #[cfg(not(feature = "test-support"))]
        let parent_sync_result = sync_rooted_parent_chain_observed(
            self.staged_file.parent(),
            &self.parent_dirs_to_sync,
            observer,
        );
        match parent_sync_result {
            Ok(()) => Ok(true),
            Err(_) if self.durability == LocalDurabilityRequirement::Preferred => Ok(false),
            Err(error) => map_atomic_error(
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

/// Opens the rooted staging file with native Windows semantics.
///
/// # Parameters
///
/// * `root` - Root capability used to resolve the staging path.
/// * `diagnostic_root` - Diagnostic path base, not an authority.
/// * `path` - Validated rooted staging path.
/// * `options` - Native writer creation policy.
///
///
/// # Returns
///
/// The opened staging file handle.
///
/// # Errors
///
/// Returns the native rooted-open error, including any test-injected failure.
#[cfg(windows)]
fn open_rooted_staging_writer(
    root: &File,
    diagnostic_root: &Path,
    path: &LocalRelativePath,
    options: &WriteOpenOptions,
) -> io::Result<File> {
    #[cfg(test)]
    if let Some(error) = windows_diagnostic_tests::take_staging_open_error() {
        return Err(error);
    }
    open_rooted_native_writer(root, diagnostic_root, path, options)
}

/// Synchronizes all data and metadata for a rooted staging handle.
///
/// # Parameters
///
/// * `file` - Open staging handle to synchronize.
///
/// # Returns
///
/// `Ok(())` after all staging data and metadata are synchronized.
///
/// # Errors
///
/// Returns the native synchronization error or an enabled test fault.
#[cfg(windows)]
fn sync_rooted_staging_file(file: &File) -> io::Result<()> {
    #[cfg(feature = "test-support")]
    if crate::local::test_support_enabled("writer-staged-file-sync") {
        return Err(crate::local::test_fault_error());
    }
    file.sync_all()
}

impl LocalRootAtomicWriter {
    /// Writes vectored byte slices into the staging handle.
    ///
    /// # Parameters
    ///
    /// * `buffers` - Ordered slices to write.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted by the underlying writer.
    ///
    /// # Errors
    ///
    /// Returns slice-conversion, write, or unsupported-target errors.
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn write_vectored(&mut self, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
        #[cfg(any(unix, windows))]
        {
            let slices = crate::vectored::byte_slices(buffers)?;
            Output::write_vectored(self, &slices)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = buffers;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "secure rooted atomic writes are unsupported on this target",
            ))
        }
    }
}

impl LocalRootAtomicWriter {
    /// Writes one byte slice to the staging handle, preserving native IO
    /// errors.
    ///
    /// # Parameters
    ///
    /// * `buffer` - Bytes to append to staging.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted by the underlying writer.
    ///
    /// # Errors
    ///
    /// Returns the underlying write failure or an unsupported-target error.
    #[inline]
    fn write_once(&mut self, buffer: &[u8]) -> io::Result<usize> {
        #[cfg(test)]
        crate::tests::native_io_fault_tests::check(
            crate::tests::native_io_fault_tests::NativeIoPoint::FileWrite,
        )?;
        #[cfg(unix)]
        {
            Output::write(self.staged_file.file_mut(), buffer)
        }
        #[cfg(windows)]
        {
            Output::write(self.staged_file.file_mut(), buffer)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = buffer;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "secure rooted atomic writes are unsupported on this target",
            ))
        }
    }
}

/// Writes bytes through the project's output abstraction into rooted staging.
///
/// The implementation keeps the output contract while ensuring writes target
/// only the private staging handle until commit installs it.
impl Output for LocalRootAtomicWriter {
    /// Byte type accepted by this output implementation.
    type Item = u8;

    /// Writes ordered byte slices to staging and returns the accepted byte
    /// count.
    ///
    /// # Parameters
    ///
    /// * `buffers` - Ordered byte slices to append.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted by the staging writer.
    ///
    /// # Errors
    ///
    /// Returns the underlying write failure or an unsupported-target error.
    fn write_vectored(&mut self, buffers: &[&[u8]]) -> io::Result<usize> {
        #[cfg(any(unix, windows))]
        {
            Output::write_vectored(self.staged_file.file_mut(), buffers)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = buffers;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "secure rooted atomic writes are unsupported on this target",
            ))
        }
    }

    /// Writes a validated input range to staging without repeating its bounds
    /// checks.
    ///
    /// # Parameters
    ///
    /// * `input` - Source byte buffer.
    /// * `index` - Starting offset in `input`.
    /// * `count` - Number of bytes to write.
    ///
    /// # Returns
    ///
    /// The number of bytes accepted by the staging writer.
    ///
    /// # Errors
    ///
    /// Returns the underlying write failure or an unsupported-target error.
    ///
    /// # Safety
    ///
    /// `index + count` must not overflow and must be within `input`.
    unsafe fn write_unchecked(
        &mut self,
        input: &[u8],
        index: usize,
        count: usize,
    ) -> io::Result<usize> {
        self.write_once(&input[index..index + count])
    }

    /// Flushes the staging writer's buffered output, if any.
    ///
    /// # Returns
    ///
    /// `Ok(())` when all buffered output is forwarded to the staging handle.
    ///
    /// # Errors
    ///
    /// Returns the underlying flush error or an unsupported-target error.
    fn flush(&mut self) -> io::Result<()> {
        #[cfg(unix)]
        {
            Output::flush(self.staged_file.file_mut())
        }
        #[cfg(windows)]
        {
            Output::flush(self.staged_file.file_mut())
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "secure rooted atomic writes are unsupported on this target",
            ))
        }
    }
}
