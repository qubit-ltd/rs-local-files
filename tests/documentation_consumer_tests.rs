// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::sync::MutexGuard;

use tempfile::tempdir;

mod support {
    pub(crate) mod consumer_lock;
    pub(crate) mod consumer_target;
}

use support::consumer_lock;
use support::consumer_target;

const GUIDES: [(&str, &str); 2] = [
    ("English", include_str!("../doc/user_guide.md")),
    ("中文", include_str!("../doc/user_guide.zh_CN.md")),
];
const MANIFEST_START: &str = "# BEGIN executable application dependencies";
const MANIFEST_END: &str = "# END executable application dependencies";
const START: &str = "// BEGIN executable conditional write example";
const END: &str = "// END executable conditional write example";
const SEAL_START: &str = "// BEGIN executable seal cleanup helper";
const SEAL_END: &str = "// END executable seal cleanup helper";
const INSPECT_START: &str = "// BEGIN executable inspection cleanup helper";
const INSPECT_END: &str = "// END executable inspection cleanup helper";
const INTRO_DEPS_START: &str = "# BEGIN guide introductory dependencies";
const INTRO_DEPS_END: &str = "# END guide introductory dependencies";
const ASYNC_WALKER_DEPS_START: &str = "# BEGIN async walker consumer dependencies";
const ASYNC_WALKER_DEPS_END: &str = "# END async walker consumer dependencies";
const ASYNC_READER_START: &str = "// BEGIN executable async reader example";
const ASYNC_READER_END: &str = "// END executable async reader example";
const ASYNC_READER_FAILURE_START: &str = "// BEGIN executable async reader failure example";
const ASYNC_READER_FAILURE_END: &str = "// END executable async reader failure example";
const ASYNC_WALKER_FAILURE_START: &str = "// BEGIN executable async walker recovery example";
const ASYNC_WALKER_FAILURE_END: &str = "// END executable async walker recovery example";
const ASYNC_WRITER_START: &str = "// BEGIN executable async writer open example";
const ASYNC_WRITER_END: &str = "// END executable async writer open example";
const TREE_SYNC_START: &str = "// BEGIN executable tree sync example";
const TREE_SYNC_END: &str = "// END executable tree sync example";
const EXPORT_START: &str = "// BEGIN executable export example";
const EXPORT_END: &str = "// END executable export example";
#[cfg(target_os = "linux")]
const READONLY_RECOVERY_START: &str = "// BEGIN executable readonly stage recovery example";
#[cfg(target_os = "linux")]
const READONLY_RECOVERY_END: &str = "// END executable readonly stage recovery example";
const SENTINEL: &str = "QUBIT_LOCAL_FILES_DOCUMENTATION_CONSUMER_SENTINEL";
const ASYNC_OPEN_REPORT_TYPES: &str = r#"
#[derive(Debug)]
enum OpenOutcome<E> {
    Succeeded,
    Failed(E),
    ChildFailed(qubit_operation::ChildFailureSummary),
    Panicked(qubit_operation::PanicSummary),
    Stopped(qubit_operation::StopReport),
    ExecutionFailed(qubit_operation::ExecutionFailure),
}
struct AsyncOpenReport<E, C> {
    outcome: OpenOutcome<E>,
    close: Option<C>,
    traversal: Option<qubit_local_files::LocalResult<()>>,
    observer: Option<qubit_local_files::LocalResult<()>>,
    settlement: std::sync::Arc<qubit_operation::SettlementReport>,
    recoveries: Vec<qubit_operation::RecoveryHandle>,
}
"#;
// Regenerate this fixture from the documented dependencies when they change.
// Both consumers have the same package identity and use this reviewed graph.
const CONSUMER_LOCK: &str = include_str!("fixtures/documentation_consumer/Cargo.lock");
const INTRO_CONSUMER_LOCK: &str = include_str!("fixtures/documentation_consumer/introductory.Cargo.lock");
const ASYNC_WALKER_CONSUMER_LOCK: &str = include_str!("fixtures/documentation_consumer/async-walker.Cargo.lock");

// These tests invoke nested Cargo builds. Keeping them in one process-wide
// critical section avoids competing consumer builds and their temporary output
// trees when the test harness runs this integration binary in parallel.
static DOCUMENTATION_CONSUMER_LOCK: Mutex<()> = Mutex::new(());

fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    use std::sync::Arc;
    use std::task::Context;
    use std::task::Poll;
    use std::task::Wake;
    use std::task::Waker;

    struct ThreadWake(std::thread::Thread);
    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let mut future = Box::pin(future);
    let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::park(),
        }
    }
}

fn lock_documentation_consumer() -> MutexGuard<'static, ()> {
    DOCUMENTATION_CONSUMER_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn test_documented_writer_and_walker_open_failures_keep_typed_errors_and_settlement() {
    for (language, guide) in GUIDES {
        let writer = extract_marked(guide, ASYNC_WRITER_START, ASYNC_WRITER_END, language);
        let walker = extract_marked(guide, ASYNC_WALKER_FAILURE_START, ASYNC_WALKER_FAILURE_END, language);

        for (name, example, _resource) in [("writer", writer, "writer"), ("walker", walker, "walker")] {
            assert!(
                example.contains("OperationOutcome::Failed(error)"),
                "{language} {name} keeps the typed application error"
            );
            for variant in [
                "ChildFailed(failure)",
                "Panicked(panic)",
                "Stopped(report)",
                "ExecutionFailed(failure)",
            ] {
                assert!(
                    example.contains(&format!("OperationOutcome::{variant}")),
                    "{language} {name} handles {variant}"
                );
            }
            assert!(
                example.contains("let settlement = opening.wait_settlement().await"),
                "{language} {name} uses the shared settlement path"
            );
            assert!(
                example.contains("settlement.recoveries.to_vec()"),
                "{language} {name} returns recovery handles in the report"
            );
            assert!(
                example.contains("AsyncOpenReport { outcome, close"),
                "{language} {name} returns typed outcome and close result together"
            );
        }
        let writer_close = writer.find("drop(writer)").expect("writer example closes its resource");
        let settlement = writer
            .find("opening.wait_settlement().await")
            .expect("writer example waits for settlement");
        assert!(
            writer.contains("OperationOutcome::Stopped(report)"),
            "{language} preserves the typed stopped outcome"
        );
        let snapshot = writer
            .find("fact_observer.snapshot()")
            .expect("writer example copies the final observer snapshot");
        let observer_release = writer
            .find("drop(fact_observer)")
            .expect("writer example releases the observer after copying facts");
        assert!(writer_close < settlement && settlement < snapshot && snapshot < observer_release);
        let guide_design = include_str!("../doc/local_file_system_design.md");
        let guide_design_zh = include_str!("../doc/local_file_system_design.zh_CN.md");
        let design = if language == "English" {
            guide_design
        } else {
            guide_design_zh
        };
        assert!(design.contains("Stopped") || design.contains("停止"));
        assert!(design.contains("effect_record_error") || design.contains("登记错误"));
        assert!(
            guide.contains("target conflict can fail with no local effect")
                || guide.contains("目标冲突时，失败可能没有局部效果")
        );
        assert!(guide.contains("Existing parents") || guide.contains("父目录已存在"));
        assert!(guide.contains("effect_record_error") || guide.contains("登记错误"));
    }
}

