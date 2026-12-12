//! Host-only wake endpoints and removable notification subscriptions.
//!
//! Wake publication contains no VM state. Producers commit their own state first and then
//! notify a source; a waiter observes the endpoint sequence before checking those predicates.

use dotnet_utils::sync::{Arc, AtomicUsize, Ordering, Weak};
use smallvec::SmallVec;
use std::time::Instant;

#[cfg(loom)]
use dotnet_utils::sync::{Condvar, Mutex, MutexGuard};
#[cfg(not(loom))]
use std::sync::{Condvar, Mutex, MutexGuard};

#[cfg(not(loom))]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(loom)]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock()
}

#[derive(Default)]
struct EndpointState {
    sequence: u64,
    closed: bool,
}

/// The host synchronization endpoint owned by one executor.
///
/// Its sequence is monotonic until closure. It is deliberately independent of VM and service
/// locks, and a closed endpoint cannot be reopened or used as another executor's identity.
pub struct WakeEndpoint {
    state: Mutex<EndpointState>,
    changed: Condvar,
}

/// Host readiness captured before a caller probes its authoritative service predicates.
#[derive(Clone, Copy, Debug)]
pub struct WakeTicket {
    observed: u64,
    deadline: Option<Instant>,
}

impl WakeTicket {
    pub fn new(observed: u64, deadline: Option<Instant>) -> Self {
        Self { observed, deadline }
    }

    // INVARIANT: F6.ExecutorWakeProtocol — callers sample before authoritative probes and carry
    // this sequence through validation to the endpoint mutex handoff; source producers commit their
    // state before notification, so any intervening publication forces another probe.
    pub fn observe(endpoint: &WakeEndpoint, deadline: Option<Instant>) -> Self {
        Self::new(endpoint.observe(), deadline)
    }

    pub fn wait(self, endpoint: &WakeEndpoint) {
        endpoint.wait(self.observed, self.deadline);
    }
}

impl WakeEndpoint {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(EndpointState::default()),
            changed: Condvar::new(),
        }
    }

    /// Sample before probing the conditions relevant to the next scheduler turn.
    pub fn observe(&self) -> u64 {
        lock(&self.state).sequence
    }

    /// Publish a change and wake any host waiter. Duplicate notifications are harmless.
    pub fn notify(&self) {
        let mut state = lock(&self.state);
        if !state.closed {
            state.sequence = state
                .sequence
                .checked_add(1)
                .expect("executor wake sequence overflow");
            self.changed.notify_all();
        }
    }

    /// Permanently close this endpoint and release a waiter.
    pub fn close(&self) {
        let mut state = lock(&self.state);
        if !state.closed {
            state.sequence = state
                .sequence
                .checked_add(1)
                .expect("executor wake sequence overflow");
            state.closed = true;
            self.changed.notify_all();
        }
    }

    /// Wait until a publication differs from `observed`, the endpoint closes, or the unchanged
    /// absolute deadline expires. The condition-variable mutex closes the final-check/handoff
    /// window; no source or service lock is acquired while it is held.
    pub fn wait(&self, observed: u64, deadline: Option<Instant>) {
        #[cfg(loom)]
        let _ = deadline;
        let mut state = lock(&self.state);
        while state.sequence == observed && !state.closed {
            #[cfg(test)]
            wake_wait_test_hook();

            #[cfg(loom)]
            {
                // Loom models notification-only waits; modeled deadline paths are tested by
                // their explicit notification rather than elapsed wall-clock time.
                self.changed.wait(&mut state);
                #[cfg(test)]
                record_wait_return(if state.closed {
                    2
                } else if state.sequence != observed {
                    0
                } else {
                    3
                });
            }
            #[cfg(not(loom))]
            {
                match deadline {
                    Some(deadline) => {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let (next, timeout) = self
                            .changed
                            .wait_timeout(state, remaining)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state = next;
                        #[cfg(test)]
                        record_wait_return(if state.closed {
                            2
                        } else if state.sequence != observed {
                            0
                        } else if timeout.timed_out() {
                            1
                        } else {
                            3
                        });
                        if timeout.timed_out() && state.sequence == observed {
                            break;
                        }
                    }
                    None => {
                        state = self
                            .changed
                            .wait(state)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        #[cfg(test)]
                        record_wait_return(if state.closed {
                            2
                        } else if state.sequence != observed {
                            0
                        } else {
                            3
                        });
                    }
                }
            }
        }
    }
}

impl Default for WakeEndpoint {
    fn default() -> Self {
        Self::new()
    }
}

enum Subscriber {
    Endpoint(Weak<WakeEndpoint>),
    Callback(Arc<dyn Fn() + Send + Sync>),
}

#[derive(Default)]
struct SourceState {
    next_id: u64,
    endpoints: Vec<(u64, Subscriber)>,
}

