// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#![cfg(not(windows))]

use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;

use qubit_io::Output;
use qubit_io::Streams;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::error::LocalPersistErrorParts;
use qubit_local_files::error::LocalResourceKind;
use qubit_local_files::options::LocalCopyConflictPolicy;
use qubit_local_files::options::LocalCopyOptions;
use qubit_local_files::options::LocalCopyTypeConflictPolicy;
use qubit_local_files::options::LocalCreateDirectoryOptions;
use qubit_local_files::options::LocalDeleteOptions;
use qubit_local_files::options::LocalDirectoryReopenPolicy;
use qubit_local_files::options::LocalListOptions;
#[cfg(feature = "test-support")]
use qubit_local_files::options::LocalMetadataPreservePolicy;
use qubit_local_files::options::LocalReadOptions;
use qubit_local_files::options::LocalRenameOptions;
use qubit_local_files::options::LocalTempDirectoryOptions;
use qubit_local_files::options::LocalTempFileOptions;
use qubit_local_files::options::LocalWriteMode;
use qubit_local_files::options::LocalWriteOptions;
#[cfg(feature = "test-support")]
use qubit_local_files::outcome::LocalCopyFailureState;
use qubit_local_files::outcome::LocalFileKind;
use qubit_local_files::outcome::LocalPersistFailureState;
use qubit_local_files::outcome::LocalPersistStage;
use qubit_local_files::outcome::LocalRenameFailureState;
use qubit_local_files::outcome::LocalWriteFailureState;
use qubit_local_files::outcome::LocalWriterState;
#[cfg(feature = "test-support")]
use qubit_local_files::policy::LocalDurabilityRequirement;
#[cfg(feature = "test-support")]
use qubit_local_files::test_support::install_test_fault;
#[cfg(target_os = "linux")]
use tempfile::NamedTempFile;
use tempfile::tempdir;

/// Maps a rooted virtual absolute path to its physical test-fixture path.
fn physical_rooted_path(root: &Path, virtual_path: &Path) -> PathBuf {
    let relative = virtual_path
        .strip_prefix(Path::new("/"))
        .expect("rooted public paths should be virtual absolute paths");
    root.join(relative)
}

/// Verifies rooted recursive copy preserves nested type-conflict destinations
/// when the caller selects `Skip`.
#[test]
fn test_copy_tree_skips_nested_type_conflicts() {
    let directory = tempdir().expect("temporary root should be created");
    fs::create_dir_all(directory.path().join("source/directory-to-file"))
        .expect("source directories should be created");
    fs::write(directory.path().join("source/file-to-directory"), b"source-file")
        .expect("source file should be written");
    fs::write(directory.path().join("source/directory-to-file/hidden"), b"hidden")
        .expect("source subtree should be written");
    fs::create_dir_all(directory.path().join("target/file-to-directory"))
        .expect("target directories should be created");
    fs::write(directory.path().join("target/file-to-directory/kept"), b"kept").expect("target child should be written");
    fs::write(directory.path().join("target/directory-to-file"), b"target-file")
        .expect("target file should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let outcome = rooted
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_tree_source()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_type_conflict(LocalCopyTypeConflictPolicy::Skip),
        )
        .expect("nested type conflicts should be skipped");

    assert_eq!(2, outcome.stats().skipped());
    assert_eq!(0, outcome.stats().files());
    assert_eq!(
        b"kept",
        fs::read(directory.path().join("target/file-to-directory/kept"))
            .expect("target directory should remain")
            .as_slice(),
    );
    assert_eq!(
        b"target-file",
        fs::read(directory.path().join("target/directory-to-file"))
            .expect("target file should remain")
            .as_slice(),
    );
}

