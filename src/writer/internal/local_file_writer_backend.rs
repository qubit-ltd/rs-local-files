// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
// Covered by writer integration tests.

use std::fs::File;

use super::LocalCommitSyncObserver;
use super::LocalCommitSyncOutcome;
use super::LocalStagedCommitError;
use crate::local::LocalAtomicWriteError;
use crate::local::LocalAtomicWriter;
use crate::local::LocalRootAtomicWriter;

/// Native backend selected for one writer session.
#[derive(Debug)]
pub(crate) enum LocalFileWriterBackend {
    /// Same-directory staged publication.
    Staged(
        /// Host same-directory staging writer.
        LocalAtomicWriter,
    ),
    /// Descriptor- or handle-relative same-directory staged publication.
    Rooted(
        /// Rooted descriptor- or handle-relative staging writer.
        LocalRootAtomicWriter,
    ),
    /// Direct append to an existing file.
    Append(
        /// Direct native handle opened for append.
        File,
    ),
}

impl LocalFileWriterBackend {
    /// Forwards the parent-creation fact recorded by the active staged backend.
    ///
    /// Append backends do not prepare parent directories and therefore return
    /// false.
    ///
    /// # Returns
    ///
    /// `true` when the active staged backend created at least one parent.
    pub(crate) fn created_parent(&self) -> bool {
        match self {
            Self::Staged(writer) => writer.created_parent(),
            Self::Rooted(writer) => writer.created_parent(),
            Self::Append(_) => false,
        }
    }

    /// Commits a staged backend and preserves it when retry remains safe.
    ///
    /// # Parameters
    ///
    /// `observer` optionally records native file and parent synchronization
    /// calls for internal diagnostics; `None` skips that observation.
    ///
    /// # Returns
    ///
    /// Reports achieved durability and file synchronization separately.
    ///
    /// # Errors
    ///
    /// Returns the native preparation, publication, or synchronization error.
    /// The error retains the backend only when retry remains safe.
    ///
    /// # Panics
    ///
    /// Panics when called for the direct append backend.
    pub(crate) fn commit_staged(
        self,
        observer: Option<&LocalCommitSyncObserver>,
    ) -> Result<LocalCommitSyncOutcome, LocalStagedCommitError> {
        match self {
            Self::Staged(writer) => {
                writer
                    .commit_recoverable_with_sync(observer)
                    .map_err(|commit_error| {
                        let (error, retained) = commit_error.into_parts();
                        LocalStagedCommitError {
                            error,
                            backend: retained.map(Self::Staged).map(Box::new),
                        }
                    })
            }
            Self::Rooted(writer) => {
                writer
                    .commit_recoverable_with_sync(observer)
                    .map_err(|commit_error| {
                        let (error, retained) = commit_error.into_parts();
                        LocalStagedCommitError {
                            error,
                            backend: retained.map(Self::Rooted).map(Box::new),
                        }
                    })
            }
            Self::Append(_) => {
                unreachable!("direct append does not support staged commit")
            }
        }
    }

    /// Aborts a staged backend and removes its temporary file.
    ///
    /// # Errors
    ///
    /// Returns a structured cleanup error when closing the staged file or
    /// removing it fails. The backend remains available for a later abort
    /// attempt.
    ///
    /// # Panics
    ///
    /// Panics when called for the direct append backend.
    pub(crate) fn abort_staged(&mut self) -> Result<(), LocalAtomicWriteError> {
        match self {
            Self::Staged(writer) => writer.abort(),
            Self::Rooted(writer) => writer.abort(),
            Self::Append(_) => {
                unreachable!("direct append does not support staged abort")
            }
        }
    }
}
