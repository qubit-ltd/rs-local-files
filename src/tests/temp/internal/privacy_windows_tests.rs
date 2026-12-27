// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::fs::File;
#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::path::Path;

#[cfg(windows)]
use tempfile::tempdir;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::DELETE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;

#[cfg(windows)]
use crate::policy::LocalOwnerAccessPolicy;
#[cfg(windows)]
use crate::temp::internal::privacy_windows;

#[cfg(windows)]
const OWNER_FILE_MASK: u32 = 0x0016_0089 | DELETE;
#[cfg(windows)]
const OWNER_DIRECTORY_MASK: u32 = OWNER_FILE_MASK | FILE_WRITE_ATTRIBUTES;

#[cfg(windows)]
fn open_directory(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .expect("open directory fixture")
}

#[cfg(windows)]
#[test]
fn test_owner_policy_windows_create_apply_verify_uses_exact_dacl_mask() {
    let fixture = tempdir().unwrap();
    let parent = open_directory(fixture.path());
    let policy =
        LocalOwnerAccessPolicy::new().with_windows_masks(OWNER_DIRECTORY_MASK, OWNER_FILE_MASK);
    let file = privacy_windows::create_owner_entry_at(
        &parent,
        OsStr::new("owner-policy-entry"),
        false,
        &policy,
    )
    .expect("create exact-owner file");

    privacy_windows::verify_owner_access(&file, false, &policy).expect("verify created owner ACL");
    privacy_windows::apply_owner_access(&file, false, &policy).expect("reapply exact owner ACL");
    privacy_windows::verify_owner_access(&file, false, &policy).expect("verify applied owner ACL");
}

#[cfg(windows)]
#[test]
fn test_owner_policy_windows_directory_create_apply_verify_uses_exact_dacl_mask() {
    let fixture = tempdir().unwrap();
    let parent = open_directory(fixture.path());
    let policy =
        LocalOwnerAccessPolicy::new().with_windows_masks(OWNER_DIRECTORY_MASK, OWNER_FILE_MASK);
    let directory = privacy_windows::create_owner_entry_at(
        &parent,
        OsStr::new("owner-policy-directory"),
        true,
        &policy,
    )
    .expect("create exact-owner directory");

    privacy_windows::verify_owner_access(&directory, true, &policy)
        .expect("verify created directory ACL");
    privacy_windows::apply_owner_access(&directory, true, &policy)
        .expect("reapply exact directory ACL");
    privacy_windows::verify_owner_access(&directory, true, &policy)
        .expect("verify applied directory ACL");
}

#[cfg(windows)]
#[test]
fn test_owner_policy_windows_apply_without_write_dac_fails_without_acl_expansion() {
    let fixture = tempdir().unwrap();
    let parent = open_directory(fixture.path());
    let policy = LocalOwnerAccessPolicy::new().with_windows_masks(0x0013_0189, 0x0013_0089);
    let file = privacy_windows::create_owner_entry_at(
        &parent,
        OsStr::new("owner-policy-read-control"),
        false,
        &policy,
    )
    .expect("create owner file with read-control access");

    assert!(privacy_windows::apply_owner_access(&file, false, &policy).is_err());
    privacy_windows::verify_owner_access(&file, false, &policy)
        .expect("failed apply must preserve exact ACL");
}

#[cfg(windows)]
#[test]
fn test_owner_policy_windows_missing_creation_rights_fail_before_mutation() {
    let fixture = tempdir().unwrap();
    let parent = open_directory(fixture.path());
    for (name, missing) in [
        ("owner-policy-no-read-control", 0x0002_0000),
        ("owner-policy-no-read-attributes", 0x0000_0080),
        ("owner-policy-no-delete", 0x0001_0000),
    ] {
        let mask = 0x0013_0189 & !missing;
        let policy = LocalOwnerAccessPolicy::new().with_windows_masks(mask, mask);
        let error =
            privacy_windows::create_owner_entry_at(&parent, OsStr::new(name), false, &policy)
                .expect_err("missing creation rights must fail before mutation");
        assert!(error.retained.is_none(), "no entry was created");
        assert!(fixture.path().join(name).symlink_metadata().is_err());
    }
}

#[cfg(windows)]
#[test]
fn test_owner_policy_windows_verification_failure_retains_created_resource() {
    let fixture = tempdir().unwrap();
    let parent = open_directory(fixture.path());
    let policy =
        LocalOwnerAccessPolicy::new().with_windows_masks(OWNER_DIRECTORY_MASK, OWNER_FILE_MASK);
    privacy_windows::fail_once_at(privacy_windows::FailurePoint::AclReadback);

    let error = privacy_windows::create_owner_entry_at(
        &parent,
        OsStr::new("owner-policy-recovery"),
        false,
        &policy,
    )
    .expect_err("injected verification failure");
    assert_eq!(error.source.to_string(), "injected AclReadback failure");
    assert!(
        error.retained.is_some(),
        "created object must retain its recovery owner"
    );
}
