// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::path::Path;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalStagedDirectory;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::options::LocalDirectoryOpenOptions;
use qubit_local_files::options::LocalListOptions;
use qubit_local_files::options::LocalTempDirectoryOptions;
use qubit_local_files::policy::LocalTreeFinalAccess;
use tempfile::TempDir;

fn staged_tree(
    fixture: &TempDir,
    nested: bool,
) -> (
    qubit_local_files::directory::LocalDirectoryHandle,
    LocalStagedDirectory,
    std::path::PathBuf,
) {
    let fs = LocalFileSystem::host().expect("host filesystem");
    let parent = fs
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent authority");
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");
    let root = fixture.path().join(stage.relative_name());
    let leaf = if nested {
        std::fs::create_dir(root.join("one")).expect("first directory");
        Path::new("one/leaf")
    } else {
        Path::new("leaf")
    };
    stage.write_file_new(leaf, &mut &b"payload"[..], 16).expect("leaf file");
    (parent, stage, root)
}

#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly_attribute(path: &Path) {
    let mut permissions = std::fs::metadata(path)
        .expect("read-only leaf metadata should be available")
        .permissions();
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions).expect("clear read-only attribute before cleanup");
}

#[test]
fn test_empty_tree_is_allowed_at_zero_depth() {
    let fixture = tempfile::tempdir().expect("fixture");
    let fs = LocalFileSystem::host().expect("host filesystem");
    let parent = fs
        .open_directory_with_options(fixture.path(), &LocalDirectoryOpenOptions::new())
        .expect("parent authority");
    let mut stage = parent
        .create_staged_directory(&LocalTempDirectoryOptions::new())
        .expect("stage");

    stage
        .apply_access_policy_with_options(
            LocalTreeFinalAccess::CurrentUserOnly,
            &LocalListOptions::new().with_max_depth(0),
        )
        .expect("empty tree requires no child traversal");
    stage
        .apply_access_policy(LocalTreeFinalAccess::CurrentUserOnly)
        .expect("restore writable root permissions");
    stage.cleanup().expect("cleanup");
}

#[test]
fn test_nonempty_tree_at_zero_depth_fails_without_partial_permission_changes() {
    #[cfg(unix)]
    assert_ne!(
        unsafe { libc::geteuid() },
        0,
        "permission evidence requires a non-root user"
    );

    for policy in [
        LocalTreeFinalAccess::CurrentUserOnly,
        LocalTreeFinalAccess::ReadOnlyCurrentUser,
    ] {
        let fixture = tempfile::tempdir().expect("fixture");
        let (_parent, mut stage, _root) = staged_tree(&fixture, false);
        #[cfg(unix)]
        let leaf = _root.join("leaf");
        #[cfg(unix)]
        let original_modes = {
            use std::os::unix::fs::MetadataExt;
            (
                std::fs::metadata(&_root).expect("root metadata").mode() & 0o777,
                std::fs::metadata(&leaf).expect("leaf metadata").mode() & 0o777,
            )
        };

        let failure = stage
            .apply_access_policy_with_options(policy, &LocalListOptions::new().with_max_depth(0))
            .expect_err("non-empty tree exceeds zero depth");
        assert_eq!(failure.cause().kind(), LocalFileErrorKind::ResourceLimit);
        assert_eq!(
            failure.access_state(),
            qubit_local_files::outcome::LocalTreeAccessState::Preserved
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                original_modes.0,
                std::fs::metadata(&_root).expect("root metadata").mode() & 0o777
            );
            assert_eq!(
                original_modes.1,
                std::fs::metadata(&leaf).expect("leaf metadata").mode() & 0o777
            );
        }
        stage
            .apply_access_policy(LocalTreeFinalAccess::CurrentUserOnly)
            .expect("restore writable permissions");
        stage.cleanup().expect("cleanup");
    }
}

