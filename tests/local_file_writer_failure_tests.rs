// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#[cfg(all(feature = "test-support", unix))]
use std::env::current_exe;
#[cfg(all(feature = "test-support", unix))]
use std::env::var_os;
use std::error::Error as StdError;
#[cfg(all(feature = "test-support", unix))]
use std::ffi::OsStr;
use std::fs;
#[cfg(all(feature = "test-support", unix))]
use std::io::ErrorKind;
use std::io::IoSlice;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(unix)]
use std::path::Path;
#[cfg(all(feature = "test-support", unix))]
use std::path::PathBuf;
#[cfg(all(feature = "test-support", unix))]
use std::process::Command;

use qubit_io::Output;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::error::LocalFileErrorKind;
#[cfg(all(feature = "test-support", unix))]
use qubit_local_files::error::LocalFileOperation;
use qubit_local_files::options::LocalWriteMode;
use qubit_local_files::options::LocalWriteOptions;
use qubit_local_files::outcome::LocalWriteFailureState;
#[cfg(all(feature = "test-support", unix))]
use qubit_local_files::outcome::LocalWritePublicationMethod;
use qubit_local_files::outcome::LocalWriterState;
use qubit_local_files::policy::LocalDurabilityRequirement;
#[cfg(all(feature = "test-support", unix))]
use qubit_local_files::policy::LocalFileSyncRequirement;
#[cfg(all(feature = "test-support", unix))]
use qubit_local_files::test_support::install_test_fault;
use tempfile::tempdir;

/// Transient native errors leave the stream usable and preserve accounting.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_retries_transient_stream_errors() {
    for rooted in [false, true] {
        for fault in ["local-writer-interrupted", "local-writer-would-block"] {
            let directory = tempdir().expect("fixture should exist");
            let filesystem = if rooted {
                LocalFileSystem::rooted(directory.path())
            } else {
                LocalFileSystem::host()
            }
            .expect("filesystem should open");
            let target = if rooted {
                PathBuf::from("payload")
            } else {
                directory.path().join("payload")
            };
            let mut writer = filesystem.open_writer(&target).expect("writer should open");
            let _fault = install_test_fault(fault).expect("fault should install");
            if fault == "local-writer-would-block" {
                let error = writer.write(b"payload").expect_err("initial write should block");
                assert_eq!(ErrorKind::WouldBlock, error.kind());
            }
            Output::write_fully(&mut writer, b"payload").expect("transient failure should be retryable");
            assert_eq!(None, writer.failure_state());
            assert_eq!(7, writer.commit().expect("commit should succeed").bytes_written());
            assert_eq!(
                b"payload",
                fs::read(directory.path().join("payload"))
                    .expect("published bytes should exist")
                    .as_slice()
            );
        }
    }
}

/// A staging stream failure cannot make an untouched destination uncertain.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_stream_failure_preserves_publication_certainty() {
    for mode in [LocalWriteMode::CreateOrReplace, LocalWriteMode::Append] {
        let directory = tempdir().expect("fixture should exist");
        let target = directory.path().join("payload");
        fs::write(&target, b"original").expect("original should exist");
        let filesystem = LocalFileSystem::host().expect("Host should open");
        let mut writer = filesystem
            .open_writer_with_options(&target, &LocalWriteOptions::new(mode))
            .expect("writer should open");
        Output::write_fully(&mut writer, b"+").expect("first write should succeed");
        let _fault = install_test_fault("local-writer-write-failed").expect("fault should install");
        writer.write(b"lost").expect_err("native write should fail");
        let expected = if mode == LocalWriteMode::Append {
            LocalWriteFailureState::Published
        } else {
            LocalWriteFailureState::NotPublished
        };
        assert_eq!(Some(expected), writer.failure_state());
        let failure = writer
            .commit()
            .expect_err("failed stream must not publish truncated staging");
        assert_eq!(expected, failure.state());
        assert!(failure.writer().is_none());
        let expected_bytes: &[u8] = if mode == LocalWriteMode::Append {
            b"original+"
        } else {
            b"original"
        };
        assert_eq!(
            expected_bytes,
            fs::read(&target).expect("target should remain readable")
        );
    }
}

/// Verifies Host writers retain the caller-visible destination after resolving
/// an intermediate symbolic link for native access.
#[cfg(unix)]
#[test]
fn test_local_file_writer_preserves_logical_diagnostic_path() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("target");
    let link = directory.path().join("link");
    fs::create_dir(&target).expect("target directory should be created");
    symlink(&target, &link).expect("intermediate symlink should be created");
    let logical = link.join("payload");
    let physical = target.join("payload");
    fs::write(&physical, b"base").expect("payload fixture should be written");

    let writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&logical, &LocalWriteOptions::new(LocalWriteMode::Append))
        .expect("append writer should open through the symlink");

    assert_eq!(Some(logical.as_path()), writer.diagnostic_path());
}