/// A source-local fanout list. Endpoint subscribers are weak; callbacks are held by removable registrations.
#[derive(Default)]
pub struct WakeSource {
    state: Mutex<SourceState>,
    subscribers: AtomicUsize,
}

impl std::fmt::Debug for WakeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeSource")
            .field("subscribers", &self.subscribers.load(Ordering::Relaxed))
            .finish()
    }
}

impl WakeSource {
    pub fn subscribe(self: &Arc<Self>, endpoint: &Arc<WakeEndpoint>) -> WakeSubscription {
        let mut state = lock(&self.state);
        let id = state.next_id;
        state.next_id = id.checked_add(1).expect("wake subscription id overflow");
        state
            .endpoints
            .push((id, Subscriber::Endpoint(Arc::downgrade(endpoint))));
        self.subscribers.fetch_add(1, Ordering::AcqRel);
        WakeSubscription {
            source: Arc::clone(self),
            id,
        }
    }

    /// Subscribe a host callback without exposing source-specific registrations to callers.
    pub fn subscribe_notify(
        self: &Arc<Self>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> WakeSubscription {
        let mut state = lock(&self.state);
        let id = state.next_id;
        state.next_id = id.checked_add(1).expect("wake subscription id overflow");
        state.endpoints.push((id, Subscriber::Callback(notify)));
        self.subscribers.fetch_add(1, Ordering::AcqRel);
        WakeSubscription {
            source: Arc::clone(self),
            id,
        }
    }

    #[cfg(any(test, loom))]
    pub fn subscriber_count(&self) -> usize {
        self.subscribers.load(Ordering::Acquire)
    }

    /// Wake a snapshot after releasing the source registry lock. The atomic count keeps
    /// publication on the no-subscriber path free of the registry lock.
    pub fn notify(&self) {
        // A plain load can see zero while a new subscriber's recheck misses a concurrent
        // atomic predicate publication. A successful zero-to-zero RMW publishes that state
        // to the subscribing RMW; if the subscription comes first, take the snapshot instead.
        if self
            .subscribers
            .compare_exchange(0, 0, Ordering::Release, Ordering::Relaxed)
            .is_ok()
        {
            return;
        }
        let (endpoints, callbacks) = {
            let mut state = lock(&self.state);
            let mut endpoints: SmallVec<[Arc<WakeEndpoint>; 4]> = SmallVec::new();
            let mut callbacks: SmallVec<[Arc<dyn Fn() + Send + Sync>; 4]> = SmallVec::new();
            let previous_len = state.endpoints.len();
            state.endpoints.retain(|(_, subscriber)| match subscriber {
                Subscriber::Endpoint(endpoint) => {
                    if let Some(endpoint) = endpoint.upgrade() {
                        endpoints.push(endpoint);
                        true
                    } else {
                        false
                    }
                }
                Subscriber::Callback(callback) => {
                    callbacks.push(Arc::clone(callback));
                    true
                }
            });
            let removed = previous_len - state.endpoints.len();
            if removed != 0 {
                self.subscribers.fetch_sub(removed, Ordering::AcqRel);
            }
            (endpoints, callbacks)
        };
        for endpoint in endpoints {
            endpoint.notify();
        }
        for callback in callbacks {
            callback();
        }
    }
}

/// An owned source registration. Dropping it prevents later source snapshots from retaining the
/// endpoint; a publisher that already took a snapshot may still send a harmless stale wake.
pub struct WakeSubscription {
    source: Arc<WakeSource>,
    id: u64,
}

impl Drop for WakeSubscription {
    fn drop(&mut self) {
        let mut state = lock(&self.source.state);
        let previous_len = state.endpoints.len();
        state.endpoints.retain(|(id, _)| *id != self.id);
        let removed = previous_len - state.endpoints.len();
        if removed != 0 {
            self.source.subscribers.fetch_sub(removed, Ordering::AcqRel);
        }
    }
}

#[cfg(test)]
type WakeWaitHook = Box<dyn FnMut() + 'static>;

#[cfg(test)]
thread_local! {
    pub(crate) static WAKE_WAIT_TEST_HOOK: std::cell::RefCell<Option<WakeWaitHook>> =
        std::cell::RefCell::new(None);
    static WAKE_WAIT_RETURN_COUNTS: std::cell::Cell<[usize; 4]> = const { std::cell::Cell::new([0; 4]) };
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WakeWaitReturnCounts {
    pub(crate) notified: usize,
    pub(crate) deadline: usize,
    pub(crate) closed: usize,
    pub(crate) spurious: usize,
}

#[cfg(test)]
fn record_wait_return(cause: usize) {
    WAKE_WAIT_RETURN_COUNTS.with(|cell| {
        let mut counts = cell.get();
        counts[cause] += 1;
        cell.set(counts);
    });
}

#[cfg(test)]
pub(crate) fn reset_wait_return_counts() {
    WAKE_WAIT_RETURN_COUNTS.with(|counts| counts.set([0; 4]));
}

#[cfg(test)]
pub(crate) fn wait_return_counts() -> WakeWaitReturnCounts {
    WAKE_WAIT_RETURN_COUNTS.with(|counts| {
        let [notified, deadline, closed, spurious] = counts.get();
        WakeWaitReturnCounts {
            notified,
            deadline,
            closed,
            spurious,
        }
    })
}

// Called under the endpoint lock. Hooks may signal a test peer, but must not wait for one.
#[cfg(test)]
fn wake_wait_test_hook() {
    WAKE_WAIT_TEST_HOOK.with(|hook| {
        if let Some(callback) = hook.borrow_mut().as_mut() {
            callback();
        }
    });
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn wake_endpoint_quiet_wait_windows() {
        let finite = Arc::new(WakeEndpoint::new());
        reset_wait_return_counts();
        let finite_started = Instant::now();
        finite.wait(
            finite.observe(),
            Some(finite_started + Duration::from_millis(250)),
        );
        let finite_elapsed = finite_started.elapsed();
        let finite_counts = wait_return_counts();
        assert_eq!(finite_counts.deadline, 1);
        assert_eq!(finite_counts.notified, 0);
        eprintln!(
            "wake-idle finite_ms={:.3} host_returns={finite_counts:?}",
            finite_elapsed.as_secs_f64() * 1_000.0
        );

        let infinite = Arc::new(WakeEndpoint::new());
        let notifier_endpoint = Arc::clone(&infinite);
        let (handoff_tx, handoff_rx) = mpsc::channel();
        let notifier = thread::spawn(move || {
            handoff_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            thread::sleep(Duration::from_millis(250));
            notifier_endpoint.notify();
        });
        reset_wait_return_counts();
        WAKE_WAIT_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || handoff_tx.send(()).unwrap()));
        });
        let infinite_started = Instant::now();
        infinite.wait(infinite.observe(), None);
        let infinite_elapsed = infinite_started.elapsed();
        WAKE_WAIT_TEST_HOOK.with(|hook| drop(hook.borrow_mut().take()));
        notifier.join().unwrap();
        let infinite_counts = wait_return_counts();
        assert_eq!(infinite_counts.notified, 1);
        assert_eq!(infinite_counts.deadline, 0);
        eprintln!(
            "wake-idle infinite_ms={:.3} host_returns={infinite_counts:?}",
            infinite_elapsed.as_secs_f64() * 1_000.0
        );
    }

    #[test]
    fn endpoint_wait_return_counts_distinguish_deadline_notification_and_close() {
        let endpoint = Arc::new(WakeEndpoint::new());
        reset_wait_return_counts();
        let deadline = Instant::now() + Duration::from_millis(10);
        endpoint.wait(endpoint.observe(), Some(deadline));
        assert_eq!(
            wait_return_counts(),
            WakeWaitReturnCounts {
                deadline: 1,
                ..WakeWaitReturnCounts::default()
            }
        );

        for close in [false, true] {
            let endpoint = Arc::new(WakeEndpoint::new());
            let waiter_endpoint = Arc::clone(&endpoint);
            let (handoff_tx, handoff_rx) = mpsc::channel();
            let (counts_tx, counts_rx) = mpsc::channel();
            let waiter = thread::spawn(move || {
                reset_wait_return_counts();
                WAKE_WAIT_TEST_HOOK.with(|hook| {
                    *hook.borrow_mut() = Some(Box::new(move || handoff_tx.send(()).unwrap()));
                });
                let observed = waiter_endpoint.observe();
                waiter_endpoint.wait(observed, None);
                WAKE_WAIT_TEST_HOOK.with(|hook| drop(hook.borrow_mut().take()));
                counts_tx.send(wait_return_counts()).unwrap();
            });
            handoff_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if close {
                endpoint.close();
            } else {
                endpoint.notify();
            }
            let counts = counts_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            waiter.join().unwrap();
            assert_eq!(
                counts,
                if close {
                    WakeWaitReturnCounts {
                        closed: 1,
                        ..WakeWaitReturnCounts::default()
                    }
                } else {
                    WakeWaitReturnCounts {
                        notified: 1,
                        ..WakeWaitReturnCounts::default()
                    }
                }
            );
        }
    }

    #[test]
    fn publication_without_subscribers_does_not_take_the_source_lock() {
        let source = Arc::new(WakeSource::default());
        let state = lock(&source.state);
        let publisher_source = Arc::clone(&source);
        let (sent, received) = mpsc::channel();
        let publisher = thread::spawn(move || {
            publisher_source.notify();
            sent.send(()).unwrap();
        });

        received
            .recv_timeout(Duration::from_secs(5))
            .expect("empty source publication must not lock its registry");
        drop(state);
        publisher.join().unwrap();
    }
}
