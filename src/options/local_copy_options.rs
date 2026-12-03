// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
// Covered by copy integration tests.

use std::time::Duration;

use super::LocalCopySourceMode;
use super::LocalMetadataPreservePolicy;
use super::resource_limits::tighter;
use crate::LocalCopyConflictPolicy;
use crate::LocalCopyTypeConflictPolicy;
use crate::policy::LocalAtomicityRequirement;
use crate::policy::LocalDurabilityRequirement;
use crate::policy::LocalSymlinkPolicy;

/// Unified options for copying a native file or directory tree.
///
/// # Examples
///
/// ```
/// use qubit_local_files::options::{LocalCopyConflictPolicy, LocalCopyOptions};
///
/// let options = LocalCopyOptions::new()
///     .with_conflict(LocalCopyConflictPolicy::Overwrite)
///     .with_create_parent();
/// assert_eq!(options.conflict(), LocalCopyConflictPolicy::Overwrite);
/// assert!(options.creates_parent());
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use = "copy options have no effect unless they are used"]
pub struct LocalCopyOptions {
    /// Destination file conflict policy.
    conflict: LocalCopyConflictPolicy,
    /// File/directory type conflict policy.
    type_conflict: LocalCopyTypeConflictPolicy,
    /// Source metadata preservation policy.
    preserve_metadata: LocalMetadataPreservePolicy,
    /// Optional symbolic-link policy overriding the owning filesystem.
    symlink: Option<LocalSymlinkPolicy>,
    /// Source entry kinds accepted by the operation.
    source_mode: LocalCopySourceMode,
    /// Whether missing target parent directories are created.
    create_parent: bool,
    /// Required publication atomicity.
    atomicity: LocalAtomicityRequirement,
    /// Required durability.
    durability: LocalDurabilityRequirement,
    /// Optional maximum descendant depth for tree copies.
    max_depth: Option<usize>,
    /// Optional maximum number of source entries processed.
    max_entries: Option<usize>,
    /// Optional maximum source bytes copied.
    max_bytes: Option<u64>,
    /// Optional maximum concurrently open source directories.
    max_open_directories: Option<usize>,
    /// Optional elapsed-time budget for the complete copy.
    deadline: Option<Duration>,
}

impl LocalCopyOptions {
    /// Creates copy options that inherit the owning filesystem's
    /// symbolic-link policy.
    pub const fn new() -> Self {
        Self {
            conflict: LocalCopyConflictPolicy::Fail,
            type_conflict: LocalCopyTypeConflictPolicy::Fail,
            preserve_metadata: LocalMetadataPreservePolicy::None,
            symlink: None,
            source_mode: LocalCopySourceMode::Auto,
            create_parent: false,
            atomicity: LocalAtomicityRequirement::Preferred,
            durability: LocalDurabilityRequirement::NotRequired,
            max_depth: None,
            max_entries: None,
            max_bytes: None,
            max_open_directories: None,
            deadline: None,
        }
    }

    /// Returns the destination file conflict policy.
    #[must_use = "inspect the destination conflict policy"]
    #[inline]
    pub const fn conflict(&self) -> LocalCopyConflictPolicy {
        self.conflict
    }

    /// Returns the file/directory type conflict policy.
    #[must_use = "inspect the type-conflict policy"]
    #[inline]
    pub const fn type_conflict(&self) -> LocalCopyTypeConflictPolicy {
        self.type_conflict
    }

    /// Returns the metadata preservation policy.
    #[must_use = "inspect the metadata preservation policy"]
    #[inline]
    pub const fn preserve_metadata(&self) -> LocalMetadataPreservePolicy {
        self.preserve_metadata
    }

    /// Returns the optional symbolic-link policy override.
    ///
    /// # Returns
    ///
    /// `Some(policy)` overrides the owning filesystem's policy; `None` inherits
    /// that policy.
    #[must_use]
    #[inline]
    pub const fn symlink_policy_override(&self) -> Option<LocalSymlinkPolicy> {
        self.symlink
    }

    /// Returns the source kind accepted by this copy.
    #[must_use = "inspect the source mode"]
    #[inline]
    pub const fn source_mode(&self) -> LocalCopySourceMode {
        self.source_mode
    }

