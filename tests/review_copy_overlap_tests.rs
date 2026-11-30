// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::path::PathBuf;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::options::LocalCopyConflictPolicy;
use qubit_local_files::options::LocalCopyOptions;
use qubit_local_files::options::LocalCopyTypeConflictPolicy;
use qubit_local_files::outcome::LocalCopyFailureState;
use tempfile::tempdir;

#[cfg(windows)]
mod support;

fn overlap_options() -> LocalCopyOptions {
    LocalCopyOptions::new()
        .with_tree_source()
        .with_type_conflict(LocalCopyTypeConflictPolicy::Replace)
        .with_conflict(LocalCopyConflictPolicy::Overwrite)
}

fn create_directory_link(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("directory symlink fixture should be created");
        true
    }
    #[cfg(windows)]
    {
        support::windows_symlink::create_directory_link(target, link)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        false
    }
}

#[test]
fn test_ancestor_target_preserves_source_for_host_and_rooted() {
    for rooted in [false, true] {
        let fixture = tempdir().expect("fixture");
        let source = fixture.path().join("container/source");
        std::fs::create_dir_all(&source).expect("source");
        std::fs::write(source.join("source"), b"candidate").expect("source child");
        std::fs::write(source.join("unrelated"), b"must survive").expect("unrelated child");
        let filesystem = if rooted {
            LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem")
        } else {
            LocalFileSystem::host().expect("host filesystem")
        };
        let input = if rooted {
            PathBuf::from("container/source")
        } else {
            source.clone()
        };
        let target = if rooted {
            PathBuf::from("container")
        } else {
            fixture.path().join("container")
        };
        let error = filesystem
            .copy_with_options(&input, &target, &overlap_options())
            .expect_err("ancestor target must be rejected");
        assert_eq!(error.state(), LocalCopyFailureState::Unchanged);
        assert_eq!(error.error().kind(), LocalFileErrorKind::InvalidPath);
        assert!(source.is_dir());
        assert_eq!(std::fs::read(source.join("source")).unwrap(), b"candidate");
        assert_eq!(std::fs::read(source.join("unrelated")).unwrap(), b"must survive");
    }
}

#[test]
fn test_empty_directory_cannot_merge_into_its_ancestor() {
    for rooted in [false, true] {
        let fixture = tempdir().expect("fixture");
        let source = fixture.path().join("container/source");
        std::fs::create_dir_all(&source).expect("empty source directory");
        std::fs::write(fixture.path().join("container/sentinel"), b"keep").expect("target sentinel");
        let filesystem = if rooted {
            LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem")
        } else {
            LocalFileSystem::host().expect("host filesystem")
        };
        let input = if rooted {
            PathBuf::from("container/source")
        } else {
            source.clone()
        };
        let target = if rooted {
            PathBuf::from("container")
        } else {
            fixture.path().join("container")
        };

        let failure = filesystem
            .copy_with_options(&input, &target, &overlap_options())
            .expect_err("empty directory overlap must be rejected");

        assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
        assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
        assert!(source.is_dir());
        assert_eq!(
            b"keep",
            std::fs::read(fixture.path().join("container/sentinel"))
                .unwrap()
                .as_slice()
        );
    }
}

#[test]
fn test_equal_and_descendant_targets_are_rejected_for_host_and_rooted() {
    for rooted in [false, true] {
        for descendant in [false, true] {
            let fixture = tempdir().expect("fixture");
            let source = fixture.path().join("source");
            std::fs::create_dir(&source).expect("source");
            std::fs::write(source.join("payload"), b"keep").expect("payload");
            let filesystem = if rooted {
                LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem")
            } else {
                LocalFileSystem::host().expect("host filesystem")
            };
            let input = if rooted {
                PathBuf::from("source")
            } else {
                source.clone()
            };
            let target = if rooted {
                if descendant {
                    PathBuf::from("source/child")
                } else {
                    PathBuf::from("source")
                }
            } else if descendant {
                source.join("child")
            } else {
                source.clone()
            };
            let failure = filesystem
                .copy_with_options(&input, &target, &overlap_options())
                .expect_err("overlap must be rejected");
            assert_eq!(failure.state(), LocalCopyFailureState::Unchanged);
            assert_eq!(failure.error().kind(), LocalFileErrorKind::InvalidPath);
            assert_eq!(std::fs::read(source.join("payload")).unwrap(), b"keep");
            assert!(!source.join("child").exists());
        }
    }
}

