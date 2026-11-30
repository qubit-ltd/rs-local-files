// =============================================================================
//    Copyright (c) 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Private fault injection support used by deterministic integration tests.

use std::io;
#[cfg(feature = "test-support")]
use std::sync::Condvar;
#[cfg(feature = "test-support")]
use std::sync::Mutex;
#[cfg(feature = "test-support")]
use std::sync::atomic::AtomicBool;
#[cfg(feature = "test-support")]
use std::sync::atomic::AtomicUsize;
#[cfg(feature = "test-support")]
use std::sync::atomic::Ordering;

#[cfg(feature = "test-support")]
use super::active_fault::ActiveFault;
#[cfg(feature = "test-support")]
use super::test_fault_guard::TestFaultGuard;

/// Whether the selected one-shot fault has already been consumed.
#[cfg(feature = "test-support")]
static ONE_SHOT_FAULT_TAKEN: AtomicBool = AtomicBool::new(false);

/// Number of times the selected occurrence-counted boundary was reached.
#[cfg(feature = "test-support")]
static NTH_FAULT_OCCURRENCES: AtomicUsize = AtomicUsize::new(0);

/// Number of matching calls configured for the active repeated selector.
#[cfg(feature = "test-support")]
static REPEATED_FAULT_COUNT: AtomicUsize = AtomicUsize::new(1);

/// Process-local selector and waiter notification shared by integration tests.
#[cfg(feature = "test-support")]
static ACTIVE_FAULT: (Mutex<Option<ActiveFault>>, Condvar) = (Mutex::new(None), Condvar::new());

/// Installs one deterministic test fault for the current process.
///
/// Only operations on the installing thread observe the selector. Waits until
/// another thread's guard is released, but returns `AlreadyExists` rather
/// than waiting if this thread already owns a guard. Dropping the returned
/// guard releases the selector and wakes one waiting installer.
///
/// # Parameters
///
/// * `name` - Static selector name matched at a native operation boundary.
///
/// # Errors
///
/// Returns `AlreadyExists` if this thread already owns an installed guard.
/// Other threads wait until the active guard is released.
///
/// # Returns
///
/// Returns a guard that releases the selector when dropped.
#[doc(hidden)]
#[cfg(feature = "test-support")]
pub fn install_test_fault(name: &str) -> io::Result<TestFaultGuard> {
    install_test_fault_for(name, 1, false)
}

/// Installs one deterministic fault visible to the installing thread and local
/// worker threads. This is intended for testing async adapters that execute a
/// native operation on a different thread from the test.
///
/// # Parameters
///
/// - `name`: Static selector name matched at a native operation boundary.
///
/// # Errors
///
/// Returns `AlreadyExists` if the selector is already installed.
///
/// # Returns
///
/// Returns a guard that releases the selector when dropped.
#[doc(hidden)]
#[cfg(feature = "test-support")]
pub fn install_test_fault_shared(name: &str) -> io::Result<TestFaultGuard> {
    install_test_fault_for(name, 1, true)
}

/// Installs a shared deterministic fault for one namespace-absolute destination
/// path.
///
/// # Parameters
///
/// * `name` - Static selector name matched at a native operation boundary.
/// * `path` - Namespace-absolute destination path retained by the writer.
///
/// # Errors
///
/// Returns `AlreadyExists` if this thread already owns an installed guard.
/// Other threads wait until the active guard is released.
#[doc(hidden)]
#[cfg(feature = "test-support")]
pub fn install_test_fault_shared_for_path(name: &str, path: &std::path::Path) -> io::Result<TestFaultGuard> {
    install_test_fault_for_path(name, 1, true, Some(path.to_owned()))
}

/// Installs a fault selector that fails a finite number of matching calls.
///
/// # Parameters
///
/// * `name` - Static selector name matched at a native operation boundary.
/// * `count` - Number of matching calls that should fail.
///
/// # Errors
///
/// Returns `AlreadyExists` if this thread already owns an installed guard.
/// Other threads wait until the active guard is released.
///
/// # Returns
///
/// Returns a guard that releases the selector when dropped.
#[cfg(all(feature = "test-support", test))]
#[doc(hidden)]
pub(crate) fn install_test_fault_repeated(name: &str, count: usize) -> io::Result<TestFaultGuard> {
    install_test_fault_for(name, count, false)
}

/// Installs a selector and initializes its one-shot or repeated occurrence
/// state.
///
/// # Parameters
///
/// * `name` - Static selector name matched at a native operation boundary.
/// * `repeat_count` - Number of matching calls that should fail.
///
/// # Errors
///
/// Returns `AlreadyExists` if this thread already owns an installed guard.
/// Otherwise installation waits for another thread's guard to be released.
///
/// # Returns
///
/// Returns a guard that releases the selector and wakes a waiting installer.
#[cfg(feature = "test-support")]
fn install_test_fault_for(name: &str, repeat_count: usize, shared: bool) -> io::Result<TestFaultGuard> {
    install_test_fault_for_path(name, repeat_count, shared, None)
}

