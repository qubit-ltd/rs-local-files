// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

#[cfg(not(windows))]
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::io::IoSlice;
#[cfg(windows)]
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;
use std::path::PathBuf;
#[cfg(not(windows))]
use std::process::Command;

use qubit_io::Output;
use qubit_local_files::LocalFileSystem;
#[cfg(feature = "test-support")]
use qubit_local_files::error::LocalFileEffectState;
use qubit_local_files::error::LocalFileErrorKind;
#[cfg(feature = "test-support")]
use qubit_local_files::error::LocalFileOperation;
use qubit_local_files::error::LocalPersistErrorParts;
use qubit_local_files::options::LocalPersistOptions;
#[cfg(windows)]
use qubit_local_files::options::LocalSealOptions;
use qubit_local_files::options::LocalTempFileOptions;
#[cfg(feature = "test-support")]
use qubit_local_files::outcome::LocalPersistCleanupState;
use qubit_local_files::outcome::LocalPersistFailureState;
use qubit_local_files::outcome::LocalPersistMethod;
use qubit_local_files::outcome::LocalPersistStage;
use qubit_local_files::outcome::LocalTempSourceState;
use qubit_local_files::policy::LocalDurabilityRequirement;
#[cfg(windows)]
use qubit_local_files::policy::LocalPrivacyRequirement;
#[cfg(feature = "test-support")]
use qubit_local_files::test_support::install_test_fault;
use tempfile::tempdir;

#[cfg(feature = "test-support")]
#[test]
fn test_temp_file_persist_reports_created_parent_effect_after_install_fault() {
    for rooted in [false, true] {
        let directory = tempdir().expect("fixture should exist");
        let filesystem = if rooted {
            LocalFileSystem::rooted(directory.path())
        } else {
            LocalFileSystem::host()
        }
        .expect("filesystem should open");
        let temporary = filesystem.create_temp_file().expect("temporary file should be created");
        let target = if rooted {
            PathBuf::from("/parent/target")
        } else {
            directory.path().join("parent/target")
        };
        let _fault = install_test_fault("temp-persist-install").expect("persist fault should install");

        let failure = temporary
            .persist_with(&target, LocalPersistOptions::new().with_create_parent())
            .expect_err("injected install fault should fail");

        assert_eq!(LocalPersistFailureState::NotPublished, failure.state());
        assert_eq!(
            Some(LocalFileEffectState::PartiallyApplied),
            failure.error().effect_state()
        );
        assert!(directory.path().join("parent").is_dir());
        assert!(!directory.path().join("parent/target").exists());
    }
}

fn rooted_host_path(root: &Path, virtual_path: &Path) -> PathBuf {
    root.join(
        virtual_path
            .strip_prefix(Path::new(std::path::MAIN_SEPARATOR_STR))
            .expect("Rooted public paths are virtual absolute"),
    )
}

#[cfg(feature = "test-support")]
fn run_in_test_fault_process<F>(_test_name: &str, fault: &str, action: F)
where
    F: FnOnce(),
{
    let _fault = install_test_fault(fault).expect("test fault controller should install");
    action();
}

/// Runs a current-directory failure scenario in a child process so changing
/// the process directory cannot affect concurrent tests.
#[cfg(not(windows))]
fn run_in_deleted_current_directory_process(test_name: &str, action: impl FnOnce()) {
    const CHILD_ENV: &str = "QUBIT_LOCAL_FILES_DELETED_CWD_TEST";
    if env::var_os(CHILD_ENV).is_some() {
        action();
        return;
    }

    let executable = env::current_exe().expect("test executable should be available");
    let status = Command::new(executable)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .env(CHILD_ENV, "1")
        .status()
        .expect("deleted-current-directory child should launch");
    assert!(status.success(), "deleted-current-directory child should pass");
}

/// Verifies closing file I/O does not release the retained persistence
/// responsibility.
#[test]
fn test_local_temp_file_close_retains_path_and_persist_responsibility() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("persisted");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();

    temporary.close();

    assert_eq!(path, temporary.path());
    assert_eq!(
        ErrorKind::BrokenPipe,
        temporary
            .seek(SeekFrom::Start(0))
            .expect_err("closed file should reject seeks")
            .kind()
    );
    let outcome = temporary.persist(&target).expect("closed file should persist");
    assert_eq!(target, outcome.path());
    assert!(target.exists());
}

/// Debug output reports useful lifecycle state without disclosing the host
/// path.
#[test]
fn test_local_temp_file_debug_redacts_native_path_and_reports_state() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");

    let debug = format!("{temporary:?}");
    assert!(debug.contains("LocalTempFile"));
    assert!(debug.contains("handle_open: true"));
    assert!(!debug.contains(&parent.path().to_string_lossy().to_string()));

    temporary.cleanup().expect("temporary file should be cleaned up");
}

/// Verifies explicit options create a missing host temporary-file parent.
#[test]
fn test_local_temp_file_create_parent_creates_missing_host_parent() {
    let root = tempdir().expect("temporary root should be created");
    let parent = root.path().join("missing").join("parent");

    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(&parent).with_create_parent())
        .expect("explicit parent creation should create the temporary parent");

    assert!(parent.is_dir());
    drop(temporary);
}

/// Verifies closed temporary-file handles report the stream-closure error.
#[test]
fn test_local_temp_file_closed_handle_reports_broken_pipe() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");

    temporary.close();

    let error = temporary
        .as_file_mut()
        .expect_err("closed temporary file must reject handle access");
    assert_eq!(ErrorKind::BrokenPipe, error.kind());
}

/// Verifies keeping a temporary file retains its contents after its guard is
/// consumed and disables cleanup for the generated sandbox.
#[test]
fn test_local_temp_file_keep_retains_contents_after_guard_is_consumed() {
    let parent = tempdir().expect("temporary parent should be created");
    let path = {
        let mut temporary = LocalFileSystem::host()
            .expect("Host filesystem should open")
            .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
            .expect("temporary file should be created");
        Output::write_fully(&mut temporary, b"payload").expect("temporary file should accept bytes");
        let outcome = temporary.keep().expect("temporary file should publish");
        assert!(!outcome.durable());
        outcome.into_parts().0
    };

    assert_eq!(
        b"payload",
        fs::read(&path)
            .expect("kept temporary file should remain readable")
            .as_slice()
    );
    fs::remove_file(&path).expect("kept temporary file should be removable");
    fs::remove_dir(
        path.parent()
            .expect("kept temporary file should retain its sandbox parent"),
    )
    .expect("empty temporary sandbox should be removable");
}

