// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::fs;
use std::io::Error;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::Path;
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::id;
use std::time::Duration;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::error::LocalResourceKind;
use qubit_local_files::options::LocalCopyConflictPolicy;
use qubit_local_files::options::LocalCopyOptions;
use qubit_local_files::options::LocalCopyTypeConflictPolicy;
use qubit_local_files::outcome::LocalCopyFailure;
use qubit_local_files::outcome::LocalCopyFailureState;
#[cfg(feature = "test-support")]
use qubit_local_files::test_support::install_test_fault;
use tempfile::TempDir;
use tempfile::tempdir;

#[derive(Clone, Copy, Debug)]
enum Backend {
    Host,
    Rooted,
}

impl Backend {
    fn all() -> [Self; 2] {
        [Self::Host, Self::Rooted]
    }
}

struct CopyFixture {
    _directory: TempDir,
    filesystem: LocalFileSystem,
    source: PathBuf,
    target: PathBuf,
}

fn copy_fixture(backend: Backend) -> CopyFixture {
    let directory = tempdir().expect("temporary directory should be created");
    let root = fs::canonicalize(directory.path()).expect("temporary root should canonicalize");
    let source = root.join("source");
    fs::create_dir(&source).expect("source directory should be created");
    fs::write(source.join("child"), b"payload").expect("source payload should be written");
    match backend {
        Backend::Host => CopyFixture {
            source,
            target: root.join("target"),
            filesystem: LocalFileSystem::host().expect("Host filesystem should open"),
            _directory: directory,
        },
        Backend::Rooted => CopyFixture {
            source: PathBuf::from("source"),
            target: PathBuf::from("target"),
            filesystem: LocalFileSystem::rooted(&root).expect("root authority should open"),
            _directory: directory,
        },
    }
}

fn assert_resource_limit(backend: Backend, options: LocalCopyOptions, resource: LocalResourceKind) -> LocalCopyFailure {
    let fixture = copy_fixture(backend);
    let failure = fixture
        .filesystem
        .copy_with_options(&fixture.source, &fixture.target, &options.with_tree_source())
        .expect_err("copy budget should reject the fixture");
    assert_eq!(
        LocalFileErrorKind::ResourceLimit,
        failure.error().kind(),
        "{backend:?} should report a resource limit",
    );
    assert_eq!(
        resource,
        failure
            .error()
            .resource_limit_error()
            .expect("copy budget facts should be retained")
            .resource(),
        "{backend:?} should retain the exhausted resource",
    );
    failure
}

#[test]
fn test_copy_budget_matrix_enforces_max_depth() {
    for backend in Backend::all() {
        let _ = assert_resource_limit(
            backend,
            LocalCopyOptions::new().with_max_depth(0),
            LocalResourceKind::Depth,
        );
    }
}

#[test]
fn test_copy_budget_matrix_enforces_max_entries() {
    for backend in Backend::all() {
        let _ = assert_resource_limit(
            backend,
            LocalCopyOptions::new().with_max_entries(0),
            LocalResourceKind::Entry,
        );
    }
}

#[test]
fn test_copy_entry_budget_counts_a_single_source_file() {
    for backend in Backend::all() {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("source"), b"payload").expect("source file should be written");
        let (filesystem, source, target) = match backend {
            Backend::Host => (
                LocalFileSystem::host().expect("Host filesystem should open"),
                directory.path().join("source"),
                directory.path().join("target"),
            ),
            Backend::Rooted => (
                LocalFileSystem::rooted(directory.path()).expect("root authority should open"),
                PathBuf::from("source"),
                PathBuf::from("target"),
            ),
        };

        let failure = filesystem
            .copy_with_options(&source, &target, &LocalCopyOptions::new().with_max_entries(0))
            .expect_err("a zero-entry budget must reject one source file");

        assert_eq!(LocalFileErrorKind::ResourceLimit, failure.error().kind());
        assert_eq!(
            Some(LocalResourceKind::Entry),
            failure.error().resource_limit_error().map(|error| error.resource()),
        );
        assert!(!directory.path().join("target").exists());
    }
}

#[test]
fn test_copy_budget_matrix_enforces_max_bytes() {
    for backend in Backend::all() {
        let failure = assert_resource_limit(
            backend,
            LocalCopyOptions::new().with_max_bytes(0),
            LocalResourceKind::CopiedBytes,
        );
        let facts = failure
            .error()
            .resource_limit_error()
            .expect("byte budget facts should be retained");
        assert_eq!(0, facts.limit());
        assert_eq!(0, facts.remaining());
        assert!(facts.requested() > 0);
    }
}

