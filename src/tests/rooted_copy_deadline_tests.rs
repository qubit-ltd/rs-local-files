// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::symlink_file;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

use qubit_atomic::atomic::primitive::AtomicBool;

use crate::LocalCopyConflictPolicy;
use crate::LocalCopyDirOptions;
use crate::LocalCopyFailureState;
use crate::LocalCopyOptions;
use crate::LocalCopyTypeConflictPolicy;
use crate::LocalFileErrorKind;
use crate::LocalFileOperation;
use crate::LocalFileSystem;
#[cfg(unix)]
use crate::LocalSymlinkPolicy;
use crate::error::LocalFileEffectState;
use crate::local::CopyBudget;
use crate::tests::native_io_fault_tests::NativeIoFaultGuard;
use crate::tests::native_io_fault_tests::NativeIoPoint;
use crate::tests::rooted::support::resolution_observation_tests as observations;
use crate::tests::rooted::support::resolution_observation_tests::DeadlineBoundary;

#[test]
fn test_rooted_copy_deadline_after_source_resolution_keeps_parent_absent() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    observations::reset();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::SourceResolved);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("new-parent/target"),
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired resolution must stop before parent creation");

    assert_eq!(LocalFileOperation::Copy, failure.error().operation());
    assert_eq!(LocalFileErrorKind::Io, failure.error().kind());
    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(!fixture.path().join("new-parent").exists());
    assert_eq!(0, failure.partial_stats().files());
    assert_eq!(0, failure.partial_stats().bytes());
}

#[test]
fn test_rooted_delete_deadline_after_path_resolution_skips_initial_metadata() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let target = fixture.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("child"), b"keep").unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedDeletePathResolved);

    let failure = filesystem
        .delete_directory_with_options(
            Path::new("target"),
            &crate::LocalDeleteOptions::new()
                .with_recursive()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired deletion must stop before initial metadata inspection");

    assert_eq!(ErrorKind::TimedOut, failure.io_error_kind());
    assert_eq!(b"keep", fs::read(target.join("child")).unwrap().as_slice());
}

#[test]
fn test_rooted_strict_delete_deadline_after_native_preparation_keeps_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let target = fixture.path().join("target");
    fs::create_dir(&target).expect("target directory should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedDeleteNativePreparationComplete);

    let failure = filesystem
        .delete_directory_with_options(
            Path::new("target"),
            &crate::LocalDeleteOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired native preparation must stop before unlink");

    assert_eq!(ErrorKind::TimedOut, failure.io_error_kind());
    assert!(target.is_dir(), "deadline must precede native removal");
}

#[test]
fn test_rooted_recursive_delete_deadline_after_native_preparation_keeps_entries() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let target = fixture.path().join("target");
    fs::create_dir(&target).expect("target directory should exist");
    let child = target.join("child");
    fs::write(&child, b"keep").expect("child should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedDeleteNativePreparationComplete);

    let failure = filesystem
        .delete_directory_with_options(
            Path::new("target"),
            &crate::LocalDeleteOptions::new()
                .with_recursive()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired native preparation must stop before unlink");

    assert_eq!(ErrorKind::TimedOut, failure.io_error_kind());
    assert!(target.is_dir());
    assert_eq!(b"keep", fs::read(child).expect("child must remain").as_slice());
}

#[test]
fn test_rooted_recursive_delete_late_native_deadline_preserves_partial_effect() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let target = fixture.path().join("target");
    fs::create_dir(&target).expect("target directory should exist");
    let child = target.join("child");
    fs::write(&child, b"remove first").expect("child should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedDeleteSecondNativePreparationComplete);

    let failure = filesystem
        .delete_directory_with_options(
            Path::new("target"),
            &crate::LocalDeleteOptions::new()
                .with_recursive()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline before parent removal must report the completed child removal");

    assert_eq!(ErrorKind::TimedOut, failure.io_error_kind());
    assert_eq!(Some(LocalFileEffectState::PartiallyApplied), failure.effect_state());
    assert_eq!(LocalFileErrorKind::PublicationIncomplete, failure.kind());
    assert!(target.is_dir(), "parent removal must not run after expiry");
    assert!(!child.exists(), "completed child removal must remain in effect");
}

#[test]
fn test_rooted_copy_parent_preflight_deadline_prevents_parent_creation() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"source").unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyParentPreflightComplete);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("new-parent/child/target"),
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after parent preflight must prevent creation");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("new-parent").exists());
}

