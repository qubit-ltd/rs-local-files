// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::path::Path;

use tempfile::tempdir;

use crate::LocalAtomicWriteOptions;
use crate::LocalDurabilityRequirement;
use crate::LocalRelativePath;
use crate::local::LocalRootAtomicWriter;

#[test]
fn test_rooted_atomic_writer_output_range_preserves_sentinels() {
    let directory = tempdir().expect("temporary directory should be created");
    let root = std::fs::File::open(directory.path()).expect("root directory should open");
    let path = LocalRelativePath::new(Path::new("target")).expect("relative path should be valid");
    let options = LocalAtomicWriteOptions::new().with_durability(LocalDurabilityRequirement::NotRequired);
    let mut writer =
        LocalRootAtomicWriter::new(&root, directory.path(), &path, options).expect("rooted atomic writer should open");
    // SAFETY: 2..5 is a valid input range.
    assert_eq!(
        3,
        unsafe { qubit_io::Output::write_unchecked(&mut writer, b"!!xyz!!", 2, 3) }.unwrap()
    );
    // SAFETY: 7..7 is a valid empty input range.
    assert_eq!(
        0,
        unsafe { qubit_io::Output::write_unchecked(&mut writer, b"1234567", 7, 0) }.unwrap()
    );
    writer.commit_with_durability().expect("rooted writer should commit");
    assert_eq!(
        b"xyz",
        std::fs::read(directory.path().join("target")).unwrap().as_slice()
    );
}

/// Verifies rooted copy permissions are applied and staging paths remain
/// available for diagnostics.
#[cfg(unix)]
#[test]
fn test_rooted_atomic_writer_applies_copy_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempdir().expect("temporary directory should be created");
    let root = std::fs::File::open(directory.path()).expect("root directory should open");
    let path = LocalRelativePath::new(Path::new("target")).expect("relative path should be valid");
    let options = LocalAtomicWriteOptions::new().with_durability(LocalDurabilityRequirement::NotRequired);
    let mut writer =
        LocalRootAtomicWriter::new(&root, directory.path(), &path, options).expect("rooted atomic writer should open");
    let staging = writer.staging_path().to_path_buf();

    assert_ne!(Path::new("target"), staging.as_path());
    writer.set_copy_permissions(crate::rooted::Permissions::from_unix_mode(0o600));
    // SAFETY: the requested byte range is within the payload slice.
    unsafe { qubit_io::Output::write_unchecked(&mut writer, b"payload", 0, 7) }.expect("staging write should succeed");
    writer.commit_with_durability().expect("rooted writer should commit");

    assert_eq!(
        0o600,
        std::fs::metadata(directory.path().join("target"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    );
}

/// Verifies rooted destination-inspection failures report created parents.
#[cfg(unix)]
#[test]
fn test_rooted_atomic_writer_inspection_failure_reports_created_parent() {
    let directory = tempdir().expect("temporary directory should be created");
    let root = std::fs::File::open(directory.path()).expect("root directory should open");
    let component = "x".repeat(256);
    let path = LocalRelativePath::new(Path::new("created").join(component).as_path())
        .expect("overlong native component is still a valid relative path");
    let options = LocalAtomicWriteOptions::new()
        .with_create_parent()
        .with_durability(LocalDurabilityRequirement::NotRequired);

    let error = LocalRootAtomicWriter::new(&root, directory.path(), &path, options)
        .expect_err("native destination inspection should reject an overlong component");

    assert!(
        directory.path().join("created").is_dir(),
        "the parent should have been created"
    );
    assert!(
        error.created_parent(),
        "the error should report this attempt's parent creation"
    );
}

/// Verifies a concurrent create-new destination remains intact when the
/// consuming rooted commit fails and cleans its staging entry.
#[cfg(unix)]
#[test]
fn test_rooted_atomic_writer_create_new_race_cleans_staging() {
    let directory = tempdir().expect("temporary directory should be created");
    let root = std::fs::File::open(directory.path()).expect("root directory should open");
    let path = LocalRelativePath::new(Path::new("target")).expect("relative path should be valid");
    let options = LocalAtomicWriteOptions::new()
        .with_create_new()
        .with_durability(LocalDurabilityRequirement::NotRequired);
    let mut writer =
        LocalRootAtomicWriter::new(&root, directory.path(), &path, options).expect("rooted atomic writer should open");
    // SAFETY: the requested byte range is within the payload slice.
    unsafe { qubit_io::Output::write_unchecked(&mut writer, b"staged", 0, 6) }.expect("staging write should succeed");
    std::fs::write(directory.path().join("target"), b"racing creator").expect("racing entry should be created");

    let error = writer
        .commit_with_durability()
        .expect_err("create-new commit should reject a concurrent destination");

    assert_eq!(
        b"racing creator",
        std::fs::read(directory.path().join("target")).unwrap().as_slice()
    );
    assert_eq!(Path::new("target"), error.path());
}
