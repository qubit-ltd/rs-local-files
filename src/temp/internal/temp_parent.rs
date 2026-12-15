// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
// qubit-style: allow coverage-cfg
//! Shared temporary-resource parent preparation.

use std::fs;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use super::ParentPreparationError;

/// Prepares a host target parent before any publication attempt.
///
/// Creates missing ancestors only when `create_parent` is true and returns
/// directories requiring later namespace synchronization. Otherwise verifies
/// the existing parent is a directory. Returns `InvalidInput` for a target
/// without a parent, `NotADirectory` for a non-directory parent, or a native
/// inspection/creation error. Created ancestors remain after later failures.
///
/// # Parameters
///
/// - `target`: Host path whose parent is prepared.
/// - `create_parent`: Whether missing ancestors may be created.
#[cfg_attr(coverage, inline(never))]
#[cfg_attr(not(coverage), inline)]
pub(crate) fn host(target: &Path, create_parent: bool) -> Result<Vec<PathBuf>, ParentPreparationError> {
    let parent = target.parent().ok_or_else(|| {
        ParentPreparationError::unchanged(io::Error::new(io::ErrorKind::InvalidInput, "target has no parent"))
    })?;
    if parent.as_os_str().is_empty() {
        return Ok(Vec::new());
    }
    if create_parent {
        let mut missing = Vec::new();
        let mut current = parent;
        loop {
            match fs::metadata(current) {
                Ok(metadata) if metadata.is_dir() => break,
                Ok(_) => {
                    return Err(ParentPreparationError::unchanged(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("parent path component is not a directory: {}", current.display()),
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    missing.push(current.to_path_buf());
                }
                Err(error) => return Err(ParentPreparationError::unchanged(error)),
            }
            match current.parent() {
                Some(next) if !next.as_os_str().is_empty() => current = next,
                _ => break,
            }
        }
        missing.reverse();
        let mut created = Vec::new();
        for directory in missing {
            match fs::create_dir(&directory) {
                Ok(()) => created.push(directory),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if !fs::metadata(&directory).is_ok_and(|metadata| metadata.is_dir()) {
                        return Err(ParentPreparationError {
                            error,
                            created: !created.is_empty(),
                        });
                    }
                }
                Err(error) => {
                    return Err(ParentPreparationError {
                        error,
                        created: !created.is_empty(),
                    });
                }
            }
            #[cfg(feature = "test-support")]
            if created.len() == 1 && crate::local::take_test_support("temp-persist-parent-after-first-create") {
                return Err(ParentPreparationError {
                    error: io::Error::other("injected parent preparation failure after first creation"),
                    created: true,
                });
            }
        }
        return Ok(created);
    }
    if fs::metadata(parent)
        .map_err(ParentPreparationError::unchanged)?
        .is_dir()
    {
        Ok(Vec::new())
    } else {
        Err(ParentPreparationError::unchanged(io::Error::from(
            io::ErrorKind::NotADirectory,
        )))
    }
}

/// Prepares a rooted target parent before any publication attempt.
///
/// Creates missing ancestors when `create_parent` is true; otherwise verifies
/// the parent directory without following its final link. A direct child uses
/// the retained root. Returns path-validation, native traversal/creation, or
/// `NotADirectory` errors. Successfully created ancestors are not rolled back.
///
/// # Parameters
///
/// - `root`: Retained authority used to inspect or create parent directories.
/// - `target`: Root-relative target whose parent is prepared.
/// - `create_parent`: Whether missing ancestors may be created.
#[cfg_attr(coverage, inline(never))]
#[cfg_attr(not(coverage), inline)]
pub(crate) fn rooted(
    root: &crate::rooted::Root,
    target: &crate::local::LocalRelativePath,
    create_parent: bool,
) -> Result<bool, ParentPreparationError> {
    let Some(parent) = target.as_path().parent() else {
        return Ok(false);
    };
    if parent.as_os_str().is_empty() {
        return Ok(false);
    }
    let parent = crate::local::LocalRelativePath::new(parent)?;
    if create_parent {
        let mut prefixes = Vec::new();
        let mut prefix = PathBuf::new();
        for component in parent.as_path().components() {
            prefix.push(component.as_os_str());
            prefixes.push(prefix.clone());
        }
        let mut missing = Vec::new();
        for prefix in prefixes {
            let relative = crate::local::LocalRelativePath::new(&prefix)?;
            match root.symlink_metadata(&relative) {
                Ok(metadata) if metadata.kind() == crate::rooted::EntryKind::Directory => {}
                Ok(_) => {
                    return Err(ParentPreparationError::unchanged(io::Error::from(
                        io::ErrorKind::NotADirectory,
                    )));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => missing.push(prefix),
                Err(error) => return Err(ParentPreparationError::unchanged(error)),
            }
        }
        let mut created = false;
        for prefix in missing {
            let relative = crate::local::LocalRelativePath::new(&prefix)?;
            match root.create_dir(&relative) {
                Ok(()) => created = true,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if !root
                        .symlink_metadata(&relative)
                        .is_ok_and(|metadata| metadata.kind() == crate::rooted::EntryKind::Directory)
                    {
                        return Err(ParentPreparationError { error, created });
                    }
                }
                Err(error) => return Err(ParentPreparationError { error, created }),
            }
            #[cfg(feature = "test-support")]
            if created && crate::local::take_test_support("temp-persist-parent-after-first-create") {
                return Err(ParentPreparationError {
                    error: io::Error::other("injected parent preparation failure after first creation"),
                    created: true,
                });
            }
        }
        Ok(created)
    } else {
        let metadata = root.symlink_metadata(&parent)?;
        if metadata.kind() == crate::rooted::EntryKind::Directory {
            Ok(false)
        } else {
            Err(ParentPreparationError::unchanged(io::Error::from(
                io::ErrorKind::NotADirectory,
            )))
        }
    }
}

/// Injects a deterministic pre-install conflict after parent preparation.
///
/// # Parameters
///
/// * `target` is the namespace destination whose scoped test fault is checked.
///
/// # Returns
///
/// The injected I/O error when a matching fault is installed.
#[inline]
pub(crate) fn persist_install_fault(_target: &Path) -> Option<io::Error> {
    #[cfg(feature = "test-support")]
    if crate::local::take_test_support_for_path("temp-persist-install-indeterminate", _target) {
        return Some(io::Error::other("injected indeterminate persistence install failure"));
    }
    #[cfg(feature = "test-support")]
    if crate::local::take_test_support_for_path("temp-persist-install", _target) {
        return Some(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "injected persistence install conflict",
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::Path;

    use super::host;
    use super::rooted;

    #[test]
    fn test_host_parent_preparation_rejects_filesystem_root_target() {
        let target = Path::new(std::path::MAIN_SEPARATOR_STR);
        let error = host(target, false).expect_err("filesystem root has no persistence parent");
        assert_eq!(io::ErrorKind::InvalidInput, error.error.kind());
        assert!(!error.created);

        let fixture = tempfile::tempdir().expect("temporary root should be created");
        let missing_parent = fixture.path().join("missing/target");
        let error = host(&missing_parent, false).expect_err("missing parent must be reported");
        assert_eq!(io::ErrorKind::NotFound, error.error.kind());
        assert!(!error.created);

        let target = fixture.path().join("created/parent/target");
        let created = host(&target, true).unwrap_or_else(|_| panic!("missing parents should be created"));
        assert_eq!(
            vec![fixture.path().join("created"), fixture.path().join("created/parent")],
            created
        );
        assert!(target.parent().expect("target parent").is_dir());

        #[cfg(feature = "test-support")]
        {
            let _fault = crate::test_support::install_test_fault("temp-persist-parent-after-first-create")
                .expect("host parent fault should install");
            let faulted_target = fixture.path().join("faulted/parent/target");
            let error = host(&faulted_target, true).expect_err("injected host parent failure should be reported");
            assert!(error.created);
            assert!(fixture.path().join("faulted").is_dir());
        }
    }

    #[test]
    fn test_host_parent_creation_rejects_file_component() {
        let root = tempfile::tempdir().expect("temporary root should be created");
        let blocked = root.path().join("blocked");
        fs::write(&blocked, b"file component").expect("blocked component should be written");

        let error = host(&blocked.join("target"), true).expect_err("file component cannot be a parent");

        assert_eq!(io::ErrorKind::AlreadyExists, error.error.kind());
        assert!(!error.created);
        assert_eq!(
            b"file component".as_slice(),
            fs::read(&blocked).expect("blocker remains").as_slice()
        );
    }

    #[test]
    fn test_rooted_parent_creation_rejects_file_component() {
        let root_path = tempfile::tempdir().expect("temporary root should be created");
        let blocked = root_path.path().join("blocked");
        fs::write(&blocked, b"file component").expect("blocked component should be written");
        let root = crate::rooted::Root::open(root_path.path()).expect("rooted authority should open");
        let target = crate::LocalRelativePath::new(Path::new("blocked/target")).expect("relative target is valid");

        let error = rooted(&root, &target, true).expect_err("file component cannot be a parent");

        assert_eq!(io::ErrorKind::NotADirectory, error.error.kind());
        assert!(!error.created);
        assert_eq!(
            b"file component".as_slice(),
            fs::read(&blocked).expect("blocker remains").as_slice()
        );

        let missing =
            crate::LocalRelativePath::new(Path::new("missing/parent/target")).expect("relative target is valid");
        let error = rooted(&root, &missing, false).expect_err("missing rooted parent must be reported");
        assert_eq!(io::ErrorKind::NotFound, error.error.kind());
        assert!(!error.created);

        let nested =
            crate::LocalRelativePath::new(Path::new("created/parent/target")).expect("relative target is valid");
        assert!(rooted(&root, &nested, true).unwrap_or_else(|_| panic!("missing rooted parents should be created")));
        assert!(root_path.path().join("created/parent").is_dir());

        #[cfg(feature = "test-support")]
        {
            let _fault = crate::test_support::install_test_fault("temp-persist-parent-after-first-create")
                .expect("rooted parent fault should install");
            let faulted =
                crate::LocalRelativePath::new(Path::new("faulted/parent/target")).expect("relative target is valid");
            let error = rooted(&root, &faulted, true).expect_err("injected rooted parent failure should be reported");
            assert!(error.created);
            assert!(root_path.path().join("faulted").is_dir());
        }
    }
}