#[test]
fn test_rooted_copy_accepts_parent_created_after_preflight() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let mut expired_attempts = 0;
    let mut completed = false;
    let mut race_observed = false;

    for allowance in 0..64 {
        let parent = PathBuf::from(format!("parent-{allowance}"));
        let native_parent = fixture.path().join(&parent);
        let created_by_racer = std::sync::Arc::new(AtomicBool::new(false));
        let callback_flag = std::sync::Arc::clone(&created_by_racer);
        let callback_parent = native_parent.clone();
        let _hook = observations::install_rooted_copy_parent_preflight_callback(move || {
            fs::create_dir(callback_parent).expect("concurrent parent creation should win the race");
            callback_flag.store_seq_cst(true);
        });
        let _clock = observations::DeadlineClockGuard::expire_after(allowance);
        let target = parent.join("target");

        match filesystem.copy_with_options(
            Path::new("source"),
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        ) {
            Ok(outcome) => {
                assert_eq!(1, outcome.stats().files());
                assert_eq!(7, outcome.stats().bytes());
                assert_eq!(b"payload", fs::read(fixture.path().join(&target)).unwrap().as_slice());
                completed = true;
                race_observed |= created_by_racer.load_seq_cst();
                break;
            }
            Err(failure) => {
                assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
                if created_by_racer.load_seq_cst() {
                    race_observed = true;
                    assert!(native_parent.is_dir());
                }
                match failure.state() {
                    LocalCopyFailureState::Unchanged | LocalCopyFailureState::PartiallyPublished => {
                        assert!(!fixture.path().join(&target).exists());
                    }
                    LocalCopyFailureState::Published => {
                        assert_eq!(b"payload", fs::read(fixture.path().join(&target)).unwrap().as_slice())
                    }
                    LocalCopyFailureState::Indeterminate => {}
                }
                expired_attempts += 1;
            }
        }
    }

    assert!(completed, "deadline sweep must eventually complete the copy");
    assert!(race_observed, "a parent must be created after rooted preflight");
    assert!(
        expired_attempts >= 6,
        "deadline sweep must cover the raced create check"
    );
}

#[test]
fn test_rooted_copy_parent_creation_deadline_reports_unchanged_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"source").unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyParentCreated);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("new-parent/child/target"),
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after one parent creation must stop before the next");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(fixture.path().join("new-parent").is_dir());
    assert!(!fixture.path().join("new-parent/child").exists());
}

#[test]
fn test_rooted_copy_deadline_after_destination_revalidation_preserves_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"replacement").expect("source should exist");
    fs::create_dir(fixture.path().join("target")).expect("target directory should exist");
    fs::write(fixture.path().join("target/child"), b"original").expect("target child should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyDestinationRevalidated);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("late deadline must prevent removal of the replacement target");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        b"original",
        fs::read(fixture.path().join("target/child")).unwrap().as_slice()
    );
}

#[cfg(unix)]
#[test]
fn test_rooted_copy_deadline_after_destination_revalidation_preserves_replaced_alias() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let external = tempfile::tempdir().expect("external fixture should exist");
    fs::write(fixture.path().join("source"), b"replacement").expect("source should exist");
    fs::create_dir(fixture.path().join("target")).expect("target directory should exist");
    fs::write(fixture.path().join("target/child"), b"original target").expect("target child should exist");
    let external_file = external.path().join("outside");
    fs::write(&external_file, b"external original").expect("external target should exist");
    let alias = external.path().to_path_buf();
    let target = fixture.path().join("target");
    let callback_target = target.clone();
    let _callback = observations::install_rooted_copy_destination_revalidated_callback(move || {
        fs::remove_dir_all(&callback_target).expect("revalidated target should remain available");
        symlink(alias, callback_target).expect("replacement alias should be installed");
    });
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyDestinationRevalidated);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired destination revalidation must stop before following a replacement alias");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(fs::symlink_metadata(&target).unwrap().file_type().is_symlink());
    assert_eq!(b"external original", fs::read(external_file).unwrap().as_slice());
}

