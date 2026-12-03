// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Typed marker for partial rooted parent-directory creation.

use std::io;

/// Marks an I/O error whose rooted parent preparation created a directory.
#[derive(Debug)]
pub(crate) struct RootedParentCreationError {
    /// Retains the original operating-system error.
    source: io::Error,
}

impl RootedParentCreationError {
    /// Wraps an I/O error to preserve known parent-creation progress.
    ///
    /// The wrapper remains in the standard error source chain so atomic writer
    /// mapping can distinguish partial directory creation from no effect.
    ///
    /// # Parameters
    ///
    /// * `source` is the I/O error produced while preparing the parent path.
    ///
    /// # Returns
    ///
    /// An I/O error carrying this typed creation-progress marker.
    #[cfg(unix)]
    pub(crate) fn wrap(source: io::Error) -> io::Error {
        io::Error::new(source.kind(), Self { source })
    }

    /// Reports whether `error` or one of its sources records parent creation.
    ///
    /// Traverses the source chain so additional I/O context does not hide the
    /// typed partial-effect marker.
    ///
    /// # Parameters
    ///
    /// * `error` is the I/O error whose source chain is inspected.
    ///
    /// # Returns
    ///
    /// `true` if the error chain contains this creation marker.
    pub(crate) fn contains(error: &io::Error) -> bool {
        let mut source: Option<&(dyn std::error::Error + 'static)> = error
            .get_ref()
            .map(|source| source as &(dyn std::error::Error + 'static));
        while let Some(current) = source {
            if current.is::<Self>() {
                return true;
            }
            source = current.source();
        }
        false
    }
}

impl std::fmt::Display for RootedParentCreationError {
    /// Formats the wrapped operating-system error without exposing marker
    /// details.
    ///
    /// # Parameters
    ///
    /// * `formatter` is the destination for the error's display text.
    ///
    /// # Returns
    ///
    /// The result of formatting the wrapped source error.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(formatter)
    }
}

impl std::error::Error for RootedParentCreationError {
    /// Exposes the wrapped I/O error to standard error-chain traversal.
    ///
    /// # Returns
    ///
    /// `Some` with the original source error, preserving its native cause.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}