    /// Reports whether missing target parent directories are created.
    #[must_use]
    #[inline]
    pub const fn creates_parent(&self) -> bool {
        self.create_parent
    }

    /// Returns the required atomicity.
    #[must_use = "inspect the requested atomicity"]
    #[inline]
    pub const fn atomicity(&self) -> LocalAtomicityRequirement {
        self.atomicity
    }

    /// Returns the required durability.
    #[must_use = "inspect the requested durability"]
    #[inline]
    pub const fn durability(&self) -> LocalDurabilityRequirement {
        self.durability
    }

    /// Returns the optional maximum tree depth.
    ///
    /// # Returns
    ///
    /// `Some(depth)` limits descendant depth, with the copied root at depth
    /// zero; `None` leaves tree depth unbounded.
    #[must_use]
    #[inline]
    pub const fn max_depth(&self) -> Option<usize> {
        self.max_depth
    }
    /// Returns the optional maximum source-entry count.
    ///
    /// # Returns
    ///
    /// `Some(count)` limits processed source entries; `None` leaves the count
    /// unbounded.
    #[must_use]
    #[inline]
    pub const fn max_entries(&self) -> Option<usize> {
        self.max_entries
    }
    /// Returns the optional maximum source-byte count.
    ///
    /// # Returns
    ///
    /// `Some(bytes)` limits copied source bytes; `None` leaves the byte count
    /// unbounded.
    #[must_use]
    #[inline]
    pub const fn max_bytes(&self) -> Option<u64> {
        self.max_bytes
    }
    /// Returns the optional maximum open-directory count.
    ///
    /// # Returns
    ///
    /// `Some(count)` limits concurrently open source directories; `None` leaves
    /// the count unbounded.
    #[must_use]
    #[inline]
    pub const fn max_open_directories(&self) -> Option<usize> {
        self.max_open_directories
    }
    /// Returns the optional elapsed-time budget.
    ///
    /// # Returns
    ///
    /// `Some(duration)` sets the complete-copy time budget; `None` means no
    /// deadline is configured.
    #[must_use]
    #[inline]
    pub const fn deadline(&self) -> Option<Duration> {
        self.deadline
    }

    /// Tightens only resource limits against `ceilings`, preserving this
    /// request's operation behavior.
    ///
    /// `None` means unbounded; finite limits use the smaller value, including
    /// zero. This performs no I/O or validation and does not restart deadlines.
    /// Invalid limits are rejected when the resulting options are used.
    ///
    /// # Parameters
    ///
    /// - `ceilings`: Resource limits to apply as upper bounds to this request.
    pub fn tighten_resource_limits(mut self, ceilings: &Self) -> Self {
        self.max_depth = tighter(self.max_depth, ceilings.max_depth);
        self.max_entries = tighter(self.max_entries, ceilings.max_entries);
        self.max_bytes = tighter(self.max_bytes, ceilings.max_bytes);
        self.max_open_directories = tighter(self.max_open_directories, ceilings.max_open_directories);
        self.deadline = tighter(self.deadline, ceilings.deadline);
        self
    }

