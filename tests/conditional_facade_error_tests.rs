// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#![cfg(feature = "digest")]

use std::path::Path;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalDirectoryHandle;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::error::LocalFileOperation;
use qubit_local_files::options::LocalDirectoryOpenOptions;
use qubit_local_files::options::LocalWriteMode;
use qubit_local_files::options::LocalWriteOptions;
use qubit_local_files::options::LocalWritePrecondition;
#[cfg(windows)]
use qubit_local_files::policy::LocalDurabilityRequirement;
use qubit_local_files::policy::LocalSymlinkPolicy;
use sha2::Digest;
use sha2::Sha256;
use sha2::digest::Output;

#[cfg(unix)]
fn overlong_component() -> String {
    "x".repeat(256)
}

#[cfg(unix)]
fn assert_native_name_too_long(error: &std::io::Error) {
    #[cfg(target_os = "linux")]
    assert_eq!(Some(36), error.raw_os_error(), "{error:?}");
    #[cfg(target_os = "macos")]
    assert_eq!(Some(63), error.raw_os_error(), "{error:?}");
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    assert_eq!(std::io::ErrorKind::InvalidFilename, error.kind(), "{error:?}");
}

fn compare_facades(
    filesystem: &LocalFileSystem,
    directory: &LocalDirectoryHandle,
    relative: &Path,
    precondition: LocalWritePrecondition<Output<Sha256>>,
    options: &LocalWriteOptions,
    expected: LocalFileErrorKind,
) {
    let filesystem_result = filesystem.open_conditional_writer::<Sha256>(relative, precondition.clone(), options);
    let directory_result = directory.open_conditional_writer::<Sha256>(relative, precondition, options);
    let filesystem_error = filesystem_result.expect_err("filesystem facade should reject statically");
    let directory_error = directory_result.expect_err("directory facade should reject statically");

    assert_eq!(filesystem_error.kind(), expected);
    assert_eq!(directory_error.kind(), expected);
    assert_eq!(filesystem_error.operation(), LocalFileOperation::OpenWriter);
    assert_eq!(directory_error.operation(), LocalFileOperation::OpenWriter);
    assert_eq!(filesystem_error.reason(), directory_error.reason());
}

#[test]
fn test_conditional_facades_share_static_errors_without_creating_resources() {
    let fixture = tempfile::tempdir().expect("fixture");
    let mut filesystem = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");
    filesystem
        .set_symlink_policy(LocalSymlinkPolicy::Reject)
        .expect("set filesystem symlink policy");
    let directory = filesystem
        .open_directory_with_options(
            Path::new("."),
            &LocalDirectoryOpenOptions::new().with_symlink_policy(LocalSymlinkPolicy::Reject),
        )
        .expect("directory handle for same Rooted authority");
    let entries_before = std::fs::read_dir(fixture.path())
        .expect("list fixture")
        .map(|entry| entry.expect("read entry").file_name())
        .collect::<Vec<_>>();
    let missing_parent = Path::new("missing-parent/target");

    compare_facades(
        &filesystem,
        &directory,
        missing_parent,
        LocalWritePrecondition::Absent,
        &LocalWriteOptions::new(LocalWriteMode::Append),
        LocalFileErrorKind::InvalidOptions,
    );
    compare_facades(
        &filesystem,
        &directory,
        missing_parent,
        LocalWritePrecondition::Content(Sha256::digest(b"expected")),
        &LocalWriteOptions::new(LocalWriteMode::CreateNew),
        LocalFileErrorKind::InvalidOptions,
    );

    #[cfg(windows)]
    compare_facades(
        &filesystem,
        &directory,
        missing_parent,
        LocalWritePrecondition::Content(Sha256::digest(b"expected")),
        &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
        LocalFileErrorKind::Unsupported,
    );

    #[cfg(windows)]
    compare_facades(
        &filesystem,
        &directory,
        missing_parent,
        LocalWritePrecondition::Absent,
        &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace).with_durability(LocalDurabilityRequirement::Required),
        LocalFileErrorKind::RequirementNotMet,
    );

    let entries_after = std::fs::read_dir(fixture.path())
        .expect("list fixture")
        .map(|entry| entry.expect("read entry").file_name())
        .collect::<Vec<_>>();
    assert_eq!(
        entries_after, entries_before,
        "static errors must not stage or create parents"
    );
    assert!(!fixture.path().join("missing-parent").exists());
}

#[cfg(unix)]
#[test]
fn test_host_conditional_open_error_preserves_native_name_limit_and_parent_effect() {
    let fixture = tempfile::tempdir().expect("fixture");
    let root = std::fs::canonicalize(fixture.path()).expect("canonicalize fixture");
    let outer = root.join("missing-outer");
    let long_inner = overlong_component();
    let target = outer.join(&long_inner).join("target");
    let mut filesystem = LocalFileSystem::host().expect("Host filesystem");
    filesystem
        .set_symlink_policy(LocalSymlinkPolicy::Reject)
        .expect("set Host symlink policy");
    let options = LocalWriteOptions::new(LocalWriteMode::CreateNew).with_create_parent();

    let error = filesystem
        .open_conditional_writer::<Sha256>(&target, LocalWritePrecondition::Absent, &options)
        .expect_err("the overlong parent component must fail during open");

    assert!(outer.is_dir(), "the outer parent must have been created");
    assert!(!target.exists(), "the target must remain unpublished");
    assert_eq!(LocalFileErrorKind::Io, error.kind());
    assert_eq!(
        Some(qubit_local_files::error::LocalFileEffectState::PartiallyApplied),
        error.effect_state()
    );
    assert_eq!(Some(target.as_path()), error.path());
    assert_native_name_too_long(error.io_error().expect("native source"));

    let existing_outer = root.join("existing-outer");
    std::fs::create_dir(&existing_outer).expect("create existing outer");
    let existing_target = existing_outer.join(&long_inner).join("target");
    let error = filesystem
        .open_conditional_writer::<Sha256>(&existing_target, LocalWritePrecondition::Absent, &options)
        .expect_err("the overlong parent component must fail during open");

    assert!(existing_outer.is_dir(), "the existing parent must remain");
    assert!(
        !existing_outer.join(&long_inner).exists(),
        "no new parent may be created"
    );
    assert!(!existing_target.exists(), "the target must remain unpublished");
    assert_eq!(LocalFileErrorKind::Io, error.kind());
    assert_eq!(None, error.effect_state());
    assert_eq!(Some(existing_target.as_path()), error.path());
    assert_native_name_too_long(error.io_error().expect("native source"));
}
