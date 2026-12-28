// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::time::Duration;

use crate::LocalCopyConflictPolicy;
use crate::LocalCopyDirOptions;
use crate::LocalCopyDirStage;
use crate::LocalCopyOptions;
use crate::LocalCopyTypeConflictPolicy;
use crate::LocalFileSystem;
use crate::local::copy_dir_all_with_paths;
use crate::tests::native_io_fault_tests::NativeIoFaultGuard;
use crate::tests::native_io_fault_tests::NativeIoPoint;
use crate::tests::rooted::support::resolution_observation_tests as observations;
use crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary;

fn host_copy_directory_deadline_fixture(
    with_conflicting_file: bool,
) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let root = fs::canonicalize(fixture.path()).expect("canonicalize fixture directory");
    let source = root.join("source");
    let target = root.join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::create_dir(source.join("child")).unwrap();
    if with_conflicting_file {
        fs::write(target.join("child"), b"old").unwrap();
    }
    (fixture, source, target)
}

fn copy_directory_with_deadline(source: &std::path::Path, target: &std::path::Path) -> crate::LocalCopyFailure {
    LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            source,
            target,
            &LocalCopyOptions::new()
                .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired directory preparation must fail")
}

#[test]
fn test_host_copy_directory_deadline_after_source_inspection_preserves_target() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(true);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyChildDirectorySourceInspected);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(Some(source.join("child").as_path()), failure.failed_source_path());
    assert_eq!(Some(target.join("child").as_path()), failure.failed_target_path());
    assert_eq!(b"old", fs::read(target.join("child")).unwrap().as_slice());
    assert_eq!(0, failure.partial_stats().files());
    assert_eq!(0, failure.partial_stats().directories());
}

#[test]
fn test_host_copy_directory_deadline_after_canonicalizing_source_preserves_both_trees() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(true);
    fs::write(source.join("child/payload"), b"source").expect("source payload");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopySourceDirectoryCanonicalized);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(Some(source.as_path()), failure.failed_source_path());
    assert_eq!(Some(target.as_path()), failure.failed_target_path());
    assert_eq!(
        b"source",
        fs::read(source.join("child/payload"))
            .expect("source still exists")
            .as_slice()
    );
    assert_eq!(
        b"old",
        fs::read(target.join("child")).expect("target still exists").as_slice()
    );
}

#[test]
fn test_host_copy_tree_deadline_after_next_entry_stops_before_child_publish() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    fs::write(source.join("child/file"), b"payload").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::CopyTreeEntryRead);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(0, failure.partial_stats().files());
    assert!(!target.join("child/file").exists());
}

#[test]
fn test_host_copy_tree_deadline_after_entry_type_inspection_stops_before_child_publish() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    fs::write(source.join("child/file"), b"payload").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyTreeEntryTypeInspected);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(0, failure.partial_stats().files());
    assert!(!target.join("child/file").exists());
}

#[test]
fn test_host_copy_target_kind_deadline_precedes_atomicity_decision() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::write(&source, b"source").unwrap();
    fs::create_dir(&target).unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyTargetKindInspected);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_atomicity(crate::LocalAtomicityRequirement::Required)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after target-kind probe must precede the atomicity decision");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(target.is_dir());
}

#[test]
fn test_host_copy_deadline_after_destination_probe_precedes_skip_decision() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDestinationMetadataProbed);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_conflict(LocalCopyConflictPolicy::Skip)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after destination probe must precede Skip");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(0, failure.partial_stats().files());
    assert_eq!(0, failure.partial_stats().directories());
}

#[test]
fn test_host_copy_destination_probe_timeout_precedes_native_error() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    let fault = NativeIoFaultGuard::fail_on(NativeIoPoint::HostCopyDestinationMetadata, 1);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDestinationMetadataProbed);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("timeout after failed destination probe must take precedence");

    assert!(fault.fired(), "the destination probe must return its injected error");
    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
}

