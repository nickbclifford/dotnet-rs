//! What one managed thread lets other threads see and do: whether it is blocked, and
//! `Thread.Interrupt`.

use crate::wake::WakeEndpoint;
use dotnet_utils::sync::{AtomicBool, Mutex, Ordering};
use std::sync::Arc as StdArc;

/// Shared by the thread's executor and everyone who holds its `Thread` object.
#[derive(Default)]
pub(crate) struct ThreadControl {
    /// The thread is in a wait that `ThreadState.WaitSleepJoin` reports.
    waiting: AtomicBool,
    /// An interrupt the thread has not yet received. It stays pending until the thread's next
    /// wait, and a second interrupt before then adds nothing.
    interrupt: AtomicBool,
    /// What the running thread sleeps on; absent before it starts.
    wake: Mutex<Option<StdArc<WakeEndpoint>>>,
}

impl ThreadControl {
    /// Names the endpoint the thread sleeps on. An interrupt requested earlier stays pending.
    pub(crate) fn attach(&self, wake: &StdArc<WakeEndpoint>) {
        *self.wake.lock() = Some(StdArc::clone(wake));
    }

    pub(crate) fn interrupt(&self) {
        // The thread checks for an interrupt between observing its endpoint and sleeping on it,
        // so publishing first means it sees either the interrupt or the notification.
        self.interrupt.store(true, Ordering::SeqCst);
        if let Some(wake) = &*self.wake.lock() {
            wake.notify();
        }
    }

    pub(crate) fn is_interrupt_pending(&self) -> bool {
        self.interrupt.load(Ordering::SeqCst)
    }

    /// Receives a pending interrupt.
    pub(crate) fn take_interrupt(&self) -> bool {
        self.is_interrupt_pending() && self.interrupt.swap(false, Ordering::SeqCst)
    }

    pub(crate) fn is_waiting(&self) -> bool {
        self.waiting.load(Ordering::Acquire)
    }

    pub(crate) fn set_waiting(&self, waiting: bool) {
        if self.is_waiting() != waiting {
            self.waiting.store(waiting, Ordering::Release);
        }
    }
}
