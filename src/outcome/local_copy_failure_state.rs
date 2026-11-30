// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

// Outcome states are covered through public copy integration tests.
//! States proven when a unified copy operation fails.

/// Publication state proven for the requested destination by a failed unified
/// copy operation.
///
/// This state includes confirmed namespace effects made by the operation. With
/// `LocalCopyOptions::with_create_parent`, a failed copy reports
/// [`PartiallyPublished`](Self::PartiallyPublished) when it created one or
/// more parent directories, even if the requested target is still missing.
/// Such directories are not automatically removed because concurrent
/// operations may already be using them. Directory permission changes are
/// destination effects: a confirmed change makes a later failure at least
/// [`PartiallyPublished`](Self::PartiallyPublished), while an uncertain native
/// permission result is reported as [`Indeterminate`](Self::Indeterminate).
/// Observer counts describe completed copy entries; they do not count helper
/// parent creation, so a partial state can accompany zero copied files or
/// directories.
/// A later failure does not weaken stronger evidence: a complete destination
/// remains [`Published`](Self::Published), while an unresolved native result
/// remains [`Indeterminate`](Self::Indeterminate).
///
/// # Examples
///
/// ```
/// use qubit_local_files::outcome::LocalCopyFailureState;
///
/// let state = LocalCopyFailureState::Unchanged;
/// assert!(matches!(state, LocalCopyFailureState::Unchanged));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub enum LocalCopyFailureState {
    /// No destination entry was changed.
    Unchanged,
    /// Some destination entries were written or helper parent directories
    /// were created, but the full requested content was not published.
    PartiallyPublished,
    /// The complete destination content was published before a later failure.
    Published,
    /// Native I/O failed without proving the final destination state.
    Indeterminate,
}
