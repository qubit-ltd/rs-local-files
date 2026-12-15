// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use crate::LocalFileError;
use crate::LocalFileErrorKind;
use crate::LocalFileKind;
use crate::LocalFileOperation;
use crate::LocalResult;
use crate::directory::LocalStagedDirectory;
use crate::directory::tree_validation::LocalTreeEntry;
use crate::directory::tree_validation::LocalTreeValidationOptions;
use crate::error::LocalResourceKind;
use crate::error::LocalResourceLimitError;
use crate::observation::LocalFileIdentity;
use crate::observation::LocalObservationRequirement;
use crate::options::LocalListOptions;
use crate::policy::LocalPrivacyRequirement;
use crate::policy::LocalSymlinkPolicy;

/// Maps expected relative paths to their required kind and observation state.
///
/// The borrowed keys remain valid for the duration of tree verification, and
/// the boolean records whether each expected entry has been observed.
type ExpectedIndex<'a> = HashMap<&'a Path, (LocalFileKind, bool)>;

/// Tracks native hard-link counts and observed occurrences by file identity.
///
/// The stored count detects changes during verification; the occurrence count
/// is compared with it to identify links outside the staged tree.
type LinkCounts = HashMap<LocalFileIdentity, (u64, usize)>;

/// Verifies a staged tree in one entry-only pass.
///
/// Expected paths are indexed by borrowed path references after their encoded
/// bytes are charged. The name-byte ceiling covers these paths plus observed
/// logical paths, not allocator or hash-table overhead. A finite depth is an
/// observation ceiling: actual entries beyond it fail rather than being
/// silently omitted. This checks a sequence of observations and does not
/// provide an atomic filesystem snapshot.
///
/// # Parameters
///
/// * `stage` is the retained staged directory whose root identity is verified.
/// * `expected` optionally supplies the exact relative paths and kinds
///   required.
/// * `options` supplies privacy, file-kind, hard-link, resource, and deadline
///   constraints.
///
/// # Returns
///
/// `Ok(())` when all requested checks pass; otherwise returns the first
/// encountered validation or observation error.
///
/// # Errors
///
/// Returns `ChangedDuringRead` if the retained root or an entry changes,
/// `RequirementNotMet` when the tree violates a requested constraint, and
/// `ResourceLimit` when traversal exceeds a configured budget or deadline.
pub(in crate::directory) fn verify_tree(
    stage: &LocalStagedDirectory,
    expected: Option<&[LocalTreeEntry]>,
    options: &LocalTreeValidationOptions,
) -> LocalResult<()> {
    verify_tree_with_observer(
        stage,
        expected,
        options,
        |stage, walk_limits, expected_name_bytes, max_name_bytes, max_depth| {
            let mut observer = stage
                .observe_tree_with_options(walk_limits)
                .map_err(|error| context_error(error, stage, Path::new("."), "tree traversal could not start"))?;
            if let Some(maximum) = max_name_bytes {
                observer = observer.with_logical_path_name_budget(expected_name_bytes, maximum);
            }
            Ok(observer.with_logical_depth_limit(max_depth))
        },
    )
}

