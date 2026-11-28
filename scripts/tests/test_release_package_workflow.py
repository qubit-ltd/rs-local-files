import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/release-package.yml"
SOURCE_SUITES = [
    ["rs-infra-verify", "--project", "PROJECT", "lock", "check"],
    ["rs-infra-verify", "--project", "PROJECT", "run", "--suite", "build"],
    ["rs-infra-verify", "--project", "PROJECT", "run", "--suite", "test"],
    ["rs-infra-verify", "--project", "PROJECT", "run", "--suite", "doc"],
]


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

    def test_verify_selector_routes_to_the_four_source_suites_and_preserves_status(self):
        result, project, recorded = self.run_in_adapter_fixture("--only=verify")
        expected = [[*command[:2], str(project), *command[3:]] for command in SOURCE_SUITES]
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(recorded, ["\t".join(command) + "\t" for command in expected])

        failed, _, _ = self.run_in_adapter_fixture("--only=verify", infra_status="19")
        self.assertEqual(failed.returncode, 19)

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
        self.assertIn("toolchain: 1.94.0", workflow)
        self.assertLess(
            workflow.index("rs-infra-verify run --suite package"),
            workflow.index("./scripts/check_release_package.sh"),
        )

    def test_ordinary_ci_uses_source_suites_without_package_verification(self):
        ordinary_ci = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
        self.assertIn("--only=verify", ordinary_ci)
        self.assertNotIn("scripts/check_release_package.sh", ordinary_ci)
        self.assertNotIn("--suite package", ordinary_ci)
        self.assertNotIn("cargo package", ordinary_ci)

        ci_tasks = (ROOT / ".infra/ci/ci.toml").read_text(encoding="utf-8")
        task_list = ci_tasks.splitlines()[0].partition("=")[2]
        self.assertNotIn('"verify"', task_list)
        self.assertNotIn('"package"', task_list)
        self.assertEqual(task_list.count('"project-hook"'), 1)

        project_hook = (ROOT / ".infra/project-ci-check.local.sh").read_text(encoding="utf-8")
        self.assertIn("lock check", project_hook)
        for suite in ("build", "test", "doc"):
            self.assertIn(f"run --suite {suite}", project_hook)
        self.assertNotIn("--suite package", project_hook)


if __name__ == "__main__":
    unittest.main()
