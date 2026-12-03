// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Atomic-write errors.

use std::error::Error;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Result as FmtResult;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use crate::LocalAtomicDestinationState;
use crate::LocalAtomicWriteStage;

/// Error returned by an atomic whole-file replacement.
///
/// [`Self::destination_state`] is the authoritative recovery signal. Staging
/// cleanup follows the independently tracked staging-name state. When a
/// destination has already been published, cleanup and parent synchronization
/// failures remain available without replacing the primary installation error.
#[non_exhaustive]
#[derive(Debug)]
pub struct LocalAtomicWriteError {
    /// Stage at which the operation failed.
    stage: LocalAtomicWriteStage,
    /// Requested destination path.
    path: PathBuf,
    /// Same-directory temporary path when one had already been created.
    temporary_path: Option<PathBuf>,
    /// Known destination state after the failure.
    destination_state: LocalAtomicDestinationState,
    /// Secondary error reported while removing an uncommitted staging file.
    ///
    /// The primary operation error remains available through
    /// [`Self::source_error`] and the [`Error`] implementation.
    cleanup_error: Option<io::Error>,
    /// Secondary error reported while synchronizing a published destination's
    /// parent chain after an installation failure.
    parent_sync_error: Option<io::Error>,
    /// Whether this open created at least one parent before failing.
    created_parent: bool,
    /// Native I/O error that caused the failure.
    source: io::Error,
}
#[allow(dead_code)]
impl LocalAtomicWriteError {
    /// Creates an atomic-write error.
    ///
    /// # Parameters
    /// - `stage`: Stage at which the operation failed.
    /// - `path`: Requested destination path.
    /// - `temporary_path`: Optional same-directory temporary path.
    /// - `destination_state`: Known destination state after the failure.
    /// - `source`: Native I/O error that caused the failure.
    ///
    /// # Returns
    /// New atomic-write error retaining the native source error.
    #[must_use = "the constructed atomic-write error should be handled"]
    #[inline]
    pub fn new(
        stage: LocalAtomicWriteStage,
        path: PathBuf,
        temporary_path: Option<PathBuf>,
        destination_state: LocalAtomicDestinationState,
        source: io::Error,
    ) -> Self {
        Self {
            stage,
            path,
            temporary_path,
            destination_state,
            cleanup_error: None,
            parent_sync_error: None,
            created_parent: false,
            source,
        }
    }

    /// Returns the stage at which the operation failed.
    ///
    /// # Returns
    /// Failed atomic-write stage.
    #[must_use = "the failed atomic-write stage should be inspected"]
    #[inline]
    pub const fn stage(&self) -> LocalAtomicWriteStage {
        self.stage
    }

    /// Returns the requested destination path.
    ///
    /// # Returns
    /// Destination path supplied by the caller.
    #[must_use]
    #[inline]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the same-directory staging path, when one was created.
    ///
    /// # Returns
    /// `Some` contains the path when a staging file was created; `None` means
    /// no staging path had been created. The entry is not guaranteed to exist
    /// after a completed replacement or a successful cleanup.
    #[must_use]
    #[inline]
    pub fn temporary_path(&self) -> Option<&Path> {
        self.temporary_path.as_deref()
    }

    /// Returns the known destination state after the failure.
    ///
    /// # Returns
    /// State reported by the failed operation. Callers must handle
    /// [`LocalAtomicDestinationState::Indeterminate`] conservatively and
    /// inspect the destination and staging path before retrying.
    #[must_use = "the destination recovery state should be inspected"]
    #[inline]
    pub const fn destination_state(&self) -> LocalAtomicDestinationState {
        self.destination_state
    }

    /// Returns whether this open created a parent directory before failure.
    ///
    /// # Returns
    ///
    /// `true` only when this write attempt actually created at least one
    /// parent directory.
    #[must_use]
    pub(crate) const fn created_parent(&self) -> bool {
        self.created_parent
    }

    /// Records that this write attempt created at least one parent directory.
    ///
    /// The fact is supplied by the creation operation itself and is retained
    /// alongside the destination and publication diagnostics.
    ///
    /// # Parameters
    ///
    /// * `created` indicates whether this attempt created a parent directory.
    ///
    /// # Returns
    ///
    /// This error with the supplied parent-creation fact recorded.
    pub(crate) fn with_created_parent(mut self, created: bool) -> Self {
        self.created_parent = created;
        self
    }