#[cfg(feature = "test-support")]
#[test]
fn test_documented_late_stop_writer_consumer_retains_final_parent_facts() {
    use qubit_local_files::LocalExecutionConfig;
    use qubit_local_files::operation::AsyncLocalFileSystem;
    use qubit_local_files::operation::LocalIoExecutor;
    use qubit_local_files::operation::LocalOperationOptions;
    use qubit_local_files::operation::publish::LocalWriterCommitRequest;
    use qubit_local_files::options::LocalWriteMode;
    use qubit_local_files::options::LocalWriteOptions;
    use qubit_local_files::test_support::install_test_gate_for_filesystem;
    use qubit_operation::ManagerOptions;
    use qubit_operation::OperationManager;
    use qubit_operation::OperationOptions;
    use qubit_operation::OperationOutcome;
    use qubit_operation::StopReason;

    let _guard = lock_documentation_consumer();
    let directory = tempdir().expect("writer consumer directory is created");
    let root = directory
        .path()
        .canonicalize()
        .expect("writer consumer root is canonicalized");
    let target = root.join("created-parent/inner/output.txt");
    let manager = OperationManager::new(ManagerOptions::default()).expect("manager is created");
    let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default()).expect("executor is created");
    let filesystem = block_on(AsyncLocalFileSystem::host(executor)).expect("host facade is opened");
    let gate =
        install_test_gate_for_filesystem("lf7-writer-before-publish", &filesystem).expect("publish gate is installed");
    let mut options = OperationOptions::default();
    options.limits.effect_records = 1;
    let (mut operation, observer) = filesystem
        .submit_writer_commit(
            &manager,
            options,
            LocalWriterCommitRequest {
                path: target.clone(),
                options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace).with_create_parent(),
                bytes: b"never published".to_vec(),
            },
            LocalOperationOptions::default(),
        )
        .expect("writer operation is admitted");
    assert!(
        gate.wait_until_entered_timeout(std::time::Duration::from_secs(5)),
        "writer reaches the publication gate"
    );
    operation.request_stop(StopReason::UserCancelled);
    gate.release();

    assert!(matches!(
        operation.wait_outcome().expect("typed outcome is available"),
        OperationOutcome::Stopped(_)
    ));
    let settlement = operation.wait_settlement().expect("writer cleanup reaches settlement");
    let facts = observer.snapshot();
    assert_eq!(
        settlement
            .effects
            .iter()
            .map(|effect| (effect.description.as_str(), effect.fact))
            .collect::<Vec<_>>(),
        [("local writer parent creation", qubit_operation::EffectFact::Known)],
        "the accepted parent effect is final and known"
    );
    assert!(
        root.join("created-parent/inner").is_dir(),
        "the final parent effect remains visible"
    );
    assert!(!target.exists(), "the target remains unpublished after the late stop");
    assert_eq!(
        facts.publication,
        qubit_local_files::operation::LocalPublicationState::NotPublished
    );
    assert!(
        facts.modified_count >= 1,
        "parent mutation remains in the final fact snapshot: {facts:?}"
    );
    assert!(
        settlement.all_released(),
        "writer cleanup resources are closed before settlement completes"
    );
    drop(observer);
    drop(gate);

    // One accepted parent record fills the narrow scope; publication still
    // succeeds and its rejected manager record remains visible to the observer.
    let second_target = root.join("another-parent/inner/output.txt");
    let mut options = OperationOptions::default();
    options.limits.effect_records = 1;
    let (mut operation, observer) = filesystem
        .submit_writer_commit(
            &manager,
            options,
            LocalWriterCommitRequest {
                path: second_target.clone(),
                options: LocalWriteOptions::new(LocalWriteMode::CreateOrReplace).with_create_parent(),
                bytes: b"published".to_vec(),
            },
            LocalOperationOptions::default(),
        )
        .expect("second writer operation is admitted");
    assert!(matches!(
        operation.wait_outcome().expect("typed success outcome is available"),
        OperationOutcome::Succeeded(_)
    ));
    let settlement = operation.wait_settlement().expect("published writer cleanup settles");
    let facts = observer.snapshot();
    assert!(second_target.is_file());
    assert_eq!(
        facts.publication,
        qubit_local_files::operation::LocalPublicationState::Published
    );
    assert_eq!(
        facts.effect_record_error,
        Some(qubit_operation::EffectRecordError::CapacityExceeded)
    );
    assert!(settlement.all_released(), "published writer resources are closed");
    drop(observer);
}

#[test]
fn test_readme_quick_start_runs_as_a_consumer() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    for (index, (language, readme)) in [
        ("English", include_str!("../README.md")),
        ("中文", include_str!("../README.zh_CN.md")),
    ]
    .into_iter()
    .enumerate()
    {
        let dependencies = readme
            .split_once("```toml")
            .and_then(|(_, rest)| rest.split_once("```"))
            .map(|(manifest, _)| manifest.trim())
            .expect("README installation dependencies are fenced TOML");
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("README dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &format!("qubit-local-files = {{ path = \"{dependency_path}\" }}"),
        );
        let section = readme
            .split_once("## ")
            .and_then(|(_, rest)| rest.split_once("```rust"))
            .and_then(|(_, rest)| rest.split_once("```"))
            .map(|(code, _)| code.trim())
            .expect("README quick start is a fenced Rust example");
        assert!(
            section.starts_with("fn main() -> Result"),
            "{language} quick start has a visible main"
        );

        let project = workspace.path().join(format!("readme-consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        fs::write(
            project.join("Cargo.toml"),
            format!("[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"),
        )
        .expect("consumer manifest is written");
        fs::write(project.join("src/main.rs"), section).expect("README source is written verbatim");
        let lock_status = Command::new("cargo")
            .arg("generate-lockfile")
            .arg("--offline")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("offline consumer lock generation starts");
        assert!(
            lock_status.status.success(),
            "{language} README lock generation failed with {}\nstdout:\n{}\nstderr:\n{}",
            lock_status.status,
            String::from_utf8_lossy(&lock_status.stdout),
            String::from_utf8_lossy(&lock_status.stderr)
        );
        let consumer_lock = fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock is generated");
        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("consumer cargo process starts");
        assert!(
            status.status.success(),
            "{language} README consumer failed with {}\nstdout:\n{}\nstderr:\n{}\nLock diagnostic:\n{}",
            status.status,
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr),
            diagnose_consumer_lock_update(&project)
        );
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock,
            "{language} consumer must not change the reviewed dependency graph"
        );
    }
}