/// Verifies a staged tree using an injectable source of observed entries.
///
/// The source seam keeps validation logic testable with repeated and otherwise
/// difficult-to-produce observation sequences.
///
/// # Parameters
///
/// * `stage` is the retained staged directory whose root identity is verified.
/// * `expected` optionally supplies the exact relative paths and kinds
///   required.
/// * `options` supplies privacy, file-kind, hard-link, resource, and deadline
///   constraints.
/// * `observer_factory` creates the observed-entry iterator after expected
///   paths are accounted and receives the logical name-byte and depth limits.
///
/// # Type Parameters
///
/// * `I` is the iterator type produced by the observation source.
/// * `F` creates that iterator from the stage and effective traversal limits.
///
/// # Returns
///
/// `Ok(())` when all requested checks pass; otherwise returns the first
/// encountered validation or observation error.
///
/// # Errors
///
/// Returns the same validation and observation errors as [`verify_tree`].
fn verify_tree_with_observer<I, F>(
    stage: &LocalStagedDirectory,
    expected: Option<&[LocalTreeEntry]>,
    options: &LocalTreeValidationOptions,
    observer_factory: F,
) -> LocalResult<()>
where
    I: IntoIterator<Item = LocalResult<crate::directory::LocalTreeEntryObservation>>,
    F: FnOnce(&LocalStagedDirectory, &LocalListOptions, usize, Option<usize>, Option<usize>) -> LocalResult<I>,
{
    let expected = expected.or_else(|| options.exact_entries());
    let started = Instant::now();
    let deadline = options
        .limits()
        .deadline()
        .map(|duration| {
            started
                .checked_add(duration)
                .ok_or_else(|| resource_error(stage, Path::new("."), "tree validation deadline overflowed", None))
        })
        .transpose()?;
    check_deadline(stage, deadline)?;

    let root = stage
        .directory()
        .observe()
        .map_err(|error| context_error(error, stage, Path::new("."), "tree root observation failed"))?;
    if root.identity() != stage.identity() {
        return Err(
            LocalFileError::new(LocalFileErrorKind::ChangedDuringRead, LocalFileOperation::Metadata)
                .with_path(stage.directory().diagnostic_path().to_path_buf())
                .with_reason("staged tree root identity changed"),
        );
    }
    verify_root_privacy(stage, options)?;
    check_deadline(stage, deadline)?;

    if expected.is_none() && !requires_tree_walk(options) {
        return Ok(());
    }

    let limits = options.limits();
    let expected_name_bytes = if let Some(entries) = expected {
        if let Some(maximum) = limits.max_entries()
            && entries.len() > maximum
        {
            return Err(resource_error(
                stage,
                Path::new("."),
                "tree validation entry limit exceeded",
                Some(
                    LocalResourceLimitError::new(LocalResourceKind::Entry, maximum, maximum, entries.len())
                        .with_observed(entries.len()),
                ),
            ));
        }
        let mut bytes = 0_usize;
        for entry in entries {
            check_deadline(stage, deadline)?;
            let requested = entry.relative_path().as_os_str().as_encoded_bytes().len();
            let next = bytes.checked_add(requested).ok_or_else(|| {
                resource_overflow(
                    stage,
                    entry.relative_path(),
                    LocalResourceKind::SeenNameBytes,
                    "tree validation name-byte count overflowed",
                )
            })?;
            if let Some(maximum) = limits.max_seen_name_bytes()
                && next > maximum
            {
                return Err(resource_error(
                    stage,
                    entry.relative_path(),
                    "tree validation name-byte limit exceeded",
                    Some(
                        LocalResourceLimitError::new(
                            LocalResourceKind::SeenNameBytes,
                            maximum,
                            maximum.saturating_sub(bytes),
                            requested,
                        )
                        .with_observed(next),
                    ),
                ));
            }
            bytes = next;
        }
        bytes
    } else {
        0
    };
    let mut expected_index = if let Some(entries) = expected {
        let mut index = ExpectedIndex::new();
        for entry in entries {
            check_deadline(stage, deadline)?;
            index.try_reserve(1).map_err(|_| {
                resource_error(
                    stage,
                    entry.relative_path(),
                    "tree validation expected-set allocation failed",
                    None,
                )
            })?;
            if index.insert(entry.relative_path(), (entry.kind(), false)).is_some() {
                return Err(
                    LocalFileError::new(LocalFileErrorKind::InvalidOptions, LocalFileOperation::ValidateName)
                        .with_path(stage.directory().diagnostic_path().join(entry.relative_path()))
                        .with_reason("duplicate expected tree entry path"),
                );
            }
        }
        Some(index)
    } else {
        None
    };

    let configured_is_same_list = expected.is_some_and(|entries| {
        options.exact_entries().is_some_and(|configured| {
            std::ptr::eq(entries.as_ptr(), configured.as_ptr()) && entries.len() == configured.len()
        })
    });
    if !configured_is_same_list
        && let (Some(configured), Some(index)) = (options.exact_entries(), expected_index.as_mut())
    {
        if let Some(maximum) = limits.max_entries()
            && configured.len() > maximum
        {
            return Err(resource_error(
                stage,
                Path::new("."),
                "tree validation entry limit exceeded",
                Some(
                    LocalResourceLimitError::new(LocalResourceKind::Entry, maximum, maximum, configured.len())
                        .with_observed(configured.len()),
                ),
            ));
        }
        let mut configured_name_bytes = 0_usize;
        let mut mismatch = configured.len() != index.len();
        let mut configured_paths = HashMap::<&Path, ()>::new();
        for entry in configured {
            check_deadline(stage, deadline)?;
            let requested = entry.relative_path().as_os_str().as_encoded_bytes().len();
            let next = configured_name_bytes.checked_add(requested).ok_or_else(|| {
                resource_overflow(
                    stage,
                    entry.relative_path(),
                    LocalResourceKind::SeenNameBytes,
                    "tree validation name-byte count overflowed",
                )
            })?;
            if let Some(maximum) = limits.max_seen_name_bytes()
                && next > maximum
            {
                return Err(resource_error(
                    stage,
                    entry.relative_path(),
                    "tree validation name-byte limit exceeded",
                    Some(
                        LocalResourceLimitError::new(
                            LocalResourceKind::SeenNameBytes,
                            maximum,
                            maximum.saturating_sub(configured_name_bytes),
                            requested,
                        )
                        .with_observed(next),
                    ),
                ));
            }
            configured_name_bytes = next;
            configured_paths.try_reserve(1).map_err(|_| {
                resource_error(
                    stage,
                    entry.relative_path(),
                    "tree validation expected-set allocation failed",
                    None,
                )
            })?;
            if configured_paths.insert(entry.relative_path(), ()).is_some() {
                return Err(
                    LocalFileError::new(LocalFileErrorKind::InvalidOptions, LocalFileOperation::ValidateName)
                        .with_path(stage.directory().diagnostic_path().join(entry.relative_path()))
                        .with_reason("duplicate expected tree entry path"),
                );
            }
            if let Some((expected_kind, already_configured)) = index.get_mut(entry.relative_path()) {
                if *already_configured {
                    return Err(LocalFileError::new(
                        LocalFileErrorKind::InvalidOptions,
                        LocalFileOperation::ValidateName,
                    )
                    .with_path(stage.directory().diagnostic_path().join(entry.relative_path()))
                    .with_reason("duplicate expected tree entry path"));
                }
                *already_configured = true;
                mismatch |= *expected_kind != entry.kind();
            } else {
                mismatch = true;
            }
        }
        if mismatch {
            return Err(LocalFileError::new(
                LocalFileErrorKind::InvalidOptions,
                LocalFileOperation::ValidateName,
            ));
        }
        for (_, configured) in index.values_mut() {
            *configured = false;
        }
    }

    let mut count = 0_usize;
    let mut link_counts = LinkCounts::new();
    // This verifier charges expected and observed logical paths together
    // below. The walker counts native name-storage bytes independently
    // (UTF-16 on Windows), so forwarding the same limit could fail early with
    // the walker's root path instead of this validator's staged-entry path.
    let walk_limits = limits
        .without_max_seen_name_bytes()
        .without_max_depth()
        .with_recursive()
        .with_symlink_policy(LocalSymlinkPolicy::Reject)
        .with_error_policy(crate::options::LocalWalkErrorPolicy::FailFast);
    let observer = observer_factory(
        stage,
        &walk_limits,
        expected_name_bytes,
        limits.max_seen_name_bytes(),
        limits.max_depth(),
    )?;
    for result in observer {
        check_deadline(stage, deadline)?;
        let item = result.map_err(|error| {
            if error.resource_limit_error().is_some_and(|facts| {
                matches!(
                    facts.resource(),
                    LocalResourceKind::SeenNameBytes | LocalResourceKind::Depth
                )
            }) {
                error
            } else {
                context_error(error, stage, Path::new("."), "tree entry observation failed")
            }
        })?;
        let path = item.relative_path();
        let kind = item.observation().metadata().kind();
        let depth = path.components().count();
        if limits.max_depth().is_some_and(|maximum| depth > maximum) {
            return Err(tree_limit(
                stage,
                path,
                LocalResourceLimitError::new(LocalResourceKind::Depth, limits.max_depth().unwrap_or(0), 0, depth)
                    .with_observed(depth),
                "tree validation depth limit exceeded",
            ));
        }
        count = count.checked_add(1).ok_or_else(|| {
            resource_overflow(
                stage,
                path,
                LocalResourceKind::Entry,
                "tree validation entry count overflowed",
            )
        })?;
        if limits.max_entries().is_some_and(|maximum| count > maximum) {
            return Err(tree_limit(
                stage,
                path,
                LocalResourceLimitError::new(
                    LocalResourceKind::Entry,
                    limits.max_entries().unwrap_or(0),
                    limits
                        .max_entries()
                        .unwrap_or(0)
                        .saturating_sub(count.saturating_sub(1)),
                    1,
                )
                .with_observed(count),
                "tree validation entry limit exceeded",
            ));
        }
        if (options.rejects_symlinks() && kind == LocalFileKind::Symlink)
            || (options.rejects_special_files()
                && !matches!(
                    kind,
                    LocalFileKind::File | LocalFileKind::Directory | LocalFileKind::Symlink
                ))
        {
            let reason = if kind == LocalFileKind::Symlink {
                "symbolic link rejected by tree validation"
            } else {
                "special file rejected by tree validation"
            };
            return Err(requirement_error(stage, path, reason));
        }

        if let Some(index) = expected_index.as_mut() {
            let Some((expected_kind, was_seen)) = index.get_mut(path) else {
                return Err(requirement_error(stage, path, "unexpected tree entry"));
            };
            if *expected_kind != kind {
                return Err(requirement_error(stage, path, "tree entry kind mismatch")
                    .with_detail(format!("expected {expected_kind:?}, observed {kind:?}")));
            }
            if *was_seen {
                return Err(duplicate_observation_error(stage, path));
            }
            *was_seen = true;
        }

        verify_entry_privacy(stage, path, kind, item.observation().identity(), options)?;
        if options.rejects_external_hardlinks() && kind == LocalFileKind::File {
            let (current, native_count) = stage
                .directory()
                .observe_entry_with_link_count(path)
                .map_err(|error| context_error(error, stage, path, "tree hard-link metadata observation failed"))?;
            if current.identity() != item.observation().identity() {
                return Err(
                    LocalFileError::new(LocalFileErrorKind::ChangedDuringRead, LocalFileOperation::Metadata)
                        .with_path(stage.directory().diagnostic_path().join(path))
                        .with_reason("tree entry identity changed during hard-link verification"),
                );
            }
            let native_count = native_count.ok_or_else(|| {
                LocalFileError::new(LocalFileErrorKind::Unsupported, LocalFileOperation::Metadata)
                    .with_path(stage.directory().diagnostic_path().join(path))
                    .with_reason("native hard-link count is unavailable")
            })?;
            let identity = current.identity().cloned().ok_or_else(|| {
                LocalFileError::new(LocalFileErrorKind::Unsupported, LocalFileOperation::Metadata)
                    .with_path(stage.directory().diagnostic_path().join(path))
                    .with_reason("native file identity is unavailable for hard-link verification")
            })?;
            if let Some((observed_count, occurrences)) = link_counts.get_mut(&identity) {
                if *observed_count != native_count {
                    return Err(LocalFileError::new(
                        LocalFileErrorKind::ChangedDuringRead,
                        LocalFileOperation::Metadata,
                    )
                    .with_path(stage.directory().diagnostic_path().join(path))
                    .with_reason("tree entry link count changed during verification"));
                }
                *occurrences = occurrences.checked_add(1).ok_or_else(|| {
                    resource_overflow(stage, path, LocalResourceKind::Entry, "tree hard-link count overflowed")
                })?;
            } else {
                link_counts
                    .try_reserve(1)
                    .map_err(|_| resource_error(stage, path, "tree hard-link index allocation failed", None))?;
                link_counts.insert(identity, (native_count, 1));
            }
        }
    }
    check_deadline(stage, deadline)?;

    if let Some(index) = expected_index.as_ref() {
        for (expected_path, (_, was_seen)) in index.iter() {
            check_deadline(stage, deadline)?;
            if !was_seen {
                return Err(requirement_error(stage, expected_path, "missing expected tree entry"));
            }
        }
    }
    for (native_count, occurrences) in link_counts.values() {
        check_deadline(stage, deadline)?;
        if u64::try_from(*occurrences).is_ok_and(|seen| native_count > &seen) {
            return Err(requirement_error(
                stage,
                Path::new("."),
                "tree contains external hard links",
            ));
        }
    }
    Ok(())
}

