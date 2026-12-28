// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::LocalFileErrorKind;
use crate::LocalFileOperation;
use crate::LocalFileSystem;
use crate::LocalListOptions;
use crate::options::LocalDirectoryOpenOptions;
use crate::options::LocalTempDirectoryOptions;
use crate::options::LocalTreeValidationOptions;
use crate::outcome::LocalTreeAccessState;
use crate::policy::LocalOwnerAccessPolicy;
use crate::policy::LocalPrivacyRequirement;
use crate::tests::native_io_fault_tests::NativeIoFaultGuard;
use crate::tests::native_io_fault_tests::NativeIoPoint;

#[test]
#[cfg(unix)]
fn test_staged_owner_policy_limits_fail_before_mutation_and_keep_the_stage() {
    let fixture = crate::test_fixture_tempdir().expect("fixture should be created");
    let filesystem = LocalFileSystem::host().expect("host filesystem should open");
    let parent = filesystem
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent should open");
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage should be created");
    stage
        .write_file_new(Path::new("one"), &mut &b"1"[..], 1)
        .expect("first file should be written");
    stage
        .write_file_new(Path::new("two"), &mut &b"2"[..], 1)
        .expect("second file should be written");

    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new().with_max_entries(1))
        .expect_err("entry ceiling should reject the larger tree");
    assert_eq!(error.cause().kind(), LocalFileErrorKind::ResourceLimit);
    stage.cleanup().expect("stage should clean up");
}

#[test]
fn test_owner_policy_preflight_native_failures_preserve_the_original_stage() {
    let fixture = crate::test_fixture_tempdir().expect("fixture");
    let parent = LocalFileSystem::host()
        .expect("host filesystem")
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent authority");
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("ordinary stage");
    let root = stage.directory().diagnostic_path().to_path_buf();
    let path = root.join("payload");
    stage
        .write_file_new(Path::new("payload"), &mut &b"original"[..], 8)
        .expect("payload");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("original mode");
    let identity = stage.identity().expect("stage identity").clone();
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);

    for (point, occurrence, operation, diagnostic) in [
        (
            NativeIoPoint::RootMetadata,
            1,
            LocalFileOperation::List,
            Some(Path::new("/")),
        ),
        (
            NativeIoPoint::OpenCursor,
            2,
            LocalFileOperation::Metadata,
            Some(root.as_path()),
        ),
        (NativeIoPoint::Observation, 1, LocalFileOperation::Metadata, None),
        (
            NativeIoPoint::OpenCursor,
            3,
            LocalFileOperation::Metadata,
            Some(parent.diagnostic_path()),
        ),
    ] {
        let fault = NativeIoFaultGuard::fail_on(point, occurrence);
        let failure = stage
            .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
            .expect_err("an incomplete preflight cannot change access");
        assert!(fault.fired(), "{point:?} occurrence {occurrence}");
        assert_eq!(LocalTreeAccessState::Preserved, failure.access_state());
        assert_eq!(LocalFileErrorKind::Io, failure.cause().kind());
        assert_eq!(
            operation,
            failure.cause().operation(),
            "{point:?} occurrence {occurrence}"
        );
        assert_eq!(diagnostic, failure.cause().path(), "{point:?} occurrence {occurrence}");
        assert_eq!(None, stage.owner_access_policy());
        drop(fault);
        assert_eq!(Some(&identity), stage.observation().expect("retained stage").identity());
        assert_eq!(
            0o644,
            fs::metadata(&path).expect("preserved metadata").permissions().mode() & 0o777
        );
        assert_eq!(b"original", fs::read(&path).expect("preserved data").as_slice());
    }

    stage
        .write_file_new(Path::new("retry"), &mut &b"second"[..], 6)
        .expect("stage still accepts writes");
    stage.cleanup().expect("original stage remains cleanable");
    assert!(!root.exists());
}

#[test]
fn test_private_staged_directory_creation_and_reopen_by_identity() {
    let fixture = crate::test_fixture_tempdir().expect("fixture should be created");
    let filesystem = LocalFileSystem::host().expect("host filesystem should open");
    let parent = filesystem
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent should open");
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_privacy(LocalPrivacyRequirement::Required))
        .expect("private stage should be created");
    let name = stage.relative_name().to_os_string();
    let identity = stage.identity().expect("created identity should be available").clone();
    let path = fixture.path().join(&name);
    let retained = stage.retain_in_place();

    let reopened = parent
        .open_staged_directory(
            Path::new(&name),
            &identity,
            &LocalTreeValidationOptions::new().with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect("private stage should reopen by its captured identity");
    reopened.cleanup().expect("reopened stage should clean up");
    assert!(!path.exists(), "reopened owner should remove the stage");
    drop(retained);
}