    /// Sets the destination file conflict policy.
    ///
    /// # Parameters
    ///
    /// - `conflict`: Policy for an existing destination file.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_conflict(mut self, conflict: LocalCopyConflictPolicy) -> Self {
        self.conflict = conflict;
        self
    }

    /// Sets the file/directory type conflict policy.
    ///
    /// # Parameters
    ///
    /// - `type_conflict`: Policy for a destination whose kind differs from the
    ///   source kind.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_type_conflict(mut self, type_conflict: LocalCopyTypeConflictPolicy) -> Self {
        self.type_conflict = type_conflict;
        self
    }

    /// Sets metadata preservation policy.
    ///
    /// # Parameters
    ///
    /// - `preserve_metadata`: Metadata categories to preserve during copying.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_metadata_preservation(mut self, preserve_metadata: LocalMetadataPreservePolicy) -> Self {
        self.preserve_metadata = preserve_metadata;
        self
    }

    /// Sets symbolic-link policy.
    ///
    /// # Parameters
    ///
    /// - `symlink`: Policy to use for symbolic-link source entries.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_symlink_policy(mut self, symlink: LocalSymlinkPolicy) -> Self {
        self.symlink = Some(symlink);
        self
    }

    /// Selects the complete source interpretation for this copy.
    ///
    /// `Auto` explicitly resets a previously configured entry or tree mode.
    /// Every mode rejects special files before creating destination parents.
    ///
    /// # Parameters
    ///
    /// - `mode`: Source interpretation to use for the copy.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_source_mode(mut self, mode: LocalCopySourceMode) -> Self {
        self.source_mode = mode;
        self
    }

    /// Requires one regular file or symbolic-link entry.
    ///
    /// Final links are copied as links without opening their targets.
    /// Directories fail with `RequirementNotMet`; special files fail with
    /// `Unsupported`.
    /// Link copies also reject required atomicity before modifying the
    /// destination; their durability depends on namespace synchronization.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_entry_source(self) -> Self {
        self.with_source_mode(LocalCopySourceMode::Entry)
    }

    /// Requires a directory-tree source.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_tree_source(self) -> Self {
        self.with_source_mode(LocalCopySourceMode::Tree)
    }

    /// Allows missing target parent directories to be created before
    /// publication. Host and Rooted file, link, and tree copies may create
    /// them before later fallible work; the exact order relative to source
    /// opening and copying depends on the backend and copied entry kind. This
    /// is a namespace side effect even when the requested target is still
    /// absent.
    ///
    /// A later copy failure does not automatically remove directories created
    /// by this option. A runtime same-entry recheck can also reject an alias
    /// after earlier parent or recursive-copy effects. Interpret failures from
    /// the returned state, partial statistics, and cleanup details; parent
    /// creation does not imply that destination content was published. If a
    /// created parent is the only recorded effect, the state is
    /// `PartiallyPublished`; `partial_stats()` does not count that directory.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_create_parent(mut self) -> Self {
        self.create_parent = true;
        self
    }

    /// Sets required publication atomicity.
    ///
    /// # Parameters
    ///
    /// - `atomicity`: Minimum publication atomicity required from the
    ///   operation.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_atomicity(mut self, atomicity: LocalAtomicityRequirement) -> Self {
        self.atomicity = atomicity;
        self
    }

    /// Sets required durability.
    ///
    /// # Parameters
    ///
    /// - `durability`: Minimum durability required from the operation.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_durability(mut self, durability: LocalDurabilityRequirement) -> Self {
        self.durability = durability;
        self
    }

    /// Limits recursive tree depth.
    ///
    /// The copied root is depth zero; each descendant consumes one level.
    ///
    /// # Parameters
    ///
    /// - `max_depth`: Maximum descendant depth; zero permits only the root.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = Some(max_depth);
        self
    }
    /// Removes the recursive tree-depth budget.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn without_max_depth(mut self) -> Self {
        self.max_depth = None;
        self
    }
    /// Limits the number of source entries processed.
    ///
    /// An entry is charged immediately before the backend processes it.
    ///
    /// # Parameters
    ///
    /// - `max_entries`: Maximum number of source entries to process.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = Some(max_entries);
        self
    }
    /// Removes the source-entry budget.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn without_max_entries(mut self) -> Self {
        self.max_entries = None;
        self
    }
    /// Limits source bytes copied.
    ///
    /// # Parameters
    ///
    /// - `max_bytes`: Maximum number of source bytes to copy.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }
    /// Removes the source-byte budget.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn without_max_bytes(mut self) -> Self {
        self.max_bytes = None;
        self
    }
    /// Limits concurrently open source directories.
    ///
    /// # Parameters
    ///
    /// - `max_open_directories`: Maximum number of source directories open at
    ///   the same time.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_max_open_directories(mut self, max_open_directories: usize) -> Self {
        self.max_open_directories = Some(max_open_directories);
        self
    }
    /// Removes the concurrently-open-directory budget.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn without_max_open_directories(mut self) -> Self {
        self.max_open_directories = None;
        self
    }
    /// Sets the maximum elapsed time for the complete copy.
    ///
    /// # Parameters
    ///
    /// - `deadline`: Maximum elapsed time allowed for the complete copy.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = Some(deadline);
        self
    }
    /// Removes the copy deadline.
    #[must_use = "use the configured copy options"]
    #[inline]
    pub const fn without_deadline(mut self) -> Self {
        self.deadline = None;
        self
    }
}