#[test]
fn test_rooted_copy_deadline_after_writer_identity_check_prevents_install() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"replacement").expect("source should exist");
    fs::write(fixture.path().join("target"), b"original").expect("target should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedWriterIdentityVerified);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("late deadline must prevent installing staged bytes");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(b"original", fs::read(fixture.path().join("target")).unwrap().as_slice());
}

#[test]
fn test_rooted_copy_rejects_unrepresentable_deadline_before_mutation() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"source").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("new-parent/target"),
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::MAX),
        )
        .expect_err("an unrepresentable copy deadline must fail before mutation");

    assert_eq!(LocalFileOperation::Copy, failure.error().operation());
    assert_eq!(LocalFileErrorKind::InvalidOptions, failure.error().kind());
    assert_eq!(Some(Path::new("source")), failure.error().path());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("new-parent").exists());
}

#[test]
fn test_rooted_copy_deadline_matrix_preserves_each_parent_creation_boundary() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let mut expired_attempts = 0;
    let mut completed = false;

    // Sweep each deterministic deadline check up to successful completion. This
    // covers failures during path resolution, parent preflight, and each parent
    // creation while asserting that no target is published on an expired run.
    for allowance in 0..512 {
        let target = PathBuf::from(format!("case-{allowance}")).join("a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/target");
        let _clock = observations::DeadlineClockGuard::expire_after(allowance);
        match filesystem.copy_with_options(
            Path::new("source"),
            &target,
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        ) {
            Ok(outcome) => {
                assert_eq!(1, outcome.stats().files());
                assert_eq!(b"payload", fs::read(fixture.path().join(&target)).unwrap().as_slice());
                completed = true;
                break;
            }
            Err(failure) => {
                assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
                match failure.state() {
                    LocalCopyFailureState::Unchanged | LocalCopyFailureState::PartiallyPublished => {
                        assert!(!fixture.path().join(&target).exists());
                    }
                    LocalCopyFailureState::Published => {
                        assert_eq!(b"payload", fs::read(fixture.path().join(&target)).unwrap().as_slice())
                    }
                    LocalCopyFailureState::Indeterminate => {}
                }
                expired_attempts += 1;
            }
        }
    }

    assert!(
        completed,
        "the deadline sweep must eventually reach successful completion"
    );
    assert!(
        expired_attempts >= 32,
        "expected to cover each resolution and parent boundary"
    );
}

#[test]
fn test_rooted_delete_rejects_expired_and_unrepresentable_deadlines() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("target")).expect("target should exist");
    fs::write(fixture.path().join("target/child"), b"preserve").expect("child should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");

    let expired = filesystem
        .delete_directory_with_options(
            Path::new("target"),
            &crate::LocalDeleteOptions::new().with_deadline(Duration::ZERO),
        )
        .expect_err("an expired delete deadline must stop before metadata access");
    assert_eq!(ErrorKind::TimedOut, expired.io_error_kind());

    let overflow = filesystem
        .delete_directory_with_options(
            Path::new("target"),
            &crate::LocalDeleteOptions::new().with_deadline(Duration::MAX),
        )
        .expect_err("an unrepresentable delete deadline must be rejected");
    assert_eq!(LocalFileErrorKind::InvalidPath, overflow.kind());
    assert_eq!(LocalFileOperation::DeleteDirectory, overflow.operation());
    assert_eq!(ErrorKind::InvalidInput, overflow.io_error_kind());
    assert_eq!(Some(Path::new("/target")), overflow.path());
    assert_eq!(
        b"preserve",
        fs::read(fixture.path().join("target/child")).unwrap().as_slice()
    );
}