#[test]
fn test_entry_mode_directory_source_keeps_its_source_mode_error() {
    for rooted in [false, true] {
        let fixture = tempdir().expect("fixture");
        let source = fixture.path().join("container/source");
        std::fs::create_dir_all(&source).expect("source");
        std::fs::write(source.join("payload"), b"keep").expect("payload");
        let filesystem = if rooted {
            LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem")
        } else {
            LocalFileSystem::host().expect("host filesystem")
        };
        let input = if rooted {
            PathBuf::from("container/source")
        } else {
            source.clone()
        };
        let target = if rooted {
            PathBuf::from("container")
        } else {
            fixture.path().join("container")
        };
        let error = filesystem
            .copy_with_options(&input, &target, &overlap_options().with_entry_source())
            .expect_err("entry mode rejects a directory source before tree overlap checks");
        assert_eq!(LocalCopyFailureState::Unchanged, error.state());
        assert_eq!(LocalFileErrorKind::RequirementNotMet, error.error().kind());
        assert_eq!(b"keep", std::fs::read(source.join("payload")).unwrap().as_slice());
    }
}

#[test]
fn test_sibling_tree_copy_still_succeeds_for_host_and_rooted() {
    for rooted in [false, true] {
        let fixture = tempdir().expect("fixture");
        let source = fixture.path().join("source");
        std::fs::create_dir(&source).expect("source");
        std::fs::write(source.join("payload"), b"copy").expect("payload");
        let filesystem = if rooted {
            LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem")
        } else {
            LocalFileSystem::host().expect("host filesystem")
        };
        let input = if rooted { PathBuf::from("source") } else { source };
        let target = if rooted {
            PathBuf::from("sibling")
        } else {
            fixture.path().join("sibling")
        };
        let _outcome = filesystem
            .copy_with_options(&input, &target, &overlap_options())
            .expect("unrelated sibling copy");
        assert_eq!(std::fs::read(fixture.path().join("sibling/payload")).unwrap(), b"copy");
    }
}

#[test]
fn test_rooted_copy_rejects_existing_source_ancestor_before_missing_target_components() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("source");
    std::fs::create_dir(&source).expect("source");
    std::fs::write(source.join("payload"), b"keep").expect("source child");
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let failure = rooted
        .copy_with_options(
            std::path::Path::new("source"),
            std::path::Path::new("source/missing/deeper/target"),
            &overlap_options().with_create_parent(),
        )
        .expect_err("an existing source ancestor must reject the target before parent creation");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(b"keep", std::fs::read(source.join("payload")).unwrap().as_slice());
    assert!(
        !source.join("missing").exists(),
        "overlap preflight must precede parent creation"
    );
}

#[test]
fn test_rooted_copy_case_volume_matches_strict_expectation() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("CaseSource");
    let target_alias = fixture.path().join("casesource");
    std::fs::create_dir(&source).expect("source");
    std::fs::write(source.join("payload"), b"keep").expect("source child");

    // Probe the fixture volume itself. NotFound means a case-sensitive volume;
    // every other error is an actual fixture failure and must remain visible.
    let case_insensitive = match std::fs::canonicalize(&target_alias) {
        Ok(alias) => {
            assert_eq!(std::fs::canonicalize(&source).expect("source canonical path"), alias);
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => panic!("probing case-variant fixture path failed: {error}"),
    };
    let actual_mode = if case_insensitive {
        "case-insensitive"
    } else {
        "case-sensitive"
    };
    if let Ok(expected_mode) = std::env::var("RS_LOCAL_FILES_EXPECT_CASE_VOLUME") {
        assert_eq!(
            expected_mode, actual_mode,
            "fixture volume does not match required CI volume"
        );
    }

    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");
    if case_insensitive {
        let failure = rooted
            .copy_with_options(
                std::path::Path::new("CaseSource"),
                std::path::Path::new("casesource"),
                &overlap_options(),
            )
            .expect_err("case-equivalent aliases of one directory must be rejected");
        assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
        assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
        assert_eq!(b"keep", std::fs::read(source.join("payload")).unwrap().as_slice());
    } else {
        std::fs::create_dir(&target_alias).expect("distinct case-variant target");
        let outcome = rooted
            .copy_with_options(
                std::path::Path::new("CaseSource"),
                std::path::Path::new("casesource"),
                &overlap_options(),
            )
            .expect("distinct case-sensitive directories must not overlap");
        assert_eq!(1, outcome.stats().files());
        assert_eq!(b"keep", std::fs::read(target_alias.join("payload")).unwrap().as_slice());
    }
    eprintln!("COPY_CASE_COVERAGE mode={actual_mode} passed=1");

    {
        let source = fixture.path().join("active-source");
        std::fs::create_dir(&source).expect("active source");
        let active_source_link_target = if case_insensitive {
            std::path::Path::new("../ACTIVE-SOURCE")
        } else {
            std::path::Path::new(".")
        };
        if create_directory_link(active_source_link_target, &source.join("cycle")) {
            let failure = rooted
                .copy_with_options(
                    std::path::Path::new("active-source"),
                    std::path::Path::new("active-target"),
                    &overlap_options()
                        .with_symlink_policy(qubit_local_files::policy::LocalSymlinkPolicy::FollowWithinScope),
                )
                .expect_err("active-source cycle must be rejected on the probed volume");
            assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
            assert!(!fixture.path().join("active-target/cycle").exists());
            eprintln!("COPY_CASE_COVERAGE mode={actual_mode}-active-source passed=1");
        } else {
            assert!(
                std::env::var("RS_LOCAL_FILES_EXPECT_CASE_VOLUME").is_err(),
                "strict volume mode requires an active-source symlink fixture"
            );
        }
    }
}

