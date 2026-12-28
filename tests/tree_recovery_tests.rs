// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::error::Error;
use std::ffi::OsStr;
use std::path::Path;

use qubit_local_files::LocalFileError;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::LocalTreePublishError;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::options::LocalDirectoryOpenOptions;
use qubit_local_files::options::LocalTempCleanupLimits;
use qubit_local_files::options::LocalTempDirectoryOptions;
use qubit_local_files::options::LocalTreePublishOptions;
use qubit_local_files::outcome::LocalTreePublication;

#[test]
fn test_recovery_error_publish_source_retains_same_cause_and_owners() {
    let fixture = tempfile::tempdir().expect("fixture should be created");
    let target = fixture.path().join("target");
    std::fs::create_dir(&target).expect("target should be created");
    std::fs::write(target.join("old"), b"original").expect("target contents should be written");

    let filesystem = LocalFileSystem::host().expect("Host filesystem should open");
    let parent = filesystem
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent directory should open");
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage should be created");
    let failure: LocalTreePublishError = stage
        .publish_new(&parent, OsStr::new("target"), &LocalTreePublishOptions::new())
        .expect_err("existing destination should prevent publication");

    assert_eq!(LocalTreePublication::NotPublished, failure.publication());
    assert_eq!(None, failure.owner_access_policy());
    assert!(
        failure.retained_resources().is_empty(),
        "the stage itself holds cleanup authority"
    );
    assert!(failure.to_string().contains(&failure.cause().to_string()));
    let source = Error::source(&failure)
        .and_then(|source| source.downcast_ref::<LocalFileError>())
        .expect("standard source should be the structured cause");
    assert!(std::ptr::eq(source, failure.cause()));
    let (_, stage, retained) = failure.into_parts();
    if let Some(stage) = stage {
        stage.cleanup().expect("recovered stage should be explicitly cleanable");
    }
    for resource in retained {
        resource
            .cleanup()
            .expect("retained resource should be explicitly cleanable");
    }
    assert_eq!(
        b"original",
        std::fs::read(target.join("old"))
            .expect("old target should remain readable")
            .as_slice()
    );
}

#[test]
fn test_cleanup_limit_returns_retryable_owner_and_redacts_its_paths() {
    let fixture = tempfile::tempdir().expect("fixture");
    let parent = LocalFileSystem::host()
        .expect("host filesystem")
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent authority");
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new().with_prefix("private-account-name"))
        .expect("stage");
    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
        .expect("stage file");
    let native = fixture.path().join(stage.relative_name());
    let identity = stage.identity().expect("stage identity").clone();
    stage.set_cleanup_limits(LocalTempCleanupLimits::new().with_max_entries(0));
    let error = stage.cleanup().expect_err("exhausted budget must preserve the tree");
    assert_eq!(LocalFileErrorKind::ResourceLimit, error.cause().kind());
    assert_eq!(None, error.owner_access_policy(), "retry keeps the original policy");
    assert!(error.to_string().contains(&error.cause().to_string()));
    assert_eq!(1, error.retained_resources().len());
    let mut owners = error.into_retained_resources();
    let mut owner = owners.pop().expect("cleanup owner");
    assert_eq!(Some(&identity), owner.identity());
    assert!(!format!("{owner:?}").contains("private-account-name"));
    assert_eq!(
        b"payload",
        std::fs::read(native.join("payload"))
            .expect("retained payload")
            .as_slice()
    );
    owner.set_cleanup_limits(LocalTempCleanupLimits::new());
    owner.cleanup().expect("retry using the same cleanup authority");
    assert!(!native.exists());
}

#[test]
fn test_extracting_only_publish_recovery_resources_cleans_up_the_unclaimed_stage() {
    let fixture = tempfile::tempdir().expect("fixture");
    let parent = LocalFileSystem::host()
        .expect("host filesystem")
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent authority");
    let target = fixture.path().join("existing");
    std::fs::create_dir(&target).expect("existing destination");
    std::fs::write(target.join("payload"), b"existing").expect("existing payload");
    let stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let stage_path = fixture.path().join(stage.relative_name());
    let error = stage
        .publish_new(&parent, OsStr::new("existing"), &LocalTreePublishOptions::new())
        .expect_err("publish-new must retain the occupied destination");
    assert_eq!(LocalTreePublication::NotPublished, error.publication());
    assert!(stage_path.is_dir(), "publication failure still owns the stage");

    assert!(error.into_retained_resources().is_empty());
    assert!(!stage_path.exists(), "consuming the error drops the unclaimed stage");
    assert_eq!(
        b"existing",
        std::fs::read(target.join("payload"))
            .expect("original destination")
            .as_slice()
    );
}
