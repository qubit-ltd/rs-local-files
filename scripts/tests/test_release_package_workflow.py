import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/release-package.yml"
class ReleasePackageWorkflowTests(unittest.TestCase):
    def run_in_adapter_fixture(self, *args, infra_status="0"):
        with tempfile.TemporaryDirectory() as temporary_directory:
            project = Path(temporary_directory)
            infra = project / ".infra"
            (infra / "bin").mkdir(parents=True)
            shutil.copy2(ROOT / ".infra/bin/ci-check.sh", infra / "bin/ci-check.sh")
            shutil.copy2(ROOT / ".infra/project-ci-check.local.sh", infra / "project-ci-check.local.sh")

            capture = project / "commands.txt"
            infra_tool = infra / "bin/infra-tool.sh"
            infra_tool.write_text(
                "#!/usr/bin/env bash\n"
                "printf '%s\\t' \"$@\" >> \"$CAPTURE\"\n"
                "printf '\\n' >> \"$CAPTURE\"\n"
                "exit \"${INFRA_TOOL_STATUS:-0}\"\n",
                encoding="utf-8",
            )
            infra_tool.chmod(0o755)

            bootstrap = infra / "bootstrap.sh"
            bootstrap.write_text(
                "#!/usr/bin/env bash\n"
                "printf '%s\\t' \"$@\" >> \"$CAPTURE\"\n"
                "printf '\\n' >> \"$CAPTURE\"\n"
                "exit \"${BOOTSTRAP_STATUS:-0}\"\n",
                encoding="utf-8",
            )
            bootstrap.chmod(0o755)

            environment = os.environ.copy()
            environment.update(
                {"CAPTURE": str(capture), "INFRA_TOOL_STATUS": infra_status, "BOOTSTRAP_STATUS": "23"}
            )
            result = subprocess.run(
                [str(infra / "bin/ci-check.sh"), *args],
                env=environment,
                text=True,
                capture_output=True,
                check=False,
            )
            recorded = capture.read_text(encoding="utf-8").splitlines() if capture.exists() else []
            return result, project, recorded

    def test_managed_verify_selector_uses_the_bootstrap_entry_point(self):
        result, project, recorded = self.run_in_adapter_fixture("--only=verify")
        self.assertEqual(result.returncode, 23)
        self.assertEqual(recorded, [".infra/bin/ci-check.sh\t--only=verify\t"])

    def test_other_arguments_keep_the_bootstrap_path_and_status(self):
        result, _, recorded = self.run_in_adapter_fixture("--only", "clippy", "--verbose")
        self.assertEqual(result.returncode, 23)
        self.assertEqual(recorded, [".infra/bin/ci-check.sh\t--only\tclippy\t--verbose\t"])

    def test_release_dispatch_runs_package_suite_and_archive_check(self):
        self.assertTrue(WORKFLOW.is_file(), "explicit release package workflow is missing")
        workflow = WORKFLOW.read_text(encoding="utf-8")
        self.assertRegex(workflow, r"(?m)^name: Release package validation$")
        self.assertRegex(workflow, r"(?m)^on:\n  workflow_dispatch:\s*$")
        self.assertIn("uses: actions/checkout@v6", workflow)
        self.assertIn("toolchain: 1.100.1", workflow)
        self.assertLess(
            workflow.index("rs-infra-verify run --suite package"),
            workflow.index("./scripts/check_release_package.sh"),
        )

    def test_ci_entry_selection_keeps_package_checks_in_release_flow(self):
        ordinary_ci = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        self.assertIn("  verify:\n    name: rust-ci / verify (${{ matrix.os }})", ordinary_ci)
        self.assertIn("os: [ubuntu-latest, windows-latest, macos-latest]", ordinary_ci)
        self.assertIn("run: ./.infra/bin/ci-check.sh --only=verify", ordinary_ci)
        self.assertNotIn("./.infra/project-ci-check.local.sh", ordinary_ci)
        self.assertIn("--only=style,clippy,coverage-cfg-clippy", ordinary_ci)
        self.assertIn("bash .infra/bin/ci-source-extra.sh", ordinary_ci)
        self.assertIn("verify-os: '[]'", ordinary_ci)
        self.assertIn("github-ci.yml@b531afdc0f7b8bf44d0477b114da2d1450c2e5c8", ordinary_ci)
        self.assertIn("  advanced-verification-plan:", ordinary_ci)
        self.assertIn("  advanced-verification:", ordinary_ci)
        self.assertIn("name: rust-ci / Infrastructure suite (${{ matrix.suite }} on ${{ matrix.os }})", ordinary_ci)
        self.assertIn("  coverage:\n    name: rust-ci / coverage\n    needs: [verify]", ordinary_ci)
        self.assertIn("name: rust-ci / advanced-verification-plan", ordinary_ci)
        self.assertIn("name: coverage-reports", ordinary_ci)
        self.assertIn("  pages:", ordinary_ci)
        self.assertIn("  pages-deploy:", ordinary_ci)
        self.assertIn("name: rust-ci / pages", ordinary_ci)
        self.assertIn("name: rust-ci / pages-deploy", ordinary_ci)
        self.assertNotIn("scripts/check_release_package.sh", ordinary_ci)
        self.assertNotIn("--suite package", ordinary_ci)
        self.assertNotIn("cargo package", ordinary_ci)

        source_extra = (ROOT / ".infra/bin/ci-source-extra.sh").read_text(encoding="utf-8")
        self.assertIn("cargo check --locked --manifest-path fuzz/Cargo.toml", source_extra)
        self.assertIn("RUNNER_OS", source_extra)
        self.assertIn("enabled = {'audit'}", ordinary_ci)
        self.assertIn("enabled.add('address-sanitizer')", ordinary_ci)
        self.assertIn("enabled.add('fuzz')", ordinary_ci)

        ci_tasks = (ROOT / ".infra/ci/ci.toml").read_text(encoding="utf-8")
        task_list = ci_tasks.splitlines()[0].partition("=")[2]
        self.assertIn('"verify"', task_list)
        self.assertNotIn('"package"', task_list)
        self.assertNotIn('"project-hook"', task_list)
        self.assertNotIn("hook =", ci_tasks)

        project_hook = (ROOT / ".infra/project-ci-check.local.sh").read_text(encoding="utf-8")
        self.assertIn("lock check", project_hook)
        for suite in ("build", "test", "doc"):
            self.assertIn(f"run --suite {suite}", project_hook)
        self.assertNotIn("--suite package", project_hook)

    def test_ordinary_source_entry_runs_source_suites_without_package_validation(self):
        entry = (ROOT / ".infra/project-ci-check.local.sh").read_text(encoding="utf-8")
        self.assertIn("lock check", entry)
        for suite in ("build", "test", "doc"):
            self.assertIn(f"run --suite {suite}", entry)
        self.assertNotIn("package", entry)

        workflow = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        self.assertIn("run: ./.infra/bin/ci-check.sh --only=verify", workflow)
        self.assertNotIn("run: ./.infra/project-ci-check.local.sh", workflow)
        self.assertIn("ci-source-extra.sh", workflow)
        package_workflow = WORKFLOW.read_text(encoding="utf-8")
        self.assertIn("name: Release package validation", package_workflow)


if __name__ == "__main__":
    unittest.main()
