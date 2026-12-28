// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

//! Owner access policies must be applied and retained throughout stage use.

#[cfg(target_os = "macos")]
use std::ffi::OsStr;
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::Path;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalDirectoryHandle;
#[cfg(target_os = "linux")]
use qubit_local_files::directory::LocalTreeEntry;
#[cfg(target_os = "linux")]
use qubit_local_files::directory::LocalTreeValidationOptions;
use qubit_local_files::error::LocalFileErrorKind;
#[cfg(target_os = "linux")]
use qubit_local_files::observation::LocalObservationRequirement;
#[cfg(target_os = "linux")]
use qubit_local_files::observation::LocalSecurityObservationOptions;
#[cfg(target_os = "linux")]
use qubit_local_files::options::LocalCreateDirectoryOptions;
use qubit_local_files::options::LocalDirectoryOpenOptions;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use qubit_local_files::options::LocalListOptions;
#[cfg(target_os = "linux")]
use qubit_local_files::options::LocalTempCleanupLimits;
use qubit_local_files::options::LocalTempDirectoryOptions;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use qubit_local_files::options::LocalTreePublishOptions;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use qubit_local_files::outcome::LocalTreeAccessState;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use qubit_local_files::outcome::LocalTreeMutationState;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use qubit_local_files::outcome::LocalTreePublication;
#[cfg(target_os = "linux")]
use qubit_local_files::policy::LocalFileSyncRequirement;
use qubit_local_files::policy::LocalOwnerAccessPolicy;
#[cfg(target_os = "linux")]
use qubit_local_files::policy::LocalPrivacyRequirement;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use qubit_local_files::policy::LocalTreeFinalAccess;
#[cfg(all(feature = "test-support", target_os = "linux"))]
use qubit_local_files::test_support::install_test_fault;
use tempfile::TempDir;

fn parent(scratch: &TempDir) -> LocalDirectoryHandle {
    LocalFileSystem::host()
        .expect("host filesystem")
        .open_directory_with_options(scratch.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent authority")
}

#[cfg(target_os = "macos")]
#[test]
fn test_unix_owner_policy_is_unsupported_before_stage_creation() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);

    let error = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
        .expect_err("macOS does not provide the exact Unix owner ACL backend");

    assert_eq!(LocalFileErrorKind::Unsupported, error.cause().kind());
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(None, error.stage_identity());
    assert!(error.to_string().contains(&error.cause().to_string()));
    assert!(error.into_stage().is_none());
    assert_eq!(0, fs::read_dir(scratch.path()).expect("parent contents").count());
}

#[cfg(target_os = "macos")]
#[test]
fn test_macos_owner_policy_on_existing_stage_is_unsupported_without_permission_mutation() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().expect("scratch parent");
    let authority = parent(&scratch);
    let mut stage = authority
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("ordinary stage");
    let root = scratch.path().join(stage.relative_name());
    let file = root.join("payload");
    fs::write(&file, b"unchanged").expect("payload");
    let before_root = fs::metadata(&root).unwrap().permissions().mode();
    let before_file = fs::metadata(&file).unwrap().permissions().mode();
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .unwrap_err();
    assert_eq!(LocalFileErrorKind::Unsupported, error.cause().kind());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert!(error.to_string().contains(&error.cause().to_string()));
    assert!(
        error.into_retained_resources().is_empty(),
        "the caller still owns the stage"
    );
    assert_eq!(None, stage.owner_access_policy());
    assert_eq!(before_root, fs::metadata(&root).unwrap().permissions().mode());
    assert_eq!(before_file, fs::metadata(&file).unwrap().permissions().mode());
    assert_eq!(b"unchanged", fs::read(&file).unwrap().as_slice());
    stage
        .write_file_new(Path::new("retry"), &mut &b"second payload"[..], 64)
        .expect("unsupported policy leaves the stage writable under its original policy");
    assert_eq!(b"second payload", fs::read(root.join("retry")).unwrap().as_slice());
    stage.cleanup().expect("cleanup retained stage");
}