#[test]
fn test_host_copy_deadline_after_read_dir_probe_preserves_created_parent_facts() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyReadDirectoryProbed);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after read_dir must stop before iteration");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(0, failure.partial_stats().files());
    assert!(target.is_dir());
}

#[test]
fn test_host_copy_identity_deadline_preserves_existing_entry() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    fs::write(source.join("child/item"), b"new").unwrap();
    fs::create_dir(target.join("child")).unwrap();
    fs::write(target.join("child/item"), b"old").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostTreeEntryIdentityInspected);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after identity probe must stop before alias interpretation or publication");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(b"old", fs::read(target.join("child/item")).unwrap().as_slice());
    assert_eq!(0, failure.partial_stats().files());
}

#[test]
fn test_host_copy_deadline_after_path_resolution_prevents_parent_creation() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let root = fs::canonicalize(fixture.path()).expect("fixture path should resolve");
    let source = root.join("source");
    let target = root.join("new-parent/target");
    fs::write(&source, b"source").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyPathsResolved);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired path-resolution budget must stop before parent creation");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(!target.parent().unwrap().exists());
    assert!(source.exists());
}

#[test]
fn test_host_copy_deadline_after_destination_prefix_resolution_stops_before_scope_probe() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDestinationPrefixResolved);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline at destination preflight must stop the copy");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(!target.join("child").exists());
}

#[test]
fn test_host_copy_deadline_after_source_resolution_skips_target_resolution() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::write(&source, b"source").unwrap();
    let source_prefixes = source
        .components()
        .filter(|component| matches!(component, std::path::Component::Normal(_)))
        .count();
    crate::test_support::reset_host_metadata_probe_counts();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopySourceResolved);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after source resolution must prevent target resolution and copy");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(source_prefixes, crate::test_support::host_metadata_probe_counts().0);
    assert!(!target.exists());
}

#[test]
fn test_host_copy_deadline_after_target_resolution_prevents_publication() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::write(&source, b"source").expect("source should exist");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyTargetResolved);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after target resolution must prevent publication");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(source.exists());
    assert!(!target.exists());
}

#[test]
fn test_host_copy_rejects_unrepresentable_deadline_before_path_resolution() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::write(&source, b"source").expect("source should exist");

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(&source, &target, &LocalCopyOptions::new().with_deadline(Duration::MAX))
        .expect_err("an unrepresentable deadline must be rejected");

    assert_eq!(std::io::ErrorKind::InvalidInput, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(source.exists());
    assert!(!target.exists());
}

#[test]
fn test_host_delete_deadline_after_path_resolution_skips_initial_metadata() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let target = fixture.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("child"), b"keep").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostDeletePathResolved);

    let failure = LocalFileSystem::host()
        .unwrap()
        .delete_directory_with_options(
            &target,
            &crate::LocalDeleteOptions::new()
                .with_recursive()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired deletion must stop before initial metadata inspection");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.io_error_kind());
    assert_eq!(b"keep", fs::read(target.join("child")).unwrap().as_slice());
}

#[test]
fn test_host_list_deadline_after_path_resolution_skips_directory_open() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("target")).unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostListPathResolved);

    let failure = LocalFileSystem::host()
        .unwrap()
        .list_with_options(
            &fixture.path().join("target"),
            &crate::LocalListOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired list deadline must stop before opening the directory");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.io_error_kind());
}

#[test]
fn test_host_listing_backend_rejects_unrepresentable_deadline_before_opening_directory() {
    let fixture = tempfile::tempdir().expect("fixture");
    let directory = fixture.path().join("missing");
    let options = crate::LocalListOptions::new().with_deadline(Duration::MAX);
    let failure = crate::local::internal::HostLocalFileSystem::list_with_policy(
        &directory,
        &options,
        crate::LocalSymlinkPolicy::FollowAcrossScope,
        std::time::Instant::now(),
    )
    .expect_err("deadline overflow must precede a missing-directory error");

    assert_eq!(std::io::ErrorKind::InvalidInput, failure.io_error_kind());
    assert_eq!(crate::LocalFileOperation::List, failure.operation());
    assert_eq!(Some(directory.as_path()), failure.path());
    assert!(!directory.exists());
}