/// Determines whether any configured constraint requires enumerating entries.
///
/// # Parameters
///
/// * `options` supplies the constraints whose presence may require a tree walk.
///
/// # Returns
///
/// `true` when at least one configured constraint requires entry enumeration.
fn requires_tree_walk(options: &LocalTreeValidationOptions) -> bool {
    let limits = options.limits();
    options.exact_entries().is_some()
        || options.rejects_symlinks()
        || options.rejects_special_files()
        || options.rejects_external_hardlinks()
        || options.privacy() == LocalPrivacyRequirement::Required
        || options.owner_access_policy().is_some()
        || limits.max_open_directories().is_some()
        || limits.max_depth().is_some()
        || limits.max_entries().is_some()
        || limits.max_seen_name_bytes().is_some()
        || limits.deadline().is_some()
}

/// Checks privacy of the retained stage root when privacy is required.
///
/// # Parameters
///
/// * `stage` provides the retained root authority and diagnostic path.
/// * `options` supplies the privacy and owner-access policy to enforce.
///
/// # Returns
///
/// `Ok(())` when root privacy checks pass or are not required.
///
/// # Errors
///
/// Returns an observation error when the root authority cannot be inspected,
/// `ChangedDuringRead` when its identity changes, or a privacy-policy error
/// when the configured access requirement is not met.
///
/// # Panics
///
/// On Windows, panics if the staged-directory invariant that the stage owner
/// exists is violated.
fn verify_root_privacy(stage: &LocalStagedDirectory, options: &LocalTreeValidationOptions) -> LocalResult<()> {
    if options.privacy() != LocalPrivacyRequirement::Required && options.owner_access_policy().is_none() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        let file = stage
            .directory()
            .root_authority()
            .map_err(|error| {
                context_error(
                    error,
                    stage,
                    Path::new("."),
                    "tree root privacy authority could not be opened",
                )
            })?
            .try_clone_authority()
            .map_err(|source| {
                file_error(
                    LocalFileOperation::Metadata,
                    stage.directory().diagnostic_path(),
                    source,
                )
            })?;
        let result = if let Some(policy) = options.owner_access_policy() {
            crate::temp::internal::privacy_unix::verify_owner_access(&file, true, policy)
        } else {
            crate::temp::internal::privacy_unix::verify_current_user_access(&file, true, false)
        };
        result.map_err(|source| {
            file_error(
                LocalFileOperation::Metadata,
                stage.directory().diagnostic_path(),
                source,
            )
        })?;
    }
    #[cfg(windows)]
    {
        let root = stage
            .owner
            .as_ref()
            .expect("stage owner exists")
            .open_child_for_access()
            .map_err(|error| {
                context_error(
                    error,
                    stage,
                    Path::new("."),
                    "tree root privacy authority could not be opened",
                )
            })?;
        let observation = crate::observation::query::query_observation(&root, LocalObservationRequirement::Required)
            .map_err(|error| context_error(error, stage, Path::new("."), "tree root privacy observation failed"))?;
        if observation.identity() != stage.identity() {
            return Err(
                LocalFileError::new(LocalFileErrorKind::ChangedDuringRead, LocalFileOperation::Metadata)
                    .with_path(stage.directory().diagnostic_path().to_path_buf())
                    .with_reason("staged tree root identity changed during privacy verification"),
            );
        }
        let result = if let Some(policy) = options.owner_access_policy() {
            crate::temp::internal::privacy_windows::verify_owner_access(&root, true, policy)
        } else {
            crate::temp::internal::privacy_windows::verify_current_user_access(&root, true, false)
        };
        result.map_err(|source| {
            file_error(
                LocalFileOperation::Metadata,
                stage.directory().diagnostic_path(),
                source,
            )
        })?;
    }
    Ok(())
}

