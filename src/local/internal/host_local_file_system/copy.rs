// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Host copy operations.

#[cfg(windows)]
use std::os::windows::fs::FileTypeExt;
use std::time::Instant;

use super::CopyDestinationAction;
use super::HostLocalFileSystem;
use super::LocalCopyFailure;
use super::LocalCopyMethod;
use super::LocalCopyOptions;
use super::LocalCopyOutcome;
use super::LocalCopyResult;
use super::LocalCopyStats;
use super::LocalFileError;
use super::LocalFileErrorKind;
use super::LocalFileOperation;
use super::LocalResult;
use super::LocalSymlinkPolicy;
use super::Path;
use super::PathBuf;
use super::bind_host_paths;
use super::copy_failure_indeterminate;
use super::copy_failure_published;
use super::copy_failure_unchanged;
use super::decide_copy_destination;
use super::destination_is_directory;
use super::ensure_required_directory_durability;
use super::fs;
use super::io;
use super::published_durability;
use super::sync_parent_directory;
use super::test_io_fault;
use crate::error::LocalFileEffectState;
use crate::local::internal::canonicalize_existing_prefix_with_budget;
use crate::local::internal::internal_copy_options;

impl HostLocalFileSystem {
    /// Copies through a Host namespace using an explicit symbolic-link policy.
    ///
    /// # Parameters
    ///
    /// - `source`: Native source entry.
    /// - `target`: Native destination entry.
    /// - `options`: Copy conflict, metadata, and guarantee policy.
    /// - `symlink_policy`: Policy for symbolic links encountered in a tree.
    /// - `started_at`: Original operation start, including preflight time.
    ///
    /// # Returns
    ///
    /// Structured copy statistics and achieved guarantees.
    ///
    /// # Errors
    ///
    /// Returns `LocalCopyFailure` when source inspection, copying, or required
    /// guarantees fail.
    #[allow(clippy::result_large_err)]
    pub fn copy_with_policy(
        source: &Path,
        target: &Path,
        options: &LocalCopyOptions,
        symlink_policy: LocalSymlinkPolicy,
        started_at: Instant,
    ) -> LocalCopyResult {
        Self::copy_with_policy_scoped(source, target, options, symlink_policy, started_at, None)
    }