#[cfg(target_os = "macos")]
#[test]
fn test_macos_publish_with_unsupported_owner_policy_retains_stage_for_retry() {
    let scratch = tempfile::tempdir().expect("scratch parent");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("ordinary stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"publication bytes"[..], 64)
        .expect("stage payload");
    let identity = stage.identity().expect("identity").clone();
    let target = OsStr::new("published");
    let error = stage
        .publish_new(
            &parent,
            target,
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600)),
        )
        .expect_err("unsupported access policy must prevent publication");
    assert_eq!(LocalFileErrorKind::Unsupported, error.cause().kind());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(LocalTreePublication::NotPublished, error.publication());
    assert_eq!(None, error.owner_access_policy());
    assert!(!scratch.path().join(target).exists());

    let stage = error.into_stage().expect("the original stage remains recoverable");
    assert_eq!(Some(&identity), stage.identity());
    let outcome = stage
        .publish_new(
            &parent,
            target,
            &LocalTreePublishOptions::new().with_access(LocalTreeFinalAccess::CurrentUserOnly),
        )
        .expect("retry with ordinary owner access");
    assert_eq!(LocalTreePublication::Published, outcome.publication());
    assert_eq!(LocalTreeAccessState::CurrentUserOnly, outcome.access_state());
    assert_eq!(None, outcome.owner_access_policy());
    assert_eq!(
        b"publication bytes",
        fs::read(scratch.path().join("published/payload"))
            .expect("published payload")
            .as_slice()
    );
}

#[cfg(windows)]
#[test]
fn test_unix_only_owner_policy_is_invalid_before_stage_creation() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);

    let error = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
        .expect_err("Windows owner policies require native masks");

    assert_eq!(LocalFileErrorKind::InvalidOptions, error.cause().kind());
    assert_eq!(0, fs::read_dir(scratch.path()).expect("parent contents").count());
}

