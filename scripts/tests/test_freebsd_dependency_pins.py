import importlib.util
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "check_freebsd_dependency_pins.py"
spec = importlib.util.spec_from_file_location("freebsd_dependency_pins", SCRIPT)
pins = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pins)


class FreeBsdDependencyPinsTests(unittest.TestCase):
    def sources(self):
        root = SCRIPT.parents[1]
        return (
            (root / "Cargo.toml").read_text(encoding="utf-8"),
            (root / "Cargo.lock").read_text(encoding="utf-8"),
            (root / ".github/workflows/ci.yml").read_text(encoding="utf-8"),
        )

    def test_current_registry_sources_need_no_sibling_checkout(self):
        manifest, lock, workflow = self.sources()
        pins.validate(manifest, lock, workflow)
        freebsd_job = workflow.split("  verify:\n", 1)[0]
        preparation = "./.infra/bin/prepare-local-path-dependencies.sh"
        self.assertIn(preparation, freebsd_job)
        self.assertLess(freebsd_job.index(preparation), freebsd_job.index("cargo fetch --locked"))
        python_install = "pkg install -y bash ca_root_nss coreutils git python311 rustup-init"
        python_selection = "export RS_INFRA_PYTHON=/usr/local/bin/python3.11"
        self.assertIn(python_install, freebsd_job)
        self.assertIn(
            "RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo rustup-init -y --no-modify-path --profile minimal --default-toolchain 1.100.1",
            freebsd_job,
        )
        self.assertIn("chmod -R a+rX /usr/local/rustup /usr/local/cargo", freebsd_job)
        self.assertIn("test \"$(command -v rustup)\" = /usr/local/cargo/bin/rustup", freebsd_job)
        self.assertIn("rustc --version | grep -F '1.100.1'", freebsd_job)
        self.assertIn("cargo --version | grep -F '1.100.1'", freebsd_job)
        self.assertIn("export CARGO_HOME=/tmp/ci-cargo", freebsd_job)
        self.assertIn("export HOME=/tmp/ci-home CARGO_HOME=/tmp/ci-cargo", freebsd_job)
        self.assertIn(python_selection, freebsd_job)
        self.assertLess(freebsd_job.index(python_install), freebsd_job.index(python_selection))
        self.assertLess(freebsd_job.index(python_selection), freebsd_job.index(preparation))
        self.assertLess(freebsd_job.index("\"$RS_INFRA_PYTHON\" -c 'import tomllib'"), freebsd_job.index(preparation))
        self.assertNotIn("../rs-operation", freebsd_job)

    def test_declared_path_dependency_requires_preparation_before_fetch(self):
        manifest, lock, workflow = self.sources()
        manifest = manifest.replace(
            'qubit-operation = { version = "^0.3" }',
            'qubit-operation = { path = "../rs-operation" }',
        )
        pins.validate(manifest, lock, workflow)
        with self.assertRaisesRegex(pins.PinError, "does not prepare declared"):
            pins.validate(
                manifest,
                lock,
                workflow.replace("./.infra/bin/prepare-local-path-dependencies.sh\n", ""),
            )

    def test_wrong_registry_source_is_rejected(self):
        manifest, lock, workflow = self.sources()
        marker = 'name = "qubit-operation"\nversion = "0.3.2"\nsource = "registry+https://github.com/rust-lang/crates.io-index"'
        lock = lock.replace(marker, marker.replace("registry+https://github.com/rust-lang/crates.io-index", "git+https://example.invalid"))
        with self.assertRaisesRegex(pins.PinError, "expected current crates.io registry"):
            pins.validate(manifest, lock, workflow)


if __name__ == "__main__":
    unittest.main()
