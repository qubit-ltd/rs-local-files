// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Typed failures from temporary-resource parent preparation.

use std::io;

/// Failure while preparing a persistence parent, including confirmed progress.
pub(crate) struct ParentPreparationError {
    /// Native error explaining why preparation failed.
    pub(crate) error: io::Error,
    /// Whether this invocation created at least one parent directory.
    pub(crate) created: bool,
}

impl ParentPreparationError {
    /// Creates an error that confirms no parent directory was created.
    ///
    /// # Parameters
    ///
    /// - `error`: Native error from the failed preparation operation.
    pub(super) fn unchanged(error: io::Error) -> Self {
        Self { error, created: false }
    }
}

impl From<io::Error> for ParentPreparationError {
    /// Converts an I/O error into an unchanged preparation failure.
    ///
    /// # Parameters
    ///
    /// - `error`: Native error from the failed operation.
    fn from(error: io::Error) -> Self {
        Self::unchanged(error)
    }
}