#[cfg(target_os = "linux")]
#[test]
fn test_custom_owner_policies_create_exact_directory_and_file_modes() {
    for (directory_mode, file_mode) in [(0o700, 0o600), (0o700, 0o400)] {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let parent = parent(&scratch);
        let policy = LocalOwnerAccessPolicy::new().with_unix_modes(directory_mode, file_mode);
        let mut stage = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
            .expect("stage with exact owner policy");
        stage
            .write_file_new(Path::new("nested/payload"), &mut &b"payload"[..], 64)
            .expect("create nested file with policy");

        let stage_path = scratch.path().join(stage.relative_name());
        assert_eq!(
            directory_mode,
            fs::metadata(&stage_path).expect("stage metadata").mode() & 0o777
        );
        assert_eq!(
            directory_mode,
            fs::metadata(stage_path.join("nested")).expect("nested metadata").mode() & 0o777
        );
        assert_eq!(
            file_mode,
            fs::metadata(stage_path.join("nested/payload"))
                .expect("file metadata")
                .mode()
                & 0o777
        );
        let observed = stage
            .directory()
            .security_observation(
                &LocalSecurityObservationOptions::new().with_access(LocalObservationRequirement::Required),
            )
            .expect("same-object access observation");
        assert_eq!(
            Some(directory_mode),
            observed
                .access()
                .and_then(|access| access.unix())
                .map(|access| access.mode())
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn test_custom_read_only_policy_reopens_with_required_privacy() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o500, 0o400);
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
        .expect("stage with read-only policy");
    let name = stage.relative_name().to_os_string();
    let identity = stage.identity().expect("stage identity").clone();
    drop(stage.retain_in_place());

    let reopened = parent.open_staged_directory(
        Path::new(&name),
        &identity,
        &LocalTreeValidationOptions::new()
            .with_owner_access_policy(policy)
            .with_privacy(LocalPrivacyRequirement::Required),
    );
    assert!(
        reopened.is_ok(),
        "custom read-only owner policy and required privacy must share validation: {reopened:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn test_reopening_stage_with_special_mode_bits_fails_required_privacy() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let name = stage.relative_name().to_os_string();
    let identity = stage.identity().expect("stage identity").clone();
    let path = scratch.path().join(&name);
    drop(stage.retain_in_place());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o2700)).expect("set special mode bit");

    let error = parent
        .open_staged_directory(
            Path::new(&name),
            &identity,
            &LocalTreeValidationOptions::new().with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect_err("required privacy rejects special mode bits");
    assert_eq!(LocalFileErrorKind::RequirementNotMet, error.kind());
    fs::remove_dir(&path).expect("remove retained stage after reopen rejection");
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_rejects_unreadable_modes_before_stage_creation() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    for mode in [0o000, 0o100, 0o200, 0o300] {
        let policy = LocalOwnerAccessPolicy::new().with_unix_modes(mode, 0o600);
        let error = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
            .expect_err("stage policy must permit post-creation verification");
        assert_eq!(LocalFileErrorKind::InvalidOptions, error.cause().kind());
        assert_eq!(0, fs::read_dir(scratch.path()).expect("parent contents").count());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_transition_reports_policy_and_exact_modes() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 64)
        .expect("payload");

    for (directory_mode, file_mode) in [(0o700, 0o600), (0o500, 0o400), (0o700, 0o600)] {
        let policy = LocalOwnerAccessPolicy::new().with_unix_modes(directory_mode, file_mode);
        let outcome = stage
            .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
            .expect("apply exact owner policy");
        assert_eq!(LocalTreeAccessState::OwnerPolicyApplied, outcome.access_state());
        assert_eq!(Some(&policy), outcome.owner_access_policy());
        let root = scratch.path().join(stage.relative_name());
        assert_eq!(
            directory_mode,
            fs::metadata(root).expect("root metadata").mode() & 0o777
        );
        assert_eq!(
            file_mode,
            fs::metadata(scratch.path().join(stage.relative_name()).join("payload"))
                .expect("payload metadata")
                .mode()
                & 0o777
        );
    }
    stage.cleanup().expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_final_verification_supports_explicit_large_limit() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    for index in 0..512 {
        let relative = format!("payload-{index:04}");
        stage
            .write_file_new(Path::new(&relative), &mut &b"payload"[..], 16)
            .expect("payload");
    }
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new().with_max_entries(512))
        .expect("explicit 512-entry owner policy should succeed");
    let root = scratch.path().join(stage.relative_name());
    assert_eq!(512, fs::read_dir(&root).expect("stage contents").count());
    assert_eq!(
        0o700,
        fs::metadata(&root).expect("root metadata").permissions().mode() & 0o777
    );
    assert_eq!(
        0o600,
        fs::metadata(root.join("payload-0256"))
            .expect("file metadata")
            .permissions()
            .mode()
            & 0o777
    );
    assert_eq!(
        b"payload",
        fs::read(root.join("payload-0256")).expect("payload bytes").as_slice()
    );
    stage.cleanup().expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn test_invalid_owner_policy_is_rejected_before_stage_creation() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let invalid = LocalOwnerAccessPolicy::new().with_unix_modes(0o770, 0o600);
    let error = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(invalid))
        .expect_err("group permissions are outside the owner policy contract");
    assert_eq!(LocalFileErrorKind::InvalidOptions, error.cause().kind());
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(0, fs::read_dir(scratch.path()).expect("parent contents").count());
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_failure_on_second_child_reports_mixed_and_retains_policy() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("a"), &mut &b"a"[..], 8)
        .expect("first file");
    stage
        .write_file_new(Path::new("b"), &mut &b"b"[..], 8)
        .expect("second file");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-apply").expect("fault selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("second child application should fail");
    assert_eq!(LocalTreeAccessState::Mixed, error.access_state());
    assert_eq!(Some(&policy), stage.owner_access_policy());
    drop(error);
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("retry should apply and verify the configured policy");
    stage.cleanup().expect("cleanup after explicit retry");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_identity_replacement_prevents_chmod() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"original"[..], 32)
        .expect("payload");
    let path = scratch.path().join(stage.relative_name()).join("payload");
    let mut backup_name = path.as_os_str().to_os_string();
    backup_name.push(".owner-policy-original");
    let backup = std::path::PathBuf::from(backup_name);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-replace-before-open").expect("replacement selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("replacement identity must be detected before applying permissions");
    assert_eq!(LocalFileErrorKind::ChangedDuringRead, error.cause().kind());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    drop(error);
    fs::remove_file(&path).expect("remove injected replacement");
    fs::rename(&backup, &path).expect("restore original identity");
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("original object remains eligible for policy application");
    stage.cleanup().expect("cleanup");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_replacement_fault_preserves_original_when_backup_name_is_blocked() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"original"[..], 32)
        .expect("payload");
    let path = scratch.path().join(stage.relative_name()).join("payload");
    let mut backup_name = path.as_os_str().to_os_string();
    backup_name.push(".owner-policy-original");
    let backup = std::path::PathBuf::from(backup_name);
    fs::create_dir(&backup).expect("block backup name with a directory");

    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-replace-before-open").expect("replacement selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("failed backup rename must stop policy conversion");
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(LocalFileErrorKind::IsDirectory, error.cause().kind());
    assert_eq!(
        b"original",
        fs::read(&path).expect("original payload remains").as_slice()
    );
    drop(error);
    fs::remove_dir(&backup).expect("remove blocker");
    stage.cleanup().expect("cleanup stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_stage_replacement_fault_preserves_stage_when_backup_name_is_blocked() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let native = scratch.path().join(stage.relative_name());
    let mut backup_name = native.as_os_str().to_os_string();
    backup_name.push(".owner-policy-original");
    let backup = std::path::PathBuf::from(backup_name);
    fs::create_dir(&backup).expect("block backup name with a directory");
    fs::write(backup.join("blocker"), b"keep").expect("make blocker non-empty");

    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-replace-stage-before-root").expect("replacement selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("failed stage rename must stop root policy mutation");
    assert_eq!(LocalTreeAccessState::Mixed, error.access_state());
    assert_eq!(LocalFileErrorKind::Io, error.cause().kind());
    assert!(native.join("payload").is_file());
    drop(error);
    fs::remove_dir_all(&backup).expect("remove blocker");
    stage.cleanup().expect("cleanup stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_final_replacement_fault_reports_indeterminate_when_backup_name_is_blocked() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let path = scratch.path().join(stage.relative_name()).join("payload");
    let mut backup_name = path.as_os_str().to_os_string();
    backup_name.push(".owner-policy-original");
    let backup = std::path::PathBuf::from(backup_name);
    fs::create_dir(&backup).expect("block backup name");

    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-replace-before-final-verify").expect("replacement selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("failed final binding replacement must report an indeterminate verification");
    assert_eq!(LocalTreeAccessState::Indeterminate, error.access_state());
    assert_eq!(LocalFileErrorKind::IsDirectory, error.cause().kind());
    assert!(path.is_file(), "the processed entry remains at its original name");
    drop(error);
    fs::remove_dir(&backup).expect("remove blocker");
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("retry verifies the complete tree");
    stage.cleanup().expect("cleanup stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_root_insertion_fault_failure_keeps_tree_recoverable() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let added = scratch
        .path()
        .join(stage.relative_name())
        .join("added-during-conversion");
    fs::create_dir(&added).expect("block injected root entry with a directory");

    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let _fault = install_test_fault("owner-policy-add-root-entry-before-final-verify").expect("insertion selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("failed insertion must be propagated");
    assert_eq!(LocalTreeAccessState::Indeterminate, error.access_state());
    assert_eq!(LocalFileErrorKind::IsDirectory, error.cause().kind());
    drop(error);
    fs::remove_dir(&added).expect("remove blocker");
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("retry verifies the complete tree");
    stage.cleanup().expect("cleanup stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_nested_insertion_fault_failure_keeps_tree_recoverable() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let _nested = stage
        .directory()
        .create_directory_with_options(Path::new("nested"), &LocalCreateDirectoryOptions::new())
        .expect("nested directory");
    stage
        .write_file_new(Path::new("nested/seed"), &mut &b"seed"[..], 32)
        .expect("nested seed");
    let added = scratch
        .path()
        .join(stage.relative_name())
        .join("nested/added-during-conversion");
    fs::create_dir(&added).expect("block injected nested entry with a directory");

    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let _fault = install_test_fault("owner-policy-add-nested-entry-before-final-verify").expect("insertion selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("failed nested insertion must be propagated");
    assert_eq!(LocalTreeAccessState::Indeterminate, error.access_state());
    assert_eq!(LocalFileErrorKind::IsDirectory, error.cause().kind());
    drop(error);
    fs::remove_dir(&added).expect("remove blocker");
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("retry verifies the complete tree");
    stage.cleanup().expect("cleanup stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_stage_identity_replacement_prevents_root_policy_mutation() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let native = scratch.path().join(stage.relative_name());
    let mut backup_name = native.as_os_str().to_os_string();
    backup_name.push(".owner-policy-original");
    let backup = std::path::PathBuf::from(backup_name);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-replace-stage-before-root").expect("replacement selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("replaced stage name must block root policy mutation");
    assert_eq!(LocalFileErrorKind::ChangedDuringRead, error.cause().kind());
    assert_eq!(LocalTreeAccessState::Mixed, error.access_state());
    drop(error);
    fs::remove_dir(&native).expect("remove injected replacement stage");
    fs::rename(&backup, &native).expect("restore original stage identity");
    stage.cleanup().expect("cleanup restored stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_final_handle_check_detects_earlier_mode_change() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-mutate-before-final-verify").expect("mode change selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("the final retained-handle verification must catch later mode changes");
    assert_eq!(LocalTreeAccessState::Indeterminate, error.access_state());
    assert_eq!(Some(&policy), stage.owner_access_policy());
    assert_eq!(
        0o600,
        fs::metadata(scratch.path().join(stage.relative_name()).join("payload"))
            .expect("mutated payload")
            .mode()
            & 0o777
    );
    drop(error);
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("explicit retry restores exact policy");
    stage.cleanup().expect("cleanup after retry");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_final_check_detects_replaced_processed_entry() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"original"[..], 32)
        .expect("payload");
    let path = scratch.path().join(stage.relative_name()).join("payload");
    let mut backup_name = path.as_os_str().to_os_string();
    backup_name.push(".owner-policy-original");
    let backup = std::path::PathBuf::from(backup_name);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let _fault = install_test_fault("owner-policy-replace-before-final-verify").expect("replacement selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("final pathname binding must match the retained entry identity");
    assert_eq!(LocalTreeAccessState::Indeterminate, error.access_state());
    assert_eq!(Some(&policy), stage.owner_access_policy());
    drop(error);
    fs::remove_file(&path).expect("remove injected replacement");
    fs::rename(&backup, &path).expect("restore original object");
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("explicit retry restores exact tree policy");
    stage.cleanup().expect("cleanup");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_final_enumeration_detects_new_root_entry() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let added = scratch
        .path()
        .join(stage.relative_name())
        .join("added-during-conversion");
    let _fault =
        install_test_fault("owner-policy-add-root-entry-before-final-verify").expect("root insertion selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("final enumeration must include entries inserted after the preflight snapshot");
    assert_eq!(LocalTreeAccessState::Indeterminate, error.access_state());
    assert_eq!(LocalFileErrorKind::ChangedDuringRead, error.cause().kind());
    assert!(added.exists(), "injected entry should remain available for recovery");
    drop(error);
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("explicit retry applies policy to the complete current tree");
    stage.cleanup().expect("cleanup recovered tree");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_owner_policy_final_enumeration_detects_new_nested_entry() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
        .expect("stage");
    stage
        .write_file_new(Path::new("nested/seed"), &mut &b"seed"[..], 32)
        .expect("nested seed");
    let added = scratch
        .path()
        .join(stage.relative_name())
        .join("nested/added-during-conversion");
    let _fault =
        install_test_fault("owner-policy-add-nested-entry-before-final-verify").expect("nested insertion selector");
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("recursive final enumeration must include nested insertions");
    assert_eq!(LocalTreeAccessState::Indeterminate, error.access_state());
    assert_eq!(LocalFileErrorKind::ChangedDuringRead, error.cause().kind());
    assert!(
        added.exists(),
        "injected nested entry should remain available for recovery"
    );
    drop(error);
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect("explicit retry applies policy to the complete nested tree");
    stage.cleanup().expect("cleanup recovered tree");
}

#[cfg(target_os = "linux")]
#[test]
fn test_publish_conflict_retains_stage_with_owner_policy() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    fs::write(scratch.path().join("target"), b"existing").expect("conflict target");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let error = stage
        .publish_new(
            &parent,
            OsStr::new("target"),
            &LocalTreePublishOptions::new().with_owner_access_policy(policy),
        )
        .expect_err("no-replace publication must retain stage on conflict");
    assert_eq!(LocalTreePublication::NotPublished, error.publication());
    assert_eq!(LocalTreeAccessState::OwnerPolicyApplied, error.access_state());
    assert_eq!(Some(&policy), error.owner_access_policy());
    let mut stage = error.into_stage().expect("conflicted stage retained");
    assert_eq!(Some(&policy), stage.owner_access_policy());
    stage
        .apply_access_policy(LocalTreeFinalAccess::CurrentUserOnly)
        .expect("restore cleanup access");
    stage.cleanup().expect("cleanup retained stage");
}

#[cfg(target_os = "linux")]
#[test]
fn test_access_preflight_depth_failure_reports_preserved_stage() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");

    let error = stage
        .apply_access_policy_with_options(
            LocalTreeFinalAccess::CurrentUserOnly,
            &LocalListOptions::new().with_max_depth(0),
        )
        .expect_err("depth preflight must fail before access changes");
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(LocalFileErrorKind::ResourceLimit, error.cause().kind());
    stage.cleanup().expect("cleanup preserved stage");
}

#[cfg(target_os = "linux")]
#[test]
fn test_publish_invalid_name_preserves_existing_owner_policy() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let original = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let requested = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(original))
        .expect("stage with original policy");

    let error = stage
        .publish_new(
            &parent,
            OsStr::new("nested/name"),
            &LocalTreePublishOptions::new().with_owner_access_policy(requested),
        )
        .expect_err("a multi-component name must fail preflight");
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    let stage = error.into_stage().expect("preserved stage returned");
    assert_eq!(Some(&original), stage.owner_access_policy());
    stage.cleanup().expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn test_publish_preflight_failures_preserve_existing_owner_policy() {
    use std::ffi::OsStr;

    for failure in ["name", "parent", "validation"] {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let parent = parent(&scratch);
        let other_path = scratch.path().join("other");
        fs::create_dir(&other_path).expect("other parent");
        let other_parent = LocalFileSystem::host()
            .expect("host filesystem")
            .open_directory_with_options(&other_path, &LocalDirectoryOpenOptions::new())
            .expect("other parent authority");
        let original = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
        let requested = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
        let stage = parent
            .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(original))
            .expect("stage with original policy");
        let mut options = LocalTreePublishOptions::new().with_owner_access_policy(requested);
        let destination = if failure == "name" {
            OsStr::new("nested/name")
        } else {
            OsStr::new("published")
        };
        if failure == "validation" {
            options = options.with_validation(LocalTreeValidationOptions::new().with_exact_entries(vec![
                    LocalTreeEntry::new(
                        Path::new("missing").to_path_buf(),
                        qubit_local_files::outcome::LocalFileKind::File,
                    )
                    .expect("expected entry"),
                ]));
        }
        let selected_parent = if failure == "parent" { &other_parent } else { &parent };
        let error = stage
            .publish_new(selected_parent, destination, &options)
            .expect_err("preflight failure must preserve stage strategy");
        assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state(), "{failure}");
        assert_eq!(LocalTreeAccessState::Preserved, error.access_state(), "{failure}");
        let stage = error.into_stage().expect("preserved stage returned");
        assert_eq!(Some(&original), stage.owner_access_policy(), "{failure}");
        stage.cleanup().expect("cleanup");
    }
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_required_sync_failure_retains_stage_and_policy_before_conversion() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let _fault = install_test_fault("owner-policy-sync-failure").expect("sync selector");
    let error = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(policy)
                .with_file_sync(LocalFileSyncRequirement::Required),
        )
        .expect_err("required file sync failure must block policy transition and publication");
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(None, error.owner_access_policy());
    let stage = error.into_stage().expect("stage retained");
    assert_eq!(None, stage.owner_access_policy());
    stage.cleanup().expect("cleanup retained stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_required_owner_policy_final_sync_failure_retains_changed_stage() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o500, 0o400);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let native = scratch.path().join(stage.relative_name());
    let _fault = install_test_fault("owner-policy-final-sync-failure").expect("final sync selector");
    let error = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(policy)
                .with_file_sync(LocalFileSyncRequirement::Required),
        )
        .expect_err("required final sync failure must prevent publication");
    assert_eq!(LocalTreeMutationState::Started, error.mutation_state());
    assert_eq!(LocalTreeAccessState::OwnerPolicyApplied, error.access_state());
    assert_eq!(LocalTreePublication::NotPublished, error.publication());
    assert_eq!(LocalFileErrorKind::Io, error.cause().kind());
    assert!(!scratch.path().join("published").exists());
    let mut stage = error.into_stage().expect("changed stage retained");
    assert_eq!(0o500, fs::metadata(&native).expect("stage metadata").mode() & 0o777);
    assert_eq!(
        0o400,
        fs::metadata(native.join("payload")).expect("payload metadata").mode() & 0o777
    );
    stage
        .apply_access_policy(LocalTreeFinalAccess::CurrentUserOnly)
        .expect("restore cleanup access");
    stage.cleanup().expect("cleanup retained stage");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_preferred_owner_policy_final_sync_failure_publishes_unsynced() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o500, 0o400);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let _fault = install_test_fault("owner-policy-final-sync-failure").expect("final sync selector");
    let outcome = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(policy)
                .with_file_sync(LocalFileSyncRequirement::Preferred),
        )
        .expect("preferred final sync failure may publish");
    assert_eq!(LocalTreePublication::Published, outcome.publication());
    assert!(!outcome.file_synced());
    assert_eq!(
        0o500,
        fs::metadata(scratch.path().join("published"))
            .expect("published metadata")
            .mode()
            & 0o777
    );
    assert_eq!(
        0o400,
        fs::metadata(scratch.path().join("published/payload"))
            .expect("payload metadata")
            .mode()
            & 0o777
    );
    fs::set_permissions(scratch.path().join("published"), fs::Permissions::from_mode(0o700))
        .expect("restore fixture root mode");
    fs::set_permissions(
        scratch.path().join("published/payload"),
        fs::Permissions::from_mode(0o600),
    )
    .expect("restore fixture file mode");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_required_owner_policy_sync_capability_failure_preserves_access() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let native = scratch.path().join(stage.relative_name());
    let _fault = install_test_fault("owner-policy-sync-capability").expect("capability selector");
    let error = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(policy)
                .with_file_sync(LocalFileSyncRequirement::Required),
        )
        .expect_err("required sync capability must be established before access mutation");
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(LocalFileErrorKind::Unsupported, error.cause().kind());
    assert_eq!(
        0o600,
        fs::metadata(native.join("payload")).expect("payload metadata").mode() & 0o777
    );
    error
        .into_stage()
        .expect("unchanged stage retained")
        .cleanup()
        .expect("cleanup");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_preferred_owner_policy_sync_capability_failure_publishes_unsynced() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o500, 0o400);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let _fault = install_test_fault("owner-policy-sync-capability").expect("capability selector");
    let outcome = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(policy)
                .with_file_sync(LocalFileSyncRequirement::Preferred),
        )
        .expect("preferred sync capability failure may publish");
    assert_eq!(LocalTreePublication::Published, outcome.publication());
    assert!(!outcome.file_synced());
    fs::set_permissions(scratch.path().join("published"), fs::Permissions::from_mode(0o700))
        .expect("restore fixture root mode");
    fs::set_permissions(
        scratch.path().join("published/payload"),
        fs::Permissions::from_mode(0o600),
    )
    .expect("restore fixture file mode");
}

