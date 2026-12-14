// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Context;
use std::task::Poll;

use super::AsyncResult;
use super::safe_clone_waker;
use super::safe_drop_waker;

/// Future that consumes the one-shot result published by a worker.
///
/// # Type Parameters
///
/// * `T` — result returned when the worker completes.
pub(super) struct AsyncReceiver<T>(
    /// Shared result cell polled until the worker publishes a value.
    pub(super) Arc<AsyncResult<T>>,
);
impl<T> Drop for AsyncReceiver<T> {
    /// Releases the registered wakeup when this future is abandoned.
    fn drop(&mut self) {
        let waker = self
            .0
            .waker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        safe_drop_waker(waker);
    }
}

impl<T> Future for AsyncReceiver<T> {
    /// One result value published by the worker.
    type Output = T;
    /// Takes a completed result or registers this task for worker notification.
    ///
    /// # Parameters
    ///
    /// * `self` — pinned receiver future that owns the completion cell.
    /// * `cx` — task context used to register a wakeup.
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let value = self
            .0
            .value
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(value) = value {
            let old_waker = self
                .0
                .waker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            safe_drop_waker(old_waker);
            return Poll::Ready(value);
        }
        let Some(new_waker) = safe_clone_waker(cx.waker()) else {
            let value = self
                .0
                .value
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(value) = value {
                let old_waker = self
                    .0
                    .waker
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                safe_drop_waker(old_waker);
                return Poll::Ready(value);
            }
            return Poll::Pending;
        };
        let old_waker = self
            .0
            .waker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(new_waker);
        safe_drop_waker(old_waker);
        let value = self
            .0
            .value
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(value) = value {
            let old_waker = self
                .0
                .waker
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            safe_drop_waker(old_waker);
            Poll::Ready(value)
        } else {
            Poll::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use qubit_atomic::atomic::primitive::AtomicBool;
    use qubit_atomic::atomic::primitive::AtomicUsize;
    use std::sync::Arc;
    use std::task::Wake;
    use std::task::Waker;

    use super::super::async_result;

    struct CountWake(Arc<AtomicUsize>);

    impl Wake for CountWake {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.seq_cst().fetch_add(1);
        }
    }

    unsafe fn panic_on_clone(_: *const ()) -> std::task::RawWaker {
        std::panic::panic_any(());
    }

    unsafe fn drop_raw_waker(_: *const ()) {}

    unsafe fn send_during_waker_clone(data: *const ()) -> std::task::RawWaker {
        // SAFETY: this waker is used only while the pointed-to sender cell is
        // alive, and its callbacks do not outlive the receiver poll.
        let sender =
            unsafe { &*(data as *const std::sync::Mutex<Option<super::super::AsyncSender<u8>>>) }
                .lock()
                .unwrap()
                .take();
        assert!(sender.expect("sender available").send(31).is_ok());
        std::task::RawWaker::new(data, &SEND_DURING_CLONE_VTABLE)
    }

    unsafe fn no_op_raw_waker(_: *const ()) {}

    const SEND_DURING_CLONE_VTABLE: std::task::RawWakerVTable = std::task::RawWakerVTable::new(
        send_during_waker_clone,
        no_op_raw_waker,
        no_op_raw_waker,
        no_op_raw_waker,
    );

    unsafe fn clone_waker_with_panicking_drop(_: *const ()) -> std::task::RawWaker {
        std::task::RawWaker::new(std::ptr::null(), &PANIC_DROP_VTABLE)
    }

    unsafe fn panic_on_drop(_: *const ()) {
        panic!("waker drop failed");
    }

    struct DropCount(Arc<AtomicUsize>);

    struct ReceiverDropProbe {
        result: Arc<super::super::AsyncResult<u8>>,
        drops: Arc<AtomicUsize>,
        locks_available: Arc<AtomicBool>,
    }

    unsafe fn drop_receiver_waker(data: *const ()) {
        // SAFETY: the probe outlives the receiver and its registered waker.
        let probe = unsafe { &*(data.cast::<ReceiverDropProbe>()) };
        probe.drops.seq_cst().fetch_add(1);
        probe.locks_available.store_seq_cst(
            probe.result.value.try_lock().is_ok() && probe.result.waker.try_lock().is_ok(),
        );
    }

    unsafe fn clone_receiver_drop_waker(data: *const ()) -> std::task::RawWaker {
        std::task::RawWaker::new(data, &RECEIVER_DROP_VTABLE)
    }

    const RECEIVER_DROP_VTABLE: std::task::RawWakerVTable = std::task::RawWakerVTable::new(
        clone_receiver_drop_waker,
        |_| {},
        |_| {},
        drop_receiver_waker,
    );