/// Checks privacy for an observed ordinary file or directory entry.
///
/// # Parameters
///
/// * `stage` provides the retained directory authority and diagnostic root.
/// * `path` is the observed entry's relative path within the staged tree.
/// * `kind` is the entry kind captured by traversal.
/// * `identity` is the identity captured by traversal and rechecked after
///   reopen.
/// * `options` supplies the privacy and owner-access policy to enforce.
///
/// # Returns
///
/// `Ok(())` when entry privacy checks pass or are not required.
///
/// # Errors
///
/// Returns `Unsupported` when identity is unavailable, `ChangedDuringRead`
/// when the reopened entry differs, or a privacy-policy error when access
/// verification fails.
fn verify_entry_privacy(
    stage: &LocalStagedDirectory,
    path: &Path,
    kind: LocalFileKind,
    identity: Option<&LocalFileIdentity>,
    options: &LocalTreeValidationOptions,
) -> LocalResult<()> {
    if options.privacy() != LocalPrivacyRequirement::Required && options.owner_access_policy().is_none() {
        return Ok(());
    }
    if !matches!(kind, LocalFileKind::File | LocalFileKind::Directory) {
        return Err(requirement_error(
            stage,
            path,
            "privacy requirement excludes this tree entry kind",
        ));
    }
    let identity = identity.ok_or_else(|| {
        LocalFileError::new(LocalFileErrorKind::Unsupported, LocalFileOperation::Metadata)
            .with_path(stage.directory().diagnostic_path().join(path))
            .with_reason("entry identity is unavailable for privacy verification")
    })?;
    #[cfg(unix)]
    let file = crate::directory::staged::open_unix_tree_entry(stage, path, kind)
        .map_err(|error| context_error(error, stage, path, "tree entry privacy authority could not be opened"))?;
    #[cfg(windows)]
    let file = crate::directory::staged::open_windows_tree_entry(stage, path, kind)
        .map_err(|error| context_error(error, stage, path, "tree entry privacy authority could not be opened"))?;
    let current = crate::observation::query::query_observation(&file, LocalObservationRequirement::Required)
        .map_err(|error| context_error(error, stage, path, "tree entry privacy observation failed"))?;
    if current.identity() != Some(identity) {
        return Err(
            LocalFileError::new(LocalFileErrorKind::ChangedDuringRead, LocalFileOperation::Metadata)
                .with_path(stage.directory().diagnostic_path().join(path))
                .with_reason("tree entry identity changed during privacy verification"),
        );
    }
    #[cfg(unix)]
    (if let Some(policy) = options.owner_access_policy() {
        crate::temp::internal::privacy_unix::verify_owner_access(&file, kind == LocalFileKind::Directory, policy)
    } else {
        crate::temp::internal::privacy_unix::verify_current_user_access(&file, kind == LocalFileKind::Directory, false)
    })
    .map_err(|source| {
        file_error(
            LocalFileOperation::Metadata,
            &stage.directory().diagnostic_path().join(path),
            source,
        )
        .with_reason("tree entry privacy or owner-access policy verification failed")
    })?;
    #[cfg(windows)]
    (if let Some(policy) = options.owner_access_policy() {
        crate::temp::internal::privacy_windows::verify_owner_access(&file, kind == LocalFileKind::Directory, policy)
    } else {
        crate::temp::internal::privacy_windows::verify_current_user_access(
            &file,
            kind == LocalFileKind::Directory,
            false,
        )
    })
    .map_err(|source| {
        file_error(
            LocalFileOperation::Metadata,
            &stage.directory().diagnostic_path().join(path),
            source,
        )
        .with_reason("tree entry privacy or owner-access policy verification failed")
    })?;
    Ok(())
}

/// Associates a native access error with the operation and diagnostic path.
///
/// # Parameters
///
/// * `operation` identifies the filesystem operation that failed.
/// * `path` is the diagnostic path associated with the failure.
/// * `source` is the native I/O error to preserve as the cause.
fn file_error(operation: LocalFileOperation, path: &Path, source: std::io::Error) -> LocalFileError {
    LocalFileError::from_io(operation, Some(path.to_path_buf()), None, source)
        .with_reason("tree privacy or owner-access policy verification failed")
}