/// Verifies append commit flushes accepted vectored bytes and reports the
/// direct-publication outcome.
#[test]
fn test_local_file_writer_append_commit_reports_direct_publication() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    fs::write(&target, b"base").expect("payload fixture should be written");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::Append))
        .expect("append writer should open");

    assert_eq!(Some(target.as_path()), writer.diagnostic_path());
    assert_eq!(LocalWriterState::Open, writer.state());
    assert_eq!(None, writer.failure_state());
    let written = writer
        .write_vectored(&[IoSlice::new(b"-vec"), IoSlice::new(b"tor")])
        .expect("append writer should accept vectored bytes");
    assert!((1..=7).contains(&written));
    Output::write_fully(&mut writer, &b"-vector"[written..]).expect("remaining bytes should be accepted");
    writer
        .flush()
        .expect("append writer should flush directly published bytes");
    let outcome = writer.commit().expect("append writer should commit");

    assert_eq!(LocalWriterState::Committed, outcome.state());
    assert!(!outcome.atomic());
    assert!(!outcome.durable());
    assert_eq!(7, outcome.bytes_written());
    assert_eq!(
        b"base-vector",
        fs::read(&target).expect("appended payload should read").as_slice(),
    );
}

/// Verifies append abort distinguishes an untouched session from bytes that
/// have already been directly published.
#[test]
fn test_local_file_writer_append_abort_reports_aborted_and_published_states() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    fs::write(&target, b"base").expect("payload fixture should be written");

    let mut untouched = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::Append))
        .expect("append writer should open");
    let untouched_outcome = untouched.abort().expect("untouched append should abort");
    assert_eq!(LocalWriterState::Aborted, untouched_outcome.state());
    let repeated = untouched.abort().expect_err("completed append abort must be terminal");
    assert_eq!(LocalFileErrorKind::InvalidState, repeated.kind(),);

    let mut published = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::Append))
        .expect("second append writer should open");
    Output::write_fully(&mut published, b"-published").expect("append writer should accept bytes");
    let published_outcome = published.abort().expect("append abort should flush");
    assert_eq!(LocalWriterState::Aborted, published_outcome.state());
    assert_eq!(
        Some(LocalWriteFailureState::Published),
        published_outcome.failure_state(),
    );
    assert_eq!(
        b"base-published",
        fs::read(&target).expect("published payload should read").as_slice(),
    );
}

/// Verifies staged writers create missing parent directories only when that
/// policy is explicitly requested.
#[test]
fn test_local_file_writer_creates_missing_parent_when_requested() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("nested/payload");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(
            &target,
            &LocalWriteOptions::new(LocalWriteMode::CreateNew).with_create_parent(),
        )
        .expect("writer should create the requested parent directory");
    Output::write_fully(&mut writer, b"payload").expect("staged writer should accept bytes");
    let outcome = writer.commit().expect("staged writer should commit");

    assert_eq!(LocalWriterState::Committed, outcome.state());
    assert_eq!(
        b"payload",
        fs::read(target).expect("published payload should read").as_slice(),
    );
}

/// A host writer accepts a parent directory created after its metadata
/// preflight.
#[cfg(feature = "test-support")]
#[test]
fn test_local_file_writer_accepts_parent_created_after_preflight() {
    let directory = tempdir().expect("temporary directory should be created");
    let parent = directory.path().join("raced-parent");
    let target = parent.join("payload");
    let filesystem = LocalFileSystem::host().expect("Host filesystem should open");
    let _race = install_test_fault("host-sync-parent-created-after-preflight")
        .expect("external parent creation should be injected once");

    let mut writer = filesystem
        .open_writer_with_options(
            &target,
            &LocalWriteOptions::new(LocalWriteMode::CreateNew).with_create_parent(),
        )
        .expect("writer should accept the externally created parent");
    Output::write_fully(&mut writer, b"payload").expect("writer should accept bytes");
    let outcome = writer.commit().expect("writer should publish the payload");

    assert_eq!(LocalWriterState::Committed, outcome.state());
    assert!(parent.is_dir(), "the raced parent should remain a directory");
    assert_eq!(
        b"payload",
        fs::read(target).expect("published payload should read").as_slice()
    );
}

/// A native writer failure after parent creation preserves the changed
/// namespace and the original I/O error in its causal chain.
#[cfg(unix)]
#[test]
fn test_local_file_writer_preserves_error_after_parent_creation() {
    let directory = tempdir().expect("temporary directory should be created");
    let parent = directory.path().join("created-parent");
    let target = parent.join("x".repeat(256));
    let filesystem = LocalFileSystem::host().expect("Host filesystem should open");

    let error = filesystem
        .open_writer_with_options(
            &target,
            &LocalWriteOptions::new(LocalWriteMode::CreateNew).with_create_parent(),
        )
        .expect_err("overlong filename should fail after creating its parent");

    assert!(parent.is_dir(), "the successfully created parent should remain");
    let rendered = error.to_string();
    assert!(!rendered.is_empty(), "the writer error should remain printable");
    let wrapper = StdError::source(&error).expect("writer error should retain its source");
    assert!(
        !wrapper.to_string().is_empty(),
        "the parent creation error should be printable"
    );
    let native = StdError::source(wrapper).expect("parent creation error should retain native cause");
    assert!(
        !native.to_string().is_empty(),
        "the native failure should remain printable"
    );
}