/// Installs a selector and initializes its one-shot or repeated occurrence
/// state, optionally restricted to a destination path.
///
/// # Parameters
///
/// * `name` - Static selector name matched at a native operation boundary.
/// * `repeat_count` - Number of matching calls that should fail.
/// * `shared` - Whether local worker threads may consume the selector.
/// * `path` - Optional namespace-absolute destination path for the selector.
///
/// # Errors
///
/// Returns `AlreadyExists` if this thread already owns an installed guard.
/// Otherwise installation waits until the active guard is released.
///
/// # Returns
///
/// Returns a guard that releases the selector when dropped.
#[cfg(feature = "test-support")]
fn install_test_fault_for_path(
    name: &str,
    repeat_count: usize,
    shared: bool,
    path: Option<std::path::PathBuf>,
) -> io::Result<TestFaultGuard> {
    let owner = std::thread::current().id();
    let mut active = ACTIVE_FAULT.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        match active.as_ref() {
            Some(current) if current.owner == owner => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "a test fault controller is already installed on this thread",
                ));
            }
            Some(_) => {
                active = ACTIVE_FAULT
                    .1
                    .wait(active)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            None => break,
        }
    }
    *active = Some(ActiveFault {
        owner,
        shared,
        name: name.to_owned(),
        path,
    });
    ONE_SHOT_FAULT_TAKEN.store(false, Ordering::Relaxed);
    NTH_FAULT_OCCURRENCES.store(0, Ordering::Relaxed);
    REPEATED_FAULT_COUNT.store(repeat_count, Ordering::Relaxed);
    Ok(TestFaultGuard { active: true })
}

/// Releases the process-wide selector and occurrence counters for its guard.
#[cfg(feature = "test-support")]
pub(super) fn release_test_fault() {
    let mut active = ACTIVE_FAULT.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    active.take();
    ONE_SHOT_FAULT_TAKEN.store(false, Ordering::Relaxed);
    NTH_FAULT_OCCURRENCES.store(0, Ordering::Relaxed);
    REPEATED_FAULT_COUNT.store(1, Ordering::Relaxed);
    ACTIVE_FAULT.1.notify_one();
}

/// Returns a deterministic native I/O error for a selected test fault.
///
/// # Parameters
///
/// * `name` - Static selector name at a native operation boundary.
///
/// # Returns
///
/// `Some` with an I/O error when the feature is enabled and this thread's
/// installed selector matches `name`; otherwise `None`.
#[inline]
pub(crate) fn io_error(name: &str) -> Option<io::Error> {
    #[cfg(feature = "test-support")]
    {
        if is_enabled(name) {
            return Some(fault_error());
        }
    }
    let _ = name;
    None
}

/// Builds the platform-specific deterministic I/O failure used by selectors.
#[must_use]
#[inline]
pub(crate) fn fault_error() -> io::Error {
    #[cfg(all(feature = "test-support", unix))]
    {
        io::Error::from_raw_os_error(libc::EIO)
    }
    #[cfg(all(feature = "test-support", windows))]
    {
        io::Error::from_raw_os_error(windows_sys::Win32::Foundation::ERROR_IO_DEVICE as i32)
    }
    #[cfg(not(feature = "test-support"))]
    {
        io::Error::from(io::ErrorKind::Other)
    }
}

/// Returns whether the calling test thread selected `name`.
///
/// # Parameters
///
/// * `name` - Static selector name at a test fault boundary.
///
/// # Returns
///
/// `true` only when the feature is enabled and this thread owns an installed
/// selector matching `name`.
#[must_use]
#[inline]
pub(crate) fn is_enabled(name: &str) -> bool {
    is_enabled_impl(name, None)
}

/// Returns whether the selector matches a destination path.
///
/// # Parameters
///
/// * `name` - Static selector name at a test fault boundary.
/// * `path` - Destination path to compare with the installed selector.
///
/// # Returns
///
/// `true` only when the calling thread or a shared worker owns an installed
/// selector with the same name and destination path.
#[cfg(feature = "test-support")]
#[inline]
pub(crate) fn is_enabled_for_path(name: &str, path: &std::path::Path) -> bool {
    is_enabled_impl(name, Some(path))
}

/// Takes the selected fault once during the owning thread's guard lifetime.
///
/// # Parameters
///
/// * `name` - Static selector name for a one-shot fault.
///
/// # Returns
///
/// `true` only for the first matching call after installation on this thread.
#[cfg(feature = "test-support")]
#[inline]
pub(crate) fn take(name: &str) -> bool {
    take_impl(name)
}