#[cfg(target_os = "linux")]
#[test]
fn test_required_owner_policy_sync_accepts_empty_tree() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0, 0);
    let outcome = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(policy)
                .with_file_sync(LocalFileSyncRequirement::Required),
        )
        .expect("empty tree has no regular files requiring sync");
    assert_eq!(LocalTreePublication::Published, outcome.publication());
    assert!(outcome.file_synced());
    fs::set_permissions(scratch.path().join("published"), fs::Permissions::from_mode(0o700))
        .expect("restore fixture root mode");
}

#[cfg(all(feature = "test-support", target_os = "linux"))]
#[test]
fn test_publish_rechecks_source_identity_after_policy_conversion() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let native = scratch.path().join(stage.relative_name());
    let mut backup_name = native.as_os_str().to_os_string();
    backup_name.push(".owner-policy-original");
    let backup = std::path::PathBuf::from(backup_name);
    let _fault = install_test_fault("owner-policy-replace-source-before-rename").expect("source replacement selector");
    let error = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new().with_owner_access_policy(policy),
        )
        .expect_err("stage source replacement must block the rename");
    assert_eq!(LocalTreePublication::NotPublished, error.publication());
    assert_eq!(LocalFileErrorKind::ChangedDuringRead, error.cause().kind());
    assert!(
        parent
            .entry_metadata(Path::new("published"))
            .expect("target query")
            .is_none()
    );
    let stage = error.into_stage().expect("original stage authority retained");
    fs::remove_dir(&native).expect("remove replacement source");
    fs::rename(&backup, &native).expect("restore original source binding");
    stage.cleanup().expect("cleanup original stage");
}

