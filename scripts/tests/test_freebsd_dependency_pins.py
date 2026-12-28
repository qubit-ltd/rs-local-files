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
            (root / "Cargo.lock").read_text(encoding="utf-8"),
            (root / ".infra/bin/ci-source-extra.sh").read_text(encoding="utf-8"),
        )

    def test_current_cross_check_uses_configured_toolchain(self):
        pins.validate(*self.sources())

    def test_wrong_registry_source_is_rejected(self):
        lock, source_extra = self.sources()
        package, separator, remaining = lock.partition('name = "qubit-operation"')
        self.assertTrue(separator)
        registry = "registry+https://github.com/rust-lang/crates.io-index"
        wrong_lock = package + separator + remaining.replace(registry, "git+https://example.invalid", 1)
        with self.assertRaisesRegex(pins.PinError, "expected current crates.io registry"):
            pins.validate(wrong_lock, source_extra)

    def test_cross_check_requires_configured_toolchain(self):
        lock, source_extra = self.sources()
        source_extra = source_extra.replace("build_toolchain=$(tool_default build_toolchain)", "")
        with self.assertRaisesRegex(pins.PinError, "must install and use the configured build toolchain"):
            pins.validate(lock, source_extra)

    def test_cross_check_requires_installation_before_cargo(self):
        lock, source_extra = self.sources()
        install = next(line for line in source_extra.splitlines() if "rust-toolchain.sh install --target" in line)
        check = next(line for line in source_extra.splitlines() if "check --locked --target x86_64-unknown-freebsd" in line)
        source_extra = source_extra.replace(install + "\n" + check, check + "\n" + install)
        with self.assertRaisesRegex(pins.PinError, "must install the target before running Cargo"):
            pins.validate(lock, source_extra)


if __name__ == "__main__":
    unittest.main()
