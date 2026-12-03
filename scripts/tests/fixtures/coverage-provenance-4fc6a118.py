#!/usr/bin/env python3
"""Minimal historical negative control: group exit waits for an adopted zombie."""

import argparse
import fcntl
import os
import signal
import subprocess
import sys
import time
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--project-root", type=Path, required=True)
root = parser.parse_args().project_root
(root / "coverage-metadata.json").unlink(missing_ok=True)
lock = (root.parent / f".{root.name}.coverage-provenance.lock").open("a+b")
fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
collector = subprocess.Popen([sys.executable, os.environ["RLF_COVERAGE_COMMAND"]], cwd=root,
                             env=os.environ.copy(), start_new_session=True)
group_control = os.environ.get("FAKE_COLLECTOR_GROUP_CONTROL")
if group_control:
    try:
        Path(group_control).write_text(str(collector.pid), encoding="ascii")
    except OSError:
        # Historical fixture permits the diagnostic marker to be unavailable.
        pass
try:
    collector.wait()
except KeyboardInterrupt:
    try:
        os.killpg(collector.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass

    def force_collector(_signum, _frame):
        try:
            os.killpg(collector.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass

    signal.signal(signal.SIGINT, force_collector)
    collector.wait()
    child_pid_path = Path(os.environ["FAKE_ZOMBIE_PID"])
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        try:
            child_pid = int(child_pid_path.read_text(encoding="ascii"))
            Path(f"/proc/{child_pid}/stat").read_text(encoding="ascii")
        except (FileNotFoundError, ValueError):
            break
        time.sleep(0.01)
    raise SystemExit(130)