#[test]
fn test_rooted_copy_distinct_case_paths_succeed_on_case_sensitive_volumes() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("CaseSource");
    let target = fixture.path().join("casesource");
    std::fs::create_dir(&source).expect("source");
    std::fs::write(source.join("payload"), b"copy").expect("source child");
    if let Err(error) = std::fs::create_dir(&target) {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            eprintln!(
                "SKIP test_rooted_copy_distinct_case_paths_succeed_on_case_sensitive_volumes on {}: fixture volume treats case variants as the same path",
                std::env::consts::OS,
            );
            return;
        }
        panic!("case-variant target directory should be creatable: {error}");
    }
    assert_ne!(
        std::fs::canonicalize(&source).unwrap(),
        std::fs::canonicalize(&target).unwrap(),
        "fixture candidates must resolve to distinct directories",
    );
    eprintln!(
        "CASE-SENSITIVE volume confirmed for test_rooted_copy_distinct_case_paths_succeed_on_case_sensitive_volumes on {}",
        std::env::consts::OS,
    );
    std::fs::write(target.join("sentinel"), b"keep").expect("target child");
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let outcome = rooted
        .copy_with_options(
            std::path::Path::new("CaseSource"),
            std::path::Path::new("casesource"),
            &overlap_options(),
        )
        .expect("distinct case-sensitive directories must not be treated as overlapping");
    assert_eq!(1, outcome.stats().files());

    assert_eq!(b"copy", std::fs::read(target.join("payload")).unwrap().as_slice());
    assert_eq!(b"keep", std::fs::read(target.join("sentinel")).unwrap().as_slice());
}

#[test]
fn test_rooted_copy_rejects_case_alias_of_same_directory_identity() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("CaseSource");
    let target_alias = fixture.path().join("casesource");
    std::fs::create_dir(&source).expect("source");
    std::fs::write(source.join("payload"), b"keep").expect("source child");
    let alias_canonical = match std::fs::canonicalize(&target_alias) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!(
                "SKIP test_rooted_copy_rejects_case_alias_of_same_directory_identity on {}: fixture path is genuinely absent on this case-sensitive volume",
                std::env::consts::OS
            );
            return;
        }
        Err(error) => panic!("probing case-alias fixture path failed: {error}"),
    };
    assert_eq!(std::fs::canonicalize(&source).unwrap(), alias_canonical);
    eprintln!(
        "CASE-INSENSITIVE directory alias confirmed for test_rooted_copy_rejects_case_alias_of_same_directory_identity on {}",
        std::env::consts::OS,
    );
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let failure = rooted
        .copy_with_options(
            std::path::Path::new("CaseSource"),
            std::path::Path::new("casesource"),
            &overlap_options(),
        )
        .expect_err("native identity must reject two spellings of the same directory");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(b"keep", std::fs::read(source.join("payload")).unwrap().as_slice());
}

#[test]
fn test_rooted_copy_rejects_symlink_alias_of_same_directory_identity() {
    let fixture = tempdir().expect("fixture");
    let container = fixture.path().join("container");
    let source = container.join("source");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(source.join("payload"), b"keep").expect("source child");
    if !create_directory_link(std::path::Path::new("container"), &fixture.path().join("alias")) {
        eprintln!(
            "SKIP test_rooted_copy_rejects_symlink_alias_of_same_directory_identity on {}: directory-symlink fixture unavailable",
            std::env::consts::OS,
        );
        return;
    }
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let failure = rooted
        .copy_with_options(
            std::path::Path::new("container/source"),
            std::path::Path::new("alias/source"),
            &overlap_options().with_symlink_policy(qubit_local_files::policy::LocalSymlinkPolicy::FollowWithinScope),
        )
        .expect_err("two rooted path spellings for one directory must be rejected");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        LocalFileErrorKind::InvalidPath,
        failure.error().kind(),
        "{}",
        failure.error()
    );
    assert_eq!(b"keep", std::fs::read(source.join("payload")).unwrap().as_slice());
}