#[test]
fn test_host_copy_parent_preflight_deadline_prevents_parent_creation() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("new-parent/child/target");
    fs::write(&source, b"source").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyParentPreflightComplete);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after parent preflight must prevent creation");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(!target.parent().unwrap().exists());
}

#[test]
fn test_host_copy_deadline_after_staging_creation_cleans_temporary_file() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::write(&source, b"source").expect("source should exist");
    let _fault =
        crate::test_support::install_test_fault("host-copy-staging-created").expect("fault should be installed");

    let failure = LocalFileSystem::host()
        .expect("host filesystem should open")
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expiry after staging creation must stop before source open");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(!target.exists());
    assert_eq!(
        0,
        fs::read_dir(fixture.path())
            .expect("fixture should remain readable")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".copy-file-"))
            .count()
    );
}

#[test]
fn test_host_copy_parent_creation_deadline_reports_created_parent_effect() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("new-parent/child/target");
    fs::write(&source, b"source").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyParentCreated);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after one parent creation must stop before the next");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(fixture.path().join("new-parent").is_dir());
    assert!(!fixture.path().join("new-parent/child").exists());
}

#[test]
fn test_host_copy_directory_parent_creation_deadline_reports_created_parent_effect() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("new-parent/child/target");
    fs::create_dir(&source).unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyParentCreated);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after parent creation must report its side effect");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(fixture.path().join("new-parent").is_dir());
    assert!(!target.exists());
    assert!(source.is_dir());
}

#[test]
fn test_host_copy_deadline_after_parent_prepare_reports_parent_side_effect_without_target() {
    for directory_source in [false, true] {
        let fixture = tempfile::tempdir().expect("fixture should exist");
        let source = fixture.path().join("source");
        let target = fixture.path().join("new-parent/child/target");
        if directory_source {
            fs::create_dir(&source).unwrap();
        } else {
            fs::write(&source, b"source").unwrap();
        }
        let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyParentPreparationComplete);

        let failure = LocalFileSystem::host()
            .unwrap()
            .copy_with_options(
                &source,
                &target,
                &LocalCopyOptions::new()
                    .with_create_parent()
                    .with_deadline(Duration::from_secs(60)),
            )
            .expect_err("deadline after parent preparation must stop before copy publication");

        assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
        assert_eq!(crate::LocalCopyFailureState::PartiallyPublished, failure.state());
        assert!(fixture.path().join("new-parent/child").is_dir());
        assert!(!target.exists());
        assert_eq!(0, failure.partial_stats().files());
        assert_eq!(0, failure.partial_stats().bytes());
    }
}

#[cfg(unix)]
#[test]
fn test_host_copy_symlink_parent_creation_deadline_reports_created_parent_effect() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source-link");
    let target = fixture.path().join("new-parent/child/target");
    symlink("stored-target", &source).unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyParentCreated);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after parent creation must report its side effect");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(fixture.path().join("new-parent").is_dir());
    assert!(!target.exists());
    assert!(fs::symlink_metadata(&source).unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn test_host_symlink_copy_deadline_after_kind_inspection_prevents_creation() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source-link");
    let target = fixture.path().join("target-link");
    symlink("stored-target", &source).expect("source link should exist");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostSymlinkKindInspected);

    let failure = LocalFileSystem::host()
        .expect("host filesystem should open")
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after source link inspection must prevent creation");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(!target.exists());
}

#[cfg(unix)]
#[test]
fn test_host_symlink_copy_deadline_after_parent_preparation_reports_partial_effect() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source-link");
    let target = fixture.path().join("new-parent/target-link");
    symlink("stored-target", &source).expect("source link");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyParentPreparationComplete);

    let failure = LocalFileSystem::host()
        .expect("host filesystem should open")
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expiry after parent preparation must report the created parent");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(fixture.path().join("new-parent").is_dir());
    assert!(!target.exists());
    assert_eq!(0, failure.partial_stats().files());
}

