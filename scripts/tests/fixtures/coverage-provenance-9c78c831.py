#!/usr/bin/env python3
"""Minimal historical negative control: interrupted wrapper leaves its writer alive."""

import argparse
import fcntl
import os
import signal
import subprocess
import sys
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--project-root", type=Path, required=True)
root = parser.parse_args().project_root
lock = (root.parent / f".{root.name}.coverage-provenance.lock").open("a+b")
fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
subprocess.Popen([sys.executable, os.environ["RLF_COVERAGE_COMMAND"]], cwd=root,
                 env=os.environ.copy(), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
try:
    while True:
        signal.pause()
except KeyboardInterrupt:
    raise SystemExit(130)
