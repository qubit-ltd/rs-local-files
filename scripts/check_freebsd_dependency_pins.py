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
    vm_marker = "uses: vmactions/freebsd-vm@"
    if vm_marker not in freebsd_job:
        raise PinError("FreeBSD workflow is missing the FreeBSD VM action")
    host_steps, vm_section = freebsd_job.split(vm_marker, 1)
    vm_section = vm_section.split("\n  # rs-infra-ci", 1)[0]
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
        if requirement not in vm_section:
            raise PinError(f"FreeBSD workflow is missing required Rust toolchain setup: {requirement}")
    if vm_section.index("rustup-init -y") > vm_section.index("chmod -R a+rX"):
        raise PinError("FreeBSD rustup toolchain must be installed before permissions are opened")
    python_install = "pkg install -y bash ca_root_nss coreutils git python311 rustup-init"
    python_selection = "export RS_INFRA_PYTHON=/usr/local/bin/python3.11"
    tomllib_check = '"$RS_INFRA_PYTHON" -c \'import tomllib\''
    vm_order = (python_install, python_selection, tomllib_check)
    if any(item not in vm_section for item in vm_order):
        raise PinError("FreeBSD VM is missing Python 3.11 selection or tomllib verification")
    if not vm_section.index(python_install) < vm_section.index(python_selection) < vm_section.index(tomllib_check):
        raise PinError("FreeBSD VM Python installation, selection, and tomllib verification are out of order")
    host_toolchain = "toolchain: 1.100.1"
    preparation = "./.infra/bin/prepare-local-path-dependencies.sh"
    if host_toolchain not in host_steps or preparation not in host_steps:
        raise PinError("FreeBSD host must install Rust 1.100.1 and prepare local path dependencies before the VM")
    if host_steps.index(host_toolchain) > host_steps.index(preparation):
        raise PinError("FreeBSD host Rust toolchain must be installed before dependency preparation")
    safe_directory = 'git config --global --add safe.directory "$(cd "$GITHUB_WORKSPACE/.." && pwd -P)/rs-atomic"'
    permissions = 'chmod -R a+rX "$(cd "$GITHUB_WORKSPACE/.." && pwd -P)/rs-atomic"'
    if safe_directory not in vm_section or permissions not in vm_section:
        raise PinError("FreeBSD VM must register rs-atomic as safe and grant read/traverse access")
    path_dependencies = _path_dependencies(manifest)
    preparation = "./.infra/bin/prepare-local-path-dependencies.sh"
    cargo_fetch = "cargo fetch --locked"
    if path_dependencies:
        if preparation not in vm_section:
            raise PinError("FreeBSD workflow does not prepare declared Cargo path dependencies")
        if vm_section.index(safe_directory) > vm_section.index(preparation) or vm_section.index(permissions) > vm_section.index(preparation):
            raise PinError("FreeBSD VM rs-atomic setup must precede path dependency preparation")
        if vm_section.index(preparation) > vm_section.index(cargo_fetch):
            raise PinError("FreeBSD path dependency preparation must precede cargo fetch")
        if vm_section.index(tomllib_check) > vm_section.index(preparation):
            raise PinError("FreeBSD VM tomllib verification must precede path dependency preparation")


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