#[test]
fn test_local_temp_file_output_unchecked_writes_the_requested_range() {
    let parent = tempdir().expect("temporary parent should be created");
    let filesystem = LocalFileSystem::host().expect("Host filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    // SAFETY: `6..13` is a valid range in the 13-byte input slice.
    let written = unsafe { Output::write_unchecked(&mut temporary, b"prefixpayload", 6, 7) }
        .expect("temporary output should accept the selected range");
    assert_eq!(7, written);
    let path = temporary
        .keep()
        .expect("temporary file should be retained")
        .into_parts()
        .0;

    assert_eq!(
        b"payload",
        fs::read(&path).expect("kept file should be readable").as_slice()
    );
    fs::remove_file(path).expect("kept file should be removable");
}

/// Verifies a generated keep collision preserves the guard for a later retry.
#[test]
fn test_local_temp_file_keep_conflict_retains_resource_for_retry() {
    let parent = tempdir().expect("temporary parent should be created");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let source = temporary.path().to_path_buf();
    let target = source
        .parent()
        .and_then(Path::parent)
        .expect("temporary resource should have a publication parent")
        .join(source.file_name().expect("temporary resource should have a name"));
    fs::write(&target, b"existing").expect("generated target should be reservable");

    let error = temporary
        .keep()
        .expect_err("occupied generated target should reject keep");
    assert_eq!(LocalPersistFailureState::NotPublished, error.state());
    let LocalPersistErrorParts {
        resource: temporary,
        requested_target: requested,
        resolved_target: resolved,
        ..
    } = error.into_parts();
    assert_eq!(target, requested);
    assert_eq!(Some(target.clone()), resolved);

    fs::remove_file(&target).expect("fixture collision should be removable");
    let outcome = temporary.keep().expect("retained temporary file should retry keep");
    assert_eq!(&target, outcome.path());
    fs::remove_file(target).expect("published fixture should be removable");
}

/// Verifies a temporary file is isolated in a private cleanup sandbox.
#[cfg(not(windows))]
#[test]
fn test_local_temp_file_uses_private_cleanup_sandbox() {
    let parent = tempdir().expect("temporary parent should be created");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let resource_path = temporary.path().to_path_buf();
    let sandbox = resource_path
        .parent()
        .expect("temporary file should have a sandbox parent")
        .to_path_buf();

    let canonical_parent = fs::canonicalize(parent.path()).expect("temporary parent should canonicalize");
    assert!(resource_path.starts_with(&canonical_parent));
    assert_ne!(sandbox, canonical_parent);
    assert!(sandbox.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            0o700,
            fs::metadata(&sandbox)
                .expect("sandbox metadata should be readable")
                .permissions()
                .mode()
                & 0o777
        );
    }

    drop(temporary);
    assert!(!sandbox.exists());
}

/// Verifies detailed persistence reports the actual atomic rename outcome.
#[test]
fn test_local_temp_file_persist_reports_atomic_rename() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("persisted");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");

    let outcome = temporary
        .persist_with(&target, LocalPersistOptions::new())
        .expect("temporary file should persist");

    assert_eq!(target, outcome.path());
    assert!(outcome.atomic());
    assert!(!outcome.durable());
    assert_eq!(LocalPersistMethod::AtomicRename, outcome.method());
}

/// Verifies Unix Host persistence synchronizes file contents and destination
/// publication when durability is required.
#[cfg(unix)]
#[test]
fn test_local_temp_file_persist_reports_required_host_durability() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("durable").join("persisted");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    Output::write_fully(&mut temporary, b"durable payload").expect("temporary file should be writable");

    let outcome = temporary
        .persist_with(
            &target,
            LocalPersistOptions::new()
                .with_create_parent()
                .with_durability(LocalDurabilityRequirement::Required),
        )
        .expect("required durable persistence should succeed on Unix");

    assert!(outcome.durable());
    assert_eq!(
        b"durable payload".as_slice(),
        fs::read(target).expect("published target should be readable"),
    );
}

/// Verifies Required-private Host temporary files support synchronous I/O and
/// retain their identity through sealing.
#[cfg(windows)]
#[test]
fn test_required_private_windows_host_io_contract() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(parent.path())
                .with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect("Required-private Host temporary file should be created");
    let path = temporary.path().to_path_buf();

    Output::write_fully(&mut temporary, b"abc").expect("first segment should be written");
    Output::write_fully(&mut temporary, b"def").expect("second segment should be written");
    temporary
        .seek(SeekFrom::Start(2))
        .expect("temporary file should seek to the overwrite position");
    Output::write_fully(&mut temporary, b"XY").expect("overwrite segment should be written");
    Output::flush(&mut temporary).expect("temporary file should flush");

    let file = temporary
        .as_file_mut()
        .expect("retained file handle should be available");
    file.seek(SeekFrom::Start(0)).expect("retained handle should seek");
    let mut contents = [0; 6];
    file.read_exact(&mut contents).expect("retained handle should read");
    assert_eq!(&contents, b"abXYef");

    let sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Host temporary file should seal");
    assert!(
        sealed
            .observation()
            .expect("sealed file identity should be observable")
            .identity()
            .is_some(),
        "sealed Host file should retain a native identity"
    );
    let mut sealed = sealed;
    let sandbox = path
        .parent()
        .expect("Host temporary file should have a sandbox")
        .to_path_buf();
    assert!(
        fs::metadata(&path)
            .expect("sealed Host file metadata should be available")
            .permissions()
            .readonly(),
        "Required-private seal should expose the native read-only bit"
    );
    sealed.cleanup().expect("sealed Host file should clean up");
    assert!(!path.exists());
    assert!(!sandbox.exists());
}