/// Verifies default rooted copy and rename avoid durability synchronization.
#[cfg(target_os = "linux")]
#[test]
fn test_rooted_local_file_system_default_copy_and_rename_skip_sync() {
    const CHILD_ENV: &str = "QUBIT_LOCAL_FILES_DEFAULT_ROOTED_SYNC_CHILD";
    const PROBE_ENV: &str = "QUBIT_LOCAL_FILES_DEFAULT_ROOTED_SYNC_PROBE";
    if std::env::var_os(PROBE_ENV).is_some() {
        return;
    }
    if std::env::var_os(CHILD_ENV).is_some() {
        if std::env::var_os("QUBIT_LOCAL_FILES_DEFAULT_ROOTED_SYNC_FAIL_CHILD").is_some() {
            panic!("injected rooted trace child failure");
        }
        let directory = tempdir().expect("temporary root should be created");
        fs::write(directory.path().join("copy-source"), b"copy").expect("copy source should be written");
        let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");
        let _ = rooted
            .copy_with_options(
                Path::new("copy-source"),
                Path::new("copy-target"),
                &LocalCopyOptions::new(),
            )
            .expect("default rooted copy should succeed");

        fs::write(directory.path().join("rename-source"), b"rename").expect("rename source should be written");
        let _ = rooted
            .rename_with_options(
                Path::new("rename-source"),
                Path::new("rename-target"),
                &LocalRenameOptions::new(),
            )
            .expect("default rooted rename should succeed");
        return;
    }

    let probe_trace = NamedTempFile::new().expect("probe trace file should be created");
    let probe = std::process::Command::new("strace")
        .args(["-f", "-e", "trace=none", "-o"])
        .arg(probe_trace.path())
        .arg(std::env::current_exe().expect("test executable should resolve"))
        .args([
            "--exact",
            "test_rooted_local_file_system_default_copy_and_rename_skip_sync",
            "--nocapture",
        ])
        .env(PROBE_ENV, "1")
        .env("LSAN_OPTIONS", "detect_leaks=0")
        .output();
    let probe = match probe {
        Ok(output) if output.status.success() => output,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            eprintln!("skipping default rooted sync trace: strace executable is unavailable");
            return;
        }
        Ok(output)
            if {
                let stderr = String::from_utf8_lossy(&output.stderr);
                stderr.contains("Operation not permitted")
                    || stderr.contains("Permission denied")
                    || stderr.contains("ptrace")
            } =>
        {
            eprintln!(
                "skipping default rooted sync trace: ptrace probe denied: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        Ok(output) => panic!(
            "strace capability probe failed (status {}): stdout: {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
        Err(error) => panic!("strace capability probe could not run: {error}"),
    };
    assert!(probe.status.success());

    let failure_probe = std::process::Command::new("strace")
        .args(["-f", "-e", "trace=none", "-o"])
        .arg(probe_trace.path())
        .arg(std::env::current_exe().expect("test executable should resolve"))
        .args([
            "--exact",
            "test_rooted_local_file_system_default_copy_and_rename_skip_sync",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("QUBIT_LOCAL_FILES_DEFAULT_ROOTED_SYNC_FAIL_CHILD", "1")
        .env("LSAN_OPTIONS", "detect_leaks=0")
        .output()
        .expect("strace should execute intentional-failure child");
    assert!(
        !failure_probe.status.success(),
        "intentional rooted child failure must fail the traced test: stdout: {}; stderr: {}",
        String::from_utf8_lossy(&failure_probe.stdout),
        String::from_utf8_lossy(&failure_probe.stderr),
    );

    let trace = NamedTempFile::new().expect("trace file should be created");
    let output = std::process::Command::new("strace")
        .args(["-f", "-e", "trace=fsync", "-o"])
        .arg(trace.path())
        .arg(std::env::current_exe().expect("test executable should resolve"))
        .args([
            "--exact",
            "test_rooted_local_file_system_default_copy_and_rename_skip_sync",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("LSAN_OPTIONS", "detect_leaks=0")
        .output()
        .expect("strace should launch the traced child");
    assert!(
        output.status.success(),
        "traced rooted filesystem child failed (status {}): stdout: {}; stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let trace = fs::read_to_string(trace.path()).expect("trace should be readable");
    assert!(
        !trace.contains("fsync("),
        "default durability must not synchronize: {trace}"
    );
}

/// Verifies rooted copy can create missing destination parents on request.
#[test]
fn test_rooted_local_file_system_copy_creates_missing_parent() {
    let directory = tempdir().expect("temporary root should be created");
    fs::write(directory.path().join("source"), b"payload").expect("source fixture should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let _ = rooted
        .copy_with_options(
            Path::new("source"),
            Path::new("nested/target"),
            &LocalCopyOptions::new().with_create_parent(),
        )
        .expect("rooted copy should create the missing parent");

    assert_eq!(
        b"payload",
        fs::read(directory.path().join("nested/target"))
            .expect("copied target should read")
            .as_slice()
    );
}

/// Verifies rooted copy refuses to replace its own source file.
#[test]
fn test_rooted_copy_rejects_same_source_and_destination_file() {
    let directory = tempdir().expect("temporary root should be created");
    fs::write(directory.path().join("same"), b"keep original").expect("source file should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let failure = rooted
        .copy_with_options(Path::new("same"), Path::new("same"), &LocalCopyOptions::new())
        .expect_err("copying a file onto itself must fail");

    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(
        qubit_local_files::outcome::LocalCopyFailureState::Unchanged,
        failure.state()
    );
    assert_eq!(Some(Path::new("/same/")), failure.error().path());
    assert_eq!(Some(Path::new("/same/")), failure.error().target());
    assert_eq!(
        b"keep original",
        fs::read(directory.path().join("same"))
            .expect("source file should remain readable")
            .as_slice(),
    );
}

/// Verifies rooted copy rejects a hard-link alias without changing its data.
#[cfg(unix)]
#[test]
fn test_rooted_copy_rejects_hard_link_alias_as_invalid_path() {
    let directory = tempdir().expect("temporary root should be created");
    fs::write(directory.path().join("source"), b"original").expect("source should be written");
    fs::hard_link(directory.path().join("source"), directory.path().join("alias"))
        .expect("hard-link alias should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let failure = rooted
        .copy_with_options(
            Path::new("source"),
            Path::new("alias"),
            &LocalCopyOptions::new().with_conflict(LocalCopyConflictPolicy::Overwrite),
        )
        .expect_err("copying onto a hard-link alias must fail");

    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(
        qubit_local_files::outcome::LocalCopyFailureState::Unchanged,
        failure.state()
    );
    assert_eq!(Some(Path::new("/source/")), failure.error().path());
    assert_eq!(Some(Path::new("/alias/")), failure.error().target());
    assert_eq!(
        b"original",
        fs::read(directory.path().join("source"))
            .expect("source should remain readable")
            .as_slice()
    );
    assert_eq!(
        b"original",
        fs::read(directory.path().join("alias"))
            .expect("alias should remain readable")
            .as_slice()
    );
}

/// Verifies rooted recursive creation reports a regular file component.
#[test]
fn test_rooted_recursive_create_reports_file_component_conflict() {
    let root = tempdir().expect("temporary root should be created");
    fs::write(root.path().join("blocker"), b"file").expect("blocking file should be written");
    let rooted = LocalFileSystem::rooted(root.path()).expect("root authority should open");
    let target = Path::new("/blocker/child");

    let error = rooted
        .create_directory_with_options(target, &LocalCreateDirectoryOptions::new().with_recursive())
        .expect_err("a regular file cannot be a rooted directory component");

    assert_eq!(LocalFileErrorKind::InvalidPath, error.kind());
    assert_eq!(Some(target), error.path());
    assert_eq!(ErrorKind::InvalidInput, error.io_error_kind());
    assert!(root.path().join("blocker").is_file());
    assert!(!root.path().join("blocker/child").exists());
}

/// Verifies cleanup follows the root descriptor after its diagnostic path
/// moves.
#[test]
fn test_rooted_temp_file_cleanup_uses_retained_root_authority_after_root_rename() {
    let root_parent = tempdir().expect("root parent should exist");
    let original = root_parent.path().join("original-root");
    let renamed = root_parent.path().join("renamed-root");
    fs::create_dir(&original).expect("root should be created");
    let root = LocalFileSystem::rooted(&original).expect("root authority should open");

    let mut temp = root
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temp file should be created");
    fs::rename(&original, &renamed).expect("diagnostic root path should be renamed");
    temp.cleanup().expect("cleanup must use retained root authority");

    assert!(!physical_rooted_path(&renamed, temp.path()).exists());
}

/// Verifies cleanup never follows a replacement at the diagnostic root path.
#[test]
fn test_rooted_temp_file_cleanup_ignores_replacement_diagnostic_root() {
    let root_parent = tempdir().expect("root parent should exist");
    let original = root_parent.path().join("original-root");
    let renamed = root_parent.path().join("renamed-root");
    fs::create_dir(&original).expect("root should be created");
    let root = LocalFileSystem::rooted(&original).expect("root authority should open");
    let mut temp = root
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temp file should be created");
    let virtual_path = temp.path().to_path_buf();
    let relative_path = virtual_path
        .strip_prefix(Path::new("/"))
        .expect("rooted temp path should be virtual absolute")
        .to_path_buf();

    fs::rename(&original, &renamed).expect("diagnostic root path should be renamed");
    fs::create_dir(&original).expect("replacement root should be created");
    fs::create_dir_all(
        original
            .join(&relative_path)
            .parent()
            .expect("replacement parent should exist"),
    )
    .expect("replacement parent should be created");
    fs::write(original.join(&relative_path), b"replacement").expect("replacement entry should be created");

    temp.cleanup().expect("cleanup must use retained root authority");

    assert!(!renamed.join(&relative_path).exists());
    assert!(original.join(relative_path).exists());
}

/// Verifies directory cleanup follows retained root authority after
/// replacement.
#[test]
fn test_rooted_temp_directory_cleanup_uses_retained_root_authority_after_replacement() {
    let root_parent = tempdir().expect("root parent should exist");
    let original = root_parent.path().join("original-root");
    let renamed = root_parent.path().join("renamed-root");
    fs::create_dir(&original).expect("root should be created");
    let root = LocalFileSystem::rooted(&original).expect("root authority should open");
    let mut temporary = root
        .create_temp_directory_with_options(&LocalTempDirectoryOptions::new())
        .expect("rooted temp directory should be created");
    let virtual_path = temporary.path().to_path_buf();
    let relative_path = virtual_path
        .strip_prefix(Path::new("/"))
        .expect("rooted temp path should be virtual absolute")
        .to_path_buf();

    fs::rename(&original, &renamed).expect("diagnostic root path should be renamed");
    fs::create_dir(&original).expect("replacement root should be created");
    fs::create_dir_all(
        original
            .join(&relative_path)
            .parent()
            .expect("replacement parent should exist"),
    )
    .expect("replacement parent should be created");
    fs::create_dir(original.join(&relative_path)).expect("replacement entry should be created");
    temporary
        .cleanup()
        .expect("directory cleanup must use retained root authority");

    assert!(!renamed.join(&relative_path).exists());
    assert!(original.join(relative_path).exists());
}

/// Verifies a rooted persist conflict retains a cleanup-capable temporary file.
#[test]
fn test_rooted_temp_file_persist_conflict_retains_cleanup_responsibility() {
    let root_parent = tempdir().expect("root parent should exist");
    let root = LocalFileSystem::rooted(root_parent.path()).expect("root authority should open");
    let temporary = root
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temp file should be created");
    let source = temporary.path().to_path_buf();
    let target = Path::new("existing-target");
    fs::write(root_parent.path().join(target), b"existing").expect("target should exist");

    let mut error = temporary
        .persist(Path::new("/").join(target))
        .expect_err("existing rooted target should reject persistence");

    assert_eq!(source, error.resource().path());
    error
        .resource_mut()
        .cleanup()
        .expect("retained resource should still clean up");
    assert!(!physical_rooted_path(root_parent.path(), &source).exists());
}

/// Verifies dropping an owned rooted file cleans only the opened-root entry.
#[test]
fn test_rooted_temp_file_drop_uses_retained_authority_after_root_replacement() {
    let root_parent = tempdir().expect("root parent should exist");
    let original = root_parent.path().join("original-root");
    let renamed = root_parent.path().join("renamed-root");
    fs::create_dir(&original).expect("root should be created");
    let root = LocalFileSystem::rooted(&original).expect("root authority should open");
    let relative_path = {
        let temporary = root
            .create_temp_file_with_options(&LocalTempFileOptions::new())
            .expect("rooted temp file should be created");
        let virtual_path = temporary.path().to_path_buf();
        let relative_path = virtual_path
            .strip_prefix(Path::new("/"))
            .expect("rooted temp path should be virtual absolute")
            .to_path_buf();
        fs::rename(&original, &renamed).expect("diagnostic root path should be renamed");
        fs::create_dir(&original).expect("replacement root should be created");
        fs::create_dir_all(
            original
                .join(&relative_path)
                .parent()
                .expect("replacement parent should exist"),
        )
        .expect("replacement parent should be created");
        fs::write(original.join(&relative_path), b"replacement").expect("replacement entry should be created");
        relative_path
    };

    assert!(!renamed.join(&relative_path).exists());
    assert!(original.join(relative_path).exists());
}

/// Verifies a successful rooted persist disarms drop cleanup for the target.
#[test]
fn test_rooted_temp_file_persisted_target_survives_drop() {
    let root_parent = tempdir().expect("root parent should exist");
    let root = LocalFileSystem::rooted(root_parent.path()).expect("root authority should open");
    let temporary = root
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temp file should be created");
    let target = Path::new("persisted-target");

    let outcome = temporary
        .persist(Path::new("/").join(target))
        .expect("rooted file should persist");
    assert_eq!(Path::new("/persisted-target"), outcome.path());
    assert!(root_parent.path().join(target).exists());
}

/// Verifies rooted persistence keeps using the opened root after diagnostic
/// rename.
#[test]
fn test_rooted_temp_file_persist_uses_retained_authority_after_root_rename() {
    let root_parent = tempdir().expect("root parent should exist");
    let original = root_parent.path().join("original-root");
    let renamed = root_parent.path().join("renamed-root");
    fs::create_dir(&original).expect("root should be created");
    let root = LocalFileSystem::rooted(&original).expect("root authority should open");
    let temporary = root
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temp file should be created");

    fs::rename(&original, &renamed).expect("diagnostic root path should be renamed");
    let outcome = temporary
        .persist(Path::new("/persisted-target"))
        .expect("persist must use retained root authority");
    assert_eq!(Path::new("/persisted-target"), outcome.path());
    assert!(renamed.join("persisted-target").exists());
}

/// Verifies a missing parent fails before publication and retains cleanup.
#[test]
fn test_rooted_temp_file_missing_parent_retains_cleanup() {
    let root_parent = tempdir().expect("root parent should exist");
    let root = LocalFileSystem::rooted(root_parent.path()).expect("root authority should open");
    let temporary = root
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temp file should be created");
    let source = temporary.path().to_path_buf();

    let error = temporary
        .persist(Path::new("/missing-parent/target"))
        .expect_err("missing rooted target parent should fail before publication");
    assert_eq!(LocalPersistStage::PrepareParent, error.stage());
    assert_eq!(LocalPersistFailureState::NotPublished, error.state());
    let LocalPersistErrorParts {
        error: _io,
        resource: mut retained,
        requested_target: _requested,
        resolved_target: _resolved,
        stage: _stage,
        ..
    } = error.into_parts();

    retained
        .cleanup()
        .expect("unpublished temporary file should remain cleanable");
    drop(retained);
    assert!(!physical_rooted_path(root_parent.path(), &source).exists());
}

/// Runs one test-support-only rooted-copy fault case in an isolated child
/// process.
#[cfg(feature = "test-support")]
fn run_in_test_fault_process<F>(_test_name: &str, fault: &str, action: F)
where
    F: FnOnce(),
{
    let _fault = install_test_fault(fault).expect("test fault controller should install");
    action();
}

/// Exercises a selected rooted regular-file copy fault through the public
/// facade and checks that it remains a structured, unpublished failure.
#[cfg(feature = "test-support")]
fn assert_rooted_file_copy_fault(test_name: &str, fault: &str, preserve: bool, expected_kind: LocalFileErrorKind) {
    run_in_test_fault_process(test_name, fault, || {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("source"), b"payload").expect("source should be written");
        let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");
        let options = if preserve {
            LocalCopyOptions::new().with_metadata_preservation(LocalMetadataPreservePolicy::Permissions)
        } else {
            LocalCopyOptions::new()
        };

        let error = rooted
            .copy_with_options(Path::new("source"), Path::new("target"), &options)
            .expect_err("the injected rooted copy boundary must fail");

        assert_eq!(expected_kind, error.error().kind());
    });
}

/// Verifies a rooted source-open failure is reported before copying begins.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_source_open_failure() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_source_open_failure",
        "rooted-copy-source-open",
        false,
        LocalFileErrorKind::PermissionDenied,
    );
}

/// Verifies a rooted handle-metadata failure remains structured.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_source_metadata_failure() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_source_metadata_failure",
        "rooted-copy-source-metadata-native",
        false,
        LocalFileErrorKind::Io,
    );
}

/// Verifies destination inspection failures are retained by rooted copy.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_destination_metadata_failure() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_destination_metadata_failure",
        "rooted-copy-destination-metadata",
        false,
        LocalFileErrorKind::PermissionDenied,
    );
}

/// Verifies a rooted staging-writer open failure is retained by copy.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_writer_open_failure() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_writer_open_failure",
        "rooted-copy-writer-open",
        false,
        LocalFileErrorKind::PermissionDenied,
    );
}