/// Verifies host staged writers synchronize a newly created parent chain when
/// the caller requires durable publication.
#[cfg(not(windows))]
#[test]
fn test_local_file_writer_creates_nested_durable_parent_chain() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("one/two/three/payload");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(
            &target,
            &LocalWriteOptions::new(LocalWriteMode::CreateNew)
                .with_create_parent()
                .with_durability(LocalDurabilityRequirement::Required),
        )
        .expect("writer should create and synchronize missing parents");
    Output::write_fully(&mut writer, b"payload").expect("staged writer should accept bytes");
    let outcome = writer.commit().expect("durable staged writer should commit");

    assert!(outcome.durable());
    assert_eq!(
        b"payload",
        fs::read(&target)
            .expect("durably published payload should read")
            .as_slice(),
    );
}

/// Verifies a required durable writer reports incomplete publication when a
/// newly created ancestor cannot be synchronized after installation.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_detects_created_ancestor_sync_failure() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("one/two/three/payload");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(
            &target,
            &LocalWriteOptions::new(LocalWriteMode::CreateNew)
                .with_create_parent()
                .with_durability(LocalDurabilityRequirement::Required),
        )
        .expect("writer should create the requested parent chain");
    Output::write_fully(&mut writer, b"payload").expect("writer should accept bytes");
    let _fault = install_test_fault("atomic-writer-created-parent-sync").expect("fault should install");

    let error = writer.commit().expect_err("ancestor sync failure should be reported");
    assert_eq!(LocalWriteFailureState::Published, error.state());
    assert_eq!(LocalFileErrorKind::PublicationIncomplete, error.error().kind());
    assert_eq!(
        b"payload",
        fs::read(&target).expect("published payload should remain").as_slice()
    );
}

/// Verifies host create-new writers reject an existing entry before retaining
/// any staging artifact.
#[test]
fn test_local_file_writer_create_new_rejects_existing_entry_before_staging() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    fs::write(&target, b"existing").expect("existing payload should be written");

    let error = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect_err("create-new writer must reject an existing destination");

    assert_eq!(LocalFileErrorKind::AlreadyExists, error.kind());
    assert_eq!(
        b"existing",
        fs::read(&target).expect("existing payload should remain").as_slice(),
    );
    assert_eq!(
        1,
        fs::read_dir(directory.path())
            .expect("temporary directory should read")
            .count(),
    );
}

/// Verifies flushing a staged writer does not publish its destination before a
/// later successful commit.
#[test]
fn test_local_file_writer_flushes_staging_without_publishing_destination() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("staged writer should open");
    Output::write_fully(&mut writer, b"payload").expect("staged writer should accept bytes");
    writer.flush().expect("staged writer should flush its staging file");

    assert!(!target.exists());
    let outcome = writer.commit().expect("staged writer should commit after flush");
    assert_eq!(LocalWriterState::Committed, outcome.state());
    assert_eq!(
        b"payload",
        fs::read(target).expect("published payload should read").as_slice(),
    );
}

/// Verifies a concurrent create-new conflict preserves the destination and
/// reports that no retryable writer remains after staging cleanup.
#[test]
fn test_local_file_writer_commit_conflict_preserves_concurrent_destination() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("create-new writer should open for an absent target");
    Output::write_fully(&mut writer, b"staged").expect("writer should accept staged bytes");
    fs::write(&target, b"concurrent").expect("concurrent destination should be created");

    let error = writer
        .commit()
        .expect_err("commit must preserve a concurrently created target");
    assert_eq!(LocalWriteFailureState::NotPublished, error.state());
    assert!(error.writer().is_none());
    let (_cause, state, retained) = error.into_parts();
    assert_eq!(LocalWriteFailureState::NotPublished, state);
    assert!(retained.is_none());
    assert_eq!(
        b"concurrent",
        fs::read(&target).expect("concurrent target should remain").as_slice(),
    );
}

/// Verifies a public commit failure exposes its source, formatter output, and
/// consumed retry context consistently.
#[test]
fn test_local_file_commit_error_exposes_complete_public_context() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("create-new writer should open before the target exists");
    Output::write_fully(&mut writer, b"staged").expect("staged writer should accept payload");
    fs::write(&target, b"concurrent").expect("concurrent destination should be created");

    let error = writer
        .commit()
        .expect_err("concurrent destination must fail create-new commit");
    assert_eq!(LocalWriteFailureState::NotPublished, error.state());
    assert_eq!(LocalFileErrorKind::AlreadyExists, error.error().kind());
    assert!(error.writer().is_none());
    assert!(error.to_string().contains("NotPublished"));
    assert!(StdError::source(&error).is_some());

    let (cause, state, retained) = error.into_parts();
    assert_eq!(LocalWriteFailureState::NotPublished, state);
    assert_eq!(LocalFileErrorKind::AlreadyExists, cause.kind());
    assert!(retained.is_none());
}

/// Verifies direct append reports the achieved synchronization guarantee for
/// both optional and required durability policies on a regular file.
#[test]
fn test_local_file_writer_append_honors_durability_policies() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    fs::write(&target, b"base").expect("payload fixture should be written");

    for requirement in [
        LocalDurabilityRequirement::Preferred,
        LocalDurabilityRequirement::Required,
    ] {
        let mut writer = LocalFileSystem::host()
            .expect("Host filesystem should open")
            .open_writer_with_options(
                &target,
                &LocalWriteOptions::new(LocalWriteMode::Append).with_durability(requirement),
            )
            .expect("append writer should open for a regular file");
        Output::write_fully(&mut writer, b"+").expect("append writer should accept one byte");
        let outcome = writer
            .commit()
            .expect("regular-file durability synchronization should succeed");

        assert_eq!(LocalWriterState::Committed, outcome.state());
        assert!(outcome.durable());
        assert_eq!(1, outcome.bytes_written());
    }
    assert_eq!(
        b"base++",
        fs::read(target)
            .expect("durably appended payload should read")
            .as_slice(),
    );
}