fn cargo_manifest_path(path: &str) -> String {
    let path = path
        .strip_prefix(r"\\?\UNC\")
        .map(|unc_path| format!(r"\\{unc_path}"))
        .or_else(|| path.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| path.to_owned());
    path.replace('\\', "\\\\").replace('"', "\\\"")
}

fn local_files_path_dependency(dependency_line: &str, path: &str) -> String {
    let published_version = format!("version = \"{}\"", env!("CARGO_PKG_VERSION"));
    assert!(
        dependency_line.contains(&published_version),
        "documented dependency matches the package version"
    );
    dependency_line.replace(&published_version, &format!("path = \"{path}\""))
}

fn candidate_operation_path_dependency(dependencies: &str, crate_path: &Path) -> String {
    let dependency_line = dependencies
        .lines()
        .find(|line| line.trim_start().starts_with("qubit-operation ="))
        .expect("async guide dependencies contain qubit-operation");
    let operation_path = cargo_manifest_path(
        &crate_path
            .parent()
            .expect("crate has a parent directory")
            .join("rs-operation")
            .to_string_lossy(),
    );
    dependencies.replace(
        dependency_line,
        &format!("qubit-operation = {{ version = \"^0.3\", path = \"{operation_path}\" }}"),
    )
}

fn diagnose_consumer_lock_update(project: &Path) -> String {
    fn entries(lock: &str) -> Vec<String> {
        lock.replace("\r\n", "\n")
            .split("\n[[package]]\n")
            .skip(1)
            .map(|entry| {
                let identity = entry.lines().take(3).collect::<Vec<_>>().join(" ");
                let dependencies = entry
                    .find("dependencies = [")
                    .and_then(|start| entry[start..].find(']').map(|end| &entry[start..start + end + 1]))
                    .unwrap_or("dependencies = []");
                format!("{identity} {dependencies}")
            })
            .collect()
    }

    let lock_path = project.join("Cargo.lock");
    let before = fs::read_to_string(&lock_path).unwrap_or_default();
    let result = Command::new("cargo")
        .arg("metadata")
        .arg("--offline")
        .arg("--format-version")
        .arg("1")
        .arg("--manifest-path")
        .arg(project.join("Cargo.toml"))
        .current_dir(project)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .output();
    let after = fs::read_to_string(&lock_path).unwrap_or_default();
    let result = match result {
        Ok(result) => result,
        Err(error) => return format!("cargo metadata diagnostic could not start: {error}"),
    };
    let before_entries = entries(&before);
    let after_entries = entries(&after);
    let changes = before_entries
        .iter()
        .filter(|entry| !after_entries.contains(entry))
        .map(|entry| format!("- {entry}"))
        .chain(
            after_entries
                .iter()
                .filter(|entry| !before_entries.contains(entry))
                .map(|entry| format!("+ {entry}")),
        )
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "cargo metadata --offline exited {}; lock entry changes:\n{}\nstderr:\n{}",
        result.status,
        if changes.is_empty() { "<none>" } else { &changes },
        String::from_utf8_lossy(&result.stderr)
    )
}

#[test]
fn test_cargo_manifest_path_normalizes_windows_extended_paths() {
    assert_eq!(cargo_manifest_path(r"\\?\D:\repo\crate"), r"D:\\repo\\crate");
    assert_eq!(
        cargo_manifest_path(r"\\?\UNC\server\share\crate"),
        r"\\\\server\\share\\crate"
    );
    assert_eq!(cargo_manifest_path("/workspace/crate"), "/workspace/crate");
}

#[test]
fn test_documented_conditional_write_runs_as_a_consumer_without_a_digest_feature() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(CONSUMER_LOCK, &parent_lock);
    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, MANIFEST_START, MANIFEST_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("marked dependencies contain qubit-local-files");
        assert_eq!(
            dependencies
                .lines()
                .filter(|line| line.trim_start().starts_with("qubit-local-files ="))
                .count(),
            1,
            "{language} dependency block has one qubit-local-files entry"
        );
        assert!(dependency_line.contains("features = [\"digest\"]"));
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &local_files_path_dependency(dependency_line, &dependency_path),
        );
        let visible_code = extract_marked(guide, START, END, language)
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                !line.starts_with("# ") && line != "#"
            })
            .filter(|line| !line.starts_with("// BEGIN ") && !line.starts_with("// END "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(visible_code.contains("open_conditional_writer"));
        assert!(visible_code.contains("candidate.open_reader()"));
        assert!(visible_code.contains("assert_eq!(std::fs::read(&path)?, b\"C\")"));

        let project = workspace.path().join(format!("consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        let manifest = format!(
            "[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"
        );
        fs::write(project.join("Cargo.toml"), manifest).expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        let source = format!(
            "fn main() -> Result<(), Box<dyn std::error::Error>> {{\n{visible_code}\nstd::fs::write(std::env::var(\"{SENTINEL}\")?, b\"conditional example completed\")?;\nOk(())\n}}\n"
        );
        fs::write(project.join("src/main.rs"), source).expect("consumer source is written");

        let sentinel = workspace.path().join(format!("completed-{index}.sentinel"));
        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            // CI sanitizer suites set rustc flags for the parent target. The
            // consumer is a fresh host build and must not inherit them.
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .env(SENTINEL, &sentinel)
            .output()
            .expect("consumer cargo process starts");
        if !status.status.success() {
            panic!(
                "{language} consumer failed with {}\nstdout:\n{}\nstderr:\n{}\nLock resolution diagnostic:\n{}",
                status.status,
                String::from_utf8_lossy(&status.stdout),
                String::from_utf8_lossy(&status.stderr),
                diagnose_consumer_lock_update(&project)
            );
        }
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock,
            "{language} consumer must not change the reviewed dependency graph"
        );
        assert_eq!(
            fs::read(&sentinel).expect("consumer completion sentinel exists"),
            b"conditional example completed"
        );
    }
}