#[test]
fn test_rooted_delete_deadline_matrix_keeps_directory_until_deletion_can_finish() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let mut expired_attempts = 0;
    let mut completed = false;

    for allowance in 0..32 {
        let target = PathBuf::from(format!("case-{allowance}"));
        let native_target = fixture.path().join(&target);
        fs::create_dir(&native_target).expect("target directory should exist");
        let _clock = observations::DeadlineClockGuard::expire_after(allowance);
        match filesystem.delete_directory_with_options(
            &target,
            &crate::LocalDeleteOptions::new().with_deadline(Duration::from_secs(60)),
        ) {
            Ok(outcome) => {
                assert!(outcome.deleted());
                assert!(!native_target.exists());
                completed = true;
                break;
            }
            Err(error) => {
                assert_eq!(ErrorKind::TimedOut, error.io_error_kind());
                assert!(
                    native_target.is_dir(),
                    "an expired operation must preserve its directory"
                );
                expired_attempts += 1;
            }
        }
    }

    assert!(completed, "the deadline sweep must eventually reach deletion");
    assert!(
        expired_attempts >= 4,
        "expected to cover resolution and metadata boundaries"
    );
}

#[test]
fn test_copy_budget_absolute_deadline_preserves_origin_and_rejects_overflow() {
    let no_deadline = CopyBudget::new(LocalCopyDirOptions::new());
    assert_eq!(
        None,
        no_deadline.absolute_deadline().expect("unbounded deadline is valid")
    );

    let started_at = Instant::now();
    let duration = Duration::from_secs(30);
    let budget = CopyBudget::new(
        LocalCopyDirOptions::new()
            .with_started_at(started_at)
            .with_deadline(duration),
    );
    assert_eq!(
        Some(started_at + duration),
        budget.absolute_deadline().expect("deadline should project")
    );

    let unrepresentable = CopyBudget::new(
        LocalCopyDirOptions::new()
            .with_started_at(started_at)
            .with_deadline(Duration::MAX),
    );
    assert_eq!(
        ErrorKind::InvalidInput,
        unrepresentable
            .absolute_deadline()
            .expect_err("overflow should be rejected")
            .kind()
    );
}

#[test]
fn test_rooted_copy_deadline_during_source_resolution_stops_native_observation() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir_all(fixture.path().join("a/b/c")).expect("nested source directory should exist");
    fs::write(fixture.path().join("a/b/c/source"), b"payload").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    observations::reset();
    let _clock = observations::DeadlineClockGuard::expire_after(4);

    let failure = filesystem
        .copy_with_options(
            Path::new("a/b/c/source"),
            Path::new("target"),
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline during source resolution must stop the copy");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(observations::deadline_check_count() > 4);
    assert!(
        observations::snapshot().0 < 3,
        "resolution must stop before observing all three intermediate components"
    );
    assert!(!fixture.path().join("target").exists());
}

#[test]
fn test_rooted_copy_deadline_after_target_resolution_keeps_parent_absent() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    observations::reset();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::TargetResolved);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("new-parent/target"),
            &LocalCopyOptions::new()
                .with_create_parent()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired resolution must stop before parent creation");

    assert_eq!(LocalFileOperation::Copy, failure.error().operation());
    assert_eq!(LocalFileErrorKind::Io, failure.error().kind());
    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(!fixture.path().join("new-parent").exists());
    assert_eq!(0, failure.partial_stats().files());
    assert_eq!(0, failure.partial_stats().bytes());
}

#[test]
fn test_rooted_copy_deadline_after_removal_reports_partial_publication() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).expect("source directory should exist");
    fs::write(fixture.path().join("source/child"), b"new").expect("source child should exist");
    fs::write(fixture.path().join("target"), b"old").expect("old target should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::DestinationRemoved);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after replacement removal must report partial publication");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(!fixture.path().join("target").exists());
}

#[cfg(windows)]
#[test]
fn test_rooted_link_kind_deadline_keeps_existing_file() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).expect("source directory should exist");
    fs::create_dir(fixture.path().join("target")).expect("target directory should exist");
    symlink_file("missing-target", fixture.path().join("source/link")).expect("source symbolic link should be created");
    assert_link_kind_deadline_keeps_existing_file(fixture.path());
}

#[cfg(unix)]
#[test]
fn test_rooted_symlink_copy_deadline_checkpoint_keeps_existing_file() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).expect("source directory should exist");
    fs::create_dir(fixture.path().join("target")).expect("target directory should exist");
    std::os::unix::fs::symlink("missing-target", fixture.path().join("source/link"))
        .expect("source symbolic link should be created");
    assert_link_kind_deadline_keeps_existing_file(fixture.path());
}