/// Adds staged-tree path context to an error when it does not already have one.
///
/// Existing error paths are preserved; the supplied relative path is joined to
/// the staged root only when the original error has no path.
///
/// # Parameters
///
/// * `error` is the original filesystem error.
/// * `stage` provides the diagnostic root for a missing error path.
/// * `relative` is the entry path to attach when needed.
/// * `reason` describes the failed tree-verification operation.
fn context_error(
    error: LocalFileError,
    stage: &LocalStagedDirectory,
    relative: &Path,
    reason: &'static str,
) -> LocalFileError {
    if error.path().is_some() {
        error.with_reason(reason)
    } else {
        error
            .with_path(stage.directory().diagnostic_path().join(relative))
            .with_reason(reason)
    }
}

/// Returns a resource-limit error when a cooperative deadline has elapsed.
///
/// # Parameters
///
/// * `stage` provides the diagnostic root for the deadline error.
/// * `deadline` is the optional monotonic expiration instant.
///
/// # Returns
///
/// `Ok(())` while the deadline has not elapsed or is absent.
///
/// # Errors
///
/// Returns `ResourceLimit` when the cooperative deadline has elapsed.
fn check_deadline(stage: &LocalStagedDirectory, deadline: Option<Instant>) -> LocalResult<()> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        Err(resource_error(
            stage,
            Path::new("."),
            "tree validation deadline exceeded",
            None,
        ))
    } else {
        Ok(())
    }
}

/// Enforces the logical encoded-name byte budget, excluding allocator overhead.
/// Creates the common error used when complete traversal exceeds a budget.
///
/// This error has no path or resource facts until a caller adds the relevant
/// traversal context.
fn resource_limit() -> LocalFileError {
    LocalFileError::new(LocalFileErrorKind::ResourceLimit, LocalFileOperation::Read)
}

/// Creates the error used when an observed tree violates a requested condition.
///
/// # Parameters
///
/// * `stage` provides the diagnostic root.
/// * `relative` identifies the offending entry within the staged tree.
/// * `reason` states which requested condition was violated.
fn requirement_error(stage: &LocalStagedDirectory, relative: &Path, reason: &'static str) -> LocalFileError {
    LocalFileError::new(LocalFileErrorKind::RequirementNotMet, LocalFileOperation::Metadata)
        .with_path(stage.directory().diagnostic_path().join(relative))
        .with_reason(reason)
}

/// Creates the error used when traversal yields an entry path more than once.
///
/// # Parameters
///
/// * `stage` provides the diagnostic root.
/// * `relative` identifies the repeated entry within the staged tree.
fn duplicate_observation_error(stage: &LocalStagedDirectory, relative: &Path) -> LocalFileError {
    requirement_error(stage, relative, "tree entry was observed more than once")
}

/// Creates a resource-limit error with staged-tree path and optional budget
/// facts.
///
/// # Parameters
///
/// * `stage` provides the diagnostic root.
/// * `relative` identifies the path associated with the resource failure.
/// * `reason` explains the exhausted or overflowing resource.
/// * `facts` carries the configured and observed limit values when available.
fn resource_error(
    stage: &LocalStagedDirectory,
    relative: &Path,
    reason: &'static str,
    facts: Option<LocalResourceLimitError>,
) -> LocalFileError {
    let path = stage.directory().diagnostic_path().join(relative);
    match facts {
        Some(facts) => {
            LocalFileError::from_resource_limit(LocalFileOperation::Read, Some(path), facts).with_reason(reason)
        }
        None => resource_limit().with_path(path).with_reason(reason),
    }
}

/// Converts a traversal limit and its facts into a path-aware error.
///
/// # Parameters
///
/// * `stage` provides the diagnostic root.
/// * `relative` identifies the entry that crossed the configured limit.
/// * `facts` describes the resource and observed limit values.
/// * `reason` explains which tree limit was exceeded.
fn tree_limit(
    stage: &LocalStagedDirectory,
    relative: &Path,
    facts: LocalResourceLimitError,
    reason: &'static str,
) -> LocalFileError {
    resource_error(stage, relative, reason, Some(facts))
}

/// Creates a resource-limit error recording arithmetic overflow.
///
/// # Parameters
///
/// * `stage` provides the diagnostic root.
/// * `relative` identifies the path whose accounting overflowed.
/// * `resource` identifies the resource whose counter overflowed.
/// * `reason` explains the failed accounting operation.
fn resource_overflow(
    stage: &LocalStagedDirectory,
    relative: &Path,
    resource: LocalResourceKind,
    reason: &'static str,
) -> LocalFileError {
    resource_error(
        stage,
        relative,
        reason,
        Some(LocalResourceLimitError::new(resource, usize::MAX, 0, 1).with_overflow()),
    )
}

#[cfg(test)]
mod missing_path_tests {
    use std::path::Path;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::resource_overflow;
    use super::verify_entry_privacy;
    use super::verify_tree;
    use crate::LocalFileKind;
    use crate::LocalFileSystem;
    use crate::LocalResourceKind;
    use crate::directory::LocalTreeEntry;
    use crate::directory::LocalTreeEntryObservation;
    use crate::directory::LocalTreeValidationOptions;
    #[cfg(feature = "test-support")]
    use crate::options::LocalCreateDirectoryOptions;
    use crate::options::LocalDirectoryOpenOptions;
    use crate::options::LocalListOptions;
    use crate::options::LocalTempDirectoryOptions;
    use crate::policy::LocalPrivacyRequirement;

    fn staged_directory(fixture: &Path) -> crate::directory::LocalStagedDirectory {
        LocalFileSystem::host()
            .expect("host filesystem")
            .open_directory_with_options(fixture, &LocalDirectoryOpenOptions::new())
            .expect("parent directory")
            .create_staged_directory(&LocalTempDirectoryOptions::new())
            .expect("staged directory")
    }

    #[cfg(feature = "test-support")]
    fn rooted_staged_directory(fixture: &Path) -> crate::directory::LocalStagedDirectory {
        LocalFileSystem::rooted(fixture)
            .expect("rooted filesystem")
            .open_directory_with_options(Path::new("/"), &LocalDirectoryOpenOptions::new())
            .expect("root directory")
            .create_staged_directory(&LocalTempDirectoryOptions::new())
            .expect("staged directory")
    }

    #[test]
    fn test_exact_tree_validation_accepts_expected_entries_and_rejects_set_mismatches() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let expected = LocalTreeEntry::new("payload".into(), LocalFileKind::File).expect("expected entry");
        assert!(
            verify_tree(
                &stage,
                Some(std::slice::from_ref(&expected)),
                &LocalTreeValidationOptions::new()
            )
            .is_ok()
        );