/// Verifies PlatformDefault Host cleanup removes its sealed read-only file and
/// sandbox.
#[cfg(windows)]
#[test]
fn test_windows_sealed_cleanup_platform_default_host() {
    let parent = tempdir().expect("Host fixture should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(parent.path())
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Host temporary file should be created");
    let path = temporary.path().to_path_buf();
    Output::write_fully(&mut temporary, b"sealed payload").expect("Host temporary file should accept bytes");

    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("PlatformDefault Host temporary file should seal");
    let sandbox = path.parent().expect("Host file should have a sandbox").to_path_buf();
    assert!(
        fs::metadata(&path)
            .expect("sealed Host file metadata should be available")
            .permissions()
            .readonly(),
        "sealed Host file should expose the native read-only bit"
    );

    sealed
        .cleanup()
        .expect("PlatformDefault Host sealed cleanup should succeed");

    assert!(!path.exists(), "sealed Host file should be removed");
    assert!(!sandbox.exists(), "sealed Host file sandbox should be removed");
}

/// Verifies dropping a PlatformDefault Host owner removes its sealed read-only
/// file and sandbox.
#[cfg(windows)]
#[test]
fn test_windows_sealed_cleanup_drop_removes_host_entry() {
    let parent = tempdir().expect("Host fixture should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(parent.path())
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Host temporary file should be created");
    let path = temporary.path().to_path_buf();
    Output::write_fully(&mut temporary, b"sealed payload").expect("Host temporary file should accept bytes");
    let sandbox = path.parent().expect("Host file should have a sandbox").to_path_buf();
    let sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("PlatformDefault Host temporary file should seal");
    assert!(
        fs::metadata(&path)
            .expect("sealed Host file metadata should be available")
            .permissions()
            .readonly(),
        "sealed Host file should expose the native read-only bit"
    );

    drop(sealed);

    assert!(!path.exists(), "drop should remove the Host entry");
    assert!(!sandbox.exists(), "drop should remove the Host sandbox");
}

/// Verifies Host cleanup preserves a replacement entry at the temporary path.
#[cfg(windows)]
#[test]
fn test_windows_sealed_cleanup_host_rejects_replacement() {
    let parent = tempdir().expect("Host fixture should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(parent.path())
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Host temporary file should be created");
    let path = temporary.path().to_path_buf();
    Output::write_fully(&mut temporary, b"owned payload").expect("Host temporary file should accept bytes");
    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Host temporary file should seal");
    let displaced = path.with_extension("displaced");
    fs::rename(&path, &displaced).expect("owned Host file should be moved aside");
    fs::write(&path, b"replacement").expect("replacement should occupy the original path");

    let error = sealed
        .cleanup()
        .expect_err("Host cleanup must reject a replacement entry");

    assert_eq!(LocalFileErrorKind::InvalidPath, error.kind());
    assert_eq!(
        b"replacement",
        fs::read(&path).expect("replacement should remain").as_slice()
    );
    assert!(displaced.exists(), "the displaced owned file should remain");
}

/// Verifies Required-private Rooted temporary files support synchronous I/O
/// and retain their identity through sealing.
#[cfg(windows)]
#[test]
fn test_required_private_windows_rooted_io_contract() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect("Required-private Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);

    Output::write_fully(&mut temporary, b"abc").expect("first segment should be written");
    Output::write_fully(&mut temporary, b"def").expect("second segment should be written");
    temporary
        .seek(SeekFrom::Start(2))
        .expect("temporary file should seek to the overwrite position");
    Output::write_fully(&mut temporary, b"XY").expect("overwrite segment should be written");
    Output::flush(&mut temporary).expect("temporary file should flush");

    let file = temporary
        .as_file_mut()
        .expect("retained file handle should be available");
    file.seek(SeekFrom::Start(0)).expect("retained handle should seek");
    let mut contents = [0; 6];
    file.read_exact(&mut contents).expect("retained handle should read");
    assert_eq!(&contents, b"abXYef");

    let sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Rooted temporary file should seal");
    assert!(
        sealed
            .observation()
            .expect("sealed file identity should be observable")
            .identity()
            .is_some(),
        "sealed Rooted file should retain a native identity"
    );
    let mut sealed = sealed;
    sealed.cleanup().expect("sealed Rooted file should clean up");
    assert!(!native_path.exists());
}

/// Verifies PlatformDefault Rooted sealed cleanup removes the file and sandbox.
#[cfg(windows)]
#[test]
fn test_windows_sealed_cleanup_platform_default_rooted() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);
    Output::write_fully(&mut temporary, b"sealed payload").expect("Rooted temporary file should accept bytes");

    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("PlatformDefault Rooted temporary file should seal");
    let sandbox = native_path
        .parent()
        .expect("Rooted temporary file should have a sandbox");
    sealed
        .cleanup()
        .expect("PlatformDefault Rooted sealed file should clean up");

    assert!(!native_path.exists(), "sealed file should be removed");
    assert!(!sandbox.exists(), "sealed file sandbox should be removed");
}

/// Verifies Required-private Rooted sealing and cleanup complete end to end.
#[cfg(windows)]
#[test]
fn test_windows_sealed_cleanup_required_private_rooted() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::Required),
        )
        .expect("Required-private Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);
    Output::write_fully(&mut temporary, b"sealed payload").expect("Rooted temporary file should accept bytes");

    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Required-private Rooted temporary file should seal");
    let sandbox = native_path
        .parent()
        .expect("Rooted temporary file should have a sandbox");
    sealed
        .cleanup()
        .expect("Required-private Rooted sealed file should clean up");

    assert!(!native_path.exists(), "sealed file should be removed");
    assert!(!sandbox.exists(), "sealed file sandbox should be removed");
}

/// Verifies a sealed Rooted owner can retry sandbox cleanup after its file is
/// removed.
#[cfg(all(windows, feature = "test-support"))]
#[test]
fn test_windows_sealed_cleanup_retries_sandbox_removal() {
    run_in_test_fault_process(
        "test_windows_sealed_cleanup_retries_sandbox_removal",
        "temp-file-sandbox-remove",
        || {
            let root = tempdir().expect("Rooted fixture should be created");
            let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
            let mut temporary = filesystem
                .create_temp_file_with_options(
                    &LocalTempFileOptions::new()
                        .with_parent(Path::new("/"))
                        .with_privacy(LocalPrivacyRequirement::PlatformDefault),
                )
                .expect("PlatformDefault Rooted temporary file should be created");
            let virtual_path = temporary.path().to_path_buf();
            let native_path = rooted_host_path(root.path(), &virtual_path);
            Output::write_fully(&mut temporary, b"sealed payload").expect("Rooted temporary file should accept bytes");
            let mut sealed = temporary
                .seal_with_options(&LocalSealOptions::new())
                .expect("Rooted temporary file should seal");
            let sandbox = native_path
                .parent()
                .expect("Rooted temporary file should have a sandbox")
                .to_path_buf();

            let error = sealed
                .cleanup()
                .expect_err("the injected sandbox cleanup failure should be reported");
            assert_eq!(LocalFileOperation::Cleanup, error.operation());
            assert!(!native_path.exists(), "owned file deletion should have completed");
            assert!(sandbox.exists(), "failed sandbox cleanup should remain retryable");

            sealed.cleanup().expect("sandbox cleanup should be retryable");
            assert!(!sandbox.exists(), "retry should remove the sandbox");
        },
    );
}

/// Verifies dropping a sealed Rooted owner removes its owned read-only entry.
#[cfg(windows)]
#[test]
fn test_windows_sealed_cleanup_drop_removes_owned_entry() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);
    Output::write_fully(&mut temporary, b"sealed payload").expect("Rooted temporary file should accept bytes");
    let sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Rooted temporary file should seal");
    assert!(
        fs::metadata(&native_path)
            .expect("sealed file metadata should be available")
            .permissions()
            .readonly(),
        "sealed file should expose the native read-only bit"
    );

    drop(sealed);

    assert!(!native_path.exists(), "drop should remove the owned entry");
    assert!(
        !native_path
            .parent()
            .expect("Rooted temporary file should have a sandbox")
            .exists(),
        "drop should remove the empty sandbox"
    );
}

/// Verifies sealed Rooted cleanup preserves a replacement entry.
#[cfg(windows)]
#[test]
fn test_windows_sealed_cleanup_rejects_replacement() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);
    Output::write_fully(&mut temporary, b"owned payload").expect("Rooted temporary file should accept bytes");
    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Rooted temporary file should seal");
    let original = root.path().join("original-sealed-file");
    fs::rename(&native_path, &original).expect("owned file should be moved aside");
    fs::write(&native_path, b"replacement").expect("replacement file should occupy the original name");

    let error = sealed
        .cleanup()
        .expect_err("sealed cleanup must reject a replacement entry");
    assert_eq!(LocalFileErrorKind::InvalidPath, error.kind());
    assert_eq!(
        b"replacement",
        fs::read(&native_path)
            .expect("replacement entry should remain")
            .as_slice(),
    );
    assert!(original.exists(), "the displaced owned file should remain");
}

/// Verifies the compatibility deletion fallback restores attributes after a
/// failed delete and leaves the owned file available for retry.
#[cfg(all(windows, feature = "test-support"))]
#[test]
fn test_windows_sealed_cleanup_fallback_restores_attributes_and_retries() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);
    Output::write_fully(&mut temporary, b"sealed payload").expect("Rooted temporary file should accept bytes");
    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Rooted temporary file should seal");

    let error = {
        let _fault = install_test_fault("rooted-owned-delete-fallback-delete-once")
            .expect("fallback delete fault should install");
        sealed.cleanup().expect_err("the injected fallback delete should fail")
    };

    assert_eq!(LocalFileErrorKind::Io, error.kind());
    assert!(
        native_path.exists(),
        "the owned entry should remain after failed deletion"
    );
    assert!(
        fs::metadata(&native_path)
            .expect("entry metadata should remain available")
            .permissions()
            .readonly(),
        "the original read-only attribute should be restored"
    );
    sealed.cleanup().expect("owned cleanup should be retryable");
    assert!(!native_path.exists(), "retry should remove the owned entry");
}