fn assert_link_kind_deadline_keeps_existing_file(root: &Path) {
    fs::write(root.join("target/link"), b"protected").expect("preexisting target should exist");
    let filesystem = LocalFileSystem::rooted(root).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedLinkKindInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired deadline after link inspection must stop before target removal");
    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(0, failure.partial_stats().files());
    assert_eq!(0, failure.partial_stats().bytes());
    assert_eq!(
        b"protected",
        fs::read(root.join("target/link"))
            .expect("preexisting target should remain")
            .as_slice()
    );
}

#[cfg(unix)]
#[test]
fn test_rooted_copy_deadline_after_followed_directory_resolution_keeps_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).expect("source directory should exist");
    fs::create_dir(fixture.path().join("link-target")).expect("link target should exist");
    fs::write(fixture.path().join("link-target/old"), b"protected").expect("old target should exist");
    symlink("../link-target", fixture.path().join("source/link-dir")).expect("directory link should exist");
    fs::create_dir(fixture.path().join("target")).expect("destination should exist");
    fs::write(fixture.path().join("target/link-dir"), b"old type").expect("conflicting target should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    observations::reset();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::FollowedLinkResolved);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_symlink_policy(LocalSymlinkPolicy::FollowWithinScope)
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired link resolution must stop before replacing its destination");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(
        b"old type",
        fs::read(fixture.path().join("target/link-dir"))
            .expect("preexisting file should remain")
            .as_slice()
    );
    assert!(fixture.path().join("target/link-dir").is_file());
    assert_eq!(
        observations::metadata_count_at_boundary(),
        Some(observations::snapshot().0),
        "deadline expiration must prevent post-resolution source metadata observation",
    );
}

#[test]
fn test_rooted_copy_deadline_after_facade_identity_probe_prevents_destination_probe() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    observations::reset();
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopySourceIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after source identity probe must stop before destination inspection");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.error().path().unwrap().ends_with("source"));
    assert!(!fixture.path().join("target").exists());
}

#[test]
fn test_rooted_copy_deadline_overrides_failed_facade_source_identity_probe() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopySourceIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("missing-source"),
            Path::new("target"),
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after a failed source identity probe must take precedence");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.error().path().unwrap().ends_with("missing-source"));
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target").exists());
}

#[test]
fn test_rooted_copy_deadline_overrides_failed_facade_target_identity_probe() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let invalid_target = PathBuf::from(format!("target-{}", "x".repeat(300)));
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyTargetIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            &invalid_target,
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after a failed target identity probe must take precedence");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.error().path().unwrap().to_string_lossy().contains("target-"));
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
}

#[cfg(feature = "test-support")]
#[test]
fn test_rooted_file_copy_deadline_after_failed_source_open_overrides_native_error() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    fs::create_dir(fixture.path().join("target")).expect("target root should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _fault = crate::test_support::install_test_fault("rooted-copy-source-open-native")
        .expect("native source open fault should install");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyFileSourceOpenReturned);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target/file"),
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired deadline after failed source open must override the native error");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target/file").exists());
}

#[cfg(feature = "test-support")]
#[test]
fn test_rooted_file_copy_deadline_overrides_failed_source_handle_metadata() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    fs::create_dir(fixture.path().join("target")).expect("target root should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _fault = crate::test_support::install_test_fault("rooted-copy-source-metadata-native")
        .expect("source metadata fault should install");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyFileSourceMetadataInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target/file"),
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after a failed source handle metadata probe must take precedence");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target/file").exists());
}

#[cfg(feature = "test-support")]
#[test]
fn test_rooted_file_copy_deadline_overrides_failed_destination_metadata() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::write(fixture.path().join("source"), b"payload").expect("source should exist");
    fs::create_dir(fixture.path().join("target")).expect("target root should exist");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _fault = crate::test_support::install_test_fault("rooted-copy-destination-metadata")
        .expect("destination metadata fault should install");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyFileDestinationMetadataInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target/file"),
            &LocalCopyOptions::new().with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after a failed destination metadata probe must take precedence");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target/file").exists());
}