#[cfg(target_os = "linux")]
#[test]
fn test_cleanup_failure_retains_owner_policy_for_recovery() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(policy))
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    stage.set_cleanup_limits(LocalTempCleanupLimits::new().with_max_entries(0));
    let error = stage
        .cleanup()
        .expect_err("zero cleanup budget should retain recovery owner");
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(Some(&policy), error.owner_access_policy());
    let mut resources = error.into_retained_resources();
    let mut resource = resources.pop().expect("cleanup recovery owner");
    resource.set_cleanup_limits(LocalTempCleanupLimits::new());
    resource.cleanup().expect("unbounded retry cleans the stage");
}

#[cfg(target_os = "linux")]
#[test]
fn test_empty_stage_accepts_zero_mode_root_policy() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let zero = LocalOwnerAccessPolicy::new().with_unix_modes(0, 0);
    stage
        .apply_owner_access_policy_with_options(&zero, &LocalListOptions::new())
        .expect("pre-opened empty stage can verify root policy without rewalking");
    assert_eq!(Some(&zero), stage.owner_access_policy());
    let native = scratch.path().join(stage.relative_name());
    assert_eq!(0, fs::metadata(&native).expect("root metadata").mode() & 0o777);
    drop(stage.retain_in_place());
    fs::remove_dir(native).expect("empty mode-zero root can be removed from its parent");
}

