// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Symbolic-link copy publication.

use std::io;
use std::io::ErrorKind;

use super::CopyBudget;
use super::EntryKind;
use super::Error;
use super::Options;
use super::Path;
use super::Root;
use super::Stage;
use super::Statistics;
use super::deletion_failure_hint;
use super::destination::checked_add;
use super::destination::error;
use super::destination::optional_metadata;
use super::mark_partial_after_removal;
use crate::local::CopyDestinationAction;
use crate::local::RootedSymlinkCreateFailureState;
use crate::local::decide_copy_destination;

/// Copies a symbolic-link entry without dereferencing its stored target.
///
/// # Parameters
///
/// - `root`: Provides confined access to the source and destination entries.
/// - `source`: Identifies the symbolic link to copy.
/// - `destination`: Identifies the destination entry to create or replace.
/// - `options`: Supplies conflict handling policies for the destination.
/// - `statistics`: Carries copy counters accumulated before this entry.
/// - `budget`: Enforces shared copy limits and deadline constraints.
///
/// # Returns
///
/// Returns updated copy statistics after publishing the symbolic link.
/// Skipped entries increment the skipped count without reading the source
/// target.
///
/// # Errors
///
/// Returns a structured copy failure when destination preparation, source-link
/// inspection, deadline enforcement, or final link publication fails. If an
/// existing destination was removed before publication failed, the error stage
/// records that the operation left a partial result.
pub(super) fn copy_symlink(
    root: &Root,
    source: &Path,
    destination: &Path,
    options: &Options,
    mut statistics: Statistics,
    budget: &mut CopyBudget,
) -> Result<Statistics, Error> {
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopySymlinkBeforeSourceMetadata,
    );
    budget
        .check_deadline()
        .map_err(|source_error| error(Stage::PrepareDestination, source, destination, statistics, source_error))?;
    let source_metadata_result = root.symlink_metadata(source);
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopySymlinkSourceMetadataInspected,
    );
    budget
        .check_deadline()
        .map_err(|source_error| error(Stage::InspectSourceEntry, source, destination, statistics, source_error))?;
    let source_metadata = source_metadata_result
        .map_err(|source_error| error(Stage::InspectSourceEntry, source, destination, statistics, source_error))?;
    let destination_metadata_result = optional_metadata(root, destination);
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedCopySymlinkDestinationMetadataInspected,
    );
    budget
        .check_deadline()
        .map_err(|source_error| error(Stage::PrepareDestination, source, destination, statistics, source_error))?;
    let destination_metadata = match destination_metadata_result {
        Ok(metadata) => metadata,
        Err(source_error) => {
            return Err(error(
                Stage::PrepareDestination,
                source,
                destination,
                statistics,
                source_error,
            ));
        }
    };
    if destination_metadata
        .as_ref()
        .is_some_and(|metadata| source_metadata.is_same_file(metadata))
    {
        return Err(error(
            Stage::PrepareDestination,
            source,
            destination,
            statistics,
            io::Error::new(
                ErrorKind::InvalidInput,
                "rooted copy source and destination identify the same link entry",
            ),
        ));
    }
    let destination_is_directory = match destination_metadata.as_ref() {
        Some(metadata) => metadata.kind() == EntryKind::Directory,
        None => false,
    };
    let action = decide_copy_destination(
        false,
        destination_metadata.as_ref().map(|_| destination_is_directory),
        options.conflict_policy(),
        options.type_conflict_policy(),
    );
    let action = match action {
        Some(action) => action,
        None => {
            return Err(error(
                Stage::PrepareDestination,
                source,
                destination,
                statistics,
                io::Error::from(ErrorKind::AlreadyExists),
            ));
        }
    };
    let replaced_existing = action == CopyDestinationAction::Replace;
    match action {
        CopyDestinationAction::Skip => {
            statistics.skipped =
                checked_add(statistics.skipped, 1, source, destination, statistics)?;
            return Ok(statistics);
        }
        CopyDestinationAction::Replace => {}
        CopyDestinationAction::Create => {}
        CopyDestinationAction::Merge => {
            unreachable!("a symbolic link destination cannot require merge")
        }
    }
    if options.source_mode() != crate::LocalCopySourceMode::Tree
        && options.preserves_permissions()
        && crate::local::copy_metadata_guarantee_unavailable(
            crate::LocalFileKind::Symlink,
            crate::LocalMetadataPreservePolicy::Permissions,
        )
    {
        return Err(error(
            Stage::InspectSourceEntry,
            source,
            destination,
            statistics,
            io::Error::new(
                ErrorKind::Unsupported,
                "portable permission metadata cannot be preserved for a symbolic-link source",
            ),
        )
        .with_local_kind(crate::LocalFileErrorKind::RequirementNotMet));
    }
    let link_target = match root.read_link(source) {
        Ok(target) => target,
        Err(source_error) => {
            return Err(error(
                Stage::InspectSourceEntry,
                source,
                destination,
                statistics,
                source_error,
            ));
        }
    };
    if let Err(source_error) = budget.check_deadline() {
        return Err(error(
            Stage::InspectSourceEntry,
            source,
            destination,
            statistics,
            source_error,
        ));
    }
    #[cfg(windows)]
    let targets_directory = root
        .symlink_targets_directory(source)
        .map_err(|source_error| error(Stage::InspectSourceEntry, source, destination, statistics, source_error))?;
    #[cfg(not(windows))]
    let targets_directory = false;
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::RootedLinkKindInspected,
    );
    if let Err(source_error) = budget.check_deadline() {
        return Err(error(
            Stage::PrepareDestination,
            source,
            destination,
            statistics,
            source_error,
        ));
    }
    let mut destination_removed = false;
    if replaced_existing {
        if destination_is_directory {
            let (delete_options, started_at) = budget.deletion_options();
            root.remove_tree_typed_with_options(destination, delete_options, started_at)
                .map_err(|delete_error| {
                    let failure_hint = deletion_failure_hint(&delete_error);
                    let mut copy_error = error(
                        Stage::PrepareDestination,
                        source,
                        destination,
                        statistics,
                        delete_error.into_io_error(),
                    );
                    if let Some(failure_hint) = failure_hint {
                        copy_error = copy_error.with_failure_state(failure_hint);
                    }
                    copy_error
                })?;
        } else {
            root.remove_file(destination).map_err(|source_error| {
                error(Stage::PrepareDestination, source, destination, statistics, source_error)
            })?;
        }
        destination_removed = true;
    }
    if let Err(source_error) = budget.check_deadline() {
        return Err(mark_partial_after_removal(
            error(Stage::PrepareDestination, source, destination, statistics, source_error),
            destination_removed,
        ));
    }
    root.create_symlink_for_copy(&link_target, destination, targets_directory)
        .map_err(|failure| {
            let (state, primary, cleanup) = failure.into_parts();
            let stage = publication_failure_stage(state, replaced_existing);
            let failure = error(stage, source, destination, statistics, primary);
            let failure = match cleanup {
                Some(cleanup) => failure.with_cleanup_error(cleanup),
                None => failure,
            };
            mark_partial_after_removal(failure, destination_removed)
        })?;
    let files = checked_add(statistics.files, 1, source, destination, statistics)?;
    let symlinks = checked_add(statistics.symlinks, 1, source, destination, statistics)?;
    statistics.files = files;
    statistics.symlinks = symlinks;
    if destination_metadata.is_some() {
        statistics.overwritten = checked_add(statistics.overwritten, 1, source, destination, statistics)?;
    }
    statistics.non_atomic_publication = true;
    statistics.files_durable = false;
    Ok(statistics)
}

