// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::collections::VecDeque;
use std::io;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalDirectoryHandle;
use qubit_local_files::directory::LocalStagedDirectory;
use qubit_local_files::error::LocalFileErrorKind;
#[cfg(all(feature = "test-support", unix))]
use qubit_local_files::error::LocalFileOperation;
use qubit_local_files::options::LocalDirectoryOpenOptions;
use qubit_local_files::options::LocalTempDirectoryOptions;
#[cfg(target_os = "linux")]
use qubit_local_files::policy::LocalOwnerAccessPolicy;
use qubit_local_files::policy::LocalPrivacyRequirement;
use tempfile::TempDir;

fn parent(path: &Path) -> LocalDirectoryHandle {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::metadata(path).expect("fixture parent metadata");
        let mut permissions = metadata.permissions();
        permissions.set_mode(permissions.mode() & !0o7000);
        std::fs::set_permissions(path, permissions).expect("fixture parent mode should be normalized");
    }
    LocalFileSystem::host()
        .expect("host filesystem")
        .open_directory_with_options(path, &LocalDirectoryOpenOptions::new())
        .expect("parent authority")
}

fn stage(parent: &LocalDirectoryHandle, options: &LocalTempDirectoryOptions) -> LocalStagedDirectory {
    parent.create_staged_directory(options).expect("staged directory")
}

fn native_stage(scratch: &TempDir, stage: &LocalStagedDirectory) -> PathBuf {
    scratch.path().join(stage.relative_name())
}

struct FailingInput;

impl Read for FailingInput {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("source failure"))
    }
}

#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_source_failure_retains_staging_cleanup_failure() {
    use qubit_local_files::test_support::install_test_fault;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(scratch.path());
    let mut stage = stage(&parent, &LocalTempDirectoryOptions::new());
    let stage_path = native_stage(&scratch, &stage);
    let fault = install_test_fault("atomic-install-unlink-persistent").expect("fault guard");

    let error = stage
        .write_file_new(Path::new("payload"), &mut FailingInput, 64)
        .expect_err("source fails");

    assert_eq!(
        error.operation(),
        LocalFileOperation::Read,
        "source errors must identify the read operation"
    );
    assert!(
        error.io_error().expect("source").to_string().contains("source failure"),
        "the source error must be preserved"
    );
    assert!(error.cleanup_error().is_some(), "cleanup failure remains observable");
    assert_eq!(
        1,
        std::fs::read_dir(&stage_path).expect("residual listing").count(),
        "the failed cleanup must leave its staged entry"
    );
    drop(fault);
    stage.cleanup().expect("the caller retains the stage cleanup owner");
    assert!(
        !stage_path.exists(),
        "explicit cleanup must remove the staged directory"
    );
}

#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_resource_limit_retains_staging_cleanup_failure() {
    use qubit_local_files::test_support::install_test_fault;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(scratch.path());
    let mut stage = stage(&parent, &LocalTempDirectoryOptions::new());
    let stage_path = native_stage(&scratch, &stage);
    let fault = install_test_fault("atomic-install-unlink-persistent").expect("fault guard");

    let error = stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 0)
        .expect_err("zero maximum rejects nonempty input");

    assert_eq!(
        error.kind(),
        LocalFileErrorKind::ResourceLimit,
        "oversized input must report a resource limit"
    );
    assert!(
        error.cleanup_error().is_some(),
        "the injected cleanup failure must remain observable"
    );
    assert_eq!(
        1,
        std::fs::read_dir(&stage_path).expect("residual listing").count(),
        "the failed cleanup must leave its staged entry"
    );
    drop(fault);
    stage
        .cleanup()
        .expect("stage cleanup should recover after the fault is removed");
    assert!(
        !stage_path.exists(),
        "cleanup must remove the staged directory after the fault is removed"
    );
}

#[test]
fn test_successful_abort_error_path_leaves_no_staging_residue() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(scratch.path());
    let mut stage = stage(&parent, &LocalTempDirectoryOptions::new());
    let stage_path = native_stage(&scratch, &stage);

    let error = stage
        .write_file_new(Path::new("payload"), &mut FailingInput, 64)
        .expect_err("source fails");

    assert_eq!(
        error.kind(),
        LocalFileErrorKind::Io,
        "source failure must report an I/O error"
    );
    assert!(
        error.cleanup_error().is_none(),
        "successful abort must not report a cleanup error"
    );
    assert_eq!(
        0,
        std::fs::read_dir(&stage_path).expect("empty stage").count(),
        "successful abort must leave no staged entries"
    );
    stage.cleanup().expect("stage should clean up");
}

enum InputEvent {
    Interrupted,
    Data(&'static [u8]),
    Error(io::ErrorKind),
}

struct ScriptedInput {
    events: VecDeque<InputEvent>,
    remaining: &'static [u8],
}

impl Read for ScriptedInput {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        loop {
            if !self.remaining.is_empty() {
                let count = output.len().min(self.remaining.len());
                output[..count].copy_from_slice(&self.remaining[..count]);
                self.remaining = &self.remaining[count..];
                return Ok(count);
            }
            match self.events.pop_front() {
                Some(InputEvent::Interrupted) => return Err(io::ErrorKind::Interrupted.into()),
                Some(InputEvent::Data(data)) => self.remaining = data,
                Some(InputEvent::Error(kind)) => return Err(kind.into()),
                None => return Ok(0),
            }
        }
    }
}