/// Verifies a staged replacement failure before publication returns a writer
/// that callers can explicitly abort, preserving the original stream count.
#[test]
fn test_local_file_writer_returns_retryable_writer_before_publication() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    fs::write(&target, b"existing").expect("existing payload should be written");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace))
        .expect("replacement writer should open before destination removal");
    Output::write_fully(&mut writer, b"staged").expect("replacement writer should accept staged bytes");
    fs::remove_file(&target).expect("existing destination should be removed before commit");

    let error = writer
        .commit()
        .expect_err("missing inspected destination should prevent publication");
    assert_eq!(LocalWriteFailureState::NotPublished, error.state());
    let (_cause, state, retryable) = error.into_parts();
    assert_eq!(LocalWriteFailureState::NotPublished, state);
    let outcome = retryable
        .expect("pre-publication failure should retain the staged writer")
        .abort()
        .expect("retained staged writer should clean up");
    assert_eq!(LocalWriterState::Aborted, outcome.state());
    assert_eq!(6, outcome.bytes_written());
    assert!(!target.exists());
}

/// Verifies explicit host staging cleanup is idempotent when an external actor
/// removes the temporary file before abort begins.
#[test]
fn test_local_file_writer_abort_accepts_missing_host_staging_file() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    let mut writer = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("staged writer should open");
    let staging = fs::read_dir(directory.path())
        .expect("staging directory should be readable")
        .map(|entry| entry.expect("staging entry should be readable").path())
        .find(|path| path != &target)
        .expect("staged writer should create one temporary file");
    fs::remove_file(&staging).expect("external actor should remove staging file");

    let outcome = writer.abort().expect("missing staging file completes cleanup");
    assert_eq!(LocalWriterState::Aborted, outcome.state());
    assert!(!target.exists());
}

/// Verifies a failed staged abort rejects every stream operation and commit,
/// while allowing a later abort retry to finish cleanup.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_abort_failure_rejects_stream_and_commit() {
    for rooted in [false, true] {
        for operation in ["write", "trait_vectored", "inherent_vectored", "flush", "commit"] {
            let directory = tempdir().expect("fixture should exist");
            let target = directory.path().join("payload");
            fs::write(&target, b"A").expect("original target should exist");
            let filesystem = if rooted {
                LocalFileSystem::rooted(directory.path())
            } else {
                LocalFileSystem::host()
            }
            .expect("filesystem should open");
            let path = if rooted { Path::new("payload") } else { target.as_path() };
            let mut writer = filesystem
                .open_writer_with_options(path, &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace))
                .expect("staged writer should open");
            Output::write_fully(&mut writer, b"B").expect("staging write should succeed");
            {
                let _fault = install_test_fault("atomic-install-unlink-persistent").expect("fault should install");
                let _ = writer.abort().expect_err("staging unlink should fail");
            }

            match operation {
                "write" => {
                    assert_eq!(
                        ErrorKind::BrokenPipe,
                        writer.write(b"C").expect_err("write must fail").kind()
                    );
                }
                "trait_vectored" => {
                    assert_eq!(
                        ErrorKind::BrokenPipe,
                        Output::write_vectored(&mut writer, &[b"C"])
                            .expect_err("trait vectored write must fail")
                            .kind()
                    );
                }
                "inherent_vectored" => {
                    assert_eq!(
                        ErrorKind::BrokenPipe,
                        writer
                            .write_vectored(&[IoSlice::new(b"C")])
                            .expect_err("inherent vectored write must fail")
                            .kind()
                    );
                }
                "flush" => {
                    assert_eq!(
                        ErrorKind::BrokenPipe,
                        writer.flush().expect_err("flush must fail").kind()
                    );
                }
                "commit" => {
                    let error = writer.commit().expect_err("commit must fail after failed abort");
                    assert_eq!(LocalWriteFailureState::NotPublished, error.state());
                }
                _ => unreachable!(),
            }
            assert_eq!(
                b"A",
                fs::read(&target).expect("original target should remain").as_slice()
            );
        }

        let directory = tempdir().expect("retry fixture should exist");
        let target = directory.path().join("payload");
        fs::write(&target, b"A").expect("original target should exist");
        let filesystem = if rooted {
            LocalFileSystem::rooted(directory.path())
        } else {
            LocalFileSystem::host()
        }
        .expect("filesystem should open");
        let path = if rooted { Path::new("payload") } else { target.as_path() };
        let mut writer = filesystem
            .open_writer_with_options(path, &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace))
            .expect("retry writer should open");
        Output::write_fully(&mut writer, b"B").expect("staging write should succeed");
        {
            let _fault = install_test_fault("atomic-install-unlink-persistent").expect("fault should install");
            let _ = writer.abort().expect_err("staging unlink should fail");
        }
        let outcome = writer.abort().expect("abort retry should clean up");
        assert_eq!(LocalWriterState::Aborted, outcome.state());
        assert_eq!(
            b"A",
            fs::read(&target).expect("original target should remain").as_slice()
        );
        assert_eq!(
            1,
            fs::read_dir(directory.path())
                .expect("directory should be readable")
                .count()
        );
    }
}