#[test]
fn test_documented_failed_seal_cleanup_retains_owner_for_retry() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(CONSUMER_LOCK, &parent_lock);

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, MANIFEST_START, MANIFEST_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("marked dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &local_files_path_dependency(dependency_line, &dependency_path)
                .replace("features = [\"digest\"]", "features = [\"digest\", \"test-support\"]"),
        );
        let helper = extract_marked(guide, SEAL_START, SEAL_END, language);
        let project = workspace.path().join(format!("seal-consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        let manifest = format!(
            "[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"
        );
        fs::write(project.join("Cargo.toml"), manifest).expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        let source = format!(
            r#"{helper}
fn main() -> Result<(), Box<dyn std::error::Error>> {{
    use std::path::Path;
    use std::path::PathBuf;

    use qubit_local_files::LocalFileSystem;
    use qubit_local_files::options::LocalTempFileOptions;
    use qubit_local_files::outcome::LocalTempSourceState;
    use qubit_local_files::test_support::install_test_fault;
    use tempfile::tempdir;

    for rooted in [false, true] {{
        let parent = tempdir()?;
        let filesystem = if rooted {{ LocalFileSystem::rooted(parent.path())? }} else {{ LocalFileSystem::host()? }};
        let requested_parent = if rooted {{ Path::new("") }} else {{ parent.path() }};
        let mut temporary = filesystem.create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(requested_parent))?;
        let resource_native = if rooted {{
            parent.path().join(temporary.path().strip_prefix(std::path::MAIN_SEPARATOR_STR)?)
        }} else {{ temporary.path().to_path_buf() }};
        let native_sandbox: PathBuf = resource_native.parent().expect("sandbox parent exists").to_path_buf();
        temporary.close();
        let failure = temporary.seal_with_options(&qubit_local_files::LocalSealOptions::new())
            .expect_err("a closed writer must fail to seal");

        cleanup_failed_seal(failure).expect("cleanup succeeds without a fault");
        assert!(!native_sandbox.exists());

        let mut temporary = filesystem.create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(requested_parent))?;
        let resource_native = if rooted {{
            parent.path().join(temporary.path().strip_prefix(std::path::MAIN_SEPARATOR_STR)?)
        }} else {{ temporary.path().to_path_buf() }};
        let native_sandbox: PathBuf = resource_native.parent().expect("sandbox parent exists").to_path_buf();
        temporary.close();
        let failure = temporary.seal_with_options(&qubit_local_files::LocalSealOptions::new())
            .expect_err("a closed writer must fail to seal");
        let fault = install_test_fault("temp-file-sandbox-remove")?;
        let pending = cleanup_failed_seal(failure).expect_err("sandbox removal should fail");
        assert_eq!(pending.cause.operation(), qubit_local_files::error::LocalFileOperation::Cleanup);
        assert_eq!(pending.resource.source_state(), LocalTempSourceState::CleanupRequired);
        assert!(native_sandbox.exists());
        assert!(
            std::error::Error::source(&*pending)
                .expect("the application error exposes its cleanup cause")
                .is::<qubit_local_files::LocalFileError>()
        );
        drop(fault);
        let fault = install_test_fault("temp-file-sandbox-remove")?;
        let pending = retry_pending_seal_cleanup(pending as Box<dyn std::error::Error>)
            .expect_err("the second sandbox removal should fail");
        let mut pending = pending
            .downcast::<PendingSealCleanup>()
            .expect("a failed retry must still own the resource");
        assert_eq!(pending.cause.operation(), qubit_local_files::error::LocalFileOperation::Cleanup);
        assert_eq!(pending.resource.source_state(), LocalTempSourceState::CleanupRequired);
        assert!(native_sandbox.exists());
        assert!(
            std::error::Error::source(&*pending)
                .expect("the retry error exposes its updated cleanup cause")
                .is::<qubit_local_files::LocalFileError>()
        );
        drop(fault);
        pending.resource.cleanup()?;
        assert!(!native_sandbox.exists());
        assert_eq!(pending.resource.source_state(), LocalTempSourceState::Released);
    }}
    std::fs::write(std::env::var("{SENTINEL}")?, b"seal cleanup helper completed")?;
    Ok(())
}}
"#
        );
        fs::write(project.join("src/main.rs"), source).expect("consumer source is written");
        let sentinel = workspace.path().join(format!("seal-completed-{index}.sentinel"));
        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .env(SENTINEL, &sentinel)
            .output()
            .expect("consumer cargo process starts");
        assert!(
            status.status.success(),
            "{language} seal consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
            status.status,
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock,
            "{language} consumer must not change the reviewed dependency graph"
        );
        assert_eq!(
            fs::read(&sentinel).expect("consumer completion sentinel exists"),
            b"seal cleanup helper completed"
        );
    }
}