#[cfg(unix)]
#[test]
fn test_host_symlink_copy_deadline_after_existing_parent_preparation_is_unchanged() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source-link");
    let parent = fixture.path().join("existing-parent");
    let target = parent.join("target-link");
    symlink("stored-target", &source).expect("source link");
    fs::create_dir(&parent).expect("existing target parent");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyParentPreparationComplete);

    let failure = LocalFileSystem::host()
        .expect("host filesystem should open")
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after a no-op parent preparation must remain unchanged");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(!target.exists());
    assert!(parent.is_dir());
    assert_eq!(0, failure.partial_stats().files());
}

#[cfg(unix)]
#[test]
fn test_host_tree_symlink_copy_deadline_after_kind_inspection_prevents_creation() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source-tree");
    let target = fixture.path().join("target-tree");
    fs::create_dir(&source).expect("source directory should exist");
    symlink("stored-target", source.join("child-link")).expect("source link should exist");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostSymlinkKindInspected);

    let failure = LocalFileSystem::host()
        .expect("host filesystem should open")
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after recursive source link inspection must prevent creation");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(target.is_dir());
    assert!(!target.join("child-link").exists());
}

#[test]
fn test_host_copy_directory_deadline_after_destination_inspection_preserves_target() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(true);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDirectoryDestinationInspected);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(b"old", fs::read(target.join("child")).unwrap().as_slice());
}

#[test]
fn test_host_copy_directory_deadline_after_destination_reinspection_preserves_target() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(true);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDirectoryDestinationReinspected);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(b"old", fs::read(target.join("child")).unwrap().as_slice());
}

#[cfg(feature = "test-support")]
#[test]
fn test_host_copy_directory_race_reinspection_deadline_stops_before_copying_children() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let root = fs::canonicalize(fixture.path()).expect("canonicalize fixture directory");
    let source = root.join("source");
    let target = root.join("target");
    fs::create_dir(&source).expect("source directory should be created");
    fs::write(source.join("child"), b"new").expect("source child should be written");
    let _race = crate::test_support::install_test_fault("copy-directory-race-existing")
        .expect("directory creation race should be installed");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDirectoryRaceReinspected);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after racing-directory reinspection must stop traversal");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(target.is_dir(), "the concurrent directory should remain");
    assert!(
        !target.join("child").exists(),
        "copy work must not proceed after reinspection expiry"
    );
}

#[test]
fn test_host_copy_directory_deadline_before_create_after_removal_is_partial() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(true);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDirectoryBeforeCreate);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::PartiallyPublished, failure.state());
    assert_eq!(Some(source.join("child").as_path()), failure.failed_source_path());
    assert_eq!(Some(target.join("child").as_path()), failure.failed_target_path());
    assert!(!target.join("child").exists());
    assert_eq!(0, failure.partial_stats().files());
}

#[test]
fn test_host_copy_directory_deadline_before_create_without_prior_mutation_is_unchanged() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(false);
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDirectoryBeforeCreate);

    let failure = copy_directory_with_deadline(&source, &target);

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
    assert!(!target.join("child").exists());
}

#[test]
fn test_host_copy_directory_without_deadline_still_replaces_conflicting_file() {
    let (_fixture, source, target) = host_copy_directory_deadline_fixture(true);

    let _outcome = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new().with_type_conflict(LocalCopyTypeConflictPolicy::Replace),
        )
        .expect("copy without a deadline should replace the conflicting file");

    assert!(target.join("child").is_dir());
}

