#!/usr/bin/env python3
"""Run the repository coverage entry point and attach same-run provenance."""

from __future__ import annotations

import argparse
import contextlib
import ctypes
import datetime as dt
import hashlib
import json
import os
import platform
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

OUTPUTS = (
    "coverage-summary.md",
    "coverage-metadata.json",
    "coverage.json",
    "lcov.info",
    "coverage.txt",
    "coverage-badge.json",
    "ci-summary.json",
    "target/llvm-cov",
)
CONFIG_FILES = (
    ".infra/coverage/coverage.json",
    ".infra/ci/coverage.json",
    ".infra/tools/defaults.toml",
    ".infra/bootstrap-source.json",
)
DEFAULT_THRESHOLDS = {"lines": {"minimum": 90, "inclusive": False},
                      "functions": {"minimum": 95, "inclusive": True},
                      "regions": {"minimum": 85, "inclusive": False}}
ALLOWED_CONFIG = {"scope", "exclude_packages", "source_dirs", "threshold_exempt_files",
                  "thresholds", "clippy", "coverage_cfg_clippy", "run_coverage_cfg_clippy"}


@contextlib.contextmanager
def output_root_lock(root: Path, requests: Any = None):
    """Exclusively lock a coverage output root until collection and rollback finish."""
    lock_path = root.parent / f".{root.name}.coverage-provenance.lock"
    try:
        lock = lock_path.open("a+b")
    except OSError as error:
        raise RuntimeError(f"could not open coverage provenance lock {lock_path}: {error}") from error
    try:
        if os.name == "nt":
            import msvcrt

            # Reading a byte range held by another process can raise
            # PermissionError on Windows. Ensure the byte exists by checking
            # the file length instead, which does not touch the locked byte.
            lock.seek(0, os.SEEK_END)
            if lock.tell() == 0:
                lock.write(b"\0")
                lock.flush()
            lock.seek(0)
            try:
                msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            except OSError as error:
                raise RuntimeError("another coverage provenance run is active for this output root") from error
        else:
            import fcntl

            try:
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError as error:
                raise RuntimeError("another coverage provenance run is active for this output root") from error
        yield
    finally:
        if requests is not None and requests.count and requests.summary_restore is not None:
            try:
                _rollback_step_summary(requests)
            except OSError as error:
                print(f"coverage provenance: could not roll back interrupted GitHub step summary: {error}",
                      file=sys.stderr)
        lock.close()


def _excluded_source_path(relative: str) -> bool:
    parts = relative.split("/")
    for output_path in OUTPUTS:
        output_parts = output_path.split("/")
        if parts[:len(output_parts)] == output_parts:
            return True
    return relative == "coverage-provenance.log" or relative.startswith("coverage-provenance-failures/") or (
        len(parts) > 1 and parts[0].startswith(".coverage-provenance-backup-")
    )


class _SourceInputRace(Exception):
    def __init__(self, relative: str):
        super().__init__(relative)
        self.relative = relative


def _capture_source_state_once(root: Path, *, allow_missing_git_paths: set[str] | None = None) -> dict[str, Any]:
    try:
        head_result = subprocess.run(["git", "rev-parse", "HEAD"], cwd=root,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False)
        files_result = subprocess.run(
            ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"], cwd=root,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=False,
        )
    except OSError as error:
        raise RuntimeError("could not enumerate Git project inputs") from error
    if head_result.returncode or files_result.returncode:
        raise RuntimeError("could not enumerate Git project inputs")
    try:
        head = head_result.stdout.decode("ascii").strip()
        listed = [os.fsdecode(item) for item in files_result.stdout.split(b"\0") if item]
    except UnicodeError as error:
        raise RuntimeError("Git returned an invalid project input name") from error
    listed_paths = set(listed)
    paths = set(listed_paths)
    paths.update(CONFIG_FILES)
    entries: dict[str, dict[str, str]] = {}
    for relative in sorted(paths, key=os.fsencode):
        if _excluded_source_path(relative):
            continue
        path = root / relative
        try:
            info = path.lstat()
        except FileNotFoundError:
            if relative in listed_paths and relative not in (allow_missing_git_paths or set()):
                raise _SourceInputRace(relative)
            entries[relative] = {"kind": "missing", "sha256": hashlib.sha256(b"missing").hexdigest()}
            continue
        except OSError as error:
            raise RuntimeError(f"could not read project input {relative!r}") from error
        if stat.S_ISLNK(info.st_mode):
            try:
                target = os.fsencode(os.readlink(path))
            except FileNotFoundError as error:
                raise _SourceInputRace(relative) from error
            except OSError as error:
                raise RuntimeError(f"could not read project input {relative!r}") from error
            kind = "symlink"
            digest = hashlib.sha256(target).hexdigest()
        elif stat.S_ISREG(info.st_mode):
            kind = "file"
            digest_object = hashlib.sha256()
            try:
                with path.open("rb") as source:
                    for chunk in iter(lambda: source.read(1024 * 1024), b""):
                        digest_object.update(chunk)
            except FileNotFoundError as error:
                raise _SourceInputRace(relative) from error
            except OSError as error:
                raise RuntimeError(f"could not read project input {relative!r}") from error
            digest = digest_object.hexdigest()
        else:
            raise RuntimeError(f"unsupported project input kind at {relative!r}")
        entries[relative] = {"kind": kind, "sha256": digest}

    config_digests = {
        relative: (entries[relative]["sha256"] if entries[relative]["kind"] == "file" else None)
        for relative in CONFIG_FILES
    }
    aggregate = hashlib.sha256()
    def feed(value: bytes) -> None:
        aggregate.update(len(value).to_bytes(8, "big"))
        aggregate.update(value)
    feed(head.encode("ascii"))
    for relative, entry in sorted(entries.items(), key=lambda pair: os.fsencode(pair[0])):
        feed(os.fsencode(relative))
        feed(entry["kind"].encode("ascii"))
        feed(entry["sha256"].encode("ascii"))
    return {"head": head, "files": entries, "config_sha256": config_digests,
            "fingerprint_sha256": aggregate.hexdigest()}