/// Verifies the compatibility deletion fallback removes an owned read-only
/// Rooted entry when extended disposition is unavailable.
#[cfg(all(windows, feature = "test-support"))]
#[test]
fn test_windows_sealed_cleanup_fallback_removes_read_only_entry() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);
    Output::write_fully(&mut temporary, b"sealed payload").expect("Rooted temporary file should accept bytes");
    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Rooted temporary file should seal");

    let _fault = install_test_fault("rooted-owned-delete-fallback-success")
        .expect("unsupported disposition fault should install");
    sealed
        .cleanup()
        .expect("read-only fallback should remove the owned file");
    assert!(!native_path.exists(), "fallback should remove the owned entry");
}

/// Verifies failure to restore attributes reports both the delete and restore
/// causes while preserving cleanup ownership for a later retry.
#[cfg(all(windows, feature = "test-support"))]
#[test]
fn test_windows_sealed_cleanup_fallback_reports_restore_failure_and_retries() {
    let root = tempdir().expect("Rooted fixture should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("/"))
                .with_privacy(LocalPrivacyRequirement::PlatformDefault),
        )
        .expect("PlatformDefault Rooted temporary file should be created");
    let virtual_path = temporary.path().to_path_buf();
    let native_path = rooted_host_path(root.path(), &virtual_path);
    Output::write_fully(&mut temporary, b"sealed payload").expect("Rooted temporary file should accept bytes");
    let mut sealed = temporary
        .seal_with_options(&LocalSealOptions::new())
        .expect("Rooted temporary file should seal");

    let error = {
        let _fault =
            install_test_fault("rooted-owned-delete-restore-fail").expect("fallback restore fault should install");
        sealed
            .cleanup()
            .expect_err("the injected fallback delete and restore should fail")
    };

    let message = error.to_string();
    assert!(
        message.contains("deletion failed"),
        "primary delete cause should be retained: {message}"
    );
    assert!(
        message.contains("restoring original file attributes failed"),
        "restore cause should be retained: {message}"
    );
    assert!(native_path.exists(), "the entry should remain available for retry");
    sealed
        .cleanup()
        .expect("cleanup should retry after the injected failure");
    assert!(!native_path.exists(), "retry should remove the owned entry");
}

/// Verifies Unix Rooted persistence implements the same durable publication
/// contract as Host persistence.
#[cfg(unix)]
#[test]
fn test_local_temp_file_persist_reports_required_rooted_durability() {
    let root = tempdir().expect("temporary root should be created");
    let filesystem = LocalFileSystem::rooted(root.path()).expect("Rooted filesystem should open");
    let mut temporary = filesystem
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(Path::new("scratch"))
                .with_create_parent(),
        )
        .expect("rooted temporary file should be created");
    Output::write_fully(&mut temporary, b"durable payload").expect("temporary file should be writable");

    let outcome = temporary
        .persist_with(
            Path::new("/published/nested/target"),
            LocalPersistOptions::new()
                .with_create_parent()
                .with_durability(LocalDurabilityRequirement::Required),
        )
        .expect("required rooted durable persistence should succeed on Unix");

    assert!(outcome.durable());
    assert_eq!(
        b"durable payload".as_slice(),
        fs::read(root.path().join("published/nested/target")).expect("published target should be readable"),
    );
}

/// Verifies preferred durability reports the synchronization actually
/// achieved by Unix persistence.
#[cfg(unix)]
#[test]
fn test_local_temp_file_persist_reports_preferred_durability() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("persisted");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");

    let outcome = temporary
        .persist_with(
            &target,
            LocalPersistOptions::new().with_durability(LocalDurabilityRequirement::Preferred),
        )
        .expect("preferred durable persistence should publish");

    assert!(outcome.durable());
}

/// Verifies platforms without the full persistence protocol reject a required
/// guarantee before changing namespace state.
#[cfg(not(unix))]
#[test]
fn test_local_temp_file_rejects_unsupported_required_durability() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("persisted");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let source = temporary.path().to_path_buf();

    let error = temporary
        .persist_with(
            &target,
            LocalPersistOptions::new().with_durability(LocalDurabilityRequirement::Required),
        )
        .expect_err("unsupported required durability should fail before publication");

    assert_eq!(LocalFileErrorKind::RequirementNotMet, error.kind());
    assert_eq!(LocalPersistFailureState::NotPublished, error.state());
    assert!(source.is_file());
    assert!(!target.exists());
}

/// Verifies required source synchronization fails before publication and
/// returns the still-owned temporary file.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_local_temp_file_required_source_sync_failure_is_not_published() {
    run_in_test_fault_process(
        "test_local_temp_file_required_source_sync_failure_is_not_published",
        "temp-file-source-sync",
        || {
            let parent = tempdir().expect("temporary parent should be created");
            let target = parent.path().join("persisted");
            let temporary = LocalFileSystem::host()
                .expect("Host filesystem should open")
                .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
                .expect("temporary file should be created");
            let source = temporary.path().to_path_buf();

            let error = temporary
                .persist_with(
                    &target,
                    LocalPersistOptions::new().with_durability(LocalDurabilityRequirement::Required),
                )
                .expect_err("injected source sync failure should reject persistence");

            assert_eq!(LocalPersistStage::SynchronizeSource, error.stage());
            assert_eq!(LocalPersistFailureState::NotPublished, error.state());
            assert!(source.is_file());
            assert!(!target.exists());
        },
    );
}

/// Published failure permits only sandbox cleanup and retains its snapshot
/// after resource mutation, through both Host and Rooted authorities.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_temp_published_failure_is_cleanup_only() {
    use LocalTempSourceState;
    for rooted in [false, true] {
        run_in_test_fault_process(
            "test_temp_published_failure_is_cleanup_only",
            "temp-file-parent-sync",
            || {
                let parent = tempdir().expect("create parent");
                let filesystem = if rooted {
                    LocalFileSystem::rooted(parent.path())
                } else {
                    LocalFileSystem::host()
                }
                .expect("open authority");
                let creation = if rooted {
                    Path::new(std::path::MAIN_SEPARATOR_STR)
                } else {
                    parent.path()
                };
                let resource = filesystem
                    .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(creation))
                    .expect("create source");
                let source = if rooted {
                    rooted_host_path(parent.path(), resource.path())
                } else {
                    resource.path().to_path_buf()
                };
                let sandbox = source.parent().expect("sandbox parent").to_path_buf();
                let target = creation.join("published");
                let error = resource
                    .persist_with(
                        &target,
                        LocalPersistOptions::new().with_durability(LocalDurabilityRequirement::Required),
                    )
                    .expect_err("inject destination sync failure");
                assert_eq!(error.stage(), LocalPersistStage::SynchronizeDestination);
                assert_eq!(error.state(), LocalPersistFailureState::Published);
                assert_eq!(Some(LocalFileEffectState::Applied), error.error().effect_state());
                assert_eq!(error.source_state(), LocalTempSourceState::CleanupRequired);
                assert!(!source.exists());
                assert!(sandbox.is_dir());
                assert!(parent.path().join("published").is_file());
                let error = error
                    .into_parts()
                    .resource
                    .persist(Path::new(""))
                    .expect_err("cleanup-only rejects retry first");
                assert_eq!(error.state(), LocalPersistFailureState::NotPublished);
                assert_eq!(error.source_state(), LocalTempSourceState::CleanupRequired);
                assert_eq!(error.stage(), LocalPersistStage::InstallDestination);
                let mut error = error
                    .into_parts()
                    .resource
                    .keep()
                    .expect_err("cleanup-only rejects keep");
                assert_eq!(error.state(), LocalPersistFailureState::NotPublished);
                assert_eq!(error.source_state(), LocalTempSourceState::CleanupRequired);
                error.resource_mut().cleanup().expect("remove residual sandbox");
                assert_eq!(error.resource().source_state(), LocalTempSourceState::Released);
                assert_eq!(error.source_state(), LocalTempSourceState::CleanupRequired);
                assert!(!sandbox.exists());
                drop(error);
                assert!(parent.path().join("published").is_file());
            },
        );
    }
}

