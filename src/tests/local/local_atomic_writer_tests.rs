// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
use std::fs;
#[cfg(unix)]
use std::io::ErrorKind;
use std::io::IoSlice;

use qubit_io::Output;
use tempfile::tempdir;

use crate::LocalAtomicWriteOptions;
use crate::LocalDurabilityRequirement;
use crate::local::LocalAtomicWriter;

#[test]
fn test_output_range_preserves_sentinels() {
    let directory = tempdir().expect("temporary directory should be created");
    let destination = directory.path().join("target");
    let options = LocalAtomicWriteOptions::new().with_durability(LocalDurabilityRequirement::NotRequired);
    let mut writer = LocalAtomicWriter::new(&destination, options).expect("atomic writer should open");
    // SAFETY: 2..5 is a valid input range.
    assert_eq!(
        3,
        unsafe { Output::write_unchecked(&mut writer, b"!!xyz!!", 2, 3) }.unwrap()
    );
    // SAFETY: 7..7 is a valid empty input range.
    assert_eq!(
        0,
        unsafe { Output::write_unchecked(&mut writer, b"1234567", 7, 0) }.unwrap()
    );
    writer
        .commit_recoverable_with_durability()
        .expect("atomic writer should commit");
    assert_eq!(b"xyz", fs::read(destination).unwrap().as_slice());
}

/// Verifies vectored writes preserve buffer order in the staged file.
#[test]
fn test_atomic_writer_accepts_vectored_input() {
    let directory = tempdir().expect("temporary directory should be created");
    let destination = directory.path().join("target");
    let options = LocalAtomicWriteOptions::new().with_durability(LocalDurabilityRequirement::NotRequired);
    let mut writer = LocalAtomicWriter::new(&destination, options).expect("atomic writer should open");
    let buffers = [IoSlice::new(b"first"), IoSlice::new(b" second")];

    let expected = b"first second";
    let accepted = writer.write_vectored(&buffers).expect("vectored write should succeed");
    assert!(accepted > 0 && accepted <= expected.len());
    writer
        .write_fully(&expected[accepted..])
        .expect("remaining bytes should be written");
    writer
        .commit_recoverable_with_durability()
        .expect("atomic writer should commit");
    assert_eq!(
        b"first second",
        fs::read(destination)
            .expect("published file should be readable")
            .as_slice()
    );
}

/// Verifies destination inspection failures retain directories created for
/// this atomic-write attempt.
#[cfg(unix)]
#[test]
fn test_atomic_writer_inspection_failure_reports_created_parent() {
    let directory = tempdir().expect("temporary directory should be created");
    let parent = directory.path().join("created").join("parent");
    let destination = parent.join("x".repeat(256));
    let options = LocalAtomicWriteOptions::new()
        .with_create_parent()
        .with_durability(LocalDurabilityRequirement::NotRequired);

    let error = LocalAtomicWriter::new(&destination, options).expect_err("overlong destination should fail");

    assert!(parent.is_dir(), "the attempted parent directories should exist");
    assert!(
        error.created_parent(),
        "the error should report this attempt's parent creation"
    );
    assert_eq!(ErrorKind::InvalidFilename, error.kind());
}

/// Verifies temporary-file creation failures report parents created by this
/// atomic-write attempt.
#[cfg(feature = "test-support")]
#[test]
fn test_atomic_writer_temporary_creation_failure_reports_created_parent() {
    let directory = tempdir().expect("temporary directory should be created");
    let parent = directory.path().join("created").join("parent");
    let destination = parent.join("target");
    let options = LocalAtomicWriteOptions::new()
        .with_create_parent()
        .with_durability(LocalDurabilityRequirement::NotRequired);
    let _fault = crate::local::install_test_fault("temp-file-open").expect("temporary creation fault should install");

    let error = LocalAtomicWriter::new(&destination, options).expect_err("injected staging failure should fail");

    assert!(parent.is_dir(), "the attempted parent directories should exist");
    assert!(
        error.created_parent(),
        "the error should report this attempt's parent creation"
    );
}

/// Verifies the unified host writer retains the parent-creation fact after a
/// successful staged open.
#[cfg(all(feature = "async", feature = "test-support"))]
#[test]
fn test_host_staged_writer_reports_created_parent() {
    use crate::options::LocalWriteMode;
    use crate::options::LocalWriteOptions;

    let directory = tempdir().expect("temporary directory should be created");
    let destination = directory.path().join("created").join("parent").join("target");
    let filesystem = crate::LocalFileSystem::host().expect("host filesystem should open");
    let options = LocalWriteOptions::new(LocalWriteMode::CreateOrReplace).with_create_parent();

    let writer = filesystem
        .open_writer_with_options(&destination, &options)
        .expect("host staged writer should open");

    assert!(writer.created_parent(), "host writer should retain created parent fact");
}