def capture_source_state(root: Path) -> dict[str, Any]:
    """Return content-only fingerprints, retrying once if an input vanishes mid-read."""
    try:
        return _capture_source_state_once(root)
    except _SourceInputRace as first_race:
        try:
            return _capture_source_state_once(root, allow_missing_git_paths={first_race.relative})
        except _SourceInputRace as error:
            raise RuntimeError("project input changed while it was being read") from error


def _source_difference(before: dict[str, Any], after: dict[str, Any]) -> list[str]:
    changes: list[str] = []
    if before["head"] != after["head"]:
        changes.append("HEAD")
    for relative in sorted(set(before["files"]) | set(after["files"]), key=os.fsencode):
        if before["files"].get(relative) != after["files"].get(relative):
            changes.append(relative)
    return changes


def capture_path_dependency_inputs(root: Path, facts: dict[str, Any], *,
                                  source_states: dict[str, dict[str, Any]] | None = None
                                  ) -> list[dict[str, str]]:
    """Fingerprint resolved local packages reachable from the selected coverage packages."""
    metadata_command = ["cargo", "metadata", "--format-version", "1"]
    features = facts["features"]
    if features == ["all-features"]:
        metadata_command.append("--all-features")
    elif features:
        metadata_command.extend(["--features", ",".join(features)])
    if facts["locked"]:
        metadata_command.append("--locked")
    target = facts["target"]
    if target:
        metadata_command.extend(["--filter-platform", target])
    metadata_command.extend(["--manifest-path", facts["manifest_path"]])
    metadata_env = os.environ.copy()
    metadata_env["RUSTUP_TOOLCHAIN"] = facts["toolchain"]
    if target:
        metadata_env["CARGO_BUILD_TARGET"] = target
    result = run(metadata_command, cwd=root, env=metadata_env)
    if result.returncode:
        raise RuntimeError("cargo metadata failed while capturing local dependency inputs")
    try:
        metadata = json.loads(result.stdout)
        packages = {package["id"]: package for package in metadata["packages"]}
        nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
        reachable: set[str] = set()
        pending = list(facts["package_ids"])
        while pending:
            package_id = pending.pop()
            if package_id in reachable:
                continue
            reachable.add(package_id)
            node = nodes.get(package_id)
            if node is None:
                raise RuntimeError("cargo metadata omitted a resolved package node")
            pending.extend(dependency["pkg"] for dependency in node["deps"])
        output = []
        captured_states = source_states if source_states is not None else {}
        for package_id in sorted(reachable):
            package = packages[package_id]
            if package.get("source") is not None:
                continue
            directory = Path(package["manifest_path"]).resolve().parent
            repository_result = run(["git", "rev-parse", "--show-toplevel"], cwd=directory)
            tracked_manifest = run(["git", "ls-files", "--error-unmatch", "--", "Cargo.toml"], cwd=directory)
            if repository_result.returncode or tracked_manifest.returncode:
                raise RuntimeError(f"cannot prove source repository for local package {package['name']!r}")
            repository = Path(repository_result.stdout.strip()).resolve()
            repository_key = os.path.normcase(str(repository))
            state = captured_states.get(repository_key)
            if state is None:
                state = capture_source_state(repository)
                captured_states[repository_key] = state
            output.append({"id": package_id, "name": package["name"], "path": str(directory),
                           "repository": str(repository), "head": state["head"],
                           "source_sha256": state["fingerprint_sha256"]})
        return output
    except (KeyError, TypeError, json.JSONDecodeError, OSError) as error:
        raise RuntimeError(f"could not capture resolved local package sources: {error}") from error


def add_path_inputs(source: dict[str, Any], inputs: list[dict[str, str]]) -> dict[str, Any]:
    source = dict(source)
    source["path_dependencies"] = inputs
    source["fingerprint_sha256"] = hashlib.sha256(
        (source["fingerprint_sha256"] + json.dumps(inputs, sort_keys=True, separators=(",", ":"))).encode()
    ).hexdigest()
    return source