#[test]
fn test_documented_inspection_cleanup_retains_owner_for_retry() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(CONSUMER_LOCK, &parent_lock);

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, MANIFEST_START, MANIFEST_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("marked dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &local_files_path_dependency(dependency_line, &dependency_path)
                .replace("features = [\"digest\"]", "features = [\"digest\", \"test-support\"]"),
        );
        let helper = extract_marked(guide, INSPECT_START, INSPECT_END, language);
        let project = workspace.path().join(format!("inspect-consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        let manifest = format!(
            "[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"
        );
        fs::write(project.join("Cargo.toml"), manifest).expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        let source = format!(
            r#"{helper}
fn main() -> Result<(), Box<dyn std::error::Error>> {{
    use std::io;

    use qubit_local_files::test_support::install_test_fault;

    let mut inspection_path_was_present = false;
    assert_eq!(inspect_staged(b"payload", |path| {{
        inspection_path_was_present = path.exists();
        std::fs::read(path)
    }}).expect("successful inspection"), b"payload");
    assert!(inspection_path_was_present);

    let mut failure = inspect_staged::<()>(b"payload", |_| Err(io::Error::other("inspect failed")))
        .expect_err("inspection failure is retained");
    assert_eq!(failure.primary.as_ref().unwrap().to_string(), "inspect failed");
    assert!(failure.pending.is_none());

    let mut native_sandbox = None;
    let mut failure = {{
        let fault = install_test_fault("temp-file-sandbox-remove")?;
        let result = inspect_staged(b"payload", |path| {{
            native_sandbox = path.parent().map(std::path::Path::to_path_buf);
            Ok(())
        }}).expect_err("cleanup fault is retained after successful inspection");
        drop(fault);
        result
    }};
    assert!(failure.primary.is_none());
    assert_eq!(failure.local.as_ref().unwrap().operation(), qubit_local_files::error::LocalFileOperation::Cleanup);
    assert!(failure.pending.is_some());
    let sandbox = native_sandbox.expect("sandbox path observed");
    assert!(sandbox.exists());
    assert!(failure.retry_cleanup());
    assert!(!sandbox.exists());

    let mut native_sandbox = None;
    let mut failure = {{
        let fault = install_test_fault("temp-file-sandbox-remove")?;
        let result = inspect_staged::<()>(b"payload", |path| {{
            native_sandbox = path.parent().map(std::path::Path::to_path_buf);
            Err(io::Error::other("inspect primary"))
        }}).expect_err("cleanup fault retains its owner");
        drop(fault);
        result
    }};
    assert_eq!(failure.primary.as_ref().unwrap().to_string(), "inspect primary");
    assert_eq!(failure.local.as_ref().unwrap().operation(), qubit_local_files::error::LocalFileOperation::Cleanup);
    assert!(failure.pending.is_some());
    let sandbox = native_sandbox.expect("sandbox path observed");
    assert!(sandbox.exists());
    {{
        let fault = install_test_fault("temp-file-sandbox-remove")?;
        assert!(!failure.retry_cleanup());
        drop(fault);
    }}
    assert!(failure.pending.is_some());
    assert_eq!(failure.primary.as_ref().unwrap().to_string(), "inspect primary");
    assert!(failure.retry_cleanup());
    assert!(failure.pending.is_none());
    assert!(!sandbox.exists());
    assert_eq!(failure.primary.as_ref().unwrap().to_string(), "inspect primary");

    let mut inspection_ran = false;
    let mut failure = {{
        let fault = install_test_fault("temp-identity-file-cleanup")?;
        let result = inspect_staged::<()>(b"payload", |_| {{
            inspection_ran = true;
            Ok(())
        }}).expect_err("creation failure retains its recovery owner");
        drop(fault);
        result
    }};
    assert!(!inspection_ran);
    let creation_error = failure.local.as_ref().expect("creation error is retained");
    assert_eq!(creation_error.operation(), qubit_local_files::error::LocalFileOperation::CreateTempFile);
    let creation_error_text = creation_error.to_string();
    let historical_cleanup = creation_error.cleanup_error().expect("creation error retains its historical cleanup error").to_string();
    assert!(failure.pending.is_none());
    assert!(failure.creation_cleanup_error.is_none());
    let recovery = failure.creation_recovery.as_ref().expect("creation recovery owner is retained");
    let recovery_path = recovery.path().parent().expect("recovery file has a sandbox").to_path_buf();
    let blocker = recovery_path.join("inspection-cleanup-test-blocker");
    std::fs::write(&blocker, b"owned by this test")?;
    assert!(!failure.retry_cleanup(), "a nonempty sandbox still needs cleanup");
    assert!(failure.creation_recovery.is_some(), "failed retry retains its owner");
    assert_eq!(failure.creation_cleanup_error.as_ref().unwrap().operation(), qubit_local_files::error::LocalFileOperation::Cleanup);
    assert_ne!(failure.creation_cleanup_error.as_ref().unwrap().to_string(), historical_cleanup);
    assert_eq!(failure.local.as_ref().unwrap().operation(), qubit_local_files::error::LocalFileOperation::CreateTempFile);
    assert_eq!(failure.local.as_ref().unwrap().to_string(), creation_error_text);
    assert_eq!(failure.local.as_ref().unwrap().cleanup_error().unwrap().to_string(), historical_cleanup);
    assert!(blocker.exists());
    std::fs::remove_file(&blocker)?;
    assert!(failure.retry_cleanup());
    assert!(failure.creation_recovery.is_none());
    assert!(failure.creation_cleanup_error.is_none());
    assert_eq!(failure.local.as_ref().unwrap().operation(), qubit_local_files::error::LocalFileOperation::CreateTempFile);
    assert_eq!(failure.local.as_ref().unwrap().to_string(), creation_error_text);
    assert_eq!(failure.local.as_ref().unwrap().cleanup_error().unwrap().to_string(), historical_cleanup);
    assert!(!recovery_path.exists());
    assert!(failure.retry_cleanup(), "retry is idempotent after recovery");
    std::fs::write(std::env::var("{SENTINEL}")?, b"inspection cleanup completed")?;
    Ok(())
}}
"#
        );
        fs::write(project.join("src/main.rs"), source).expect("consumer source is written");
        let sentinel = workspace.path().join(format!("inspect-completed-{index}.sentinel"));
        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .env(SENTINEL, &sentinel)
            .output()
            .expect("consumer cargo process starts");
        assert!(
            status.status.success(),
            "{language} inspection consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
            status.status,
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock
        );
        assert_eq!(
            fs::read(&sentinel).expect("consumer completion sentinel exists"),
            b"inspection cleanup completed"
        );
    }
}

#[test]
fn test_documented_tree_sync_compiles_with_introductory_dependencies() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(INTRO_CONSUMER_LOCK, &parent_lock);

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, INTRO_DEPS_START, INTRO_DEPS_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("introductory dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &format!("qubit-local-files = {{ path = \"{dependency_path}\" }}"),
        );
        let code = extract_marked(guide, TREE_SYNC_START, TREE_SYNC_END, language);
        assert!(code.contains("sync_tree_with_options"));
        let project = workspace.path().join(format!("tree-sync-consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        fs::write(
            project.join("Cargo.toml"),
            format!("[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"),
        )
        .expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        fs::write(
            project.join("src/main.rs"),
            format!("fn main() -> Result<(), Box<dyn std::error::Error>> {{\n{code}\nOk(())\n}}\n"),
        )
        .expect("consumer source is written");
        let status = Command::new("cargo")
            .arg("check")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("consumer cargo process starts");
        if !status.status.success() {
            panic!(
                "{language} tree sync consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
                status.status,
                String::from_utf8_lossy(&status.stdout),
                String::from_utf8_lossy(&status.stderr)
            );
        }
    }
}

#[test]
fn test_documented_async_reader_examples_execute_as_consumers() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(ASYNC_WALKER_CONSUMER_LOCK, &parent_lock);

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, ASYNC_WALKER_DEPS_START, ASYNC_WALKER_DEPS_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("async walker dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &local_files_path_dependency(dependency_line, &dependency_path),
        );
        let dependencies = candidate_operation_path_dependency(&dependencies, &crate_path);
        let fixture = workspace.path().join(format!("async-reader-fixture-{index}"));
        fs::create_dir_all(&fixture).expect("reader fixture directory is created");
        fs::write(fixture.join("input.txt"), b"reader input").expect("reader fixture input is written");
        let code = extract_marked(guide, ASYNC_READER_START, ASYNC_READER_END, language).replace(
            "PathBuf::from(\"input.txt\")",
            &format!("PathBuf::from({:?})", fixture.join("input.txt").to_string_lossy()),
        );
        let project = workspace.path().join(format!("async-reader-consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        fs::write(
            project.join("Cargo.toml"),
            format!(
                "[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"
            ),
        )
        .expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        let source = format!(
            "use std::future::Future;\nuse std::sync::Arc;\nuse std::task::{{Context, Poll, Wake, Waker}};\n{ASYNC_OPEN_REPORT_TYPES}\nasync fn example() -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, std::io::Result<()>>, Box<dyn std::error::Error>> {{\n{code}\n}}\nstruct ThreadWake(std::thread::Thread);\nimpl Wake for ThreadWake {{ fn wake(self: Arc<Self>) {{ self.0.unpark(); }} fn wake_by_ref(self: &Arc<Self>) {{ self.0.unpark(); }} }}\nfn block_on<T>(future: impl Future<Output = T>) -> T {{ let mut future = Box::pin(future); let waker = Waker::from(Arc::new(ThreadWake(std::thread::current()))); let mut context = Context::from_waker(&waker); loop {{ match future.as_mut().poll(&mut context) {{ Poll::Ready(value) => return value, Poll::Pending => std::thread::park(), }} }} }}\nfn main() {{ let report = block_on(example()).expect(\"documented reader open, close, and settlement succeed\"); assert!(matches!(report.outcome, OpenOutcome::Succeeded)); assert!(report.close.expect(\"reader was acquired and closed\").is_ok()); assert!(report.settlement.all_released()); assert!(report.recoveries.is_empty()); }}\n"
        );
        fs::write(project.join("src/main.rs"), source).expect("consumer source is written");

        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("consumer cargo process starts");
        if !status.status.success() {
            panic!(
                "{language} async reader consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
                status.status,
                String::from_utf8_lossy(&status.stdout),
                String::from_utf8_lossy(&status.stderr)
            );
        }
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock,
            "{language} async reader consumer must not change the reviewed dependency graph"
        );
    }
}