/// Verifies rooted facade writers preserve the shared writer outcome contract
/// for both commit and explicit abort.
#[cfg(unix)]
#[test]
fn test_local_file_writer_rooted_sessions_report_commit_and_abort_outcomes() {
    let directory = tempdir().expect("temporary directory should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("rooted filesystem should open");

    let mut committed = rooted
        .open_writer_with_options(
            Path::new("committed"),
            &LocalWriteOptions::new(LocalWriteMode::CreateNew),
        )
        .expect("rooted staged writer should open");
    let written = committed
        .write_vectored(&[IoSlice::new(b"root"), IoSlice::new(b"ed")])
        .expect("rooted writer should accept vectored bytes");
    assert!((1..=6).contains(&written));
    Output::write_fully(&mut committed, &b"rooted"[written..]).expect("remaining bytes should be accepted");
    committed.flush().expect("rooted staging should flush");
    let committed_outcome = committed.commit().expect("rooted staged writer should commit");

    assert_eq!(LocalWriterState::Committed, committed_outcome.state());
    assert!(committed_outcome.atomic());
    assert_eq!(6, committed_outcome.bytes_written());
    assert_eq!(
        b"rooted",
        fs::read(directory.path().join("committed"))
            .expect("committed rooted payload should read")
            .as_slice(),
    );

    let mut aborted = rooted
        .open_writer_with_options(Path::new("aborted"), &LocalWriteOptions::new(LocalWriteMode::CreateNew))
        .expect("second rooted staged writer should open");
    Output::write_fully(&mut aborted, b"discarded").expect("aborted rooted writer should accept bytes");
    let aborted_outcome = aborted.abort().expect("rooted writer should abort");

    assert_eq!(LocalWriterState::Aborted, aborted_outcome.state());
    assert_eq!(9, aborted_outcome.bytes_written());
    assert!(!directory.path().join("aborted").exists());
}

/// Verifies rooted staged failures retain the facade writer for explicit
/// cleanup when the inspected destination disappears before publication.
#[cfg(unix)]
#[test]
fn test_local_file_writer_rooted_prepublication_failure_retains_writer() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("payload");
    fs::write(&target, b"existing").expect("existing rooted payload should be written");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("rooted filesystem should open");
    let mut writer = rooted
        .open_writer_with_options(
            Path::new("payload"),
            &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
        )
        .expect("rooted replacement writer should open");
    Output::write_fully(&mut writer, b"staged").expect("rooted replacement should accept staged bytes");
    fs::remove_file(&target).expect("inspected rooted destination should be removed");

    let error = writer
        .commit()
        .expect_err("missing rooted destination must prevent publication");
    assert_eq!(LocalWriteFailureState::NotPublished, error.state());
    let (_cause, state, retained) = error.into_parts();
    assert_eq!(LocalWriteFailureState::NotPublished, state);
    let outcome = retained
        .expect("prepublication rooted failure should retain writer")
        .abort()
        .expect("retained rooted writer should clean staging");
    assert_eq!(LocalWriterState::Aborted, outcome.state());
    assert_eq!(6, outcome.bytes_written());
    assert!(!target.exists());
}

/// Runs one test-support-only host writer fault in an isolated child process.
#[cfg(all(feature = "test-support", unix))]
fn run_host_writer_fault<F>(test_name: &str, fault: &str, action: F)
where
    F: FnOnce(),
{
    const TEST_FAULT_ENV: &str = "QUBIT_LOCAL_FILES_TEST_FAULT";
    const TEST_FAULT_CHILD_ENV: &str = "QUBIT_LOCAL_FILES_TEST_FAULT_CHILD";
    if var_os(TEST_FAULT_ENV).is_some_and(|selected| selected == OsStr::new(fault)) {
        let _fault = install_test_fault(fault).expect("test fault controller should install");
        action();
        return;
    }
    if var_os(TEST_FAULT_CHILD_ENV).is_some() {
        return;
    }
    let executable = current_exe().expect("coverage test executable should be available");
    let status = Command::new(executable)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .env(TEST_FAULT_ENV, fault)
        .env(TEST_FAULT_CHILD_ENV, "1")
        .status()
        .expect("coverage writer fault child should launch");
    assert!(status.success(), "coverage writer fault child should pass");
}