#[test]
fn test_rooted_copy_deadline_after_destination_ancestor_lstat_skips_open_probe() {
    let fixture = tempfile::tempdir().expect("fixture");
    fs::create_dir(fixture.path().join("source")).expect("source directory");
    fs::write(fixture.path().join("source/payload"), b"keep").expect("source child");
    fs::create_dir(fixture.path().join("target")).expect("target directory");
    fs::write(fixture.path().join("target/sentinel"), b"preserve").expect("target child");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyDestinationAncestorLstatInspected);
    let open_probe = NativeIoFaultGuard::fail_on(NativeIoPoint::RootOpen, 1);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after ancestor lstat must stop before opening it");

    assert!(
        !open_probe.fired(),
        "expired ancestor lstat must prevent the next native open"
    );
    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        b"preserve",
        fs::read(fixture.path().join("target/sentinel")).unwrap().as_slice()
    );
}

#[test]
fn test_rooted_copy_deadline_after_failed_destination_ancestor_lstat_returns_timeout() {
    let fixture = tempfile::tempdir().expect("fixture");
    fs::create_dir(fixture.path().join("source")).expect("source directory");
    fs::write(fixture.path().join("source/payload"), b"keep").expect("source child");
    fs::create_dir(fixture.path().join("target")).expect("target directory");
    fs::write(fixture.path().join("target/sentinel"), b"preserve").expect("target child");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyDestinationAncestorLstatInspected);
    let lstat_fault = NativeIoFaultGuard::fail_on(NativeIoPoint::RootedCopyAncestorLstat, 1);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("expired failed ancestor lstat must report the deadline");

    assert!(lstat_fault.fired(), "the ancestor lstat failure must be injected");
    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.error().path().is_some_and(|path| path.ends_with("target")));
    assert_eq!(None, failure.error().target());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        b"preserve",
        fs::read(fixture.path().join("target/sentinel")).unwrap().as_slice()
    );
}

#[test]
fn test_rooted_copy_deadline_after_child_directory_identity_preserves_prior_progress() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).expect("source root");
    fs::write(fixture.path().join("source/first"), b"copied").expect("first child");
    fs::create_dir(fixture.path().join("source/child")).expect("child directory");
    fs::create_dir(fixture.path().join("target")).expect("target root");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyChildDirectoryIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after child identity inspection must stop before preparing that child");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.failed_source_path().unwrap().ends_with("source/child"));
    let first_was_copied = fixture.path().join("target/first").exists();
    assert_eq!(
        if first_was_copied {
            LocalCopyFailureState::PartiallyPublished
        } else {
            LocalCopyFailureState::Unchanged
        },
        failure.state()
    );
    assert_eq!(u64::from(first_was_copied), failure.partial_stats().files());
    if first_was_copied {
        assert_eq!(
            b"copied",
            fs::read(fixture.path().join("target/first")).unwrap().as_slice()
        );
    }
    assert!(!fixture.path().join("target/child").exists());
}

#[test]
fn test_rooted_copy_deadline_after_root_reader_identity_preserves_existing_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    fs::write(fixture.path().join("source/payload"), b"source").unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    fs::write(fixture.path().join("target/keep"), b"keep").unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyRootReaderIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after root reader identity must stop before traversal");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        b"keep",
        fs::read(fixture.path().join("target/keep")).unwrap().as_slice()
    );
    assert!(!fixture.path().join("target/payload").exists());
}

#[test]
fn test_rooted_tree_copy_deadline_before_root_reader_metadata_preserves_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    fs::write(fixture.path().join("source/payload"), b"source").unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    fs::write(fixture.path().join("target/keep"), b"keep").unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyBeforeRootReaderMetadata);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline before root-reader metadata must stop traversal");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        b"keep",
        fs::read(fixture.path().join("target/keep")).unwrap().as_slice()
    );
    assert!(!fixture.path().join("target/payload").exists());
}