#[test]
fn test_rooted_replacement_tree_survives_copy_byte_budget_failure() {
    let directory = tempdir().expect("temporary directory should be created");
    let root = fs::canonicalize(directory.path()).expect("temporary root should canonicalize");
    fs::write(root.join("source"), b"replacement payload").expect("source should be written");
    fs::create_dir_all(root.join("target/first")).expect("target tree should be created");
    fs::write(root.join("target/first/entry"), b"original entry").expect("entry should be written");
    fs::write(root.join("target/second"), b"original second").expect("second should be written");
    let rooted = LocalFileSystem::rooted(&root).expect("root authority should open");

    let failure = rooted
        .copy_with_options(
            Path::new("source"),
            Path::new("target"),
            &LocalCopyOptions::new()
                .with_conflict(LocalCopyConflictPolicy::Overwrite)
                .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
                .with_max_bytes(0),
        )
        .expect_err("zero byte budget must fail before replacing the tree");

    assert_eq!(LocalFileErrorKind::ResourceLimit, failure.error().kind());
    assert_eq!(
        b"original entry",
        fs::read(directory.path().join("target/first/entry"))
            .unwrap()
            .as_slice()
    );
    assert_eq!(
        b"original second",
        fs::read(directory.path().join("target/second")).unwrap().as_slice()
    );
}

#[test]
fn test_copy_budget_matrix_enforces_max_open_directories() {
    for backend in Backend::all() {
        let _ = assert_resource_limit(
            backend,
            LocalCopyOptions::new().with_max_open_directories(0),
            LocalResourceKind::OpenDirectory,
        );
    }
}

#[test]
fn test_rooted_nested_copy_rejects_exhausted_directory_budget() {
    let fixture = copy_fixture(Backend::Rooted);
    let nested = fixture._directory.path().join("source/nested");
    fs::create_dir(&nested).expect("nested source");
    fs::write(nested.join("payload"), b"nested content").expect("nested payload");
    let options = LocalCopyOptions::new().with_tree_source().with_max_open_directories(1);
    let failure = fixture
        .filesystem
        .copy_with_options(&fixture.source, &fixture.target, &options)
        .expect_err("opening a child directory would exceed the root frame's permit");
    let limit = failure.error().resource_limit_error().expect("directory budget facts");
    assert_eq!(limit.resource(), LocalResourceKind::OpenDirectory);
    assert_eq!(limit.limit(), 1);
    assert_eq!(
        fs::read(nested.join("payload")).expect("preserved nested source"),
        b"nested content"
    );
}

#[test]
fn test_copy_budget_matrix_enforces_deadline() {
    for backend in Backend::all() {
        let fixture = copy_fixture(backend);
        let failure = fixture
            .filesystem
            .copy_with_options(
                &fixture.source,
                &fixture.target,
                &LocalCopyOptions::new().with_tree_source().with_deadline(Duration::ZERO),
            )
            .expect_err("an immediate copy deadline should expire");
        assert_eq!(LocalFileErrorKind::Io, failure.error().kind());
        assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
        assert_eq!(Some(ErrorKind::TimedOut), failure.error().io_error().map(Error::kind),);
    }
}

/// A raced parent is accepted, and later parents created by this copy are
/// tracked.
#[cfg(feature = "test-support")]
#[test]
fn test_host_copy_accepts_parent_created_after_preflight() {
    let directory = tempdir().expect("temporary directory should be created");
    let source = directory.path().join("source");
    fs::write(&source, b"payload").expect("source file should be written");
    let first_parent = directory.path().join("created");
    let second_parent = first_parent.join("nested");
    let destination = second_parent.join("target");
    let filesystem = LocalFileSystem::host().expect("Host filesystem should open");
    let _race = install_test_fault("host-copy-parent-created-after-preflight")
        .expect("external parent creation should be injected once");

    let outcome = filesystem
        .copy_with_options(&source, &destination, &LocalCopyOptions::new().with_create_parent())
        .expect("copy should accept the raced parent and create its remaining parent");

    assert_eq!(1, outcome.stats().files());
    assert!(first_parent.is_dir(), "the externally created parent should remain");
    assert!(second_parent.is_dir(), "the copy should create the next parent");
    assert_eq!(
        b"payload",
        fs::read(destination).expect("copied payload should read").as_slice()
    );
}

#[test]
fn test_copy_deadline_precedes_type_conflict_skip_outcomes() {
    for backend in Backend::all() {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("source"), b"payload").expect("source file should be written");
        fs::create_dir(directory.path().join("target")).expect("target directory should be created");
        let (filesystem, source, target) = match backend {
            Backend::Host => (
                LocalFileSystem::host().expect("Host filesystem should open"),
                directory.path().join("source"),
                directory.path().join("target"),
            ),
            Backend::Rooted => (
                LocalFileSystem::rooted(directory.path()).expect("root authority should open"),
                PathBuf::from("source"),
                PathBuf::from("target"),
            ),
        };

        let failure = filesystem
            .copy_with_options(
                &source,
                &target,
                &LocalCopyOptions::new()
                    .with_type_conflict(LocalCopyTypeConflictPolicy::Skip)
                    .with_deadline(Duration::ZERO),
            )
            .expect_err("an expired deadline must precede a skip outcome");

        assert_eq!(Some(ErrorKind::TimedOut), failure.error().io_error().map(Error::kind),);
    }
}