def run(command: list[str], *, cwd: Path, env: dict[str, str] | None = None,
        capture: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(command, cwd=cwd, env=env, text=True, check=False,
                          stdout=subprocess.PIPE if capture else None,
                          stderr=subprocess.PIPE if capture else None)


class _WindowsCollectorJob:
    """Own the collector and every process it starts until the job drains."""

    def __init__(self) -> None:
        import ctypes
        from ctypes import wintypes

        self.ctypes = ctypes
        self.wintypes = wintypes
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        self.kernel32 = kernel32
        kernel32.CreateJobObjectW.restype = wintypes.HANDLE
        kernel32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
        kernel32.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int,
                                                     ctypes.c_void_p, wintypes.DWORD]
        kernel32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        kernel32.QueryInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int,
                                                       ctypes.c_void_p, wintypes.DWORD,
                                                       ctypes.c_void_p]
        kernel32.TerminateJobObject.argtypes = [wintypes.HANDLE, wintypes.UINT]
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        self.handle = kernel32.CreateJobObjectW(None, None)
        if not self.handle:
            raise OSError(ctypes.get_last_error(), "CreateJobObjectW failed")

        class BasicLimitInformation(ctypes.Structure):
            _fields_ = [("PerProcessUserTimeLimit", ctypes.c_longlong),
                        ("PerJobUserTimeLimit", ctypes.c_longlong),
                        ("LimitFlags", wintypes.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
                        ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wintypes.DWORD),
                        ("Affinity", ctypes.c_size_t), ("PriorityClass", wintypes.DWORD),
                        ("SchedulingClass", wintypes.DWORD)]
        class IoCounters(ctypes.Structure):
            _fields_ = [(name, ctypes.c_ulonglong) for name in
                        ("ReadOperationCount", "WriteOperationCount", "OtherOperationCount",
                         "ReadTransferCount", "WriteTransferCount", "OtherTransferCount")]
        class ExtendedLimitInformation(ctypes.Structure):
            _fields_ = [("BasicLimitInformation", BasicLimitInformation), ("IoInfo", IoCounters),
                        ("ProcessMemoryLimit", ctypes.c_size_t), ("JobMemoryLimit", ctypes.c_size_t),
                        ("PeakProcessMemoryUsed", ctypes.c_size_t), ("PeakJobMemoryUsed", ctypes.c_size_t)]
        limits = ExtendedLimitInformation()
        limits.BasicLimitInformation.LimitFlags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if not kernel32.SetInformationJobObject(self.handle, 9, ctypes.byref(limits), ctypes.sizeof(limits)):
            error = ctypes.get_last_error()
            kernel32.CloseHandle(self.handle)
            raise OSError(error, "SetInformationJobObject failed")

    def assign(self, process: subprocess.Popen[str]) -> None:
        if not self.kernel32.AssignProcessToJobObject(self.handle, process._handle):
            raise OSError(self.ctypes.get_last_error(), "AssignProcessToJobObject failed")

    def active(self) -> bool:
        # JobObjectBasicProcessIdList: two ULONGs followed by ULONG_PTR entries.
        pointer_size = self.ctypes.sizeof(self.ctypes.c_void_p)
        capacity = 64
        while capacity <= 1 << 20:
            size = 8 + pointer_size * capacity
            buffer = self.ctypes.create_string_buffer(size)
            if self.kernel32.QueryInformationJobObject(self.handle, 3, buffer, size, None):
                assigned, _returned = self.ctypes.cast(
                    buffer, self.ctypes.POINTER(self.wintypes.DWORD * 2),
                ).contents
                return bool(assigned)
            error = self.ctypes.get_last_error()
            if error != 234:  # ERROR_MORE_DATA: retry using the required count.
                raise OSError(error, "QueryInformationJobObject failed")
            assigned = self.ctypes.cast(
                buffer, self.ctypes.POINTER(self.wintypes.DWORD * 2),
            ).contents[0]
            capacity = max(capacity * 2, int(assigned) + 16)
        raise OSError("collector Job Object contains too many processes to enumerate")

    def stop(self, force: bool = False) -> None:
        if force:
            self.kernel32.TerminateJobObject(self.handle, 1)

    def close(self) -> None:
        if self.handle:
            self.kernel32.CloseHandle(self.handle)
            self.handle = None


class _SignalRequests:
    """Record stop requests without interrupting collector ownership code."""

    def __init__(self) -> None:
        self.count = 0
        self.previous: dict[int, Any] = {}
        self.summary_restore: tuple[Path, int, bool] | None = None

    def __enter__(self):
        for sig in (signal.SIGINT, signal.SIGTERM):
            self.previous[sig] = signal.getsignal(sig)
            signal.signal(sig, self._record)
        return self

    def _record(self, _sig: int, _frame: Any) -> None:
        self.count += 1

    def __exit__(self, *_exc: Any) -> None:
        for sig, handler in self.previous.items():
            signal.signal(sig, handler)


def _raise_for_signal_request(requests: _SignalRequests) -> None:
    if requests.count:
        raise KeyboardInterrupt


def _rollback_step_summary(requests: _SignalRequests) -> None:
    restore = requests.summary_restore
    if restore is None:
        return
    path, original_size, existed = restore
    if existed:
        with path.open("r+b") as summary:
            summary.truncate(original_size)
            summary.flush()
            os.fsync(summary.fileno())
    else:
        path.unlink(missing_ok=True)
    requests.summary_restore = None


def _append_step_summary(path: Path, report_path: Path, requests: _SignalRequests) -> None:
    report = report_path.read_bytes()
    report.decode("utf-8")
    if requests.count:
        return
    existed = path.exists()
    original_size = path.stat().st_size if existed else 0
    requests.summary_restore = (path, original_size, existed)
    descriptor = os.open(path, os.O_CREAT | os.O_WRONLY | os.O_APPEND, 0o666)
    try:
        offset = 0
        while offset < len(report):
            written = os.write(descriptor, report[offset:])
            if written <= 0:
                raise OSError("summary append made no progress")
            offset += written
            if requests.count:
                _rollback_step_summary(requests)
                return
        os.fsync(descriptor)
        # fsync is the commit point. Once it succeeds the appended bytes are
        # owned by this completed run, even if an interrupt arrived meanwhile.
        requests.summary_restore = None
    except BaseException:
        _rollback_step_summary(requests)
        raise
    finally:
        os.close(descriptor)