/// Verifies host atomic writers preserve the documented outcome for native
/// destination inspection, identity, and installation fault boundaries.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_exercises_atomic_install_fault_boundaries() {
    const TEST_NAME: &str = "test_local_file_writer_exercises_atomic_install_fault_boundaries";
    struct Expected {
        fault: &'static str,
        existing: bool,
        succeeds: bool,
        state: LocalWriteFailureState,
        destination: Option<&'static [u8]>,
        staging_remains: bool,
        cleanup_error: bool,
        sync_error: bool,
    }
    const MISSING: Option<&[u8]> = None;
    const ORIGINAL: Option<&[u8]> = Some(b"existing");
    const REPLACEMENT: Option<&[u8]> = Some(b"replacement");
    let cases = [
        Expected {
            fault: "atomic-destination-stat",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-destination-type",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-destination-open",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-destination-would-block",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-destination-invalid",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-destination-native",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-identity-mismatch",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-identity-missing",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-identity-inspect",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-replace",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: ORIGINAL,
            staging_remains: false,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-replace-indeterminate",
            existing: true,
            succeeds: false,
            state: LocalWriteFailureState::Indeterminate,
            destination: ORIGINAL,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-before-native-call",
            existing: false,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: MISSING,
            staging_remains: false,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-fallback",
            existing: false,
            succeeds: true,
            state: LocalWriteFailureState::NotPublished,
            destination: REPLACEMENT,
            staging_remains: false,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-link",
            existing: false,
            succeeds: false,
            state: LocalWriteFailureState::NotPublished,
            destination: MISSING,
            staging_remains: false,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-unlink",
            existing: false,
            succeeds: true,
            state: LocalWriteFailureState::NotPublished,
            destination: REPLACEMENT,
            staging_remains: false,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-unlink-persistent",
            existing: false,
            succeeds: false,
            state: LocalWriteFailureState::Published,
            destination: REPLACEMENT,
            staging_remains: true,
            cleanup_error: true,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-unlink-persistent-sync",
            existing: false,
            succeeds: false,
            state: LocalWriteFailureState::Published,
            destination: REPLACEMENT,
            staging_remains: true,
            cleanup_error: true,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-unlink-recover-sync",
            existing: false,
            succeeds: true,
            state: LocalWriteFailureState::Published,
            destination: REPLACEMENT,
            staging_remains: false,
            cleanup_error: false,
            sync_error: false,
        },
        Expected {
            fault: "atomic-install-unlink-indeterminate-sync",
            existing: false,
            succeeds: false,
            state: LocalWriteFailureState::Published,
            destination: REPLACEMENT,
            staging_remains: true,
            cleanup_error: false,
            sync_error: false,
        },
    ];
    for case in cases {
        let Expected {
            fault,
            existing,
            succeeds,
            state: expected_state,
            destination: expected_destination,
            staging_remains: staging_expected,
            cleanup_error: cleanup_expected,
            sync_error: sync_expected,
        } = case;
        if cfg!(target_os = "macos")
            && matches!(
                fault,
                "atomic-install-link"
                    | "atomic-install-unlink"
                    | "atomic-install-unlink-persistent"
                    | "atomic-install-unlink-persistent-sync"
                    | "atomic-install-unlink-recover-sync"
                    | "atomic-install-unlink-recover-success"
                    | "atomic-install-unlink-indeterminate-sync"
            )
        {
            continue;
        }
        run_host_writer_fault(TEST_NAME, fault, || {
            let directory = tempdir().expect("temporary directory should be created");
            let target = directory.path().join("payload");
            if existing {
                fs::write(&target, b"existing").expect("replacement target should be written");
            }
            let mode = if existing {
                LocalWriteMode::CreateOrReplace
            } else {
                LocalWriteMode::CreateNew
            };
            let mut writer = LocalFileSystem::host()
                .expect("Host filesystem should open")
                .open_writer_with_options(&target, &LocalWriteOptions::new(mode))
                .expect("atomic writer should open");
            Output::write_fully(&mut writer, b"replacement").expect("staging writer should accept replacement bytes");

            let result = writer.commit();
            assert_eq!(succeeds, result.is_ok(), "selected {fault} outcome");
            if !succeeds {
                let error = result.expect_err("fault row expects a failure");
                let current = fs::read(&target).ok();
                assert_eq!(expected_state, error.state(), "typed state for {fault}");
                match expected_state {
                    LocalWriteFailureState::Indeterminate => {
                        assert_eq!(LocalFileErrorKind::Indeterminate, error.error().kind());
                    }
                    LocalWriteFailureState::Published => {
                        assert_eq!(LocalFileErrorKind::PublicationIncomplete, error.error().kind());
                    }
                    LocalWriteFailureState::NotPublished => {
                        assert!(!matches!(
                            error.error().kind(),
                            LocalFileErrorKind::Indeterminate | LocalFileErrorKind::PublicationIncomplete
                        ));
                    }
                }
                assert_eq!(
                    expected_destination,
                    current.as_deref(),
                    "destination bytes for {fault}"
                );
                let display = error.error().to_string();
                assert_eq!(
                    cleanup_expected,
                    display.contains("staging cleanup also failed"),
                    "cleanup fact for {fault}: {display}"
                );
                let has_sync_failure =
                    display.contains("synchronization also failed") || display.contains("failed during SyncParent");
                assert_eq!(sync_expected, has_sync_failure, "sync fact for {fault}: {display}");
                let staging_entries = fs::read_dir(directory.path())
                    .expect("fixture directory should remain readable")
                    .filter_map(Result::ok)
                    .filter(|entry| entry.path() != target)
                    .count();
                assert_eq!(staging_expected, staging_entries > 0, "staging fact for {fault}");
            } else {
                let outcome = result.expect("successful fault row should commit");
                assert_eq!(LocalWriterState::Committed, outcome.state());
                assert!(outcome.atomic());
                assert_eq!(LocalWritePublicationMethod::AtomicRename, outcome.publication_method());
                assert_eq!(11, outcome.bytes_written());
                assert_eq!(None, outcome.failure_state());
                assert_eq!(
                    expected_destination.unwrap(),
                    fs::read(&target).expect("target should exist").as_slice()
                );
                if fault == "atomic-install-unlink-recover-sync" {
                    assert!(!outcome.durable(), "NotRequired must not sync the parent");
                }
            }
        });
    }
}

