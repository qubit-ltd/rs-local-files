# Qubit Local Files

[![Rust CI](https://github.com/qubit-ltd/rs-local-files/actions/workflows/ci.yml/badge.svg)](https://github.com/qubit-ltd/rs-local-files/actions/workflows/ci.yml)
[![Coverage](https://img.shields.io/endpoint?url=https://qubit-ltd.github.io/rs-local-files/coverage-badge.json)](https://qubit-ltd.github.io/rs-local-files/coverage/)
[![Crates.io](https://img.shields.io/crates/v/qubit-local-files.svg?color=blue)](https://crates.io/crates/qubit-local-files)
[![Rust](https://img.shields.io/badge/rust-1.100.1+-blue.svg?logo=rust)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)
[![中文文档](https://img.shields.io/badge/文档-中文版-blue.svg)](README.zh_CN.md)

`qubit-local-files` is a policy-aware native filesystem API for applications
that need more than ad-hoc `std::fs` calls: structured error context, explicit
publication outcomes, lazy traversal, temporary-resource ownership, and an
authority rooted in an opened directory. It works directly with native `Path`
and `OsStr` values and does not depend on `qubit-fs`; provider adaptation lives
in [`qubit-fs-local`](https://crates.io/crates/qubit-fs-local).

## Installation

```toml
[dependencies]
qubit-local-files = "^0.7"
qubit-io = "0.21"
```

Enable the optional `async` feature to use bounded local I/O workers with an
application-owned operation manager:

```toml
qubit-local-files = { version = "^0.7", features = ["async"] }
qubit-operation = "^0.5"
```

Readers use `qubit_io::ByteInput`; writers and temporary files use
`qubit_io::ByteOutput`. These marker traits are implemented automatically for
`Input<Item = u8>` and `Output<Item = u8>`, which continue to provide the
`read_exactly` and `write_fully` methods. To call standard I/O APIs, convert a reader with
`into_std_read()` or wrap a borrowed writer with
`qubit_io::OutputRef::new(&mut writer).into_std_write()`. Drop a borrowed
wrapper before committing its writer; an owned wrapper can return it through
`into_inner().commit()`. `flush` does not publish or durably synchronize a
writer. Vectored I/O remains available through each file type's inherent
`read_vectored` or `write_vectored` method.

## Quick Start: publish a generated file

Build tools and exporters often need to replace an output only after all bytes
have been written. This example creates a work directory, writes a manifest
through a writer, commits it, and reads the published result.

```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use qubit_io::{Output, Streams};

use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::{LocalWriteMode, LocalWriteOptions};
use qubit_local_files::outcome::LocalWriterState;

let mut filesystem = LocalFileSystem::host()?;
filesystem.set_default_write_options(LocalWriteOptions::new(
    LocalWriteMode::CreateOrReplace,
))?;

let mut work = filesystem.create_temp_directory()?;
let path = work.path().join("manifest.json");
let mut writer = filesystem.open_writer(&path)?;
writer.write_fully(br#"{"version":1}"#)?;
let outcome = writer.commit()?;
assert_eq!(outcome.state(), LocalWriterState::Committed);

let mut bytes = Vec::new();
Streams::copy_input_to_output(&mut filesystem.open_reader(&path)?, &mut bytes)?;
let content = String::from_utf8(bytes)?;
assert_eq!(content, r#"{"version":1}"#);
work.cleanup()?;
Ok(())
}
```

## Runtime-independent async access

The async facade does not depend on Tokio or another runtime. Retrieve the
operation outcome, use and close any returned resource, then await settlement;
waiting for settlement while retaining a returned reader, writer, or walker can
self-wait. Rooted stage exports require explicit capability, and each helper
using a cloned `File` must retain its corresponding read lease until it finishes.
Cleanup failures remain represented in settlement/recovery state. See the
[async workflow in the user guide](doc/user_guide.md#runtime-independent-asynchronous-operations)
for a complete outcome/close/settlement example.

## Conditional write: check A's content before saving B

An editor can read a document as A and later request publication of B after
checking that the current file still has A’s digest. This protocol is not a
strict compare-and-swap: it checks the old content before publication and
verifies the displaced content afterward. A concurrent change can be detected
after B becomes temporarily visible, and rollback or recovery can fail. Enable
the optional `digest` feature and choose an algorithm crate that implements
`digest::Digest` (for example, `sha2` 0.11); the feature uses `digest` 0.11. The writer stages B
and attempts publication against the requested condition. Add the feature and
algorithm dependency to the application manifest:

```toml
qubit-local-files = { version = "^0.7", features = ["digest"] }
sha2 = "0.11"
```

A successful commit returns the digest of installed B; cleanup problems are
reported in `cleanup_errors()` and `retained_files()` without changing the
success result. On failure, use the error's `publication()` state and retained
recovery files to decide what to inspect or recover; recovery files can be
incomplete or unavailable if recovery itself fails. An uncommitted writer is
cancelled on `abort()` or Drop and does not publish B. See
the [conditional-write guide](doc/user_guide.md#conditional-write) for the
complete A-to-B example, successful publication and recovery flows, and
platform limits.

## Why This Project Exists

`std::fs` is the right choice for isolated file operations. Applications that
also need a stable authority boundary, reusable operation policy, bounded
traversal, staged publication, or recovery after partial success otherwise
have to design those contracts themselves. `qubit-local-files` keeps those
decisions in one stateful filesystem object and reports outcomes explicitly.

The local filesystem core remains synchronous. The optional `async` feature
adds a runtime-independent facade that runs blocking filesystem calls on a
bounded worker group; it does not provide kernel-native asynchronous file I/O.
The crate does not provide remote storage, provider registration, or
application authorization.

## What It Provides

| API | Use it when you need |
| --- | --- |
| `LocalFileSystem::host()` | A reusable service over the process-visible host namespace. |
| `LocalFileSystem::rooted(root)` | The same operations beneath one opened directory authority. |
| `LocalFileSnapshot` / `read_consistent_with_options` | Bounded bytes and before/after observations from one opened file; detects observed change but is not an atomic snapshot. |
| `LocalDirectoryHandle` | Operations relative to a retained directory authority, without treating display paths as native authorization. |
| `path::LocalFileSystemScope` | Whether an instance interprets paths as host paths or rooted descendants. |
| `LocalFileWriter` | Explicit commit or abort after staged publication. |
| `LocalDirectoryWalker` | Lazy directory enumeration with fixed creation-time policy. |
| `LocalStagedDirectory` | Populate a staged tree, opt into validation rules, publish without replacing an existing target, or retain for recovery. |
| `directory::LocalTreeEntry` / `options::LocalTreeValidationOptions` | Validate an exact staged-tree entry set with optional link, special-file, hard-link, and traversal-budget rules. |
| `LocalTempFile` / `LocalTempDirectory` | Owned cleanup, `keep`, and persistence operations. |
| `LocalSealedTempFile` | A private cleanup owner that retains a read-only handle; `native_path()` is optional and Host-only. |
| `AsyncLocalFileSystem` / `LocalIoExecutor` | Optional runtime-independent facade and bounded workers for blocking local operations. |
| `path::LocalFileNames` / `path::LocalPaths` | Native filename and lexical-path helpers without lossy UTF-8 conversion. |

Request `LocalPrivacyRequirement::Required` at creation when a cache or
temporary artifact must be private; tightening permissions after public
creation does not meet that requirement. File sync and namespace durability
are separate: for writers and file copies, durability requires synchronizing
file data and relevant namespace updates; for rename, it covers namespace
updates. On Windows, ordinary non-append writers with `Required` durability
return `RequirementNotMet` for Host and Rooted before path resolution or parent
directory creation. A staged write that passes preflight can still fail
during synchronization after installation and report `Published`; inspect its
typed result. This preflight is specific to that writer mode; append and
conditional writers follow their own contracts.
Tree publication reports file synchronization through `file_sync` and its
namespace requirement through `durability`; `Required` does not mean that
arbitrary existing tree contents were synchronized. Tree publication preserves
legal links by default, applies only
explicitly requested validation rules, and reports mutation separately from
publication. With default publication options (`file_sync = NotRequired`, access
preserved, and no validation or owner policy), publication checks identities
and installs the stage without recursively scanning it. Exact validation scans the complete tree
under its selected entry, depth, path-byte, open-directory, and deadline
budgets; it fails rather than truncating at a finite depth. Supplied and
observed paths must be unique, and the sets must match by path and kind
regardless of order. `file_sync = Preferred` or `Required` walks regular files
under the selected limits; `NotRequired` skips that pass.
`sync_tree_with_options` is a separate full-tree synchronization traversal. A
non-empty tree using an owner access policy is also traversed before mutation; without `max_entries`, that check
retains at most 256 child identities and management handles, while an explicit
limit replaces that default. A tree recovery location stores a namespace path and optional
opaque identity, not an authority; reopen through the same parent and verify
identity before acting. This differs from digest conditional-write recovery
files, which remain caller-owned and are not automatically deleted. Windows
Rooted `Content` and Host `Content` with `UseStaging` return `Unsupported` while
opening the writer, before path resolution or staging/parent side effects; Host
`Content` with `PreserveExisting` and valid `Absent` remain supported. Tree
validation observes links as entries without following or expanding aliases.
Special entries are allowed unless explicitly rejected. Only default
publication settings avoid recursive scans; validation, requested file
synchronization, and access changes traverse the entries they need to inspect.

Readers and writers accept regular files only; directories and special files
are rejected instead of being opened as byte streams.

Permission observations describe native entry metadata, not the caller's
effective access after ACLs, mount policy, or other operating-system checks.
On Unix, `unix_mode()` preserves the observed permission and special bits; on
Windows it returns `None`. `metadata()` and listing inspect the final link
entry, while a reader reports metadata from its opened content handle.

`LocalFileSystem` is a stateful instance API. Rooted instances own a virtual
current directory; Host instances read the process current directory only when
an operation needs to bind a relative path. Each instance also owns its
symbolic-link policy and nine operation-default Options values.
Ordinary methods use those defaults. `open_reader_with_options` and
`read_prefix_with_options` use the supplied complete `LocalReadOptions` value.
For `open_observed_reader`, `read_all_with_options`, and `read_text_with_options`,
an optional nested `LocalReadOptions` replaces `defaults.read` when present and
inherits it when absent; snapshot builders keep their own default read options.
Snapshot options start from `LocalReadOptions::new()` and do not inherit
filesystem defaults; copy defaults explicitly when that is the intended policy.
Cloning snapshots all mutable state,
while Rooted clones share only the immutable opened authority. The crate makes
no thread-safety promise for shared mutable configuration; callers may keep one
clone per thread or add their own synchronization. Calling
`set_current_directory` on a Host instance changes the process-global current
directory; calling it on a Rooted instance changes only that instance.

Resource budgets are opt-in. Listing and copy depth, entries, bytes, open
directories, deadlines, duplicate-name memory, retry timeouts, and temporary
name attempts are unbounded or disabled until the caller sets them explicitly.
For temporary-name collisions, `None` means unbounded attempts. `Some(0)` is
invalid; creation returns `InvalidOptions` before side effects. Positive limits
include the first attempt, and only name collisions are retried.

Symbolic-link behavior is configurable per `LocalFileSystem` instance; Rooted
defaults to `FollowWithinScope` and Host defaults to `FollowAcrossScope`. Rooted
supports only `Reject` and `FollowWithinScope`; selecting `FollowAcrossScope`
returns `InvalidOptions`. See the [user guide](doc/user_guide.md) for
operation-specific final-link semantics.

Directory-handle component policies filter names in the input and while binding
the handle. Recursive listing and copy can still discover and copy denied names;
the policy does not isolate a private subtree or protect against concurrent
renames. See the user guide for the precise boundary.

Resolution can also be bounded per operation with `LocalResolutionLimits` and
extended with a pure `LocalResolutionPolicy`; child limits only tighten their
parent authority. Security observations query the retained object and can
require filesystem, access-control, and link-count facts. Staged trees can
apply an exact `LocalOwnerAccessPolicy` before publication. These APIs do not
make the observation atomic or guarantee cross-platform ACL equivalence. See
the [resolution and security guide](doc/user_guide.md#bounded-resolution-and-security-policy)
and its [Chinese version](doc/user_guide.zh_CN.md#有界解析与安全策略).

On Unix targets other than Linux and macOS, filesystem security facts are not
implemented: `Optional` returns no filesystem value and `Required` returns
`RequirementNotMet`; other independently supported facts remain available.

The conditional-publication support matrix remains platform-specific. Linux and
macOS support valid `Absent` and `Content` protocols subject to the selected
options and runtime filesystem behavior. Windows Rooted `Content` and Host
`Content` with `UseStaging` are `Unsupported`; Windows Host `Content` with
`PreserveExisting` and valid `Absent` remain available. Other Unix targets do
not inherit this support claim. See the
[conditional-write guide](doc/user_guide.md#conditional-write) for the full
matrix and recovery boundaries.

Temporary-resource cleanup is ownership-aware, not a synchronization boundary.
Call `cleanup()` when the caller must observe cleanup failures; dropping a
resource is a silent best-effort fallback and never reports or logs failure.
Before deleting, a guard checks that the path still has the identity captured
at creation, so ordinary replacement is rejected. The identity check and path
deletion are separate operating-system operations, however. If an untrusted
actor can mutate the same directory concurrently, it can race those operations,
and a filesystem may eventually reuse an identity. For example, removing a
temporary file and repeatedly installing another file at the same name is
outside the cleanup guarantee. Put temporary entries in a directory not
writable by concurrent actors, or call `keep` and coordinate deletion yourself.
Each temporary resource is created inside an independent per-resource sandbox.
This describes its directory structure, not a cross-platform access-control
guarantee: the Unix helper requests mode `0700`, while Windows
`PlatformDefault` inherits the parent ACL. Callers that require a privacy
guarantee should explicitly request `LocalPrivacyRequirement::Required` and
handle creation failure. The resource path therefore includes one generated
sandbox component; `keep` atomically publishes the entry to a generated sibling path, returns a
`LocalPersistOutcome`, and reports whether sandbox cleanup left a residual.
If default Host creation fails before the temporary owner is returned and
cleanup leaves residue, the `LocalFileError` retains `cleanup_error()` and a
`temp_recovery()` owner for an explicit retry; callers should not delete by
path alone.

Temporary publication failures have two independent axes: `LocalPersistError::state()`
reports this call's destination publication, while `source_state()` snapshots
source eligibility when the error was created. `NotPublished` can retain an
`Indeterminate` source; it does not by itself permit retry or deletion.
`Published + CleanupRequired` permits only residual sandbox cleanup, without
republishing or rolling back the destination. `into_parts()` returns named
`LocalPersistErrorParts<T>`; after mutating the retained resource, query that
resource's live `source_state()`. See the [recovery workflow](doc/user_guide.md#temporary-publication-and-recovery).

Temporary directories accept `LocalTempCleanupLimits` for depth, entries,
pending-path bytes, and elapsed time. Limits stay on the directory and apply to
explicit `cleanup()` and Drop, with a fresh budget per call and no unbounded
Drop fallback. Staged-directory owners likewise retain creation limits unless
the caller replaces them. If cleanup deletes a displaced file but cannot remove
its recovery container, the error identifies the container path and does not
report the deleted file as retained. `descendant` accepts only nonempty relative
paths of normal names: `a/b` succeeds, while `a/../b`, `a/./b`, and empty input fail.

## Choose the right authority

Host paths retain native `.`/`..` and symbolic-link traversal order; Rooted
paths use virtual lexical normalization. Replacement writers default to
`LocalWriteMetadataPolicy::PreserveExisting`; select `UseStaging` explicitly
when publication should use staging metadata. Both policies retain destination
identity checks. List/copy/delete options expose `tighten_resource_limits`
without overwriting operation behavior. Temporary `persist`/`persist_with`
require namespace-absolute targets; use `persist_at(base, target, options)` for
an explicit relative target.

Use `LocalFileSystem::host()` for host paths. Use
`LocalFileSystem::rooted(root)` when one opened directory is the authority
boundary. Both instances expose the same operations; only path interpretation
changes. Host absolute paths never query the process PWD. A Host relative path
captures one process-PWD snapshot when the operation begins; a Rooted relative
path uses the instance's virtual PWD. `.` and an empty path mean the applicable
PWD. Rooted folds `..` lexically and rejects crossing virtual `/`; Host retains
native traversal order. `LocalFileSystem::host()` resolves a relative path against
the process cwd for each operation. `AsyncLocalFileSystem::host()` captures cwd
when the async facade is created; use absolute paths when work must stay anchored
to a chosen location. Converting a Host filesystem with `into_async()` does not
capture cwd, so async requests with relative Host paths are rejected. In a Rooted
instance, `/etc/hosts` is a virtual
absolute path beneath the opened root, not the Host path `/etc/hosts`. Native
prefixes are rejected in Rooted.

Intermediate symbolic links follow the configured policy. Rooted absolute link
targets restart at its virtual `/`, and `FollowWithinScope` prevents any link
from escaping the opened authority. `FollowAcrossScope` is Host-only; Rooted
rejects that configuration. Renaming the diagnostic root path later does not
redirect the opened authority. Public resource and error paths use reusable
namespace-absolute identities; physical paths, when available, are exposed
only as optional diagnostics.
On Windows, Rooted link inspection, link-kind detection, and link creation are
all relative to opened handles. Copying a dangling link, or a link whose target
is outside the Rooted authority, does not inspect or open that target.

Copy chooses file or directory behavior from source metadata. Copy and rename
failures retain the strongest proven publication state, so callers must inspect
the typed failure instead of assuming that an error leaves the destination
unchanged. `CreateNew` and `CreateOrReplace` stage in the destination directory;
`Append` writes an existing regular file directly and cannot satisfy required
atomicity. Aborting an append ends the writer session and flushes/retains bytes
already written; inspect the abort outcome's `Aborted` state and publication
state (`Published` when bytes were written). Abort does not roll those bytes back.

Copy modes distinguish one `Entry` (a regular file or final link), a directory
`Tree`, and explicit `Auto` detection. See the [source-mode contract](doc/user_guide.md#copy-source-modes).
Tree copies reject equal or ancestor-related source and destination directories
before mutation; stage into an unrelated sibling path when replacing a tree.
Directory permission changes also count as copy effects even when leaf entries
are skipped. With `with_create_parent()`, a failure after creating a helper
parent is `PartiallyPublished` even if the requested target is still absent;
the helper directories remain in place and are not included in partial copy
statistics. The library does not remove them automatically because concurrent
work may already use them. See the [copy failure contract](doc/user_guide.md#copy-failure-effects)
for state inspection and recovery guidance.
Host directory-copy preflight may follow an existing final destination link
while checking overlap. For example, with `container/source` and `alias ->
container`, copying `container/source` to `alias` is rejected as
`InvalidPath`/`Unchanged` before mutation. This conservative preflight does not
mean publication follows the link and writes to its referent.

Listing is lazy. A non-recursive walk reports a dangling link from the link
entry itself without resolving its target. Recursive traversal reports
directory-link failures; `Continue` yields a local child-open error and keeps
safe sibling entries available, while exhausted global budgets terminate the
walk.

## Platform Scope

The [source CI workflow](.github/workflows/ci.yml) prepares any declared local
path dependencies, then runs the ordinary locked source suites through
`.infra/project-ci-check.local.sh`. That entry bootstraps the managed
infrastructure hook, which runs lock, build, test, and documentation checks;
the ordinary source selector does not run package validation. Reproduce those
four suites locally with `./.infra/project-ci-check.local.sh` after preparing
any declared path dependencies with
`./.infra/bin/prepare-local-path-dependencies.sh`. This direct entry runs the
four source suites without acquiring the `ci-check.sh` wrapper lock. For
non-GitHub-hosted runs, `./.infra/bin/ci-check.sh` requires `flock` on `PATH`
and exits with an error if another check holds the same working-tree lock. The workflow also runs
managed extra checks from `.infra/bin/ci-source-extra.sh` and platform-specific
steps outside that entry. Package validation remains separate in the
[`release-package.yml` workflow](.github/workflows/release-package.yml),
triggered by `workflow_dispatch`. Historical workflow behavior is revision-scoped.
FreeBSD is temporarily unsupported: its current native checks cover
compilation and selected compatibility contracts, not the complete behavioral suite. See the detailed
[FreeBSD compatibility status](doc/freebsd-compatibility.md). On Linux, CI
cross-compiles Android `armv7-linux-androideabi`; this does not run Android
code. A separate, limited Android-native suite runs only when a native shell
and writable temporary directory are available. This split is configured in
`.infra/platform/platform.toml` and
`.github/workflows/ci.yml`. Windows staging and sealed cleanup have native
Windows Server 2025 NTFS results recorded at
[`251e103bd9c60bf749e60453e688cf9ac4bde6f2`](https://github.com/qubit-ltd/rs-local-files/commit/251e103bd9c60bf749e60453e688cf9ac4bde6f2): three staging tests passed in both default and `--all-features` configurations, and selected sealed-cleanup tests passed 7/7 (default) and 11/11 (`--all-features`). This is historical coverage for that revision and those tests; native coverage at implementation baseline `c5639417080648da263216f698893c3a6c3c7f2d` is not established. Other Windows-specific conditional-open and private-resource cases also remain outside that result. See the [Windows staging and cleanup evidence](doc/review-rlf4-windows-staging-cleanup-evidence.md) and [independent Windows enumeration evidence](doc/review-rlf3-windows-evidence.md) for scope and limits. The Windows jobs passed in the cited run, while the overall workflow failed its coverage threshold. This crate's CI validates this crate only;
adapter compatibility belongs to the adapter repository or a separate
integration job. This crate makes no runtime guarantee for those targets.
`capabilities()` reports whether this build
implements each complete operation protocol; it does not probe a particular
runtime filesystem or claim that the underlying hardware has persisted data.
Conditional-write support is operation- and authority-specific. The table reports
protocol support only for Host and Rooted; Android has no declared protocol support.

| Platform | Host | Rooted |
| --- | --- | --- |
| Linux / macOS | `Absent`, `Content` | `Absent`, `Content` |
| Windows | `Absent`, `Content` with `PreserveExisting` metadata | `Absent`; `Content` unsupported |
| FreeBSD 14.3 | Temporarily unsupported | Temporarily unsupported |

Required atomicity or durability is rejected before namespace changes when the
selected operation protocol is statically unavailable in this build. For
ordinary non-append writers, this preflight happens before path resolution or
parent-directory creation. When the protocol is supported and the target has
been installed, synchronization can still fail after publication; inspect the
typed result. Append and conditional writers follow their own contracts.
Atomic rename, atomic replacement, the ability to attempt atomic temporary
persistence, durable rename, durable file copy, durable writer publication,
and durable temporary-file persistence are reported as independent
capabilities because their platform support differs.
`can_attempt_atomic_temp_persist()` is an implementation capability,
not a promise for arbitrary source and target paths; the operation outcome
reports what actually happened. See the
[user guide's observation requirements and counters](doc/user_guide.md#observation-requirements-and-counters)
for protocol details. The evidence documents retain historical review notes
alongside the current platform limits.
Path-limit observations always include a unit: Unix reports bytes and Windows
reports UTF-16 code units. Windows whole-path limits remain `Unknown` when the
handle-relative namespace has no defensible fixed bound. `space_at()` and
component limits are queried from the selected filesystem handle. Windows Host
path conversion intentionally does not support UNC paths.

## Learn More

- [User guide](doc/user_guide.md)
- [Staged tree validation](doc/user_guide.md#staged-tree-validation)
- [Metadata and path queries](doc/user_guide.md#metadata-and-path-queries)
- [Copy failure effects](doc/user_guide.md#copy-failure-effects)
- [FreeBSD compatibility status](doc/freebsd-compatibility.md)
- [Synchronize and publish a complete staged tree](doc/user_guide.md#sync-a-complete-tree-before-durable-publication)
- [Observation requirements and accumulated counters](doc/user_guide.md#observation-requirements-and-counters)
- [用户手册](doc/user_guide.zh_CN.md)
- [API reference](https://docs.rs/qubit-local-files)
- [Design document](doc/local_file_system_design.md)
- [中文设计文档](doc/local_file_system_design.zh_CN.md)
- [中文 README](README.zh_CN.md)

## Testing

```bash
# Run tests with the default feature set
cargo test

# Run tests with all declared features
cargo test --all-features

# Project CI checks (non-GitHub-hosted runs need flock on PATH; same-tree contention exits)
./.infra/bin/ci-check.sh

# Check code coverage
./.infra/bin/coverage.sh

# Create a local coverage report with revision and run provenance
./scripts/run-coverage-with-provenance.sh
```

Run `.infra` and `scripts` commands from a source checkout; those directories
are not part of the published crate package. Outside GitHub-hosted jobs,
`./.infra/bin/ci-check.sh` requires `flock` on `PATH`; if another check holds
the same worktree lock, it exits with an error.

The wrapper checks project inputs and the resolved local path dependencies reachable
from the selected coverage packages at the start and end of collection, and fails if
their observed state changes. Path dependency records include the resolved package
directory, owning repository and revision, and a source digest; different dependency
contents can therefore produce different records at the same project revision. This
uses Git's tracked and nonignored file inventory, along with the coverage configuration.
Ignored caches and build files are outside the input set. Collector reports, logs,
transaction backups, and the `target/llvm-cov` report tree are excluded by their output
paths; other source paths under a directory named `target` remain inputs. This is not
an immutable build snapshot; transient changes and external registry or Git dependency
contents are outside this check. Stop editing and rerun with fixed inputs after a
failure. The provenance workflow is manually dispatched; regular CI continues to use
`.infra/bin/coverage.sh`. Shared CI coverage artifacts remain attached to their
workflow runs; the wrapper does not replace them.

## License

Copyright (c) 2025 - 2026. Haixing Hu. All rights reserved.

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the
full license text.

## Contributing

Contributions are welcome. Please follow the Rust API guidelines, keep public
API documentation and tests current, and run `./.infra/bin/align-ci.sh` to format code and
`./.infra/bin/ci-check.sh` to satisfy CI requirements before submitting a pull request.
Outside GitHub-hosted jobs, the command requires `flock` on `PATH` and exits
with an error when another check holds the same worktree lock.

## Author

**Haixing Hu** - *Qubit Co. Ltd.*

Repository: [https://github.com/qubit-ltd/rs-local-files](https://github.com/qubit-ltd/rs-local-files)