    /// Returns the secondary staging cleanup error, when cleanup failed.
    ///
    /// # Returns
    /// `Some` contains the cleanup error when staging removal failed; `None`
    /// means cleanup did not fail.
    #[must_use]
    #[inline]
    pub fn cleanup_error(&self) -> Option<&io::Error> {
        self.cleanup_error.as_ref()
    }

    /// Returns the secondary parent synchronization error, when synchronization
    /// failed after the destination had already been published.
    ///
    /// # Returns
    /// `Some` contains the synchronization error when syncing the published
    /// destination's parent chain failed; `None` means synchronization did not
    /// fail.
    #[must_use]
    #[inline]
    pub fn parent_sync_error(&self) -> Option<&io::Error> {
        self.parent_sync_error.as_ref()
    }

    /// Returns the native I/O error that caused the atomic write to fail.
    ///
    /// # Returns
    /// Retained primary I/O error without dynamic downcasting.
    #[must_use]
    #[inline]
    pub const fn source_error(&self) -> &io::Error {
        &self.source
    }

    /// Returns the native I/O error kind.
    ///
    /// # Returns
    /// Error kind reported by the retained source error.
    #[must_use]
    #[inline]
    pub fn kind(&self) -> io::ErrorKind {
        self.source.kind()
    }

    /// Consumes this error and returns staging cleanup details with its source.
    ///
    /// # Returns
    /// The optional staging path, optional cleanup error, and primary I/O error
    /// in that order. Either optional value is `None` when that detail is not
    /// available. The stage, destination state, and parent-sync error are
    /// discarded; inspect them before consuming the error if needed.
    #[must_use = "the staging details and primary error should be handled"]
    #[inline]
    pub fn into_staging_parts(self) -> (Option<PathBuf>, Option<io::Error>, io::Error) {
        (self.temporary_path, self.cleanup_error, self.source)
    }

    /// Attaches a staging cleanup failure.
    ///
    /// # Parameters
    /// - `cleanup_error`: `Some` is the secondary error raised while removing
    ///   the staging path; `None` records that cleanup did not fail.
    ///
    /// # Returns
    /// This atomic-write error enriched with cleanup context.
    #[must_use]
    #[inline]
    pub fn with_cleanup_error(mut self, cleanup_error: Option<io::Error>) -> Self {
        self.cleanup_error = cleanup_error;
        self
    }

    /// Attaches a parent synchronization failure.
    ///
    /// # Parameters
    /// - `parent_sync_error`: `Some` is the secondary error raised while
    ///   synchronizing a published destination's parent chain; `None` records
    ///   that synchronization did not fail.
    ///
    /// # Returns
    /// This atomic-write error enriched with parent synchronization context.
    #[must_use]
    #[inline]
    pub fn with_parent_sync_error(mut self, parent_sync_error: Option<io::Error>) -> Self {
        self.parent_sync_error = parent_sync_error;
        self
    }
}

impl Display for LocalAtomicWriteError {
    /// Formats the failed stage, destination state, and source error.
    ///
    /// # Parameters
    /// - `formatter`: Receives the formatted error representation.
    ///
    /// # Returns
    /// `Ok(())` after formatting succeeds, or the formatter's error if writing
    /// the representation fails.
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(
            formatter,
            "atomic write to '{}' failed during {:?} \
             (destination_state={:?}): {}",
            self.path.display(),
            self.stage,
            self.destination_state,
            self.source
        )?;
        if let Some(temporary_path) = self.temporary_path.as_ref() {
            write!(formatter, "; staging path '{}'", temporary_path.display())?;
        }
        match (self.cleanup_error.as_ref(), self.parent_sync_error.as_ref()) {
            (Some(cleanup_error), Some(parent_sync_error)) => write!(
                formatter,
                "; staging cleanup also failed: {cleanup_error}; parent \
                 synchronization also failed: {parent_sync_error}",
            ),
            (Some(cleanup_error), None) => {
                write!(formatter, "; staging cleanup also failed: {cleanup_error}",)
            }
            (None, Some(parent_sync_error)) => {
                write!(formatter, "; parent synchronization also failed: {parent_sync_error}",)
            }
            (None, None) => Ok(()),
        }
    }
}

impl Error for LocalAtomicWriteError {
    /// Returns the retained native I/O error.
    ///
    /// # Returns
    /// `Some` containing the retained source error.
    #[inline]
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source_error())
    }
}