/// Takes the selected fault once when both its name and destination path match.
///
/// # Parameters
///
/// * `name` - Static selector name for a one-shot fault.
/// * `path` - Namespace destination path to match.
///
/// # Returns
///
/// `true` only for the first matching call after installation. Unscoped guards
/// also match, preserving existing test behavior.
#[cfg(feature = "test-support")]
#[inline]
pub(crate) fn take_for_path(name: &str, path: &std::path::Path) -> bool {
    is_enabled_impl(name, Some(path))
        && ONE_SHOT_FAULT_TAKEN
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// Takes the selected fault for each of its configured matching calls.
///
/// # Parameters
///
/// * `name` - Static selector name for a repeated fault.
///
/// # Returns
///
/// `true` while the selected fault has matching occurrences remaining.
#[cfg(feature = "test-support")]
#[inline]
pub(crate) fn take_repeated(name: &str) -> bool {
    is_enabled(name)
        && NTH_FAULT_OCCURRENCES.fetch_add(1, Ordering::Relaxed) < REPEATED_FAULT_COUNT.load(Ordering::Relaxed)
}

/// Returns how many matching fault boundaries have been reached in the active
/// guard.
#[cfg(all(feature = "test-support", test))]
pub(crate) fn test_fault_occurrence_count() -> usize {
    NTH_FAULT_OCCURRENCES.load(Ordering::Relaxed)
}

/// Returns whether this is the selected occurrence of one isolated fault.
///
/// # Parameters
///
/// * `name` - Static selector name for an occurrence-counted fault.
/// * `occurrence` - One-based invocation number that should fail.
///
/// # Returns
///
/// `true` only for the requested matching invocation on the owning thread.
#[cfg(feature = "test-support")]
#[must_use]
#[inline]
pub(crate) fn take_on_nth(name: &str, occurrence: usize) -> bool {
    take_on_nth_impl(name, occurrence)
}

/// Reports whether the process-local fault selector matches `name`.
///
/// # Parameters
///
/// * `name` - Fault selector to compare with the installed selector.
///
/// # Returns
/// `true` when the calling thread owns the matching selector; otherwise
/// `false`.
#[cfg(feature = "test-support")]
#[inline]
fn is_enabled_impl(name: &str, path: Option<&std::path::Path>) -> bool {
    let owner = std::thread::current().id();
    ACTIVE_FAULT
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|active| {
            (active.shared || active.owner == owner)
                && active.name == name
                && match (&active.path, path) {
                    (None, _) => true,
                    (Some(active_path), Some(path)) => active_path == path,
                    (Some(_), None) => false,
                }
        })
}

/// Provides the disabled-feature result for fault-selector checks.
///
/// # Parameters
///
/// * `_name` - Selector ignored because internal test support is disabled.
///
/// # Returns
/// Always returns `false` when internal test support is disabled.
#[cfg(not(feature = "test-support"))]
#[inline]
fn is_enabled_impl(_name: &str, _path: Option<&std::path::Path>) -> bool {
    false
}

/// Takes the process-local one-shot fault when its selector matches.
///
/// # Parameters
///
/// * `name` - Fault selector to compare with the installed selector.
///
/// # Returns
/// `true` only for the first matching call after installation.
#[cfg(feature = "test-support")]
#[inline]
fn take_impl(name: &str) -> bool {
    is_enabled_impl(name, None)
        && ONE_SHOT_FAULT_TAKEN
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// Takes a process-local fault on the requested one-based occurrence.
///
/// # Parameters
///
/// * `name` - Fault selector to compare with the installed selector.
/// * `occurrence` - One-based matching invocation number.
///
/// # Returns
/// `true` only when `name` is selected and the requested occurrence is reached.
#[cfg(feature = "test-support")]
#[must_use]
#[inline]
fn take_on_nth_impl(name: &str, occurrence: usize) -> bool {
    is_enabled_impl(name, None) && NTH_FAULT_OCCURRENCES.fetch_add(1, Ordering::Relaxed) + 1 == occurrence
}

#[cfg(all(test, feature = "test-support"))]
mod shared_fault_tests {
    use super::install_test_fault_shared;
    use super::take;

    #[test]
    fn test_shared_fault_can_be_consumed_by_another_thread() {
        let _fault =
            install_test_fault_shared("test-support-shared-thread-regression").expect("shared selector should install");
        let worker = std::thread::spawn(|| take("test-support-shared-thread-regression"));
        assert!(worker.join().expect("worker should finish"));
        assert!(!take("test-support-shared-thread-regression"));
    }
}