#[cfg(all(test, unix))]
mod rooted_copy_contract_tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use tempfile::tempdir;

    use super::CopyBudget;
    use super::Options;
    use super::Path;
    use super::Root;
    use super::Statistics;
    use super::copy_symlink;
    use crate::LocalCopyConflictPolicy;
    use crate::LocalCopySourceMode;
    use crate::LocalFileErrorKind;
    use crate::local::LocalCopyDirOptions;

    fn entry_options(conflict: LocalCopyConflictPolicy) -> Options {
        LocalCopyDirOptions::new()
            .with_conflict(conflict)
            .preserve_permissions()
            .with_source_mode(LocalCopySourceMode::Entry)
    }

    #[test]
    fn test_skip_existing_target_does_not_require_link_permissions() {
        let directory = tempdir().expect("temporary directory should be created");
        symlink("retained-target", directory.path().join("source-link"))
            .expect("source symbolic link should be created");
        fs::write(directory.path().join("target"), b"keep existing target")
            .expect("existing destination should be created");
        let root = Root::open(directory.path()).expect("root authority should open");
        let source = Path::new("source-link").expect("source path should be valid");
        let destination = Path::new("target").expect("destination path should be valid");
        let options = entry_options(LocalCopyConflictPolicy::Skip);
        let mut budget = CopyBudget::new(options);

        let statistics = copy_symlink(
            &root,
            &source,
            &destination,
            &options,
            Statistics::default(),
            &mut budget,
        )
        .expect("confirmed Skip should not require publishing link permissions");

        assert_eq!(1, statistics.skipped);
        assert_eq!(0, statistics.files);
        assert_eq!(0, statistics.symlinks);
        assert_eq!(0, statistics.overwritten);
        assert_eq!(
            b"keep existing target",
            fs::read(directory.path().join("target"))
                .expect("existing destination should remain")
                .as_slice()
        );
    }

    #[test]
    fn test_link_permission_requirement_rejects_before_parent_creation() {
        let directory = tempdir().expect("temporary directory should be created");
        symlink("retained-target", directory.path().join("source-link"))
            .expect("source symbolic link should be created");
        let parent = directory.path().join("missing-parent");
        let root = Root::open(directory.path()).expect("root authority should open");
        let source = Path::new("source-link").expect("source path should be valid");
        let destination =
            Path::new("missing-parent/target").expect("destination path should be valid");
        let options = entry_options(LocalCopyConflictPolicy::Fail);
        let mut budget = CopyBudget::new(options);

        let error = copy_symlink(
            &root,
            &source,
            &destination,
            &options,
            Statistics::default(),
            &mut budget,
        )
        .expect_err("actual symbolic-link publication requires unavailable permissions");

        assert_eq!(
            Some(LocalFileErrorKind::RequirementNotMet),
            error.local_kind()
        );
        assert!(!parent.exists(), "destination parent should remain absent");
        assert!(
            !parent.join("target").exists(),
            "destination should remain absent"
        );
    }
}