/// Verifies a rooted byte-copy failure is reported with copy context.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_contents_failure() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_contents_failure",
        "rooted-copy-file-contents-native",
        false,
        LocalFileErrorKind::Io,
    );
}

/// Verifies a rooted atomic-install failure is retained by copy.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_commit_failure() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_commit_failure",
        "rooted-copy-file-commit-native",
        false,
        LocalFileErrorKind::Io,
    );
}

/// Verifies metadata-preserving rooted copy exposes permission failures.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_permission_failure() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_permission_failure",
        "rooted-copy-set-permissions",
        true,
        LocalFileErrorKind::PermissionDenied,
    );
}

/// Verifies rooted copy reports statistic overflow without discarding context.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_statistics_overflow() {
    assert_rooted_file_copy_fault(
        "test_rooted_copy_reports_injected_statistics_overflow",
        "rooted-copy-statistics-overflow",
        false,
        LocalFileErrorKind::Io,
    );
}

/// Verifies rooted copy maps native authority faults from source traversal,
/// destination preparation, removal, and metadata preservation.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_reports_injected_native_authority_failures() {
    const TEST_NAME: &str = "test_rooted_copy_reports_injected_native_authority_failures";
    for fault in [
        "rooted-copy-destination-metadata-native",
        "rooted-copy-directory-read-native",
        "rooted-copy-directory-create-native",
        "rooted-copy-source-open-native",
        "rooted-copy-set-permissions-native",
        "rooted-copy-remove-file-native",
        "rooted-copy-remove-tree-native",
    ] {
        run_in_test_fault_process(TEST_NAME, fault, || {
            let directory = tempdir().expect("temporary directory should be created");
            let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");
            let (source, target, options) = match fault {
                "rooted-copy-directory-read-native" | "rooted-copy-directory-create-native" => {
                    fs::create_dir(directory.path().join("source")).expect("source directory should be created");
                    (
                        Path::new("source"),
                        Path::new("target"),
                        LocalCopyOptions::new().with_tree_source(),
                    )
                }
                "rooted-copy-set-permissions-native" => {
                    fs::write(directory.path().join("source"), b"payload").expect("source should be written");
                    (
                        Path::new("source"),
                        Path::new("target"),
                        LocalCopyOptions::new().with_metadata_preservation(LocalMetadataPreservePolicy::Permissions),
                    )
                }
                "rooted-copy-remove-file-native" => {
                    std::os::unix::fs::symlink("unrelated", directory.path().join("target"))
                        .expect("target symlink should be created");
                    fs::write(directory.path().join("source"), b"payload").expect("source should be written");
                    (
                        Path::new("source"),
                        Path::new("target"),
                        LocalCopyOptions::new().with_conflict(LocalCopyConflictPolicy::Overwrite),
                    )
                }
                "rooted-copy-remove-tree-native" => {
                    fs::create_dir(directory.path().join("target")).expect("target directory should be created");
                    fs::write(directory.path().join("source"), b"payload").expect("source should be written");
                    (
                        Path::new("source"),
                        Path::new("target"),
                        LocalCopyOptions::new()
                            .with_conflict(LocalCopyConflictPolicy::Overwrite)
                            .with_type_conflict(LocalCopyTypeConflictPolicy::Replace),
                    )
                }
                _ => {
                    fs::write(directory.path().join("source"), b"payload").expect("source should be written");
                    (Path::new("source"), Path::new("target"), LocalCopyOptions::new())
                }
            };

            let error = rooted
                .copy_with_options(source, target, &options)
                .expect_err("the injected rooted native boundary must fail");
            assert_eq!(LocalFileErrorKind::Io, error.error().kind());
        });
    }
}