/// Verifies recovered install unlink failures report successful parent sync
/// for both Host and Rooted writers.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_recovery_sync_success_is_durable() {
    const TEST_NAME: &str = "test_local_file_writer_recovery_sync_success_is_durable";
    run_host_writer_fault(TEST_NAME, "atomic-install-unlink-recover-success", || {
        for rooted in [false, true] {
            let directory = tempdir().expect("temporary directory should be created");
            let filesystem = if rooted {
                LocalFileSystem::rooted(directory.path())
            } else {
                LocalFileSystem::host()
            }
            .expect("filesystem should open");
            let target = if rooted {
                PathBuf::from("payload")
            } else {
                directory.path().join("payload")
            };
            for requirement in [
                LocalDurabilityRequirement::Preferred,
                LocalDurabilityRequirement::Required,
            ] {
                let options = LocalWriteOptions::new(LocalWriteMode::CreateNew).with_durability(requirement);
                let mut writer = filesystem
                    .open_writer_with_options(&target, &options)
                    .expect("writer should open");
                Output::write_fully(&mut writer, b"recovered").expect("writer should accept staged bytes");
                let outcome = writer
                    .commit()
                    .expect("cleanup and required parent synchronization should recover");
                assert!(outcome.durable());
                assert_eq!(
                    b"recovered",
                    fs::read(directory.path().join("payload"))
                        .expect("published destination should exist")
                        .as_slice()
                );
                assert_eq!(
                    1,
                    fs::read_dir(directory.path())
                        .expect("fixture directory should remain readable")
                        .filter_map(Result::ok)
                        .count(),
                    "staging entry should have been removed"
                );
                fs::remove_file(directory.path().join("payload")).expect("next durability case needs a fresh target");
            }
        }
    });
}

/// Verifies Required recovery reports its failed parent sync after publication
/// while Preferred recovery degrades to a successful non-durable result.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_recovery_sync_failure_obeys_durability() {
    const TEST_NAME: &str = "test_local_file_writer_recovery_sync_failure_obeys_durability";
    run_host_writer_fault(TEST_NAME, "atomic-install-unlink-recover-sync", || {
        for rooted in [false, true] {
            for requirement in [
                LocalDurabilityRequirement::Preferred,
                LocalDurabilityRequirement::Required,
            ] {
                let directory = tempdir().expect("temporary directory should be created");
                let filesystem = if rooted {
                    LocalFileSystem::rooted(directory.path())
                } else {
                    LocalFileSystem::host()
                }
                .expect("filesystem should open");
                let target = if rooted {
                    PathBuf::from("payload")
                } else {
                    directory.path().join("payload")
                };
                let options = LocalWriteOptions::new(LocalWriteMode::CreateNew).with_durability(requirement);
                let mut writer = filesystem
                    .open_writer_with_options(&target, &options)
                    .expect("writer should open");
                Output::write_fully(&mut writer, b"published").expect("writer should accept staged bytes");
                let result = writer.commit();
                match requirement {
                    LocalDurabilityRequirement::Preferred => {
                        let outcome = result.expect("Preferred sync failure should degrade");
                        assert!(!outcome.durable());
                    }
                    LocalDurabilityRequirement::Required => {
                        let error = result.expect_err("Required sync failure should be returned");
                        assert_eq!(LocalWriteFailureState::Published, error.state());
                        assert!(
                            error.to_string().contains("SyncParent"),
                            "sync stage should be reported: {error}"
                        );
                    }
                    LocalDurabilityRequirement::NotRequired => unreachable!(),
                }
                assert_eq!(
                    b"published",
                    fs::read(directory.path().join("payload"))
                        .expect("published destination should remain")
                        .as_slice()
                );
                assert_eq!(
                    1,
                    fs::read_dir(directory.path())
                        .expect("fixture directory should remain readable")
                        .filter_map(Result::ok)
                        .count(),
                    "staging entry should have been removed"
                );
            }
        }
    });
}

/// Verifies a host staged replacement fault is surfaced as a not-published
/// facade commit failure after native installation cleanup consumes staging.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_reports_injected_replacement_failure() {
    const TEST_NAME: &str = "test_local_file_writer_reports_injected_replacement_failure";
    run_host_writer_fault(TEST_NAME, "atomic-install-replace", || {
        let directory = tempdir().expect("temporary directory should be created");
        let target = directory.path().join("payload");
        fs::write(&target, b"existing").expect("replacement destination should be written");
        let mut writer = LocalFileSystem::host()
            .expect("Host filesystem should open")
            .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::CreateOrReplace))
            .expect("replacement writer should open");
        Output::write_fully(&mut writer, b"replacement").expect("replacement writer should accept staged bytes");

        let error = writer
            .commit()
            .expect_err("injected replacement failure must fail commit");
        assert_eq!(LocalWriteFailureState::NotPublished, error.state());
        let (_cause, _state, retained) = error.into_parts();
        assert!(retained.is_none());
        assert_eq!(
            b"existing",
            fs::read(&target)
                .expect("failed host replacement should preserve destination")
                .as_slice(),
        );
    });
}