    /// Copies through a Host namespace while constraining followed directory
    /// links to an optional canonical scope root.
    ///
    /// # Parameters
    ///
    /// - `source`: Native source entry.
    /// - `target`: Native destination entry.
    /// - `options`: Copy conflict, metadata, and guarantee policy.
    /// - `symlink_policy`: Policy for symbolic links encountered in a tree.
    /// - `started_at`: Original operation start, including preflight time.
    /// - `scope_root`: Optional canonical root that followed links must stay
    ///   beneath.
    ///
    /// # Returns
    ///
    /// Structured copy statistics and achieved guarantees.
    ///
    /// # Errors
    ///
    /// Returns `LocalCopyFailure` when source inspection, copying, or required
    /// guarantees fail.
    #[allow(clippy::result_large_err)]
    pub fn copy_with_policy_scoped(
        source: &Path,
        target: &Path,
        options: &LocalCopyOptions,
        symlink_policy: LocalSymlinkPolicy,
        started_at: Instant,
        scope_root: Option<&Path>,
    ) -> LocalCopyResult {
        let symlink_policy = options.symlink_policy_override().unwrap_or(symlink_policy);
        let copy_budget = crate::local::CopyBudget::new(internal_copy_options(
            options,
            symlink_policy,
            started_at,
        ));
        let deadline = copy_budget
            .absolute_deadline()
            .map_err(|error| copy_failure_unchanged(copy_io_error(source, target, error)))?;
        copy_budget
            .check_deadline()
            .map_err(|error| copy_failure_unchanged(copy_io_error(source, target, error)))?;
        let [bound_source, bound_target] =
            bind_host_paths([source, target]).map_err(copy_failure_unchanged)?;
        copy_budget.check_deadline().map_err(|error| {
            copy_failure_unchanged(copy_io_error(&bound_source, &bound_target, error))
        })?;
        let resolved_source =
            super::resolve_host_path_with_deadline(&bound_source, symlink_policy, false, deadline)
                .map_err(copy_failure_unchanged)?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopySourceResolved,
        );
        copy_budget.check_deadline().map_err(|error| {
            copy_failure_unchanged(copy_io_error(&bound_source, &bound_target, error))
        })?;
        let resolved_target =
            super::resolve_host_path_with_deadline(&bound_target, symlink_policy, false, deadline)
                .map_err(copy_failure_unchanged)?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyTargetResolved,
        );
        copy_budget.check_deadline().map_err(|error| {
            copy_failure_unchanged(copy_io_error(&bound_source, &bound_target, error))
        })?;
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyPathsResolved,
        );
        Self::copy_resolved_with_policy(
            &resolved_source,
            &resolved_target,
            options,
            symlink_policy,
            started_at,
            scope_root,
        )
        .map_err(|failure| {
            failure.remap_namespace(
                &bound_source,
                &bound_target,
                &resolved_source,
                &resolved_target,
                false,
                None,
            )
        })
    }

    /// Copies already-resolved Host paths while retaining backend coordinates.
    ///
    /// # Parameters
    ///
    /// - `source`: Existing absolute path used by the Host backend.
    /// - `target`: Absolute destination path used by the Host backend.
    /// - `options`: Copy conflict, metadata, and guarantee policy.
    /// - `symlink_policy`: Policy for symbolic links encountered in a tree.
    /// - `started_at`: Monotonic operation-entry instant for budget checks.
    /// - `scope_root`: Optional canonical root constraining followed links.
    ///
    /// # Returns
    ///
    /// Structured copy statistics and achieved guarantees.
    ///
    /// # Errors
    ///
    /// Returns `LocalCopyFailure` when source inspection, copying, or required
    /// guarantees fail. Paths in the failure remain backend-resolved until the
    /// caller remaps them to the logical Host namespace.
    #[allow(clippy::result_large_err)]
    fn copy_resolved_with_policy(
        source: &Path,
        target: &Path,
        options: &LocalCopyOptions,
        symlink_policy: LocalSymlinkPolicy,
        started_at: Instant,
        scope_root: Option<&Path>,
    ) -> LocalCopyResult {
        let mut internal_options = internal_copy_options(options, symlink_policy, started_at);
        let mut budget = crate::local::CopyBudget::new(internal_options);
        if let Err(error) = budget.check_deadline() {
            return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
        }
        if let Err(error) = budget.charge_entry() {
            return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
        }
        if let Some(max_entries) = internal_options.max_entries() {
            internal_options = internal_options.with_max_entries(max_entries - 1);
        }
        let implements_durability = Self::capabilities().supports_durable_file_copy();
        let implements_durability = implements_durability
            && !crate::local::test_support_enabled("local-fs-required-directory-durability");
        ensure_required_directory_durability(
            options.durability(),
            LocalFileOperation::Copy,
            source,
            target,
            implements_durability,
            "required directory durability is unavailable on this host",
        )
        .map_err(copy_failure_unchanged)?;
        let source_metadata = match test_io_fault("local-fs-copy-source-metadata") {
            Some(error) => Err(error),
            None => fs::symlink_metadata(source),
        };
        if let Err(error) = budget.check_deadline() {
            return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
        }
        let source_metadata = match source_metadata {
            Ok(metadata) => metadata,
            Err(error) => {
                return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
            }
        };
        let source_kind = crate::LocalFileMetadata::from_native(&source_metadata).kind();
        crate::local::validate_copy_source_kind(source_kind, options.source_mode()).map_err(|kind| {
            copy_failure_unchanged(
                LocalFileError::new(kind, LocalFileOperation::Copy)
                    .with_reason("copy source kind is unsupported or does not satisfy the selected source mode")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            )
        })?;
        if source_kind == crate::LocalFileKind::Directory {
            budget
                .check_deadline()
                .map_err(|error| copy_failure_unchanged(copy_io_error(source, target, error)))?;
            let canonical_source_result = fs::canonicalize(source);
            if let Err(error) = budget.check_deadline() {
                return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
            }
            let canonical_source = canonical_source_result
                .map_err(|error| copy_failure_unchanged(copy_io_error(source, target, error)))?;
            #[cfg(test)]
            crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
                crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopySourceDirectoryCanonicalized,
            );
            budget
                .check_deadline()
                .map_err(|error| copy_failure_unchanged(copy_io_error(source, target, error)))?;
            let canonical_target = canonicalize_existing_prefix_with_budget(target, &budget)
                .map_err(|error| copy_failure_unchanged(copy_io_error(source, target, error)))?;
            if canonical_source.starts_with(&canonical_target)
                || canonical_target.starts_with(&canonical_source)
            {
                return Err(copy_failure_unchanged(
                    LocalFileError::new(LocalFileErrorKind::InvalidPath, LocalFileOperation::Copy)
                        .with_reason("source and destination directories must not overlap")
                        .with_path(source.to_path_buf())
                        .with_target(target.to_path_buf()),
                ));
            }
        }
        reject_copy_alias(source, target, &source_metadata, &budget)
            .map_err(copy_failure_unchanged)?;
        if crate::local::copy_source_guarantee_unavailable(
            source_kind,
            options.atomicity(),
            options.durability(),
        ) {
            return Err(copy_failure_unchanged(
                LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::Copy)
                    .with_reason("required copy guarantees are unavailable for directory and symbolic-link sources")
                    .with_path(source.to_path_buf())
                    .with_target(target.to_path_buf()),
            ));
        }
        if source_metadata.file_type().is_symlink() {
            return copy_symlink_entry(source, target, options, symlink_policy, &mut budget);
        }
        let effective_metadata = &source_metadata;

        let source_is_directory = effective_metadata.file_type().is_dir();
        if source_is_directory {
            let parent_dirs_to_sync = match prepare_copy_parent(target, options, &budget) {
                Ok(paths) => paths,
                Err((error, created)) => {
                    let failure = copy_failure_unchanged(copy_io_error(source, target, error));
                    return Err(if !created.is_empty() {
                        failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
                    } else {
                        failure
                    });
                }
            };
            #[cfg(test)]
            crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
                crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyParentPreparationComplete,
            );
            if let Err(error) = budget.check_deadline() {
                let failure = copy_failure_unchanged(copy_io_error(source, target, error));
                return Err(if parent_dirs_to_sync.is_empty() {
                    failure
                } else {
                    failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
                });
            }
            let stats = match scope_root {
                Some(scope_root) => crate::local::copy_dir_all_with_paths_scoped(
                    source,
                    target,
                    internal_options,
                    scope_root,
                ),
                None => crate::local::copy_dir_all_with_paths(source, target, internal_options),
            };
            let stats = match stats {
                Ok(stats) => stats,
                Err(error) => {
                    return Err(copy_pipeline_failure_with_parent_effect(
                        source,
                        target,
                        error,
                        !parent_dirs_to_sync.is_empty(),
                    ));
                }
            };
            if stats.was_fully_skipped() {
                return Ok(LocalCopyOutcome::new(
                    LocalCopyStats::from_internal(stats),
                    LocalCopyMethod::Recursive,
                    false,
                    false,
                    crate::LocalMetadataPreservePolicy::None,
                ));
            }
            return Ok(LocalCopyOutcome::new(
                LocalCopyStats::from_internal(stats),
                LocalCopyMethod::Recursive,
                false,
                false,
                if stats.permissions_applied > 0 {
                    options.preserve_metadata()
                } else {
                    crate::LocalMetadataPreservePolicy::None
                },
            ));
        }
        let target_kind_result = destination_is_directory(target);
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyTargetKindInspected,
        );
        if let Err(error) = budget.check_deadline() {
            return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
        }
        let target_is_directory = match target_kind_result {
            Ok(target_is_directory) => target_is_directory,
            Err(error) => {
                return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
            }
        };
        if crate::local::copy_file_replace_requires_atomicity(
            source_is_directory,
            options.atomicity(),
            options.type_conflict(),
            target_is_directory,
        ) {
            return Err(copy_failure_unchanged(
                LocalFileError::new(
                    LocalFileErrorKind::RequirementNotMet,
                    LocalFileOperation::Copy,
                )
                .with_reason("required atomic replacement is unavailable for this copy")
                .with_path(source.to_path_buf())
                .with_target(target.to_path_buf()),
            ));
        }

        let parent_dirs_to_sync = match prepare_copy_parent(target, options, &budget) {
            Ok(paths) => paths,
            Err((error, created)) => {
                let failure = copy_failure_unchanged(copy_io_error(source, target, error));
                return Err(if created.is_empty() {
                    failure
                } else {
                    failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
                });
            }
        };
        #[cfg(test)]
        crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
            crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyParentPreparationComplete,
        );
        if let Err(error) = budget.check_deadline() {
            let failure = copy_failure_unchanged(copy_io_error(source, target, error));
            return Err(if parent_dirs_to_sync.is_empty() {
                failure
            } else {
                failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
            });
        }

        let mut stats = crate::local::LocalCopyDirStats::default();
        if let Err(error) = crate::local::copy_file_with_options(
            source,
            target,
            internal_options,
            &mut stats,
            &mut budget,
        ) {
            return Err(copy_pipeline_failure_with_parent_effect(
                source,
                target,
                error,
                !parent_dirs_to_sync.is_empty(),
            ));
        }
        if stats.was_fully_skipped() {
            return Ok(LocalCopyOutcome::new(
                LocalCopyStats::from_internal(stats),
                LocalCopyMethod::StagedFile,
                false,
                false,
                crate::LocalMetadataPreservePolicy::None,
            ));
        }
        let parent_durable = published_durability(
            options.durability(),
            || {
                sync_parent_directory(target)
                    .and_then(|()| sync_created_parent_directories(&parent_dirs_to_sync))
            },
            LocalFileOperation::Copy,
            source,
            target,
        )
        .map_err(|error| copy_failure_published(error, LocalCopyStats::from_internal(stats)))?;
        let durable = stats.files_durable() && parent_durable;
        let public_stats = LocalCopyStats::from_internal(stats);
        Ok(LocalCopyOutcome::new(
            public_stats,
            LocalCopyMethod::StagedFile,
            stats.atomic_publication(),
            durable,
            if public_stats.permissions_applied() > 0 {
                options.preserve_metadata()
            } else {
                crate::LocalMetadataPreservePolicy::None
            },
        ))
    }
}