#[test]
fn test_documented_async_reader_failure_executes_as_consumer() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(ASYNC_WALKER_CONSUMER_LOCK, &parent_lock);

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, ASYNC_WALKER_DEPS_START, ASYNC_WALKER_DEPS_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("async reader dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &local_files_path_dependency(dependency_line, &dependency_path),
        );
        let dependencies = candidate_operation_path_dependency(&dependencies, &crate_path);
        let code = extract_marked(guide, ASYNC_READER_FAILURE_START, ASYNC_READER_FAILURE_END, language)
            .replace("PathBuf::from(\"missing-input.txt\")", "input.clone()");
        let project = workspace.path().join(format!("async-reader-failure-consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        fs::write(
            project.join("Cargo.toml"),
            format!("[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"),
        )
        .expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        let source = format!(
            "use std::future::Future;\nuse std::sync::Arc;\nuse std::task::{{Context, Poll, Wake, Waker}};\n{ASYNC_OPEN_REPORT_TYPES}\nasync fn example(input: std::path::PathBuf) -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, std::io::Result<()>>, Box<dyn std::error::Error>> {{\n{code}\n}}\nstruct ThreadWake(std::thread::Thread);\nimpl Wake for ThreadWake {{ fn wake(self: Arc<Self>) {{ self.0.unpark(); }} fn wake_by_ref(self: &Arc<Self>) {{ self.0.unpark(); }} }}\nfn block_on<T>(future: impl Future<Output = T>) -> T {{ let mut future = Box::pin(future); let waker = Waker::from(Arc::new(ThreadWake(std::thread::current()))); let mut context = Context::from_waker(&waker); loop {{ match future.as_mut().poll(&mut context) {{ Poll::Ready(value) => return value, Poll::Pending => std::thread::park(), }} }} }}\nfn main() {{ let directory = tempfile::tempdir().unwrap(); let missing = block_on(example(directory.path().join(\"missing.txt\"))).expect(\"missing-source outcome is reported\"); match missing.outcome {{ OpenOutcome::Failed(error) => assert_eq!(error.kind(), qubit_local_files::error::LocalFileErrorKind::NotFound), other => panic!(\"expected typed NotFound, got {{other:?}}\") }} assert!(missing.settlement.all_released()); assert!(missing.recoveries.is_empty()); assert!(missing.close.is_none()); let existing_path = directory.path().join(\"existing.txt\"); std::fs::write(&existing_path, b\"input\").unwrap(); let unexpected_success = block_on(example(existing_path)).expect(\"unexpected reader success still returns the common report\"); assert!(matches!(unexpected_success.outcome, OpenOutcome::Succeeded)); assert!(unexpected_success.close.expect(\"unexpectedly acquired reader is closed\").is_ok()); assert!(unexpected_success.settlement.all_released()); }}\n"
        );
        fs::write(project.join("src/main.rs"), source).expect("consumer source is written");

        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("consumer cargo process starts");
        assert!(
            status.status.success(),
            "{language} controlled reader failure consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
            status.status,
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock,
            "{language} controlled reader failure consumer must not change the reviewed dependency graph"
        );
    }
}

#[test]
fn test_documented_async_writer_and_walker_open_failures_execute_as_consumers() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(ASYNC_WALKER_CONSUMER_LOCK, &parent_lock);

    for (language_index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, ASYNC_WALKER_DEPS_START, ASYNC_WALKER_DEPS_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("async guide dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &local_files_path_dependency(dependency_line, &dependency_path),
        );
        let dependencies = candidate_operation_path_dependency(&dependencies, &crate_path);

        for (example_index, (name, code, signature, setup, main)) in [
            (
                "writer",
                extract_marked(guide, ASYNC_WRITER_START, ASYNC_WRITER_END, language),
                "async fn example(output: std::path::PathBuf) -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, std::io::Result<()>>, Box<dyn std::error::Error>>",
                "use qubit_local_files::options::{LocalWriteMode, LocalWriteOptions};\nuse qubit_local_files::{AsyncLocalFileSystem, LocalExecutionConfig, LocalIoExecutor};\nuse qubit_operation::{ManagerOptions, OperationManager, OperationOptions, OperationOutcome};\nlet manager = OperationManager::new(ManagerOptions::default())?;\nlet executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())?;\nlet filesystem = AsyncLocalFileSystem::host(executor).await?;\nlet (opening, fact_observer) = filesystem.submit_open_writer(&manager, OperationOptions::default(), output, LocalWriteOptions::new(LocalWriteMode::CreateOrReplace))?;\nlet mut opening = opening.into_async();",
                "let directory = tempfile::tempdir().unwrap();\nlet report = block_on(example(directory.path().join(\"missing-parent/output.txt\"))).expect(\"accepted writer request returns its report\");\nmatch report.outcome { OpenOutcome::Failed(error) => assert_eq!(error.kind(), qubit_local_files::error::LocalFileErrorKind::NotFound), other => panic!(\"expected typed writer NotFound, got {other:?}\") }\nassert!(report.settlement.all_released());\nassert!(report.close.is_none());\nassert!(report.recoveries.is_empty());",
            ),
            (
                "walker",
                extract_marked(guide, ASYNC_WALKER_FAILURE_START, ASYNC_WALKER_FAILURE_END, language),
                "async fn example(root: std::path::PathBuf) -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, qubit_local_files::LocalResult<()>>, Box<dyn std::error::Error>>",
                "",
                "let directory = tempfile::tempdir().unwrap();\nlet report = block_on(example(directory.path().join(\"missing\"))).expect(\"accepted walker request returns its report\");\nmatch report.outcome { OpenOutcome::Failed(error) => assert_eq!(error.kind(), qubit_local_files::error::LocalFileErrorKind::NotFound), other => panic!(\"expected typed walker NotFound, got {other:?}\") }\nassert!(report.settlement.all_released());\nassert!(report.close.is_none());\nassert!(report.recoveries.is_empty());",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let code = code.replace("PathBuf::from(\".\")", "root.clone()");
            assert!(code.contains("OperationOutcome::Failed(error)"), "{language} {name} example handles typed open failure");
            assert!(code.contains("wait_settlement().await"), "{language} {name} failure waits for settlement");
            let body = if name == "writer" {
                format!("{setup}\n{code}")
            } else {
                code
            };
            let source = format!(
                "use std::future::Future;\nuse std::sync::Arc;\nuse std::task::{{Context, Poll, Wake, Waker}};\n{ASYNC_OPEN_REPORT_TYPES}\n{signature} {{\n{body}\n}}\nstruct ThreadWake(std::thread::Thread);\nimpl Wake for ThreadWake {{ fn wake(self: Arc<Self>) {{ self.0.unpark(); }} fn wake_by_ref(self: &Arc<Self>) {{ self.0.unpark(); }} }}\nfn block_on<T>(future: impl Future<Output = T>) -> T {{ let mut future = Box::pin(future); let waker = Waker::from(Arc::new(ThreadWake(std::thread::current()))); let mut context = Context::from_waker(&waker); loop {{ match future.as_mut().poll(&mut context) {{ Poll::Ready(value) => return value, Poll::Pending => std::thread::park(), }} }} }}\nfn main() {{ {main} }}\n"
            );
            let project = workspace.path().join(format!("async-{name}-open-failure-{language_index}-{example_index}"));
            fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
            fs::write(
                project.join("Cargo.toml"),
                format!("[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"),
            )
            .expect("consumer manifest is written");
            fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
            fs::write(project.join("src/main.rs"), source).expect("consumer source is written");
            let status = Command::new("cargo")
                .arg("run")
                .arg("--frozen")
                .arg("--manifest-path")
                .arg(project.join("Cargo.toml"))
                .current_dir(&project)
                .env("CARGO_TARGET_DIR", &target)
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_BUILD_TARGET")
                .output()
                .expect("consumer cargo process starts");
            assert!(
                status.status.success(),
                "{language} async {name} open-failure consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
                status.status,
                String::from_utf8_lossy(&status.stdout),
                String::from_utf8_lossy(&status.stderr)
            );
            assert_eq!(
                fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
                consumer_lock,
                "{language} async {name} consumer must not change the reviewed dependency graph"
            );
        }
    }
}