/// Verifies rooted recursive failures retain exact published-child statistics.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_failure_reports_second_child_partial_publication() {
    const TEST_NAME: &str = "test_rooted_copy_failure_reports_second_child_partial_publication";
    run_in_test_fault_process(TEST_NAME, "rooted-copy-file-second", || {
        let directory = tempdir().expect("temporary directory should be created");
        let source = directory.path().join("source");
        fs::create_dir(&source).expect("source directory should be created");
        fs::write(source.join("first"), b"first").expect("first child should be written");
        fs::write(source.join("second"), b"second").expect("second child should be written");
        let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

        let failure = rooted
            .copy_with_options(
                Path::new("source"),
                Path::new("target"),
                &LocalCopyOptions::default().with_tree_source(),
            )
            .expect_err("second rooted child fault must fail");

        assert_eq!(LocalCopyFailureState::PartiallyPublished, failure.state());
        assert_eq!(1, failure.partial_stats().files());
    });
}

/// Verifies rooted parent synchronization failures retain completed copy stats.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_failure_retains_stats_after_parent_sync_fault() {
    const TEST_NAME: &str = "test_rooted_copy_failure_retains_stats_after_parent_sync_fault";
    run_in_test_fault_process(TEST_NAME, "rooted-copy-parent-sync", || {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("source"), b"payload").expect("source should be written");
        let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

        let failure = rooted
            .copy_with_options(
                Path::new("source"),
                Path::new("target"),
                &LocalCopyOptions::default().with_durability(LocalDurabilityRequirement::Required),
            )
            .expect_err("rooted parent sync fault must fail");

        assert_eq!(LocalCopyFailureState::Published, failure.state());
        assert_eq!(1, failure.partial_stats().files());
    });
}