/// Creates missing copy target parents and returns directories requiring sync.
///
/// Returns newly observed missing ancestors in shallow-to-deep order, or an
/// empty list when parent creation is disabled. Inspection or creation errors
/// propagate; successfully created ancestors are not rolled back.
///
/// # Parameters
///
/// - `target`: Destination path whose missing parents may be created.
/// - `options`: Copy policy controlling whether parents are created.
///
/// # Returns
///
/// Paths of newly created parent directories in shallow-to-deep order.
///
/// # Errors
///
/// Returns the first inspection or directory-creation error.
#[inline]
fn prepare_copy_parent(
    target: &Path,
    options: &LocalCopyOptions,
    budget: &crate::local::CopyBudget,
) -> Result<Vec<PathBuf>, (io::Error, Vec<PathBuf>)> {
    if !options.creates_parent() {
        return Ok(Vec::new());
    }
    crate::local::internal::ensure_parent_path_with_budget(target, budget)
}

/// Copies a final symbolic-link entry without dereferencing it.
///
/// The caller has validated source mode, required atomicity, and platform
/// durability support. Applies destination conflict policy, checks the
/// deadline, then creates parents and publishes the stored link target.
/// Returns native or budget failures with the strongest known destination
/// state. Successful required durability synchronizes the target parent and
/// all newly created ancestor entries.
///
/// # Parameters
///
/// - `source`: Final symbolic-link entry to reproduce without following it.
/// - `target`: Destination path for the new symbolic link.
/// - `options`: Conflict, parent-creation, and durability policies.
/// - `symlink_policy`: Policy used when replacing an existing destination
///   directory.
/// - `budget`: Shared copy budget used for deadline and deletion checks.
///
/// # Returns
///
/// Copy statistics and the achieved publication and durability guarantees.
///
/// # Errors
///
/// Returns a structured failure containing the strongest known destination
/// state when inspection, deletion, creation, budget, or required durability
/// work fails.
#[allow(clippy::result_large_err)]
fn copy_symlink_entry(
    source: &Path,
    target: &Path,
    options: &LocalCopyOptions,
    symlink_policy: LocalSymlinkPolicy,
    budget: &mut crate::local::CopyBudget,
) -> LocalCopyResult {
    let existing_result = fs::symlink_metadata(target);
    if let Err(error) = budget.check_deadline() {
        return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
    }
    let existing = match existing_result {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
        }
    };
    let existing_is_directory = existing
        .as_ref()
        .map(|metadata| metadata.file_type().is_dir());
    let action = decide_copy_destination(
        false,
        existing_is_directory,
        options.conflict(),
        options.type_conflict(),
    );
    let action = match action {
        Some(action) => action,
        None => {
            return Err(copy_failure_unchanged(copy_io_error(
                source,
                target,
                io::Error::from(io::ErrorKind::AlreadyExists),
            )));
        }
    };
    if action == CopyDestinationAction::Skip {
        return Ok(LocalCopyOutcome::new(
            LocalCopyStats::skipped_one(),
            LocalCopyMethod::StagedFile,
            false,
            false,
            crate::LocalMetadataPreservePolicy::None,
        ));
    }
    if crate::local::copy_metadata_guarantee_unavailable(
        crate::LocalFileKind::Symlink,
        options.preserve_metadata(),
    ) {
        return Err(copy_failure_unchanged(
            LocalFileError::new(
                LocalFileErrorKind::RequirementNotMet,
                LocalFileOperation::Copy,
            )
            .with_reason(
                "portable permission metadata cannot be preserved for a symbolic-link source",
            )
            .with_path(source.to_path_buf())
            .with_target(target.to_path_buf()),
        ));
    }
    debug_assert!(matches!(
        action,
        CopyDestinationAction::Create | CopyDestinationAction::Replace
    ));
    let link_target_result = fs::read_link(source);
    if let Err(error) = budget.check_deadline() {
        return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
    }
    let link_target = match link_target_result {
        Ok(target) => target,
        Err(error) => {
            return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
        }
    };
    let source_is_directory_result = symlink_source_is_directory(source);
    if let Err(error) = budget.check_deadline() {
        return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
    }
    let source_is_directory = match source_is_directory_result {
        Ok(value) => value,
        Err(error) => return Err(copy_failure_unchanged(copy_io_error(source, target, error))),
    };
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostSymlinkKindInspected,
    );
    if let Err(error) = budget.check_deadline() {
        return Err(copy_failure_unchanged(copy_io_error(source, target, error)));
    }
    let parent_dirs_to_sync = match prepare_copy_parent(target, options, budget) {
        Ok(paths) => paths,
        Err((error, created)) => {
            let failure = copy_failure_unchanged(copy_io_error(source, target, error));
            return Err(if created.is_empty() {
                failure
            } else {
                failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
            });
        }
    };
    #[cfg(test)]
    crate::tests::rooted::support::resolution_observation_tests::reach_deadline_boundary(
        crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary::HostCopyParentPreparationComplete,
    );
    if let Err(error) = budget.check_deadline() {
        let failure = copy_failure_unchanged(copy_io_error(source, target, error));
        return Err(if parent_dirs_to_sync.is_empty() {
            failure
        } else {
            failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
        });
    }
    let mut destination_removed = false;
    if action == CopyDestinationAction::Replace {
        let (delete_options, started_at) = budget.deletion_options();
        let remove_result = match existing.as_ref() {
            Some(metadata) if metadata.file_type().is_dir() => {
                HostLocalFileSystem::delete_directory_with_policy(
                    target,
                    &delete_options,
                    symlink_policy,
                    started_at,
                )
                .map(|_| ())
                .map_err(|delete_error| {
                    let state = match delete_error.effect_state() {
                        Some(
                            LocalFileEffectState::PartiallyApplied | LocalFileEffectState::Applied,
                        ) => crate::LocalCopyFailureState::PartiallyPublished,
                        Some(LocalFileEffectState::Indeterminate) => {
                            crate::LocalCopyFailureState::Indeterminate
                        }
                        Some(LocalFileEffectState::Unchanged) => {
                            crate::LocalCopyFailureState::Unchanged
                        }
                        None => crate::LocalCopyFailureState::Indeterminate,
                    };
                    let error = LocalFileError::from_io(
                        LocalFileOperation::Copy,
                        Some(source.to_path_buf()),
                        Some(target.to_path_buf()),
                        delete_error.into_io_error(),
                    );
                    LocalCopyFailure::new(error, state, LocalCopyStats::default(), None, None)
                })
            }
            #[cfg(windows)]
            Some(metadata) if metadata.file_type().is_symlink_dir() => {
                crate::local::internal::file_move::remove_directory_symlink(target).map_err(
                    |error| copy_failure_indeterminate(copy_io_error(source, target, error)),
                )
            }
            _ => fs::remove_file(target)
                .map_err(|error| copy_failure_indeterminate(copy_io_error(source, target, error))),
        };
        remove_result?;
        destination_removed = true;
    }
    if let Err(error) = budget.check_deadline() {
        let copy_error = copy_io_error(source, target, error);
        return Err(if destination_removed {
            LocalCopyFailure::new(
                copy_error,
                crate::LocalCopyFailureState::PartiallyPublished,
                LocalCopyStats::default(),
                None,
                None,
            )
        } else {
            copy_failure_unchanged(copy_error)
        });
    }
    let create_result = test_io_fault("local-fs-copy-symlink-create").map_or_else(
        || create_symlink_entry(&link_target, source_is_directory, target),
        Err,
    );
    if let Err(error) = create_result {
        let failure = copy_io_error(source, target, error);
        return if action == CopyDestinationAction::Replace {
            Err(copy_failure_indeterminate(failure))
        } else if !parent_dirs_to_sync.is_empty() {
            Err(copy_failure_unchanged(failure)
                .with_state(crate::LocalCopyFailureState::PartiallyPublished))
        } else {
            Err(copy_failure_unchanged(failure))
        };
    }
    let stats = crate::local::LocalCopyDirStats {
        files: 1,
        symlinks: 1,
        overwritten: u64::from(existing.is_some()),
        files_durable: false,
        ..Default::default()
    };
    let public_stats = LocalCopyStats::from_internal(stats);
    let durable = match options.durability() {
        crate::LocalDurabilityRequirement::NotRequired => false,
        crate::LocalDurabilityRequirement::Preferred => sync_parent_directory(target)
            .and_then(|()| sync_created_parent_directories(&parent_dirs_to_sync))
            .is_ok(),
        crate::LocalDurabilityRequirement::Required => {
            if let Err(error) = sync_parent_directory(target)
                .and_then(|()| sync_created_parent_directories(&parent_dirs_to_sync))
            {
                return Err(copy_failure_published(
                    copy_io_error(source, target, error),
                    public_stats,
                ));
            }
            true
        }
    };
    Ok(LocalCopyOutcome::new(
        public_stats,
        LocalCopyMethod::StagedFile,
        false,
        durable,
        crate::LocalMetadataPreservePolicy::None,
    ))
}