    struct ClonePublishProbe {
        sender: std::sync::Mutex<Option<super::super::AsyncSender<u8>>>,
        result: Arc<super::super::AsyncResult<u8>>,
        drops: Arc<AtomicUsize>,
        locks_available: Arc<AtomicBool>,
        panic_on_drop: bool,
    }

    struct PoisoningCloneProbe {
        sender: std::sync::Mutex<Option<super::super::AsyncSender<u8>>>,
        result: Arc<super::super::AsyncResult<u8>>,
        panic_after_publish: bool,
    }

    unsafe fn publish_and_poison_during_clone(data: *const ()) -> std::task::RawWaker {
        // SAFETY: the probe outlives the test poll and all raw-waker callbacks.
        let probe = unsafe { &*(data.cast::<PoisoningCloneProbe>()) };
        let sender = probe
            .sender
            .lock()
            .unwrap()
            .take()
            .expect("sender available");
        sender
            .send(83)
            .expect("result publishes during waker clone");
        crate::operation::poison_test_mutex(&probe.result.waker);
        if probe.panic_after_publish {
            panic!("injected waker clone panic after publishing completion");
        }
        std::task::RawWaker::new(data, &PUBLISH_AND_POISON_VTABLE)
    }

    const PUBLISH_AND_POISON_VTABLE: std::task::RawWakerVTable =
        std::task::RawWakerVTable::new(publish_and_poison_during_clone, |_| {}, |_| {}, |_| {});

    unsafe fn publish_during_clone(data: *const ()) -> std::task::RawWaker {
        // SAFETY: the probe outlives the test poll and all raw-waker callbacks.
        let probe = unsafe { &*(data.cast::<ClonePublishProbe>()) };
        let sender = probe
            .sender
            .lock()
            .unwrap()
            .take()
            .expect("sender available");
        sender
            .send(53)
            .expect("result published during successful clone");
        std::task::RawWaker::new(data, &CLONE_PUBLISH_VTABLE)
    }

    unsafe fn drop_clone_publish_waker(data: *const ()) {
        // SAFETY: the probe outlives the registered raw waker.
        let probe = unsafe { &*(data.cast::<ClonePublishProbe>()) };
        probe.drops.seq_cst().fetch_add(1);
        let value_available = probe.result.value.try_lock().is_ok();
        let waker_available = probe.result.waker.try_lock().is_ok();
        probe
            .locks_available
            .store_seq_cst(value_available && waker_available);
        if probe.panic_on_drop {
            panic!("injected registered waker drop panic");
        }
    }

    const CLONE_PUBLISH_VTABLE: std::task::RawWakerVTable = std::task::RawWakerVTable::new(
        publish_during_clone,
        |_| {},
        |_| {},
        drop_clone_publish_waker,
    );

    unsafe fn clone_counted_waker(data: *const ()) -> std::task::RawWaker {
        // SAFETY: the Arc allocation stays alive until all cloned raw wakers drop.
        let count = unsafe { Arc::<DropCount>::from_raw(data.cast()) };
        let cloned = Arc::clone(&count);
        std::mem::forget(count);
        std::task::RawWaker::new(Arc::into_raw(cloned).cast(), &COUNTED_DROP_VTABLE)
    }

    unsafe fn drop_counted_waker(data: *const ()) {
        // SAFETY: every raw waker owns one Arc strong reference.
        let count = unsafe { Arc::<DropCount>::from_raw(data.cast()) };
        count.0.seq_cst().fetch_add(1);
    }

    const COUNTED_DROP_VTABLE: std::task::RawWakerVTable =
        std::task::RawWakerVTable::new(clone_counted_waker, |_| {}, |_| {}, drop_counted_waker);

    const PANIC_CLONE_VTABLE: std::task::RawWakerVTable =
        std::task::RawWakerVTable::new(panic_on_clone, |_| {}, |_| {}, drop_raw_waker);

    const PANIC_DROP_VTABLE: std::task::RawWakerVTable = std::task::RawWakerVTable::new(
        clone_waker_with_panicking_drop,
        |_| {},
        |_| {},
        panic_on_drop,
    );