#[test]
fn test_documented_async_walker_preserves_dual_failures_and_recovery() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(ASYNC_WALKER_CONSUMER_LOCK, &parent_lock);

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, ASYNC_WALKER_DEPS_START, ASYNC_WALKER_DEPS_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("async walker dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &local_files_path_dependency(dependency_line, &dependency_path),
        );
        let dependencies = candidate_operation_path_dependency(&dependencies, &crate_path);
        let dependencies = dependencies.replace("features = [\"async\"]", "features = [\"async\", \"test-support\"]");
        let directory = workspace.path().join(format!("walker-fixture-{index}"));
        fs::create_dir_all(&directory).expect("walker fixture directory is created");
        fs::write(directory.join("entry"), b"entry").expect("walker fixture entry is written");

        let code = extract_marked(guide, ASYNC_WALKER_FAILURE_START, ASYNC_WALKER_FAILURE_END, language)
            .replace(
                "PathBuf::from(\".\")",
                &format!("PathBuf::from({:?})", directory.to_string_lossy()),
            )
            .replace(
                "let traversal:",
                "let walk_fault = qubit_local_files::test_support::install_test_fault_shared(\"walker-entry\").unwrap();\nlet traversal:",
            )
            .replace(
                "let close = walker.close().await;",
                "drop(walk_fault);\nlet close_fault = qubit_local_files::test_support::install_test_fault_shared(\"walker-cleanup-panic\").unwrap();\nlet close = walker.close().await;\ndrop(close_fault);",
            );
        assert!(
            code.contains("settlement.recoveries.to_vec()"),
            "{language} walker example returns retained recovery handles"
        );
        assert!(
            code.contains("OperationOutcome::ExecutionFailed(failure)"),
            "{language} walker example settles executor failures"
        );
        assert!(
            code.contains("recovery.try_retry()"),
            "{language} walker guidance exposes the T3 cleanup retry"
        );
        assert!(
            code.contains("attempt.wait_async().await"),
            "{language} walker observes the same recovery attempt asynchronously"
        );
        assert!(
            code.contains("let close = walker.close().await") && code.contains("AsyncOpenReport { outcome, close"),
            "{language} walker preserves its initial close diagnostic independently of retry"
        );
        assert!(
            code.contains("traversal") && code.contains("close") && code.contains("settlement.recoveries.to_vec()"),
            "{language} walker returns typed traversal and close diagnostics with recovery ownership"
        );

        let project = workspace.path().join(format!("async-walker-failure-consumer-{index}"));
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        fs::write(
            project.join("Cargo.toml"),
            format!(
                "[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"
            ),
        )
        .expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");

        let mut source = String::from(
            "use std::future::Future;\nuse std::sync::Arc;\nuse std::task::{Context, Poll, Wake, Waker};\n",
        );
        source.push_str(ASYNC_OPEN_REPORT_TYPES);
        source.push_str("\nasync fn example() -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, qubit_local_files::LocalResult<()>>, Box<dyn std::error::Error>> {\n");
        source.push_str(&code);
        source.push_str(
            "\n}\nstruct ThreadWake(std::thread::Thread);\nimpl Wake for ThreadWake {\n    fn wake(self: Arc<Self>) { self.0.unpark(); }\n    fn wake_by_ref(self: &Arc<Self>) { self.0.unpark(); }\n}\nfn block_on<T>(future: impl Future<Output = T>) -> T {\n    let mut future = Box::pin(future);\n    let waker = Waker::from(Arc::new(ThreadWake(std::thread::current())));\n    let mut context = Context::from_waker(&waker);\n    loop {\n        match future.as_mut().poll(&mut context) {\n            Poll::Ready(value) => return value,\n            Poll::Pending => std::thread::park(),\n        }\n    }\n}\nfn main() {\n    let report = block_on(example()).expect(\"the documented flow returns settlement\");\n    let traversal = report.traversal.expect(\"walker was acquired\").expect_err(\"injected traversal failure\").to_string();\n    let close = report.close.expect(\"walker close was attempted\").expect_err(\"injected cleanup failure\").to_string();\n    let observer = report.observer.expect(\"close observer was acquired\").expect_err(\"observer sees close failure\").to_string();\n    assert!(traversal.contains(\"injected walker directory entry failure\"), \"{traversal:?}\");\n    assert!(close.contains(\"Unconfirmed: local walker cleanup task panicked\"), \"{close:?}\");\n    assert_eq!(close, observer, \"the observer sees the same close result\");\n    assert_eq!(report.recoveries.len(), 1, \"settlement retains the failed walker owner\");\n    let settlement_id = report.settlement.recoveries[0].id();\n    let handed_off = report.recoveries.into_iter().next().expect(\"recovery handle is handed to the caller\");\n    assert_eq!(handed_off.id(), settlement_id, \"the handed-off handle retains settlement recovery identity\");\n}\n",
        );
        fs::write(project.join("src/main.rs"), source).expect("consumer source is written");

        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("consumer cargo process starts");
        assert!(
            status.status.success(),
            "{language} dual-failure consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
            status.status,
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock,
            "{language} async walker failure consumer must not change the reviewed dependency graph"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn test_documented_readonly_stage_recovery_preserves_destination() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(INTRO_CONSUMER_LOCK, &parent_lock);

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, INTRO_DEPS_START, INTRO_DEPS_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("introductory dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &format!("qubit-local-files = {{ path = \"{dependency_path}\" }}"),
        );
        let code = extract_marked(guide, READONLY_RECOVERY_START, READONLY_RECOVERY_END, language)
            .lines()
            .filter(|line| !line.trim_start().starts_with("# "))
            .collect::<Vec<_>>()
            .join("\n");
        let project = workspace.path().join(format!("readonly-recovery-consumer-{index}"));
        let sentinel = project.join("consumer.sentinel");
        let sentinel_path = sentinel.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
        fs::create_dir_all(project.join("src")).expect("consumer source directory is created");
        fs::write(
            project.join("Cargo.toml"),
            format!("[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"),
        )
        .expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        fs::write(
            project.join("src/main.rs"),
            format!("fn main() -> Result<(), Box<dyn std::error::Error>> {{\n{code}\nstd::fs::write(\"{sentinel_path}\", b\"readonly stage recovery completed\")?;\nOk(())\n}}\n"),
        )
        .expect("consumer source is written");
        let status = Command::new("cargo")
            .arg("run")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove(SENTINEL)
            .output()
            .expect("consumer cargo process starts");
        assert!(
            status.status.success(),
            "{language} read-only recovery consumer failed with {}\nstdout:\n{}\nstderr:\n{}",
            status.status,
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );
        assert_eq!(
            fs::read(&sentinel).expect("consumer completion sentinel exists"),
            b"readonly stage recovery completed"
        );
    }
}