/// Determines whether a source symbolic link points to a directory link.
///
/// Windows needs this distinction when creating a symbolic link. Other
/// platforms do not require it and return `false` without inspecting `source`.
///
/// # Parameters
///
/// - `source`: Symbolic link whose entry type is inspected on Windows.
///
/// # Returns
///
/// `Ok(true)` for a Windows directory symbolic link and `Ok(false)` otherwise.
///
/// # Errors
///
/// Returns a native metadata error if the Windows source link cannot be
/// inspected.
fn symlink_source_is_directory(source: &Path) -> io::Result<bool> {
    #[cfg(windows)]
    {
        Ok(fs::symlink_metadata(source)?.file_type().is_symlink_dir())
    }
    #[cfg(not(windows))]
    {
        let _ = source;
        Ok(false)
    }
}

/// Creates a symbolic link entry with platform-specific directory handling.
///
/// # Parameters
///
/// * `link_target` is the stored path target of the symbolic link.
/// * `source_is_directory` indicates whether the source link points to a
///   directory.
/// * `target` is the destination path for the new link.
fn create_symlink_entry(
    link_target: &Path,
    source_is_directory: bool,
    target: &Path,
) -> io::Result<()> {
    #[cfg(not(windows))]
    let _ = source_is_directory;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(link_target, target)
    }
    #[cfg(windows)]
    {
        if source_is_directory {
            std::os::windows::fs::symlink_dir(link_target, target)
        } else {
            std::os::windows::fs::symlink_file(link_target, target)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (link_target, source_is_directory, target);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symbolic links are unsupported on this platform",
        ))
    }
}