/// Verifies an injected direct-append flush failure is classified as an
/// indeterminate publication after bytes may have reached the destination.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_reports_injected_append_commit_flush_failure() {
    const TEST_NAME: &str = "test_local_file_writer_reports_injected_append_commit_flush_failure";
    run_host_writer_fault(TEST_NAME, "writer-append-commit-flush", || {
        let directory = tempdir().expect("temporary directory should exist");
        let target = directory.path().join("payload");
        fs::write(&target, b"base").expect("payload should be written");
        let mut writer = LocalFileSystem::host()
            .expect("Host filesystem should open")
            .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::Append))
            .expect("append writer should open");
        Output::write_fully(&mut writer, b"+").expect("append write should succeed before flush fault");

        let error = writer.commit().expect_err("injected append flush must fail commit");
        assert_eq!(LocalWriteFailureState::Indeterminate, error.state());
        assert_eq!(LocalFileErrorKind::Indeterminate, error.error().kind());
    });
}

/// Verifies an injected required append synchronization failure reports a
/// published-but-not-durable destination state.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_reports_injected_required_append_sync_failure() {
    const TEST_NAME: &str = "test_local_file_writer_reports_injected_required_append_sync_failure";
    run_host_writer_fault(TEST_NAME, "writer-append-required-sync", || {
        let directory = tempdir().expect("temporary directory should exist");
        let target = directory.path().join("payload");
        fs::write(&target, b"base").expect("payload should be written");
        let mut writer = LocalFileSystem::host()
            .expect("Host filesystem should open")
            .open_writer_with_options(
                &target,
                &LocalWriteOptions::new(LocalWriteMode::Append).with_durability(LocalDurabilityRequirement::Required),
            )
            .expect("append writer should open");
        Output::write_fully(&mut writer, b"+").expect("append write should succeed before sync fault");

        let error = writer.commit().expect_err("injected append sync must fail commit");
        assert_eq!(LocalWriteFailureState::Published, error.state());
        assert_eq!(LocalFileErrorKind::PublicationIncomplete, error.error().kind(),);
    });
}

/// Required append sync failures report whether this writer accepted bytes.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_append_required_sync_failure_tracks_accepted_bytes() {
    for rooted in [false, true] {
        for write in [None, Some(&b""[..]), Some(&b"+"[..])] {
            for file_sync in [false, true] {
                let directory = tempdir().expect("temporary directory should exist");
                let filesystem = if rooted {
                    LocalFileSystem::rooted(directory.path())
                } else {
                    LocalFileSystem::host()
                }
                .expect("filesystem should open");
                let target = if rooted {
                    PathBuf::from("payload")
                } else {
                    directory.path().join("payload")
                };
                fs::write(directory.path().join("payload"), b"base").expect("payload should be written");
                let mut options = LocalWriteOptions::new(LocalWriteMode::Append);
                if file_sync {
                    options = options.with_file_sync(LocalFileSyncRequirement::Required);
                } else {
                    options = options.with_durability(LocalDurabilityRequirement::Required);
                }
                let mut writer = filesystem
                    .open_writer_with_options(&target, &options)
                    .expect("append writer should open");
                if let Some(bytes) = write {
                    Output::write_fully(&mut writer, bytes).expect("append bytes should be accepted");
                }
                let _fault = install_test_fault("writer-append-required-sync").expect("sync fault should install");
                let error = writer.commit().expect_err("required sync failure should fail commit");
                let expected = if write.is_some_and(|bytes| !bytes.is_empty()) {
                    LocalWriteFailureState::Published
                } else {
                    LocalWriteFailureState::NotPublished
                };
                assert_eq!(expected, error.state());
                assert_eq!(LocalFileOperation::Commit, error.error().operation());
                assert_eq!(
                    if expected == LocalWriteFailureState::Published {
                        LocalFileErrorKind::PublicationIncomplete
                    } else {
                        LocalFileErrorKind::Io
                    },
                    error.error().kind(),
                );
                let sync_error = error
                    .error()
                    .io_error()
                    .expect("sync failure should retain its I/O source");
                assert!(
                    sync_error.raw_os_error().is_some(),
                    "injected sync error should retain its native code"
                );
                assert!(error.writer().is_none(), "append writer is terminal after sync failure");
                assert_eq!(
                    if expected == LocalWriteFailureState::Published {
                        &b"base+"[..]
                    } else {
                        &b"base"[..]
                    },
                    fs::read(directory.path().join("payload"))
                        .expect("payload remains readable")
                        .as_slice(),
                );
            }
        }
    }
}

/// Verifies an injected direct-append abort flush failure retains the abort
/// operation context instead of claiming a terminal outcome.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_file_writer_reports_injected_append_abort_flush_failure() {
    const TEST_NAME: &str = "test_local_file_writer_reports_injected_append_abort_flush_failure";
    run_host_writer_fault(TEST_NAME, "writer-append-abort-flush", || {
        let directory = tempdir().expect("temporary directory should exist");
        let target = directory.path().join("payload");
        fs::write(&target, b"base").expect("payload should be written");
        let mut writer = LocalFileSystem::host()
            .expect("Host filesystem should open")
            .open_writer_with_options(&target, &LocalWriteOptions::new(LocalWriteMode::Append))
            .expect("append writer should open");

        let error = writer.abort().expect_err("injected append flush must fail abort");
        assert_eq!(LocalFileOperation::Abort, error.operation());
    });
}