/// Verifies a relative temporary parent remains bound after the current
/// directory changes.
#[cfg(not(windows))]
#[test]
fn test_local_temp_file_relative_parent_remains_bound_after_current_directory_change() {
    const TEST_NAME: &str = "test_local_temp_file_relative_parent_remains_bound_after_current_directory_change";
    run_in_deleted_current_directory_process(TEST_NAME, || {
        let creation = tempdir().expect("creation directory should be created");
        let later = tempdir().expect("later directory should be created");
        let original = env::current_dir().expect("original current directory should be available");
        env::set_current_dir(creation.path()).expect("creation directory should become current");

        let mut temporary = LocalFileSystem::host()
            .expect("Host filesystem should open")
            .create_temp_file_with_options(
                &LocalTempFileOptions::new()
                    .with_parent(Path::new("temporary"))
                    .with_create_parent(),
            )
            .expect("temporary file should be created");
        let path = temporary.path().to_path_buf();

        assert!(path.is_absolute());
        assert!(path.starts_with(fs::canonicalize(creation.path()).expect("creation directory should canonicalize")));
        env::set_current_dir(later.path()).expect("later directory should become current");
        temporary.cleanup().expect("bound temporary file should clean up");
        assert!(!path.exists());

        env::set_current_dir(original).expect("original current directory should be restored");
    });
}

/// Verifies temporary-file creation rejects a zero collision-retry budget
/// before creating a parent entry.
#[test]
fn test_local_temp_file_rejects_zero_creation_attempts() {
    let parent = tempdir().expect("temporary parent should be created");
    let error = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(
            &LocalTempFileOptions::new()
                .with_parent(parent.path())
                .with_max_attempts(0),
        )
        .expect_err("zero creation attempts must be rejected");

    assert_eq!(LocalFileErrorKind::InvalidOptions, error.kind());
}

/// Verifies open temporary files implement the ordinary seekable write stream
/// contract before their handles are closed.
#[test]
fn test_local_temp_file_reads_back_written_content_before_cleanup() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();

    let written = temporary
        .write_vectored(&[IoSlice::new(b"pay"), IoSlice::new(b"load")])
        .expect("temporary file should accept vectored bytes");
    assert!((1..=7).contains(&written));
    Output::write_fully(&mut temporary, &b"payload"[written..]).expect("remaining bytes should be accepted");
    let offset = temporary
        .stream_position()
        .expect("temporary file should report its current offset");
    temporary.flush().expect("temporary file should flush its bytes");

    assert_eq!(7, offset);
    assert_eq!(
        b"payload",
        fs::read(&path).expect("temporary path should read").as_slice()
    );
    temporary.cleanup().expect("temporary file should be removed");
    assert!(!path.exists());
}

/// Verifies vectored temporary-file writes preserve the order of their buffers.
#[test]
fn test_local_temp_file_vectored_write_preserves_ordered_prefix() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();
    let buffers = [IoSlice::new(b"first"), IoSlice::new(b"-"), IoSlice::new(b"last")];
    let expected = b"first-last";

    let written = temporary
        .write_vectored(&buffers)
        .expect("temporary file should accept vectored bytes");

    assert!(written <= expected.len());
    assert_eq!(
        &expected[..written],
        fs::read(&path).expect("temporary output should read").as_slice()
    );
    temporary.cleanup().expect("temporary file should clean up");
}

/// Verifies empty vectored buffers write zero bytes while still validating
/// that the temporary-file handle remains open.
#[test]
fn test_local_temp_file_vectored_write_empty_buffers_and_closed_state() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();

    assert_eq!(
        0,
        temporary.write_vectored(&[]).expect("empty buffer list should succeed")
    );
    let written = temporary
        .write_vectored(&[IoSlice::new(b""), IoSlice::new(b"data"), IoSlice::new(b"")])
        .expect("mixed empty and nonempty buffers should write successfully");
    assert!(written > 0 && written <= b"data".len());
    assert_eq!(
        &b"data"[..written],
        fs::read(&path).expect("temporary output should read").as_slice()
    );

    temporary.close();
    assert_eq!(
        ErrorKind::BrokenPipe,
        temporary
            .write_vectored(&[])
            .expect_err("closed handle must reject even an empty vectored write")
            .kind()
    );
}

/// Verifies vectored writes are rejected after source replacement has made
/// the retained temporary-file authority indeterminate.
#[test]
fn test_local_temp_file_vectored_write_rejects_indeterminate_source() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("published");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();
    let original = parent.path().join("original");
    fs::rename(&path, &original).expect("fixture should retain original temporary file");
    fs::write(&path, b"replacement").expect("fixture should replace temporary path");

    let error = temporary
        .persist(&target)
        .expect_err("persistence must detect the replaced source");
    let LocalPersistErrorParts {
        resource: mut temporary,
        ..
    } = error.into_parts();
    assert_eq!(LocalTempSourceState::Indeterminate, temporary.source_state());
    assert_eq!(
        ErrorKind::InvalidInput,
        temporary
            .write_vectored(&[IoSlice::new(b"must not write")])
            .expect_err("indeterminate source must reject vectored writes")
            .kind()
    );

    drop(temporary);
    assert_eq!(
        b"replacement",
        fs::read(&path).expect("replacement should remain").as_slice()
    );
    fs::remove_file(path).expect("replacement fixture should be removed");
    fs::remove_file(original).expect("original fixture should be removed");
}

/// Verifies mutable native-file access remains available until an explicit
/// close and writes through the temporary-file guard.
#[test]
fn test_local_temp_file_exposes_mutable_open_file_handle() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();

    temporary
        .as_file_mut()
        .expect("open temporary file should expose its native handle")
        .write_fully(b"payload")
        .expect("native handle should write through the guard");
    temporary
        .flush()
        .expect("temporary file should flush native-handle writes");

    assert_eq!(
        b"payload",
        fs::read(&path).expect("temporary path should read").as_slice()
    );
    temporary.cleanup().expect("temporary file should clean up");
}

/// Verifies parent preparation failures retain a cleanup-safe temporary file.
#[test]
fn test_local_temp_file_persist_rejects_non_directory_parent_and_retains_cleanup() {
    let parent = tempdir().expect("temporary parent should be created");
    let blocked_parent = parent.path().join("blocked");
    fs::write(&blocked_parent, b"not a directory").expect("blocked parent fixture should be written");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let source = temporary.path().to_path_buf();

    let error = temporary
        .persist(blocked_parent.join("target"))
        .expect_err("a file cannot serve as a target parent");
    let LocalPersistErrorParts {
        error: _io,
        resource: mut temporary,
        requested_target: _requested,
        resolved_target: _resolved,
        stage: _stage,
        ..
    } = error.into_parts();
    temporary
        .cleanup()
        .expect("parent preparation failure must retain cleanup authority");

    assert!(!source.exists());
}