        let duplicate = LocalTreeEntry::new("payload".into(), LocalFileKind::File).expect("duplicate entry");
        let error = verify_tree(
            &stage,
            Some(&[expected.clone(), duplicate]),
            &LocalTreeValidationOptions::new(),
        )
        .expect_err("duplicate expected paths are invalid");
        assert_eq!(crate::LocalFileErrorKind::InvalidOptions, error.kind());

        let missing = LocalTreeEntry::new("missing".into(), LocalFileKind::File).expect("missing entry");
        let error = verify_tree(&stage, Some(&[missing]), &LocalTreeValidationOptions::new())
            .expect_err("an absent expected path fails exact-set validation");
        assert!(error.reason().is_some());
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_rejects_repeated_observed_paths() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let expected = LocalTreeEntry::new("payload".into(), LocalFileKind::File).expect("expected entry");
        let observation = stage
            .directory()
            .observe_entry(Path::new("payload"))
            .expect("observe staged payload");
        let repeated = LocalTreeEntryObservation::new(PathBuf::from("payload"), observation);
        let observations = vec![Ok(repeated.clone()), Ok(repeated)].into_iter();

        let error = super::verify_tree_with_observer(
            &stage,
            Some(std::slice::from_ref(&expected)),
            &LocalTreeValidationOptions::new(),
            move |_, _, _, _, _| Ok(observations),
        )
        .expect_err("a repeated observed path violates exact tree validation");

        assert_eq!(crate::LocalFileErrorKind::RequirementNotMet, error.kind());
        assert_eq!(Some("tree entry was observed more than once"), error.reason());
        assert_eq!(
            Some(stage.directory().diagnostic_path().join("payload").as_path()),
            error.path()
        );
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_enforces_limits_on_observer_results() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let observed = stage
            .directory()
            .observe_entry(Path::new("payload"))
            .expect("observe file");
        for (limits, resource) in [
            (LocalListOptions::new().with_max_depth(0), LocalResourceKind::Depth),
            (LocalListOptions::new().with_max_entries(0), LocalResourceKind::Entry),
        ] {
            let item = LocalTreeEntryObservation::new(PathBuf::from("payload"), observed.clone());
            let error = super::verify_tree_with_observer(
                &stage,
                None,
                &LocalTreeValidationOptions::new().with_limits(limits),
                move |_, _, _, _, _| Ok(std::iter::once(Ok(item))),
            )
            .expect_err("observer returned a file beyond the limit");
            let facts = error.resource_limit_error().expect("limit details");
            assert_eq!(resource, facts.resource());
            assert_eq!(Some(1), facts.observed());
            assert_eq!(
                Some(stage.directory().diagnostic_path().join("payload").as_path()),
                error.path()
            );
        }
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_enforces_expected_and_observed_resource_limits() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let expected = LocalTreeEntry::new("payload".into(), LocalFileKind::File).expect("expected entry");