    fn panic_clone_waker() -> Waker {
        // SAFETY: the callbacks never access or drop the null data pointer.
        unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                std::ptr::null(),
                &PANIC_CLONE_VTABLE,
            ))
        }
    }

    fn panic_drop_waker() -> Waker {
        // SAFETY: clone and wake callbacks do not access the null data pointer;
        // the drop callback intentionally panics to exercise panic containment.
        unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                std::ptr::null(),
                &PANIC_DROP_VTABLE,
            ))
        }
    }

    #[test]
    fn test_receiver_takes_a_result_published_while_registering_its_waker() {
        let (sender, mut receiver) = async_result::<u8>();
        let sender_cell = std::sync::Mutex::new(Some(sender));
        // SAFETY: sender_cell outlives the waker and all of its callbacks.
        let waker = unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                &sender_cell as *const _ as *const (),
                &SEND_DURING_CLONE_VTABLE,
            ))
        };
        let mut context = std::task::Context::from_waker(&waker);

        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(31)
        ));
    }

    #[test]
    fn test_receiver_recovers_poisoned_waker_after_clone_panics_with_ready_result() {
        let (sender, mut receiver) = async_result::<u8>();
        let probe = PoisoningCloneProbe {
            sender: std::sync::Mutex::new(Some(sender)),
            result: Arc::clone(&receiver.0),
            panic_after_publish: true,
        };
        let waker = unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                &probe as *const _ as *const (),
                &PUBLISH_AND_POISON_VTABLE,
            ))
        };
        let mut context = std::task::Context::from_waker(&waker);

        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(83)
        ));
        assert!(probe.result.waker.is_poisoned());
        assert!(probe.result.value.lock().unwrap().is_none());
    }

    #[test]
    fn test_receiver_recovers_poisoned_waker_when_result_arrives_during_registration() {
        let (sender, mut receiver) = async_result::<u8>();
        let probe = PoisoningCloneProbe {
            sender: std::sync::Mutex::new(Some(sender)),
            result: Arc::clone(&receiver.0),
            panic_after_publish: false,
        };
        let waker = unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                &probe as *const _ as *const (),
                &PUBLISH_AND_POISON_VTABLE,
            ))
        };
        let mut context = std::task::Context::from_waker(&waker);

        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(83)
        ));
        assert!(probe.result.waker.is_poisoned());
        assert!(probe.result.value.lock().unwrap().is_none());
    }

    #[test]
    fn test_receiver_drops_clone_published_waker_outside_locks() {
        let (sender, mut receiver) = async_result::<u8>();
        let probe = ClonePublishProbe {
            sender: std::sync::Mutex::new(Some(sender)),
            result: Arc::clone(&receiver.0),
            drops: Arc::new(AtomicUsize::new(0)),
            locks_available: Arc::new(AtomicBool::new(false)),
            panic_on_drop: false,
        };
        let waker = unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                &probe as *const _ as *const (),
                &CLONE_PUBLISH_VTABLE,
            ))
        };
        let mut context = std::task::Context::from_waker(&waker);
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(53)
        ));
        assert_eq!(1, probe.drops.load_seq_cst());
        assert!(probe.locks_available.load_seq_cst());
        std::mem::forget(waker);
    }

    #[test]
    fn test_receiver_contains_panic_dropping_clone_published_waker() {
        let (sender, mut receiver) = async_result::<u8>();
        let probe = ClonePublishProbe {
            sender: std::sync::Mutex::new(Some(sender)),
            result: Arc::clone(&receiver.0),
            drops: Arc::new(AtomicUsize::new(0)),
            locks_available: Arc::new(AtomicBool::new(false)),
            panic_on_drop: true,
        };
        let waker = unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                &probe as *const _ as *const (),
                &CLONE_PUBLISH_VTABLE,
            ))
        };
        let mut context = std::task::Context::from_waker(&waker);
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(53)
        ));
        assert_eq!(1, probe.drops.load_seq_cst());
        assert!(probe.locks_available.load_seq_cst());
        std::mem::forget(waker);
    }

    #[test]
    fn test_receiver_drops_registered_waker_when_ready_without_sender_notification() {
        let (_sender, mut receiver) = async_result::<u8>();
        let drops = Arc::new(AtomicUsize::new(0));
        let raw = Arc::into_raw(Arc::new(DropCount(Arc::clone(&drops))));
        // SAFETY: the raw waker owns the Arc reference transferred above.
        let waker =
            unsafe { Waker::from_raw(std::task::RawWaker::new(raw.cast(), &COUNTED_DROP_VTABLE)) };
        let mut context = std::task::Context::from_waker(&waker);
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut context)
                .is_pending()
        );

        *receiver.0.value.lock().unwrap() = Some(41);
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(41)
        ));
        assert_eq!(1, drops.load_seq_cst());
    }

    #[test]
    fn test_receiver_drop_releases_registered_waker_while_sender_is_alive() {
        let (sender, mut receiver) = async_result::<u8>();
        let drops = Arc::new(AtomicUsize::new(0));
        let probe = ReceiverDropProbe {
            result: Arc::clone(&receiver.0),
            drops: Arc::clone(&drops),
            locks_available: Arc::new(AtomicBool::new(false)),
        };
        let waker = unsafe {
            Waker::from_raw(std::task::RawWaker::new(
                &probe as *const _ as *const (),
                &RECEIVER_DROP_VTABLE,
            ))
        };
        let mut context = std::task::Context::from_waker(&waker);
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut context)
                .is_pending()
        );
        drop(receiver);
        assert_eq!(1, drops.load_seq_cst());
        assert!(probe.locks_available.load_seq_cst());
        drop(sender);
        std::mem::forget(waker);
    }

    #[test]
    fn test_receiver_drop_contains_registered_waker_drop_panic() {
        let (sender, mut receiver) = async_result::<u8>();
        let hostile = panic_drop_waker();
        let mut context = std::task::Context::from_waker(&hostile);
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut context)
                .is_pending()
        );
        std::mem::forget(hostile);
        drop(receiver);
        drop(sender);
    }

    #[test]
    fn test_receiver_replaces_waiter_and_delivers_one_published_result() {
        let (sender, mut receiver) = async_result::<u8>();
        let previous_wakes = Arc::new(AtomicUsize::new(0));
        let latest_wakes = Arc::new(AtomicUsize::new(0));
        let previous_waker = Waker::from(Arc::new(CountWake(Arc::clone(&previous_wakes))));
        let latest_waker = Waker::from(Arc::new(CountWake(Arc::clone(&latest_wakes))));
        let mut previous_context = std::task::Context::from_waker(&previous_waker);
        let mut latest_context = std::task::Context::from_waker(&latest_waker);

        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut previous_context)
                .is_pending()
        );
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut previous_context)
                .is_pending()
        );
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut latest_context)
                .is_pending()
        );
        assert!(sender.send(42).is_ok());

        assert_eq!(previous_wakes.load_seq_cst(), 0);
        assert_eq!(latest_wakes.load_seq_cst(), 1);
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut latest_context),
            std::task::Poll::Ready(42)
        ));
    }

    #[test]
    fn test_receiver_takes_a_result_that_arrived_before_first_poll() {
        let (sender, mut receiver) = async_result::<u8>();
        assert!(sender.send(7).is_ok());
        let mut context = std::task::Context::from_waker(Waker::noop());

        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(7)
        ));
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut context)
                .is_pending()
        );
    }

    #[test]
    fn test_receiver_recovers_when_task_waker_clone_panics() {
        let (sender, mut receiver) = async_result::<u8>();
        let hostile_waker = panic_clone_waker();
        let mut hostile_context = std::task::Context::from_waker(&hostile_waker);

        #[cfg(panic = "unwind")]
        crate::operation::poison_test_mutex(&receiver.0.value);
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut hostile_context)
                .is_pending()
        );
        assert!(sender.send(9).is_ok());

        let mut ordinary_context = std::task::Context::from_waker(Waker::noop());
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut ordinary_context),
            std::task::Poll::Ready(9)
        ));
    }

    #[test]
    fn test_receiver_replaces_a_waker_whose_drop_panics() {
        let (sender, mut receiver) = async_result::<u8>();
        let old_waker = panic_drop_waker();
        let mut old_context = std::task::Context::from_waker(&old_waker);

        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut old_context)
                .is_pending()
        );
        // Its retained clone will be safely dropped by the next poll. Avoid
        // invoking the intentionally panicking callback for the original.
        std::mem::forget(old_waker);

        let wakes = Arc::new(AtomicUsize::new(0));
        let replacement = Waker::from(Arc::new(CountWake(Arc::clone(&wakes))));
        let mut replacement_context = std::task::Context::from_waker(&replacement);
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut replacement_context)
                .is_pending()
        );

        assert!(sender.send(23).is_ok());
        assert_eq!(wakes.load_seq_cst(), 1);
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut replacement_context),
            std::task::Poll::Ready(23)
        ));
    }

    #[test]
    fn test_receiver_recovers_poisoned_result_and_waker_locks() {
        let (sender, mut receiver) = async_result::<u8>();
        let state = Arc::clone(&receiver.0);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = state.value.lock().expect("result lock");
            panic!("poison result lock");
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = state.waker.lock().expect("waker lock");
            panic!("poison waker lock");
        }));
        assert!(state.value.is_poisoned());
        assert!(state.waker.is_poisoned());

        let wakes = Arc::new(AtomicUsize::new(0));
        let waker = Waker::from(Arc::new(CountWake(Arc::clone(&wakes))));
        let mut context = std::task::Context::from_waker(&waker);
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut context)
                .is_pending()
        );
        assert!(sender.send(17).is_ok());
        assert_eq!(wakes.load_seq_cst(), 1);
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(17)
        ));
    }

    #[test]
    fn test_sender_transfers_an_owned_string_through_the_waiting_receiver() {
        let (sender, mut receiver) = async_result::<String>();
        let mut context = std::task::Context::from_waker(Waker::noop());
        assert!(
            std::pin::Pin::new(&mut receiver)
                .poll(&mut context)
                .is_pending()
        );
        assert!(sender.send("completed worker result".to_owned()).is_ok());
        assert!(matches!(
            std::pin::Pin::new(&mut receiver).poll(&mut context),
            std::task::Poll::Ready(value) if value == "completed worker result"
        ));
    }
}
