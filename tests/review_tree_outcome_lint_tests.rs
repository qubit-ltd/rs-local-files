// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::tempdir;

mod support {
    pub(crate) mod consumer_lock;
    pub(crate) mod consumer_target;
}
use support::consumer_lock;
use support::consumer_target;

fn copy_fixture(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("consumer directory should be created");
    for entry in fs::read_dir(source).expect("fixture should be readable") {
        let entry = entry.expect("fixture entry should be readable");
        let target = destination.join(entry.file_name());
        if entry
            .file_type()
            .expect("fixture entry type should be readable")
            .is_dir()
        {
            copy_fixture(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("fixture file should be copied");
        }
    }
}

#[test]
fn test_tree_publish_outcome_must_use_in_external_consumer() {
    let temporary = tempdir().expect("isolated consumer workspace");
    let consumer = temporary.path().join("consumer");
    copy_fixture(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/tree_outcome_lint")
            .as_path(),
        &consumer,
    );
    let manifest = consumer.join("Cargo.toml");
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"));
    let manifest_text = fs::read_to_string(&manifest).expect("consumer manifest should be readable");
    let normalized_crate_path = crate_path.display().to_string().replace('\\', "/");
    assert!(!normalized_crate_path.contains('\\'));
    fs::write(&manifest, manifest_text.replace("../../..", &normalized_crate_path))
        .expect("consumer manifest should point at this crate");
    let lock = consumer.join("Cargo.lock");
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("crate lockfile should be readable");
    let reviewed_lock =
        consumer_lock::lock_with_parent_sources(include_str!("fixtures/tree_outcome_lint/Cargo.lock"), &parent_lock);
    fs::write(&lock, &reviewed_lock).expect("reviewed consumer lock should be written");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &temporary.path().join("target"),
    );

    let accepted = Command::new("cargo")
        .current_dir(temporary.path())
        .arg("check")
        .arg("--frozen")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--no-default-features")
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTDOCFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .expect("positive consumer check should start");
    assert!(
        accepted.status.success(),
        "explicitly inspecting the outcome should compile:\n{}\n{}",
        String::from_utf8_lossy(&accepted.stdout),
        String::from_utf8_lossy(&accepted.stderr)
    );
    assert_eq!(
        fs::read_to_string(&lock).expect("consumer lock remains readable"),
        reviewed_lock
    );

    let rejected = Command::new("cargo")
        .current_dir(temporary.path())
        .arg("check")
        .arg("--frozen")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--no-default-features")
        .arg("--features")
        .arg("drop-result")
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTDOCFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .expect("negative consumer check should start");
    let diagnostic = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        !rejected.status.success() && diagnostic.contains("unused_must_use"),
        "discarding the outcome should fail specifically for unused_must_use:\n{}\n{}",
        String::from_utf8_lossy(&rejected.stdout),
        diagnostic
    );
    assert_eq!(
        fs::read_to_string(&lock).expect("consumer lock remains readable"),
        reviewed_lock
    );

    let discarded_options = Command::new("cargo")
        .current_dir(temporary.path())
        .arg("check")
        .arg("--frozen")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--no-default-features")
        .arg("--features")
        .arg("drop-validation-options")
        .env("CARGO_TARGET_DIR", &target)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("RUSTDOCFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .expect("negative validation options check should start");
    let diagnostic = String::from_utf8_lossy(&discarded_options.stderr);
    assert!(
        !discarded_options.status.success() && diagnostic.contains("unused_must_use"),
        "discarding validation options should fail specifically for unused_must_use:\n{}\n{}",
        String::from_utf8_lossy(&discarded_options.stdout),
        diagnostic
    );
    assert_eq!(
        fs::read_to_string(&lock).expect("consumer lock remains readable"),
        reviewed_lock
    );
}