#[test]
fn test_rooted_tree_copy_deadline_during_reader_identity_check_keeps_destination() {
    for boundary in [
        DeadlineBoundary::RootedCopyIdentityHandleOpened,
        DeadlineBoundary::RootedCopyIdentityHandleMetadataRead,
    ] {
        let fixture = tempfile::tempdir().expect("fixture");
        let source = fixture.path().join("source");
        let target = fixture.path().join("target");
        fs::create_dir(&source).expect("source directory");
        fs::create_dir(&target).expect("target directory");
        fs::write(source.join("payload"), b"source").expect("source payload");
        fs::write(target.join("existing"), b"target").expect("existing target");
        let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");
        let _clock = observations::DeadlineClockGuard::expire_at(boundary);

        let failure = filesystem
            .copy_with_options(
                Path::new("source"),
                Path::new("target"),
                &LocalCopyOptions::new()
                    .with_tree_source()
                    .with_deadline(Duration::from_secs(60)),
            )
            .expect_err("no source entry may be copied after reader identity expires");

        assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
        assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
        assert!(
            failure
                .failed_source_path()
                .expect("source context")
                .ends_with("source")
        );
        assert!(
            failure
                .failed_target_path()
                .expect("target context")
                .ends_with("target")
        );
        assert_eq!(
            b"source",
            fs::read(source.join("payload")).expect("original source").as_slice()
        );
        assert_eq!(
            b"target",
            fs::read(target.join("existing")).expect("original target").as_slice()
        );
        assert!(!target.join("payload").exists());
    }
}

#[test]
fn test_rooted_tree_copy_deadline_before_child_reader_metadata_preserves_prior_progress() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    fs::create_dir(fixture.path().join("source/child")).unwrap();
    fs::write(fixture.path().join("source/child/payload"), b"source").unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyBeforeChildReaderMetadata);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline before child-reader metadata must stop before traversal");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.failed_source_path().unwrap().ends_with("source/child"));
    assert_eq!(LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(fixture.path().join("target/child").is_dir());
    assert!(!fixture.path().join("target/child/payload").exists());
}

#[test]
fn test_rooted_tree_copy_deadline_before_source_directory_metadata_preserves_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    fs::write(fixture.path().join("source/payload"), b"source").unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    fs::write(fixture.path().join("target/keep"), b"keep").unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyBeforeSourceDirectoryMetadata);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline before source directory metadata must stop traversal");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        b"keep",
        fs::read(fixture.path().join("target/keep")).unwrap().as_slice()
    );
}

#[test]
fn test_rooted_tree_copy_deadline_after_source_directory_metadata_preserves_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    fs::write(fixture.path().join("source/payload"), b"source").unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    fs::write(fixture.path().join("target/keep"), b"keep").unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopySourceDirectoryMetadataInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after source metadata must stop before overlap checks");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        b"keep",
        fs::read(fixture.path().join("target/keep")).unwrap().as_slice()
    );
}

#[cfg(unix)]
#[test]
fn test_rooted_symlink_copy_deadline_before_source_metadata_preserves_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    symlink("missing", fixture.path().join("source/link")).unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopySymlinkBeforeSourceMetadata);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline before symlink metadata must stop the tree copy");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target/link").exists());
}

#[cfg(unix)]
#[test]
fn test_rooted_symlink_copy_deadline_after_source_metadata_preserves_target() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    symlink("missing", fixture.path().join("source/link")).unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopySymlinkSourceMetadataInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after symlink metadata must stop before destination inspection");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target/link").exists());
}

#[cfg(unix)]
#[test]
fn test_rooted_symlink_copy_deadline_overrides_failed_source_metadata_probe() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    let source_link = fixture.path().join("source/link");
    symlink("missing", &source_link).unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    let removed_link = source_link.clone();
    let _callback = observations::install_rooted_copy_symlink_before_source_metadata_callback(move || {
        fs::remove_file(removed_link).expect("enumerated source link should be removable");
    });
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopySymlinkSourceMetadataInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after a failed symlink metadata probe must take precedence");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target/link").exists());
}

#[cfg(unix)]
#[test]
fn test_rooted_followed_link_deadline_overrides_missing_identity_probe() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    symlink("missing", fixture.path().join("source/link")).unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyFollowedLinkIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_symlink_policy(LocalSymlinkPolicy::FollowWithinScope)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after a failed followed-link identity probe must take precedence");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(!fixture.path().join("target/link").exists());
}