def _collector_process(command: list[str], *, cwd: Path, env: dict[str, str], log: Any):
    """Start a collector in a tree whose lifetime can be joined before rollback."""
    if os.name != "nt":
        reaper_state = _enable_linux_subreaper()
        try:
            process = subprocess.Popen(command, cwd=cwd, env=env, text=True, stdout=log,
                                       stderr=subprocess.STDOUT, start_new_session=True)
        except BaseException:
            _restore_linux_subreaper(reaper_state)
            raise
        process._coverage_subreaper_state = reaper_state
        return process, None

    # The gated Python parent is assigned to the Job before it can create the
    # actual collector. Descendants inherit Job membership automatically.
    gate_code = ("import subprocess,sys; sys.stdin.readline(); "
                 "raise SystemExit(subprocess.call(sys.argv[1:]))")
    job = _WindowsCollectorJob()
    process = None
    assigned = False
    try:
        process = subprocess.Popen([sys.executable, "-c", gate_code, *command], cwd=cwd, env=env,
                                   text=True, stdin=subprocess.PIPE, stdout=log,
                                   stderr=subprocess.STDOUT, creationflags=0x00000200)
        job.assign(process)
        assigned = True
        assert process.stdin is not None
        process.stdin.write("go\n")
        process.stdin.flush()
        process.stdin.close()
        return process, job
    except BaseException:
        if process is not None:
            # It is still gated unless all startup steps completed. Closing a
            # successfully assigned Job kills its members; otherwise terminate
            # the gated parent directly. In both cases join it before rollback.
            if assigned:
                job.stop(force=True)
                while True:
                    try:
                        if not job.active():
                            break
                    except KeyboardInterrupt:
                        job.stop(force=True)
                    except OSError:
                        job.stop(force=True)
                    time.sleep(0.02)
            elif process.poll() is None:
                try:
                    process.terminate()
                except OSError:
                    pass
            while process.poll() is None:
                try:
                    process.wait()
                except KeyboardInterrupt:
                    try:
                        process.kill()
                    except OSError:
                        pass
            job.close()
            raise
        job.close()
        raise


def _wait_collector_tree(process: subprocess.Popen[str], job: _WindowsCollectorJob | None,
                         requests: _SignalRequests | None = None) -> int:
    """Join all report writers; first interrupt requests stop, next forces it."""
    interrupted = False
    force = False
    test_graceful_interrupt = None
    test_force_interrupt = None
    test_graceful_seen = None
    test_force_seen = None
    if job is not None and os.environ.get("RLF_COVERAGE_TEST_MODE") == "1":
        graceful_path = os.environ.get("RLF_COVERAGE_TEST_GRACEFUL_INTERRUPT")
        force_path = os.environ.get("RLF_COVERAGE_TEST_FORCE_INTERRUPT")
        graceful_seen_path = os.environ.get("RLF_COVERAGE_TEST_GRACEFUL_SEEN")
        force_seen_path = os.environ.get("RLF_COVERAGE_TEST_FORCE_SEEN")
        if graceful_path:
            test_graceful_interrupt = Path(graceful_path)
        if force_path:
            test_force_interrupt = Path(force_path)
        if graceful_seen_path:
            test_graceful_seen = Path(graceful_seen_path)
        if force_seen_path:
            test_force_seen = Path(force_seen_path)
    returncode: int | None = None
    handled_requests = 0
    injected_requests = 0
    while True:
        try:
            if (not interrupted and test_graceful_interrupt is not None
                    and test_graceful_interrupt.exists()):
                # The Windows harness cannot safely broadcast CTRL_BREAK to
                # the wrapper without terminating its console group. Inject
                # the first interrupt at this wait-loop boundary instead.
                test_graceful_interrupt.unlink()
                injected_requests += 1
            if test_force_interrupt is not None and not force and test_force_interrupt.exists():
                # Inject the second interrupt at this same boundary, only in
                # test mode, so the native Job Object force-drain path runs.
                test_force_interrupt.unlink()
                injected_requests += 1
            requested = (requests.count if requests is not None else 0) + injected_requests
            while handled_requests < requested:
                handled_requests += 1
                if not interrupted:
                    interrupted = True
                    if job is None:
                        try:
                            os.killpg(process.pid, 15)
                        except OSError:
                            pass
                    else:
                        try:
                            process.send_signal(1)
                        except OSError:
                            pass
                    if test_graceful_seen is not None:
                        test_graceful_seen.touch()
                elif not force:
                    force = True
                    if job is None:
                        try:
                            os.killpg(process.pid, 9)
                        except OSError:
                            pass
                    else:
                        job.stop(force=True)
                    if test_force_seen is not None:
                        test_force_seen.touch()
            returncode = process.poll()
            if job is None:
                _reap_adopted_group_children(process, returncode)
                try:
                    os.killpg(process.pid, 0)
                    alive = True
                except ProcessLookupError:
                    alive = False
                except OSError:
                    alive = True
            else:
                try:
                    alive = job.active()
                except OSError:
                    job.stop(force=True)
                    alive = True
            if returncode is not None and not alive:
                if interrupted:
                    break
                return returncode
            time.sleep(0.02)
        except KeyboardInterrupt:
            if requests is not None:
                # Preserve compatibility with injected/legacy asynchronous
                # exceptions while the real handlers only record requests.
                requests.count += 1
                continue
            if not interrupted:
                interrupted = True
                if test_graceful_seen is not None:
                    test_graceful_seen.touch()
                if job is None:
                    try:
                        os.killpg(process.pid, 15)
                    except OSError:
                        pass
                else:
                    # CTRL_BREAK asks console descendants to stop cooperatively.
                    try:
                        process.send_signal(1)  # CTRL_BREAK_EVENT
                    except OSError:
                        pass
            elif not force:
                force = True
                if test_force_seen is not None:
                    test_force_seen.touch()
                if job is None:
                    try:
                        os.killpg(process.pid, 9)
                    except OSError:
                        pass
                elif job is not None:
                    job.stop(force=True)
            else:
                if job is None:
                    try:
                        os.killpg(process.pid, 9)
                    except OSError:
                        pass
                elif job is not None:
                    job.stop(force=True)
            # Keep consuming interrupts until the entire tree has stopped.
            continue
    raise KeyboardInterrupt


def _enable_linux_subreaper() -> tuple[Any, int] | None:
    """Temporarily adopt orphaned descendants so this collector group can be drained."""
    if not sys.platform.startswith("linux"):
        return None
    libc = ctypes.CDLL(None, use_errno=True)
    previous = ctypes.c_int()
    if libc.prctl(37, ctypes.byref(previous), 0, 0, 0) != 0:  # PR_GET_CHILD_SUBREAPER
        error = ctypes.get_errno()
        raise RuntimeError(f"could not read Linux child-subreaper state: {os.strerror(error)}")
    if libc.prctl(36, 1, 0, 0, 0) != 0:  # PR_SET_CHILD_SUBREAPER
        error = ctypes.get_errno()
        raise RuntimeError(f"could not enable Linux child subreaper: {os.strerror(error)}")
    return libc, previous.value


