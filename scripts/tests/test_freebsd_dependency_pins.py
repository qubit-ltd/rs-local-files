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
        host_steps, vm_section = freebsd_job.split("uses: vmactions/freebsd-vm@", 1)
        preparation = "./.infra/bin/prepare-local-path-dependencies.sh"
        self.assertIn("toolchain: 1.100.1", host_steps)
        self.assertIn(preparation, host_steps)
        self.assertLess(host_steps.index("toolchain: 1.100.1"), host_steps.index(preparation))
        self.assertLess(host_steps.index(preparation), freebsd_job.index("uses: vmactions/freebsd-vm@"))
        self.assertIn(preparation, vm_section)
        self.assertLess(vm_section.index(preparation), vm_section.index("cargo fetch --locked"))
        python_install = "pkg install -y bash ca_root_nss coreutils git python311 rustup-init"
        python_selection = "export RS_INFRA_PYTHON=/usr/local/bin/python3.11"
        self.assertIn(python_install, vm_section)
        self.assertIn(
            "RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo rustup-init -y --no-modify-path --profile minimal --default-toolchain 1.100.1",
            vm_section,
        )
        self.assertIn("chmod -R a+rX /usr/local/rustup /usr/local/cargo", vm_section)
        self.assertIn("test \"$(command -v rustup)\" = /usr/local/cargo/bin/rustup", vm_section)
        self.assertIn("rustc --version | grep -F '1.100.1'", vm_section)
        self.assertIn("cargo --version | grep -F '1.100.1'", vm_section)
        self.assertIn("export CARGO_HOME=/tmp/ci-cargo", vm_section)
        self.assertIn("export HOME=/tmp/ci-home CARGO_HOME=/tmp/ci-cargo", vm_section)
        self.assertIn(python_selection, vm_section)
        self.assertLess(vm_section.index(python_install), vm_section.index(python_selection))
        self.assertLess(vm_section.index(python_selection), vm_section.index(preparation))
        self.assertLess(vm_section.index("\"$RS_INFRA_PYTHON\" -c 'import tomllib'"), vm_section.index(preparation))
        safe = 'git config --global --add safe.directory "$(cd "$GITHUB_WORKSPACE/.." && pwd -P)/rs-atomic"'
        permissions = 'chmod -R a+rX "$(cd "$GITHUB_WORKSPACE/.." && pwd -P)/rs-atomic"'
        self.assertLess(vm_section.index(safe), vm_section.index(preparation))
        self.assertLess(vm_section.index(permissions), vm_section.index(preparation))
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
                workflow.replace(
                    "            ./.infra/bin/prepare-local-path-dependencies.sh\n",
                    "",
                    1,
                ),
            )

    def test_wrong_registry_source_is_rejected(self):
        manifest, lock, workflow = self.sources()
        marker = 'name = "qubit-operation"\nversion = "0.3.2"\nsource = "registry+https://github.com/rust-lang/crates.io-index"'
        lock = lock.replace(marker, marker.replace("registry+https://github.com/rust-lang/crates.io-index", "git+https://example.invalid"))
        with self.assertRaisesRegex(pins.PinError, "expected current crates.io registry"):
            pins.validate(manifest, lock, workflow)

    def test_host_preparation_must_precede_freebsd_vm(self):
        manifest, lock, workflow = self.sources()
        host_preparation = "      - name: Prepare local path dependencies on host\n        run: ./.infra/bin/prepare-local-path-dependencies.sh\n"
        without_host_prep = workflow.replace(host_preparation, "")
        with self.assertRaisesRegex(pins.PinError, "host must install Rust 1.100.1"):
            pins.validate(manifest, lock, without_host_prep)

    def test_vm_safety_and_permissions_must_precede_preparation(self):
        manifest, lock, workflow = self.sources()
        safe = '            git config --global --add safe.directory "$(cd "$GITHUB_WORKSPACE/.." && pwd -P)/rs-atomic"\n'
        without_safe = workflow.replace(safe, "")
        with self.assertRaisesRegex(pins.PinError, "register rs-atomic as safe"):
            pins.validate(manifest, lock, without_safe)
        permissions = '            chmod -R a+rX "$(cd "$GITHUB_WORKSPACE/.." && pwd -P)/rs-atomic"\n'
        without_permissions = workflow.replace(permissions, "")
        with self.assertRaisesRegex(pins.PinError, "register rs-atomic as safe"):
            pins.validate(manifest, lock, without_permissions)


if __name__ == "__main__":
    unittest.main()