#[test]
fn test_host_copy_deadline_after_staging_preserves_existing_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("item"), b"new").unwrap();
    fs::write(target.join("item"), b"old").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyBeforeInstall);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline before install must fail");

    assert_eq!(b"old", fs::read(target.join("item")).unwrap().as_slice());
    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(0, failure.partial_stats().files());
    assert_eq!(0, failure.partial_stats().bytes());
    assert_eq!(
        vec!["item"],
        fs::read_dir(&target)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    );
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
}

#[test]
fn test_host_copy_deadline_after_data_eof_cleans_staging() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("item"), b"new").unwrap();
    fs::write(target.join("item"), b"old").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyDataFinished);

    let failure = LocalFileSystem::host()
        .unwrap()
        .copy_with_options(
            &source,
            &target,
            &LocalCopyOptions::new()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after data EOF must fail");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(b"old", fs::read(target.join("item")).unwrap().as_slice());
    assert_eq!(
        vec!["item"],
        fs::read_dir(&target)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    );
    assert_eq!(crate::LocalCopyFailureState::Unchanged, failure.state());
}

#[test]
fn test_host_copy_deadline_before_final_directory_metadata_stops_frame_finish() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyBeforeDirectoryMetadata);

    let failure = copy_dir_all_with_paths(
        &source,
        &target,
        LocalCopyDirOptions::new()
            .preserve_permissions()
            .with_deadline(Duration::from_secs(60)),
    )
    .expect_err("deadline at directory EOF must stop before metadata update");

    assert_eq!(LocalCopyDirStage::PreservePermissions, failure.stage());
    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().kind());
    assert_eq!(0, failure.stats().files());
}

#[test]
fn test_host_copy_deadline_after_conflict_directory_removal_is_partial() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let root = fs::canonicalize(fixture.path()).expect("canonicalize fixture directory");
    let source = root.join("source");
    let target = root.join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("item"), b"new").unwrap();
    fs::create_dir(target.join("item")).unwrap();
    fs::write(target.join("item/old"), b"old").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyAfterConflictRemoval);

    let failure = copy_dir_all_with_paths(
        &source,
        &target,
        LocalCopyDirOptions::new()
            .with_conflict(LocalCopyConflictPolicy::Overwrite)
            .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
            .with_deadline(Duration::from_secs(60)),
    )
    .expect_err("deadline after conflict removal must fail");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().kind());
    assert_eq!(
        Some(crate::LocalCopyFailureState::PartiallyPublished),
        failure.failure_state()
    );
    assert!(!target.join("item").exists());
    assert_eq!(0, failure.stats().files());
}

#[test]
fn test_host_copy_deadline_after_published_child_keeps_partial_stats() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("item"), b"new").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopyBeforeDirectoryMetadata);

    let failure = copy_dir_all_with_paths(
        &source,
        &target,
        LocalCopyDirOptions::new().with_deadline(Duration::from_secs(60)),
    )
    .expect_err("deadline after child publication must report partial progress");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().kind());
    assert_eq!(b"new", fs::read(target.join("item")).unwrap().as_slice());
    assert_eq!(1, failure.stats().files());
    assert_eq!(3, failure.stats().bytes());
}

#[test]
fn test_host_copy_deadline_before_second_install_preserves_first_item_progress() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(source.join("alpha"), b"one").unwrap();
    fs::write(source.join("omega"), b"two").unwrap();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::HostCopySecondBeforeInstall);

    let failure = copy_dir_all_with_paths(
        &source,
        &target,
        LocalCopyDirOptions::new().with_deadline(Duration::from_secs(60)),
    )
    .expect_err("second install must observe the deadline");

    assert_eq!(std::io::ErrorKind::TimedOut, failure.error().kind());
    assert_eq!(1, failure.stats().files());
    assert_eq!(3, failure.stats().bytes());
    assert_eq!(
        1,
        [target.join("alpha").exists(), target.join("omega").exists()]
            .into_iter()
            .filter(|exists| *exists)
            .count(),
    );
    assert_eq!(
        1,
        fs::read_dir(&target).unwrap().count(),
        "the target contains one published item and no staging residue",
    );
}