def _restore_linux_subreaper(state: tuple[Any, int] | None) -> None:
    if state is None:
        return
    libc, previous = state
    if libc.prctl(36, previous, 0, 0, 0) != 0:
        error = ctypes.get_errno()
        raise RuntimeError(f"could not restore Linux child-subreaper state: {os.strerror(error)}")


def _reap_adopted_group_children(process: subprocess.Popen[str], returncode: int | None) -> None:
    if returncode is None or not sys.platform.startswith("linux"):
        return
    while True:
        try:
            pid, _status = os.waitpid(-process.pid, os.WNOHANG)
        except ChildProcessError:
            return
        except InterruptedError:
            continue
        if pid == 0:
            return


def output(command: list[str], cwd: Path) -> str | None:
    try:
        result = run(command, cwd=cwd)
    except OSError:
        return None
    return result.stdout.strip() if result.returncode == 0 else None


def git_info(root: Path) -> dict[str, Any]:
    head = output(["git", "rev-parse", "HEAD"], root)
    status = output(["git", "status", "--porcelain", "--untracked-files=all"], root)
    if head is None or status is None:
        raise RuntimeError("could not read Git HEAD and dirty state")
    return {"head": head, "dirty": bool(status)}


def load_configuration(root: Path, *, test_mode: bool, build_toolchain: str,
                       coverage_args: list[str] | None = None) -> tuple[dict[str, Any], dict[str, str | None]]:
    config_path = root / ".infra/coverage/coverage.json"
    if config_path.exists():
        try:
            config = json.loads(config_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise RuntimeError(f"coverage configuration is unreadable: {error}") from error
        if not isinstance(config, dict) or set(config) - ALLOWED_CONFIG:
            raise RuntimeError("coverage configuration has unknown or invalid fields")
    else:
        config = {}
    scope = config.get("scope", "default-members")
    if scope not in {"default-members", "workspace", "package"}:
        raise RuntimeError(f"unknown coverage scope: {scope!r}")
    excluded = config.get("exclude_packages", [])
    if not isinstance(excluded, list) or any(not isinstance(item, str) or not item for item in excluded):
        raise RuntimeError("coverage exclude_packages is invalid")
    thresholds_config = config.get("thresholds", {})
    if not isinstance(thresholds_config, dict) or set(thresholds_config) - {"lines", "functions", "regions", "branches"}:
        raise RuntimeError("coverage thresholds are unknown or invalid")
    thresholds = dict(DEFAULT_THRESHOLDS)
    for metric in DEFAULT_THRESHOLDS:
        if metric in thresholds_config:
            value = thresholds_config[metric]
            if not isinstance(value, (int, float)) or isinstance(value, bool) or not 0 <= value <= 100:
                raise RuntimeError(f"invalid {metric} coverage threshold")
            thresholds[metric] = {"minimum": value, "inclusive": metric == "functions"}
    if "branches" in thresholds_config:
        value = thresholds_config["branches"]
        if not isinstance(value, (int, float)) or isinstance(value, bool) or not 0 <= value <= 100:
            raise RuntimeError("invalid branches coverage threshold")
        thresholds["branches"] = {"minimum": value, "inclusive": True}
    report_config_path = root / ".infra/ci/coverage.json"
    if report_config_path.is_file():
        try:
            report_config = json.loads(report_config_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise RuntimeError(f"report configuration is unreadable: {error}") from error
        if not isinstance(report_config, dict) or set(report_config) - {"scope", "exclude_packages"}:
            raise RuntimeError("report configuration has unknown or invalid fields")
    else:
        report_config = {}
    report_scope = report_config.get("scope", "default-members")
    report_excluded = report_config.get("exclude_packages", [])
    if report_scope not in {"default-members", "workspace", "package"}:
        raise RuntimeError(f"unknown report scope: {report_scope!r}")
    if not isinstance(report_excluded, list) or any(not isinstance(item, str) or not item for item in report_excluded):
        raise RuntimeError("report exclude_packages is invalid")
    if test_mode:
        selected_packages: list[str] = []
        unselected_packages: list[str] = []
        selected_report_packages: list[str] = []
        selected_package_ids: list[str] = []
    else:
        metadata_command = ["cargo", "metadata", "--format-version", "1", "--all-features", "--locked"]
        target = os.environ.get("CARGO_BUILD_TARGET")
        if target:
            metadata_command.extend(["--filter-platform", target])
        metadata_command.extend(["--manifest-path", str(root / "Cargo.toml")])
        metadata_env = os.environ.copy()
        metadata_env["RUSTUP_TOOLCHAIN"] = build_toolchain
        metadata_result = run(metadata_command, cwd=root, env=metadata_env)
        if metadata_result.returncode:
            raise RuntimeError("cargo metadata failed while resolving effective coverage packages")
        try:
            cargo_metadata = json.loads(metadata_result.stdout)
            member_ids = set(cargo_metadata["workspace_members"])
            default_ids = set(cargo_metadata["workspace_default_members"])
            manifest_path = (root / "Cargo.toml").resolve()
            packages = [package for package in cargo_metadata["packages"]
                        if package["id"] in member_ids]
            def is_selected(package: dict[str, Any]) -> bool:
                package_manifest = Path(package["manifest_path"]).resolve()
                return ((scope == "workspace") or
                        (scope == "default-members" and package["id"] in default_ids) or
                        (scope == "package" and package_manifest == manifest_path))
            package_names = {package["name"] for package in packages}
            if any(name not in package_names for name in excluded):
                raise RuntimeError("coverage config excludes an unknown workspace package")
            selected_packages = sorted(package["name"] for package in packages
                                       if is_selected(package) and package["name"] not in excluded)
            selected_package_ids = [package["id"] for package in packages
                                    if is_selected(package) and package["name"] not in excluded]
            unselected_packages = sorted(package_names - set(selected_packages))
            if any(name not in package_names for name in report_excluded):
                raise RuntimeError("report config excludes an unknown workspace package")
            selected_report_packages = sorted(
                package["name"] for package in packages
                if ((report_scope == "workspace") or
                    (report_scope == "default-members" and package["id"] in default_ids) or
                    (report_scope == "package" and Path(package["manifest_path"]).resolve() == manifest_path))
                and package["name"] not in report_excluded
            )
            if not selected_packages:
                raise RuntimeError("effective coverage package selection is empty")
        except (KeyError, TypeError, json.JSONDecodeError) as error:
            raise RuntimeError(f"could not resolve effective coverage packages: {error}") from error
    effective = {
        "config_path": ".infra/coverage/coverage.json",
        "scope": scope,
        "features": ["all-features"],
        "exclude_packages": excluded,
        "source_dirs": config.get("source_dirs", {}),
        "unconfigured_source_dirs_default": ["src"],
        "threshold_exempt_files": config.get("threshold_exempt_files", {}),
        "thresholds": thresholds,
        "collector_output": "coverage.json",
        "report_outputs": ["coverage-summary.md", "coverage.json", "lcov.info", "coverage.txt",
                           "coverage-badge.json", "ci-summary.json", "target/llvm-cov/cobertura.xml",
                           "target/llvm-cov/html/"],
        "selected_packages": selected_packages,
        "_collection_facts": {
            "manifest_path": str((root / "Cargo.toml").resolve()),
            "toolchain": build_toolchain,
            "features": ["all-features"],
            "target": os.environ.get("CARGO_BUILD_TARGET"),
            "locked": True,
            "package_ids": selected_package_ids,
        },
        "unselected_packages": unselected_packages,
        "collection_argv": [".infra/bin/coverage.sh", *(coverage_args or [])],
        "report_config_path": ".infra/ci/coverage.json",
        "report_scope": report_scope,
        "report_exclude_packages": report_excluded,
        "report_selected_packages": selected_report_packages,
    }
    digests: dict[str, str | None] = {}
    for relative in CONFIG_FILES:
        path = root / relative
        digests[relative] = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
    return effective, digests


def artifact_hashes(root: Path, required: list[str], log_path: Path) -> dict[str, str]:
    missing = [relative for relative in required if not (root / relative).is_file()]
    if missing:
        raise RuntimeError("coverage reports missing: " + ", ".join(missing))
    paths = set(required)
    html_root = root / "target/llvm-cov/html"
    paths.update(path.relative_to(root).as_posix() for path in html_root.rglob("*") if path.is_file())
    paths.add(log_path.relative_to(root).as_posix())
    digests: dict[str, str] = {}
    for relative in sorted(paths):
        digest = hashlib.sha256()
        with (root / relative).open("rb") as artifact:
            for chunk in iter(lambda: artifact.read(1024 * 1024), b""):
                digest.update(chunk)
        digests[relative] = digest.hexdigest()
    return digests


def validate_artifacts(root: Path, required: list[str], metadata: dict[str, Any],
                       expected_head: str, env: dict[str, str]) -> None:
    """Check the written manifest against this run and every current report byte."""
    run = metadata.get("run", {})
    git = metadata.get("git")
    if not isinstance(git, dict) or git.get("head") != expected_head:
        raise RuntimeError("coverage metadata commit SHA does not match the collected commit")
    if env.get("GITHUB_RUN_ID"):
        if run.get("kind") != "github-actions" or run.get("id") != env["GITHUB_RUN_ID"]:
            raise RuntimeError("coverage metadata run ID does not match this workflow run")
        if run.get("attempt") != env.get("GITHUB_RUN_ATTEMPT", "1"):
            raise RuntimeError("coverage metadata run attempt does not match this workflow attempt")
    elif run.get("kind") != "local":
        raise RuntimeError("coverage metadata run identity does not match this local run")
    hashes = metadata.get("artifact_sha256")
    if not isinstance(hashes, dict) or not set(required).issubset(hashes):
        raise RuntimeError("coverage metadata is missing required artifact hashes")
    if metadata.get("artifacts") != sorted(hashes):
        raise RuntimeError("coverage metadata artifact manifest does not match its hashes")
    for relative, expected in hashes.items():
        path = root / relative
        if not path.is_file():
            raise RuntimeError(f"coverage artifact listed in metadata is missing: {relative}")
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        if digest != expected:
            raise RuntimeError(f"coverage artifact hash mismatch: {relative}")


def configured_build_toolchain(root: Path) -> str:
    defaults = root / ".infra/tools/defaults.toml"
    try:
        for line in defaults.read_text(encoding="utf-8").splitlines():
            key, separator, value = line.partition("=")
            if separator and key.strip() == "build_toolchain":
                toolchain = value.strip().strip('"')
                if toolchain:
                    return toolchain
    except OSError as error:
        raise RuntimeError(f"could not read configured build toolchain: {error}") from error
    raise RuntimeError("build_toolchain is missing from .infra/tools/defaults.toml")


def run_url(env: dict[str, str]) -> dict[str, str]:
    server, repo, run_id = (env.get("GITHUB_SERVER_URL"), env.get("GITHUB_REPOSITORY"),
                            env.get("GITHUB_RUN_ID"))
    if server and repo and run_id:
        url = f"{server.rstrip('/')}/{repo}/actions/runs/{run_id}"
        if env.get("GITHUB_RUN_ATTEMPT"):
            url += f"/attempts/{env['GITHUB_RUN_ATTEMPT']}"
        return {"kind": "github-actions", "url": url, "id": run_id,
                "attempt": env.get("GITHUB_RUN_ATTEMPT", "1")}
    return {"kind": "local", "url": "local"}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--project-root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("coverage_args", nargs=argparse.REMAINDER)
    options = parser.parse_args()
    root = options.project_root.resolve()
    with _SignalRequests() as requests:
        try:
            with output_root_lock(root, requests):
                result = _run_locked(options, root, requests)
        except (RuntimeError, KeyboardInterrupt) as error:
            if isinstance(error, KeyboardInterrupt) or requests.count:
                print("coverage provenance: interrupted before collection setup completed", file=sys.stderr)
                return 130
            print(f"coverage provenance: {error}", file=sys.stderr)
            return 2
        if requests.count and result == 0:
            print("coverage provenance: interrupted after report commit", file=sys.stderr)
            return 130
        return result


def _run_locked(options: argparse.Namespace, root: Path, requests: _SignalRequests) -> int:
    if options.coverage_args and options.coverage_args[0] == "--":
        options.coverage_args = options.coverage_args[1:]
    test_mode = os.environ.get("RLF_COVERAGE_TEST_MODE") == "1"
    coverage_command = os.environ.get("RLF_COVERAGE_COMMAND") if test_mode else None
    command = ([sys.executable, coverage_command] if coverage_command else
               [str(root / ".infra/bin/coverage.sh")]) + options.coverage_args
    run_component = f"{os.environ.get('GITHUB_RUN_ID', 'local')}-{os.environ.get('GITHUB_RUN_ATTEMPT', '1')}"
    log_path = root / "coverage-provenance-failures" / run_component / "coverage-provenance.log"
    try:
        _raise_for_signal_request(requests)
        initial_source = capture_source_state(root)
        build_toolchain = configured_build_toolchain(root)
        effective, config_digests = load_configuration(
            root, test_mode=test_mode, build_toolchain=build_toolchain,
            coverage_args=options.coverage_args,
        )
        root_key = os.path.normcase(str(root.resolve()))
        path_inputs = (capture_path_dependency_inputs(
            root, effective["_collection_facts"], source_states={root_key: initial_source},
        )
                       if not test_mode else [])
        initial_source = add_path_inputs(initial_source, path_inputs)
        git = git_info(root)
        checked_root_source = capture_source_state(root)
        checked_source = add_path_inputs(
            checked_root_source,
            capture_path_dependency_inputs(
                root, effective["_collection_facts"], source_states={root_key: checked_root_source},
            ) if not test_mode else [],
        )
        if (_source_difference(initial_source, checked_source) or
                initial_source["fingerprint_sha256"] != checked_source["fingerprint_sha256"] or
                initial_source["config_sha256"] != config_digests or
                git["head"] != initial_source["head"]):
            raise RuntimeError("coverage source changed during initial verification")
        _raise_for_signal_request(requests)
    except KeyboardInterrupt:
        print("coverage provenance: interrupted during setup", file=sys.stderr)
        return 130
    except (OSError, RuntimeError) as error:
        print(f"coverage provenance: {error}", file=sys.stderr)
        return 2

    root.mkdir(parents=True, exist_ok=True)
    if requests.count:
        print("coverage provenance: interrupted before report backup", file=sys.stderr)
        return 130
    try:
        backup = Path(tempfile.mkdtemp(prefix=".coverage-provenance-backup-", dir=root))
    except OSError as error:
        if requests.count:
            print("coverage provenance: interrupted before report backup", file=sys.stderr)
            return 130
        print(f"coverage provenance: could not create backup directory: {error}", file=sys.stderr)
        return 1

    existing: list[str] = []
    backup_complete = False
    collection_started = False
    result: subprocess.CompletedProcess[str] | None = None
    try:
        for relative in OUTPUTS:
            _raise_for_signal_request(requests)
            original = root / relative
            if original.exists():
                destination = backup / relative
                destination.parent.mkdir(parents=True, exist_ok=True)
                try:
                    os.replace(original, destination)
                except (OSError, KeyboardInterrupt):
                    if destination.exists() and not original.exists():
                        existing.append(relative)
                    raise
                existing.append(relative)
        backup_complete = True

        rustc = output(["rustc", "-vV"], root) if not shutil.which("rustup") else None
        if shutil.which("rustup"):
            rustc = output(["rustup", "run", build_toolchain, "rustc", "-vV"], root)
            cargo = output(["rustup", "run", build_toolchain, "cargo", "--version"], root)
            llvm = output(["rustup", "run", build_toolchain, "cargo", "llvm-cov", "--version"], root)
        else:
            cargo = output(["cargo", "--version"], root)
            llvm = output(["cargo", "llvm-cov", "--version"], root)
        env = os.environ.copy()
        summary_path = env.pop("GITHUB_STEP_SUMMARY", None)
        log_path.parent.mkdir(parents=True, exist_ok=True)
        with log_path.open("w", encoding="utf-8") as log:
            collection_started = True
            _raise_for_signal_request(requests)
            collector, collector_job = _collector_process(command, cwd=root, env=env, log=log)
            try:
                result = subprocess.CompletedProcess(
                    command, _wait_collector_tree(collector, collector_job, requests),
                )
            finally:
                if collector_job is not None:
                    collector_job.close()
                _restore_linux_subreaper(getattr(collector, "_coverage_subreaper_state", None))
        _raise_for_signal_request(requests)
        if result.returncode:
            raise RuntimeError(f"coverage command failed with exit code {result.returncode}")
        required = ["coverage-summary.md", "coverage.json", "lcov.info", "coverage.txt",
                    "coverage-badge.json", "ci-summary.json", "target/llvm-cov/html/index.html",
                    "target/llvm-cov/cobertura.xml"]
        if os.environ.get("GITHUB_RUN_ID"):
            run = {"kind": "github-actions", "id": os.environ["GITHUB_RUN_ID"],
                   "attempt": os.environ.get("GITHUB_RUN_ATTEMPT", "1")}
        else:
            run = {"kind": "local"}
        host = next((line.removeprefix("host: ") for line in (rustc or "").splitlines()
                     if line.startswith("host: ")), platform.machine())
        with (root / "coverage-summary.md").open("a", encoding="utf-8") as report:
            report.write("\n- Provenance: `coverage-metadata.json` (same-run metadata).\n")
        hashes = artifact_hashes(root, required, log_path)
        metadata = {
            "schema": 1,
            "generated_at_utc": dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z"),
            "project_root": str(root),
            "git": git,
            "source_verification": {
                "mode": "start-end",
                "scope": "project-git-files-config-and-resolved-path-dependencies",
                "fingerprint_sha256": initial_source["fingerprint_sha256"],
            },
            "host": {"platform": platform.platform(), "triple": host, "target": os.environ.get("CARGO_BUILD_TARGET", host)},
            "tools": {"build_toolchain": build_toolchain,
                      "rustc_verbose_version": rustc or "unavailable",
                      "cargo_version": cargo or "unavailable",
                      "cargo_llvm_cov_version": llvm or "unavailable"},
            "coverage": {key: value for key, value in effective.items() if not key.startswith("_")},
            "path_dependency_sources": initial_source["path_dependencies"],
            "config_sha256": config_digests,
            "entrypoint": {"argv": command, "path": ".infra/bin/coverage.sh"},
            "run": {**run, **run_url(env)},
            "artifacts": sorted(hashes),
            "artifact_sha256": hashes,
            "log": log_path.relative_to(root).as_posix(),
        }
        final_root_source = capture_source_state(root)
        final_source = add_path_inputs(
            final_root_source,
            capture_path_dependency_inputs(
                root, effective["_collection_facts"], source_states={root_key: final_root_source},
            ) if not test_mode else [],
        )
        changes = _source_difference(initial_source, final_source)
        if initial_source["config_sha256"] != final_source["config_sha256"] and not changes:
            changes.append("configuration")
        if changes:
            raise RuntimeError("coverage source changed during collection: " + ", ".join(changes))
        if final_source["fingerprint_sha256"] != metadata["source_verification"]["fingerprint_sha256"]:
            raise RuntimeError("coverage source changed during collection")
        metadata_path = root / "coverage-metadata.json"
        metadata_path.write_text(json.dumps(metadata, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        written_metadata = json.loads(metadata_path.read_text(encoding="utf-8"))
        validate_artifacts(root, required, written_metadata, git["head"], env)
        _raise_for_signal_request(requests)
    except (OSError, RuntimeError, KeyboardInterrupt) as caught:
        error = caught
        cleanup_errors: list[str] = []
        if collection_started:
            for relative in OUTPUTS:
                path = root / relative
                try:
                    if path.is_dir():
                        shutil.rmtree(path)
                    elif path.exists():
                        path.unlink()
                except OSError as cleanup_error:
                    cleanup_errors.append(f"remove {path}: {cleanup_error}")
                except KeyboardInterrupt:
                    cleanup_errors.append(f"cleanup interrupted for {path}")

        restore_errors: list[str] = []
        restore_paths = existing if not collection_started else [
            relative for relative in existing if relative != "coverage-metadata.json"
        ]
        rollback_interrupted = False
        for relative in restore_paths:
            source = backup / relative
            destination = root / relative
            try:
                destination.parent.mkdir(parents=True, exist_ok=True)
                os.replace(source, destination)
            except KeyboardInterrupt:
                rollback_interrupted = True
                # A signal can arrive immediately after a successful rename.
                if source.exists() and not destination.exists():
                    restore_errors.append(f"restore interrupted for {source} to {destination}")
            except OSError as restore_error:
                restore_errors.append(f"restore {source} to {destination}: {restore_error}")

        phase = "backup preparation" if not backup_complete else "report generation"
        details = [f"coverage provenance: {phase} failed: {error}"]
        details.extend(cleanup_errors)
        details.extend(restore_errors)
        if rollback_interrupted:
            details.append("rollback was interrupted; inspect retained recovery files")
        preserve_old_metadata = collection_started and "coverage-metadata.json" in existing
        if preserve_old_metadata:
            details.append(f"previous metadata retained in {backup / 'coverage-metadata.json'}")
        if restore_errors or rollback_interrupted or preserve_old_metadata:
            details.append(f"recovery files retained in {backup}")
        else:
            try:
                shutil.rmtree(backup)
            except OSError as cleanup_error:
                details.append(f"remove backup directory {backup}: {cleanup_error}")
                details.append(f"recovery files retained in {backup}")
        if collection_started and log_path.is_file():
            details.append(f"failure log: {log_path.relative_to(root).as_posix()}")
        print("; ".join(details), file=sys.stderr)
        if isinstance(error, KeyboardInterrupt) or requests.count:
            return 130
        return result.returncode if result is not None and result.returncode else 1

    try:
        shutil.rmtree(backup)
    except OSError as error:
        print(f"coverage provenance: new reports are ready but backup cleanup failed: {error}; "
              f"recovery files retained in {backup}", file=sys.stderr)
        return 1
    if requests.count:
        print("coverage provenance: interrupted after report commit", file=sys.stderr)
        return 130
    if summary_path:
        try:
            _append_step_summary(Path(summary_path), root / "coverage-summary.md", requests)
        except (OSError, UnicodeError) as error:
            print(f"coverage provenance: verified artifacts committed, but GitHub step summary "
                  f"could not be appended: {error}", file=sys.stderr)
    print(f"coverage artifacts and provenance written under {root}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