#[test]
fn test_rooted_tree_rejects_active_source_directory_alias_before_child_creation() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("source");
    let alias_target = fixture.path().join("SOURCE");
    std::fs::create_dir(&source).expect("source");
    std::fs::write(source.join("payload"), b"keep").expect("source child");
    let case_alias_available = match std::fs::canonicalize(&alias_target) {
        Ok(alias) => alias == std::fs::canonicalize(&source).expect("source canonical path"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => panic!("probing active-source case alias failed: {error}"),
    };
    if !case_alias_available {
        eprintln!(
            "SKIP case-variant portion of test_rooted_tree_rejects_active_source_directory_alias_before_child_creation on {}: fixture volume does not resolve case variants to the same directory; exercising same-spelling active-source cycle",
            std::env::consts::OS,
        );
    } else {
        eprintln!(
            "CASE-INSENSITIVE active-source alias confirmed for test_rooted_tree_rejects_active_source_directory_alias_before_child_creation on {}",
            std::env::consts::OS,
        );
    }
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");
    let alias_path = if case_alias_available {
        std::path::Path::new("../SOURCE")
    } else {
        std::path::Path::new(".")
    };
    if !create_directory_link(alias_path, &source.join("cycle-alias")) {
        eprintln!(
            "SKIP test_rooted_tree_rejects_active_source_directory_alias_before_child_creation on {}: directory-symlink fixture unavailable",
            std::env::consts::OS,
        );
        return;
    }
    std::fs::create_dir(fixture.path().join("target")).expect("existing target root");
    let failure = rooted
        .copy_with_options(
            std::path::Path::new("source"),
            std::path::Path::new("target"),
            &overlap_options().with_symlink_policy(qubit_local_files::policy::LocalSymlinkPolicy::FollowWithinScope),
        )
        .expect_err("traversal must reject an active source identity alias");

    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert!(!fixture.path().join("target/cycle-alias").exists());
    assert_eq!(b"keep", std::fs::read(source.join("payload")).unwrap().as_slice());
}

#[cfg(unix)]
#[test]
fn test_host_ancestor_symlink_alias_is_rejected_before_mutation() {
    use std::os::unix::fs::symlink;

    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("container/source");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(source.join("payload"), b"keep").expect("payload");
    symlink(fixture.path().join("container"), fixture.path().join("alias")).expect("ancestor alias");
    let filesystem = LocalFileSystem::host().expect("host filesystem");
    let failure = filesystem
        .copy_with_options(&source, &fixture.path().join("alias"), &overlap_options())
        .expect_err("canonical ancestor alias must be rejected");
    assert_eq!(failure.state(), LocalCopyFailureState::Unchanged);
    assert_eq!(failure.error().kind(), LocalFileErrorKind::InvalidPath);
    assert_eq!(std::fs::read(source.join("payload")).unwrap(), b"keep");
}

#[cfg(unix)]
#[test]
fn test_rooted_file_skip_rejects_hard_link_alias() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    std::fs::write(&source, b"keep").expect("source");
    std::fs::hard_link(&source, &target).expect("hard-link target");
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let failure = rooted
        .copy_with_options(
            std::path::Path::new("source"),
            std::path::Path::new("target"),
            &LocalCopyOptions::new().with_conflict(LocalCopyConflictPolicy::Skip),
        )
        .expect_err("Skip must reject source and destination aliases");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(b"keep", std::fs::read(&source).unwrap().as_slice());
    assert_eq!(b"keep", std::fs::read(&target).unwrap().as_slice());
}