#[test]
fn test_documented_export_runs_twice_in_existing_output_directory() {
    let _guard = lock_documentation_consumer();
    let crate_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .canonicalize()
        .expect("the tested crate path is canonicalized");
    let workspace = tempdir().expect("consumer workspace is created");
    let target = consumer_target::select_cargo_target_dir(
        std::env::var_os("CARGO_TARGET_DIR").as_deref(),
        &workspace.path().join("target"),
    );
    let parent_lock = fs::read_to_string(crate_path.join("Cargo.lock")).expect("the tested crate has a lockfile");
    let consumer_lock = consumer_lock::lock_with_parent_sources(INTRO_CONSUMER_LOCK, &parent_lock);
    let mut failures = Vec::new();

    for (index, (language, guide)) in GUIDES.into_iter().enumerate() {
        let dependencies = extract_marked(guide, INTRO_DEPS_START, INTRO_DEPS_END, language);
        let dependency_line = dependencies
            .lines()
            .find(|line| line.trim_start().starts_with("qubit-local-files ="))
            .expect("introductory dependencies contain qubit-local-files");
        let dependency_path = cargo_manifest_path(&crate_path.to_string_lossy());
        let dependencies = dependencies.replace(
            dependency_line,
            &format!("qubit-local-files = {{ path = \"{dependency_path}\" }}"),
        );
        let code = extract_marked(guide, EXPORT_START, EXPORT_END, language)
            .lines()
            .filter(|line| {
                let line = line.trim_start();
                !line.starts_with("# ") && line != "#"
            })
            .filter(|line| !line.starts_with("// BEGIN ") && !line.starts_with("// END "))
            .collect::<Vec<_>>()
            .join("\n");
        let project = workspace.path().join(format!("export-consumer-{index}"));
        let source_directory = project.join("src");
        fs::create_dir_all(&source_directory).expect("consumer source directory is created");
        fs::write(
            project.join("Cargo.toml"),
            format!("[package]\nname = \"documentation-consumer\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n{dependencies}"),
        )
        .expect("consumer manifest is written");
        fs::write(project.join("Cargo.lock"), &consumer_lock).expect("reviewed consumer lock is written");
        fs::write(
            source_directory.join("main.rs"),
            format!("fn main() -> Result<(), Box<dyn std::error::Error>> {{\n{code}\nOk(())\n}}\n"),
        )
        .expect("consumer source is written");
        let status = Command::new("cargo")
            .arg("build")
            .arg("--frozen")
            .arg("--manifest-path")
            .arg(project.join("Cargo.toml"))
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", &target)
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("consumer cargo process starts");
        if !status.status.success() {
            failures.push(format!(
                "{language} export consumer failed to build with {}\nstdout:\n{}\nstderr:\n{}",
                status.status,
                String::from_utf8_lossy(&status.stdout),
                String::from_utf8_lossy(&status.stderr)
            ));
            continue;
        }
        let executable = target
            .join("debug")
            .join(format!("documentation-consumer{}", std::env::consts::EXE_SUFFIX));
        let run_directory = workspace.path().join(format!("export-run-{index}"));
        fs::create_dir_all(&run_directory).expect("export run directory is created");
        for run in 0..2 {
            let manifest = run_directory.join("build/output/manifest.json");
            if run == 1 {
                fs::write(&manifest, b"old export").expect("previous export is seeded");
            }
            let output = Command::new(&executable)
                .current_dir(&run_directory)
                .output()
                .expect("documented export starts");
            if !output.status.success() {
                failures.push(format!(
                    "{language} export run {run} failed with {}\nstdout:\n{}\nstderr:\n{}",
                    output.status,
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            match fs::read(&manifest) {
                Ok(contents) if contents == br#"{"complete":true}"# => {}
                Ok(contents) => failures.push(format!(
                    "{language} export run {run} published unexpected manifest: {contents:?}"
                )),
                Err(error) => failures.push(format!(
                    "{language} export run {run} did not publish a manifest: {error}"
                )),
            }
        }
        assert_eq!(
            fs::read_to_string(project.join("Cargo.lock")).expect("consumer lock remains readable"),
            consumer_lock,
            "{language} consumer must not change the reviewed dependency graph"
        );
    }
    assert!(
        failures.is_empty(),
        "documented export failures:\n{}",
        failures.join("\n")
    );
}

fn extract_marked<'a>(text: &'a str, start: &str, end: &str, language: &str) -> &'a str {
    let start = text
        .find(start)
        .unwrap_or_else(|| panic!("{language} guide start marker `{start}` exists"))
        + start.len();
    let end = text[start..]
        .find(end)
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("{language} guide end marker `{end}` exists"));
    text[start..end].trim()
}