/// Maps native publication facts plus prior destination removal into the
/// strongest end-to-end copy state.
///
/// # Parameters
///
/// - `state`: Describes the native destination state after link creation
///   failed.
/// - `replaced_existing`: Indicates whether the previous destination was
///   removed before publication was attempted.
fn publication_failure_stage(state: RootedSymlinkCreateFailureState, replaced_existing: bool) -> Stage {
    match state {
        RootedSymlinkCreateFailureState::Unchanged if replaced_existing => Stage::PublishSymlinkPartially,
        RootedSymlinkCreateFailureState::Unchanged => Stage::PublishSymlinkUnchanged,
        #[cfg(windows)]
        RootedSymlinkCreateFailureState::PartiallyPublished => Stage::PublishSymlinkPartially,
        #[cfg(windows)]
        RootedSymlinkCreateFailureState::Indeterminate => Stage::PublishSymlinkIndeterminate,
    }
}

#[cfg(test)]
mod tests {
    use super::RootedSymlinkCreateFailureState;
    use super::Stage;
    use super::publication_failure_stage;

    /// Verifies rollback before any destination change preserves unchanged.
    #[test]
    fn test_publication_failure_without_replacement_is_unchanged() {
        assert_eq!(
            Stage::PublishSymlinkUnchanged,
            publication_failure_stage(RootedSymlinkCreateFailureState::Unchanged, false),
        );
    }

    /// Verifies deleting an old destination prevents an unchanged result even
    /// when publication rolls back its new placeholder.
    #[test]
    fn test_publication_failure_after_replacement_is_partial() {
        assert_eq!(
            Stage::PublishSymlinkPartially,
            publication_failure_stage(RootedSymlinkCreateFailureState::Unchanged, true),
        );
    }
}
