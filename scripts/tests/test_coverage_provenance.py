import ctypes
import hashlib
import importlib.util
import io
import json
import os
import signal
import shutil
import select
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import contextmanager, nullcontext, redirect_stderr
from unittest import mock
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "coverage-provenance.py"


def load_script():
    spec = importlib.util.spec_from_file_location("coverage_provenance_under_test", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class CoverageProvenanceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="coverage provenance ")
        self.root = Path(self.temp.name).resolve()
        (self.root / ".git").mkdir()
        (self.root / ".infra/coverage").mkdir(parents=True)
        (self.root / ".infra/coverage/coverage.json").write_text("{}", encoding="utf-8")
        (self.root / ".infra/tools").mkdir(parents=True)
        defaults = Path(".infra/tools/defaults.toml")
        shutil.copyfile(SCRIPT.parents[1] / defaults, self.root / defaults)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        subprocess.run(["git", "-C", str(self.root), "config", "user.email", "coverage@example.invalid"], check=True)
        subprocess.run(["git", "-C", str(self.root), "config", "user.name", "Coverage Test"], check=True)
        self.coverage = self.root / "fake coverage command.py"
        self.coverage.write_text(
            """#!/usr/bin/env python3
import os, pathlib, sys
root = pathlib.Path.cwd()
if os.environ.get('FAKE_COVERAGE_FAIL'):
    raise SystemExit(17)
(root / 'coverage-summary.md').write_text('## New coverage\\n')
(root / 'coverage.json').write_text('{\\"data\\":[{}]}')
(root / 'lcov.info').write_text('TN:\\n')
(root / 'coverage.txt').write_text('coverage report\\n')
(root / 'coverage-badge.json').write_text('{}')
(root / 'ci-summary.json').write_text('{}')
(root / 'target/llvm-cov/html').mkdir(parents=True, exist_ok=True)
(root / 'target/llvm-cov/html/index.html').write_text('html')
(root / 'target/llvm-cov/cobertura.xml').write_text('<coverage/>')
""",
            encoding="utf-8",
        )
        subprocess.run(["git", "-C", str(self.root), "add", "."], check=True)
        subprocess.run(["git", "-C", str(self.root), "commit", "-qm", "baseline"], check=True)

    def tearDown(self):
        lock_path = self.root.parent / f".{self.root.name}.coverage-provenance.lock"
        self.temp.cleanup()
        lock_path.unlink(missing_ok=True)

    def run_provenance(self, extra_env=None, timeout=None):
        env = os.environ.copy()
        for key in ("GITHUB_SERVER_URL", "GITHUB_REPOSITORY", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT"):
            env.pop(key, None)
        env["RLF_COVERAGE_COMMAND"] = str(self.coverage)
        env["RLF_COVERAGE_TEST_MODE"] = "1"
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--project-root", str(self.root)],
            text=True,
            capture_output=True,
            env=env,
            check=False,
            timeout=timeout,
        )

    def run_inline(self, *, replace_side_effect=None, collector_side_effect=None,
                   rmtree_side_effect=None, capture_source_side_effect=None, process_factory=None,
                   killpg_side_effect=None, validate_side_effect=None, summary_path=None,
                   write_side_effect=None, fsync_side_effect=None, lock_exit_side_effect=None):
        module = load_script()
        real_rmtree = shutil.rmtree
        real_output_root_lock = module.output_root_lock
        real_os_write = os.write
        real_os_fsync = os.fsync
        stderr = io.StringIO()
        env = os.environ.copy()
        for key in ("GITHUB_SERVER_URL", "GITHUB_REPOSITORY", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT"):
            env.pop(key, None)
        env.update({"RLF_COVERAGE_TEST_MODE": "1", "RLF_COVERAGE_COMMAND": "fake-collector"})
        if summary_path is not None:
            env["GITHUB_STEP_SUMMARY"] = str(summary_path)

        @contextmanager
        def output_lock_with_interleaving(root, requests=None):
            with real_output_root_lock(root, requests):
                yield
            if lock_exit_side_effect:
                lock_exit_side_effect()

        def fake_popen(command, *, cwd, **kwargs):
            if process_factory:
                return process_factory(command, cwd=cwd, **kwargs)
            completed = collector_side_effect(command, cwd=cwd, **kwargs) if callable(collector_side_effect) else None
            class Process:
                pid = 987654321
                returncode = completed.returncode if completed else 0
                def poll(self):
                    return self.returncode
                def wait(self):
                    return self.returncode
                def terminate(self):
                    self.returncode = -15
                def kill(self):
                    self.returncode = -9
            return Process()
        with (mock.patch.dict(os.environ, env, clear=True),
              mock.patch.object(sys, "argv", [str(SCRIPT), "--project-root", str(self.root)]),
              mock.patch.object(module, "load_configuration", return_value=({}, {})),
              mock.patch.object(module, "git_info", return_value={"head": "test", "dirty": False}),
              mock.patch.object(module, "capture_source_state", side_effect=(
                  capture_source_side_effect if capture_source_side_effect is not None else None
              ), return_value={
                  "head": "test", "files": {}, "config_sha256": {},
                  "fingerprint_sha256": "stable",
              }),
              mock.patch.object(module, "configured_build_toolchain", return_value="stable"),
              mock.patch.object(module.platform, "platform", return_value="test-platform"),
              mock.patch.multiple(module, _enable_linux_subreaper=mock.DEFAULT,
                                  output_root_lock=mock.DEFAULT) as module_mocks,
              mock.patch.object(module, "output", return_value="tool version"),
              mock.patch.object(module, "validate_artifacts", side_effect=validate_side_effect)
              if validate_side_effect else nullcontext(),
              mock.patch.multiple(module.os, write=mock.DEFAULT, fsync=mock.DEFAULT) as os_mocks,
              mock.patch.object(module.shutil, "which", return_value="rustup"),
              mock.patch.object(module.os, "replace", side_effect=replace_side_effect),
              mock.patch.object(module.shutil, "move", side_effect=replace_side_effect),
              mock.patch.object(module.shutil, "rmtree", side_effect=rmtree_side_effect or real_rmtree),
              mock.patch.object(module.subprocess, "Popen", side_effect=fake_popen),
              mock.patch.object(module.os, "killpg", side_effect=killpg_side_effect) if killpg_side_effect else nullcontext(),
              redirect_stderr(stderr)):
            module_mocks["_enable_linux_subreaper"].return_value = None
            module_mocks["output_root_lock"].side_effect = output_lock_with_interleaving
            os_mocks["write"].side_effect = write_side_effect or real_os_write
            os_mocks["fsync"].side_effect = fsync_side_effect or real_os_fsync
            try:
                return module.main(), stderr.getvalue()
            except OSError as error:
                return error, stderr.getvalue()

    def write_old_outputs(self):
        outputs = {
            "coverage-summary.md": b"old summary\n",
            "coverage-metadata.json": b"old metadata\n",
            "coverage.json": b"old coverage\n",
            "lcov.info": b"old lcov\n",
            "coverage.txt": b"old text\n",
            "coverage-badge.json": b"old badge\n",
            "ci-summary.json": b"old ci summary\n",
            "target/llvm-cov/html/index.html": b"old html\n",
        }
        for relative, content in outputs.items():
            path = self.root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        return outputs

    def assert_outputs_equal(self, outputs):
        for relative, content in outputs.items():
            path = self.root / relative
            self.assertTrue(path.is_file(), f"{relative} was lost")
            self.assertEqual(path.read_bytes(), content, relative)

    def fake_collection(self, returncode=0):
        def collect(command, *, cwd, **kwargs):
            reports = {
                "coverage-summary.md": "## New coverage\n",
                "coverage.json": '{"data":[{}]}',
                "lcov.info": "TN:\n",
                "coverage.txt": "coverage report\n",
                "coverage-badge.json": "{}",
                "ci-summary.json": "{}",
                "target/llvm-cov/html/index.html": "html",
                "target/llvm-cov/cobertura.xml": "<coverage/>",
            }
            for relative, content in reports.items():
                path = cwd / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content, encoding="utf-8")
            return subprocess.CompletedProcess(command, returncode)
        return collect

    def backup_directories(self):
        return list(self.root.glob(".coverage-provenance-backup-*"))

    def assert_old_metadata_recovery_backup(self, stderr):
        backups = self.backup_directories()
        self.assertEqual(len(backups), 1)
        self.assertTrue((backups[0] / "coverage-metadata.json").is_file())
        self.assertIn(str(backups[0] / "coverage-metadata.json"), stderr)

    def test_first_backup_move_failure_keeps_old_outputs_and_skips_collection(self):
        outputs = self.write_old_outputs()
        collector = mock.Mock()

        def fail_first_move(source, destination):
            raise OSError("injected first backup move failure")

        result, stderr = self.run_inline(
            replace_side_effect=fail_first_move,
            collector_side_effect=collector,
        )

        collector.assert_not_called()
        self.assert_outputs_equal(outputs)
        self.assertEqual(result, 1, stderr)
        self.assertNotIn("coverage-provenance.log", stderr)
        self.assertEqual(self.backup_directories(), [])

    def test_second_backup_move_failure_restores_all_old_outputs_and_skips_collection(self):
        outputs = self.write_old_outputs()
        move_count = 0
        real_replace = os.replace

        def fail_second_move(source, destination):
            nonlocal move_count
            move_count += 1
            if move_count == 2:
                raise OSError("injected second backup move failure")
            real_replace(source, destination)

        collector = mock.Mock()
        result, stderr = self.run_inline(
            replace_side_effect=fail_second_move,
            collector_side_effect=collector,
        )

        collector.assert_not_called()
        self.assert_outputs_equal(outputs)
        self.assertEqual(result, 1, stderr)
        self.assertNotIn("coverage-provenance.log", stderr)
        self.assertEqual(self.backup_directories(), [])

    def test_collection_failure_restores_old_reports_and_retains_old_metadata_backup(self):
        outputs = self.write_old_outputs()
        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(returncode=17),
        )

        self.assertEqual(result, 17, stderr)
        self.assertIn("failure log: coverage-provenance-failures/local-1/coverage-provenance.log", stderr)
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        for relative, content in outputs.items():
            if relative == "coverage-metadata.json":
                continue
            self.assertEqual((self.root / relative).read_bytes(), content, relative)
        self.assert_old_metadata_recovery_backup(stderr)
        backups = self.backup_directories()
        self.assertEqual((backups[0] / "coverage-metadata.json").read_bytes(), outputs["coverage-metadata.json"])

    def test_concurrent_collection_is_rejected_while_first_run_rolls_back(self):
        outputs = self.write_old_outputs()
        started = self.root.with_suffix(".collector-started")
        release = self.root.with_suffix(".collector-release")
        self.coverage.write_text(
            """import os, pathlib, time
root = pathlib.Path.cwd()
if os.environ.get('FAKE_COVERAGE_BLOCK'):
    pathlib.Path(os.environ['FAKE_COVERAGE_STARTED']).touch()
    release = pathlib.Path(os.environ['FAKE_COVERAGE_RELEASE'])
    while not release.exists():
        time.sleep(0.01)
for relative, content in {
    'coverage-summary.md': 'new summary', 'coverage.json': '{}', 'lcov.info': '',
    'coverage.txt': '', 'coverage-badge.json': '{}', 'ci-summary.json': '{}',
    'target/llvm-cov/html/index.html': 'new html',
    'target/llvm-cov/cobertura.xml': '<coverage/>',
}.items():
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content)
if os.environ.get('FAKE_COVERAGE_FAIL'):
    raise SystemExit(17)
""",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["RLF_COVERAGE_COMMAND"] = str(self.coverage)
        env["RLF_COVERAGE_TEST_MODE"] = "1"
        env["FAKE_COVERAGE_BLOCK"] = "1"
        env["FAKE_COVERAGE_FAIL"] = "1"
        env["FAKE_COVERAGE_STARTED"] = str(started)
        env["FAKE_COVERAGE_RELEASE"] = str(release)
        first = subprocess.Popen(
            [sys.executable, str(SCRIPT), "--project-root", str(self.root)],
            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env,
        )
        try:
            for _ in range(500):
                if started.exists():
                    break
                if first.poll() is not None:
                    self.fail("first provenance process exited before entering collection")
                time.sleep(0.01)
            self.assertTrue(started.exists(), "first provenance process did not enter collection")
            second = self.run_provenance()
            self.assertNotEqual(second.returncode, 0)
            self.assertIn("another coverage provenance run is active", second.stderr)
        finally:
            release.touch()
            stdout, stderr = first.communicate(timeout=10)
            started.unlink(missing_ok=True)
            release.unlink(missing_ok=True)
        self.assertEqual(first.returncode, 17, stdout + stderr)
        for relative, content in outputs.items():
            if relative == "coverage-metadata.json":
                self.assertFalse((self.root / relative).exists())
            else:
                self.assertEqual((self.root / relative).read_bytes(), content, relative)
        self.assert_old_metadata_recovery_backup(stdout + stderr)
        subsequent = self.run_provenance()
        self.assertEqual(subsequent.returncode, 0, subsequent.stderr)
        self.assertTrue((self.root / "coverage-metadata.json").is_file())

    def test_failed_restore_keeps_backup_and_continues_restoring_other_outputs(self):
        outputs = self.write_old_outputs()
        real_replace = os.replace

        def fail_coverage_restore(source, destination):
            source = Path(source)
            if source.parent.name.startswith(".coverage-provenance-backup-") and source.name == "coverage.json":
                raise OSError("injected restore failure")
            real_replace(source, destination)

        result, stderr = self.run_inline(
            replace_side_effect=fail_coverage_restore,
            collector_side_effect=self.fake_collection(returncode=17),
        )

        self.assertEqual(result, 17, stderr)
        backups = self.backup_directories()
        self.assertEqual(len(backups), 1)
        self.assertIn(str(backups[0]), stderr)
        self.assertTrue((backups[0] / "coverage.json").is_file())
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(), outputs["coverage-summary.md"])
        self.assertEqual((self.root / "coverage.txt").read_bytes(), outputs["coverage.txt"])

    def test_success_removes_backup_and_preserves_new_reports(self):
        self.write_old_outputs()
        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
        )

        self.assertEqual(result, 0, stderr)
        self.assertEqual((self.root / "coverage-summary.md").read_text(),
                         "## New coverage\n\n- Provenance: `coverage-metadata.json` (same-run metadata).\n")
        self.assertTrue((self.root / "coverage-metadata.json").is_file())
        self.assertEqual(self.backup_directories(), [])

    def test_backup_cleanup_failure_keeps_new_reports_and_reports_retained_backup(self):
        self.write_old_outputs()
        real_rmtree = shutil.rmtree

        def fail_backup_cleanup(path, *args, **kwargs):
            if Path(path).name.startswith(".coverage-provenance-backup-"):
                raise OSError("injected backup cleanup failure")
            real_rmtree(path, *args, **kwargs)

        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
            rmtree_side_effect=fail_backup_cleanup,
        )

        self.assertEqual(result, 1, stderr)
        backups = self.backup_directories()
        self.assertEqual(len(backups), 1)
        self.assertIn(str(backups[0]), stderr)
        self.assertTrue((self.root / "coverage-metadata.json").is_file())
        self.assertIn("## New coverage", (self.root / "coverage-summary.md").read_text())

    def test_success_records_local_provenance_and_effective_configuration(self):
        result = self.run_provenance()
        self.assertEqual(result.returncode, 0, result.stderr)
        metadata = json.loads((self.root / "coverage-metadata.json").read_text())
        module = load_script()
        self.assertEqual(metadata["run"]["kind"], "local")
        self.assertEqual(metadata["coverage"]["features"], ["all-features"])
        self.assertEqual(metadata["coverage"]["scope"], "default-members")
        self.assertEqual(metadata["coverage"]["collector_output"], "coverage.json")
        self.assertEqual(metadata["coverage"]["collection_argv"], [".infra/bin/coverage.sh"])
        self.assertTrue(metadata["config_sha256"][".infra/coverage/coverage.json"])
        self.assertEqual(
            metadata["source_verification"]["fingerprint_sha256"],
            module.add_path_inputs(module.capture_source_state(self.root), [])["fingerprint_sha256"],
        )
        self.assertIn("## New coverage\n", (self.root / "coverage-summary.md").read_text())
        hashes = metadata["artifact_sha256"]
        self.assertIn("coverage-summary.md", hashes)
        log_relative = metadata["log"]
        self.assertIn(log_relative, hashes)
        self.assertIn("coverage.json", hashes)
        self.assertIn("target/llvm-cov/html/index.html", hashes)
        self.assertNotIn("coverage-metadata.json", hashes)
        self.assertEqual(metadata["artifacts"], sorted(hashes))
        for relative, expected in hashes.items():
            self.assertEqual(
                hashlib.sha256((self.root / relative).read_bytes()).hexdigest(),
                expected,
                relative,
            )

    def test_github_step_summary_is_appended_once_only_after_verified_success(self):
        summary = self.root / "github-step-summary.md"
        summary.write_text("prior step\n", encoding="utf-8")
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\nimport os\n"
            + "assert 'GITHUB_STEP_SUMMARY' not in os.environ\n",
            encoding="utf-8",
        )
        result = self.run_provenance({"GITHUB_STEP_SUMMARY": str(summary)})
        self.assertEqual(result.returncode, 0, result.stderr)
        text = summary.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("prior step\n"))
        self.assertEqual(text.count("## New coverage"), 1)

    def test_failed_collection_does_not_append_github_step_summary(self):
        summary = self.root / "github-step-summary.md"
        summary.write_text("prior step\n", encoding="utf-8")
        result = self.run_provenance({"GITHUB_STEP_SUMMARY": str(summary), "FAKE_COVERAGE_FAIL": "1"})
        self.assertEqual(result.returncode, 17)
        self.assertEqual(summary.read_text(encoding="utf-8"), "prior step\n")

    def test_artifact_verification_failure_does_not_append_github_step_summary(self):
        summary = self.root / "github-step-summary.md"
        summary.write_bytes(b"prior step\n")

        def fail_validation(*_args, **_kwargs):
            raise RuntimeError("injected artifact verification failure")

        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
            validate_side_effect=fail_validation,
            summary_path=summary,
        )
        self.assertEqual(result, 1, stderr)
        self.assertIn("injected artifact verification failure", stderr)
        self.assertEqual(summary.read_bytes(), b"prior step\n")

    def test_summary_append_error_is_reported_after_artifacts_commit(self):
        summary = self.root / "missing-parent" / "step-summary.md"
        result = self.run_provenance({"GITHUB_STEP_SUMMARY": str(summary)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("verified artifacts committed, but GitHub step summary could not be appended",
                      result.stderr)
        self.assertTrue((self.root / "coverage-metadata.json").is_file())
        self.assertTrue((self.root / "coverage.json").is_file())

    def test_malformed_report_summary_append_is_diagnostic_after_commit(self):
        summary = self.root / "github-step-summary.md"
        summary.write_text("prior body\n", encoding="utf-8")
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\n(root / 'coverage-summary.md').write_bytes(b'\\xff')\n",
            encoding="utf-8",
        )
        result = self.run_provenance({"GITHUB_STEP_SUMMARY": str(summary)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("could not be appended", result.stderr)
        self.assertEqual(summary.read_text(encoding="utf-8"), "prior body\n")
        self.assertTrue((self.root / "coverage-metadata.json").is_file())

    def test_signal_during_backup_is_deferred_until_old_outputs_are_restored(self):
        outputs = self.write_old_outputs()
        collector = mock.Mock()
        real_replace = os.replace
        signaled = False

        def signal_after_backup(source, destination):
            nonlocal signaled
            real_replace(source, destination)
            if not signaled and Path(destination).parent.name.startswith(".coverage-provenance-backup-"):
                signaled = True
                os.kill(os.getpid(), signal.SIGINT)

        result, stderr = self.run_inline(
            replace_side_effect=signal_after_backup, collector_side_effect=collector,
        )
        self.assertEqual(result, 130, stderr)
        self.assert_outputs_equal(outputs)
        collector.assert_not_called()

    def test_signal_during_artifact_validation_rolls_back_without_escaping(self):
        outputs = self.write_old_outputs()
        real_validate = load_script().validate_artifacts

        def signal_after_validation(*args, **kwargs):
            real_validate(*args, **kwargs)
            os.kill(os.getpid(), signal.SIGINT)

        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
            validate_side_effect=signal_after_validation,
        )
        self.assertEqual(result, 130, stderr)
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(), outputs["coverage-summary.md"])
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        self.assert_old_metadata_recovery_backup(stderr)

    def test_signal_during_rollback_is_deferred_until_restore_finishes(self):
        outputs = self.write_old_outputs()
        real_replace = os.replace
        signaled = False

        def signal_during_restore(source, destination):
            nonlocal signaled
            source = Path(source)
            real_replace(source, destination)
            if not signaled and source.parent.name.startswith(".coverage-provenance-backup-"):
                signaled = True
                os.kill(os.getpid(), signal.SIGTERM)

        result, stderr = self.run_inline(
            replace_side_effect=signal_during_restore,
            collector_side_effect=self.fake_collection(returncode=17),
        )
        self.assertEqual(result, 130, stderr)
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(), outputs["coverage-summary.md"])
        self.assertEqual((self.root / "coverage.json").read_bytes(), outputs["coverage.json"])

    def test_signal_during_step_summary_write_restores_prior_summary_bytes(self):
        summary = self.root / "github-step-summary.md"
        previous = b"previous summary bytes\n"
        summary.write_bytes(previous)
        real_write = os.write
        signaled = False

        def write_then_signal(fd, data):
            nonlocal signaled
            written = real_write(fd, data)
            if not signaled and os.fstat(fd).st_ino == summary.stat().st_ino:
                signaled = True
                os.kill(os.getpid(), signal.SIGINT)
            return written

        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
            summary_path=summary,
            write_side_effect=write_then_signal,
        )
        self.assertEqual(result, 130, stderr)
        self.assertTrue(signaled, "signal must be delivered from the actual append write")
        self.assertEqual(summary.read_bytes(), previous)
        self.assertTrue((self.root / "coverage-metadata.json").is_file())
        self.assertTrue((self.root / "coverage.json").is_file())

    def test_interrupt_after_step_summary_commit_preserves_later_appends(self):
        summary = self.root / "github-step-summary.md"
        previous = b"previous summary\n"
        summary.write_bytes(previous)
        module = load_script()
        real_fsync = os.fsync
        signaled = False

        def commit_then_append_and_signal(fd):
            nonlocal signaled
            real_fsync(fd)
            if not signaled and os.fstat(fd).st_ino == summary.stat().st_ino:
                signaled = True
                with summary.open("ab") as later_writer:
                    later_writer.write(b"later writer\n")
                os.kill(os.getpid(), signal.SIGINT)

        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
            summary_path=summary,
            fsync_side_effect=commit_then_append_and_signal,
        )
        self.assertEqual(result, 130, stderr)
        self.assertTrue(signaled)
        self.assertTrue(summary.read_bytes().startswith(previous))
        self.assertTrue(summary.read_bytes().endswith(b"later writer\n"))

    def test_late_interrupt_after_output_unlock_preserves_second_writer_append(self):
        summary = self.root / "github-step-summary.md"
        previous = b"previous summary\n"
        summary.write_bytes(previous)
        signaled = False

        def second_writer_then_interrupt():
            nonlocal signaled
            with summary.open("ab") as writer:
                writer.write(b"second writer append\n")
            signaled = True
            os.kill(os.getpid(), signal.SIGINT)

        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
            summary_path=summary,
            lock_exit_side_effect=second_writer_then_interrupt,
        )
        self.assertEqual(result, 130, stderr)
        self.assertTrue(signaled)
        contents = summary.read_bytes()
        self.assertTrue(contents.startswith(previous))
        self.assertIn(b"second writer append\n", contents)
        self.assertIn(b"## New coverage\n", contents)

    def _process_group_members(self, group_id):
        members = []
        for stat_file in Path("/proc").glob("[0-9]*/stat"):
            try:
                fields = stat_file.read_text().split(")", 1)[1].split()
                if int(fields[2]) == group_id:
                    members.append(int(stat_file.parent.name))
            except (FileNotFoundError, IndexError, ValueError):
                continue
        return members

    def _start_registered_wrapper(self, script, env, *, args=(), timeout=10):
        """Start a wrapper whose collector reports its group before it can run."""
        control_parent, control_child = socket.socketpair()
        try:
            wrapper = subprocess.Popen(
                [sys.executable, str(script), *args], text=True,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env,
                stdin=control_child, start_new_session=True,
            )
        except BaseException:
            control_child.close()
            control_parent.close()
            raise
        control_child.close()
        registered_group = None
        try:
            handshake = bytearray()
            deadline = time.monotonic() + timeout
            while b"\n" not in handshake and time.monotonic() < deadline:
                ready = select.select([control_parent], [], [], 0.05)[0]
                if ready:
                    chunk = control_parent.recv(64)
                    if not chunk:
                        break
                    handshake.extend(chunk)
                if wrapper.poll() is not None:
                    break
            line = bytes(handshake).splitlines()[0]
            group_id = int(line)
            if group_id <= 1 or os.getpgid(group_id) != group_id:
                raise AssertionError(f"launcher reported an unowned process group: {group_id}")
            registered_group = group_id
            control_parent.sendall(b"go\n")
            return wrapper, group_id
        except BaseException:
            # EOF on the inherited control channel makes a waiting launcher exit.
            control_parent.close()
            self._stop_owned_fixture(wrapper, registered_group)
            raise
        finally:
            if not control_parent._closed:
                control_parent.close()

    def _stop_owned_fixture(self, wrapper, collector_group=None, child_pid=None):
        """Reclaim only fixture Popen groups and explicitly registered groups."""
        groups = {wrapper.pid}
        owned_processes = []
        if collector_group is not None:
            if isinstance(collector_group, subprocess.Popen):
                groups.add(collector_group.pid)
                owned_processes.append(collector_group)
            elif isinstance(collector_group, int) and collector_group > 1:
                groups.add(collector_group)
            else:
                raise TypeError("collector ownership must be a Popen or registered process-group id")
        for group_id in groups:
            try:
                os.killpg(group_id, signal.SIGTERM)
            except ProcessLookupError:
                pass
        graceful_deadline = time.monotonic() + 1
        while time.monotonic() < graceful_deadline and any(
                self._process_group_members(group_id) for group_id in groups):
            time.sleep(0.01)
        for group_id in groups:
            if self._process_group_members(group_id):
                try:
                    os.killpg(group_id, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        if wrapper.poll() is None:
            try:
                wrapper.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(wrapper.pid, signal.SIGKILL)
                except ProcessLookupError:
                    wrapper.kill()
                wrapper.communicate(timeout=5)
        for process in owned_processes:
            if process.poll() is None:
                process.wait(timeout=5)
        for stream in (wrapper.stdout, wrapper.stderr):
            if stream is not None and not stream.closed:
                stream.close()
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if child_pid is not None:
                try:
                    os.waitpid(child_pid, os.WNOHANG)
                except ChildProcessError:
                    pass
            if all(not self._process_group_members(group_id) for group_id in groups):
                break
            time.sleep(0.01)
        remaining = {group_id: self._process_group_members(group_id) for group_id in groups}
        self.assertEqual(remaining, {group_id: [] for group_id in groups},
                         f"owned fixture process groups remain after bounded cleanup: {remaining}")

    def _stop_zombie_fixture(self, wrapper, collector_group, child_pid):
        self._stop_owned_fixture(wrapper, collector_group, child_pid)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux process groups")
    def test_zombie_fixture_cleanup_stops_wrapper_after_signaling_collector_group(self):
        command = [sys.executable, "-c", "import signal,time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)"]
        with subprocess.Popen(command, start_new_session=True) as wrapper:
            with subprocess.Popen(command, start_new_session=True) as collector:
                started = self.root / "collector-process-group"
                started.write_text(str(collector.pid), encoding="ascii")
                try:
                    self._stop_zombie_fixture(wrapper, collector, None)
                    self.assertIsNotNone(wrapper.poll())
                    self.assertIn(collector.wait(timeout=5), (-signal.SIGTERM, -signal.SIGKILL))
                finally:
                    for process in (wrapper, collector):
                        if process.poll() is None:
                            process.kill()

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux collector process groups")
    def test_collector_group_control_cleans_started_collector_without_ready_or_child(self):
        outputs = self.write_old_outputs()
        group_control = self.root / "collector-group-control"
        self.coverage.write_text(
            "import os,pathlib,socket,time\n"
            "control=socket.socket(fileno=0); control.sendall((str(os.getpid())+'\\n').encode())\n"
            "if control.recv(16) != b'go\\n': raise SystemExit(91)\n"
            f"pathlib.Path({str(group_control)!r}).write_text(str(os.getpid()), encoding='ascii')\n"
            "while True: time.sleep(1)\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["RLF_COVERAGE_COMMAND"] = str(self.coverage)
        env["RLF_COVERAGE_TEST_MODE"] = "1"
        wrapper, registered_group = self._start_registered_wrapper(
            SCRIPT, env, args=("--project-root", str(self.root)))
        try:
            self._wait_for_path(group_control, wrapper)
            self.assertTrue(wrapper.poll() is None, "wrapper must still own the unready collector")
            self.assertFalse((self.root / "collector-ready").exists())
            self.assertFalse((self.root / "zombie-child-pid").exists())
            self._stop_zombie_fixture(wrapper, registered_group, None)
            self.assertIsNotNone(wrapper.poll())
            self.assertEqual((self.root / "coverage-summary.md").read_bytes(),
                             outputs["coverage-summary.md"])
            self.assertFalse((self.root / "coverage-metadata.json").exists())
        finally:
            self._stop_zombie_fixture(wrapper, registered_group, None)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux collector process groups")
    def test_collector_group_cleanup_does_not_depend_on_diagnostic_marker(self):
        """Both wrapper generations remain reclaimable when marker publication fails."""
        launcher = self.root / "collector-launcher.py"
        launcher.write_text(
            "import os,socket,sys\n"
            "control=socket.socket(fileno=0)\n"
            "control.sendall((str(os.getpid())+'\\n').encode())\n"
            "if control.recv(16) != b'go\\n': raise SystemExit(91)\n"
            "os.execv(sys.executable,[sys.executable,os.environ['FAKE_ACTUAL_COVERAGE_COMMAND']])\n",
            encoding="utf-8",
        )
        collector = self.root / "collector-with-child.py"
        child_pid_path = self.root / "owned-child-pid"
        collector_ready = self.root / "collector-ready-observation"
        marker = self.root / "collector-group-control"
        collector.write_text(
            "import os,pathlib,signal,subprocess,sys,time\n"
            "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
            f"pathlib.Path({str(collector_ready)!r}).touch()\n"
            "control=os.environ.get('FAKE_GROUP_CONTROL')\n"
            "if control:\n"
            " try: pathlib.Path(control).write_text('invalid-group-id' if os.environ.get('FAKE_INVALID_GROUP_CONTROL') == '1' else str(os.getpid()))\n"
            " except OSError: pass\n"
            "if os.environ.get('FAKE_START_CHILD') == '1':\n"
            " child=subprocess.Popen([sys.executable,'-c',\"import signal,time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(60)\"])\n"
            f" pathlib.Path({str(child_pid_path)!r}).write_text(str(child.pid))\n"
            "while True: time.sleep(1)\n",
            encoding="utf-8",
        )

        failed_parent, failed_child = socket.socketpair()
        failed_launcher = subprocess.Popen(
            [sys.executable, str(launcher)], stdin=failed_child,
            env={**os.environ, "FAKE_ACTUAL_COVERAGE_COMMAND": str(collector)},
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
        )
        failed_child.close()
        try:
            try:
                handshake_deadline = time.monotonic() + 3
                handshake = bytearray()
                while b"\n" not in handshake and time.monotonic() < handshake_deadline:
                    ready = select.select(
                        [failed_parent], [], [], max(0, handshake_deadline - time.monotonic())
                    )[0]
                    if not ready:
                        break
                    chunk = failed_parent.recv(64)
                    if not chunk:
                        break
                    handshake.extend(chunk)
                self.assertIn(b"\n", handshake,
                              "launcher did not publish its group identity before the registration deadline")
            finally:
                # Closing the channel releases a launcher even when registration fails.
                failed_parent.close()
            failed_stdout, failed_stderr = failed_launcher.communicate(timeout=3)
            self.assertEqual(failed_launcher.returncode, 91,
                             f"failed handshake must close the launcher within a bound: {failed_stdout}{failed_stderr}")
        finally:
            # No collector was started: ownership contains only this launcher.
            self._stop_owned_fixture(failed_launcher)

        historical = Path(__file__).parent / "fixtures" / "coverage-provenance-4fc6a118.py"
        cases = (("production", SCRIPT), ("historical", historical))
        libc = ctypes.CDLL(None, use_errno=True)
        previous_subreaper = ctypes.c_int()
        self.assertEqual(libc.prctl(37, ctypes.byref(previous_subreaper), 0, 0, 0), 0)
        self.assertEqual(libc.prctl(36, 1, 0, 0, 0), 0)
        self.addCleanup(libc.prctl, 36, previous_subreaper.value, 0, 0, 0)
        for wrapper_name, wrapper_script in cases:
            for publication, start_child in (("missing", False), ("invalid", False), ("failed", True)):
                with self.subTest(wrapper=wrapper_name, publication=publication,
                                  child_started=start_child):
                    marker.unlink(missing_ok=True)
                    child_pid_path.unlink(missing_ok=True)
                    collector_ready.unlink(missing_ok=True)
                    env = os.environ.copy()
                    env.update({
                        "RLF_COVERAGE_COMMAND": str(launcher),
                        "RLF_COVERAGE_TEST_MODE": "1",
                        "FAKE_ACTUAL_COVERAGE_COMMAND": str(collector),
                        "FAKE_START_CHILD": "1" if start_child else "0",
                    })
                    if publication == "failed":
                        env["FAKE_GROUP_CONTROL"] = str(self.root / "missing-parent" / marker.name)
                        env["FAKE_COLLECTOR_GROUP_CONTROL"] = env["FAKE_GROUP_CONTROL"]
                    elif publication == "invalid":
                        env["FAKE_GROUP_CONTROL"] = str(marker)
                        env["FAKE_COLLECTOR_GROUP_CONTROL"] = str(marker)
                        env["FAKE_INVALID_GROUP_CONTROL"] = "1"
                    else:
                        env.pop("FAKE_GROUP_CONTROL", None)
                        env.pop("FAKE_COLLECTOR_GROUP_CONTROL", None)
                        env.pop("FAKE_INVALID_GROUP_CONTROL", None)
                    wrapper, group_id = self._start_registered_wrapper(
                        wrapper_script, env, args=("--project-root", str(self.root)))
                    owned_child = None
                    stdout = stderr = ""
                    wrapper_reclaimed_group = False
                    try:
                        if start_child:
                            self._wait_for_path(child_pid_path, wrapper)
                            owned_child = int(child_pid_path.read_text(encoding="ascii"))
                        else:
                            self._wait_for_path(collector_ready, wrapper)
                        if publication == "invalid":
                            self.assertEqual(marker.read_text(encoding="ascii"), "invalid-group-id")
                        else:
                            self.assertFalse(marker.exists(), "diagnostic publication must be missing or fail")
                        self.assertIsNone(wrapper.poll(), "collector must be running before interruption")

                        # First interrupt requests graceful stop. The fake collector and its
                        # optional child ignore SIGTERM, so the wrapper must still be waiting.
                        wrapper.send_signal(signal.SIGINT)
                        with self.assertRaises(subprocess.TimeoutExpired):
                            wrapper.communicate(timeout=1)
                        self.assertIsNone(wrapper.poll(), "graceful cleanup unexpectedly completed")
                        # The group identity must still resolve while graceful
                        # cleanup is pending; the force request must come from
                        # the wrapper rather than test-side group termination.
                        os.killpg(group_id, 0)

                        # The second interrupt is handled by the wrapper's force-drain path.
                        wrapper.send_signal(signal.SIGINT)
                        stdout, stderr = wrapper.communicate(timeout=15)
                        self.assertIsNotNone(wrapper.returncode)
                        if publication == "invalid":
                            self.assertEqual(marker.read_text(encoding="ascii"), "invalid-group-id")
                        else:
                            self.assertFalse(marker.exists())
                        if wrapper_name == "production":
                            self.assertEqual(wrapper.returncode, 130)
                            self.assertIn("coverage provenance: report generation failed:", stderr)
                            self.assertNotIn("coverage command failed", stderr)

                        if owned_child is not None:
                            try:
                                os.waitpid(owned_child, os.WNOHANG)
                            except ChildProcessError:
                                pass
                            stat_path = Path(f"/proc/{owned_child}/stat")
                            deadline = time.monotonic() + 5
                            while stat_path.exists() and time.monotonic() < deadline:
                                try:
                                    waited, _ = os.waitpid(owned_child, os.WNOHANG)
                                    if waited == owned_child:
                                        break
                                except ChildProcessError:
                                    break
                                try:
                                    state = stat_path.read_text().split(")", 1)[1].split()[0]
                                except (FileNotFoundError, IndexError):
                                    break
                                if state == "Z":
                                    break
                                time.sleep(0.01)
                            self.assertFalse(stat_path.exists(), "owned collector child was not reclaimed")
                        group_members = self._process_group_members(group_id)
                        self.assertEqual(group_members, [], "confirmed collector group was not fully reclaimed")
                        wrapper_reclaimed_group = True
                    finally:
                        self._stop_owned_fixture(wrapper, group_id, owned_child)
                    self.assertIsNotNone(group_id)
                    self.assertIsNotNone(wrapper.returncode)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux process groups")
    def test_unregistered_group_is_not_signaled_when_startup_handshake_fails(self):
        launcher = self.root / "invalid-collector-launcher.py"
        launcher.write_text(
            "import socket\n"
            "control=socket.socket(fileno=0)\n"
            "control.sendall(b'invalid-group\\n')\n"
            "control.recv(16)\n",
            encoding="utf-8",
        )
        signal_seen = self.root / "unowned-group-signaled"
        unrelated = subprocess.Popen(
            [sys.executable, "-c",
             "import pathlib,signal,time; p=pathlib.Path(%r); "
             "signal.signal(signal.SIGTERM,lambda *_:p.touch()); time.sleep(60)" % str(signal_seen)],
            start_new_session=True,
        )
        try:
            with self.assertRaises(ValueError):
                self._start_registered_wrapper(launcher, os.environ.copy())
            self.assertIsNone(unrelated.poll(), "unregistered process group must remain alive")
            self.assertFalse(signal_seen.exists(), "cleanup signaled a group without registered ownership")
        finally:
            if unrelated.poll() is None:
                unrelated.terminate()
                try:
                    unrelated.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    unrelated.kill()
            unrelated.wait(timeout=5)

    def test_registered_wrapper_closes_control_sockets_when_popen_fails(self):
        control_parent, control_child = socket.socketpair()
        with mock.patch.object(socket, "socketpair", return_value=(control_parent, control_child)), \
                mock.patch.object(subprocess, "Popen", side_effect=OSError("injected Popen failure")):
            with self.assertRaisesRegex(OSError, "injected Popen failure"):
                self._start_registered_wrapper(self.root / "unused.py", os.environ.copy())
        self.assertEqual(control_parent.fileno(), -1)
        self.assertEqual(control_child.fileno(), -1)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux process groups")
    def test_registered_group_is_reclaimed_after_post_start_exception(self):
        ready = self.root / "post-start-ready"
        self.coverage.write_text(
            "import pathlib,socket,time\n"
            "control=socket.socket(fileno=0); control.sendall((str(__import__('os').getpid())+'\\n').encode())\n"
            "if control.recv(16) != b'go\\n': raise SystemExit(91)\n"
            f"pathlib.Path({str(ready)!r}).touch()\n"
            "while True: time.sleep(1)\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env.update({"RLF_COVERAGE_COMMAND": str(self.coverage), "RLF_COVERAGE_TEST_MODE": "1"})
        wrapper, registered_group = self._start_registered_wrapper(
            SCRIPT, env, args=("--project-root", str(self.root)))
        try:
            self._wait_for_path(ready, wrapper)
            with self.assertRaisesRegex(RuntimeError, "injected post-start failure"):
                raise RuntimeError("injected post-start failure")
        finally:
            self._stop_owned_fixture(wrapper, registered_group)
        self.assertEqual(self._process_group_members(registered_group), [])

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux subreaper behavior")
    def test_linux_subreaper_state_is_restored_after_collector_spawn_failure(self):
        module = load_script()
        libc = ctypes.CDLL(None, use_errno=True)
        before = ctypes.c_int()
        self.assertEqual(libc.prctl(37, ctypes.byref(before), 0, 0, 0), 0)
        state = module._enable_linux_subreaper()
        enabled = ctypes.c_int()
        self.assertEqual(libc.prctl(37, ctypes.byref(enabled), 0, 0, 0), 0)
        self.assertEqual(enabled.value, 1)
        module._restore_linux_subreaper(state)

        def fail_spawn(*_args, **_kwargs):
            raise OSError("injected spawn failure")

        with mock.patch.object(module.subprocess, "Popen", side_effect=fail_spawn):
            with self.assertRaisesRegex(OSError, "injected spawn failure"):
                module._collector_process(["unused"], cwd=self.root, env={}, log=io.StringIO())
        after = ctypes.c_int()
        self.assertEqual(libc.prctl(37, ctypes.byref(after), 0, 0, 0), 0)
        self.assertEqual(after.value, before.value)

    def test_artifact_validator_rejects_hash_and_workflow_identity_mismatch(self):
        module = load_script()
        required = ["coverage.json"]
        report = self.root / "coverage.json"
        report.write_text("same-run", encoding="utf-8")
        metadata = {"git": {"head": "abc"}, "run": {"kind": "github-actions", "id": "12", "attempt": "2"},
                    "artifacts": ["coverage.json"],
                    "artifact_sha256": {"coverage.json": hashlib.sha256(b"same-run").hexdigest()}}
        module.validate_artifacts(self.root, required, metadata, "abc", {"GITHUB_RUN_ID": "12", "GITHUB_RUN_ATTEMPT": "2"})
        with self.assertRaisesRegex(RuntimeError, "run ID"):
            module.validate_artifacts(self.root, required, metadata, "abc", {"GITHUB_RUN_ID": "13", "GITHUB_RUN_ATTEMPT": "2"})
        with self.assertRaisesRegex(RuntimeError, "commit SHA"):
            module.validate_artifacts(self.root, required, metadata, "different", {"GITHUB_RUN_ID": "12", "GITHUB_RUN_ATTEMPT": "2"})
        report.write_text("changed", encoding="utf-8")
        with self.assertRaisesRegex(RuntimeError, "hash mismatch"):
            module.validate_artifacts(self.root, required, metadata, "abc", {"GITHUB_RUN_ID": "12", "GITHUB_RUN_ATTEMPT": "2"})

    def test_backup_move_interrupt_restores_original_reports(self):
        outputs = self.write_old_outputs()
        interrupted = False
        def interrupt_once(source, destination):
            nonlocal interrupted
            if not interrupted:
                interrupted = True
                raise KeyboardInterrupt()
            os.replace(source, destination)
        result, stderr = self.run_inline(replace_side_effect=interrupt_once)
        self.assertEqual(result, 130, stderr)
        self.assert_outputs_equal(outputs)
        self.assertEqual(self.backup_directories(), [])

    def test_backup_move_interrupt_after_rename_keeps_moved_item_in_ledger(self):
        outputs = self.write_old_outputs()
        real_replace = os.replace
        interrupted = False
        def move_then_interrupt(source, destination):
            nonlocal interrupted
            real_replace(source, destination)
            if not interrupted:
                interrupted = True
                raise KeyboardInterrupt()
        result, stderr = self.run_inline(replace_side_effect=move_then_interrupt)
        self.assertEqual(result, 130, stderr)
        self.assert_outputs_equal(outputs)
        self.assertEqual(self.backup_directories(), [])

    def test_backup_move_error_after_rename_restores_moved_item(self):
        outputs = self.write_old_outputs()
        real_replace = os.replace
        failed = False
        def move_then_fail(source, destination):
            nonlocal failed
            real_replace(source, destination)
            if not failed:
                failed = True
                raise OSError("injected post-rename backup error")
        result, stderr = self.run_inline(replace_side_effect=move_then_fail)
        self.assertEqual(result, 1, stderr)
        self.assert_outputs_equal(outputs)
        self.assertEqual(self.backup_directories(), [])

    def test_second_interrupt_during_rollback_preserves_recovery_backup(self):
        self.write_old_outputs()
        real_replace = os.replace
        interrupted = False
        def interrupt_restore(source, destination):
            nonlocal interrupted
            source = Path(source)
            if source.parent.name.startswith(".coverage-provenance-backup-") and not interrupted:
                interrupted = True
                raise KeyboardInterrupt()
            real_replace(source, destination)
        result, stderr = self.run_inline(
            replace_side_effect=interrupt_restore,
            collector_side_effect=self.fake_collection(returncode=17),
        )
        self.assertEqual(result, 17, stderr)
        self.assertIn("rollback was interrupted", stderr)
        self.assert_old_metadata_recovery_backup(stderr)

    def test_two_stage_collector_interrupt_terminates_kills_and_waits(self):
        outputs = self.write_old_outputs()
        calls = []
        def process_factory(command, **kwargs):
            class Process:
                pid = 987654321
                polls = 0
                returncode = -9
                def poll(self):
                    self.polls += 1
                    calls.append("poll")
                    if self.polls < 3:
                        raise KeyboardInterrupt()
                    return self.returncode
                def wait(self):
                    return self.returncode
            return Process()
        def fake_killpg(pid, sig):
            calls.append(f"signal:{sig}")
            if sig == 0:
                raise ProcessLookupError()
        result, stderr = self.run_inline(process_factory=process_factory, replace_side_effect=os.replace,
                                         killpg_side_effect=fake_killpg)
        self.assertEqual(result, 130, stderr)
        self.assertEqual(calls, ["poll", "signal:15", "poll", "signal:9", "poll", "signal:0"])
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        for relative, content in outputs.items():
            if relative != "coverage-metadata.json":
                self.assertEqual((self.root / relative).read_bytes(), content)
        self.assert_old_metadata_recovery_backup(stderr)

    def test_pseudo_windows_interrupt_markers_are_consumed_and_seen_after_dispatch(self):
        module = load_script()
        graceful = self.root / "graceful-request"
        force = self.root / "force-request"
        graceful_seen = self.root / "graceful-seen"
        force_seen = self.root / "force-seen"
        graceful.touch()
        calls = []

        class Process:
            pid = 5678
            polls = 0
            returncode = None

            def send_signal(self, value):
                calls.append(f"signal:{value}")

            def poll(self):
                self.polls += 1
                if self.polls == 1:
                    force.touch()
                    return None
                self.returncode = -9
                return self.returncode

        class Job:
            stopped = False

            def active(self):
                return not self.stopped

            def stop(self, force=False):
                calls.append(f"stop:{force}")
                self.stopped = force

        env = {
            "RLF_COVERAGE_TEST_MODE": "1",
            "RLF_COVERAGE_TEST_GRACEFUL_INTERRUPT": str(graceful),
            "RLF_COVERAGE_TEST_FORCE_INTERRUPT": str(force),
            "RLF_COVERAGE_TEST_GRACEFUL_SEEN": str(graceful_seen),
            "RLF_COVERAGE_TEST_FORCE_SEEN": str(force_seen),
        }
        with mock.patch.dict(os.environ, env, clear=False):
            with self.assertRaises(KeyboardInterrupt):
                module._wait_collector_tree(Process(), Job())

        self.assertEqual(calls, ["signal:1", "stop:True"])
        self.assertTrue(graceful_seen.is_file())
        self.assertTrue(force_seen.is_file())
        self.assertFalse(graceful.exists())
        self.assertFalse(force.exists())

    def test_collector_spawn_failure_restores_old_reports(self):
        outputs = self.write_old_outputs()

        def fail_spawn(command, cwd, **kwargs):
            raise OSError("injected collector spawn failure")

        result, stderr = self.run_inline(process_factory=fail_spawn, replace_side_effect=os.replace)
        self.assertEqual(result, 1, stderr)
        self.assertIn("injected collector spawn failure", stderr)
        for relative, content in outputs.items():
            if relative == "coverage-metadata.json":
                self.assertFalse((self.root / relative).exists())
            else:
                self.assertEqual((self.root / relative).read_bytes(), content, relative)
        self.assert_old_metadata_recovery_backup(stderr)

    @unittest.skipUnless(os.name == "nt", "Windows Job Object process-tree behavior")
    def test_windows_interrupt_stops_descendant_before_rollback_and_unlock(self):
        outputs = self.write_old_outputs()
        started = self.root / "windows-descendant-started"
        graceful_interrupt = self.root / "windows-graceful-interrupt"
        force_interrupt = self.root / "windows-force-interrupt"
        graceful_seen = self.root / "windows-graceful-interrupt-seen"
        force_seen = self.root / "windows-force-interrupt-seen"
        before_handler = self.root / "windows-descendant-before-handler"
        child_stderr = self.root / "windows-descendant-stderr.log"
        child_exit = self.root / "windows-descendant-exit"
        spawn_error = self.root / "windows-descendant-spawn-error"
        release = self.root / "windows-descendant-release"
        done = self.root / "windows-descendant-done"
        child = (
            "import pathlib,signal,time\n"
            f"started=pathlib.Path({str(started)!r})\n"
            f"before_handler=pathlib.Path({str(before_handler)!r})\n"
            f"release=pathlib.Path({str(release)!r}); done=pathlib.Path({str(done)!r})\n"
            "before_handler.touch()\n"
            "signal.signal(signal.SIGBREAK, signal.SIG_IGN)\n"
            "started.touch()\n"
            "while not release.exists(): time.sleep(0.01)\n"
            "pathlib.Path('coverage-summary.md').write_bytes(b'late descendant overwrite')\n"
            "done.touch()\n"
        )
        self.coverage.write_text(
            "import signal,subprocess,sys,time\n"
            "import pathlib\n"
            "signal.signal(signal.SIGBREAK, signal.SIG_IGN)\n"
            f"child_stderr=pathlib.Path({str(child_stderr)!r})\n"
            f"child_exit=pathlib.Path({str(child_exit)!r})\n"
            f"spawn_error=pathlib.Path({str(spawn_error)!r})\n"
            "try:\n"
            "    with child_stderr.open('w', encoding='utf-8') as child_log:\n"
            f"        child=subprocess.Popen([sys.executable, '-c', {child!r}], cwd={str(self.root)!r}, stderr=child_log)\n"
            "except BaseException as error:\n"
            "    spawn_error.write_text(repr(error), encoding='utf-8')\n"
            "    raise\n"
            "while child.poll() is None: time.sleep(0.02)\n"
            "child_exit.write_text(str(child.returncode), encoding='ascii')\n"
            "raise SystemExit(child.returncode or 1)\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["RLF_COVERAGE_COMMAND"] = str(self.coverage)
        env["RLF_COVERAGE_TEST_MODE"] = "1"
        env["RLF_COVERAGE_TEST_GRACEFUL_INTERRUPT"] = str(graceful_interrupt)
        env["RLF_COVERAGE_TEST_FORCE_INTERRUPT"] = str(force_interrupt)
        env["RLF_COVERAGE_TEST_GRACEFUL_SEEN"] = str(graceful_seen)
        env["RLF_COVERAGE_TEST_FORCE_SEEN"] = str(force_seen)
        wrapper_stdout = self.root / "windows-wrapper-stdout.log"
        wrapper_stderr = self.root / "windows-wrapper-stderr.log"
        run_component = (f"{env.get('GITHUB_RUN_ID', 'local')}-"
                         f"{env.get('GITHUB_RUN_ATTEMPT', '1')}")
        collector_log = (self.root / "coverage-provenance-failures" / run_component
                         / "coverage-provenance.log")
        wrapper_stdout_file = wrapper_stdout.open("w", encoding="utf-8")
        wrapper_stderr_file = wrapper_stderr.open("w", encoding="utf-8")
        def read_wrapper_output():
            wrapper_stdout_file.flush()
            wrapper_stderr_file.flush()
            return (
                wrapper_stdout.read_text(encoding="utf-8", errors="replace"),
                wrapper_stderr.read_text(encoding="utf-8", errors="replace"),
            )

        try:
            wrapper = subprocess.Popen(
                [sys.executable, str(SCRIPT), "--project-root", str(self.root)],
                text=True, stdout=wrapper_stdout_file, stderr=wrapper_stderr_file, env=env,
                creationflags=0x00000200,
            )
        except BaseException:
            wrapper_stdout_file.close()
            wrapper_stderr_file.close()
            raise
        try:
            try:
                self._wait_for_path(started, wrapper)
            except AssertionError as error:
                stdout_text, stderr_text = read_wrapper_output()
                details = [
                    f"wrapper returncode: {wrapper.poll()}",
                    f"wrapper stdout:\n{stdout_text}",
                    f"wrapper stderr:\n{stderr_text}",
                    f"child reached pre-handler marker: {before_handler.exists()}",
                    f"child spawn error: {spawn_error.read_text(encoding='utf-8', errors='replace') if spawn_error.exists() else '<none>'}",
                    f"child exit: {child_exit.read_text(encoding='ascii') if child_exit.exists() else '<still running or not started>'}",
                    f"child stderr:\n{child_stderr.read_text(encoding='utf-8', errors='replace') if child_stderr.exists() else '<not created>'}",
                    f"collector log:\n{collector_log.read_text(encoding='utf-8', errors='replace') if collector_log.exists() else '<not created>'}",
                ]
                self.fail(f"{error}; startup diagnostics:\n" + "\n".join(details))
            # Windows CTRL_BREAK broadcasts can terminate the wrapper's
            # console group before Python handles the event. Inject only the
            # wrapper's first interrupt in test mode; the real descendant
            # remains in the native Job Object and ignores graceful signals.
            graceful_interrupt.touch()
            self._wait_for_path(graceful_seen, wrapper)
            self.assertFalse(force_seen.exists(), "force branch must wait for its second interrupt")
            try:
                wrapper.communicate(timeout=2)
            except subprocess.TimeoutExpired:
                # The collector and descendant ignore the graceful console
                # event, so a live wrapper must retain the output lock until
                # the second interrupt forces the Job Object to drain.
                concurrent = self.run_provenance()
                self.assertNotEqual(concurrent.returncode, 0)
                self.assertIn("another coverage provenance run is active", concurrent.stderr)
                force_interrupt.touch()
                self._wait_for_path(force_seen, wrapper)
                wrapper.communicate(timeout=20)
            self.assertTrue(force_seen.exists(), "the second injected interrupt must reach the force branch")
            self.assertEqual(wrapper.returncode, 130, "\n".join(read_wrapper_output()))
            self.assertEqual((self.root / "coverage-summary.md").read_bytes(),
                             outputs["coverage-summary.md"])
            self.assertFalse((self.root / "coverage-metadata.json").exists())
            with load_script().output_root_lock(self.root):
                pass

            release.touch()
            deadline = time.monotonic() + 1
            while not done.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            self.assertFalse(done.exists(), "terminated Job Object descendant wrote after rollback")
            self.assertEqual((self.root / "coverage-summary.md").read_bytes(),
                             outputs["coverage-summary.md"])
        finally:
            if wrapper.poll() is None:
                # Drive the real wait loop through graceful and force stop so
                # the collector Job Object drains before TemporaryDirectory
                # removes files that its descendants may still have open.
                graceful_interrupt.touch()
                graceful_deadline = time.monotonic() + 10
                while (wrapper.poll() is None and not graceful_seen.exists()
                       and time.monotonic() < graceful_deadline):
                    time.sleep(0.01)
                force_interrupt.touch()
                force_deadline = time.monotonic() + 20
                while (wrapper.poll() is None and not force_seen.exists()
                       and time.monotonic() < force_deadline):
                    time.sleep(0.01)
                wrapper.wait(timeout=20)
            wrapper_stdout_file.close()
            wrapper_stderr_file.close()

    @unittest.skipIf(os.name == "nt", "POSIX process-group behavior")
    def test_interrupt_waits_for_grandchild_before_rollback_and_unlock(self):
        outputs = self.write_old_outputs()
        github_summary = self.root / "github-step-summary.md"
        github_summary.write_text("previous body\n", encoding="utf-8")
        started = self.root.with_suffix(".grandchild-started")
        stop_seen = self.root.with_suffix(".grandchild-stop-seen")
        fifo = self.root.with_suffix(".grandchild-gate")
        os.mkfifo(fifo)
        self.coverage.write_text(
            """import os, pathlib, signal, socket, subprocess, sys, time
root = pathlib.Path.cwd()
control = socket.socket(fileno=0)
control.sendall((str(os.getpid()) + '\\n').encode())
if control.recv(16) != b'go\\n': raise SystemExit(91)
started = pathlib.Path(os.environ['FAKE_GRANDCHILD_STARTED'])
stop_seen = pathlib.Path(os.environ['FAKE_GRANDCHILD_STOP'])
fifo = os.environ['FAKE_GRANDCHILD_FIFO']
child = (\"import os,pathlib,signal,sys\\n\"
         \"signal.signal(signal.SIGTERM, lambda *args: pathlib.Path(os.environ['FAKE_GRANDCHILD_STOP']).touch())\\n\"
         \"with open(os.environ['FAKE_GRANDCHILD_FIFO'], 'rb') as gate: gate.readline()\\n\"
         \"pathlib.Path('coverage-summary.md').write_bytes(b'late child overwrite\\\\n')\\n\")
subprocess.Popen([sys.executable, '-c', child], cwd=root, env=os.environ.copy())
started.write_text(str(os.getpid()))
while True:
    time.sleep(1)
""",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["RLF_COVERAGE_COMMAND"] = str(self.coverage)
        env["RLF_COVERAGE_TEST_MODE"] = "1"
        env["FAKE_GRANDCHILD_STARTED"] = str(started)
        env["FAKE_GRANDCHILD_STOP"] = str(stop_seen)
        env["FAKE_GRANDCHILD_FIFO"] = str(fifo)
        env["GITHUB_STEP_SUMMARY"] = str(github_summary)
        wrapper, registered_group = self._start_registered_wrapper(
            SCRIPT, env, args=("--project-root", str(self.root)))
        gate = None
        try:
            self._wait_for_path(started, wrapper)
            # Opening the FIFO is a rendezvous with the real child reader.
            gate = os.open(fifo, os.O_WRONLY)
            wrapper.send_signal(signal.SIGINT)
            self._wait_for_path(stop_seen, wrapper)
            concurrent = self.run_provenance()
            self.assertNotEqual(concurrent.returncode, 0)
            self.assertIn("another coverage provenance run is active", concurrent.stderr)
            wrapper.send_signal(signal.SIGINT)
            stdout, stderr = wrapper.communicate(timeout=10)
            self.assertEqual(wrapper.returncode, 130, stdout + stderr)
            self.assertEqual((self.root / "coverage-summary.md").read_bytes(), outputs["coverage-summary.md"])
            self.assertEqual(github_summary.read_text(encoding="utf-8"), "previous body\n")
            with load_script().output_root_lock(self.root):
                pass
        finally:
            self._stop_owned_fixture(wrapper, registered_group)
            if gate is not None:
                os.close(gate)
            fifo.unlink(missing_ok=True)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux subreaper behavior")
    def test_linux_reaps_adopted_zombie_before_releasing_output_lock(self):
        outputs = self.write_old_outputs()
        libc = ctypes.CDLL(None, use_errno=True)
        previous = ctypes.c_int()
        self.assertEqual(libc.prctl(37, ctypes.byref(previous), 0, 0, 0), 0)
        self.assertEqual(libc.prctl(36, 1, 0, 0, 0), 0)
        self.addCleanup(libc.prctl, 36, previous.value, 0, 0, 0)
        started = self.root / "zombie-collector-started"
        child_pid_path = self.root / "zombie-child-pid"
        child_exited = self.root / "zombie-child-exited"
        child_ready = self.root / "zombie-child-ready"
        collector_group_control = self.root / "zombie-collector-group-control"
        child_code = (
            "import os,pathlib,signal,time\n"
            f"exited=pathlib.Path({str(child_exited)!r})\n"
            f"ready=pathlib.Path({str(child_ready)!r})\n"
            "def stop(*_):\n"
            "    exited.touch()\n"
            "    os._exit(0)\n"
            "signal.signal(signal.SIGTERM, stop)\n"
            "ready.touch()\n"
            "while True: time.sleep(1)\n"
        )
        collector_code = (
            "import os,pathlib,signal,socket,subprocess,sys,time\n"
            "control=socket.socket(fileno=0); control.sendall((str(os.getpid())+'\\n').encode())\n"
            "if control.recv(16) != b'go\\n': raise SystemExit(91)\n"
            f"pathlib.Path({str(collector_group_control)!r}).write_text(str(os.getpid()), encoding='ascii')\n"
            f"child_code={child_code!r}\n"
            f"child=subprocess.Popen([sys.executable,'-c',child_code], cwd={str(self.root)!r})\n"
            f"pathlib.Path({str(child_pid_path)!r}).write_text(str(child.pid), encoding='ascii')\n"
            f"while not pathlib.Path({str(child_ready)!r}).exists(): time.sleep(0.005)\n"
            f"pathlib.Path({str(started)!r}).write_text(str(os.getpid()), encoding='ascii')\n"
            "while True: time.sleep(1)\n"
        )
        self.coverage.write_text(collector_code, encoding="utf-8")
        env = os.environ.copy()
        env["RLF_COVERAGE_COMMAND"] = str(self.coverage)
        env["RLF_COVERAGE_TEST_MODE"] = "1"
        env["FAKE_ZOMBIE_PID"] = str(child_pid_path)
        env["FAKE_COLLECTOR_GROUP_CONTROL"] = str(collector_group_control)
        # Behavior fixture preserves the unreaped-zombie implementation from 4fc6a118.
        baseline_script = Path(__file__).parent / "fixtures" / "coverage-provenance-4fc6a118.py"
        baseline = None
        baseline_group = None
        baseline_child_pid = None
        try:
            baseline, baseline_group = self._start_registered_wrapper(
                baseline_script, env, args=("--project-root", str(self.root)))
            self._wait_for_path(started, baseline)
            baseline_child_pid = int(child_pid_path.read_text(encoding="ascii"))
            baseline.send_signal(signal.SIGINT)
            self._wait_for_path(child_exited, baseline)
            self.assertIsNone(baseline.poll(), "baseline should remain locked by the unreaped zombie")
            stat_path = Path(f"/proc/{baseline_child_pid}/stat")
            deadline = time.monotonic() + 5
            while (not stat_path.exists() or stat_path.read_text().split()[2] != "Z") and time.monotonic() < deadline:
                time.sleep(0.01)
            self.assertTrue(stat_path.exists(), "baseline descendant should remain a zombie")
            self.assertEqual(stat_path.read_text().split()[2], "Z")
            import fcntl
            lock_path = self.root.parent / f".{self.root.name}.coverage-provenance.lock"
            with lock_path.open("a+b") as lock:
                with self.assertRaises(BlockingIOError):
                    fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            concurrent = self.run_provenance(timeout=10)
            self.assertNotEqual(concurrent.returncode, 0)
            self.assertIn("another coverage provenance run is active", concurrent.stderr)
            os.waitpid(baseline_child_pid, 0)
            baseline_stdout, baseline_stderr = baseline.communicate(timeout=10)
            self.assertEqual(baseline.returncode, 130, baseline_stdout + baseline_stderr)
            for relative, content in outputs.items():
                if relative == "coverage-metadata.json":
                    self.assertFalse((self.root / relative).exists())
                else:
                    self.assertEqual((self.root / relative).read_bytes(), content)
        finally:
            if baseline is not None:
                self._stop_zombie_fixture(baseline, baseline_group, baseline_child_pid)

        for marker in (started, child_pid_path, child_exited, child_ready, collector_group_control):
            marker.unlink(missing_ok=True)
        wrapper, collector_group = self._start_registered_wrapper(
            SCRIPT, env, args=("--project-root", str(self.root)))
        child_pid = None
        try:
            self._wait_for_path(started, wrapper)
            child_pid = int(child_pid_path.read_text(encoding="ascii"))
            wrapper.send_signal(signal.SIGINT)
            self._wait_for_path(child_exited, wrapper)
            stdout, stderr = wrapper.communicate(timeout=10)
            self.assertEqual(wrapper.returncode, 130, stdout + stderr)
            with self.assertRaises(ChildProcessError):
                os.waitpid(child_pid, os.WNOHANG)
            with load_script().output_root_lock(self.root):
                pass
            for relative, content in outputs.items():
                if relative == "coverage-metadata.json":
                    self.assertFalse((self.root / relative).exists())
                else:
                    self.assertEqual((self.root / relative).read_bytes(), content)
        finally:
            self._stop_zombie_fixture(wrapper, collector_group, child_pid)

    @unittest.skipIf(os.name == "nt", "POSIX baseline process behavior")
    def test_baseline_interrupt_can_leave_a_late_report_writer(self):
        self.write_old_outputs()
        # Behavior fixture preserves the late-writer implementation from 9c78c831.
        baseline_script = Path(__file__).parent / "fixtures" / "coverage-provenance-9c78c831.py"
        started = self.root.with_suffix(".baseline-child-started")
        done = self.root.with_suffix(".baseline-child-done")
        fifo = self.root.with_suffix(".baseline-child-gate")
        os.mkfifo(fifo)
        self.coverage.write_text(
            """import os, pathlib, subprocess, sys, time
root = pathlib.Path.cwd()
child = ("import os,pathlib,sys\\n"
         "with open(os.environ['FAKE_BASELINE_FIFO'], 'rb') as gate: gate.readline()\\n"
         "pathlib.Path('coverage-summary.md').write_bytes(b'late child overwrite\\\\n')\\n"
         "pathlib.Path(os.environ['FAKE_BASELINE_DONE']).touch()\\n")
subprocess.Popen([sys.executable, '-c', child], cwd=root, env=os.environ.copy())
pathlib.Path(os.environ['FAKE_BASELINE_STARTED']).touch()
while True:
    time.sleep(1)
""",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["RLF_COVERAGE_COMMAND"] = str(self.coverage)
        env["RLF_COVERAGE_TEST_MODE"] = "1"
        env["FAKE_BASELINE_STARTED"] = str(started)
        env["FAKE_BASELINE_DONE"] = str(done)
        env["FAKE_BASELINE_FIFO"] = str(fifo)
        wrapper = subprocess.Popen(
            [sys.executable, str(baseline_script), "--project-root", str(self.root)],
            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env,
            start_new_session=True,
        )
        gate = None
        try:
            self._wait_for_path(started, wrapper)
            gate = os.open(fifo, os.O_WRONLY)
            wrapper.send_signal(signal.SIGINT)
            stdout, stderr = wrapper.communicate(timeout=10)
            self.assertEqual(wrapper.returncode, 130, stdout + stderr)
            os.write(gate, b"write\n")
            deadline = time.monotonic() + 10
            while not done.exists() and time.monotonic() < deadline:
                time.sleep(0.01)
            self.assertTrue(done.exists(), "baseline grandchild did not complete its synchronized write")
            self.assertEqual((self.root / "coverage-summary.md").read_bytes(), b"late child overwrite\n")
        finally:
            try:
                os.killpg(wrapper.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            if wrapper.poll() is None:
                wrapper.communicate(timeout=10)
            if gate is not None:
                os.close(gate)
            fifo.unlink(missing_ok=True)

    def _wait_for_path(self, path, process, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if path.exists():
                return
            if process.poll() is not None:
                stdout, stderr = process.communicate()
                self.fail(f"collector exited before {path.name}: {stdout}{stderr}")
            time.sleep(0.01)
        self.fail(f"timed out waiting for synchronization signal {path.name}")

    def test_coverage_failure_does_not_publish_success_summary(self):
        result = self.run_provenance({"FAKE_COVERAGE_FAIL": "1"})
        self.assertEqual(result.returncode, 17)
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        self.assertFalse((self.root / "coverage-summary.md").exists())

    def test_old_summary_is_isolated_before_command_runs(self):
        (self.root / "coverage-summary.md").write_text("old success\n")
        result = self.run_provenance()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("## New coverage\n", (self.root / "coverage-summary.md").read_text())

    def test_tracked_configuration_change_during_collection_rejects_success_and_restores_reports(self):
        outputs = self.write_old_outputs()
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\n(root / '.infra/coverage/coverage.json').write_text('{\\\"scope\\\": \\\"workspace\\\"}', encoding='utf-8')\n",
            encoding="utf-8",
        )

        result = self.run_provenance()

        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        self.assertEqual((self.root / ".infra/coverage/coverage.json").read_text(),
                         '{"scope": "workspace"}')
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(), outputs["coverage-summary.md"])

    def test_capture_source_state_hashes_bytes_not_size_or_mtime(self):
        module = load_script()
        source = self.root / "same-size.txt"
        source.write_bytes(b"first")
        before = module.capture_source_state(self.root)
        timestamp = source.stat().st_mtime_ns
        source.write_bytes(b"other")
        os.utime(source, ns=(timestamp, timestamp))
        after = module.capture_source_state(self.root)
        self.assertNotEqual(before["files"]["same-size.txt"], after["files"]["same-size.txt"])

    def test_capture_source_state_handles_newlines_symlinks_and_component_exclusions(self):
        module = load_script()
        (self.root / "line\nbreak.txt").write_text("tracked by enumeration", encoding="utf-8")
        (self.root / "src").mkdir()
        (self.root / "src/coverage.json").write_text("source input", encoding="utf-8")
        target = self.root.parent / "target-one-coverage-test"
        target.write_text("outside target content", encoding="utf-8")
        link = self.root / "source-link"
        link.symlink_to(target.name)
        before = module.capture_source_state(self.root)
        self.assertIn("line\nbreak.txt", before["files"])
        self.assertIn("src/coverage.json", before["files"])
        self.assertEqual(before["files"]["source-link"]["kind"], "symlink")
        target.write_text("different outside target content", encoding="utf-8")
        self.assertEqual(before["fingerprint_sha256"], module.capture_source_state(self.root)["fingerprint_sha256"])
        link.unlink()
        link.symlink_to("target-two-coverage-test")
        after = module.capture_source_state(self.root)
        self.assertNotEqual(before["files"]["source-link"], after["files"]["source-link"])
        self.assertEqual(before["config_sha256"][".infra/coverage/coverage.json"],
                         hashlib.sha256(b"{}").hexdigest())

    def test_capture_source_state_excludes_generated_outputs_and_root_backups(self):
        module = load_script()
        before = module.capture_source_state(self.root)
        log_path = self.root / "coverage-provenance-failures/local-1/coverage-provenance.log"
        log_path.parent.mkdir(parents=True)
        log_path.write_text("log", encoding="utf-8")
        (self.root / "coverage-summary.md").write_text("report", encoding="utf-8")
        backup = self.root / ".coverage-provenance-backup-test"
        backup.mkdir()
        (backup / "previous-input.txt").write_text("backup", encoding="utf-8")
        after = module.capture_source_state(self.root)
        self.assertEqual(before["fingerprint_sha256"], after["fingerprint_sha256"])

    def test_resolved_path_dependency_sources_include_adjacent_local_packages(self):
        root = self.root
        module = load_script()
        toolchain = module.configured_build_toolchain(root)
        (root / "Cargo.toml").write_text(
            '[package]\nname="fixture-root"\nversion="0.1.0"\nedition="2021"\n'
            '[dependencies]\nleft={package="shared-local",path="deps/left"}\n'
            'right={package="shared-local",path="deps/right"}\n',
            encoding="utf-8",
        )
        (root / "src").mkdir()
        (root / "src/lib.rs").write_text("pub fn fixture() {}\n", encoding="utf-8")
        for name in ("left", "right"):
            package = root / "deps" / name
            (package / "src").mkdir(parents=True)
            version = "0.1.0" if name == "left" else "0.2.0"
            (package / "Cargo.toml").write_text(
                f'[package]\nname="shared-local"\nversion="{version}"\nedition="2021"\n', encoding="utf-8")
            (package / "src/lib.rs").write_text("pub fn value() -> u8 { 1 }\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(root), "add", "Cargo.toml", "src", "deps"], check=True)
        subprocess.run(["git", "-C", str(root), "commit", "-qm", "fixture"], check=True)
        metadata = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--manifest-path", str(root / "Cargo.toml")],
            cwd=root, env={**os.environ, "RUSTUP_TOOLCHAIN": toolchain},
            text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True,
        )
        package_id = next(package["id"] for package in json.loads(metadata.stdout)["packages"]
                          if package["name"] == "fixture-root")
        capture = module.capture_path_dependency_inputs
        facts = {
            "manifest_path": str(root / "Cargo.toml"),
            "toolchain": toolchain,
            "features": ["all-features"],
            "target": os.environ.get("CARGO_BUILD_TARGET"),
            "locked": True,
            "package_ids": [package_id],
        }
        before = capture(root, facts)
        self.assertEqual({item["name"] for item in before}, {"fixture-root", "shared-local"})
        self.assertEqual(len({item["path"] for item in before}), 3)
        self.assertEqual(sum(item["name"] == "shared-local" for item in before), 2)
        left_before = next(item for item in before if item["path"].endswith("deps/left"))
        (root / "deps/left/src/lib.rs").write_text("pub fn value() -> u8 { 2 }\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(root), "add", "deps/left/src/lib.rs"], check=True)
        subprocess.run(["git", "-C", str(root), "commit", "-qm", "change local package"], check=True)
        after = capture(root, facts)
        left_after = next(item for item in after if item["path"].endswith("deps/left"))
        self.assertNotEqual(left_before["source_sha256"], left_after["source_sha256"])
        self.assertNotEqual(left_before["head"], left_after["head"])

        outputs = self.write_old_outputs()
        module = load_script()
        source = module.capture_source_state(root)
        changed = [dict(item) for item in after]
        next(item for item in changed if item["path"].endswith("deps/left"))["source_sha256"] = "changed"
        facts["package_ids"] = [package_id]
        effective = {
            "_collection_facts": facts,
            "features": ["all-features"],
            "scope": "package",
            "exclude_packages": [],
            "source_dirs": {},
            "threshold_exempt_files": {},
            "thresholds": {},
            "selected_packages": ["fixture-root"],
            "unselected_packages": [],
            "collection_argv": [".infra/bin/coverage.sh"],
            "report_scope": "default-members",
            "report_exclude_packages": [],
            "report_selected_packages": ["fixture-root"],
        }

        def write_reports(_command, *, cwd, **_kwargs):
            for relative, content in {
                "coverage-summary.md": "new summary\n", "coverage.json": "{}", "lcov.info": "",
                "coverage.txt": "", "coverage-badge.json": "{}", "ci-summary.json": "{}",
                "target/llvm-cov/html/index.html": "html", "target/llvm-cov/cobertura.xml": "<coverage/>",
            }.items():
                path = cwd / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content, encoding="utf-8")
            return None, None

        requests = module._SignalRequests()
        stderr = io.StringIO()
        path_input_samples = iter((after, after, changed))
        with (mock.patch.dict(os.environ, {}, clear=True),
              mock.patch.object(module, "configured_build_toolchain", return_value="stable"),
              mock.patch.object(module, "load_configuration", return_value=(effective, source["config_sha256"])),
              mock.patch.object(module, "capture_source_state", return_value=source),
              mock.patch.object(module, "git_info", return_value={"head": source["head"], "dirty": False}),
              mock.patch.object(module, "capture_path_dependency_inputs",
                                side_effect=lambda *_args, **_kwargs: next(path_input_samples)),
              mock.patch.object(module, "_collector_process", side_effect=write_reports),
              mock.patch.object(module, "_wait_collector_tree", return_value=0),
              mock.patch.object(module, "output", return_value="tool version"),
              mock.patch.object(module.shutil, "which", return_value=None),
              redirect_stderr(stderr)):
            result = module._run_locked(
                module.argparse.Namespace(coverage_args=[]), root, requests,
            )
        self.assertNotEqual(result, 0)
        self.assertIn("coverage source changed during collection", stderr.getvalue())
        self.assertFalse((root / "coverage-metadata.json").exists())
        for relative, content in outputs.items():
            if relative != "coverage-metadata.json":
                self.assertEqual((root / relative).read_bytes(), content, relative)
        self.assert_old_metadata_recovery_backup(stderr.getvalue())

    def test_production_path_inputs_ignore_generated_files_and_detect_dependency_mutation(self):
        module = load_script()
        root = self.root
        toolchain = module.configured_build_toolchain(root)
        cargo_env = {**os.environ, "RUSTUP_TOOLCHAIN": toolchain}
        dependency_temp = tempfile.TemporaryDirectory(prefix="coverage dependency ", dir=root.parent)
        self.addCleanup(dependency_temp.cleanup)
        dependency = Path(dependency_temp.name)
        for repo, name, manifest in (
            (root, "fixture-root", '[dependencies]\nlocal={package="fixture-local",path="../' + dependency.name + '"}\n'),
            (dependency, "fixture-local", ""),
        ):
            (repo / "Cargo.toml").write_text(
                f'[package]\nname="{name}"\nversion="0.1.0"\nedition="2021"\n{manifest}',
                encoding="utf-8",
            )
            (repo / "src").mkdir(exist_ok=True)
            (repo / "src/lib.rs").write_text("pub fn value() -> u8 { 1 }\n", encoding="utf-8")
            (repo / ".gitignore").write_text("cache/\ncoverage-provenance-failures/\n", encoding="utf-8")
            subprocess.run(["git", "-C", str(repo), "init", "-q"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.email", "coverage@example.invalid"], check=True)
            subprocess.run(["git", "-C", str(repo), "config", "user.name", "Coverage Test"], check=True)
            subprocess.run(["git", "-C", str(repo), "add", "."], check=True)
            subprocess.run(["git", "-C", str(repo), "commit", "-qm", "fixture"], check=True)
        (root / "Cargo.lock").unlink(missing_ok=True)
        lock_result = subprocess.run(["cargo", "generate-lockfile", "--manifest-path", str(root / "Cargo.toml")],
                                     cwd=root, env=cargo_env,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.assertEqual(lock_result.returncode, 0, lock_result.stderr)
        subprocess.run(["git", "-C", str(root), "add", "Cargo.lock"], check=True)
        subprocess.run(["git", "-C", str(root), "commit", "-qm", "lockfile"], check=True)

        generated = dependency / "cache/build.bin"
        generated.parent.mkdir()
        generated.write_text("ignored", encoding="utf-8")
        ignored_report = dependency / "coverage-provenance-failures/local-1/coverage-provenance.log"
        ignored_report.parent.mkdir(parents=True)
        ignored_report.write_text("log", encoding="utf-8")
        (dependency / "target").mkdir()
        (dependency / "target/source.rs").write_text("pub const TARGET_SOURCE: u8 = 1;\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(dependency), "add", "-f", "target/source.rs"], check=True)
        subprocess.run(["git", "-C", str(dependency), "commit", "-qm", "track target source"], check=True)
        facts = {
            "manifest_path": str(root / "Cargo.toml"), "toolchain": toolchain,
            "features": ["all-features"], "target": os.environ.get("CARGO_BUILD_TARGET"),
            "locked": True,
            "package_ids": [next(package["id"] for package in json.loads(subprocess.run(
                ["cargo", "metadata", "--format-version", "1", "--locked", "--manifest-path",
                 str(root / "Cargo.toml")], cwd=root, env=cargo_env,
                text=True, capture_output=True, check=True).stdout)["packages"]
                                    if package["name"] == "fixture-root")],
        }
        before = module.capture_path_dependency_inputs(root, facts)
        local_record = next(item for item in before if item["name"] == "fixture-local")
        self.assertEqual(local_record["head"], subprocess.run(
            ["git", "-C", str(dependency), "rev-parse", "HEAD"], text=True,
            capture_output=True, check=True).stdout.strip())

        def collect(_command, *, cwd, dependency_change=False, **_kwargs):
            for relative, content in {
                "coverage-summary.md": "new summary\n", "coverage.json": "{}", "lcov.info": "",
                "coverage.txt": "", "coverage-badge.json": "{}", "ci-summary.json": "{}",
                "target/llvm-cov/html/index.html": "html", "target/llvm-cov/cobertura.xml": "<coverage/>",
            }.items():
                path = cwd / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(content, encoding="utf-8")
            generated.write_text("ignored changed", encoding="utf-8")
            ignored_report.write_text("log changed", encoding="utf-8")
            if dependency_change:
                (dependency / "target/source.rs").write_text(
                    "pub const TARGET_SOURCE: u8 = 2;\n", encoding="utf-8")
            return None

        stable_project_state = module.capture_source_state(root)
        real_capture_source_state = module.capture_source_state
        real_metadata = module.capture_path_dependency_inputs
        stderr = io.StringIO()
        def invoke_collector(*, dependency_change):
            with (mock.patch.dict(os.environ, {"RLF_COVERAGE_TEST_MODE": "", "RLF_COVERAGE_COMMAND": ""}),
                  mock.patch.object(module, "_wait_collector_tree", return_value=0),
                  mock.patch.object(module, "output", return_value="tool version"),
                  mock.patch.object(module.shutil, "which", return_value=None),
                  mock.patch.object(module, "capture_source_state",
                                    side_effect=lambda path: (stable_project_state if Path(path).resolve() == root.resolve()
                                                              else real_capture_source_state(path))),
                  mock.patch.object(module, "git_info",
                                    return_value={"head": stable_project_state["head"], "dirty": False}),
                  mock.patch.object(module, "capture_path_dependency_inputs",
                                    side_effect=lambda r, f, **kw: real_metadata(r, f, **kw)),
                  mock.patch.object(module, "_collector_process",
                                    side_effect=lambda command, **kw: (collect(
                                        command, dependency_change=dependency_change, **kw), None)),
                  redirect_stderr(stderr)):
                return module._run_locked(module.argparse.Namespace(coverage_args=[]), root,
                                          module._SignalRequests())

        self.assertEqual(invoke_collector(dependency_change=False), 0, stderr.getvalue())
        metadata = json.loads((root / "coverage-metadata.json").read_text(encoding="utf-8"))
        dependency_record = next(item for item in metadata["path_dependency_sources"]
                                 if item["name"] == "fixture-local")
        self.assertEqual(dependency_record["path"], str(dependency))
        self.assertRegex(dependency_record["head"], r"^[0-9a-f]{40,64}$")
        self.assertEqual(stderr.getvalue(), "")

        replaced_outputs = self.write_old_outputs()
        stderr.seek(0)
        stderr.truncate()
        self.assertEqual(invoke_collector(dependency_change=False), 0, stderr.getvalue())
        self.assertIn("coverage-metadata.json", replaced_outputs)
        self.assertEqual(json.loads((root / "coverage-metadata.json").read_text(encoding="utf-8"))["schema"], 1)
        self.assertEqual((root / "coverage-summary.md").read_text(encoding="utf-8").splitlines()[0],
                         "new summary")

        old_outputs = self.write_old_outputs()
        target_state_before = module.capture_source_state(dependency)
        stderr.seek(0)
        stderr.truncate()
        result = invoke_collector(dependency_change=True)
        target_state_after = module.capture_source_state(dependency)
        self.assertNotEqual(target_state_before["fingerprint_sha256"],
                            target_state_after["fingerprint_sha256"])
        self.assertNotEqual(result, 0)
        self.assertFalse((root / "coverage-metadata.json").exists())
        self.assertIn("coverage source changed during collection", stderr.getvalue())
        self.assertFalse((root / "coverage-metadata.json").exists())
        for relative, content in old_outputs.items():
            if relative != "coverage-metadata.json":
                self.assertEqual((root / relative).read_bytes(), content, relative)
        self.assert_old_metadata_recovery_backup(stderr.getvalue())

    def test_capture_source_state_marks_missing_configuration_and_rejects_special_entries(self):
        module = load_script()
        config = self.root / ".infra/coverage/coverage.json"
        config.unlink()
        missing = module.capture_source_state(self.root)
        self.assertIsNone(missing["config_sha256"][".infra/coverage/coverage.json"])
        config.write_text("{}", encoding="utf-8")
        present = module.capture_source_state(self.root)
        self.assertNotEqual(missing["fingerprint_sha256"], present["fingerprint_sha256"])

        (self.root / "unsupported").mkdir()
        with mock.patch.object(module.subprocess, "run", side_effect=[
            subprocess.CompletedProcess([], 0, b"head\n", b""),
            subprocess.CompletedProcess([], 0, b"unsupported\0", b""),
        ]):
            with self.assertRaisesRegex(RuntimeError, "unsupported project input kind"):
                module.capture_source_state(self.root)

    def test_capture_source_state_read_error_is_safe_and_names_only_relative_input(self):
        module = load_script()
        source = self.root / "unreadable-input.txt"
        source.write_text("private", encoding="utf-8")
        real_open = Path.open

        def fail_source_read(path, *args, **kwargs):
            if path == source:
                raise PermissionError("secret content must not appear")
            return real_open(path, *args, **kwargs)

        with mock.patch.object(Path, "open", fail_source_read):
            with self.assertRaisesRegex(RuntimeError, "unreadable-input.txt") as error:
                module.capture_source_state(self.root)
        self.assertNotIn(str(self.root), str(error.exception))
        self.assertNotIn("secret content", str(error.exception))

    def test_capture_source_state_retries_file_disappearing_during_read(self):
        module = load_script()
        source = self.root / "racing-input.txt"
        source.write_text("stable after retry", encoding="utf-8")
        real_open = Path.open
        attempts = 0

        def fail_once(path, *args, **kwargs):
            nonlocal attempts
            if path == source:
                attempts += 1
                if attempts == 1:
                    raise FileNotFoundError("transient race")
            return real_open(path, *args, **kwargs)

        with mock.patch.object(Path, "open", fail_once):
            state = module.capture_source_state(self.root)
        self.assertEqual(attempts, 2)
        self.assertEqual(state["files"]["racing-input.txt"]["kind"], "file")

    def test_capture_source_state_retries_when_enumerated_path_disappears_before_lstat(self):
        module = load_script()
        source = self.root / "listed-race.txt"
        source.write_text("exists in Git enumeration", encoding="utf-8")
        real_lstat = Path.lstat
        attempts = 0

        def fail_first_lstat(path, *args, **kwargs):
            nonlocal attempts
            if path == source:
                attempts += 1
                if attempts == 1:
                    raise FileNotFoundError("transient lstat race")
            return real_lstat(path, *args, **kwargs)

        with mock.patch.object(Path, "lstat", fail_first_lstat):
            state = module.capture_source_state(self.root)
        self.assertEqual(attempts, 2)
        self.assertEqual(state["files"]["listed-race.txt"]["kind"], "file")

    def test_capture_source_state_retries_when_symlink_disappears_before_readlink(self):
        module = load_script()
        target = self.root / "readlink-target"
        target.write_text("target", encoding="utf-8")
        link = self.root / "readlink-race"
        link.symlink_to(target.name)
        real_readlink = os.readlink
        attempts = 0

        def fail_first_readlink(path, *args, **kwargs):
            nonlocal attempts
            if Path(path) == link:
                attempts += 1
                if attempts == 1:
                    raise FileNotFoundError("transient readlink race")
            return real_readlink(path, *args, **kwargs)

        with mock.patch.object(module.os, "readlink", fail_first_readlink):
            state = module.capture_source_state(self.root)
        self.assertEqual(attempts, 2)
        self.assertEqual(state["files"]["readlink-race"]["kind"], "symlink")

    def test_capture_source_state_only_marks_listed_path_missing_after_stable_retry(self):
        module = load_script()
        source = self.root / "stably-missing-listed.txt"
        source.write_text("listed by Git", encoding="utf-8")
        real_lstat = Path.lstat
        attempts = 0

        def always_missing_after_enumeration(path, *args, **kwargs):
            nonlocal attempts
            if path == source:
                attempts += 1
                raise FileNotFoundError("stable disappearance")
            return real_lstat(path, *args, **kwargs)

        with mock.patch.object(Path, "lstat", always_missing_after_enumeration):
            state = module.capture_source_state(self.root)
        self.assertEqual(attempts, 2)
        self.assertEqual(state["files"]["stably-missing-listed.txt"]["kind"], "missing")

    def test_head_change_during_collection_rejects_success_without_reverting_head(self):
        old_outputs = self.write_old_outputs()
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\nimport subprocess\nsubprocess.run(['git', 'commit', '--allow-empty', '-qm', 'collector commit'], check=True)\n",
            encoding="utf-8",
        )
        original_head = subprocess.check_output(["git", "-C", str(self.root), "rev-parse", "HEAD"], text=True).strip()
        result = self.run_provenance()
        current_head = subprocess.check_output(["git", "-C", str(self.root), "rev-parse", "HEAD"], text=True).strip()
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(current_head, original_head)
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(), old_outputs["coverage-summary.md"])

    def test_initial_observation_mismatch_exits_two_before_backup_or_collection(self):
        old_outputs = self.write_old_outputs()
        states = [
            {"head": "test", "files": {"input": {"kind": "file", "sha256": "a"}},
             "config_sha256": {}, "fingerprint_sha256": "a"},
            {"head": "test", "files": {"input": {"kind": "file", "sha256": "b"}},
             "config_sha256": {}, "fingerprint_sha256": "b"},
        ]
        collector = mock.Mock()
        result, stderr = self.run_inline(capture_source_side_effect=states,
                                         collector_side_effect=collector)
        collector.assert_not_called()
        self.assertEqual(result, 2, stderr)
        self.assert_outputs_equal(old_outputs)
        self.assertEqual(self.backup_directories(), [])

    def test_source_change_uses_existing_restore_path_and_retains_failed_recovery(self):
        old_outputs = self.write_old_outputs()
        stable = {"head": "test", "files": {"input": {"kind": "file", "sha256": "a"}},
                  "config_sha256": {}, "fingerprint_sha256": "a"}
        changed = {"head": "test", "files": {"input": {"kind": "file", "sha256": "b"}},
                   "config_sha256": {}, "fingerprint_sha256": "b"}
        real_replace = os.replace

        def fail_summary_restore(source, destination):
            source = Path(source)
            if source.parent.name.startswith(".coverage-provenance-backup-") and source.name == "coverage-summary.md":
                raise OSError("injected restore failure")
            real_replace(source, destination)

        result, stderr = self.run_inline(
            replace_side_effect=fail_summary_restore,
            collector_side_effect=self.fake_collection(),
            capture_source_side_effect=[stable, stable, changed],
        )
        self.assertEqual(result, 1, stderr)
        self.assertIn("coverage source changed during collection", stderr)
        backups = self.backup_directories()
        self.assertEqual(len(backups), 1)
        self.assertTrue((backups[0] / "coverage-summary.md").is_file())
        self.assertEqual((self.root / "coverage.txt").read_bytes(), old_outputs["coverage.txt"])

    def test_final_source_capture_failure_restores_old_reports_and_publishes_no_metadata(self):
        old_outputs = self.write_old_outputs()
        stable = {"head": "test", "files": {}, "config_sha256": {},
                  "fingerprint_sha256": "stable"}
        result, stderr = self.run_inline(
            replace_side_effect=os.replace,
            collector_side_effect=self.fake_collection(),
            capture_source_side_effect=[stable, stable, RuntimeError("safe input read failure")],
        )
        self.assertEqual(result, 1, stderr)
        self.assertIn("safe input read failure", stderr)
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(),
                         old_outputs["coverage-summary.md"])
        for relative, content in old_outputs.items():
            if relative != "coverage-metadata.json":
                self.assertEqual((self.root / relative).read_bytes(), content, relative)
        self.assert_old_metadata_recovery_backup(stderr)

    def test_tracked_rename_during_collection_is_rejected_and_kept(self):
        input_file = self.root / "rename-before.txt"
        input_file.write_text("source", encoding="utf-8")
        subprocess.run(["git", "-C", str(self.root), "add", "rename-before.txt"], check=True)
        subprocess.run(["git", "-C", str(self.root), "commit", "-qm", "add rename fixture"], check=True)
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\n(root / 'rename-before.txt').rename(root / 'rename-after.txt')\n",
            encoding="utf-8",
        )
        result = self.run_provenance()
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertFalse(input_file.exists())
        self.assertTrue((self.root / "rename-after.txt").is_file())
        self.assertFalse((self.root / "coverage-metadata.json").exists())

    def test_new_input_during_collection_is_rejected_and_kept(self):
        old_outputs = self.write_old_outputs()
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\n(root / 'new-input.txt').write_text('created by collector', encoding='utf-8')\n",
            encoding="utf-8",
        )

        result = self.run_provenance()

        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("new-input.txt", result.stderr)
        self.assertEqual((self.root / "new-input.txt").read_text(encoding="utf-8"),
                         "created by collector")
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(),
                         old_outputs["coverage-summary.md"])
        self.assertEqual((self.root / "coverage.json").read_bytes(), old_outputs["coverage.json"])
        self.assert_old_metadata_recovery_backup(result.stderr)

    def test_tracked_input_deleted_during_collection_is_rejected_and_kept(self):
        tracked = self.root / "deleted-input.txt"
        tracked.write_text("tracked before collection", encoding="utf-8")
        subprocess.run(["git", "-C", str(self.root), "add", "deleted-input.txt"], check=True)
        subprocess.run(["git", "-C", str(self.root), "commit", "-qm", "add deletion fixture"], check=True)
        old_outputs = self.write_old_outputs()
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\n(root / 'deleted-input.txt').unlink()\n",
            encoding="utf-8",
        )

        result = self.run_provenance()

        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("deleted-input.txt", result.stderr)
        self.assertFalse(tracked.exists())
        self.assertFalse((self.root / "coverage-metadata.json").exists())
        self.assertEqual((self.root / "coverage-summary.md").read_bytes(),
                         old_outputs["coverage-summary.md"])
        self.assertEqual((self.root / "coverage.json").read_bytes(), old_outputs["coverage.json"])
        self.assert_old_metadata_recovery_backup(result.stderr)

    def test_dirty_inputs_can_succeed_unchanged_and_record_matching_fingerprint(self):
        (self.root / "stable dirty input").write_text("unchanged", encoding="utf-8")
        result = self.run_provenance()
        self.assertEqual(result.returncode, 0, result.stderr)
        metadata = json.loads((self.root / "coverage-metadata.json").read_text())
        self.assertTrue(metadata["git"]["dirty"])
        self.assertEqual(metadata["source_verification"]["mode"], "start-end")
        self.assertEqual(metadata["source_verification"]["scope"],
                         "project-git-files-config-and-resolved-path-dependencies")
        self.assertEqual(metadata["path_dependency_sources"], [])
        self.assertEqual(len(metadata["source_verification"]["fingerprint_sha256"]), 64)

    def test_dirty_to_dirty_content_change_is_rejected_even_when_dirty_flag_stays_true(self):
        source = self.root / "dirty-input.txt"
        source.write_text("before", encoding="utf-8")
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + "\n(root / 'dirty-input.txt').write_text('after!', encoding='utf-8')\n",
            encoding="utf-8",
        )
        result = self.run_provenance()
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertEqual(source.read_text(encoding="utf-8"), "after!")
        self.assertFalse((self.root / "coverage-metadata.json").exists())

    def test_source_change_diagnostics_do_not_disclose_file_content_or_absolute_root(self):
        secret = "private-source-content-9238"
        self.coverage.write_text(
            self.coverage.read_text(encoding="utf-8")
            + f"\n(root / 'changed.py').write_text({secret!r}, encoding='utf-8')\n",
            encoding="utf-8",
        )
        result = self.run_provenance()
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("changed.py", result.stderr)
        self.assertNotIn(secret, result.stderr)
        self.assertNotIn(str(self.root), result.stderr)

    def test_missing_report_fails_and_does_not_publish_metadata(self):
        self.coverage.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        result = self.run_provenance()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "coverage-metadata.json").exists())

    def test_unknown_or_invalid_configuration_fails_closed(self):
        (self.root / ".infra/coverage/coverage.json").write_text('{"mystery": true}', encoding="utf-8")
        result = self.run_provenance()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "coverage-metadata.json").exists())

    def test_paths_with_spaces_are_passed_without_shell_interpolation(self):
        result = self.run_provenance()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads((self.root / "coverage-metadata.json").read_text())["project_root"], str(self.root))

    def test_dirty_worktree_is_recorded(self):
        (self.root / "untracked file").write_text("dirty")
        result = self.run_provenance()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(json.loads((self.root / "coverage-metadata.json").read_text())["git"]["dirty"])

    def test_actions_run_url_is_recorded(self):
        result = self.run_provenance({
            "GITHUB_SERVER_URL": "https://github.example",
            "GITHUB_REPOSITORY": "org/repo",
            "GITHUB_RUN_ID": "123",
            "GITHUB_RUN_ATTEMPT": "2",
        })
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            json.loads((self.root / "coverage-metadata.json").read_text())["run"]["url"],
            "https://github.example/org/repo/actions/runs/123/attempts/2",
        )


if __name__ == "__main__":
    unittest.main()
