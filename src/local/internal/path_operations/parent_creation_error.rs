// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Error wrapper recording confirmed parent directory creation.

use std::error::Error as StdError;
use std::fmt;
use std::io::Error;

/// Native I/O failure retaining the source error after parent creation.
///
/// This wrapper lets an API boundary distinguish a failed parent preparation
/// that already changed the namespace from one that failed without changes.
#[derive(Debug)]
pub(super) struct ParentCreationError {
    /// Original native error, preserving its kind and causal chain.
    pub(super) source: Error,
}

impl ParentCreationError {
    /// Recovers the original native error and confirms parent creation.
    ///
    /// # Returns
    ///
    /// The unwrapped I/O error and `true`, because this wrapper is created
    /// only after at least one parent directory was created.
    pub(super) fn into_parts(self) -> (Error, bool) {
        (self.source, true)
    }
}

impl fmt::Display for ParentCreationError {
    /// Formats the underlying I/O error.
    ///
    /// # Parameters
    ///
    /// - `formatter`: Destination for the formatted error.
    ///
    /// # Returns
    ///
    /// Formatting result from the underlying I/O error.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.source.fmt(formatter)
    }
}

impl StdError for ParentCreationError {
    /// Returns the underlying I/O error as the causal source.
    ///
    /// # Returns
    ///
    /// The wrapped I/O error.
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.source)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Error;

    use super::ParentCreationError;

    #[test]
    fn test_parent_creation_error_preserves_display_and_source() {
        let error = ParentCreationError {
            source: Error::other("parent creation failed"),
        };

        assert_eq!("parent creation failed", error.to_string());
        assert_eq!(
            "parent creation failed",
            std::error::Error::source(&error)
                .expect("wrapped I/O error should remain the source")
                .to_string()
        );
    }
}