#[cfg(unix)]
#[test]
fn test_rooted_symlink_copy_deadline_after_destination_metadata_preserves_alias() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    let external = tempfile::tempdir().expect("external fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    symlink("missing", fixture.path().join("source/link")).unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    let external_file = external.path().join("outside");
    fs::write(&external_file, b"external original").unwrap();
    symlink(&external_file, fixture.path().join("target/link")).unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock =
        observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopySymlinkDestinationMetadataInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after destination metadata must preserve an existing alias");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(
        fs::symlink_metadata(fixture.path().join("target/link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(b"external original", fs::read(external_file).unwrap().as_slice());
}

#[cfg(unix)]
#[test]
fn test_rooted_symlink_copy_preserves_destination_when_source_link_disappears_before_metadata() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    let source_link = fixture.path().join("source/link");
    symlink("missing", &source_link).unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    fs::write(fixture.path().join("target/keep"), b"keep").unwrap();
    let removed_link = source_link.clone();
    let _callback = observations::install_rooted_copy_symlink_before_source_metadata_callback(move || {
        fs::remove_file(removed_link).expect("enumerated source link should be removable");
    });
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new().with_tree_source(),
        )
        .expect_err("a source symlink removed before metadata must be reported");

    assert_eq!(ErrorKind::NotFound, failure.error().io_error_kind());
    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert!(failure.failed_source_path().unwrap().ends_with("source/link"));
    assert_eq!(
        b"keep",
        fs::read(fixture.path().join("target/keep")).unwrap().as_slice()
    );
    assert!(!fixture.path().join("target/link").exists());
}

#[test]
fn test_rooted_copy_deadline_after_child_reader_identity_preserves_prior_progress() {
    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).unwrap();
    fs::create_dir(fixture.path().join("source/child")).unwrap();
    fs::write(fixture.path().join("source/child/payload"), b"source").unwrap();
    fs::create_dir(fixture.path().join("target")).unwrap();
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyChildReaderIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after child reader identity must stop before traversal");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.failed_source_path().unwrap().ends_with("source/child"));
    assert_eq!(LocalCopyFailureState::PartiallyPublished, failure.state());
    assert!(fixture.path().join("target/child").is_dir());
    assert!(!fixture.path().join("target/child/payload").exists());
}

#[cfg(unix)]
#[test]
fn test_rooted_copy_deadline_after_followed_link_identity_preserves_prior_progress() {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir().expect("fixture should exist");
    fs::create_dir(fixture.path().join("source")).expect("source root");
    fs::write(fixture.path().join("source/first"), b"copied").expect("first child");
    fs::write(fixture.path().join("source/referent"), b"linked").expect("link referent");
    symlink("referent", fixture.path().join("source/link")).expect("source link");
    fs::create_dir(fixture.path().join("target")).expect("target root");
    let filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem should open");
    let _clock = observations::DeadlineClockGuard::expire_at(DeadlineBoundary::RootedCopyFollowedLinkIdentityInspected);

    let failure = filesystem
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_symlink_policy(LocalSymlinkPolicy::FollowWithinScope)
                .with_deadline(Duration::from_secs(60)),
        )
        .expect_err("deadline after followed-link identity inspection must stop before the next operation");

    assert_eq!(ErrorKind::TimedOut, failure.error().io_error_kind());
    assert!(failure.failed_source_path().unwrap().ends_with("source/link"));
    let copied_files = ["first", "referent"]
        .into_iter()
        .filter(|name| fixture.path().join("target").join(name).exists())
        .count();
    assert_eq!(
        if copied_files == 0 {
            LocalCopyFailureState::Unchanged
        } else {
            LocalCopyFailureState::PartiallyPublished
        },
        failure.state()
    );
    assert_eq!(copied_files as u64, failure.partial_stats().files());
    for name in ["first", "referent"] {
        if fixture.path().join("target").join(name).exists() {
            let expected: &[u8] = if name == "first" { b"copied" } else { b"linked" };
            assert_eq!(
                expected,
                fs::read(fixture.path().join("target").join(name)).unwrap().as_slice()
            );
        }
    }
    assert!(!fixture.path().join("target/link").exists());
}