/// Verifies rooted commit cleanup failures retain root-relative staging
/// details.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_copy_failure_retains_cleanup_staging_context() {
    const TEST_NAME: &str = "test_rooted_copy_failure_retains_cleanup_staging_context";
    run_in_test_fault_process(TEST_NAME, "rooted-copy-install-cleanup", || {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("source"), b"payload").expect("source should be written");
        fs::write(directory.path().join("target"), b"existing").expect("target should be written");
        let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

        let failure = rooted
            .copy_with_options(
                Path::new("source"),
                Path::new("target"),
                &LocalCopyOptions::default().with_conflict(LocalCopyConflictPolicy::Overwrite),
            )
            .expect_err("rooted install and cleanup faults must fail");

        assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
        assert!(failure.staging_path().is_some());
        assert!(failure.cleanup_error().is_some());
        assert!(
            failure
                .staging_path()
                .expect("staging path should be retained")
                .is_absolute()
        );
    });
}

/// Verifies a rooted parent durability fault retains the completed rename fact.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_rename_parent_durability_failure_reports_renamed() {
    const TEST_NAME: &str = "test_rooted_rename_parent_durability_failure_reports_renamed";
    run_in_test_fault_process(TEST_NAME, "rooted-rename-parent-sync", || {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("source"), b"payload").expect("source should be written");
        let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

        let failure = rooted
            .rename_with_options(
                Path::new("source"),
                Path::new("target"),
                &LocalRenameOptions::default().with_durability(LocalDurabilityRequirement::Required),
            )
            .expect_err("rooted parent durability fault must fail");

        assert_eq!(LocalRenameFailureState::Renamed, failure.state());
        assert!(!directory.path().join("source").exists());
        assert!(directory.path().join("target").exists());
    });
}