/// Synchronizes newly created copy target parents from deepest to shallowest.
///
/// Returns the first Unix parent synchronization error. Other platforms
/// perform no work here; required durability is rejected by capability checks.
///
/// # Parameters
///
/// - `paths`: Newly created parent directories in shallow-to-deep order.
///
/// # Returns
///
/// `Ok(())` after synchronizing the applicable parent directories.
///
/// # Errors
///
/// Returns the first Unix parent-directory synchronization error.
fn sync_created_parent_directories(paths: &[PathBuf]) -> io::Result<()> {
    #[cfg(unix)]
    {
        for path in paths.iter().rev() {
            sync_parent_directory(path)?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        Ok(())
    }
}

/// Rejects textual self-copy and native hard-link aliases.
///
/// # Parameters
///
/// - `source`: Bound source path.
/// - `target`: Bound destination path.
/// - `source_metadata`: Final-entry source metadata.
///
/// # Errors
///
/// Returns `LocalFileError` when both paths identify the same entry, or when
/// target metadata or native file identity cannot be inspected.
fn reject_copy_alias(
    source: &Path,
    target: &Path,
    source_metadata: &fs::Metadata,
    budget: &crate::local::CopyBudget,
) -> LocalResult<()> {
    if source == target {
        return Err(copy_alias_error(source, target));
    }
    let target_metadata_result = test_io_fault("local-fs-copy-target-metadata")
        .map_or_else(|| fs::symlink_metadata(target), Err);
    budget
        .check_deadline()
        .map_err(|error| copy_io_error(source, target, error))?;
    let target_metadata = match target_metadata_result {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(error) => return Err(copy_io_error(source, target, error)),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        if source_metadata.dev() == target_metadata.dev()
            && source_metadata.ino() == target_metadata.ino()
        {
            return Err(copy_alias_error(source, target));
        }
    }
    #[cfg(windows)]
    {
        if source_metadata.file_type().is_dir() || target_metadata.file_type().is_dir() {
            return Ok(());
        }
        if !source_metadata.file_type().is_symlink() && !target_metadata.file_type().is_symlink() {
            let source_identity_result = windows_file_identity(source);
            budget
                .check_deadline()
                .map_err(|error| copy_io_error(source, target, error))?;
            let source_identity =
                source_identity_result.map_err(|error| copy_io_error(source, target, error))?;
            let target_identity_result = windows_file_identity(target);
            budget
                .check_deadline()
                .map_err(|error| copy_io_error(source, target, error))?;
            let target_identity =
                target_identity_result.map_err(|error| copy_io_error(source, target, error))?;
            if source_identity == target_identity {
                return Err(copy_alias_error(source, target));
            }
        }
    }
    Ok(())
}

/// Returns the stable Windows identity for a final filesystem entry.
///
/// # Parameters
///
/// - `path`: Entry whose identity is required.
///
/// # Returns
///
/// The volume serial number and file index reported by the opened handle.
///
/// # Errors
///
/// Returns an I/O error when the entry cannot be opened or Windows cannot
/// inspect its handle.
#[cfg(windows)]
fn windows_file_identity(path: &Path) -> io::Result<(u32, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    use windows_sys::Win32::Storage::FileSystem::GetFileInformationByHandle;

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` owns a live handle and `information` is a correctly sized
    // writable buffer for `GetFileInformationByHandle`.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut information) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let file_index =
        (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow);
    Ok((information.dwVolumeSerialNumber, file_index))
}

/// Creates a structured source/target alias error.
///
/// # Parameters
///
/// - `source`: Bound source path.
/// - `target`: Bound destination path.
///
/// # Returns
///
/// Invalid-path error for a copy alias.
#[inline]
fn copy_alias_error(source: &Path, target: &Path) -> LocalFileError {
    LocalFileError::new(LocalFileErrorKind::InvalidPath, LocalFileOperation::Copy)
        .with_path(source.to_path_buf())
        .with_target(target.to_path_buf())
}

/// Converts a pipeline failure into a lossless public copy failure.
///
/// # Parameters
///
/// - `source`: Resolved source path associated with the failed copy.
/// - `target`: Resolved destination path associated with the failed copy.
/// - `error`: Internal directory-copy failure to preserve in the public error.
///
/// # Returns
///
/// A public copy failure retaining the internal failure details.
#[inline]
fn copy_pipeline_failure(
    source: &Path,
    target: &Path,
    error: crate::local::LocalCopyDirError,
) -> LocalCopyFailure {
    LocalCopyFailure::from_copy_dir_error(source, target, error)
}

/// Combines a known parent creation with a recursive-copy failure that proves
/// the final file was never committed.
///
/// # Parameters
///
/// - `source`: Resolved source path associated with the failed copy.
/// - `target`: Resolved destination path associated with the failed copy.
/// - `error`: Internal directory-copy failure to preserve.
/// - `parent_created`: Whether this operation created a destination parent.
///
/// # Returns
///
/// A copy failure that includes the parent creation effect when applicable.
#[inline]
fn copy_pipeline_failure_with_parent_effect(
    source: &Path,
    target: &Path,
    error: crate::local::LocalCopyDirError,
    parent_created: bool,
) -> LocalCopyFailure {
    let precommit_file_failure = error.stage() == crate::LocalCopyDirStage::CopyFileContents
        && error.cleanup_error().is_none()
        && matches!(
            error.atomic_destination_state(),
            None | Some(crate::LocalAtomicDestinationState::Unchanged)
        )
        && matches!(
            error.failure_state(),
            None | Some(crate::LocalCopyFailureState::Unchanged)
        );
    let failure = copy_pipeline_failure(source, target, error);
    if parent_created
        && (failure.state() == crate::LocalCopyFailureState::Unchanged || precommit_file_failure)
    {
        failure.with_state(crate::LocalCopyFailureState::PartiallyPublished)
    } else {
        failure
    }
}

/// Adds both copy paths to a native I/O failure.
///
/// # Parameters
///
/// - `source`: Bound source path.
/// - `target`: Bound destination path.
/// - `error`: Native I/O failure.
///
/// # Returns
///
/// Structured copy error.
#[inline]
fn copy_io_error(source: &Path, target: &Path, error: io::Error) -> LocalFileError {
    LocalFileError::from_io(
        LocalFileOperation::Copy,
        Some(source.to_path_buf()),
        Some(target.to_path_buf()),
        error,
    )
}

#[cfg(test)]
mod deadline_preflight_tests {
    use std::time::Duration;
    use std::time::Instant;

    use super::HostLocalFileSystem;
    use crate::LocalCopyOptions;
    use crate::LocalSymlinkPolicy;
    use crate::tests::rooted::support::resolution_observation_tests as observations;
    use crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary;

    #[test]
    fn test_host_copy_deadline_after_source_directory_canonicalization_preserves_target() {
        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("source");
        let target = fixture.path().join("target");
        std::fs::create_dir(&source).expect("source directory");
        std::fs::write(source.join("entry"), b"source").expect("source entry");
        std::fs::write(&target, b"existing").expect("destination file");
        let _clock = observations::DeadlineClockGuard::expire_at(
            DeadlineBoundary::HostCopySourceDirectoryCanonicalized,
        );

        let failure = HostLocalFileSystem::copy_with_policy_scoped(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
            LocalSymlinkPolicy::FollowWithinScope,
            Instant::now(),
            None,
        )
        .expect_err(
            "deadline after native canonicalization must stop before target canonicalization",
        );

        assert_eq!(
            std::io::ErrorKind::TimedOut,
            failure.error().io_error_kind()
        );
        assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
        assert_eq!(b"existing", std::fs::read(target).unwrap().as_slice());
    }

    #[test]
    fn test_host_copy_unrepresentable_deadline_is_mapped_before_path_resolution() {
        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("source");
        let target = fixture.path().join("target");
        std::fs::write(&source, b"source").expect("source file");

        let failure = HostLocalFileSystem::copy_with_policy_scoped(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::MAX),
            LocalSymlinkPolicy::FollowWithinScope,
            Instant::now(),
            None,
        )
        .expect_err("unrepresentable deadline must fail before path resolution");

        assert_eq!(
            std::io::ErrorKind::InvalidInput,
            failure.error().io_error_kind()
        );
        assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
        assert!(!target.exists());
    }
}