#[cfg(target_os = "linux")]
#[test]
fn test_nonempty_stage_rejects_unsearchable_root_policy_before_mutation() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0, 0o400);
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("unsearchable nonempty root cannot support final name-binding verification");
    assert_eq!(LocalFileErrorKind::RequirementNotMet, error.cause().kind());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(None, stage.owner_access_policy());
    assert_eq!(
        0o700,
        fs::metadata(scratch.path().join(stage.relative_name()))
            .expect("root metadata")
            .mode()
            & 0o777
    );
    assert_eq!(
        0o600,
        fs::metadata(scratch.path().join(stage.relative_name()).join("payload"))
            .expect("file metadata")
            .mode()
            & 0o777
    );
    stage.cleanup().expect("cleanup untouched tree");
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_depth_zero_rejects_before_permission_changes() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().expect("scratch");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 64)
        .expect("payload");
    let native = scratch.path().join(stage.relative_name()).join("payload");
    fs::set_permissions(&native, fs::Permissions::from_mode(0o600)).expect("mode");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new().with_max_depth(0))
        .expect_err("nonempty tree exceeds depth zero");
    assert_eq!(error.cause().kind(), LocalFileErrorKind::ResourceLimit);
    assert_eq!(error.access_state(), LocalTreeAccessState::Preserved);
    assert_eq!(fs::metadata(&native).expect("metadata").mode() & 0o777, 0o600);
    stage.cleanup().expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_depth_zero_accepts_empty_tree() {
    let scratch = tempfile::tempdir().expect("scratch");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0, 0);
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new().with_max_depth(0))
        .expect("depth-zero empty tree");
    assert_eq!(
        0,
        fs::metadata(scratch.path().join(stage.relative_name()))
            .expect("root metadata")
            .mode()
            & 0o777
    );
    let native = scratch.path().join(stage.relative_name());
    drop(stage.retain_in_place());
    fs::remove_dir(native).expect("remove empty zero-mode stage from parent");
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_depth_one_accepts_direct_child() {
    let scratch = tempfile::tempdir().expect("scratch");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 64)
        .expect("payload");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new().with_max_depth(1))
        .expect("one-level tree fits depth one");
    assert_eq!(
        0o400,
        fs::metadata(scratch.path().join(stage.relative_name()).join("payload"))
            .expect("payload metadata")
            .mode()
            & 0o777
    );
    stage.cleanup().expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_depth_one_rejects_nested_leaf_before_permission_changes() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = tempfile::tempdir().expect("scratch");
    let parent = parent(&scratch);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let _nested = stage
        .directory()
        .create_directory_with_options(Path::new("nested"), &LocalCreateDirectoryOptions::new())
        .expect("nested directory");
    stage
        .write_file_new(Path::new("nested/payload"), &mut &b"payload"[..], 64)
        .expect("nested payload");
    let native = scratch.path().join(stage.relative_name());
    fs::set_permissions(native.join("nested"), fs::Permissions::from_mode(0o700)).expect("nested mode");
    fs::set_permissions(native.join("nested/payload"), fs::Permissions::from_mode(0o600)).expect("payload mode");
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new().with_max_depth(1))
        .expect_err("nested leaf exceeds depth one");
    assert_eq!(LocalFileErrorKind::ResourceLimit, error.cause().kind());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(
        0o700,
        fs::metadata(native.join("nested")).expect("nested metadata").mode() & 0o777
    );
    assert_eq!(
        0o600,
        fs::metadata(native.join("nested/payload"))
            .expect("payload metadata")
            .mode()
            & 0o777
    );
    stage.cleanup().expect("cleanup");
}