/// Verifies a known host type conflict preserves cleanup ownership.
#[cfg(not(windows))]
#[test]
fn test_local_temp_file_known_persist_conflict_retains_cleanup() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("target-directory");
    fs::create_dir(&target).expect("target directory fixture should exist");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let source = temporary.path().to_path_buf();

    let error = temporary
        .persist_with(&target, LocalPersistOptions::new().with_overwrite())
        .expect_err("a file cannot replace a directory");
    assert_eq!(LocalPersistFailureState::NotPublished, error.state());
    let LocalPersistErrorParts {
        error: _io,
        resource: mut temporary,
        requested_target: _requested,
        resolved_target: _resolved,
        stage: _stage,
        ..
    } = error.into_parts();
    temporary
        .cleanup()
        .expect("known type conflicts must retain cleanup authority");

    assert!(!source.exists());
}

/// Verifies a native persistence-install failure records indeterminate state.
#[cfg(feature = "test-support")]
#[test]
fn test_local_temp_file_persist_reports_indeterminate_install() {
    const TEST_NAME: &str = "test_local_temp_file_persist_reports_indeterminate_install";
    const TEST_FAULT_ENV: &str = "QUBIT_LOCAL_FILES_TEST_FAULT";
    const TEST_FAULT_CHILD_ENV: &str = "QUBIT_LOCAL_FILES_TEST_FAULT_CHILD";
    if std::env::var_os(TEST_FAULT_CHILD_ENV).is_some()
        && std::env::var_os(TEST_FAULT_ENV)
            .is_none_or(|selected| selected != std::ffi::OsStr::new("persist-install-indeterminate"))
    {
        return;
    }
    if std::env::var_os(TEST_FAULT_ENV)
        .is_none_or(|selected| selected != std::ffi::OsStr::new("persist-install-indeterminate"))
    {
        let status = std::process::Command::new(std::env::current_exe().expect("test executable should be available"))
            .arg("--exact")
            .arg(TEST_NAME)
            .arg("--nocapture")
            .env(TEST_FAULT_ENV, "persist-install-indeterminate")
            .env(TEST_FAULT_CHILD_ENV, "1")
            .status()
            .expect("test fault child should launch");
        assert!(status.success(), "test fault child should pass");
        return;
    }

    let _fault = install_test_fault("persist-install-indeterminate").expect("test fault controller should install");

    let parent = tempdir().expect("temporary parent should be created");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let target = parent.path().join("indeterminate-target");
    let error = temporary
        .persist(&target)
        .expect_err("injected install failure should be reported");
    assert_eq!(LocalPersistFailureState::Indeterminate, error.state());
    assert_eq!(Some(LocalFileEffectState::Indeterminate), error.error().effect_state());
}

/// Verifies a Rooted absolute persistence target is re-anchored at the virtual
/// root instead of being interpreted in the Host namespace.
#[test]
fn test_rooted_temp_file_reanchors_absolute_persist_target() {
    let parent = tempdir().expect("root parent should be created");
    let rooted = LocalFileSystem::rooted(parent.path()).expect("root authority should open");
    let temporary = rooted
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temporary file should be created");
    let outcome = temporary
        .persist(Path::new("/absolute-target"))
        .expect("rooted persistence should accept virtual absolute targets");

    assert_eq!(Path::new("/absolute-target"), outcome.path());
    assert!(parent.path().join("absolute-target").is_file());
}

/// Verifies rooted temporary-file overwrite persistence replaces the final
/// entry within the opened root.
#[cfg(not(windows))]
#[test]
fn test_rooted_temp_file_persist_with_overwrite_replaces_target() {
    let parent = tempdir().expect("root parent should be created");
    let rooted = LocalFileSystem::rooted(parent.path()).expect("root authority should open");
    fs::write(parent.path().join("target"), b"existing").expect("target fixture should be written");
    let mut temporary = rooted
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temporary file should be created");
    Output::write_fully(&mut temporary, b"replacement").expect("rooted temporary file should accept bytes");

    let persisted = temporary
        .persist_with(
            std::path::Path::new("/target"),
            LocalPersistOptions::new().with_overwrite(),
        )
        .expect("rooted overwrite should publish the temporary file");

    assert_eq!(std::path::Path::new("/target"), persisted.path());
    assert_eq!(
        b"replacement",
        fs::read(parent.path().join("target"))
            .expect("target should read")
            .as_slice(),
    );
}

/// Verifies rooted temporary files can publish to an absent namespace-absolute
/// target and release automatic cleanup after publication.
#[cfg(not(windows))]
#[test]
fn test_rooted_temp_file_persist_publishes_absent_target() {
    let parent = tempdir().expect("root parent should be created");
    let rooted = LocalFileSystem::rooted(parent.path()).expect("root authority should open");
    let mut temporary = rooted
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temporary file should be created");
    Output::write_fully(&mut temporary, b"payload").expect("rooted temporary file should accept bytes");
    let source = temporary.path().to_path_buf();

    let outcome = temporary
        .persist(std::path::Path::new("/published"))
        .expect("rooted temporary file should publish");
    assert_eq!(std::path::Path::new("/published"), outcome.path());
    assert!(!rooted_host_path(parent.path(), &source).exists());
    assert_eq!(
        b"payload",
        fs::read(parent.path().join("published"))
            .expect("published file should read")
            .as_slice(),
    );
}

/// Verifies rooted temporary-file cleanup removes the retained relative path.
#[test]
fn test_rooted_temp_file_cleanup_removes_entry() {
    let parent = tempdir().expect("root parent should be created");
    let rooted = LocalFileSystem::rooted(parent.path()).expect("root authority should open");
    let mut temporary = rooted
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temporary file should be created");
    let path = temporary.path().to_path_buf();

    temporary.cleanup().expect("rooted temporary file should clean up");

    assert!(!rooted_host_path(parent.path(), &path).exists());
}

/// Verifies rooted temporary files expose their stream, retain a relative
/// path when kept, and never remove a replacement that takes their name.
#[cfg(not(windows))]
#[test]
fn test_rooted_temp_file_stream_keep_and_cleanup_rejects_replacement() {
    let parent = tempdir().expect("root parent should be created");
    let rooted = LocalFileSystem::rooted(parent.path()).expect("root authority should open");
    let kept_path = {
        let mut temporary = rooted
            .create_temp_file_with_options(&LocalTempFileOptions::new())
            .expect("rooted temporary file should be created");
        let expected = b"rooted!";
        let accepted = temporary
            .write_vectored(&[IoSlice::new(b"root"), IoSlice::new(b"ed!")])
            .expect("rooted temporary file should accept vectored bytes");
        assert!(accepted > 0 && accepted <= expected.len());
        temporary
            .write_fully(&expected[accepted..])
            .expect("remaining rooted temporary bytes should be written");
        temporary.flush().expect("rooted temporary file should flush");
        temporary
            .seek(SeekFrom::Start(0))
            .expect("rooted temporary file should seek");
        assert!(
            temporary
                .as_file_mut()
                .expect("rooted temporary file should expose its stream")
                .metadata()
                .expect("rooted temporary stream metadata should read")
                .is_file(),
        );
        temporary
            .keep()
            .expect("rooted temporary file should publish")
            .into_parts()
            .0
    };
    assert_eq!(
        b"rooted!",
        fs::read(rooted_host_path(parent.path(), &kept_path))
            .expect("kept rooted temporary file should remain")
            .as_slice(),
    );
    fs::remove_file(rooted_host_path(parent.path(), &kept_path))
        .expect("kept rooted temporary file should be removable");

    let mut temporary = rooted
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("second rooted temporary file should be created");
    let path = temporary.path().to_path_buf();
    let original = parent.path().join("original");
    let host_path = rooted_host_path(parent.path(), &path);
    fs::rename(&host_path, &original).expect("original rooted temporary file should be retained");
    fs::write(&host_path, b"replacement").expect("replacement rooted file should be created");
    let error = temporary
        .cleanup()
        .expect_err("rooted cleanup must reject a replacement entry");
    assert_eq!(LocalFileErrorKind::InvalidPath, error.kind());
    assert_eq!(
        b"replacement",
        fs::read(&host_path)
            .expect("replacement rooted file should remain")
            .as_slice(),
    );
    fs::remove_file(&host_path).expect("replacement rooted file should be removable");
    fs::remove_file(original).expect("original rooted file should be removable");
}