#[test]
fn test_staged_write_retries_input_interrupted_for_default_and_private_stages() {
    let options = [
        LocalTempDirectoryOptions::new(),
        LocalTempDirectoryOptions::new().with_privacy(LocalPrivacyRequirement::Required),
        #[cfg(target_os = "linux")]
        LocalTempDirectoryOptions::new()
            .with_owner_access_policy(LocalOwnerAccessPolicy::new().with_unix_modes(0o700, 0o600)),
    ];
    for options in options {
        let scratch = tempfile::tempdir().expect("scratch directory");
        let parent = parent(scratch.path());
        let mut stage = stage(&parent, &options);
        let mut input = ScriptedInput {
            events: VecDeque::from([
                InputEvent::Interrupted,
                InputEvent::Data(b"pay"),
                InputEvent::Interrupted,
                InputEvent::Interrupted,
                InputEvent::Data(b"load"),
            ]),
            remaining: b"",
        };

        stage
            .write_file_new(Path::new("payload"), &mut input, 7)
            .expect("initial, partial-progress, and repeated interruption should be retried");

        assert_eq!(
            b"payload",
            std::fs::read(native_stage(&scratch, &stage).join("payload"))
                .expect("payload")
                .as_slice(),
            "interrupted reads must be retried without losing input bytes"
        );
        stage.cleanup().expect("stage cleanup");
    }
}

#[test]
fn test_staged_write_does_not_retry_would_block() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(scratch.path());
    let mut stage = stage(&parent, &LocalTempDirectoryOptions::new());
    let stage_path = native_stage(&scratch, &stage);
    let mut input = ScriptedInput {
        events: VecDeque::from([InputEvent::Error(io::ErrorKind::WouldBlock)]),
        remaining: b"",
    };

    let error = stage
        .write_file_new(Path::new("payload"), &mut input, 16)
        .expect_err("WouldBlock is not retried");

    assert_eq!(
        io::ErrorKind::WouldBlock,
        error.io_error_kind(),
        "WouldBlock must be returned without retrying"
    );
    assert!(
        !stage_path.join("payload").exists(),
        "a failed write must not leave the payload file"
    );
    stage.cleanup().expect("stage cleanup");
}

#[test]
fn test_staged_write_commit_preserves_concurrently_created_destination() {
    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(scratch.path());
    let mut stage = stage(&parent, &LocalTempDirectoryOptions::new());
    let stage_path = native_stage(&scratch, &stage);
    let destination = stage_path.join("payload");
    struct CompetingInput<'a> {
        destination: Option<&'a Path>,
        payload: &'a [u8],
    }
    impl Read for CompetingInput<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if let Some(destination) = self.destination.take() {
                std::fs::write(destination, b"competing bytes")?;
            }
            self.payload.read(buffer)
        }
    }
    let mut input = CompetingInput {
        destination: Some(&destination),
        payload: b"staged bytes",
    };

    let error = stage
        .write_file_new(Path::new("payload"), &mut input, 64)
        .expect_err("commit must not replace a destination created after the writer opened");

    assert_eq!(LocalFileErrorKind::AlreadyExists, error.kind());
    assert!(
        error.cleanup_error().is_none(),
        "failed commit should abort its candidate"
    );
    assert_eq!(
        b"competing bytes",
        std::fs::read(&destination).expect("competing file").as_slice()
    );
    assert_eq!(1, std::fs::read_dir(&stage_path).expect("stage contents").count());
    std::fs::remove_file(&destination).expect("remove competing file");
    stage
        .write_file_new(Path::new("payload"), &mut &b"retry"[..], 64)
        .expect("the same stage can retry");
    assert_eq!(b"retry", std::fs::read(&destination).expect("retried file").as_slice());
    stage.cleanup().expect("stage cleanup after retry");
    assert!(!stage_path.exists());
}

#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_staged_write_retries_output_interrupted() {
    use qubit_local_files::test_support::install_test_fault;

    let scratch = tempfile::tempdir().expect("scratch directory");
    let parent = parent(scratch.path());
    let mut stage = stage(&parent, &LocalTempDirectoryOptions::new());
    let fault = install_test_fault("local-writer-interrupted").expect("fault");

    stage
        .write_file_new(Path::new("payload"), &mut &b"payload"[..], 7)
        .expect("output interruption should be retried");

    drop(fault);
    assert_eq!(
        b"payload",
        std::fs::read(native_stage(&scratch, &stage).join("payload"))
            .expect("payload")
            .as_slice(),
        "interrupted writes must be retried without losing payload bytes"
    );
    stage.cleanup().expect("stage cleanup");
}
