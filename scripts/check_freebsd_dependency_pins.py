#!/usr/bin/env python3
"""Keep FreeBSD dependency preparation aligned with current Cargo sources."""

from __future__ import annotations

import argparse
import tomllib
from pathlib import Path


class PinError(ValueError):
    pass


def _path_dependencies(manifest: dict) -> set[str]:
    result: set[str] = set()

    def collect(table: dict) -> None:
        for name, value in table.items():
            if isinstance(value, dict) and "path" in value:
                result.add(name)

    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        collect(manifest.get(section, {}))
    for target in manifest.get("target", {}).values():
        if isinstance(target, dict):
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                collect(target.get(section, {}))
    workspace = manifest.get("workspace", {})
    collect(workspace.get("dependencies", {}))
    return result


def validate(manifest_source: str, lock_source: str, workflow: str) -> None:
    manifest = tomllib.loads(manifest_source)
    lock = tomllib.loads(lock_source)
    freebsd_job = workflow.split("  verify:\n", 1)[0]
    packages = {package["name"]: package for package in lock.get("package", [])}
    for name in ("qubit-operation", "qubit-io", "qubit-budget", "qubit-redact"):
        package = packages.get(name)
        if package is None or package.get("source") != "registry+https://github.com/rust-lang/crates.io-index":
            raise PinError(f"{name}: expected current crates.io registry source in Cargo.lock")

    if "../rs-operation" in freebsd_job:
        raise PinError("FreeBSD workflow still prepares the obsolete rs-operation sibling checkout")
    required_freebsd_setup = (
        "pkg install -y bash ca_root_nss coreutils git python311 rustup-init",
        "RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo rustup-init -y --no-modify-path --profile minimal --default-toolchain 1.100.1",
        "chmod -R a+rX /usr/local/rustup /usr/local/cargo",
        "export RUSTUP_HOME=/usr/local/rustup",
        'export PATH="/usr/local/cargo/bin:$PATH"',
        "export HOME=/tmp/ci-home CARGO_HOME=/tmp/ci-cargo RUSTUP_HOME=/usr/local/rustup PATH=\"/usr/local/cargo/bin:$PATH\" CARGO_TARGET_DIR=/tmp/ci-target",
    )
    for requirement in required_freebsd_setup:
        if requirement not in freebsd_job:
            raise PinError(f"FreeBSD workflow is missing required Rust toolchain setup: {requirement}")
    if freebsd_job.index("rustup-init -y") > freebsd_job.index("chmod -R a+rX"):
        raise PinError("FreeBSD rustup toolchain must be installed before permissions are opened")
    path_dependencies = _path_dependencies(manifest)
    preparation = "./.infra/bin/prepare-local-path-dependencies.sh"
    cargo_fetch = "cargo fetch --locked"
    if path_dependencies:
        if preparation not in freebsd_job:
            raise PinError("FreeBSD workflow does not prepare declared Cargo path dependencies")
        if freebsd_job.index(preparation) > freebsd_job.index(cargo_fetch):
            raise PinError("FreeBSD path dependency preparation must precede cargo fetch")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--project-root", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args()
    root = args.project_root
    try:
        validate(
            (root / "Cargo.toml").read_text(encoding="utf-8"),
            (root / "Cargo.lock").read_text(encoding="utf-8"),
            (root / ".github/workflows/ci.yml").read_text(encoding="utf-8"),
        )
    except (OSError, PinError) as error:
        parser.error(str(error))
    print("FreeBSD dependency preparation matches Cargo.toml and Cargo.lock")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