/// Verifies rooted temporary files retain cleanup authority after a no-replace
/// conflict and reject lexical escape targets.
#[test]
fn test_rooted_temp_file_conflicts_and_invalid_targets_retain_cleanup() {
    let parent = tempdir().expect("root parent should be created");
    let rooted = LocalFileSystem::rooted(parent.path()).expect("root authority should open");
    fs::write(parent.path().join("occupied"), b"existing").expect("occupied target should be written");
    let temporary = rooted
        .create_temp_file_with_options(&LocalTempFileOptions::new())
        .expect("rooted temporary file should be created");
    let source = temporary.path().to_path_buf();

    let error = temporary
        .persist(std::path::Path::new("/occupied"))
        .expect_err("default persistence must retain an occupied target");
    let LocalPersistErrorParts {
        error: _io,
        resource: temporary,
        requested_target: _requested,
        resolved_target: resolved,
        stage: _stage,
        ..
    } = error.into_parts();
    assert_eq!(Some(std::path::Path::new("/occupied")), resolved.as_deref());

    let error = temporary
        .persist_at(Path::new("/"), Path::new("../escape"), LocalPersistOptions::new())
        .expect_err("rooted persistence must reject lexical escapes");
    let LocalPersistErrorParts {
        error: _io,
        resource: mut temporary,
        requested_target: _requested,
        resolved_target: resolved,
        stage: _stage,
        ..
    } = error.into_parts();
    assert_eq!(None, resolved);
    temporary
        .cleanup()
        .expect("conflicted rooted file should remain cleanup-safe");
    assert!(!rooted_host_path(parent.path(), &source).exists());
}

/// Verifies dropping an externally removed temporary file is best effort.
#[test]
fn test_local_temp_file_drop_tolerates_missing_entry() {
    let parent = tempdir().expect("temporary parent should be created");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();
    fs::remove_file(&path).expect("fixture should remove the temporary file");

    drop(temporary);

    assert!(!path.exists());
}

/// Verifies an absolute-parent Host temp file does not capture a PWD merely to
/// support a later relative persistence target.
#[cfg(not(windows))]
#[test]
fn test_local_temp_file_persist_reports_deleted_current_directory() {
    const TEST_NAME: &str = "test_local_temp_file_persist_reports_deleted_current_directory";
    run_in_deleted_current_directory_process(TEST_NAME, || {
        let original = env::current_dir().expect("original current directory should be available");
        let parent = tempdir().expect("temporary parent should be created");
        let cwd = parent.path().join("deleted-current-directory");
        fs::create_dir(&cwd).expect("current-directory fixture should exist");
        env::set_current_dir(&cwd).expect("current directory should change to the fixture");
        let temporary = LocalFileSystem::host()
            .expect("Host filesystem should open without capturing the fixture PWD")
            .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
            .expect("temporary file should be created");
        let source = temporary.path().to_path_buf();

        fs::remove_dir(&cwd).expect("current-directory fixture should be removed externally");
        let error = temporary
            .persist(std::path::Path::new("relative-target"))
            .expect_err("a relative target requires a creation-time PWD snapshot");
        env::set_current_dir(&original).expect("original current directory should be restored");

        let LocalPersistErrorParts {
            error: io,
            resource: mut temporary,
            requested_target: _requested,
            resolved_target: resolved,
            stage: _stage,
            ..
        } = error.into_parts();
        assert_eq!(LocalFileErrorKind::InvalidPath, io.kind());
        assert_eq!(None, resolved.as_deref());
        temporary
            .cleanup()
            .expect("target resolution failure should retain cleanup authority");
        assert!(!source.exists());
    });
}

/// Verifies keeping a temporary file disables its automatic cleanup.
#[test]
fn test_local_temp_file_keep_retains_path_after_drop() {
    let parent = tempdir().expect("temporary parent should be created");
    let path = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created")
        .keep()
        .expect("temporary file should publish")
        .into_parts()
        .0;

    assert!(path.exists());
    fs::remove_file(path).expect("kept fixture should be removed manually");
}

/// Verifies failed no-replace persistence preserves cleanup responsibility and
/// explicit replacement publishes the temporary content.
#[test]
fn test_local_temp_file_persist_respects_conflict_and_overwrite_policy() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("target");
    fs::write(&target, b"existing").expect("target fixture should exist");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    Output::write_fully(&mut temporary, b"replacement").expect("temporary file should accept bytes");

    let mut error = temporary
        .persist(&target)
        .expect_err("default persistence must not replace an existing file");
    assert_eq!(target, error.requested_target());
    assert_eq!(Some(target.as_path()), error.resolved_target());
    assert_eq!(LocalPersistStage::InstallDestination, error.stage());
    assert_eq!(LocalPersistFailureState::NotPublished, error.state());
    assert_eq!(LocalTempSourceState::Owned, error.source_state());
    assert_eq!(LocalFileErrorKind::AlreadyExists, error.kind());
    assert_eq!(LocalFileErrorKind::AlreadyExists, error.error().kind());
    assert_eq!(
        Some(ErrorKind::AlreadyExists),
        error.error().io_error().map(std::io::Error::kind)
    );
    assert!(std::error::Error::source(&error).is_some());
    let display = error.to_string();
    assert!(display.contains("InstallDestination"));
    let retained_path = error.resource().path().to_path_buf();
    assert_eq!(retained_path, error.resource_mut().path());
    assert!(retained_path.exists(), "failure should retain its retryable resource");
    let LocalPersistErrorParts {
        error: _io,
        resource: temporary,
        requested_target: _requested,
        resolved_target: _resolved,
        stage: _stage,
        ..
    } = error.into_parts();
    assert!(temporary.path().exists());

    let persisted = temporary
        .persist_with(&target, LocalPersistOptions::new().with_overwrite())
        .expect("explicit overwrite should publish the temporary file");
    assert_eq!(target, persisted.path());
    assert_eq!(
        b"replacement",
        fs::read(&target).expect("target should read").as_slice()
    );
}

/// Verifies closing a temporary file rejects further stream access while still
/// permitting cleanup.
#[test]
fn test_local_temp_file_close_rejects_stream_access_and_allows_cleanup() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();

    temporary.close();
    assert!(Output::write_fully(&mut temporary, b"unavailable").is_err());
    assert!(temporary.write_vectored(&[IoSlice::new(b"unavailable")]).is_err());
    assert!(temporary.flush().is_err());
    assert!(temporary.seek(SeekFrom::Start(0)).is_err());
    assert!(temporary.as_file_mut().is_err());
    temporary.cleanup().expect("closed temporary file should clean up");
    assert!(!path.exists());
}