#[cfg(unix)]
#[test]
fn test_rooted_directory_type_skip_rejects_native_source_ancestor_alias() {
    use std::os::unix::fs::symlink;

    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("container/source");
    std::fs::create_dir_all(&source).expect("source directory");
    std::fs::write(source.join("payload"), b"keep").expect("source child");
    std::fs::write(source.join("existing-file"), b"preserve").expect("conflicting destination");
    symlink("container/source", fixture.path().join("alias")).expect("ancestor alias");
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let failure = rooted
        .copy_with_options(
            std::path::Path::new("container/source"),
            std::path::Path::new("alias/existing-file"),
            &overlap_options()
                .with_type_conflict(LocalCopyTypeConflictPolicy::Skip)
                .with_symlink_policy(qubit_local_files::policy::LocalSymlinkPolicy::FollowWithinScope),
        )
        .expect_err("ancestor identity overlap must be rejected before type-conflict Skip");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(
        LocalFileErrorKind::InvalidPath,
        failure.error().kind(),
        "{}",
        failure.error()
    );
    assert_eq!(
        b"preserve",
        std::fs::read(source.join("existing-file")).unwrap().as_slice()
    );
}

#[test]
fn test_rooted_directory_type_skip_preserves_unlike_destination() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target-file");
    std::fs::create_dir(&source).expect("source directory");
    std::fs::write(source.join("payload"), b"copy").expect("source child");
    std::fs::write(&target, b"preserve").expect("unlike destination");
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let outcome = rooted
        .copy_with_options(
            std::path::Path::new("source"),
            std::path::Path::new("target-file"),
            &overlap_options().with_type_conflict(LocalCopyTypeConflictPolicy::Skip),
        )
        .expect("an unlike destination should be skipped");

    assert_eq!(1, outcome.stats().skipped());
    assert_eq!(b"preserve", std::fs::read(target).unwrap().as_slice());
    assert!(!fixture.path().join("target-file/payload").exists());
}

#[cfg(unix)]
#[test]
fn test_rooted_symlink_overwrite_rejects_same_link_inode() {
    use std::os::unix::fs::symlink;

    let fixture = tempdir().expect("fixture");
    let referent = fixture.path().join("referent");
    let source = fixture.path().join("source-link");
    let target = fixture.path().join("target-link");
    std::fs::write(&referent, b"keep").expect("referent");
    symlink("referent", &source).expect("source symlink");
    std::fs::hard_link(&source, &target).expect("hard-link symlink entry");
    let rooted = LocalFileSystem::rooted(fixture.path()).expect("rooted filesystem");

    let failure = rooted
        .copy_with_options(
            std::path::Path::new("source-link"),
            std::path::Path::new("target-link"),
            &LocalCopyOptions::new()
                .with_entry_source()
                .with_conflict(LocalCopyConflictPolicy::Overwrite),
        )
        .expect_err("Overwrite must not unlink another name for the source link");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(std::fs::read_link(&source).unwrap(), PathBuf::from("referent"));
    assert_eq!(std::fs::read_link(&target).unwrap(), PathBuf::from("referent"));
}

#[cfg(unix)]
#[test]
fn test_host_tree_copy_rejects_same_identity_file_leaf() {
    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    std::fs::create_dir(&source).expect("source directory");
    std::fs::create_dir(&target).expect("target directory");
    std::fs::write(source.join("payload"), b"keep").expect("source leaf");
    std::fs::hard_link(source.join("payload"), target.join("payload")).expect("hard-link target leaf");
    let host = LocalFileSystem::host().expect("host filesystem");

    let failure = host
        .copy_with_options(&source, &target, &overlap_options())
        .expect_err("recursive copy must reject same-identity destination leaves");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(b"keep", std::fs::read(source.join("payload")).unwrap().as_slice());
    assert_eq!(b"keep", std::fs::read(target.join("payload")).unwrap().as_slice());
}

#[cfg(unix)]
#[test]
fn test_host_tree_copy_rejects_same_identity_symlink_leaf() {
    use std::os::unix::fs::symlink;

    let fixture = tempdir().expect("fixture");
    let source = fixture.path().join("source");
    let target = fixture.path().join("target");
    std::fs::create_dir(&source).expect("source directory");
    std::fs::create_dir(&target).expect("target directory");
    std::fs::write(fixture.path().join("referent"), b"keep").expect("link referent");
    symlink("../referent", source.join("link")).expect("source link");
    std::fs::hard_link(source.join("link"), target.join("link")).expect("hard-link target link");
    let host = LocalFileSystem::host().expect("host filesystem");

    let failure = host
        .copy_with_options(&source, &target, &overlap_options())
        .expect_err("recursive copy must reject same-identity symlink destination leaves");

    assert_eq!(LocalCopyFailureState::Unchanged, failure.state());
    assert_eq!(LocalFileErrorKind::InvalidPath, failure.error().kind());
    assert_eq!(
        PathBuf::from("../referent"),
        std::fs::read_link(source.join("link")).unwrap()
    );
    assert_eq!(
        PathBuf::from("../referent"),
        std::fs::read_link(target.join("link")).unwrap()
    );
}
