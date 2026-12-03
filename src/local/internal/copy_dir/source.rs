// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Source metadata, cycle identity, and containment checks for recursive copy.
// Private behavior is covered by focused unit and public integration tests.

use std::fs;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result;
use std::path::Path;

use super::super::directory_identity::DirectoryIdentity;
use crate::LocalSymlinkPolicy;
use crate::local::CopyBudget;

/// Inspects a source directory before recursive copy enters it.
///
/// # Parameters
///
/// * `src` - Source directory path.
/// * `symlink_policy` - Symbolic-link policy used while inspecting the source.
/// * `destination_root` - Canonical destination root including missing tail.
///
/// # Returns
///
/// Source metadata and filesystem-object identity.
///
/// # Errors
///
/// Returns an I/O error when the source is invalid, cannot be canonicalized,
/// or would contain the destination root.
pub(super) fn inspect_copy_source_directory(
    src: &Path,
    symlink_policy: LocalSymlinkPolicy,
    destination_root: &Path,
    budget: &CopyBudget,
) -> Result<(fs::Metadata, DirectoryIdentity)> {
    let source_metadata = metadata_for_copy_source(src, symlink_policy, budget)?;
    if !source_metadata.is_dir() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("source is not a directory: {}", src.display()),
        ));
    }
    let canonical_result = fs::canonicalize(src);
    budget.check_deadline()?;
    let canonical_source = canonical_result?;
    reject_destination_overlap(src, &canonical_source, destination_root)?;
    let source_identity = DirectoryIdentity::from_metadata(&source_metadata, &canonical_source);
    Ok((source_metadata, source_identity))
}

/// Loads source metadata according to the symbolic-link policy.
///
/// # Parameters
///
/// * `path` - Source path to inspect.
/// * `symlink_policy` - Symbolic-link policy used while inspecting the source.
/// * `budget` - Shared deadline checked after each native metadata probe.
///
/// # Returns
///
/// Metadata for the source entry or its allowed link target.
///
/// # Errors
///
/// Returns an I/O error when metadata cannot be loaded, or `Unsupported` when
/// a symbolic link is forbidden.
pub(super) fn metadata_for_copy_source(
    path: &Path,
    symlink_policy: LocalSymlinkPolicy,
    budget: &CopyBudget,
) -> Result<fs::Metadata> {
    let result = fs::symlink_metadata(path);
    budget.check_deadline()?;
    let metadata = result?;
    if metadata.file_type().is_symlink() {
        if symlink_policy.follows() {
            let result = fs::metadata(path);
            budget.check_deadline()?;
            result
        } else {
            Err(Error::new(
                ErrorKind::Unsupported,
                format!("symbolic links are not followed: {}", path.display()),
            ))
        }
    } else {
        Ok(metadata)
    }
}

/// Reports whether metadata represents a real, non-link directory.
///
/// # Parameters
///
/// * `metadata` - Metadata loaded without following the final component.
///
/// # Returns
///
/// `true` only for a non-symbolic-link directory.
#[must_use]
pub(super) fn is_real_directory(metadata: &fs::Metadata) -> bool {
    metadata.is_dir() && !metadata.file_type().is_symlink()
}

/// Rejects a destination that is equal to, above, or nested under a source
/// directory.
///
/// # Parameters
///
/// * `src` - Source path retained for diagnostics.
/// * `canonical_source` - Canonical source directory.
/// * `destination` - Canonical destination root including missing tail.
///
/// # Errors
///
/// Returns `InvalidInput` when the source and destination directories overlap.
fn reject_destination_overlap(
    src: &Path,
    canonical_source: &Path,
    destination: &Path,
) -> Result<()> {
    if destination.starts_with(canonical_source) || canonical_source.starts_with(destination) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!(
                "destination must not be inside source or be its ancestor: source={}, destination={}",
                src.display(),
                destination.display(),
            ),
        ));
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod error_contract_tests {
    use std::fs;
    use std::io::ErrorKind;

    use super::inspect_copy_source_directory;
    use super::metadata_for_copy_source;
    use crate::LocalSymlinkPolicy;
    use crate::local::CopyBudget;

    #[test]
    fn test_source_inspection_rejects_files_and_overlapping_destinations() {
        let fixture = tempfile::tempdir().expect("fixture");
        let file = fixture.path().join("file");
        fs::write(&file, b"source").expect("file");
        let outside = fixture.path().join("outside");
        let budget = CopyBudget::new(crate::LocalCopyDirOptions::default());
        let error =
            inspect_copy_source_directory(&file, LocalSymlinkPolicy::Reject, &outside, &budget)
                .expect_err("file is not a directory");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        let canonical = fs::canonicalize(fixture.path()).expect("canonical fixture");
        for destination in [canonical.clone(), canonical.join("child")] {
            let error = inspect_copy_source_directory(
                fixture.path(),
                LocalSymlinkPolicy::Reject,
                &destination,
                &budget,
            )
            .expect_err("source may not contain destination");
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            assert!(
                error
                    .to_string()
                    .contains("destination must not be inside source")
            );
        }
    }

    #[test]
    fn test_source_metadata_rejects_links_and_follows_dangling_links() {
        let fixture = tempfile::tempdir().expect("fixture");
        let link = fixture.path().join("link");
        std::os::unix::fs::symlink("missing", &link).expect("dangling link");
        let budget = CopyBudget::new(crate::LocalCopyDirOptions::default());
        let rejected = metadata_for_copy_source(&link, LocalSymlinkPolicy::Reject, &budget)
            .expect_err("link rejected");
        assert_eq!(rejected.kind(), ErrorKind::Unsupported);
        let followed =
            metadata_for_copy_source(&link, LocalSymlinkPolicy::FollowAcrossScope, &budget)
                .expect_err("dangling target missing");
        assert_eq!(followed.kind(), ErrorKind::NotFound);
    }
}