#[test]
fn test_depth_boundary_is_inclusive_for_both_access_policies() {
    for (nested, maximum) in [(false, 1), (true, 2)] {
        for policy in [
            LocalTreeFinalAccess::CurrentUserOnly,
            LocalTreeFinalAccess::ReadOnlyCurrentUser,
        ] {
            let fixture = tempfile::tempdir().expect("fixture");
            let (_parent, mut stage, _root) = staged_tree(&fixture, nested);
            stage
                .apply_access_policy_with_options(policy, &LocalListOptions::new().with_max_depth(maximum))
                .expect("entry at the configured depth is valid");
            if cfg!(unix) && policy == LocalTreeFinalAccess::ReadOnlyCurrentUser {
                stage
                    .apply_access_policy(LocalTreeFinalAccess::CurrentUserOnly)
                    .expect("restore writable permissions");
            }
            #[cfg(windows)]
            if policy == LocalTreeFinalAccess::ReadOnlyCurrentUser {
                let leaf = _root.join(if nested { "one/leaf" } else { "leaf" });
                clear_readonly_attribute(&leaf);
            }
            stage.cleanup().expect("cleanup");
        }
    }
}

#[test]
fn test_over_depth_nested_tree_fails_before_permission_changes() {
    for policy in [
        LocalTreeFinalAccess::CurrentUserOnly,
        LocalTreeFinalAccess::ReadOnlyCurrentUser,
    ] {
        let fixture = tempfile::tempdir().expect("fixture");
        let (_parent, mut stage, _root) = staged_tree(&fixture, true);
        #[cfg(unix)]
        let leaf = _root.join("one/leaf");
        #[cfg(unix)]
        let original_modes = {
            use std::os::unix::fs::MetadataExt;
            [
                std::fs::metadata(&_root).expect("root metadata").mode() & 0o777,
                std::fs::metadata(_root.join("one")).expect("directory metadata").mode() & 0o777,
                std::fs::metadata(&leaf).expect("leaf metadata").mode() & 0o777,
            ]
        };
        let failure = stage
            .apply_access_policy_with_options(policy, &LocalListOptions::new().with_max_depth(1))
            .expect_err("nested tree exceeds the depth ceiling");
        assert_eq!(failure.cause().kind(), LocalFileErrorKind::ResourceLimit);
        assert_eq!(
            failure.access_state(),
            qubit_local_files::outcome::LocalTreeAccessState::Preserved
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                original_modes[0],
                std::fs::metadata(&_root).expect("root metadata").mode() & 0o777
            );
            assert_eq!(
                original_modes[1],
                std::fs::metadata(_root.join("one")).expect("directory metadata").mode() & 0o777
            );
            assert_eq!(
                original_modes[2],
                std::fs::metadata(&leaf).expect("leaf metadata").mode() & 0o777
            );
        }
        stage
            .apply_access_policy(LocalTreeFinalAccess::CurrentUserOnly)
            .expect("restore writable permissions");
        stage.cleanup().expect("cleanup");
    }
}

#[cfg(unix)]
#[test]
fn test_access_name_budget_counts_reopened_relative_paths_before_changing_modes() {
    use std::os::unix::fs::PermissionsExt;

    use qubit_local_files::outcome::LocalTreeAccessState;

    let fixture = tempfile::tempdir().expect("fixture");
    let (_parent, mut stage, root) = staged_tree(&fixture, true);
    let leaf = root.join("one/leaf");
    std::fs::set_permissions(&leaf, std::fs::Permissions::from_mode(0o644)).expect("original public mode");
    let native_name_bytes = "one".len() + "leaf".len();
    let retained_path_bytes = "one".len() + "one/leaf".len();
    let failure = stage
        .apply_access_policy_with_options(
            LocalTreeFinalAccess::CurrentUserOnly,
            &LocalListOptions::new().with_max_seen_name_bytes(native_name_bytes),
        )
        .expect_err("the traversal fits but the retained child paths exceed the budget");
    assert_eq!(LocalFileErrorKind::ResourceLimit, failure.cause().kind());
    assert_eq!(LocalTreeAccessState::Preserved, failure.access_state());
    assert_eq!(
        0o644,
        std::fs::metadata(&leaf)
            .expect("preserved metadata")
            .permissions()
            .mode()
            & 0o777
    );

    let outcome = stage
        .apply_access_policy_with_options(
            LocalTreeFinalAccess::CurrentUserOnly,
            &LocalListOptions::new().with_max_seen_name_bytes(retained_path_bytes),
        )
        .expect("the exact retained path budget allows the operation");
    assert_eq!(LocalTreeAccessState::CurrentUserOnly, outcome.access_state());
    assert_eq!(
        0o600,
        std::fs::metadata(&leaf).expect("changed metadata").permissions().mode() & 0o777
    );
    assert_eq!(b"payload", std::fs::read(&leaf).expect("data preserved").as_slice());
    stage.cleanup().expect("cleanup after retry");
}