        let entry_limit = LocalTreeValidationOptions::new().with_limits(LocalListOptions::new().with_max_entries(0));
        let error = verify_tree(&stage, Some(std::slice::from_ref(&expected)), &entry_limit)
            .expect_err("expected entries are charged before traversal");
        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());

        let name_limit =
            LocalTreeValidationOptions::new().with_limits(LocalListOptions::new().with_max_seen_name_bytes(1));
        let error = verify_tree(&stage, Some(std::slice::from_ref(&expected)), &name_limit)
            .expect_err("expected encoded names are charged to the configured budget");
        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());

        let observed_limit =
            LocalTreeValidationOptions::new().with_limits(LocalListOptions::new().with_recursive().with_max_entries(0));
        let error = verify_tree(&stage, None, &observed_limit)
            .expect_err("observed entries exceed a zero-entry traversal limit");
        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_enforces_observed_entry_limit_after_first_entry() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("first"), &mut &b"1"[..], 1)
            .expect("write first staged file");
        stage
            .write_file_new(Path::new("second"), &mut &b"2"[..], 1)
            .expect("write second staged file");

        let options =
            LocalTreeValidationOptions::new().with_limits(LocalListOptions::new().with_recursive().with_max_entries(1));
        let error =
            verify_tree(&stage, None, &options).expect_err("the second observed entry exceeds the configured limit");

        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());
        assert_eq!(Some("tree entry observation failed"), error.reason());
        assert!(error.resource_limit_error().is_some());
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_skips_walk_when_no_entry_check_is_requested() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");

        verify_tree(&stage, None, &LocalTreeValidationOptions::new())
            .expect("root identity is checked while unconstrained entry enumeration is skipped");

        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    #[cfg(feature = "test-support")]
    fn test_default_tree_validation_does_not_enter_entry_traversal() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = rooted_staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let _fault = crate::test_support::install_test_fault("walker-rooted-entry-resolution")
            .expect("entry-resolution fault should install");

        verify_tree(&stage, None, &LocalTreeValidationOptions::new())
            .expect("unconstrained validation checks only the stage root");
        assert!(
            crate::local::take_test_support("walker-rooted-entry-resolution"),
            "default root validation must not enter the walker"
        );
        drop(_fault);
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_reports_unexpected_entries_and_kind_mismatches() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");

        let empty_manifest_error = verify_tree(&stage, Some(&[]), &LocalTreeValidationOptions::new())
            .expect_err("an empty exact manifest must still be compared with observed entries");
        assert_eq!(
            crate::LocalFileErrorKind::RequirementNotMet,
            empty_manifest_error.kind()
        );
        assert_eq!(Some("unexpected tree entry"), empty_manifest_error.reason());

        let unexpected =
            LocalTreeEntry::new(Path::new("other").to_path_buf(), LocalFileKind::File).expect("expected entry");
        let error = verify_tree(
            &stage,
            Some(std::slice::from_ref(&unexpected)),
            &LocalTreeValidationOptions::new(),
        )
        .expect_err("an observed path outside the expected set must fail");
        assert_eq!(crate::LocalFileErrorKind::RequirementNotMet, error.kind());
        assert_eq!(Some("unexpected tree entry"), error.reason());
        assert_eq!(
            Some(stage.directory().diagnostic_path().join("payload").as_path()),
            error.path()
        );

        let wrong_kind = LocalTreeEntry::new(Path::new("payload").to_path_buf(), LocalFileKind::Directory)
            .expect("expected directory entry");
        let error = verify_tree(
            &stage,
            Some(std::slice::from_ref(&wrong_kind)),
            &LocalTreeValidationOptions::new(),
        )
        .expect_err("an observed entry with the wrong kind must fail");
        assert_eq!(crate::LocalFileErrorKind::RequirementNotMet, error.kind());
        assert_eq!(Some("tree entry kind mismatch"), error.reason());
        assert_eq!(
            Some(stage.directory().diagnostic_path().join("payload").as_path()),
            error.path()
        );

        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_fails_instead_of_truncating_at_depth_limit() {
        crate::directory::reset_test_observation_count();
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");

        let options = LocalTreeValidationOptions::new().with_limits(LocalListOptions::new().with_max_depth(0));
        let error = verify_tree(&stage, None, &options).expect_err("the file is beyond the allowed depth");
        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());
        assert_eq!(Some("tree validation depth limit exceeded"), error.reason());
        assert_eq!(
            Some(stage.directory().diagnostic_path().join("payload").as_path()),
            error.path()
        );
        assert_eq!(0, crate::directory::test_observation_count());

        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_checks_deadline_before_walking() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let stage = staged_directory(fixture.path());
        let options =
            LocalTreeValidationOptions::new().with_limits(LocalListOptions::new().with_deadline(Duration::ZERO));

        let error = verify_tree(&stage, None, &options).expect_err("an elapsed deadline stops validation");
        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());
        assert_eq!(Some("tree validation deadline exceeded"), error.reason());
        assert_eq!(Some(stage.directory().diagnostic_path()), error.path());
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_checks_privacy_for_a_private_staged_tree() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let parent = LocalFileSystem::host()
            .expect("host filesystem")
            .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
            .expect("parent directory");
        let mut stage = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new().with_privacy(LocalPrivacyRequirement::Required))
            .expect("private staged directory");
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");

        verify_tree(
            &stage,
            None,
            &LocalTreeValidationOptions::new().with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect("the staged tree satisfies required privacy");
        stage.cleanup().expect("cleanup stage");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_tree_validation_checks_the_exact_owner_access_policy_for_root_and_entries() {
        use std::os::unix::fs::PermissionsExt;

        use crate::policy::LocalOwnerAccessPolicy;

        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        std::fs::set_permissions(
            stage.directory().diagnostic_path(),
            std::fs::Permissions::from_mode(0o700),
        )
        .expect("set exact staged root mode");
        std::fs::set_permissions(
            stage.directory().diagnostic_path().join("payload"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("set exact payload mode");
        let options = LocalTreeValidationOptions::new()
            .with_owner_access_policy(LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600));

        verify_tree(&stage, None, &options).expect("the stage root and file match the exact owner access policy");
        std::fs::set_permissions(
            stage.directory().diagnostic_path().join("payload"),
            std::fs::Permissions::from_mode(0o640),
        )
        .expect("set a mismatched payload mode");
        let _error = verify_tree(&stage, None, &options).expect_err("a mismatched entry mode is rejected");
        stage.cleanup().expect("cleanup stage");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_tree_validation_fails_closed_when_exact_owner_acl_is_unsupported() {
        use crate::policy::LocalOwnerAccessPolicy;

        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let options = LocalTreeValidationOptions::new()
            .with_owner_access_policy(LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600));

        let root_error =
            verify_tree(&stage, None, &options).expect_err("macOS cannot verify the exact owner ACL policy");
        assert_eq!(crate::LocalFileErrorKind::Unsupported, root_error.kind());

        let identity = stage
            .directory()
            .observe_entry(Path::new("payload"))
            .expect("observe staged file")
            .identity()
            .cloned()
            .expect("entry identity");
        let entry_error = verify_entry_privacy(
            &stage,
            Path::new("payload"),
            LocalFileKind::File,
            Some(&identity),
            &options,
        )
        .expect_err("entry validation must fail closed when exact ACL inspection is unavailable");
        assert_eq!(crate::LocalFileErrorKind::Unsupported, entry_error.kind());
        stage.cleanup().expect("cleanup stage");
    }

    #[cfg(unix)]
    #[test]
    fn test_tree_validation_rejects_a_symlink_when_symlinks_are_forbidden() {
        use std::os::unix::fs::symlink;

        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let stage = staged_directory(fixture.path());
        let link_path = stage.directory().diagnostic_path().join("link");
        symlink("target", &link_path).expect("create a symlink entry");
        let options = LocalTreeValidationOptions::new().with_reject_symlinks();

        let error = verify_tree(&stage, None, &options).expect_err("symlink entries violate the requested policy");
        assert_eq!(crate::LocalFileErrorKind::RequirementNotMet, error.kind());
        assert_eq!(Some("symbolic link rejected by tree validation"), error.reason());
        assert_eq!(Some(link_path.as_path()), error.path());
        stage.cleanup().expect("cleanup stage");
    }

    #[cfg(unix)]
    #[test]
    fn test_tree_validation_distinguishes_internal_and_external_hardlinks() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let payload = stage.directory().diagnostic_path().join("payload");
        std::fs::hard_link(&payload, stage.directory().diagnostic_path().join("alias"))
            .expect("create a second name inside the staged tree");
        let options = LocalTreeValidationOptions::new().with_reject_external_hardlinks();

        verify_tree(&stage, None, &options).expect("all native links are inside the verified tree");

        std::fs::hard_link(&payload, fixture.path().join("outside-link"))
            .expect("create a link outside the staged tree");
        let error = verify_tree(&stage, None, &options).expect_err("an external hard link violates the policy");
        assert_eq!(crate::LocalFileErrorKind::RequirementNotMet, error.kind());
        assert_eq!(Some("tree contains external hard links"), error.reason());
        assert_eq!(
            Some(stage.directory().diagnostic_path().join(".").as_path()),
            error.path()
        );
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_tree_validation_charges_observed_names_during_traversal() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = staged_directory(fixture.path());
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let options = LocalTreeValidationOptions::new()
            .with_limits(LocalListOptions::new().with_recursive().with_max_seen_name_bytes(1));

        let error = verify_tree(&stage, None, &options)
            .expect_err("the observed encoded path exceeds the configured name-byte budget");
        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());
        assert_eq!(Some("tree validation name-byte limit exceeded"), error.reason());
        let expected_path = stage.directory().diagnostic_path().join("payload");
        assert_eq!(Some(expected_path.as_path()), error.path());
        let facts = error.resource_limit_error().expect("observed name-byte facts");
        assert_eq!(LocalResourceKind::SeenNameBytes, facts.resource());
        assert_eq!(1, facts.limit());
        assert_eq!(7, facts.requested());
        assert_eq!(Some(7), facts.observed());
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    #[cfg(feature = "test-support")]
    fn test_tree_validation_name_budget_precedes_rooted_entry_resolution() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let mut stage = rooted_staged_directory(fixture.path());
        let _created = stage
            .directory()
            .create_directory_with_options(Path::new("blocked"), &LocalCreateDirectoryOptions::new())
            .expect("create staged child directory");
        stage
            .write_file_new(Path::new("blocked/payload"), &mut &b"payload"[..], 7)
            .expect("write nested staged file");
        let _fault = crate::test_support::install_test_fault("walker-rooted-entry-resolution")
            .expect("rooted entry-resolution fault should install");
        let options =
            LocalTreeValidationOptions::new().with_limits(LocalListOptions::new().with_max_seen_name_bytes(0));

        let error = verify_tree(&stage, None, &options).expect_err("budget must reject the directory first");

        assert_eq!(crate::LocalFileErrorKind::ResourceLimit, error.kind());
        assert_eq!(Some("tree validation name-byte limit exceeded"), error.reason());
        assert_eq!(
            Some(stage.directory().diagnostic_path().join("blocked").as_path()),
            error.path()
        );
        let facts = error.resource_limit_error().expect("name-byte budget facts");
        assert_eq!(LocalResourceKind::SeenNameBytes, facts.resource());
        assert_eq!(0, facts.limit());
        assert_eq!(7, facts.requested());
        assert_eq!(Some(7), facts.observed());
        assert!(
            crate::local::take_test_support("walker-rooted-entry-resolution"),
            "the budget must be checked before rooted entry resolution"
        );
        drop(_fault);
        stage.cleanup().expect("cleanup stage");
    }

    #[cfg(unix)]
    #[test]
    fn test_tree_validation_rejects_a_socket_when_special_files_are_forbidden() {
        use std::os::unix::net::UnixListener;

        let fixture = tempfile::tempdir_in("/tmp").expect("fixture");
        let stage = staged_directory(fixture.path());
        let socket_path = stage.directory().diagnostic_path().join("socket");
        let socket = UnixListener::bind(&socket_path).expect("create a filesystem socket entry");
        let options = LocalTreeValidationOptions::new().with_reject_special_files();

        let error = verify_tree(&stage, None, &options).expect_err("special entries are excluded by policy");
        assert_eq!(crate::LocalFileErrorKind::RequirementNotMet, error.kind());
        assert_eq!(Some("special file rejected by tree validation"), error.reason());
        assert_eq!(Some(socket_path.as_path()), error.path());
        drop(socket);
        std::fs::remove_file(socket_path).expect("remove socket before stage cleanup");
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_missing_entry_identity_is_reported_before_privacy_reopen() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let filesystem = LocalFileSystem::host().expect("host filesystem");
        let parent = filesystem
            .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
            .expect("parent directory");
        let stage = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new())
            .expect("staged directory");

        let error = verify_entry_privacy(
            &stage,
            Path::new("payload"),
            LocalFileKind::File,
            None,
            &LocalTreeValidationOptions::new().with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect_err("required privacy verification needs an observed identity");
        assert_eq!(error.kind(), crate::LocalFileErrorKind::Unsupported);
        assert_eq!(
            error.path(),
            Some(stage.directory().diagnostic_path().join("payload").as_path())
        );
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_explicit_resource_overflow_retains_limit_kind_and_path() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let filesystem = LocalFileSystem::host().expect("host filesystem");
        let parent = filesystem
            .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
            .expect("parent directory");
        let stage = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new())
            .expect("staged directory");

        let error = resource_overflow(
            &stage,
            Path::new("payload"),
            LocalResourceKind::Entry,
            "entry accounting overflowed",
        );
        assert_eq!(error.kind(), crate::LocalFileErrorKind::ResourceLimit);
        assert_eq!(
            error.path(),
            Some(stage.directory().diagnostic_path().join("payload").as_path())
        );
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_required_privacy_rejects_symlink_entries_before_reopen() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let filesystem = LocalFileSystem::host().expect("host filesystem");
        let parent = filesystem
            .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
            .expect("parent directory");
        let stage = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new())
            .expect("staged directory");

        let error = verify_entry_privacy(
            &stage,
            Path::new("link"),
            LocalFileKind::Symlink,
            None,
            &LocalTreeValidationOptions::new().with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect_err("privacy verification excludes symlink entries");
        assert_eq!(error.kind(), crate::LocalFileErrorKind::RequirementNotMet);
        assert_eq!(
            error.path(),
            Some(stage.directory().diagnostic_path().join("link").as_path())
        );
        assert!(
            error
                .reason()
                .expect("reason")
                .contains("excludes this tree entry kind")
        );
        stage.cleanup().expect("cleanup stage");
    }

    #[test]
    fn test_privacy_reopen_failure_keeps_the_entry_path_context() {
        let fixture = crate::test_fixture_tempdir().expect("fixture");
        let filesystem = LocalFileSystem::host().expect("host filesystem");
        let parent = filesystem
            .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
            .expect("parent directory");
        let mut stage = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new())
            .expect("staged directory");
        stage
            .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
            .expect("write staged file");
        let identity = stage
            .directory()
            .observe_entry(Path::new("payload"))
            .expect("observe staged file")
            .identity()
            .cloned()
            .expect("entry identity");
        std::fs::remove_file(stage.directory().diagnostic_path().join("payload")).expect("remove staged file");

        let error = verify_entry_privacy(
            &stage,
            Path::new("payload"),
            LocalFileKind::File,
            Some(&identity),
            &LocalTreeValidationOptions::new().with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect_err("privacy handle cannot be reopened after removal");
        assert!(error.path().is_some());
        stage.cleanup().expect("cleanup stage");
    }
}