/// Verifies an I/O failure at the rooted native boundary remains conservative.
#[cfg(feature = "test-support")]
#[test]
fn test_rooted_rename_native_io_failure_reports_indeterminate() {
    const TEST_NAME: &str = "test_rooted_rename_native_io_failure_reports_indeterminate";
    run_in_test_fault_process(TEST_NAME, "rooted-rename-indeterminate", || {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("source"), b"payload").expect("source should be written");
        let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

        let failure = rooted
            .rename_with_options(Path::new("source"), Path::new("target"), &LocalRenameOptions::default())
            .expect_err("rooted native I/O fault must fail");

        assert_eq!(LocalRenameFailureState::Indeterminate, failure.state());
    });
}

/// Verifies a rooted native missing-source failure proves no rename occurred.
#[test]
fn test_rooted_rename_missing_source_reports_unchanged() {
    let directory = tempdir().expect("temporary directory should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let failure = rooted
        .rename_with_options(
            Path::new("missing-source"),
            Path::new("target"),
            &LocalRenameOptions::default(),
        )
        .expect_err("missing rooted source must fail");

    assert_eq!(LocalRenameFailureState::Unchanged, failure.state());
    assert!(!directory.path().join("target").exists());
}

/// Verifies rooted paths reject lexical escape components.
#[test]
fn test_rooted_local_file_system_rejects_lexical_escape() {
    let directory = tempdir().expect("temporary root should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let error = rooted
        .metadata(Path::new("../escape"))
        .expect_err("parent traversal must be rejected");

    assert_eq!(LocalFileErrorKind::InvalidPath, error.kind());
}

/// Verifies rooted recursive listing remains within descriptor authority.
#[test]
fn test_rooted_local_file_system_lists_descendants() {
    let directory = tempdir().expect("temporary root should be created");
    fs::create_dir(directory.path().join("nested")).expect("nested directory should be created");
    fs::write(directory.path().join("nested/child"), b"x").expect("child should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let entries = rooted
        .list_with_options(Path::new("nested"), &LocalListOptions::new().with_recursive())
        .expect("rooted walker should be created")
        .collect::<Result<Vec<_>, _>>()
        .expect("rooted traversal should succeed");

    assert_eq!(1, entries.len());
    assert_eq!(Path::new("child"), entries[0].relative_path());
}

/// Verifies rooted directory enumeration starts when iteration advances.
#[test]
fn test_rooted_local_file_system_walker_defers_root_enumeration() {
    let directory = tempdir().expect("temporary root should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");
    let mut walker = rooted
        .list_with_options(Path::new(""), &LocalListOptions::new())
        .expect("rooted walker should be created without enumerating");

    fs::write(directory.path().join("late-entry"), b"payload")
        .expect("entry should be created after walker construction");

    let entry = walker
        .next()
        .expect("late entry should be observed")
        .expect("late entry should be readable");
    assert_eq!(Path::new("late-entry"), entry.relative_path());
}

/// Verifies rooted recursive listing enforces the shared directory-handle
/// budget.
#[test]
fn test_rooted_local_file_system_walker_rejects_handle_budget_exhaustion() {
    let directory = tempdir().expect("temporary root should be created");
    fs::create_dir(directory.path().join("nested")).expect("nested directory should be created");
    fs::write(directory.path().join("nested/child"), b"payload").expect("nested child should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");
    let mut walker = rooted
        .list_with_options(
            Path::new(""),
            &LocalListOptions::new()
                .with_recursive()
                .with_max_open_directories(1)
                .with_reopen_policy(LocalDirectoryReopenPolicy::Fail),
        )
        .expect("rooted walker should open");

    let nested = walker
        .next()
        .expect("nested directory should be yielded")
        .expect("the deferred child reader is not opened while it is yielded");
    assert_eq!(Path::new("nested"), nested.relative_path());

    let error = walker
        .next()
        .expect("opening the deferred child reader should be attempted")
        .expect_err("opening nested directory must exceed the handle budget");

    assert_eq!(LocalFileErrorKind::ResourceLimit, error.kind());
    let source = error.resource_limit_error().expect("budget facts should be retained");
    assert_eq!(LocalResourceKind::OpenDirectory, source.resource());
    assert_eq!(1, source.limit());
    assert_eq!(0, source.remaining());
    assert_eq!(1, source.requested());
}

/// Verifies rooted recursive traversal reopens readers beyond its handle
/// budget while preserving authority-relative paths.
#[test]
fn test_rooted_local_file_system_walker_reopens_handle_frames() {
    let directory = tempdir().expect("temporary root should be created");
    let mut current = directory.path().to_path_buf();
    for index in 0..4 {
        current.push(format!("level-{index}"));
        fs::create_dir(&current).expect("nested directory should be created");
    }
    fs::write(current.join("payload"), b"payload").expect("nested payload should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let entries = rooted
        .list_with_options(
            Path::new(""),
            &LocalListOptions::new()
                .with_recursive()
                .with_max_open_directories(1)
                .with_reopen_policy(LocalDirectoryReopenPolicy::Reopen),
        )
        .expect("rooted walker should open")
        .collect::<Result<Vec<_>, _>>()
        .expect("rooted reopen traversal should succeed");

    assert!(
        entries
            .iter()
            .any(|entry| { entry.relative_path() == Path::new("level-0/level-1/level-2/level-3/payload") })
    );
}

/// Verifies rooted writer publication and unified copy remain
/// descriptor-relative.
#[test]
fn test_rooted_local_file_system_writes_and_copies_file() {
    let directory = tempdir().expect("temporary root should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");
    let mut writer = rooted
        .open_writer_with_options(Path::new("source"), &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("rooted writer should open");
    Output::write_fully(&mut writer, b"payload").expect("staging write should succeed");
    let _outcome = writer.commit().expect("rooted commit should succeed");

    let outcome = rooted
        .copy_with_options(Path::new("source"), Path::new("target"), &LocalCopyOptions::new())
        .expect("rooted copy should succeed");
    assert_eq!(1, outcome.stats().files());
    assert_eq!(
        b"payload",
        fs::read(directory.path().join("target"))
            .expect("copied target should exist")
            .as_slice(),
    );
}

/// Verifies rooted writer commits report the committed state and byte count.
#[test]
fn test_rooted_writer_commit_reports_state() {
    let directory = tempdir().expect("temporary root should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");
    let payload = b"payload";
    let mut writer = rooted
        .open_writer_with_options(Path::new("target"), &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("rooted writer should open");
    Output::write_fully(&mut writer, payload).expect("staging write should succeed");

    let outcome = writer.commit().expect("rooted writer should commit");
    assert_eq!(outcome.state(), LocalWriterState::Committed);
    assert_eq!(outcome.bytes_written(), payload.len() as u64);
}

/// Verifies that rooted overwrite publication follows a final symlink.
#[cfg(unix)]
#[test]
fn test_rooted_local_file_system_writer_follows_final_symlink() {
    let directory = tempdir().expect("temporary directory should be created");
    let referent = directory.path().join("referent");
    let target = directory.path().join("target");
    fs::write(&referent, b"original").expect("referent should be written");
    symlink("referent", &target).expect("target symlink should be created");
    let root = LocalFileSystem::rooted(directory.path()).expect("rooted filesystem should open");

    let options = LocalWriteOptions::new(LocalWriteMode::CreateOrReplace);
    let mut writer = root
        .open_writer_with_options(Path::new("target"), &options)
        .expect("rooted writer should accept the final symlink");
    Output::write_fully(&mut writer, b"replacement").expect("replacement should be staged");
    let outcome = writer.commit().expect("replacement should publish");

    assert_eq!(LocalWriterState::Committed, outcome.state());
    assert!(
        fs::symlink_metadata(&target)
            .expect("target metadata should exist")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        b"replacement".to_vec(),
        fs::read(&referent).expect("referent should be updated"),
    );
}

/// Verifies rooted create-new commit preserves a concurrently created entry.
#[test]
fn test_rooted_local_file_system_create_new_preserves_concurrent_target() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("target");
    let root = LocalFileSystem::rooted(directory.path()).expect("rooted filesystem should open");
    let mut writer = root
        .open_writer_with_options(Path::new("target"), &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("create-new staging should open for an absent target");
    Output::write_fully(&mut writer, b"staged").expect("staged bytes should be written");
    fs::write(&target, b"concurrent").expect("concurrent target should be created");

    let error = writer
        .commit()
        .expect_err("rooted create-new must not replace a concurrent target");

    assert_eq!(LocalWriteFailureState::NotPublished, error.state(),);
    assert_eq!(
        b"concurrent",
        fs::read(&target).expect("concurrent target should remain").as_slice(),
    );
}

/// Verifies rooted deletion distinguishes files and recursive directories.
#[test]
fn test_rooted_local_file_system_deletes_entries() {
    let directory = tempdir().expect("temporary root should be created");
    fs::create_dir(directory.path().join("tree")).expect("tree should be created");
    fs::write(directory.path().join("tree/child"), b"x").expect("child should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let outcome = rooted
        .delete_directory_with_options(Path::new("tree"), &LocalDeleteOptions::new().with_recursive())
        .expect("recursive rooted deletion should succeed");

    assert!(outcome.deleted());
    assert!(!directory.path().join("tree").exists());
}

/// Verifies the opened descriptor remains authoritative after diagnostic-path
/// rename.
#[test]
fn test_rooted_local_file_system_survives_root_path_rename() {
    let parent = tempdir().expect("temporary parent should be created");
    let original = parent.path().join("original");
    let renamed = parent.path().join("renamed");
    fs::create_dir(&original).expect("root fixture should be created");
    let rooted = LocalFileSystem::rooted(&original).expect("root authority should open");
    fs::rename(&original, &renamed).expect("diagnostic path should be renamed");

    let _outcome = rooted
        .create_directory_with_options(Path::new("nested"), &LocalCreateDirectoryOptions::new())
        .expect("descriptor-relative creation should still succeed");

    assert!(renamed.join("nested").is_dir());
    assert!(!original.exists());
}

/// Verifies rooted metadata and reader operations share descriptor-relative
/// authority.
#[test]
fn test_rooted_local_file_system_reads_regular_file() {
    let directory = tempdir().expect("temporary root should be created");
    fs::write(directory.path().join("payload"), b"content").expect("fixture should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let metadata = rooted.metadata(Path::new("payload")).expect("metadata should be read");
    assert_eq!(LocalFileKind::File, metadata.kind());

    let mut reader = rooted
        .open_reader_with_options(Path::new("payload"), &LocalReadOptions::new())
        .expect("reader should open");
    let mut content = Vec::new();
    Streams::copy_input_to_output(&mut reader, &mut content).expect("reader should read fixture");
    let content = String::from_utf8(content).expect("file contents should be UTF-8");
    assert_eq!("content", content);
}

/// Verifies rooted reader type conflicts retain the virtual operand path.
#[test]
fn test_rooted_reader_rejects_directory_with_virtual_path() {
    let root = tempdir().expect("temporary root should be created");
    fs::create_dir(root.path().join("directory")).expect("directory fixture should be created");
    let rooted = LocalFileSystem::rooted(root.path()).expect("root authority should open");
    let path = Path::new("/directory");

    let error = rooted
        .open_reader_with_options(path, &LocalReadOptions::new())
        .expect_err("a directory cannot be opened as a file reader");

    assert_eq!(LocalFileErrorKind::TypeConflict, error.kind());
    assert_eq!(Some(path), error.path());
    assert_eq!(ErrorKind::Other, error.io_error_kind());
    assert!(root.path().join("directory").is_dir());
}

/// Verifies rooted rename defaults to no-replace.
#[test]
fn test_rooted_local_file_system_rename_respects_overwrite() {
    let directory = tempdir().expect("temporary root should be created");
    fs::write(directory.path().join("source"), b"new").expect("source should be written");
    fs::write(directory.path().join("target"), b"old").expect("target should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let error = rooted
        .rename_with_options(Path::new("source"), Path::new("target"), &LocalRenameOptions::new())
        .expect_err("default rename must not replace");
    assert_eq!(LocalFileErrorKind::AlreadyExists, error.error().kind());

    let _outcome = rooted
        .rename_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalRenameOptions::new().with_overwrite(),
        )
        .expect("explicit overwrite should succeed");
    assert_eq!(
        b"new",
        fs::read(directory.path().join("target"))
            .expect("target should be replaced")
            .as_slice(),
    );
}
