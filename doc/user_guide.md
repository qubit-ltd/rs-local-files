# Qubit Local Files User Guide

[中文](user_guide.zh_CN.md) · [README](../README.md) ·
[Design](local_file_system_design.md) ·
[API reference](https://docs.rs/qubit-local-files)

## Purpose and Audience

This guide covers `qubit-local-files` 0.6.0 on Rust 1.100.1 or newer. It is for
applications that operate on the host filesystem or need operations restricted
to one opened directory. It is not a provider registry, a remote filesystem
API, or a replacement for provider-level logical paths. The synchronous API
remains available; the optional `async` feature adds a runtime-independent
facade that runs blocking filesystem calls on bounded local workers.

## Installation and Minimal Configuration

Add the crate to the application manifest:

```toml
# BEGIN guide introductory dependencies
[dependencies]
qubit-local-files = "0.6.0"
qubit-io = "0.21"
tempfile = "3.27"
# END guide introductory dependencies
```

`tempfile` is used only by the guide's exercise fixtures to create temporary directories.

The Qubit dependencies shown here are published crates from crates.io, except
`qubit-atomic`, which currently uses the local path dependency `../rs-atomic`.

Applications using the asynchronous facade enable its feature and provide an
operation manager:

```toml
qubit-local-files = { version = "0.6.0", features = ["async"] }
qubit-operation = "^0.4"
```

```toml
# BEGIN async walker consumer dependencies
[dependencies]
qubit-local-files = { version = "0.6.0", features = ["async"] }
qubit-io = "0.21"
tempfile = "3.27"
qubit-operation = "^0.4"
# END async walker consumer dependencies
```

## Runtime-independent asynchronous operations

`LocalIoExecutor` starts a bounded local worker group; it does not require
Tokio, futures, or another runtime. An operation outcome can contain a live
reader, writer, or walker. Retrieve that outcome first, use and explicitly
close the returned resource, then wait for settlement. Waiting for settlement
while retaining a resource returned by that same operation can wait forever,
because the scope still owns the resource until its last user releases it.

The `stage_bytes` and `stage_stream` handoff helpers use
`filesystem.default_temp_file_options()` for their temporary file. They retain
its parent, `create_parent`, prefix, suffix, and `max_attempts`, while applying
stage privacy to the resulting options. For Host filesystems, submission also
captures the caller thread's Host CWD before dispatching work to background
workers; relative paths are bound to that snapshot.

```rust,no_run
# #[cfg(feature = "async")]
# mod async_example {
# #[cfg(feature = "async")]
# #[derive(Debug)]
# enum OpenOutcome<E> {
#     Succeeded,
#     Failed(E),
#     ChildFailed(qubit_operation::ChildFailureSummary),
#     Panicked(qubit_operation::PanicSummary),
#     Stopped(qubit_operation::StopReport),
#     ExecutionFailed(qubit_operation::ExecutionFailure),
# }
# struct AsyncOpenReport<E, C> {
#     outcome: OpenOutcome<E>,
#     close: Option<C>,
#     traversal: Option<qubit_local_files::LocalResult<()>>,
#     observer: Option<qubit_local_files::LocalResult<()>>,
#     settlement: std::sync::Arc<qubit_operation::SettlementReport>,
#     recoveries: Vec<qubit_operation::RecoveryHandle>,
# }
# async fn example() -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, std::io::Result<()>>, Box<dyn std::error::Error>> {
// BEGIN executable async reader example
use std::path::PathBuf;
use qubit_local_files::{AsyncLocalFileSystem, LocalExecutionConfig, LocalIoExecutor};
use qubit_local_files::options::LocalReadOptions;
use qubit_operation::{ManagerOptions, OperationManager, OperationOptions, OperationOutcome};

let manager = OperationManager::new(ManagerOptions::default())?;
let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())?;
let filesystem = AsyncLocalFileSystem::host(executor).await?;
let opening = filesystem.submit_open_reader(
    &manager,
    OperationOptions::default(),
    PathBuf::from("input.txt"),
    LocalReadOptions::default(),
)?;
let mut opening = opening.into_async();
let (outcome, reader) = match opening.wait_outcome().await? {
    OperationOutcome::Succeeded(reader) => (OpenOutcome::Succeeded, Some(reader)),
    OperationOutcome::Failed(error) => (OpenOutcome::Failed(error), None),
    OperationOutcome::ChildFailed(failure) => (OpenOutcome::ChildFailed(failure), None),
    OperationOutcome::Panicked(panic) => (OpenOutcome::Panicked(panic), None),
    OperationOutcome::Stopped(report) => (OpenOutcome::Stopped(report), None),
    OperationOutcome::ExecutionFailed(failure) => (OpenOutcome::ExecutionFailed(failure), None),
};
let close = if let Some(mut reader) = reader {
    Some(reader.close().await)
} else {
    None
};
let settlement = opening.wait_settlement().await;
let recoveries = settlement.recoveries.to_vec();
Ok(AsyncOpenReport { outcome, close, traversal: None, observer: None, settlement, recoveries })
// END executable async reader example
# }
# }
```

The returned report keeps the typed open outcome, any close result, settlement,
and cloned recovery handles together. A missing input that unexpectedly opens
still closes the acquired reader and follows the same settlement path. Executor
failures stay as `ExecutionFailure` values instead of being reduced to strings.
Submission refusal returns before an operation report exists.

```rust,no_run
# #[cfg(feature = "async")]
# mod async_example {
# #[cfg(feature = "async")]
# #[derive(Debug)]
# enum OpenOutcome<E> {
#     Succeeded,
#     Failed(E),
#     ChildFailed(qubit_operation::ChildFailureSummary),
#     Panicked(qubit_operation::PanicSummary),
#     Stopped(qubit_operation::StopReport),
#     ExecutionFailed(qubit_operation::ExecutionFailure),
# }
# struct AsyncOpenReport<E, C> {
#     outcome: OpenOutcome<E>,
#     close: Option<C>,
#     traversal: Option<qubit_local_files::LocalResult<()>>,
#     observer: Option<qubit_local_files::LocalResult<()>>,
#     settlement: std::sync::Arc<qubit_operation::SettlementReport>,
#     recoveries: Vec<qubit_operation::RecoveryHandle>,
# }
# async fn example() -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, std::io::Result<()>>, Box<dyn std::error::Error>> {
// BEGIN executable async reader failure example
use std::path::PathBuf;
use qubit_local_files::{AsyncLocalFileSystem, LocalExecutionConfig, LocalIoExecutor};
use qubit_local_files::options::LocalReadOptions;
use qubit_operation::{ManagerOptions, OperationManager, OperationOptions, OperationOutcome};

let manager = OperationManager::new(ManagerOptions::default())?;
let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())?;
let filesystem = AsyncLocalFileSystem::host(executor).await?;
let opening = filesystem.submit_open_reader(
    &manager,
    OperationOptions::default(),
    PathBuf::from("missing-input.txt"),
    LocalReadOptions::default(),
)?;
let mut opening = opening.into_async();
let (outcome, reader) = match opening.wait_outcome().await? {
    OperationOutcome::Succeeded(reader) => (OpenOutcome::Succeeded, Some(reader)),
    OperationOutcome::Failed(error) => (OpenOutcome::Failed(error), None),
    OperationOutcome::ChildFailed(failure) => (OpenOutcome::ChildFailed(failure), None),
    OperationOutcome::Panicked(panic) => (OpenOutcome::Panicked(panic), None),
    OperationOutcome::Stopped(report) => (OpenOutcome::Stopped(report), None),
    OperationOutcome::ExecutionFailed(failure) => (OpenOutcome::ExecutionFailed(failure), None),
};
let close = if let Some(mut reader) = reader {
    Some(reader.close().await)
} else {
    None
};
let settlement = opening.wait_settlement().await;
let recoveries = settlement.recoveries.to_vec();
Ok(AsyncOpenReport { outcome, close, traversal: None, observer: None, settlement, recoveries })
// END executable async reader failure example
# }
# }
```

### Choosing a complete-read entry point

Use `submit_read_all` when a finite read should respond cooperatively to a stop
request. It checks for stop between read blocks and observes the same reader
before and after reading to detect changes. These observations do not provide
an atomic snapshot: concurrent changes can still occur between observations or
escape detection. Use `submit_read_all_with_observer` when the ordinary
complete-read behavior is desired; it returns the same kind of independent
`LocalFactObserver` without the per-block stop checks. In either case, read
facts with `LocalFactObserver::snapshot()`; bytes are delivered separately
through the operation outcome. The bounded fact-record slot remains reserved
while any observer clone is alive and returns when the last clone is dropped.
Settlement is published independently, so it can be observed while an observer
is retained. A walker observer or another resource returned by an operation can
still retain worker resources; close or release those resources before waiting
for their settlement.

Set `LocalReadAllOptions::with_max_bytes` on the request when the application
needs a content-size ceiling. This explicit read limit is separate from
`LocalExecutionConfig::max_owned_bytes` and
`LocalOperationOptions::max_owned_bytes`, which cap executor-wide and
per-operation owned memory. Accepted reads also compete for the executor's
shared byte pool. These byte ceilings account for read buffers retained by
accepted operations; they do not limit the total bytes an application keeps
after receiving results. While a completed result remains in an operation's
result slot, its buffer remains charged to that operation's budget. A
successful `wait_outcome()` or `try_take_outcome()` transfers the result and
releases the operation's budget reference, so the executor can reuse that
capacity even while the application still holds the returned bytes. Applications
that retain multiple results should impose a separate bound on their combined
size. If an explicit content limit and a memory ceiling have the same effective
value, the explicit content-limit diagnostic takes precedence; memory-ceiling
failures otherwise report an `OwnedBytes` resource limit.

After submission, consume `wait_outcome()` and branch on `Succeeded(bytes)`,
`Failed(error)`, or `Stopped(report)`. Inspect structured read-limit or memory
limit fields before deciding whether to raise a configured ceiling or reject
the input. If facts are needed, inspect them with `observer.snapshot()`. The
observer may remain alive while waiting for settlement because settlement does
not depend on its fact-record slot. Drop the observer when finished; its slot
returns only after the last observer clone is dropped, so release it before
submitting another operation when the slot must be reused. Other resources
returned by the operation may still need to be closed or released before
settlement can complete. A rejected submission returns the original request in
`LocalSubmitError`.

### Copy handle admission

`submit_copy` reserves `2 + max_open_directories.unwrap_or(1)` handles in one
admission request. The default is three handles, including for an ordinary
file copy. Nested traversal must set a larger explicit
`max_open_directories` value and fit the full reservation in both the
per-operation limit and executor-wide pool. If submission returns
`CapacityExceeded`, check both the operation's
`max_open_handles` limit and the executor's configured `max_open_handles`. A
limit below the formula needs a larger configuration. If both limits are large
enough, other active operations may currently hold the shared slots; wait for
them to finish and retry. The rejected request is returned intact by the error.

### Walking directories asynchronously

`next_batch()` returns owned path batches. Handle a later batch error even when
earlier batches were already returned, or stop early with `close()`. An observer
created before close keeps the worker resource alive, so release it before
waiting for the opening operation to settle.

Each submitted walker reserves its full `max_open_directories` allowance from
the executor's shared ordinary handle pool. When the option is omitted, the
reservation and walker limit are both one; temporary path-resolution handles,
the captured root authority, and the cleanup reservation have separate
lifecycle rules. Concurrent walkers compete for this same pool, and close
returns the reservation. Set an explicit positive limit when nested traversal
must keep multiple directory readers open, and size `max_open_handles` to cover
that full reservation plus other active operations. A zero limit remains an
invalid walker option: when admission resources are available, the submitted
operation outcome reports `InvalidOptions`. Submission first reserves the full
allowance, so insufficient shared capacity returns `CapacityExceeded` before
that outcome is created.

Each submitted walker reserves 512 KiB from the executor's shared owned-byte
pool for path storage. The worker retains one batch of at most
`LOCAL_WALK_BATCH_BYTES` (256 KiB) and at most one deferred path for lookahead,
also bounded to `LOCAL_WALK_BATCH_BYTES`. The public constant is the maximum
for each individual batch; the complete reservation covers both allocations.
A single path larger than that lookahead bound is discarded and reported as a
resource-limit error. Both bounds fit within the reservation, excluding
allocation overhead.
Concurrent walkers each reserve the full 512 KiB, so size the shared pool for
the desired walker concurrency and other active operations.

If cleanup reports a retained walker owner, settlement carries a recovery handle.
Keep it until cleanup succeeds or ownership is handed to an operator. A walker
cleanup slot is reserved when the native walker is admitted, so ordinary queue
saturation cannot consume that slot. If cleanup fails, settlement keeps a
`RecoveryHandle`; after the cause is addressed, `try_retry()` can start a fresh
cleanup attempt. The original `close()` and observer result stays failed:
retry reports cleanup recovery separately. If the executor permanently rejects
cleanup, keep the handle or transfer it to an operator.

```rust,no_run
# #[cfg(feature = "async")]
# mod async_example {
# #[cfg(feature = "async")]
# #[derive(Debug)]
# enum OpenOutcome<E> {
#     Succeeded,
#     Failed(E),
#     ChildFailed(qubit_operation::ChildFailureSummary),
#     Panicked(qubit_operation::PanicSummary),
#     Stopped(qubit_operation::StopReport),
#     ExecutionFailed(qubit_operation::ExecutionFailure),
# }
# struct AsyncOpenReport<E, C> {
#     outcome: OpenOutcome<E>,
#     close: Option<C>,
#     traversal: Option<qubit_local_files::LocalResult<()>>,
#     observer: Option<qubit_local_files::LocalResult<()>>,
#     settlement: std::sync::Arc<qubit_operation::SettlementReport>,
#     recoveries: Vec<qubit_operation::RecoveryHandle>,
# }
# async fn example() -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, qubit_local_files::LocalResult<()>>, Box<dyn std::error::Error>> {
// BEGIN executable async walker recovery example
use std::path::PathBuf;
use qubit_local_files::{AsyncLocalFileSystem, LocalExecutionConfig, LocalIoExecutor};
use qubit_local_files::options::LocalListOptions;
use qubit_operation::{ManagerOptions, OperationManager, OperationOptions, OperationOutcome};

let manager = OperationManager::new(ManagerOptions::default())?;
let executor = LocalIoExecutor::new(manager.clone(), LocalExecutionConfig::default())?;
let filesystem = AsyncLocalFileSystem::host(executor).await?;
let opening = filesystem.submit_open_walker(
    &manager,
    OperationOptions::default(),
    PathBuf::from("."),
    LocalListOptions::default(),
)?;
let mut opening = opening.into_async();
let (outcome, walker) = match opening.wait_outcome().await? {
    OperationOutcome::Succeeded(walker) => (OpenOutcome::Succeeded, Some(walker)),
    OperationOutcome::Failed(error) => (OpenOutcome::Failed(error), None),
    OperationOutcome::ChildFailed(failure) => (OpenOutcome::ChildFailed(failure), None),
    OperationOutcome::Panicked(panic) => (OpenOutcome::Panicked(panic), None),
    OperationOutcome::Stopped(report) => (OpenOutcome::Stopped(report), None),
    OperationOutcome::ExecutionFailed(failure) => (OpenOutcome::ExecutionFailed(failure), None),
};
let (traversal, close, observer_result) = if let Some(mut walker) = walker {
    let observer = walker.close_observer();
    let traversal: qubit_local_files::LocalResult<()> = async {
        while let Some(batch) = walker.next_batch().await? {
            for path in batch {
                println!("{}", path.display());
            }
        }
        Ok(())
    }.await;
    let close = walker.close().await;
    let observer_result = observer.wait_closed().await;
    drop(observer);
    drop(walker);
    (Some(traversal), Some(close), Some(observer_result))
} else {
    (None, None, None)
};
let settlement = opening.wait_settlement().await;
for recovery in settlement.recoveries.iter() {
    match recovery.try_retry() {
        Ok(attempt) => {
            let retry_report = attempt.wait_async().await;
            eprintln!("walker cleanup retry: {:?}", retry_report.recovery.phase);
        }
        Err(error) => eprintln!("walker cleanup remains owned for later retry: {error}"),
    }
}
let recoveries = settlement.recoveries.to_vec();
Ok(AsyncOpenReport { outcome, close, traversal, observer: observer_result, settlement, recoveries })
// END executable async walker recovery example
# }
# }
```

Do not propagate the walk error before attempting close and waiting for
settlement. Record the walk and close diagnostics independently. If settlement
reports retained recoveries, move those handles together with the diagnostics
to the component responsible for retry or operator handoff; dropping them
relinquishes that recovery ownership.

An outcome reports the operation's typed result; settlement reports whether
the executor released its inputs and completed resource cleanup or retained a
recoverable owner. Dropping an operation handle does not cancel accepted work.
Rooted temporary resources are not exportable as read-only OS handles unless
the stage request explicitly grants that capability. Any `File::try_clone`
used by a helper must remain paired with a cloned read lease until that helper
finishes. Close streams and release helper leases before waiting for settlement;
keep recovery handles when cleanup reports a retained resource. For a
synchronous writer, call `commit()` to publish or `abort()` to discard. The
asynchronous `AsyncLocalFileWriter` uses `commit()` to publish staged content
and `close()` to end the handle: closing a staged writer before the first
commit poll aborts its temporary file; after commit starts, close completes
that commit even while accepted writes are still settling. Accepting an append
write means its bytes were copied into the writer-owned queue; publication is
recorded only after the worker confirms the native write. An empty append
commit creates no publication or modification event. `settle()` waits for all
accepted writes to reach the native writer and reports worker errors;
`flush_async()` does not publish staged content or promise durable storage.

### Repeated read-handle exports share one cursor

A sealed stage returns a `LocalReadLease`. You may call
`export_read_handle()` more than once; each `LocalReadExport` carries a cloned
native `File` and a lease. These file clones share the same open-file cursor
(file offset), so reading or seeking through one export changes the position
seen by the others. They are not independent readers. Count every additional
exported or `File::try_clone` descriptor against the application's own handle
budget. Every user that accesses a cloned descriptor must keep its own cloned
lease alive for the entire access period. For a helper clone, keep both
`export.file.try_clone()?` and `export.lease.clone()` until the helper finishes.

Do not wait for cleanup or operation settlement while an export or helper still
holds a lease. Close the native handles and drop all associated leases after
their last use; cleanup can then finish and settlement can report its result.

The first poll of `close()` marks the writer as closing. From then on, new
non-empty writes, flushes, and commits that had not already started fail
immediately, even if the close future is dropped. Polling `close()` again
resumes the same close operation. Creating and dropping a close future without
polling it has no effect; zero-length writes keep their existing behavior.

The first poll of `commit()` establishes a barrier and starts settling accepted
writes; writes and flushes are rejected from then on. The native commit command
is queued only after settlement succeeds. Cancelling the future cancels only
that wait: another `commit()` resumes settling or observes the same queued
request. Retry only when the typed error is retryable and
`commit_error().state()` is `NotPublished`; `Published` confirms publication,
while `Indeterminate` needs reconciliation, and neither permits replaying the
whole input. If waiting for `commit()` times out, calling `close()` still drives that started commit to completion and may publish it; `close()` retains its
typed result for one later `commit()`. That cached failure is non-retryable:
the writer has entered its terminal close path, although the original typed
failure and publication state are preserved. A failure observed before close
can still be retried while the writer remains open. Keep the commit result and
close error separately so a successful `LocalWriteOutcome` is retained when
close fails. If writing fails, still close the writer and report the write and
close errors when both occur. Drop the writer reference before waiting for
open-operation settlement and pass its recovery handles to the caller with
the close result.

To find a structured `LocalFileError` in a close error, inspect each
`io::Error`'s direct payload with `get_ref()` before following
`Error::source()`. An `io::Error` can expose its payload's source directly,
which would skip the payload if you only traversed `source()`. Continue this
check at every nested `io::Error`; the public `LocalFileError` identifies an
`Abort` cleanup failure. Inspect its `operation()` to confirm `Abort`, and keep the original
`io::Error` in your diagnostic result. Repeated `close()` calls retain the same
structured cleanup failure. When writing and closing both fail, close remains primary and the
write diagnostic is additional context.

```rust,no_run
# #[cfg(feature = "async")]
# mod async_example {
# #[cfg(feature = "async")]
struct Diagnostics {
    write: Option<qubit_io::TransferError>,
    commit: Option<Result<qubit_local_files::outcome::LocalWriteOutcome, qubit_local_files::operation::stream::LocalStreamCommitError>>,
    close: Option<std::io::Error>,
}

# #[cfg(feature = "async")]
# async fn example(
#     writer: &mut qubit_local_files::operation::stream::AsyncLocalFileWriter,
#     bytes: &[u8],
# ) -> Result<qubit_local_files::outcome::LocalWriteOutcome, Diagnostics> {
use qubit_io::AsyncOutput;
let write_error = writer.write_fully_async(bytes).await.err();
let mut commit_result = None;
if write_error.is_none() {
    let mut result = writer.commit().await;
    if let Err(error) = &result {
        let state = error.commit_error().state();
        if error.retryable()
            && state == qubit_local_files::outcome::LocalWriteFailureState::NotPublished
        {
            result = writer.commit().await;
        }
    }
    commit_result = Some(result);
}
let close_error = writer.close().await.err();
if write_error.is_some() || commit_result.as_ref().is_some_and(Result::is_err) || close_error.is_some() {
    return Err(Diagnostics {
        write: write_error,
        commit: commit_result,
        close: close_error,
    });
}
# Ok(commit_result.expect("successful write is committed").expect("commit succeeded"))
# }
# }
```

For a writer returned by a public open operation, release the writer before
waiting for the operation's settlement and retain any recovery handles:

For early resource cleanup, the observer may be released before settlement.
When final facts are needed, close and drop the writer in the order shown,
retain the observer until settlement finishes, copy its snapshot, and then
drop the observer or return the snapshot. A `Stopped` outcome may arrive
before final facts.

```rust,no_run
# #[cfg(feature = "async")]
# mod async_example {
# #[cfg(feature = "async")]
# #[derive(Debug)]
# enum OpenOutcome<E> {
#     Succeeded,
#     Failed(E),
#     ChildFailed(qubit_operation::ChildFailureSummary),
#     Panicked(qubit_operation::PanicSummary),
#     Stopped(qubit_operation::StopReport),
#     ExecutionFailed(qubit_operation::ExecutionFailure),
# }
# struct AsyncOpenReport<E, C> {
#     outcome: OpenOutcome<E>,
#     close: Option<C>,
#     traversal: Option<qubit_local_files::LocalResult<()>>,
#     observer: Option<qubit_local_files::LocalResult<()>>,
#     settlement: std::sync::Arc<qubit_operation::SettlementReport>,
#     recoveries: Vec<qubit_operation::RecoveryHandle>,
# }
# async fn example(
#     filesystem: &qubit_local_files::operation::AsyncLocalFileSystem,
#     manager: &qubit_operation::OperationManager,
# ) -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, std::io::Result<()>>, Box<dyn std::error::Error>> {
use std::path::PathBuf;
use qubit_local_files::options::{LocalWriteMode, LocalWriteOptions};
use qubit_operation::{OperationOptions, OperationOutcome};

let (opening, fact_observer) = filesystem.submit_open_writer(
    manager,
    OperationOptions::default(),
    PathBuf::from("output.txt"),
    LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
)?;
let mut opening = opening.into_async();
// BEGIN executable async writer open example
let (outcome, writer) = match opening.wait_outcome().await? {
    OperationOutcome::Succeeded(writer) => (OpenOutcome::Succeeded, Some(writer)),
    OperationOutcome::Failed(error) => (OpenOutcome::Failed(error), None),
    OperationOutcome::ChildFailed(failure) => (OpenOutcome::ChildFailed(failure), None),
    OperationOutcome::Panicked(panic) => (OpenOutcome::Panicked(panic), None),
    OperationOutcome::Stopped(report) => (OpenOutcome::Stopped(report), None),
    OperationOutcome::ExecutionFailed(failure) => (OpenOutcome::ExecutionFailed(failure), None),
};
let close = if let Some(mut writer) = writer {
    let result = writer.close().await;
    drop(writer);
    Some(result)
} else {
    None
};
let settlement = opening.wait_settlement().await;
let _snapshot = fact_observer.snapshot();
drop(fact_observer);
let recoveries = settlement.recoveries.to_vec();
Ok(AsyncOpenReport { outcome, close, traversal: None, observer: None, settlement, recoveries })
// END executable async writer open example
# }
# }
```

Choose the authority before configuring operation policy. Host mode uses the
process-visible namespace. Rooted mode opens one existing directory and treats
it as virtual `/`; the constructor path is only a Host-side diagnostic after
the authority is open.

```rust,no_run
use std::path::Path;

use qubit_local_files::LocalFileSystem;

let host = LocalFileSystem::host()?;
let rooted = LocalFileSystem::rooted(Path::new("workspace"))?;
assert!(host.diagnostic_root().is_none());
assert!(rooted.diagnostic_root().is_some());
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Conceptual Model

```text
Host namespace ── LocalFileSystem::host() ── operation-time process PWD
opened root ───── LocalFileSystem::rooted(root) ── virtual / and instance PWD
```

## Scenario: write and inspect an export

An exporter must create `build/output`, publish `manifest.json` only after a
complete write, and inspect the result. The observable success condition is a
`Committed` writer outcome and the bytes read back from the published file.
The directory creation accepts an existing output directory, so rerunning this
scenario can replace the published manifest.

```rust,no_run
// BEGIN executable export example
use qubit_io::{Output, Streams};
use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::{
    LocalCreateDirectoryOptions, LocalWriteMode, LocalWriteOptions,
};
use qubit_local_files::outcome::LocalWriterState;

let mut filesystem = LocalFileSystem::host()?;
filesystem.set_default_create_directory_options(
    LocalCreateDirectoryOptions::new()
        .with_recursive()
        .with_exists_ok(),
)?;
filesystem.set_default_write_options(LocalWriteOptions::new(
    LocalWriteMode::CreateOrReplace,
))?;

let output = std::path::Path::new("build/output");
filesystem.create_directory(output)?;
let path = output.join("manifest.json");
let mut writer = filesystem.open_writer(&path)?;
writer.write_fully(br#"{"complete":true}"#)?;
let result = writer.commit()?;
assert_eq!(result.state(), LocalWriterState::Committed);
let mut bytes = Vec::new();
Streams::copy_input_to_output(&mut filesystem.open_reader(&path)?, &mut bytes)?;
let text = String::from_utf8(bytes)?;
assert_eq!(text, r#"{"complete":true}"#);
# Ok::<(), Box<dyn std::error::Error>>(())
// END executable export example
```

Relative paths used by a multi-call operation are bound when that operation
starts. Copy and rename bind source and target from one current-directory
snapshot. `metadata` observes the final entry without following a final
symbolic link.

## Byte stream protocols and standard I/O

`LocalFileReader` uses `ByteInput` and retains `std::io::Seek`.
`LocalFileWriter`, `LocalTempFile`, and the internal atomic writers use
`ByteOutput`. These marker traits are implemented automatically for
`Input<Item = u8>` and `Output<Item = u8>`, which provide `read_exactly` and
`write_fully`. Standard readers can be adapted with `into_std_read()`.

For a standard producer that must leave the writer available for publication,
use a borrowed adapter and end its scope before committing:

```rust,no_run
use qubit_io::{Output, OutputRef};
use qubit_local_files::LocalFileSystem;

let filesystem = LocalFileSystem::host()?;
let mut writer = filesystem.open_writer(std::path::Path::new("report.txt"))?;
{
    let mut standard = OutputRef::new(&mut writer).into_std_write();
    std::io::Write::write_all(&mut standard, b"report")?;
    std::io::Write::flush(&mut standard)?;
}
writer.commit()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

An owned `StdWrite<LocalFileWriter>` can instead be consumed with
`into_inner().commit()`. Adapter conversion does not flush or commit. `flush`
does not publish the destination and does not provide durable synchronization.
The native vectored paths remain available as inherent `read_vectored` and
`write_vectored` methods.

`LocalFileSystem` is a stateful filesystem object. `host()` selects the
process-visible namespace without reading the current directory.
Host absolute paths never require a PWD lookup. Host relative paths
capture one process-PWD snapshot when each operation begins.
`rooted(root)` opens one directory authority, gives it the virtual root `/`,
and starts with PWD `/`. Both forms accept namespace-absolute paths and paths
relative to the applicable PWD, and expose the same operations. Readers, writers,
walkers, and temporary entries are owned stateful resources. `LocalFileNames`
and `LocalPaths` provide native lexical utilities without converting names to
UTF-8.

Permission observations describe native entry metadata, not the caller's effective access after
ACLs, mount policy, or other operating-system checks. On Unix, `unix_mode()` preserves the observed
permission and special bits; on Windows it returns `None`. `metadata()` and listing inspect the final
link entry, while a reader reports metadata from its opened content handle.

## Operational contracts

`LocalFileSystem` validates static option combinations before resolving or
mutating paths. Copy failures report the strongest proven destination state;
`Unchanged` means this operation did not modify any destination entry, while `Indeterminate`
means the final destination state could not be established. A `read_prefix` error
keeps the outer `Read` operation even when opening the reader failed.
`read_all`, `read_text`, and consistent reads retain the bound namespace path
and the PWD snapshot used for a relative request in structured read errors.

## Configure Once, Override Deliberately

Each Rooted instance owns a virtual PWD. Host instances instead observe the
process-global PWD. Every instance owns its symbolic-link policy and defaults for
read, write, list, copy, create-directory, delete, rename, temporary-file, and
temporary-directory operations. Configure those values once with the
`set_default_*_options` methods and then use ordinary operation methods.

`open_reader_with_options` and `read_prefix_with_options` use their supplied
`LocalReadOptions` as a complete replacement for `defaults.read`. The combined
`open_observed_reader`, `read_all_with_options`, and `read_text_with_options`
operations accept optional nested read options: a present value completely
replaces `defaults.read`, while an absent value inherits it. Snapshot builders
create their own `LocalReadOptions::new()` and do not inherit `defaults.read`.
Other operation-specific `*_with_options` methods use their supplied options
as a complete replacement. These rules do not merge fields between option
values. To change one field while retaining others, clone the relevant default,
change the clone, and pass it explicitly.

For link handling, an explicit outer-operation policy takes precedence over
the selected nested read option's `symlink_policy`, which takes precedence over
the filesystem instance policy. Rooted rejects `FollowAcrossScope` before I/O.
Directory child handles combine denied component names with the parent's set;
a child cannot remove a parent's restriction, including when opened as `.`. The
filter applies to input names and components resolved while binding the handle.
Recursive listing and copy can still discover and copy denied names; this does
not isolate a private subtree or protect against concurrent renames.

For example, if `defaults.read` sets `open_retry_timeout`, omitting nested read
options from `read_all_with_options` inherits that timeout. Passing
`LocalReadAllOptions::new().with_read_options(LocalReadOptions::new())` clears
it because the nested value replaces the whole read-options value; other
`LocalReadAllOptions` fields remain in effect.

```rust,no_run
use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::LocalListOptions;

let mut filesystem = LocalFileSystem::rooted(std::path::Path::new("/srv/app"))?;
filesystem.set_current_directory(std::path::Path::new("/assets"))?;
filesystem.set_default_list_options(
    LocalListOptions::new().with_recursive().with_max_entries(10_000),
)?;

let default_walk = filesystem.list(std::path::Path::new("."))?;
let one_level = filesystem.list_with_options(
    std::path::Path::new("."),
    &LocalListOptions::new(),
)?;
# drop((default_walk, one_level));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`max_entries` counts distinct named children that pass the depth check, whether
their inspection succeeds or returns a named error. An unnamed directory-stream
error does not consume an entry. Reopening a frame does not count an already
processed name again. The configured allowance may be used in full. The next
eligible distinct name returns an `Entry` resource-limit error, taking
precedence over a name-byte limit or a named inspection error. This describes
the returned error, not the order of native operations. Rooted enumeration may
open a child or query its metadata before the walker applies the entry budget
or suppresses a repeated name after reopening. The budget does not strictly
bound native metadata queries or system calls. A zero depth limit yields no
child entries, does not enumerate directory children, and consumes no entry
budget.

The initial Options contain no hidden business resource caps. Traversal and
copy budgets, retry durations, deadlines, and temporary-name attempt limits
apply only when the caller sets them. Cloning snapshots a Rooted virtual PWD
and all configuration; Host clones continue to observe the same process PWD.
Rooted clones share only the immutable opened authority.
The crate does not promise synchronization for shared mutable configuration.
Use one clone per thread or add a caller-owned synchronization wrapper.

## Symbolic-link policy

`LocalFileSystem` stores one symbolic-link policy inherited by all operations.
`LocalFileSystem::rooted(root)` defaults to `FollowWithinScope`; it follows
links only while the resolved path remains below the opened root. Host defaults
to `FollowAcrossScope`, because Host has no narrower root boundary. Rooted
supports only `Reject` and `FollowWithinScope`; configuring
`FollowAcrossScope` returns `InvalidOptions`. The fallible
`set_symlink_policy` method and list/copy options can select a supported policy.

The policy applies to every non-final path component. With
`FollowWithinScope`, a rooted path such as `etc/link/config` is rejected when
`link` resolves outside the opened directory. `FollowAcrossScope` is available
only in Host mode. A Rooted link target beginning with `/` restarts at the
Rooted virtual root, not at the Host root. `.` and `..` in link targets retain
their native lexical meaning, but resolving `..` across the virtual root
returns `InvalidPath`.

Final components retain native operation semantics:

| Operation | Final symbolic link |
| --- | --- |
| `metadata` | Inspects the link entry itself. |
| `target_metadata` | Follows the final link only when policy permits; reports missing targets and other failures as errors. |
| `canonicalize` | Resolves an existing path and follows allowed links; Host returns a native path, Rooted a virtual path. |
| `open_reader` | Follows the content target when the effective policy permits it; `Reject` returns an error. |
| `CreateNew` writer | Treats an existing link as an existing entry. |
| `Append` writer | Follows the link and appends to its target. |
| `CreateOrReplace` writer | Follows the link, replaces its target, and preserves the link. |
| `delete_file` | Removes the link entry itself, including a link to a directory. |
| `delete_directory` | Rejects a final link with `NotDirectory`. |
| `rename` | Moves or replaces the link entry. |
| `copy` source | Copies the link entry itself. |
| `copy` target | Replaces the target link entry. |
| `temp persist` | Publishes by rename and replaces the target link entry. |

Readers and writers accept only regular-file content targets. A permitted link
must resolve to a regular file; directories and special files are rejected.

Listing follows directory links when the effective policy allows it. Returned
paths remain logical paths through the link (for example, `link/child`), and
recursive traversal detects directory-identity cycles. Depth counts logical
entries; crossing a link does not add another level.
When descent is not allowed, listing returns the link entry from its own
metadata without resolving its target; this includes dangling links in a
non-recursive Host listing. Recursive follow attempts can report dangling or
out-of-scope links. With `Continue`, a local child-open error is yielded and
other safe siblings remain available; global budget or deadline exhaustion
still terminates the walk.

### Metadata and path queries

Use `metadata(path)` to inspect the final entry itself; it does not follow the
final symbolic link. Use `target_metadata(path)` when the target's metadata is
needed. It follows a final link only when the filesystem's link policy permits
following; rejection, a missing target, or resolution/native I/O failure is a
structured error. `canonicalize(path)` also resolves an existing operand and
follows links under that policy. It reports missing paths and resolution or
native failures instead of returning an `Option`.

Host `canonicalize()` returns the native canonical path. Rooted returns a
virtual absolute path within the opened root; it does not reveal the host root
or grant permission to use the result through a separate native API. A path
query is an observation, not a retained authorization handle; perform later
operations through the same filesystem authority.

## Snapshots, fixed directories, and private temporary data

An editor can read UTF-8 text with `read_text`, or request a bounded
`LocalFileSnapshot` with `read_consistent_with_options`. The snapshot records
observations from the same opened file handle before and after reading. A
changed identity, size, or available native timestamps produce
`ChangedDuringRead`; this detects observed changes but is not an atomic snapshot
against an adversary that can write concurrently. Use the returned bytes as the
document version you edited, then use conditional publication when the update
must still match its original state.

`LocalFileSystem::host()` interprets paths in the process-visible Host
namespace. `LocalFileSystem::rooted(root)` and
`open_directory_with_options` retain an opened directory authority; paths below
that handle use namespace-relative names. Public `path()` values describe that
namespace and are not native authorization tokens. In particular, a Rooted
path is virtual: convert application wire formats at the application boundary,
and do not pass it to a native API. A sealed temporary file's `native_path()`
is available only for Host resources; it is a convenience path observation,
not a permanent binding if another actor can rename entries.

For a shared cache or generated artifact, request
`LocalPrivacyRequirement::Required` when creating a temporary file or
directory. The guarantee is checked during creation; creating a public object
and tightening permissions later does not satisfy it. A temporary file can be
sealed with `LocalSealOptions`; the returned `LocalSealedTempFile` retains a
read-only handle for observation and cleanup, but exposes neither a byte-stream
reader nor a mutable native handle. Reopen its namespace path through the same
filesystem authority when bytes must be read. File sync and namespace durability
are separate requirements: syncing file data does not by itself make a later
rename durable. `Required` follows the selected operation's protocol: writers
and file copies synchronize data plus relevant namespace updates, while rename
synchronizes namespace updates. Tree publication keeps `file_sync` for tree-file
data separate from `durability` for publication namespace updates; `Required`
does not imply syncing arbitrary existing tree contents.

For a directory backup, create a `LocalStagedDirectory`, populate it through
its fixed directory handle, and opt into validation rules only when needed.
Tree validation can reject links, special entries, or external hard links and
can enforce an explicit resource budget. These checks are independent: the
default behavior preserves legal links rather than following them. Publishing
consumes the stage and uses no-replace semantics. Inspect mutation and
publication separately on errors. A retained tree recovery location contains
only a namespace path and optional opaque identity, not an authority; reopen it
through the same parent and verify identity before acting on it. Explicit
`retain_in_place` transfers responsibility without renaming or publishing.
`apply_access_policy` is a separate `&mut` operation: `Preserve` makes no native
change, while the two current-user policies update only identity-checked files
and directories. If an item fails after earlier entries changed, inspect the
error's `access_state()`; `Mixed` reports partial conversion and the stage
remains with the caller. The library does not claim to roll back a whole tree.

`write_file_new(relative, input, maximum)` limits the bytes written to the new
stage file. After writing exactly `maximum` bytes, it requests at most one more
byte to check for EOF. An empty probe means success; a returned byte is consumed
but discarded and produces `ResourceLimit`. This also applies when `maximum`
is zero: empty input can succeed after the EOF probe, while non-empty input
consumes one byte and fails. If reading or writing fails, the input already
consumed cannot be restored, and a legal prefix may already have been written
to the stage file. The failed operation attempts to clean up its own staged
file; inspect any `cleanup_error`, and keep the stage owner for explicit
recovery or cleanup. This request limit does not bound extra bytes that the
input reader may prefetch internally.

### Select one final access policy for publication

`LocalTreePublishOptions` keeps the ordinary final access policy and an exact
`LocalOwnerAccessPolicy` as separate values. The builder stores each value and
never clears the other one. Use one of these combinations:

| Owner policy | `access` | Result |
| --- | --- | --- |
| None | Any supported value | Apply the selected access behavior |
| Some(policy) | `Preserve` | Apply the exact owner policy, subject to platform and value validation |
| Some(policy) | Any non-`Preserve` value | `InvalidOptions` before mutation; publication does not occur and the stage is returned |

The conflict is checked by `publish_new`, not by either builder. The following
routine demonstrates the failure and an explicit cleanup path. The application
must supply an existing directory as `root`; open its Rooted authority first,
then pass the returned `parent` to this routine:

```rust
use std::path::Path;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalDirectoryHandle;
use qubit_local_files::options::LocalDirectoryOpenOptions;

fn open_backup_parent(root: &Path) -> Result<LocalDirectoryHandle, Box<dyn std::error::Error>> {
    let filesystem = LocalFileSystem::rooted(root)?;
    Ok(filesystem.open_directory_with_options(
        Path::new("/"), &LocalDirectoryOpenOptions::new(),
    )?)
}
```

Call `let parent = open_backup_parent(root)?;` and then
`reject_conflicting_publish(&parent)?;`. The function above only prepares the
handle; it does not run or verify the publication workflow.

```rust
use std::ffi::OsStr;
use qubit_local_files::directory::LocalDirectoryHandle;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::options::{LocalTempDirectoryOptions, LocalTreePublishOptions};
use qubit_local_files::outcome::{LocalTreeMutationState, LocalTreePublication};
use qubit_local_files::policy::{LocalOwnerAccessPolicy, LocalTreeFinalAccess};

fn reject_conflicting_publish(parent: &LocalDirectoryHandle) -> Result<(), Box<dyn std::error::Error>> {
    let stage = parent.create_staged_directory(&LocalTempDirectoryOptions::new())?;
    let options = LocalTreePublishOptions::new()
        .with_owner_access_policy(LocalOwnerAccessPolicy::new())
        .with_access(LocalTreeFinalAccess::CurrentUserOnly);
    let failure = stage.publish_new(parent, OsStr::new("backup-conflict"), &options)
        .expect_err("the two requested access policies are incompatible");
    assert_eq!(failure.cause().kind(), LocalFileErrorKind::InvalidOptions);
    assert_eq!(failure.mutation_state(), LocalTreeMutationState::NotStarted);
    assert_eq!(failure.publication(), LocalTreePublication::NotPublished);
    let (_, stage, retained) = failure.into_parts();
    assert!(retained.is_empty());
    stage.expect("the unpublished stage is returned").cleanup()?;
    Ok(())
}
```

For normal publication, keep `LocalTreeFinalAccess::Preserve` (the default) and
omit the owner policy unless exact ownership or access settings are required.
On conflict, inspect the states before consuming the error, then explicitly
clean the returned stage or transfer responsibility with `retain_in_place()`.

### Read platform access facts from the opened object

When a diagnostic or audit needs native access facts, open the file through the
same `LocalFileSystem` authority and request them from the retained reader:

```rust
use std::path::Path;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::observation::{LocalObservationRequirement, LocalSecurityObservationOptions};
use qubit_local_files::options::LocalObservedReadOptions;

fn inspect_access(root: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let filesystem = LocalFileSystem::rooted(root)?;
    let reader = filesystem.open_observed_reader(
        Path::new("artifact.bin"), &LocalObservedReadOptions::new(),
    )?;
    let facts = reader.security_observation(
        &LocalSecurityObservationOptions::new()
            .with_access(LocalObservationRequirement::Optional),
    )?;
    if let Some(access) = facts.access() {
        if let Some(unix) = access.unix() {
            let _observed_unix = unix;
        }
        if let Some(windows) = access.windows() {
            let _observed_windows = windows;
        }
    }
    Ok(())
}
```

`None` means the requested platform-specific facts are unavailable; check both
accessors rather than assuming the host platform from serialized data. An
`Optional` request still performs the query and can return permission, I/O,
malformed-data, or identity-change errors. The values are descriptive facts,
not a decision that a later operation will be authorized. Native fields are
queried independently, so they do not form an atomic snapshot.

Stage creation captures the new directory's identity and checks it again before
adopting the staged owner. Linux/Unix race tests confirm that replacing the
generated name during creation is rejected rather than adopted. This does not
remove races in later name-based operations when another actor can mutate the
parent directory.

### Staged tree validation

`verify_entries()` compares the observed entries with the configured exact set;
include each link entry, but do not add descendants reachable through an alias.
Both input lists must have unique paths, and matching is order independent by
path and entry kind. Repeated paths supplied in either input list return
`InvalidOptions`. If traversal observes an entry path more than once, the
observed tree violates the request and returns `RequirementNotMet`. A finite depth limit
checks the complete tree and returns an error if any entry exceeds that depth;
it does not silently truncate validation. Expected-path bytes are charged
before indexing, and verification shares the configured entry, depth,
path-byte, open-directory, and deadline budgets. Special entries are accepted
by default and rejected only when that rule is enabled. Observations detect
changes at visited entries but are not an atomic snapshot.

With default validation options, publication checks the stage root without
recursively walking its entries. An explicit expected slice passed to
`verify_entries()` always requests exact comparison, including when options
use defaults. A configured exact set and an async publisher's generated
manifest are also exact sets. Async publication always generates and validates
its manifest, including for an empty file list. When multiple sets are
supplied, their relative paths and entry kinds must match; conflicting
manifests return `InvalidOptions`. If the manifests agree but the observed
tree differs, validation returns `RequirementNotMet`.

Async staged-tree submission reserves at least five native handles for private
stage creation and verification before the operation is admitted. A requested
owner-access policy or final-access change can raise the peak further to cover
the staged entries it retains (and an additional Windows root handle). This
reservation comes from the executor's shared handle pool and must also fit the
operation's `max_open_handles` limit. If submission returns
`CapacityExceeded`, increase the operation limit and executor pool when either
is too small; if both have enough configured capacity, another accepted
operation may currently hold the shared permits, so wait for it to finish and
retry. The rejected submission returns the original request.

`publish_new()` avoids a recursive scan with its defaults: no validation,
`file_sync = NotRequired`, preserved access, and no owner policy. Validation
walks the complete tree. Setting `file_sync` to `Preferred` or `Required`
walks regular files under the selected limits; `NotRequired` skips that pass.
`sync_tree_with_options()` is a separate operation that always traverses the
complete tree to synchronize files, directories, the stage root, and the
creating parent. A non-empty tree access policy also traverses entries before
changing permissions. Exact owner policy fixes at most 256 child identities
and management handles by default; `max_entries` replaces that bound, and a
larger value can retain more handles. Finite depth limits fail on deeper
entries instead of truncating a scan.

Migration note: when enabling exact validation, expected sets should contain
only actual entries (including a link itself), never alias descendants. Keep
ordinary regular-file readers and temporary-resource calls unchanged; no new
tree-validation option is required for those paths.

### Sync a complete tree before durable publication

Finish writing the stage and applying its final permissions before syncing it.
`sync_tree_with_options` synchronizes regular files, then child directories from
deepest to shallowest, the stage root, and the creating parent. Its deadline is
cooperative: it checks between operations but cannot cancel a kernel call that
is already blocked. The walk observes entries as it proceeds; it is not an
atomic snapshot against concurrent changes.
The supplied `LocalListOptions` bounds this complete traversal by entries,
depth, pending path bytes, open directories, and deadline. A depth limit that
would omit any descendant is an error, not a successful partial sync. The
pending-path budget accounts for encoded paths retained for traversal, not
allocator overhead.

After a successful tree sync, avoid changing file contents, names, or
permissions before publication. Any such change requires the affected files or
directories to be synchronized again. The following Unix example creates an
isolated backup, syncs it, and then asks publication to durably rename it:

```rust
// BEGIN executable tree sync example
#[cfg(unix)]
{
use std::ffi::OsStr;
use std::path::Path;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalDirectoryHandle;
use qubit_local_files::options::{
    LocalDirectoryOpenOptions, LocalListOptions, LocalTempDirectoryOptions,
    LocalTreePublishOptions,
};
use qubit_local_files::outcome::LocalTreePublication;
use qubit_local_files::policy::LocalDurabilityRequirement;

fn publish_backup(parent: &LocalDirectoryHandle) -> Result<(), Box<dyn std::error::Error>> {
    let mut stage = parent.create_staged_directory(&LocalTempDirectoryOptions::new())?;
    let mut manifest = &b"backup version 1\n"[..];
    stage.write_file_new(Path::new("manifest.txt"), &mut manifest, 1024)?;

    if let Err(error) = stage.sync_tree_with_options(parent, &LocalListOptions::new()) {
        stage.cleanup()?;
        return Err(error.into());
    }

    let options = LocalTreePublishOptions::new()
        .with_durability(LocalDurabilityRequirement::Required);
    match stage.publish_new(parent, OsStr::new("backup-current"), &options) {
        Ok(outcome) => {
            assert_eq!(outcome.publication(), LocalTreePublication::Published);
            assert!(outcome.durable());
        }
        Err(error) => {
            let publication = error.publication();
            let (cause, stage, retained) = error.into_parts();
            if publication == LocalTreePublication::NotPublished {
                if let Some(stage) = stage {
                    stage.cleanup()?;
                }
                for resource in retained {
                    resource.cleanup()?;
                }
            } else {
                if let Some(stage) = stage {
                    drop(stage.retain_in_place());
                }
                for resource in retained {
                    drop(resource.retain_in_place());
                }
            }
            return Err(cause.into());
        }
    }
    Ok(())
}

let result = (|| -> Result<(), Box<dyn std::error::Error>> {
    let fixture = tempfile::tempdir()?;
    let filesystem = LocalFileSystem::host()?;
    let parent = filesystem.open_directory_with_options(
        fixture.path(), &LocalDirectoryOpenOptions::new(),
    )?;
    publish_backup(&parent)?;
    Ok(())
})();
#[cfg(target_os = "freebsd")]
{
    let error = result.expect_err("FreeBSD does not provide the requested rename guarantee");
    let cause = error.downcast_ref::<qubit_local_files::error::LocalFileError>()
        .expect("publication returns its structured filesystem error");
    assert_eq!(cause.kind(), qubit_local_files::error::LocalFileErrorKind::RequirementNotMet);
}
#[cfg(not(target_os = "freebsd"))]
result.unwrap();
}
// END executable tree sync example
```

The example's `outcome.file_synced()` would describe only synchronization
performed by `publish_new`; it does not record the preceding `sync_tree` call.
The default publish `file_sync` is `NotRequired`, so this example makes no
claim about that outcome field. Required rename durability depends on platform
and filesystem support; for example, Windows rejects this static requirement
before changing stage permissions. Namespace durability reports the operating
system's synchronization protocol, not physical persistence by storage
hardware.

This staged backup example captures the generated name and identity before
publishing. If the destination already exists, the returned stage is explicitly
retained and reopened beneath the same parent; cleanup only proceeds after the
identity check succeeds:

```rust,no_run
use std::ffi::OsStr;
use std::path::Path;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalDirectoryHandle;
use qubit_local_files::options::{
    LocalDirectoryOpenOptions, LocalTempDirectoryOptions, LocalTreePublishOptions,
    LocalTreeValidationOptions,
};

fn create_backup(parent: &LocalDirectoryHandle) -> Result<(), Box<dyn std::error::Error>> {
    let mut stage = parent.create_staged_directory(&LocalTempDirectoryOptions::new())?;
    let mut manifest = &b"backup version 1\n"[..];
    stage.write_file_new(Path::new("manifest.txt"), &mut manifest, 1024)?;
    let name = stage.relative_name().to_os_string();
    let identity = stage.identity().cloned().ok_or("stage identity unavailable")?;

    match stage.publish_new(parent, OsStr::new("backup-current"), &LocalTreePublishOptions::new()) {
        Ok(outcome) => {
            assert_eq!(outcome.publication(), qubit_local_files::outcome::LocalTreePublication::Published);
        }
        Err(error) => {
            let publication = error.publication();
            let (cause, stage, retained) = error.into_parts();
            if publication != qubit_local_files::outcome::LocalTreePublication::NotPublished {
                if let Some(stage) = stage {
                    drop(stage.retain_in_place());
                }
                for resource in retained {
                    drop(resource.retain_in_place());
                }
                return Err(cause.into());
            }
            if let Some(stage) = stage {
                let location = stage.retain_in_place();
                assert_eq!(location.identity(), Some(&identity));
                let reopened = parent.open_staged_directory(
                    Path::new(&name), &identity, &LocalTreeValidationOptions::new(),
                )?;
                reopened.cleanup()?;
            }
            for resource in retained {
                resource.cleanup()?;
            }
            return Err(cause.into());
        }
    }
    Ok(())
}

let filesystem = LocalFileSystem::host()?;
let parent = filesystem.open_directory_with_options(
    Path::new("backup-root"), &LocalDirectoryOpenOptions::new(),
)?;
create_backup(&parent)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

The example's cleanup branch is a policy choice for a one-shot backup job. An
application that needs operator recovery should persist the namespace location
and identity, keep the owner context long enough to call `open_staged_directory`,
and avoid dropping a recovery owner before handoff is complete.

Tree recovery owners attempt identity-checked cleanup on Drop, while digest
conditional-write `LocalRecoveryFile` values are retained for caller-directed
recovery and are not automatically deleted. These are different ownership
contracts. Windows Rooted content-conditional replacement remains unsupported;
the crate does not claim otherwise.

## Conditional write

The capability query is a preflight hint, not a promise that the underlying
filesystem will accept the native operation. Conditional-write support is:

| Platform | Host | Rooted |
| --- | --- | --- |
| Linux / macOS | `Absent`, `Content` | `Absent`, `Content` |
| Windows | `Absent`; `Content` with `PreserveExisting` metadata | `Absent`; `Content` unsupported |
| FreeBSD 14.3 | Temporarily unsupported | Temporarily unsupported |

Across platforms, `Append`, `Content` with `CreateNew`, and symlink-following
policies are rejected as invalid conditional-write configurations. The Content
success and race cases are gated to Linux and macOS, matching the implemented
protocol. Other Unix targets retain the `Unsupported` contract for those
Content operations; `Absent` has a separate contract. On Windows,
Rooted `Content` and Host `Content` with `UseStaging` are unsupported. `Required`
writer durability is rejected with `RequirementNotMet` for both Host and Rooted
before path resolution or staging creation. Linux and macOS can attempt valid
`Required` durability and `UseStaging` configurations, subject to the selected
filesystem and runtime operation. Check `LocalDirectoryHandle::conditional_support`
when the application needs to present a capability hint, and still handle
open/commit errors. FreeBSD is temporarily unsupported; its CI job checks
compilation and selected compatibility contracts, not the complete behavioral
suite. See the [FreeBSD compatibility status](freebsd-compatibility.md) for
failing APIs, test names, and observed causes. Linux CI cross-checks Android's
`armv7-linux-androideabi` target; this is a Linux-hosted compile check. With a
native Android shell and writable `TMPDIR`, the configured limited suite runs
structured-error tests and `error_tests` plus `io_reader_contract_tests`; this
does not establish general Android runtime or protocol support. The FreeBSD job runs compilation and selected compatibility checks within the
documented platform boundary; those checks do not establish general FreeBSD
support. Published Qubit dependencies use crates.io registry sources;
`qubit-atomic` currently uses the local path dependency `../rs-atomic`. On FreeBSD 14.3,
the job installs `python311`, sets `RS_INFRA_PYTHON=/usr/local/bin/python3.11`,
checks that `tomllib` imports, and then invokes shared path-dependency preparation
before `cargo fetch --locked`. The preparation step resolves only path dependencies
declared by the current Cargo manifests. Historical sibling-checkout pin instructions
apply only to the revisions they name.

Use a conditional write when an application reads document A, prepares an edit B,
and must avoid replacing a newer version written by someone else. Add the
optional feature and an algorithm implementation to the application manifest:

```toml
# BEGIN executable application dependencies
[dependencies]
qubit-local-files = { version = "0.6.0", features = ["digest"] }
qubit-io = "0.21"
sha2 = "0.11"
tempfile = "^3.27"
# END executable application dependencies
```

The following complete example creates A, computes its SHA-256 digest, and
conditionally replaces it with B. It also demonstrates the conflict path: after
C replaces A, commit fails and the application reads B from the retained
candidate copy.
The dependency feature is enabled on `qubit-local-files`; the consuming
application does not need to define its own `digest` feature.

```rust
# #[cfg(not(feature = "digest"))] fn main() {}
# #[cfg(all(feature = "digest", target_os = "freebsd"))] fn main() {}
# #[cfg(all(feature = "digest", not(target_os = "freebsd")))] fn main() -> Result<(), Box<dyn std::error::Error>> {
// BEGIN executable conditional write example
use qubit_io::{Output, Streams};
use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::{
    LocalWriteMode, LocalWriteOptions, LocalWritePrecondition,
};
use qubit_local_files::policy::LocalSymlinkPolicy;
use sha2::{Digest, Sha256};

let directory = tempfile::tempdir()?;
// Reject also applies to links in the system temporary-directory path.
let path = directory.path().canonicalize()?.join("document.txt");
std::fs::write(&path, b"A")?;
let mut filesystem = LocalFileSystem::host()?;
filesystem.set_symlink_policy(LocalSymlinkPolicy::Reject)?;
let old_digest = Sha256::digest(std::fs::read(&path)?);
let options = LocalWriteOptions::new(LocalWriteMode::CreateOrReplace);
let mut writer = filesystem.open_conditional_writer::<Sha256>(
    &path, LocalWritePrecondition::Content(old_digest), &options,
)?;
writer.write_fully(b"B")?;
let saved = writer.commit()?;
assert_eq!(saved.digest(), &Sha256::digest(b"B"));
assert!(saved.cleanup_errors().is_empty());
assert!(saved.retained_files().is_empty());

// Start a second edit from A; a competing save changes it to C before commit.
std::fs::write(&path, b"A")?;
let expected_a = Sha256::digest(b"A");
let mut conflicted = filesystem.open_conditional_writer::<Sha256>(
    &path, LocalWritePrecondition::Content(expected_a), &options,
)?;
conflicted.write_fully(b"B")?;
std::fs::write(&path, b"C")?;
let failure = conflicted.commit().expect_err("C no longer matches A");
assert_eq!(failure.reason(), qubit_local_files::error::LocalConditionalFailureReason::PreconditionMismatch);
assert_eq!(std::fs::read(&path)?, b"C");
let candidate = failure.candidate().expect("B recovery copy is retained");
let mut reader = candidate.open_reader()?;
let mut recovered = Vec::new();
Streams::copy_input_to_output(&mut reader, &mut recovered)?;
assert_eq!(recovered, b"B");
// END executable conditional write example
# Ok(())
# }
```

`LocalWritePrecondition::Absent` is for create-only publication and is available
only where the backend can install without overwriting a concurrently created
entry. `Content(digest)` requires `CreateOrReplace`; `Append` is invalid.
`LocalWriteOptions` also controls atomicity and durability. For a writer,
`Required` requires synchronization of file data and relevant namespace updates;
for rename it applies to namespace updates. It fails with `Err` when the selected
backend cannot meet the requirement. On Windows, an ordinary non-append writer
with `Required` durability returns `RequirementNotMet` for both Host and Rooted
before path resolution or parent directory creation. This preflight is specific
to ordinary non-append writers; append and conditional writers retain their
separate contracts. A staged write that passes preflight can still fail during
synchronization after installation and report `Published`; inspect its typed
commit result. `Preferred` may
report weaker durability when synchronization is unavailable; it never downgrades
the requested atomic publication to an ordinary overwrite.

`NotRequired` skips the cleanup namespace sync. `Preferred` and `Required` still
attempt that sync after removing temporary content and the candidate copy; a
cleanup sync failure is reported through `cleanup_errors()` on the successful
outcome and does not undo the published file or change its durability result.
On Windows, `open_conditional_writer` rejects `Required` durability immediately
with `RequirementNotMet`; it does so before resolving or creating backend
resources, so no candidate namespace is created for an unsupported request.

On success, publication and required synchronization completed. Cleanup then
removes temporary content and the independent candidate copy; cleanup errors and
retained paths remain visible on the successful outcome. On error, inspect
`reason()`, `stage()`, and `publication()`; retain the error or transfer its
files with `into_recovery_files()`. Read `candidate().open_reader()` before
dropping the error when B must be recovered. Recovery handles are read-only and
dropping them does not remove their files. Explicit `abort()` and dropping an
uncommitted writer cancel publication and attempt cleanup. A staged cleanup
failure leaves the writer `Open`, so retry `abort()` on that same writer; once
the writer has ended successfully, another `abort()` returns `InvalidState`.
`commit(self)` consumes the original writer. If commit returns recoverable
resources in its error, that error's owner is responsible for recovery or
cleanup.

This protocol is not a strict compare-and-swap. It checks old content before
publication and checks displaced content after publication, but another process
can modify an old inode through an already-open handle; digest ABA can also make
changed content look equal. Staging and recovery names may be visible in the
parent directory. Rollback is attempted at most once. Process abort or machine
crash can interrupt publication or cleanup; the library does not scan for
leftovers on restart. For backend availability, Windows Host supports
`PreserveExisting` metadata only for Content; Windows Rooted Content is
unsupported. Windows Rooted Content and Host Content with `UseStaging` return
`Unsupported` while opening the writer, before path resolution or staging/parent
side effects. Valid Host Content with `PreserveExisting` and `Absent` remain
supported. Rooted uses opened directory handles. Android and FreeBSD Content
are not claimed as supported.
On Windows, opening a conditional writer with `Required` durability returns
`RequirementNotMet` before path resolution or backend resource creation.
Recovery files and conditional commit errors are `Send + Sync`; a conditional
write outcome is also `Send + Sync` when its digest type supports those bounds.
This does not imply that an open writer is thread-safe.

On Windows, conditional candidates and their recovery copies are created with
a protected current-user-only DACL. Consequently, an `Absent` write that
creates a new target can publish stricter permissions than the inherited
permissions of its parent directory. `PreserveExisting` continues to preserve
an existing target's protection. Applications that need to share a newly
created file should grant access through their own explicit post-publication
ACL step; they should not weaken the candidate before publication. Native
Windows runtime evidence is required for this platform-specific behavior.

Conditional writers capture the operation's PWD context when created. Later
commit, abort, and cleanup errors use that snapshot rather than querying a
possibly changed process PWD; physical Host paths remain optional diagnostics
and never replace Rooted namespace paths.

With `with_create_parent()`, opening a conditional writer may create missing
destination parents before the candidate is published. If a later open step
fails, the original error retains `PartiallyApplied` when this call created a
parent. Async conditional commits record that parent fact in their observer and
keep it when publication advances; after cancellation, inspect the final
snapshot only after settlement.

## Publish, Copy, and Recover

`CreateNew` and `CreateOrReplace` use same-directory staging. `Append` changes
an existing regular file directly and rejects required atomicity. Aborting an
append writer ends the session but does not undo bytes already written: the
outcome has `LocalWriterState::Aborted`, and `failure_state()` is
`Some(LocalWriteFailureState::Published)` when bytes were written. An untouched
append abort is also `Aborted`, but has no published bytes. A staged cleanup
failure leaves the writer `Open` and retains its backend, so `abort()` can be
retried on the same writer; writes and commit cannot continue. After cleanup
succeeds, the writer is `Aborted` and another abort returns `InvalidState`. Check
both fields rather than treating `Aborted` as proof that the destination was
unchanged. Lifecycle
(`LocalWriterState`) is separate from publication conclusion
(`LocalWriteFailureState`). `Interrupted` and `WouldBlock`
leave the writer usable for retry. Other stream errors prevent further writes
and commit: staging retains `NotPublished`; append reports `Published` if earlier
writes succeeded, otherwise `NotPublished`. Abort remains available for cleanup.
`commit(self)` consumes the original writer; recovery depends on whether a
commit error returns the resource, and the resource owner handles it.
With `with_create_parent()`, writer opening may create destination parents
before publication. An open failure reports `PartiallyApplied` only when this
open actually created parent directories before failing. Existing parents or a
target conflict can fail with no local effect. Async writer observers retain
the confirmed parent fact and latest publication state, including
`NotPublished` after a pre-publication stop. A `Stopped` outcome may arrive
before these final facts. For early resource cleanup, the observer may be
released. To inspect final facts, close and drop the writer in the order shown,
retain the observer until settlement finishes, copy its snapshot, and then
drop the observer or return the snapshot.
If manager effect registration fails, `effect_record_error` reports the
failure while the observer retains confirmed local facts. Submit with the
`OperationManager` to obtain a `LocalOperation` and its observer. After native writer commit
begins, its worker waits for completion; that operation's `wait_outcome()` may
still be `Stopped`. Successfully call `wait_settlement()` on the same
`LocalOperation` before reading the observer's snapshot and inspecting its
final publication state and `effect_record_error`; either `Stopped` or failed
effect registration can coexist with a published destination.
Commit failures can still report `Indeterminate`, so retain and inspect the
returned resource/error where recovery is required. Vectored writes may succeed
with a short count; advance through the buffers by the returned byte count.
When `create_parent` and required durability are selected, a backend that
supports this protocol and reaches the post-install ancestor-sync phase
synchronizes each newly created directory after publication. A failure in that
phase is reported as `Published` with an incomplete publication error.
For Windows Rooted writers, an identity conflict found at the final check
before installation is `NotPublished`; staging remains available and the
competing destination is preserved. Do not infer the same state after a native
rename has already been attempted; inspect the typed commit failure.
Staging cleanup also retains the identity captured at creation. If the staging
name now refers to a different object, cleanup reports the conflict and leaves
that replacement untouched; identity checking does not make later removal
atomic against concurrent namespace changes.

`LocalFileSystem::copy` selects file or directory behavior from source
metadata. Use `with_entry_source()` or `with_tree_source()` when the source
kind must be explicit; `source_mode()` reports the selected mode. Copy Options
separately control target conflict, type conflict, metadata, symbolic links,
atomicity, durability, and caller-selected resource budgets. Mount and device
boundaries are not part of the copy policy. Unsupported required guarantees
are rejected before destructive changes. Self-copy and hard-link aliases are
rejected. Directory-tree copies also reject equal or ancestor-related source
and destination directories before mutation, because an ancestor target could
remove part of the source. To replace a tree, copy to an unrelated sibling
stage and publish it using the application's existing policy. Overwriting a
symbolic-link target replaces that entry rather than following it.

Portable `Permissions` preservation is supported for regular files, but a
single symbolic-link `Entry` cannot request permission preservation: that
request returns `RequirementNotMet` before destination-parent creation. In a
mixed directory `Tree`, the link is copied without applying referent
permissions; regular files still receive their requested permissions. This
current contract is implemented at revision
[`5649547090afd7571ec586b64941072ba488270c`](https://github.com/qubit-ltd/rs-local-files/commit/5649547090afd7571ec586b64941072ba488270c). It does not promise native preservation of symlink-entry permissions on every platform; older fixture uncertainty is historical evidence, not the current API rule.

Initial same-entry and hard-link-alias preflight rejections return
`InvalidPath` with `Unchanged` state. A runtime identity recheck can find an
alias introduced after preflight, after parent creation or recursive work has
already changed the namespace; use the returned `state()`, `partial_stats()`,
and cleanup details to assess those effects.

Host directory-copy preflight has a conservative final-link exception: it may
follow an existing destination link while checking source/destination overlap.
For example, with `container/source` and `alias -> container`, copying the
source to `alias` is rejected before mutation with `InvalidPath` and
`Unchanged`, because the link referent is an ancestor of the source. This
preflight result does not mean actual publication follows the link; replacing
a symbolic-link target still replaces the link entry. Rooted copy follows its
own authority-bound preflight contract: directory overlap is checked using
identities observed through its opened authority, including differently named
aliases. Host single-link copies read the source link entry before preparing
missing destination parents; this fact does not establish one parent/source
ordering for other copy kinds.

```rust,no_run
use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::LocalCopyOptions;
use qubit_local_files::outcome::LocalCopyFailureState;

let filesystem = LocalFileSystem::host()?;
match filesystem.copy_with_options(
    std::path::Path::new("source"),
    std::path::Path::new("backup"),
    &LocalCopyOptions::new(),
) {
    Ok(outcome) => println!("copied {} files", outcome.stats().files()),
    Err(failure) => match failure.state() {
        LocalCopyFailureState::Unchanged => println!("destination is unchanged"),
        LocalCopyFailureState::PartiallyPublished => println!("destination is partial"),
        LocalCopyFailureState::Published => println!("destination was published"),
        LocalCopyFailureState::Indeterminate => println!("reconcile destination"),
    },
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Copy failure effects

Rename reports `Unchanged`, `Renamed`, or `Indeterminate` through its typed
failure state for the same reason: an error is not necessarily “nothing
happened”.

Tree copy can remove an incompatible destination entry before it copies the
replacement. If a later step fails, inspect `LocalCopyFailure::state()` and
`partial_stats()`; `PartiallyPublished` records that removal even when no file
was counted as copied. An error alone does not imply that the destination is
unchanged.

With `with_create_parent()`, missing destination parents may be created before
publication. Host and Rooted file, link, and tree copies may create them before
later fallible work; the exact order of parent creation, source opening, and
copying depends on the backend and source kind. If a later step
fails, those helper directories remain. The library leaves them in place
because another operation may already be using them. If this copy created a
parent before failing, its state is `PartiallyPublished` even when the target
itself is still absent and copied-entry counts are zero. A complete destination
already published before a later failure remains `Published`; an unresolved
native result remains `Indeterminate`. Parent creation is a namespace
side effect and is not counted by `partial_stats()`; if no parent was created
and no destination entry changed, `Unchanged` can still be correct.

A configured copy deadline starts when the public copy call begins. For a
fixed directory handle, it also bounds source and destination path resolution
and any parent-directory preflight before the copy backend starts. Resolution
uses the tighter of the copy deadline and the handle's binding deadline. A
timeout before namespace changes reports an unchanged failure; later failures
retain the backend's partial-publication state. Deadlines are cooperative and
cannot interrupt a native operation already in progress.

### Copy source modes

In both Host and Rooted, `files()` includes copied links, `directories()` counts
only newly created directories, and `bytes()` counts regular-file bytes.
`overwritten()` includes replaced entries and existing directories merged under
`Overwrite`, including the copy root. A `Skip` directory merge is not an overwrite.

When every requested entry is skipped, the copy succeeds without publishing a
destination entry. It does not run post-publication parent synchronization, so
the outcome reports `atomic = false`, `durable = false`, and
`metadata_preservation = None`. A zero-byte file that is actually copied is
still counted in `files` and follows the normal publication path. When
`Permissions` is requested, traversed directory permissions may still be
applied during a merge; that effect is reported as metadata preservation even
if all leaf conflicts were skipped. Do not infer that a failed or partially
completed copy was skipped from zero file counts;
inspect its typed failure state and partial statistics.

| Mode | Regular file | Final link, including dangling links | Directory | Special file |
| --- | --- | --- | --- | --- |
| `Entry` | Copy content | Copy the link itself | `RequirementNotMet` | `Unsupported` |
| `Tree` | `RequirementNotMet` | `RequirementNotMet` | Copy the tree | `Unsupported` |
| `Auto` | Entry copy | Entry copy | Tree copy | `Unsupported` |

Copy options default to `LocalMetadataPreservePolicy::None`. When
`Permissions` is requested, file copies apply the source permissions to the
staged destination before its file synchronization and publication. A failure
before publication retains an existing destination; if a conflicting
destination was already removed, the typed failure reports that partial
effect. This copies permission metadata only, not source ACLs or all file
metadata.

`with_entry_source()` selects one file or link entry; `with_tree_source()`
requires an actual directory. `with_source_mode(LocalCopySourceMode::Auto)`
explicitly resets either selection. Source-kind rejection happens before
creating target parents or changing the destination. Directory-qualified path
syntax is validated separately and can report `NotDirectory` before dispatch.
A trailing separator remains a directory qualification through ordinary and
fixed-directory observed reads; path binding cannot lose it, and a file-
qualified read fails for a regular file even if the resolved path omits it.
A final source link is never dereferenced by mode selection. Directory
links encountered inside a tree still follow the effective traversal policy;
mode selection does not change intermediate-link or tree-traversal semantics.

For a Rooted file copy with `Replace` and an incompatible final target such as
a directory, the library stages the complete replacement before removing
that target. Source-open, copy, and budget failures leave the original target
and its contents in place. Before deletion, the library rechecks the target's
kind and identity; a replacement installed by another actor is preserved. A
failure after removal can still be `PartiallyPublished`, and this sequence is
not a transaction with full rollback.

Directory-tree copies cannot provide required atomicity or durability; link
copies cannot provide required atomicity. Unsupported `Required` guarantees
fail with `RequirementNotMet` before destination mutation. Link durability
depends on platform support and synchronization of the destination parent and
newly created ancestors. Windows link copies preserve the source link's file/directory kind
even for dangling links. When the configured conflict policy replaces a
destination link, the copy replaces the link entry without deleting its
referent; `Skip` and `Fail` retain their configured conflict behavior.

## Walk and Temporary Resources

`LocalFileSystem::list` returns a lazy `LocalDirectoryWalker`. It opens and
advances directories on demand; its namespace-bound root, Options, symbolic-link
policy, PWD snapshot, and authority are fixed at creation. No depth, entry,
name-memory, deadline, or open-directory budget exists by default. When a
caller sets an open-directory budget, `Reopen` closes and later reopens active
frames as needed, while `Fail` returns `ResourceLimit` at the boundary. A
zero handle budget is invalid and returns `InvalidOptions`. Rooted enumeration
streams each directory instead of first collecting it into a vector. Dropping
the walker releases its resources. Host enumeration keeps the requested
namespace path as the public root even when a followed symbolic link points to
another physical directory; the optional diagnostic path may still identify
that physical access path. A zero `max_depth` produces no child entries, does
not enumerate directory children, and does not consume the entry budget. With
depth, entry, and seen-name-byte budgets all zero, neither backend enumerates
child entries or charges the seen-name budget. `max_entries` counts distinct,
depth-eligible named children, including named inspection errors. An unnamed
directory-stream error does not count, and reopening does not charge a name
again. The allowance may be used in full; the next eligible distinct name
returns an `Entry` resource-limit error, taking precedence over a name-byte
limit or a named inspection error. This describes the returned error, not the
order of native operations. Rooted enumeration may open a child or query its
metadata before the walker applies the entry budget or suppresses a repeated
name after reopening. The budget does not strictly bound native
metadata queries or system calls. Before returning `None` or a terminal error,
the walker
closes active readers, releases their permits and traversal caches, and keeps
the shared Rooted authority. A `Continue` child-open error drops only that
branch so safe siblings remain available. The deadline is checked while
the Host walker skips previously seen names and before its next directory
read. Rooted listing also checks it during path and symbolic-link resolution,
including each expansion step, and reuses the resolved starting directory.
These deadlines are cooperative: they cannot interrupt a blocked native
operation. Without a configured deadline, Rooted resolution has no hidden
symbolic-link expansion limit.
The walkers retain yielded names only when a seen-name-byte budget is configured
or `Reopen` may revisit frames under a finite open-directory budget. Without
that cache, concurrent directory changes follow native reader semantics and do
not provide a snapshot or global exactly-once guarantee; reopened frames still
suppress names already yielded.

Temporary files and directories own cleanup according to current source
eligibility. Each resource has an independent per-resource sandbox directory
structure, which is removed with the resource; that structure alone does not
guarantee access control. The Unix creation helper requests mode `0700`, while
Windows `PlatformDefault` inherits the parent ACL. Callers that require privacy
across platforms should explicitly request `LocalPrivacyRequirement::Required`
and handle creation failure; the guarantee is checked during creation. Dropping
them performs silent best-effort cleanup; call `cleanup()` when the caller must
observe a cleanup failure. `keep` atomically publishes to a generated sibling outside
the sandbox and returns a `LocalPersistOutcome`; its cleanup state reports any
residual sandbox. With no explicit parent, creation uses the filesystem PWD
captured for that operation. `path()`, `keep`, and persistence outcomes all
return namespace-absolute paths for both Host and Rooted, so they can be passed
back to the same filesystem independently of later PWD changes. Persistence
failures retain the resource; publication and source eligibility together
determine which subsequent operations are permitted. Prefixes and suffixes are
checked before entry creation:
native separators, NUL, and portable reserved-name violations do not leave an
entry behind. The complete prefix + generated name + suffix is checked before
parent creation. Portable names reject control characters, Windows-forbidden
punctuation, trailing spaces or dots, and reserved device names such as
`CON.txt`. Name-collision attempts are unbounded when `max_attempts` is `None`.
`Some(0)` is invalid; creation returns `InvalidOptions` before side effects.
Positive limits include the first attempt, and only name collisions are retried;
other native errors return immediately.

`LocalTempFile::creation_parent()` and
`LocalTempDirectory::creation_parent()` return the absolute parent coordinate
captured at creation. Host returns the backend's actual parent (which may have
resolved a caller-supplied alias); Rooted returns a virtual absolute path and
never exposes `diagnostic_root()`. The snapshot remains available after close
or cleanup. An adapter that projects a resource path into a caller-requested
parent can use the path relative to `creation_parent()` while retaining the
requested alias; it must not infer the parent from a sandbox name or fixed
directory depth.

`LocalDirectoryHandle::create_staged_directory` always creates directly below
that handle's fixed authority. `LocalTempDirectoryOptions::prefix()`,
`suffix()`, and `max_attempts()` apply to its generated name and retry budget;
`parent` and `create_parent` do not select or create another parent for this
entry point. A stage's finite depth limit is a completeness ceiling: an entry
at the limit is accepted, an entry deeper than the limit returns
`ResourceLimit`, and an empty tree is valid at depth zero. Display walkers
still use `max_depth` to stop yielding entries.

### Bind a read to its source name

Use path binding when a decision based on a read is valid only while the
opened name still identifies the same object. This Rooted example reads the
bytes, then checks the name before the application acts on them:

```rust
use std::path::Path;
use std::time::Duration;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::observation::LocalSourceVerification;
use qubit_local_files::options::{LocalObservedReadOptions, LocalPathBindingOptions};

let fixture = tempfile::tempdir()?;
std::fs::write(fixture.path().join("settings.toml"), b"mode = 'safe'\n")?;
let filesystem = LocalFileSystem::rooted(fixture.path())?;
let binding = LocalPathBindingOptions::new()
    .with_max_ancestors(32)
    .with_max_path_bytes(4096)
    .with_deadline(Duration::from_secs(1));
let options = LocalObservedReadOptions::new().with_path_binding(binding);
let mut reader = filesystem.open_observed_reader(Path::new("/settings.toml"), &options)?;
let bytes = reader.read_to_end_limited(4096)?;
match reader.verify_path_binding()? {
    LocalSourceVerification::Unchanged => {
        // Apply the decision to `bytes` for this request.
        let _accepted_bytes = bytes;
    }
    LocalSourceVerification::Changed | LocalSourceVerification::Missing => {
        // Discard this decision, reopen the name, and read the replacement.
        return Ok(());
    }
    _ => return Ok(()),
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

`Changed` and `Missing` are ordinary verification results, not errors. The
check resolves the original name under the retained authority and resolution
contract. Binding resolution limits combine with enclosing filesystem or
directory-handle limits by taking the stricter configured bound; they cannot
loosen those limits. The check does not lock the path after it returns, and
object identity does not prove that file contents are unchanged or represent a
particular content version. Compare content or use a snapshot when the
application needs that stronger rule. Calling `verify_path_binding()` without
enabling binding returns `InvalidState`; Windows Host cannot provide this
binding and returns `Unsupported`. The ancestor, path-byte, deadline, and
resolution budgets limit binding work; deadlines are cooperative and cannot
interrupt a blocked native call.

## Temporary publication and recovery

A generated temporary file is published only after writing finishes. `persist`
and `persist_with` consume the guard and accept namespace-absolute targets;
`persist_at` supplies an explicit base for a relative target. `LocalPersistOptions::new()`
rejects an existing destination. Successful publication returns
`LocalPersistOutcome`: inspect its path, atomicity, durability, `cleanup_state()`,
and `cleanup_error()`. A residual sandbox is reported in the successful outcome;
it does not undo publication or authorize another attempt.
Before synchronizing a temporary file, the library verifies that the open
handle still identifies the owned temporary entry. Replacing the handle exposed
by `as_file_mut()` with another file cannot produce a durable success for that
other file. If the content handle was closed, the library reopens through the
creating authority and checks the reopened identity before synchronization.
Ordinary-user Linux evidence verified the private-handle synchronous-I/O paths
for `NotRequired`, `Preferred`, and `Required`. Windows native runtime behavior
remains unverified.

On failure, inspect two independent facts:

| Query | Values and meaning |
| --- | --- |
| `failure.state()` | `NotPublished`, `Published`, or `Indeterminate`: what this call established about target publication. |
| `failure.source_state()` | A snapshot of `Owned`, `CleanupRequired`, `Released`, or `Indeterminate` source eligibility when the failure was created. |
| `failure.resource().source_state()` | The retained resource's current eligibility, including changes made through `resource_mut()`. |

`Owned` permits another lifecycle attempt, subject to a fresh identity check.
It does not promise intact contents: a failed recursive cleanup may already
have deleted some descendants. `CleanupRequired` means the original entry left
the source and only its per-resource sandbox structure remains the guard's
responsibility; that structure alone does not guarantee access control.
Only sandbox cleanup is allowed. `Released` has no cleanup obligation and
`cleanup()` succeeds idempotently. `Indeterminate` forbids persist, keep,
cleanup, and Drop deletion because source authority cannot be proven.

If conditional cleanup removes a displaced file but cannot remove its recovery
container, the cleanup error identifies the container path; the deleted file
is not listed as a retained resource. Unexpected entries in the container are
left in place for separately authorized cleanup.

| Failure situation | Publication | Source | Recovery |
| --- | --- | --- | --- |
| Invalid target or parent preparation failure from an owned guard | `NotPublished` | `Owned` | Correct the target and retry, keep, or clean up. |
| No-replace conflict with source identity intact | `NotPublished` | `Owned` | Select a different target or explicit overwrite policy; cleanup is also allowed. |
| Original source replaced before publication | `NotPublished` | `Indeterminate` | Diagnose only; never remove the replacement. |
| Native install result cannot be established | `Indeterminate` | `Indeterminate` | Reconcile externally without automatic deletion or restoring eligibility. |
| Installation succeeded, then file publication synchronization failed | `Published` | `CleanupRequired` | Keep the published target; clean only the sandbox. |
| Retry on `CleanupRequired`, `Released`, or `Indeterminate` | `NotPublished` | Previous source state | Reject the new publication; retain existing source restrictions and any earlier target fact. |

The source lifecycle is checked before parsing a new target. An invalid target
cannot turn an indeterminate resource back into an owned one. Errors describe
this call; a later rejected call does not erase an earlier published target.
`keep` obeys the same source rules. Temporary directories reject required
durability before publication because the guard cannot prove synchronization
of arbitrary descendants. File persistence can fail after publication during
parent synchronization; it never rolls the target back.

### Recover a failed seal

`seal_with_options` consumes the writable owner. If it fails, inspect the cause
and `access_state()` before transferring ownership with `into_resource()`. The
state tells the application whether another bounded write attempt could still
be considered. This example chooses explicit cleanup in every state. A cleanup
failure returns an application-owned error that contains both the cleanup
`LocalFileError` and the `LocalTempFile`; the cleanup error itself does not
recover an owner that has already been extracted. See the
[`LocalTempRecovery` Rustdoc source](../src/temp/local_temp_recovery.rs) for its
ownership and cleanup contract.

```rust
use qubit_io::Output;
use qubit_local_files::{LocalFileSystem, LocalSealOptions};

// BEGIN executable seal cleanup helper
use qubit_local_files::error::LocalTempSealError;
use qubit_local_files::{LocalFileError, LocalTempFile};

#[derive(Debug)]
struct PendingSealCleanup {
    cause: LocalFileError,
    resource: LocalTempFile,
}

impl std::fmt::Display for PendingSealCleanup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "temporary cleanup remains pending: {}", self.cause)
    }
}

impl std::error::Error for PendingSealCleanup {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

fn cleanup_failed_seal(error: LocalTempSealError) -> Result<(), Box<PendingSealCleanup>> {
    let cause = error.cause().to_string();
    let access_state = error.access_state();
    eprintln!("seal failed: {cause}");
    eprintln!("seal access state: {access_state:?}; this example chooses cleanup");
    let mut resource = error.into_resource();
    match resource.cleanup() {
        Ok(()) => Ok(()),
        Err(cause) => Err(Box::new(PendingSealCleanup { cause, resource })),
    }
}

fn retry_pending_seal_cleanup(
    retained_error: Box<dyn std::error::Error>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut pending = retained_error
        .downcast::<PendingSealCleanup>()
        .map_err(|error| error)?;
    match pending.resource.cleanup() {
        Ok(()) => Ok(()),
        Err(cause) => {
            pending.cause = cause;
            Err(pending as Box<dyn std::error::Error>)
        }
    }
}
// END executable seal cleanup helper

let filesystem = LocalFileSystem::host()?;
let mut temporary = filesystem.create_temp_file()?;
temporary.write_fully(b"generated data")?;
match temporary.seal_with_options(&LocalSealOptions::new()) {
    Ok(mut sealed) => sealed.cleanup()?,
    Err(error) => {
        cleanup_failed_seal(error)
            .map_err(|pending| pending as Box<dyn std::error::Error>)?;
        return Err(std::io::Error::other("seal failed; recovered resource was cleaned").into());
    }
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

The original writer owner is consumed by the seal attempt and cannot be used
afterward. Successful sealing returns a read-only cleanup owner. If cleanup
fails, return or otherwise retain the application error: that error owns the
resource, while `LocalFileError` does not. An application that chooses to retry
can downcast its retained `Box<dyn Error>`, inspect the cause and current
resource state, then call the `retry_pending_seal_cleanup` function shown
alongside the helper in the example.
Pass the retained error as `Box<dyn Error>`; if the retry also fails, this
function updates the cause and returns the same application error with its
resource still owned. Inspect that returned error before deciding whether to
retry again.

Keep the error if retry is not appropriate. Dropping it also drops the owner
and attempts best-effort cleanup; retaining only a path string does not retain
ownership. Do not retry unconditionally or replace the resource at its path.

### Recover an occupied output name

This complete example stages a manifest beneath its own temporary parent,
provokes a deterministic no-replace conflict, and explicitly checks cleanup.
The existing output remains unchanged. Use the retained resource for a retry
only after confirming it is still `Owned`.

```rust
use qubit_io::Output;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::LocalTempDirectoryOptions;
use qubit_local_files::options::LocalTempFileOptions;
use qubit_local_files::outcome::LocalPersistFailureState;
use qubit_local_files::outcome::LocalTempSourceState;

let filesystem = LocalFileSystem::host()?;
let parent_options = LocalTempDirectoryOptions::new()
    .with_parent(&std::env::temp_dir())
    .with_max_attempts(16);
let mut parent = filesystem.create_temp_directory_with_options(&parent_options)?;
let target = parent.path().join("manifest.json");
std::fs::write(&target, b"existing manifest")?;
let options = LocalTempFileOptions::new().with_parent(parent.path());
let mut temporary = filesystem.create_temp_file_with_options(&options)?;
qubit_io::Output::write_fully(&mut temporary, br#"{"complete":true}"#)?;

let failure = temporary.persist(&target).expect_err("no-replace must reject an existing target");
assert_eq!(failure.state(), LocalPersistFailureState::NotPublished);
assert_eq!(failure.source_state(), LocalTempSourceState::Owned);
let mut parts = failure.into_parts();
assert_eq!(parts.state, LocalPersistFailureState::NotPublished);
assert_eq!(parts.source_state, LocalTempSourceState::Owned);
parts.resource.cleanup()?;
assert_eq!(parts.resource.source_state(), LocalTempSourceState::Released);
assert_eq!(parts.source_state, LocalTempSourceState::Owned);
assert_eq!(std::fs::read(&target)?, b"existing manifest");
parent.cleanup()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

`into_parts()` returns `error::LocalPersistErrorParts<T>` with named fields
`error`, `resource`, `requested_target`, `resolved_target`, `stage`, `state`,
and `source_state`. The latter two fields are failure snapshots; cleanup in the
example changes the resource's live state but leaves the snapshot `Owned`.
Dropping the error or parts also drops its owned resource under the same source
and cleanup restrictions. Do not discard a retained error solely because its
publication is `NotPublished`.

## Temporary-directory cleanup limits

Configure `options::LocalTempCleanupLimits` at creation with
`LocalTempDirectoryOptions::with_cleanup_limits`. The value provides getters,
`with_*`, and `without_*` for `max_depth`, `max_entries`,
`max_pending_path_bytes`, and `deadline: Duration`. `new()` and `Default` leave
all four unbounded. It contains no recursive or missing-ok behavior switch.

```rust
use std::path::Path;
use std::time::Duration;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::LocalTempCleanupLimits;
use qubit_local_files::options::LocalTempDirectoryOptions;

let filesystem = LocalFileSystem::host()?;
let limits = LocalTempCleanupLimits::new()
    .with_max_depth(8)
    .with_max_entries(1_024)
    .with_max_pending_path_bytes(1024 * 1024)
    .with_deadline(Duration::from_secs(30));
let options = LocalTempDirectoryOptions::new()
    .with_parent(&std::env::temp_dir())
    .with_cleanup_limits(limits);
let mut directory = filesystem.create_temp_directory_with_options(&options)?;
assert_eq!(directory.cleanup_limits(), limits);
assert!(directory.descendant(Path::new("a/b")).is_ok());
assert!(directory.descendant(Path::new("a/../b")).is_err());
assert!(directory.descendant(Path::new("a/./b")).is_err());
assert!(directory.descendant(Path::new("")).is_err());
directory.cleanup()?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

`cleanup_limits()` reads the retained value. `set_cleanup_limits(limits)` changes
it without I/O and controls all subsequent explicit cleanup and Drop attempts.
Each attempt receives a fresh budget with the same stored limits. After an
explicit failure, Drop may make at most one more attempt; it never switches to
unbounded cleanup. Increase limits explicitly when the remaining work needs a
larger budget. A deadline is a cooperative per-call duration, not a lifetime
allowance or an interrupt for blocked native I/O.

The source root has depth zero and counts as one entry. Discovered descendants
consume entry capacity before queuing. Pending-path bytes count only retained
native-encoded paths in the work queue, excluding allocator overhead, reader
buffers, and the currently enumerated object. Zero values and invalid
combinations follow `LocalDeleteOptions` validation before any deletion.
Sandbox release costs at most one additional native deletion, outside the
source-tree entry and path budgets. It uses the same call deadline: the clock
starts at cleanup entry and is checked again before sandbox removal, without
restarting after tree removal.

Cleanup uses unsorted post-order traversal shared with recursive deletion. It
removes a child link itself without visiting its target and does not promise a
deletion order or constant memory use. A failure after some children were
removed preserves partial-effect information and the exact failed path; source
eligibility remains `Owned` while the source tree remains owned. Retry cleans
the remaining tree, and republishing it would publish only remaining contents.
Once the source is removed, a sandbox failure leaves `CleanupRequired`; only
sandbox removal is retried. Concurrent additions may cause `DirectoryNotEmpty`;
the operation returns an error instead of rescanning forever.

`child` accepts one normal name. `descendant` accepts a nonempty relative path
of normal names and rejects roots, native prefixes/drives, literal `.` or `..`
components, and NUL. In particular `a/../b` and literal `a/./b` are rejected even
when lexical normalization could keep them inside the directory. These helpers
construct paths without I/O; they do not grant Rooted authority or validate
on-disk symlink targets. These stricter rules are separate from ordinary Rooted
path normalization and ordinary Host native traversal.

## Host paths, replacement metadata, and resource limits

### Bind Host paths without lexical folding

Synchronous `LocalFileSystem::host()` binds each relative path to the process
PWD at the start of that operation and retains native dot components and
directory intent. `AsyncLocalFileSystem::host(executor)` captures the process
PWD once during facade construction; later relative requests use that snapshot.
`LocalFileSystem::into_async(executor)` does not read or capture PWD, so async
requests through that facade reject relative Host paths. Use an absolute path
when the caller must choose a fixed location explicitly. Given
`a/link -> ../b/inner`, reading
`a/link/../config` on Unix reads `b/config` through Host, while Rooted folds
the caller's path and reads `a/config`. Host `missing/../config` fails if
`missing` does not exist; it cannot bypass that component. Rooted rejects
lexical traversal beyond virtual `/`. Host follows native root behavior,
including Unix `/..`; Windows drive-relative input such as `C:foo` remains
invalid. Host is not a containment boundary.

Default Host metadata performs one final metadata query without probing every
prefix. Explicit `Reject` still checks traversed links, including `link/..`.
Compare Host and Rooted with `std` on the same fixture using
`cargo bench --bench local_files -- deep_metadata`; timings depend on the
filesystem and path depth.

### Choose replacement metadata explicitly

`LocalWriteOptions::new(LocalWriteMode::CreateOrReplace)` defaults to
`LocalWriteMetadataPolicy::PreserveExisting`. Use `UseStaging` when the
replacement should retain staging metadata. This can change access control;
staging still inherits whatever its native creation environment supplies.

| Platform and scope | PreserveExisting | UseStaging |
| --- | --- | --- |
| Unix Host/Rooted | Existing metadata preservation, including implemented owner/mode/ACL/xattr copying; failure is reported | No old-content read or metadata copy requested |
| Windows Host | Native `ReplaceFileW` metadata merge | Non-merging native replacement |
| Windows Rooted | Portable permissions only; no full ACL/owner preservation promise | Skip portable permission copying |

Both policies keep target type and identity checks. These checks are not an
atomic compare-and-swap with installation. CreateNew has no old metadata to
copy; Append writes directly under either policy. A preservation failure occurs
before publication, while parent-sync failure may occur after publication;
inspect the retained commit error and its state before retrying.

```rust
use qubit_local_files::options::LocalWriteMetadataPolicy;
use qubit_local_files::options::LocalWriteMode;
use qubit_local_files::options::LocalWriteOptions;

let options = LocalWriteOptions::new(LocalWriteMode::CreateOrReplace)
    .with_metadata_policy(LocalWriteMetadataPolicy::UseStaging);
assert_eq!(options.metadata_policy(), LocalWriteMetadataPolicy::UseStaging);
```

### Tighten budgets without changing behavior

List/copy/delete options expose `tighten_resource_limits(self, ceilings: &Self)`.
For each resource limit, `None` means unbounded and two finite values select
the minimum. Zero stays zero; operation validation still rejects invalid zero
handle limits. Deadlines remain durations measured from operation start.
Behavior, including recursion, overwrite and parent creation, stays with the
receiver. For these list/copy/delete operations, `*_with_options` still uses
the supplied complete options value.

```rust
use qubit_local_files::options::LocalCopyOptions;

let requested = LocalCopyOptions::new().with_max_bytes(100);
let ceilings = LocalCopyOptions::new().with_max_bytes(10);
let effective = requested.tighten_resource_limits(&ceilings);
assert_eq!(effective.max_bytes(), Some(10));
```

In `qubit-fs-local`, provider list entry ceilings count native entries before
prefix filtering; request entry limits count returned entries after filtering.
A filter with no matches can still exhaust the provider ceiling. These are
per-operation limits, not aggregate quotas across concurrent requests.

### Publish a temporary resource against an explicit base

Both temporary guard types accept only namespace-absolute targets in
`persist` and `persist_with`. Use `persist_at` for a relative target:

```rust,no_run
use qubit_io::Output;
use std::path::Path;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::LocalPersistOptions;

let filesystem = LocalFileSystem::host()?;
let base = std::fs::canonicalize(std::env::temp_dir())?;
let mut temporary = filesystem.create_temp_file()?;
qubit_io::Output::write_fully(&mut temporary, b"generated report")?;
let published = temporary.persist_at(
    &base, Path::new("report.txt"), LocalPersistOptions::new(),
)?;
# let _ = published;
# Ok::<(), Box<dyn std::error::Error>>(())
```

The base must be an existing namespace-absolute directory without explicit
`.`/`..` components; the target must be nonempty and relative without a root
or native prefix. Target parents follow Host native or Rooted lexical rules.
The base does not establish another sandbox: the captured creating authority
and symlink policy still apply, even after a Rooted diagnostic directory is
renamed. Rooted `/` cannot be the final publication target. Once the source is confirmed
eligible, invalid parameters return `ResolveTarget` before source sync/close or parent creation and retain
the guard. Later failures may retain a closed file; inspect publication state.
Creating PWD is diagnostic context only, and changing process PWD never
changes the explicit target base. `keep()` still generates an absolute sibling
target. Use a collision policy appropriate to the application when publishing
to a fixed name.

## Scenario: inspect a closed temporary file

MIME detection and external tools often reopen a filename instead of borrowing
a writer. Stage bytes, close the native handle, invoke the path consumer, then
explicitly clean up. Closing retains cleanup ownership. This example uses a
file read as the consumer so the documented workflow runs without an external
program; an application can invoke its tool in the callback instead.

The error pair retains both the primary I/O failure and a cleanup failure.
Creation failures occupy the structured-error slot before any inspection runs.
Production applications may wrap these two channels in their own named error.
For default Host or Rooted temporary-file and temporary-directory creation, if owner
construction fails and residual cleanup also fails, retain the returned
`LocalFileError`: `cleanup_error()` describes the cleanup failure and
`temp_recovery()` carries the identity-checked owner for a later retry. Do not
reconstruct deletion authority from the displayed path or error text. Rooted
recovery uses its retained authority, not the diagnostic Host path.

```rust
// BEGIN executable inspection cleanup helper
use std::path::Path;
use qubit_local_files::{LocalFileError, LocalFileSystem, LocalTempFile, LocalTempRecovery};
use qubit_local_files::options::LocalTempFileOptions;

#[derive(Debug)]
struct InspectStagedError {
    primary: Option<std::io::Error>,
    local: Option<LocalFileError>,
    pending: Option<LocalTempFile>,
    creation_recovery: Option<LocalTempRecovery>,
    creation_cleanup_error: Option<LocalFileError>,
}

impl InspectStagedError {
    fn from_setup(error: LocalFileError) -> Self {
        let (cause, creation_recovery) = error.into_temp_recovery_parts();
        Self {
            primary: None,
            local: Some(cause),
            pending: None,
            creation_recovery,
            creation_cleanup_error: None,
        }
    }

    // true means no cleanup remains; it does not mean inspection succeeded.
    fn retry_cleanup(&mut self) -> bool {
        if let Some(resource) = self.pending.as_mut() {
            match resource.cleanup() {
                Ok(()) => { self.pending = None; self.local = None; }
                Err(error) => { self.local = Some(error); return false; }
            }
        }
        if let Some(resource) = self.creation_recovery.as_mut() {
            match resource.cleanup() {
                Ok(()) => {
                    self.creation_recovery = None;
                    self.creation_cleanup_error = None;
                }
                Err(error) => {
                    self.creation_cleanup_error = Some(error);
                    return false;
                }
            }
        }
        true
    }
}

fn inspect_staged<R>(
    payload: &[u8],
    inspect: impl FnOnce(&Path) -> std::io::Result<R>,
) -> Result<R, InspectStagedError> {
    let filesystem = LocalFileSystem::host().map_err(InspectStagedError::from_setup)?;
    let options = LocalTempFileOptions::new()
        .with_parent(&std::env::temp_dir())
        .with_max_attempts(16);
    let mut file = filesystem.create_temp_file_with_options(&options)
        .map_err(InspectStagedError::from_setup)?;
    let staged = qubit_io::Output::write_fully(&mut file, payload)
        .map_err(|error| std::io::Error::new(error.kind(), error));
    file.close();
    let primary = staged.and_then(|()| inspect(file.path()));
    match (primary, file.cleanup()) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(primary), Ok(())) => Err(InspectStagedError { primary: Some(primary), local: None, pending: None, creation_recovery: None, creation_cleanup_error: None }),
        (Ok(_), Err(cleanup)) => Err(InspectStagedError { primary: None, local: Some(cleanup), pending: Some(file), creation_recovery: None, creation_cleanup_error: None }),
        (Err(primary), Err(cleanup)) => Err(InspectStagedError { primary: Some(primary), local: Some(cleanup), pending: Some(file), creation_recovery: None, creation_cleanup_error: None }),
    }
}
// END executable inspection cleanup helper

let bytes = inspect_staged(b"payload", |path| std::fs::read(path))
    .expect("staging, inspection, and cleanup should succeed");
assert_eq!(b"payload", bytes.as_slice());
```

If inspection or cleanup fails, keep the returned `InspectStagedError`. Its `primary` and `local`
fields retain independent errors. A `pending` file owner and a `creation_recovery` owner are
mutually exclusive; either can be cleaned with `retry_cleanup()`. For setup failures, `local`
retains the original creation error, including any historical `cleanup_error()`, while
`creation_cleanup_error` records the most recent recovery retry error. Successful recovery clears
that recent retry error but preserves the creation error. A `true` result means only that this
example has no cleanup left; it does not mean inspection succeeded or that setup succeeded.
Dropping an error still makes the owner's normal best-effort cleanup attempt.

## Rooted Workspaces

Use rooted access when processing untrusted relative names beneath a workspace.

```rust,no_run
use qubit_local_files::LocalFileSystem;

let mut root = LocalFileSystem::rooted(std::path::Path::new("workspace"))?;
root.set_current_directory(std::path::Path::new("/assets"))?;
let walker = root.list(std::path::Path::new("."))?;
for entry in walker {
    println!("{}", entry?.path().display());
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

Rooted behaves like a private namespace rooted at the opened directory:
`/etc/hosts` maps beneath that authority, while `etc/hosts` starts at the
instance PWD. `.` and an empty path mean PWD; `a/./b` normalizes to `a/b`;
`a/../b` normalizes to `b`. Parent components are accepted until one would
cross virtual `/`; therefore `..` at PWD `/` and
`a/./.././../b` at PWD `/` return `InvalidPath`. Native prefixes are
always invalid in Rooted.

Intermediate symbolic links follow the configured policy;
`FollowWithinScope` rejects a link that resolves outside the root. Rooted
does not support `FollowAcrossScope`; that configuration returns
`InvalidOptions`. The construction-time path returned by `diagnostic_root()`
is not the authority for descriptor-relative operations: renaming it after
opening does not redirect those operations. Lexical containment is useful
early classification, but it is not a substitute for handle-relative
authorization.
Windows Rooted symbolic-link reads, type checks, and creation remain relative
to opened handles. Copying the link itself never opens its dangling or external
target.

## Directory deletion limits

`LocalDeleteOptions` accepts `with_max_depth`, `with_max_entries`,
`with_max_pending_path_bytes`, and `with_deadline`. All are unbounded by default;
matching `without_*` methods remove individual limits. Depth, entry, and pending
path-byte budgets apply only to recursive directory deletion. The cooperative
deadline applies to strict and recursive directory deletion. It is checked
between native calls and cannot interrupt blocked I/O. A zero-duration
deadline makes even strict deletion of an empty directory time out before the
directory is removed. `delete_file` removes one file entry and does not use
these directory limits.

For example, the strict-directory request below times out and leaves the empty
directory in place; the file request has no directory traversal budget:

```rust,no_run
use std::path::Path;
use std::time::Duration;
use std::fs;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::LocalDeleteOptions;

let fixture = tempfile::tempdir()?;
fs::create_dir(fixture.path().join("empty"))?;
fs::write(fixture.path().join("one-file"), b"payload")?;
let filesystem = LocalFileSystem::host()?;
let strict = LocalDeleteOptions::new().with_deadline(Duration::ZERO);
let error = filesystem.delete_directory_with_options(&fixture.path().join("empty"), &strict)
    .expect_err("zero deadline expires before strict directory removal");
assert_eq!(std::io::ErrorKind::TimedOut, error.io_error_kind());
assert!(fixture.path().join("empty").is_dir());
let file = filesystem.delete_file_with_options(&fixture.path().join("one-file"), &strict)?;
assert!(file.deleted());
assert!(!fixture.path().join("one-file").exists());
# Ok::<(), Box<dyn std::error::Error>>(())
```

The requested directory counts as one entry at depth zero when recursive
deletion is enabled.
Every discovered child consumes entry capacity before entering the work queue;
its native encoded path length consumes pending-path capacity until popped.
This queue limit excludes allocator overhead and in-flight enumeration objects. Both Host
and Rooted enumerate lazily with at most one directory reader open at a time.
Deadlines are checked between native operations and cannot interrupt blocked I/O.

Budget exhaustion before deletion retains `ResourceLimit` and typed resource
facts. After any entry was removed, the error is `PublicationIncomplete` and
still retains those facts; deadline errors retain `TimedOut` as their I/O kind.
Inspect both the effect classification and the cause before retrying.

The compatibility queries make those two dimensions explicit:
`LocalFileError::cause_kind()` reports the best known underlying cause, while
`LocalFileError::effect_state()` returns `Some(LocalFileEffectState::PartiallyApplied)`
for `PublicationIncomplete` and `Some(LocalFileEffectState::Indeterminate)` for
`Indeterminate`. Ordinary errors have no inferred effect and return `None`; that
value does not mean `Unchanged`. The dedicated copy, rename, writer, and persist
failure types remain the authority for their precise recovery states.

Instance default Options are convenience configuration, not mandatory ceilings.
Direct per-operation `*_with_options` values replace the corresponding default;
combined reads follow the nested-option inheritance described in “Configure
Once, Override Deliberately.” For a provider policy that requests cannot loosen,
configure `qubit-fs-local::LocalResourcePolicy` instead.

Deletion has a strict operation/type contract: `delete_file` returns
`IsDirectory` for an entity directory, while `delete_directory` returns
`NotDirectory` for a regular file or final symbolic link. `missing_ok` applies
only when the requested root itself is missing. If recursive deletion removes
entries before failing, the `LocalFileError` retains `PublicationIncomplete`;
inspect `effect_state()` and `cause_kind()` separately before retrying. A basic
error whose `effect_state()` is `None` carries insufficient effect evidence and
must not be treated as `Unchanged`.

For bounded reads, branch on `read_limit_error()` to distinguish a proven
input-limit violation from a memory-allocation failure. The `observed()` value
is a metadata length or lower bound, not necessarily the file's final length.
Allocation failures remain `ResourceLimit` and retain their underlying I/O
source; avoid matching diagnostic text.

```rust,no_run
use std::path::Path;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::options::LocalReadAllOptions;

let filesystem = LocalFileSystem::host()?;
if let Err(error) = filesystem.read_all_with_options(
    Path::new("input.bin"),
    &LocalReadAllOptions::new().with_max_bytes(1 << 20),
) {
    if let Some(limit) = error.read_limit_error() {
        eprintln!("observed {} bytes above limit {}", limit.observed(), limit.limit());
    } else if error.kind() == LocalFileErrorKind::ResourceLimit {
        eprintln!("read allocation failed: {:?}", error.reason());
    }
}
# Ok::<(), Box<dyn std::error::Error>>(())
```


## Bounded resolution and security policy

Use `LocalRootOpenOptions` when opening a Rooted authority needs explicit
resolution bounds or an application-specific name policy. The limits cover
symlink hops, raw symlink-target bytes, actual path components, and resolved
path bytes. `None` adds no caller limit; zero is a real zero limit. On Unix
native path lengths are bytes; on Windows they are UTF-16 code units multiplied
by two. The pending-path and actual-prefix measurements are checked separately.
Child directory options inherit their parent's contract and can only tighten
limits. Supplying `None` at a child does not remove a finite parent bound.
`LocalResolutionLimits` is `Copy` and its builders are `const`; the new root
open options themselves are owned configuration values. Defaults add no new
limits.

`LocalObservedReadOptions::with_resolution_limits` applies finite limits to
Rooted observed reads. Host observed reads return `Unsupported` when the
effective limits are finite, including limits supplied through path binding;
an unbounded Host request keeps its existing behavior. Use Rooted when the
observed read must enforce finite resolution limits. The budget applies to the
path the selected operation actually resolves: a component removed by ordinary
Rooted lexical normalization is not visited or charged.

`LocalResolutionPolicy` is a pure validation hook for each normal component
and raw symlink target. It receives whether resolution is opening a root or
descending from an established authority, and whether a component came from
the caller or a link target. The hook runs before the corresponding metadata
query or open; it must not perform I/O or be relied on for a fixed call count.
The existing component deny-name policy remains a separate restriction and is
combined with the resolution policy. The hook applies when a resolver accesses
a component; recursive discovery does not turn it into a whole-tree reject
list. In particular, discovering a child name during walking or tree copying
does not by itself promise that the policy callback runs for that name. Use
explicit tree validation with expected entries or rejection rules when the
application needs a complete staged-tree check.

Path handling depends on which interface receives the path:

| Input | Resolution behavior |
| --- | --- |
| An ordinary Rooted operation such as `rooted.open_reader(Path::new("missing/../file"))` | Lexically normalizes the caller path first, so it may open `file` without visiting `missing`. |
| The Host-native path passed to `LocalFileSystem::rooted_with_options` | Traverses components in order; `missing/../dir` must access `missing` before applying `..`, and fails if `missing` is absent. Root-open limits measure this native construction path. |
| A symbolic-link target or a path resolved by a fixed directory handle | Follows that resolver's component-by-component contract; do not infer ordinary Rooted caller-path folding. |

Finite Rooted resolution limits count the work at the relevant resolution layer,
including raw link-target components and resolved-prefix work where applicable.
Literal `.` and `..` are counted before their resolver meaning is applied.
Limits are checked before expanding or allocating the corresponding work;
`LocalFileErrorKind::ResourceLimit` identifies the dimension exceeded.

Security observation options distinguish `Optional` from `Required`. Optional
returns no field only when the platform mechanism is explicitly unsupported;
permission, I/O, and malformed ACL errors remain errors. Required fails when a
complete requested fact is unavailable. ACL-entry and ACL-byte limits default
to `None`, while zero rejects any corresponding data. Queries use the retained
file or directory object rather than reopening its diagnostic path. The result
is a sequence of observations, not an atomic ACL/identity snapshot, and does
not guarantee that access remains unchanged afterward.

On Unix targets other than Linux and macOS, filesystem facts are not
implemented: an `Optional` filesystem request returns `None`, while `Required`
returns `RequirementNotMet`. Other requested facts, such as identity and link
count, remain independently observable. This is an explicit unsupported
feature result, not suppression of an I/O error.

An owner policy can set exact Unix directory/file modes or Windows
directory/file access masks using `LocalOwnerAccessPolicy`. For example, the
policy value is built with `with_unix_modes(directory_mode, file_mode)` on Unix
or `with_windows_masks(directory_mask, file_mask)` on Windows; provide only the
settings for the target platform. It has no implicit permission preset. A
non-empty staged tree using this policy requires directory read/list and
traverse access so the library can perform the final rewalk; if those rights
are absent, publication is rejected before mutation. The final access state
reports `OwnerPolicyApplied` only after applying and verifying the exact policy.
When `LocalListOptions::max_entries` is unset, the bounded application
operation fixes at most 256 child identities and management handles before
changing access; a larger tree returns `ResourceLimit` without mutation. An
explicit `max_entries` replaces that default and may raise or lower the bound.
Raising it can retain more identity and management handles at once. When file
synchronization is requested, regular files are synchronized again through
their retained handles after the access policy is applied and verified.
`file_synced()` is true only when all requested file syncs succeed.
`NotRequired` adds no post-policy file sync; `Preferred` may
publish with `file_synced() == false`, while `Required` prevents publication
and retains the stage if a final sync cannot complete. The access state
reflects policy changes already applied.
When these limits include a deadline, it bounds the complete-tree traversal
and the operation's explicit checkpoints; it is not a hard maximum for the
whole permission transition. The native permission loop may finish its current
work before the next checkpoint reports expiration, and any reported access
state reflects changes already made.
This does not mean that operating-system ACL inheritance or all effective
access behavior is identical across platforms.

Tree mutation state records attempts to change tree content, access metadata,
or namespace. It does not imply that publication completed: a permission
change followed by a no-replace conflict can be `Started` with publication
`NotPublished`. Synchronization alone is not a namespace mutation.

On macOS, exact Unix owner-access verification is not implemented, so an owner
policy that requires it returns `Unsupported`. Mode bits alone are not a claim
that extended ACLs exclude other identities; the library does not claim
`CurrentUserOnly` access against an unverified Darwin ACL.

The repository's native Windows Server 2025 NTFS evidence at revision
[`5291d57ab1889b80559283610d0bb5f9f671d279`](https://github.com/qubit-ltd/rs-local-files/commit/5291d57ab1889b80559283610d0bb5f9f671d279)
ran the named DACL, read-only-attribute, owner-policy, partial-mutation recovery,
and explicit-cleanup tests under both default and `--all-features` builds. It
verified the DACL transition and confirmed that restoring the current-user ACL does not clear
`FILE_ATTRIBUTE_READONLY`; a file retaining that attribute may remain
unwritable. This is historical evidence for the named tests at that revision;
it does not establish behavior at the current revision or cover every Windows
scenario. See the [RLF5 Windows access evidence](review-rlf5-windows-access-evidence.md)
for the exact test list and workflow results.

### Recover a read-only staged tree

A `ReadOnlyCurrentUser` publication attempt can change stage access before a
no-replace name conflict is reported. Only when the publication state is
`NotPublished` should this recovery branch restore access through the retained
stage handle and then clean up. Keep the stage together with any restoration or
cleanup error. Do not chmod or remove a diagnostic path. On Windows, DACL
restoration does not clear an existing `FILE_ATTRIBUTE_READONLY` attribute.

The complete Linux example below keeps an existing destination unchanged and
cleans the retained stage through its authority.

```rust,no_run
// BEGIN executable readonly stage recovery example
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use qubit_local_files::LocalFileSystem;
use qubit_local_files::directory::LocalStagedDirectory;
use qubit_local_files::directory::LocalTreeAccessError;
use qubit_local_files::directory::LocalTreeCleanupError;
use qubit_local_files::options::LocalDirectoryOpenOptions;
use qubit_local_files::options::LocalTempDirectoryOptions;
use qubit_local_files::options::LocalTreePublishOptions;
use qubit_local_files::outcome::LocalTreePublication;
use qubit_local_files::policy::LocalTreeFinalAccess;

#[derive(Debug)]
enum PendingReadOnlyCleanup {
    Restore {
        cause: LocalTreeAccessError,
        stage: LocalStagedDirectory,
    },
    Cleanup(LocalTreeCleanupError),
}

impl std::fmt::Display for PendingReadOnlyCleanup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("read-only staged-tree recovery failed")
    }
}

impl std::error::Error for PendingReadOnlyCleanup {}

fn restore_readonly_stage(
    mut stage: LocalStagedDirectory,
) -> Result<(), PendingReadOnlyCleanup> {
    if let Err(cause) = stage.apply_access_policy(LocalTreeFinalAccess::CurrentUserOnly) {
        return Err(PendingReadOnlyCleanup::Restore { cause, stage });
    }
    stage.cleanup().map_err(PendingReadOnlyCleanup::Cleanup)
}

if cfg!(target_os = "linux") {
    let fixture = tempfile::tempdir()?;
    let filesystem = LocalFileSystem::host()?;
    let parent = filesystem.open_directory_with_options(
        fixture.path(),
        &LocalDirectoryOpenOptions::new(),
    )?;
    let mut stage = parent.create_staged_directory(&LocalTempDirectoryOptions::new())?;
    stage.write_file_new(Path::new("payload"), &mut &b"payload"[..], 32)?;
    let relative = PathBuf::from(stage.relative_name());
    let native_stage = fixture.path().join(&relative);
    let destination = fixture.path().join("backup-current");
    fs::write(&destination, b"existing backup")?;

    let failure = stage
        .publish_new(
            &parent,
            OsStr::new("backup-current"),
            &LocalTreePublishOptions::new().with_access(LocalTreeFinalAccess::ReadOnlyCurrentUser),
        )
        .expect_err("no-replace publication must report the occupied name");
    assert_eq!(LocalTreePublication::NotPublished, failure.publication());
    let stage = failure.into_stage().expect("not-published failure retains stage");
    if let Err(pending) = restore_readonly_stage(stage) {
        return Err(Box::new(pending) as Box<dyn std::error::Error>);
    }
    assert_eq!(fs::read(&destination)?, b"existing backup");
    assert!(!native_stage.exists());
}
# Ok::<(), Box<dyn std::error::Error>>(())
// END executable readonly stage recovery example
```

If restoration fails, retain the returned `PendingReadOnlyCleanup` with its
stage and cause. A publication state other than `NotPublished` does not enter
this cleanup branch.

## Errors and Diagnostics

`LocalFileError` carries a `LocalFileErrorKind`, a `LocalFileOperation`,
namespace-absolute primary and target paths when available, the operation's PWD
snapshot, and an optional typed source. Physical paths are optional diagnostics
and never define Rooted authority. Publication operations use dedicated failure
types to preserve partial-success state.

`LocalFileSnapshot` implements a bounded `Debug` summary that reports its byte
length and observations without printing the file body; use `bytes()` or
`into_bytes()` when the contents are needed. Structured errors from an observed
reader retain the path and PWD coordinates captured when it was opened. A more
specific path already supplied by the failing operation is preserved. These
coordinates are diagnostic snapshots: they do not lock a path, grant access,
or guarantee that the name still refers to the opened object after a rename.

`LocalPersistError` retains the temporary resource and its structured
`LocalFileError`; `state()` reports this call's publication and `source_state()` snapshots source
eligibility. Recovery requires both, and the live resource getter after mutation. Native
I/O errors are available through the structured error source when present.

The basic error exposes additive compatibility queries for callers that need
both dimensions without taking ownership of the error:

```rust,no_run
use qubit_local_files::error::{
    LocalFileEffectState, LocalFileError, LocalFileErrorKind, LocalFileOperation,
};

let error = LocalFileError::new(
    LocalFileErrorKind::NotFound,
    LocalFileOperation::Metadata,
);
assert_eq!(error.cause_kind(), Some(LocalFileErrorKind::NotFound));
assert_eq!(error.effect_state(), None);
assert!(!matches!(
    error.effect_state(),
    Some(LocalFileEffectState::Unchanged)
));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`None` from `effect_state()` means that the basic error does not carry enough
evidence to infer a namespace effect; it is not an `Unchanged` result.

On Unix, `LocalFileReader::read_vectored` uses the file descriptor's native
vectored read path in both the default and `test-support` builds. Windows keeps
the sequential fallback required by its platform implementation; the fallback
preserves `Read` progress by returning accumulated bytes when a later buffer
read fails.

For Rooted metadata and similar operations, ordinary paths with no links use a
single private resolution cursor. Paths containing a link, a missing component,
or a native error return through the existing full resolver, preserving link
policy and authority checks. This is an implementation detail: callers should
rely on the same path and error contracts in either case.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| A Rooted operation rejects a path | Check whether lexical `..` or a followed link crosses virtual `/`, or whether the input contains a native prefix. Virtual absolute paths, `.`, and contained `..` are valid. Selecting `FollowAcrossScope` returns `InvalidOptions`. |
| A required guarantee is rejected | Inspect the selected filesystem capabilities and relax the requirement only if the application permits it. |
| Copy or rename returns an error | Inspect its typed failure state before retrying, cleanup, or treating the target as absent. |
| A temporary entry remains | Retain the resource and call its explicit lifecycle method; drop cleanup is best effort. |

## Limitations and Best Practices

CI runs Linux, Windows, and macOS behavioral tests; actual CI results establish
validation for a particular change. FreeBSD is temporarily unsupported. Its
native job checks compilation and selected contracts but does not run the
complete suite; see the [compatibility report](freebsd-compatibility.md) for
the failed native APIs and tests. Linux CI cross-checks Android's
`armv7-linux-androideabi` target. With a native Android shell and writable
`TMPDIR`, its limited suite runs structured-error tests and `error_tests` plus
`io_reader_contract_tests`; these checks do not establish general Android
runtime or protocol support. The current `Cargo.lock` records published Qubit
dependency crates from crates.io; `qubit-atomic` is currently sourced from the
local path dependency `../rs-atomic`.
FreeBSD 14.3 installs `python311` and explicitly selects
`RS_INFRA_PYTHON=/usr/local/bin/python3.11`; after verifying `tomllib`, the job
prepares any manifest-declared path dependencies before `cargo fetch --locked`.
The CI regression checks registry sources and requires this preparation step when
Cargo manifests declare path dependencies; Linux, Windows, and macOS source jobs
use the same entry point. Non-GitHub-hosted runs of
`./.infra/bin/ci-check.sh` require `flock` on `PATH`; a competing run in the
same worktree exits with an error, and platforms without `flock` cannot use
this wrapper lock. Historical sibling-checkout pin guidance
applies only to the named revisions.
LF-10 sealed cleanup and the staging cleanup tests have historical Windows Server 2025 NTFS
results at [`251e103bd9c60bf749e60453e688cf9ac4bde6f2`](https://github.com/qubit-ltd/rs-local-files/commit/251e103bd9c60bf749e60453e688cf9ac4bde6f2): selected sealed-cleanup tests passed 7/7 in the default configuration and 11/11 with `--all-features`, and the three staging tests passed in each. Those results do not establish coverage at implementation baseline `c5639417080648da263216f698893c3a6c3c7f2d`; T3/T4 recovery, conditional-open, and LF-09 private-resource behavior remain outside that record. See the [Windows staging and cleanup evidence](review-rlf4-windows-staging-cleanup-evidence.md). Linux filters executing zero Windows tests and Windows GNU `cargo check --lib` are not runtime evidence.
The former conditional-write workflow and its separate repeated pin were
removed at `600c02062ec5b561f1520f8b9e711306c76f48c1`; do not update or cite
that retired workflow. Package validation runs only from the
[`release-package.yml` workflow](../.github/workflows/release-package.yml), triggered by `workflow_dispatch`. The package workflow prepares any declared path dependencies before package
validation; package validation remains exclusive to that workflow.
`capabilities()` reports the selected authority's build
capability snapshot; a Rooted instance caches it when opening the authority.
`scope()` lets integration code distinguish the two namespaces, and
`diagnostic_root()` exposes the non-authoritative Rooted anchor separately.
`limits()` reports `SizeLimit::VariesByPath` for the Host namespace; use
`limits_at(path)` to obtain a finite value for the filesystem containing that
path (or `Unknown` when probing is unavailable). Interpret both numeric limits
using `length_unit()`: Unix uses bytes and Windows uses UTF-16 code units, which
must not be treated as UTF-8 byte limits. Atomic rename, atomic replacement,
the ability to attempt atomic temporary persistence, durable rename, durable
file copy, durable writer publication, and durable temporary-file persistence
are reported independently because platform support differs.
`can_attempt_atomic_temp_persist()` describes an
implemented attempt protocol; same-filesystem placement and runtime namespace
conditions still determine the operation outcome. These flags do not prove
persistence on a particular mount or storage device.

The crate does not bypass operating-system permissions, block mount or hard-link
boundaries, eliminate every cross-platform race in an attacker-writable
directory, or make an unbudgeted operation consume bounded application
resources. Prefer Rooted mode for workspace authority, use trusted parents for
cleanup-sensitive temporary entries, set explicit budgets for untrusted trees,
inspect typed publication states after errors, and synchronize shared mutable
configuration in caller code.

## Tests and performance baselines

The [current source CI workflow](../.github/workflows/ci.yml) prepares path
dependencies declared by the current Cargo manifests and runs the ordinary
locked source suites through `.infra/project-ci-check.local.sh`. That entry
bootstraps the managed
infrastructure hook, which runs lock, build, test, and documentation checks;
the ordinary source selector excludes package validation. After preparing any
declared path dependencies with
`./.infra/bin/prepare-local-path-dependencies.sh`, run
`./.infra/project-ci-check.local.sh` locally to execute lock, build, test, and
documentation checks. This direct entry runs the four source suites without
acquiring the `ci-check.sh` wrapper lock. For non-GitHub-hosted runs,
`./.infra/bin/ci-check.sh` requires `flock` on `PATH` and exits with an error
if another check holds the same worktree lock. CI also
runs managed extra checks from `.infra/bin/ci-source-extra.sh` and platform
specific steps outside this entry. At historical revision
[`2b4e68f28267bddb1e1015b9f2d3d99f2e2e65ca`](https://github.com/qubit-ltd/rs-local-files/commit/2b4e68f28267bddb1e1015b9f2d3d99f2e2e65ca), the `conditional-write.yml` workflow checked out `rs-json` and `rs-redact` only on `windows-latest` for its Windows rollback recovery contract check; that test command ran only `rs-local-files`. Other workflow steps separately prepared cross-repository sources, and the checkout used floating `ref: main`. Cross-repository source integration checks were removed
at [`600c02062ec5b561f1520f8b9e711306c76f48c1`](https://github.com/qubit-ltd/rs-local-files/commit/600c02062ec5b561f1520f8b9e711306c76f48c1). At
[`5ecc8069d52e134c2de652d43a6851242fe283d1`](https://github.com/qubit-ltd/rs-local-files/commit/5ecc8069d52e134c2de652d43a6851242fe283d1), verify-only checks were routed through lock, build, test, and documentation suites. Historical facts above apply only to their named revisions; current behavior is defined by the linked workflow and scripts.

Registry dependencies are resolved with versions and checksums in `Cargo.lock`.
This crate's CI validates this crate's own package and does not run downstream
consumer tests. Adapter compatibility belongs to the adapter repository or a
separate integration job. Run performance measurements separately from
correctness tests:

```bash
# Compile the Criterion benchmark
cargo bench --locked --bench local_files --no-run

# Compare std, Host, and Rooted metadata on the same fixture
cargo bench --locked --bench local_files -- deep_metadata

# Measure new/replacement writers and wide/deep temporary-directory cleanup
cargo bench --locked --bench local_files -- '^(writer_scenarios|temp_directory_cleanup)/' --sample-size 20 --warm-up-time 1 --measurement-time 2
```

Benchmark comparisons require the same benchmark harness, machine, filesystem,
toolchain, and build profile. Record Host/Rooted, new/existing
target, metadata policy, durability, and payload for writer measurements, plus
wide/deep trees with unbounded/explicit limits for cleanup. Fixture creation
and final scratch-parent disposal belong outside measurement. Unsupported
platform-policy combinations must be identified as unsupported, not successful
samples. Criterion results describe trends and intervals; they are not CI
wall-clock gates or evidence of an improvement before measurement. Cleanup work
and queued-path memory depend on the directory tree.

Writer IDs use `writer_scenarios/{scope}/{target}/{metadata}/{durability}/{size}`;
cleanup IDs use `temp_directory_cleanup/{scope}/{shape}/{limits}`.

## Further Reading

Continue with the [README](../README.md), [中文用户手册](user_guide.zh_CN.md),
the [design document](local_file_system_design.md), or the
[API reference](https://docs.rs/qubit-local-files).
For FreeBSD's current support boundary, see the [compatibility status](freebsd-compatibility.md).
## Observation requirements and counters

Optional native observation may omit an unavailable native identity or time extension; failures to obtain the base metadata still propagate. Required native observation requires the complete facts requested by that entry point: Unix query failures retain their I/O cause, while Windows query failures are reported as `RequirementNotMet` with their source. Security observations follow a separate contract: Optional omits only explicitly unsupported facts, while permission, I/O, format, and identity errors propagate; Required reports incomplete or unsupported requested facts as `RequirementNotMet`.

A fixed directory handle resolves the caller's original relative path component by component. It applies the handle and call budgets during that resolution; it does not replace the recipe with a lexically normalized path. `LocalWriteOutcome::bytes_written()` now returns `u64`, while individual I/O calls and slice lengths remain `usize`. Callers binding the accumulated count to `usize` must migrate to `u64`; use checked conversion only when an index requires `usize`.

RLF2-Q02 was confirmed and fixed: Unix cleanup validates the retained entry with no-follow metadata relative to the retained parent, so owner-read permission is not an extra cleanup requirement. Staging cleanup and selected LF-10 sealed-cleanup tests have historical native NTFS results at revision [`251e103bd9c60bf749e60453e688cf9ac4bde6f2`](https://github.com/qubit-ltd/rs-local-files/commit/251e103bd9c60bf749e60453e688cf9ac4bde6f2): three staging tests passed in each of default and `--all-features`; sealed cleanup passed 7/7 in the default configuration and 11/11 with `--all-features`. The implementation baseline `c5639417080648da263216f698893c3a6c3c7f2d` has no corresponding native run in this record. RLF2-Q03/RLF3-Q01 use the current fail-closed contract: enumeration returns `Unsupported` when an independent Windows directory handle cannot be reopened. Its separate historical record reports the exact test passing on Windows at source revision `daa0e0282a575885c904182cc1c456ba2e28329f` in both `--no-default-features` and `--all-features` runs (one test each). The job did not record volume type or relevant account permissions, and no current-revision native run was obtained; see [the detailed Windows enumeration evidence](review-rlf3-windows-evidence.md). The historical six-fallback cursor test is not required by the current contract.
