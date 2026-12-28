#!/usr/bin/env python3
"""Validate the FreeBSD cross-check toolchain and locked dependencies."""

from __future__ import annotations

import argparse
import tomllib
from pathlib import Path


class PinError(ValueError):
    pass


def validate(lock_source: str, source_extra: str) -> None:
    lock = tomllib.loads(lock_source)
    packages = {package["name"]: package for package in lock.get("package", [])}
    for name in ("qubit-operation", "qubit-io", "qubit-budget", "qubit-redact"):
        package = packages.get(name)
        if package is None or package.get("source") != "registry+https://github.com/rust-lang/crates.io-index":
            raise PinError(f"{name}: expected current crates.io registry source in Cargo.lock")

    configure = "build_toolchain=$(tool_default build_toolchain)"
    install = "./.infra/bin/rust-toolchain.sh install --target x86_64-unknown-freebsd"
    check = 'cargo "+$build_toolchain" check --locked --target x86_64-unknown-freebsd'
    if any(command not in source_extra for command in (configure, install, check)):
        raise PinError("FreeBSD cross-check must install and use the configured build toolchain")
    if not source_extra.index(configure) < source_extra.index(install) < source_extra.index(check):
        raise PinError("FreeBSD cross-check must install the target before running Cargo")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--project-root", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args()
    root = args.project_root
    try:
        validate(
            (root / "Cargo.lock").read_text(encoding="utf-8"),
            (root / ".infra/bin/ci-source-extra.sh").read_text(encoding="utf-8"),
        )
    except (OSError, PinError) as error:
        parser.error(str(error))
    print("FreeBSD cross-check uses the configured toolchain and registry dependencies")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