impl Default for LocalCopyOptions {
    /// Returns conservative copy defaults.
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::LocalAtomicityRequirement;
    use super::LocalCopyConflictPolicy;
    use super::LocalCopyOptions;
    use super::LocalCopySourceMode;
    use super::LocalCopyTypeConflictPolicy;
    use super::LocalDurabilityRequirement;
    use super::LocalMetadataPreservePolicy;
    use super::LocalSymlinkPolicy;

    #[test]
    fn test_copy_builders_configure_behavior_and_resource_limits() {
        let options = LocalCopyOptions::new()
            .with_conflict(LocalCopyConflictPolicy::Overwrite)
            .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
            .with_metadata_preservation(LocalMetadataPreservePolicy::Permissions)
            .with_symlink_policy(LocalSymlinkPolicy::Reject)
            .with_tree_source()
            .with_create_parent()
            .with_atomicity(LocalAtomicityRequirement::Required)
            .with_durability(LocalDurabilityRequirement::Required)
            .with_max_depth(4)
            .with_max_entries(12)
            .with_max_bytes(4096)
            .with_max_open_directories(3)
            .with_deadline(Duration::from_secs(2));

        assert_eq!(options.conflict(), LocalCopyConflictPolicy::Overwrite);
        assert_eq!(options.type_conflict(), LocalCopyTypeConflictPolicy::Replace);
        assert_eq!(options.preserve_metadata(), LocalMetadataPreservePolicy::Permissions);
        assert_eq!(options.symlink_policy_override(), Some(LocalSymlinkPolicy::Reject));
        assert_eq!(options.source_mode(), LocalCopySourceMode::Tree);
        assert!(options.creates_parent());
        assert_eq!(options.atomicity(), LocalAtomicityRequirement::Required);
        assert_eq!(options.durability(), LocalDurabilityRequirement::Required);
        assert_eq!(options.max_depth(), Some(4));
        assert_eq!(options.max_entries(), Some(12));
        assert_eq!(options.max_bytes(), Some(4096));
        assert_eq!(options.max_open_directories(), Some(3));
        assert_eq!(options.deadline(), Some(Duration::from_secs(2)));

        let reset = options
            .with_entry_source()
            .without_max_depth()
            .without_max_entries()
            .without_max_bytes()
            .without_max_open_directories()
            .without_deadline();
        assert_eq!(reset.source_mode(), LocalCopySourceMode::Entry);
        assert_eq!(reset.max_depth(), None);
        assert_eq!(reset.max_entries(), None);
        assert_eq!(reset.max_bytes(), None);
        assert_eq!(reset.max_open_directories(), None);
        assert_eq!(reset.deadline(), None);
    }

    #[test]
    fn test_tightening_copy_limits_preserves_policy_and_applies_minimums() {
        let request = LocalCopyOptions::new()
            .with_conflict(LocalCopyConflictPolicy::Overwrite)
            .with_create_parent()
            .with_max_depth(8)
            .with_max_entries(10)
            .with_max_bytes(100)
            .with_deadline(Duration::from_secs(4));
        let ceilings = LocalCopyOptions::new()
            .with_max_depth(3)
            .with_max_entries(20)
            .with_max_bytes(0)
            .with_max_open_directories(2)
            .with_deadline(Duration::from_secs(2));

        let tightened = request.tighten_resource_limits(&ceilings);
        assert_eq!(tightened.conflict(), LocalCopyConflictPolicy::Overwrite);
        assert!(tightened.creates_parent());
        assert_eq!(tightened.max_depth(), Some(3));
        assert_eq!(tightened.max_entries(), Some(10));
        assert_eq!(tightened.max_bytes(), Some(0));
        assert_eq!(tightened.max_open_directories(), Some(2));
        assert_eq!(tightened.deadline(), Some(Duration::from_secs(2)));
    }
}