/// Verifies a temporary file keeps its creation-parent snapshot through
/// cleanup.
#[test]
fn test_local_temp_file_creation_parent_and_source_state_track_lifecycle() {
    let parent = tempdir().expect("temporary parent should be created");
    let parent_path = fs::canonicalize(parent.path()).expect("temporary parent should canonicalize");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(&parent_path))
        .expect("temporary file should be created");

    assert_eq!(parent_path, temporary.creation_parent());
    assert!(temporary.path().starts_with(temporary.creation_parent()));
    assert_eq!(LocalTempSourceState::Owned, temporary.source_state());

    temporary.cleanup().expect("temporary file should clean up");
    assert_eq!(LocalTempSourceState::Released, temporary.source_state());
}

/// Verifies cleanup reports and retries a sandbox removal failure.
#[cfg(feature = "test-support")]
#[test]
fn test_local_temp_file_cleanup_reports_and_retries_sandbox_failure() {
    run_in_test_fault_process(
        "test_local_temp_file_cleanup_reports_and_retries_sandbox_failure",
        "temp-file-sandbox-remove",
        || {
            let parent = tempdir().expect("temporary parent should be created");
            let mut temporary = LocalFileSystem::host()
                .expect("Host filesystem should open")
                .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
                .expect("temporary file should be created");
            let resource = temporary.path().to_path_buf();
            let sandbox = resource
                .parent()
                .expect("temporary file should have a sandbox")
                .to_path_buf();

            let error = temporary.cleanup().expect_err("sandbox failure should be reported");
            assert_eq!(LocalFileOperation::Cleanup, error.operation());
            assert_eq!(
                Some(LocalFileEffectState::PartiallyApplied),
                error.effect_state(),
                "first cleanup removed the owned file before sandbox release failed",
            );
            assert!(!resource.exists());
            assert!(sandbox.exists());
            assert_eq!(temporary.source_state(), LocalTempSourceState::CleanupRequired);
            temporary.cleanup().expect("sandbox cleanup should be retryable");
            assert!(!sandbox.exists());
            assert_eq!(temporary.source_state(), LocalTempSourceState::Released);
        },
    );
}

/// Verifies Rooted cleanup reports and retries a sandbox release failure.
#[cfg(all(feature = "test-support", unix))]
#[test]
fn test_rooted_temp_file_cleanup_reports_and_retries_sandbox_failure() {
    run_in_test_fault_process(
        "test_rooted_temp_file_cleanup_reports_and_retries_sandbox_failure",
        "temp-file-sandbox-remove",
        || {
            let parent = tempdir().expect("temporary parent should be created");
            let filesystem = LocalFileSystem::rooted(parent.path()).expect("Rooted filesystem should open");
            let mut temporary = filesystem
                .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(Path::new("/")))
                .expect("Rooted temporary file should be created");
            let virtual_path = temporary.path().to_path_buf();
            let resource = parent.path().join(
                virtual_path
                    .strip_prefix(Path::new("/"))
                    .expect("Rooted path should be virtual absolute"),
            );
            let sandbox = resource
                .parent()
                .expect("temporary file should have a sandbox")
                .to_path_buf();

            let error = temporary.cleanup().expect_err("sandbox failure should be reported");
            assert_eq!(LocalFileOperation::Cleanup, error.operation());
            assert_eq!(
                Some(LocalFileEffectState::PartiallyApplied),
                error.effect_state(),
                "first cleanup removed the owned file before sandbox release failed",
            );
            assert!(!resource.exists());
            assert!(sandbox.exists());

            temporary.cleanup().expect("sandbox cleanup should succeed on retry");
            assert!(!sandbox.exists());
        },
    );
}

/// Verifies keep reports residual sandbox cleanup without losing publication.
#[cfg(feature = "test-support")]
#[test]
fn test_local_temp_file_keep_reports_residual_sandbox_cleanup() {
    run_in_test_fault_process(
        "test_local_temp_file_keep_reports_residual_sandbox_cleanup",
        "temp-file-sandbox-remove",
        || {
            let parent = tempdir().expect("temporary parent should be created");
            let outcome = LocalFileSystem::host()
                .expect("Host filesystem should open")
                .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
                .expect("temporary file should be created")
                .keep()
                .expect("publication should succeed despite sandbox cleanup failure");
            assert_eq!(LocalPersistCleanupState::ResidualSandbox, outcome.cleanup_state());
            assert!(outcome.cleanup_error().is_some());
            let (path, _) = outcome.into_parts();
            fs::remove_file(&path).expect("published file should remain removable");
        },
    );
}

/// Verifies cleanup rejects a path that no longer names the created entry.
///
/// This fixture installs a separately created replacement and therefore
/// verifies the ordinary distinct-identity case, not identity reuse.
#[test]
fn test_local_temp_file_cleanup_rejects_replaced_entry() {
    let parent = tempdir().expect("temporary parent should be created");
    let mut temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();
    let replacement = parent.path().join("replacement-file");
    fs::write(&replacement, b"restored").expect("replacement fixture should be created first");
    fs::remove_file(&path).expect("fixture should remove the temporary file");
    fs::rename(&replacement, &path).expect("fixture should atomically install the replacement");
    let error = temporary
        .cleanup()
        .expect_err("cleanup must reject the replacement entry");
    assert_eq!(LocalFileErrorKind::InvalidPath, error.kind());
    assert_eq!(fs::read(&path).expect("replacement must remain"), b"restored");
}

/// Verifies silent best-effort drop does not remove a different replacement.
#[test]
fn test_local_temp_file_drop_tolerates_replaced_directory() {
    let parent = tempdir().expect("temporary parent should be created");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();
    fs::remove_file(&path).expect("fixture should remove the temporary file");
    fs::create_dir(&path).expect("fixture should replace the file with a directory");

    drop(temporary);

    assert!(path.is_dir());
    fs::remove_dir(path).expect("replacement directory should be removed");
}

/// Verifies persistence never publishes a same-kind entry that replaced the
/// temporary file path after creation.
#[test]
fn test_local_temp_file_persist_rejects_replaced_file() {
    let parent = tempdir().expect("temporary parent should be created");
    let target = parent.path().join("persisted");
    let temporary = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(parent.path()))
        .expect("temporary file should be created");
    let path = temporary.path().to_path_buf();
    let original = parent.path().join("original");
    fs::rename(&path, &original).expect("fixture should retain the original temporary file");
    fs::write(&path, b"replacement").expect("fixture should replace the temporary file");

    let error = temporary
        .persist(&target)
        .expect_err("persistence must reject a replaced temporary file");
    assert_eq!(LocalPersistFailureState::NotPublished, error.state());
    let LocalPersistErrorParts {
        error: _io,
        resource: mut temporary,
        requested_target: _requested,
        resolved_target: _resolved,
        stage: _stage,
        ..
    } = error.into_parts();
    assert_eq!(LocalTempSourceState::Indeterminate, temporary.source_state());
    assert!(temporary.cleanup().is_err());
    drop(temporary);

    assert!(!target.exists());
    assert_eq!(
        b"replacement",
        fs::read(&path).expect("replacement should remain").as_slice()
    );
    fs::remove_file(path).expect("replacement fixture should be removed");
    fs::remove_file(original).expect("original fixture should be removed");
}