#[cfg(target_os = "linux")]
#[test]
fn test_owner_policy_handle_budget_rejects_before_any_mutation() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let original = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_owner_access_policy(original))
        .expect("stage");
    for index in 0..257 {
        stage
            .write_file_new(
                &Path::new("payload").with_file_name(format!("payload-{index}")),
                &mut &b"payload"[..],
                32,
            )
            .expect("entry creation");
    }
    let error = stage
        .apply_owner_access_policy_with_options(&policy, &LocalListOptions::new())
        .expect_err("more entries than the retained-handle budget must fail in preflight");
    assert_eq!(LocalFileErrorKind::ResourceLimit, error.cause().kind());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    assert_eq!(Some(&original), stage.owner_access_policy());
    assert!(
        fs::read_dir(scratch.path().join(stage.relative_name()))
            .expect("stage entries")
            .all(|entry| { entry.expect("entry").metadata().expect("metadata").mode() & 0o777 == 0o600 })
    );
    stage.cleanup().expect("cleanup unchanged tree");
}

#[cfg(target_os = "linux")]
#[test]
fn test_publish_success_reports_applied_owner_policy() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o400);
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)
        .expect("payload");
    let outcome = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new().with_owner_access_policy(policy),
        )
        .expect("publish with exact owner policy");
    assert_eq!(LocalTreePublication::Published, outcome.publication());
    assert_eq!(LocalTreeAccessState::OwnerPolicyApplied, outcome.access_state());
    assert_eq!(Some(&policy), outcome.owner_access_policy());
    assert_eq!(
        0o400,
        fs::metadata(scratch.path().join("published/payload"))
            .expect("published payload")
            .mode()
            & 0o777
    );
}

#[cfg(target_os = "linux")]
#[test]
fn test_publish_owner_policy_conflict_is_rejected_before_mutation() {
    use std::ffi::OsStr;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(&scratch);
    let policy = LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600);
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let error = stage
        .publish_new(
            &parent,
            OsStr::new("published"),
            &LocalTreePublishOptions::new()
                .with_owner_access_policy(policy)
                .with_access(LocalTreeFinalAccess::CurrentUserOnly),
        )
        .expect_err("conflicting access configuration must be rejected");
    assert_eq!(LocalFileErrorKind::InvalidOptions, error.cause().kind());
    assert_eq!(LocalTreeMutationState::NotStarted, error.mutation_state());
    assert_eq!(LocalTreeAccessState::Preserved, error.access_state());
    let stage = error.into_stage().expect("stage retained");
    stage.cleanup().expect("untouched stage remains cleanable");
    assert!(
        parent
            .entry_metadata(Path::new("published"))
            .expect("target query")
            .is_none()
    );
}