#[cfg(unix)]
#[test]
fn test_copy_deadline_applies_to_final_symlink_entries() {
    for backend in Backend::all() {
        let directory = tempdir().expect("temporary directory should be created");
        fs::write(directory.path().join("referent"), b"payload").expect("referent should be written");
        symlink("referent", directory.path().join("source")).expect("source symbolic link should be created");
        let (filesystem, source, target) = match backend {
            Backend::Host => (
                LocalFileSystem::host().expect("Host filesystem should open"),
                directory.path().join("source"),
                directory.path().join("target"),
            ),
            Backend::Rooted => (
                LocalFileSystem::rooted(directory.path()).expect("root authority should open"),
                PathBuf::from("source"),
                PathBuf::from("target"),
            ),
        };

        let failure = filesystem
            .copy_with_options(&source, &target, &LocalCopyOptions::new().with_deadline(Duration::ZERO))
            .expect_err("an immediate deadline should reject a final symlink copy");

        assert_eq!(LocalFileErrorKind::Io, failure.error().kind());
        assert_eq!(Some(ErrorKind::TimedOut), failure.error().io_error().map(Error::kind),);
        assert!(
            !directory.path().join("target").exists(),
            "an expired copy must not publish its target",
        );
    }
}

#[test]
fn test_copy_budget_matrix_rejects_unrepresentable_deadline() {
    for backend in Backend::all() {
        let fixture = copy_fixture(backend);
        let failure = fixture
            .filesystem
            .copy_with_options(
                &fixture.source,
                &fixture.target,
                &LocalCopyOptions::new().with_tree_source().with_deadline(Duration::MAX),
            )
            .expect_err("an unrepresentable deadline should be invalid");
        assert_eq!(LocalFileErrorKind::InvalidOptions, failure.error().kind());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn test_copy_backends_enforce_max_bytes_against_actual_stream_length() {
    let directory = tempdir().expect("temporary directory should be created");
    let target = directory.path().join("target");
    let source = Path::new("/proc/self/cmdline");
    assert_eq!(
        0,
        fs::metadata(source)
            .expect("procfs source metadata should be readable")
            .len(),
    );

    let failure = LocalFileSystem::host()
        .expect("Host filesystem should open")
        .copy_with_options(source, &target, &LocalCopyOptions::new().with_max_bytes(0))
        .expect_err("actual source bytes must exceed the zero budget");

    assert_eq!(LocalFileErrorKind::ResourceLimit, failure.error().kind());
    assert!(!target.exists(), "failed staging must not publish a target");

    let rooted_source = PathBuf::from(format!("proc/{}/cmdline", id()));
    let rooted_target = target
        .strip_prefix(Path::new("/"))
        .expect("temporary target should be absolute");
    let failure = LocalFileSystem::rooted(Path::new("/"))
        .expect("filesystem root authority should open")
        .copy_with_options(
            &rooted_source,
            rooted_target,
            &LocalCopyOptions::new().with_max_bytes(0),
        )
        .expect_err("Rooted actual source bytes must exceed the zero budget");

    assert_eq!(LocalFileErrorKind::ResourceLimit, failure.error().kind());
    assert!(!target.exists(), "failed staging must not publish a target");
}

#[cfg(unix)]
#[test]
fn test_rooted_copy_preserves_final_and_nested_symlink_entries() {
    let directory = tempdir().expect("temporary directory should be created");
    fs::create_dir(directory.path().join("source")).expect("source directory should be created");
    fs::write(directory.path().join("source/referent"), b"payload").expect("referent should be written");
    symlink("referent", directory.path().join("source/link")).expect("nested source link should be created");
    symlink("source/referent", directory.path().join("final-link")).expect("final source link should be created");
    let rooted = LocalFileSystem::rooted(directory.path()).expect("root authority should open");

    let _ = rooted
        .copy_with_options(
            Path::new("final-link"),
            Path::new("final-copy"),
            &LocalCopyOptions::new(),
        )
        .expect("final symlink should be copied as a link entry");
    let _ = rooted
        .copy_with_options(
            Path::new("source"),
            Path::new("tree-copy"),
            &LocalCopyOptions::new().with_tree_source(),
        )
        .expect("nested symlink should be copied as a link entry");

    assert_eq!(
        PathBuf::from("source/referent"),
        fs::read_link(directory.path().join("final-copy")).expect("final copied link should be readable"),
    );
    assert_eq!(
        PathBuf::from("referent"),
        fs::read_link(directory.path().join("tree-copy/link")).expect("nested copied link should be readable"),
    );
}
