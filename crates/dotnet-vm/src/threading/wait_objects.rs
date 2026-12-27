//! VM-owned unnamed wait objects: events, mutexes and semaphores.
//!
//! Every object keeps a queue of waiters under its own lock. A signal grants queued waiters in
//! arrival order, and a waiter that is dropped after a grant it never observed returns the grant
//! to the object. Wait-any is one registration per object; wait-all acquires nothing until every
//! object is available, so it probes all of them under their locks instead of queueing.
//!
//! Mutex ownership is not released when its owning thread exits, so abandoned mutexes are not
//! reported.

use crate::wake::{WakeEndpoint, WakeSource, WakeSubscription};
use dotnet_utils::ArenaId;
#[cfg(feature = "multithreading")]
pub(crate) use dotnet_utils::sync::Arc as EventRef;
use dotnet_utils::sync::{Arc, Mutex};
use dotnet_vm_ops::effects::{WaitObjectSpec, WaitSignal, WaitSignalError};
#[cfg(not(feature = "multithreading"))]
pub(crate) use std::rc::Rc as EventRef;
use std::{collections::VecDeque, time::Instant};

#[cfg(all(test, feature = "multithreading"))]
type EventSetTestHook = Box<dyn FnMut(Instant)>;

#[cfg(all(test, feature = "multithreading"))]
thread_local! {
    pub(crate) static EVENT_SET_TEST_HOOK: std::cell::RefCell<Option<EventSetTestHook>> =
        std::cell::RefCell::new(None);
}

#[derive(Default)]
pub(crate) struct WaitObjects {
    objects: Mutex<Vec<EventRef<WaitObject>>>,
}

impl WaitObjects {
    /// `thread` becomes the owner of a mutex created as initially owned.
    pub(crate) fn create(&self, spec: WaitObjectSpec, thread: ArenaId) -> Option<isize> {
        let availability = match spec {
            WaitObjectSpec::Event {
                manual: true,
                signaled,
            } => Availability::ManualEvent { signaled },
            WaitObjectSpec::Event {
                manual: false,
                signaled,
            } => Availability::AutoEvent { signaled },
            WaitObjectSpec::Mutex { owned } => Availability::Mutex {
                owner: owned.then_some(Owner {
                    thread,
                    recursion: 1,
                }),
            },
            WaitObjectSpec::Semaphore { initial, maximum } => Availability::Semaphore {
                count: initial,
                maximum,
            },
        };
        let mut objects = self.objects.lock();
        let id = isize::try_from(objects.len()).ok()?.checked_add(1)?;
        objects.push(EventRef::new(WaitObject {
            state: Mutex::new(State {
                availability,
                next: 0,
                waiters: VecDeque::new(),
            }),
            wake_source: Arc::new(WakeSource::default()),
        }));
        Some(id)
    }

    #[cfg(test)]
    pub(crate) fn create_event(&self, manual: bool, signaled: bool) -> Option<isize> {
        self.create(WaitObjectSpec::Event { manual, signaled }, ArenaId::new(0))
    }

    pub(crate) fn get(&self, id: isize) -> Option<EventRef<WaitObject>> {
        let index = usize::try_from(id).ok()?.checked_sub(1)?;
        self.objects.lock().get(index).cloned()
    }
}

#[derive(Clone, Copy)]
struct Owner {
    thread: ArenaId,
    recursion: u32,
}

/// What a wait consumes from each kind of object.
enum Availability {
    /// Stays signaled until reset; every waiter is released.
    ManualEvent {
        signaled: bool,
    },
    /// One waiter consumes the signal.
    AutoEvent {
        signaled: bool,
    },
    /// Owned by one thread, which may acquire it again.
    Mutex {
        owner: Option<Owner>,
    },
    Semaphore {
        count: i32,
        maximum: i32,
    },
}

impl Availability {
    fn can_acquire(&self, thread: ArenaId) -> bool {
        match self {
            Self::ManualEvent { signaled } | Self::AutoEvent { signaled } => *signaled,
            Self::Mutex { owner } => owner.is_none_or(|o| o.thread == thread),
            Self::Semaphore { count, .. } => *count > 0,
        }
    }

    fn try_acquire(&mut self, thread: ArenaId) -> bool {
        if !self.can_acquire(thread) {
            return false;
        }
        match self {
            Self::ManualEvent { .. } => {}
            Self::AutoEvent { signaled } => *signaled = false,
            Self::Mutex { owner } => {
                let recursion = owner.map_or(0, |o| o.recursion);
                *owner = Some(Owner {
                    thread,
                    recursion: recursion.checked_add(1).expect("mutex recursion overflow"),
                });
            }
            Self::Semaphore { count, .. } => *count -= 1,
        }
        true
    }

    /// Undo an acquisition whose waiter never observed it. Returns whether the object changed.
    fn restore(&mut self, thread: ArenaId) -> bool {
        match self {
            Self::ManualEvent { .. } => false,
            Self::AutoEvent { signaled } => {
                *signaled = true;
                true
            }
            Self::Mutex { .. } => self.release_mutex(thread).is_ok(),
            Self::Semaphore { count, .. } => {
                *count += 1;
                true
            }
        }
    }

    fn release_mutex(&mut self, thread: ArenaId) -> Result<(), WaitSignalError> {
        let Self::Mutex { owner } = self else {
            return Err(WaitSignalError::WrongKind);
        };
        match owner {
            Some(held) if held.thread == thread => {
                held.recursion -= 1;
                if held.recursion == 0 {
                    *owner = None;
                }
                Ok(())
            }
            _ => Err(WaitSignalError::NotOwner),
        }
    }

    fn release_semaphore(&mut self, release: i32) -> Result<i32, WaitSignalError> {
        let Self::Semaphore { count, maximum } = self else {
            return Err(WaitSignalError::WrongKind);
        };
        if release < 1 || *count > *maximum - release {
            return Err(WaitSignalError::SemaphoreFull);
        }
        let previous = *count;
        *count += release;
        Ok(previous)
    }

    fn set_event(&mut self, value: bool) -> Result<(), WaitSignalError> {
        match self {
            Self::ManualEvent { signaled } | Self::AutoEvent { signaled } => {
                *signaled = value;
                Ok(())
            }
            _ => Err(WaitSignalError::WrongKind),
        }
    }
}

struct Waiter {
    id: u64,
    thread: ArenaId,
    deadline: Option<Instant>,
    result: Option<bool>,
}
struct State {
    availability: Availability,
    next: u64,
    waiters: VecDeque<Waiter>,
}
impl State {
    // INVARIANT: F6.EventWaitRegistration — callers hold the object lock across expiration and signal selection.
    fn expire_waiters(&mut self, now: Instant) {
        for waiter in &mut self.waiters {
            if waiter.result.is_none() && waiter.deadline.is_some_and(|d| now >= d) {
                waiter.result = Some(false);
            }
        }
    }

    /// Grant pending waiters in arrival order for as long as the object stays available.
    fn grant_waiters(&mut self) {
        for waiter in &mut self.waiters {
            if waiter.result.is_none() && self.availability.try_acquire(waiter.thread) {
                waiter.result = Some(true);
            }
        }
    }
}
pub(crate) struct WaitObject {
    state: Mutex<State>,
    wake_source: Arc<WakeSource>,
}
impl WaitObject {
    /// Apply `signal` on behalf of `thread` and release the waiters it makes runnable.
    /// Returns a semaphore's previous count, and zero for the other kinds.
    pub(crate) fn signal(
        &self,
        signal: WaitSignal,
        thread: ArenaId,
    ) -> Result<i32, WaitSignalError> {
        let mut state = self.state.lock();
        let previous = match signal {
            WaitSignal::ResetEvent => return state.availability.set_event(false).map(|()| 0),
            WaitSignal::SetEvent => state.availability.set_event(true).map(|()| 0),
            WaitSignal::ReleaseMutex => state.availability.release_mutex(thread).map(|()| 0),
            WaitSignal::ReleaseSemaphore(count) => state.availability.release_semaphore(count),
            WaitSignal::ForSignalAndWait => match state.availability {
                Availability::ManualEvent { .. } | Availability::AutoEvent { .. } => {
                    state.availability.set_event(true).map(|()| 0)
                }
                Availability::Mutex { .. } => state.availability.release_mutex(thread).map(|()| 0),
                Availability::Semaphore { .. } => state.availability.release_semaphore(1),
            },
        }?;
        state.expire_waiters(Instant::now());
        state.grant_waiters();
        drop(state);
        #[cfg(all(test, feature = "multithreading"))]
        EVENT_SET_TEST_HOOK.with(|hook| {
            if let Some(callback) = hook.borrow_mut().as_mut() {
                callback(Instant::now());
            }
        });
        self.wake_source.notify();
        Ok(previous)
    }

    #[cfg(test)]
    pub(crate) fn set(&self) {
        self.signal(WaitSignal::SetEvent, ArenaId::new(0))
            .expect("event");
    }
    #[cfg(test)]
    pub(crate) fn reset(&self) {
        self.signal(WaitSignal::ResetEvent, ArenaId::new(0))
            .expect("event");
    }

    #[cfg(test)]
    pub(crate) fn wake_subscriber_count(&self) -> usize {
        self.wake_source.subscriber_count()
    }
    // INVARIANT: F6.EventWaitRegistration — the state lock publishes a unique registration and acquires an available object atomically.
    pub(crate) fn begin(
        self: &EventRef<Self>,
        thread: ArenaId,
        deadline: Option<Instant>,
    ) -> Registration {
        let mut state = self.state.lock();
        let id = state.next;
        state.next = state
            .next
            .checked_add(1)
            .expect("wait object waiter IDs exhausted");
        let result = if state.availability.try_acquire(thread) {
            Some(true)
        } else if deadline.is_some_and(|d| Instant::now() >= d) {
            Some(false)
        } else {
            None
        };
        state.waiters.push_back(Waiter {
            id,
            thread,
            deadline,
            result,
        });
        Registration {
            object: self.clone(),
            id: Some(id),
            thread,
            granted_at_registration: result == Some(true),
        }
    }
    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) fn notify_spurious(&self) {
        self.wake_source.notify();
    }
    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) fn expire_waiters_for_test(&self) {
        let mut state = self.state.lock();
        for waiter in &mut state.waiters {
            if waiter.deadline.is_some() {
                waiter.deadline = Some(Instant::now() - std::time::Duration::from_secs(1));
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn waiter_count(&self) -> usize {
        self.state.lock().waiters.len()
    }
}

/// One queued waiter on one object.
pub(crate) struct Registration {
    object: EventRef<WaitObject>,
    id: Option<u64>,
    thread: ArenaId,
    granted_at_registration: bool,
}
impl Registration {
    pub(crate) fn poll(&mut self) -> Option<bool> {
        let mut state = self.object.state.lock();
        let id = self.id.expect("live wait object waiter");
        let index = state
            .waiters
            .iter()
            .position(|w| w.id == id)
            .expect("live wait object waiter");
        let waiter = &mut state.waiters[index];
        if waiter.result.is_none() && waiter.deadline.is_some_and(|d| Instant::now() >= d) {
            waiter.result = Some(false);
        }
        let result = waiter.result;
        if result.is_some() {
            state.waiters.remove(index);
            self.id = None;
        }
        result
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let mut state = self.object.state.lock();
        let mut handed_off = false;
        if let Some(index) = state.waiters.iter().position(|w| w.id == id) {
            let granted = state
                .waiters
                .remove(index)
                .is_some_and(|w| w.result == Some(true));
            if granted && state.availability.restore(self.thread) {
                state.expire_waiters(Instant::now());
                state.grant_waiters();
                handed_off = true;
            }
        }
        drop(state);
        if handed_off {
            self.object.wake_source.notify();
        }
    }
}

enum Mode {
    /// One registration per object, in handle order. An entry is `None` once it has expired.
    Any(Vec<Option<Registration>>),
    /// Distinct objects in lock order, acquired together or not at all.
    All {
        objects: Vec<EventRef<WaitObject>>,
        thread: ArenaId,
    },
}

/// A wait on one or more objects, owned by the pending native activation.
pub(crate) struct ObjectWait {
    mode: Mode,
    sources: Vec<Arc<WakeSource>>,
    pub(crate) deadline: Option<Instant>,
}
impl ObjectWait {
    /// Register on each object in order, stopping at the first that is granted immediately so a
    /// later object is not acquired only to be handed back.
    pub(crate) fn any(
        objects: &[EventRef<WaitObject>],
        thread: ArenaId,
        deadline: Option<Instant>,
    ) -> Self {
        let mut registrations = Vec::with_capacity(objects.len());
        for object in objects {
            let registration = object.begin(thread, deadline);
            let granted = registration.granted_at_registration;
            registrations.push(Some(registration));
            if granted {
                break;
            }
        }
        Self {
            mode: Mode::Any(registrations),
            sources: objects.iter().map(|o| o.wake_source.clone()).collect(),
            deadline,
        }
    }

    pub(crate) fn all(
        mut objects: Vec<EventRef<WaitObject>>,
        thread: ArenaId,
        deadline: Option<Instant>,
    ) -> Self {
        objects.sort_by_key(|object| EventRef::as_ptr(object) as usize);
        objects.dedup_by_key(|object| EventRef::as_ptr(object) as usize);
        Self {
            sources: objects.iter().map(|o| o.wake_source.clone()).collect(),
            mode: Mode::All { objects, thread },
            deadline,
        }
    }

    /// `Some(Some(index))` once satisfied (the granted handle for wait-any, zero for wait-all),
    /// `Some(None)` on timeout. Must not be called again after it returns `Some`.
    pub(crate) fn poll(&mut self) -> Option<Option<usize>> {
        match &mut self.mode {
            Mode::Any(registrations) => {
                let mut expired = false;
                let mut granted = None;
                for (index, slot) in registrations.iter_mut().enumerate() {
                    let Some(registration) = slot else {
                        expired = true;
                        continue;
                    };
                    match registration.poll() {
                        Some(true) => {
                            granted = Some(index);
                            break;
                        }
                        Some(false) => {
                            *slot = None;
                            expired = true;
                        }
                        None => {}
                    }
                }
                if granted.is_some() || expired {
                    // Dropping the rest returns any grant that raced with this one.
                    registrations.clear();
                    return Some(granted);
                }
                None
            }
            Mode::All { objects, thread } => {
                // Sorted, deduplicated objects give every wait-all the same lock order.
                let mut states: Vec<_> = objects.iter().map(|o| o.state.lock()).collect();
                if states.iter().all(|s| s.availability.can_acquire(*thread)) {
                    for state in &mut states {
                        state.availability.try_acquire(*thread);
                    }
                    Some(Some(0))
                } else if self.deadline.is_some_and(|d| Instant::now() >= d) {
                    Some(None)
                } else {
                    None
                }
            }
        }
    }

    pub(crate) fn subscribe_wake(&self, endpoint: &Arc<WakeEndpoint>) -> Vec<WakeSubscription> {
        self.sources
            .iter()
            .map(|source| source.subscribe(endpoint))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const T: ArenaId = ArenaId::new(1);
    const U: ArenaId = ArenaId::new(2);

    #[test]
    fn auto_reset_cancellation_handoff_notifies_source_subscribers() {
        let registry = WaitObjects::default();
        let event = registry
            .get(registry.create_event(false, false).unwrap())
            .unwrap();
        let endpoint = Arc::new(WakeEndpoint::new());
        let _subscription = event.wake_source.subscribe(&endpoint);
        let cancelled = event.begin(T, None);
        let mut successor = event.begin(T, None);
        let observed = endpoint.observe();

        event.set();
        assert_ne!(endpoint.observe(), observed);
        let after_grant = endpoint.observe();
        drop(cancelled);
        assert_ne!(endpoint.observe(), after_grant);
        assert_eq!(successor.poll(), Some(true));
        assert_eq!(event.wake_subscriber_count(), 1);
    }

    #[test]
    fn event_grants_deadlines_and_cancellation_are_serialized() {
        let registry = WaitObjects::default();
        let auto_id = registry.create_event(false, true).unwrap();
        let auto = registry.get(auto_id).unwrap();
        assert_eq!(auto.begin(T, None).poll(), Some(true));
        let mut expired = auto.begin(T, Some(Instant::now() - Duration::from_secs(1)));
        let mut live = auto.begin(T, None);
        auto.set();
        assert_eq!(expired.poll(), Some(false));
        assert_eq!(live.poll(), Some(true));
        let mut granted = auto.begin(T, Some(Instant::now() + Duration::from_secs(60)));
        auto.set();
        auto.reset();
        // A grant remains valid even if the clock advances and reset follows it.
        auto.state
            .lock()
            .waiters
            .iter_mut()
            .find(|w| Some(w.id) == granted.id)
            .unwrap()
            .deadline = Some(Instant::now() - Duration::from_secs(1));
        assert_eq!(granted.poll(), Some(true));
        drop(auto.begin(T, None));
        let cancelled = auto.begin(T, None);
        let mut successor = auto.begin(T, None);
        auto.set();
        drop(cancelled);
        assert_eq!(successor.poll(), Some(true));
        auto.set();
        assert_eq!(auto.begin(T, None).poll(), Some(true));
        assert_eq!(auto.begin(T, Some(Instant::now())).poll(), Some(false));
        let manual = registry
            .get(registry.create_event(true, false).unwrap())
            .unwrap();
        let mut a = manual.begin(T, None);
        let mut b = manual.begin(T, None);
        manual.set();
        manual.reset();
        assert_eq!(a.poll(), Some(true));
        assert_eq!(b.poll(), Some(true));
        assert_eq!(manual.begin(T, Some(Instant::now())).poll(), Some(false));
        assert!(registry.get(0).is_none());
        assert!(registry.get(-1).is_none());
    }

    fn object(
        registry: &WaitObjects,
        spec: WaitObjectSpec,
        thread: ArenaId,
    ) -> EventRef<WaitObject> {
        registry
            .get(registry.create(spec, thread).unwrap())
            .unwrap()
    }

    #[test]
    fn mutex_is_recursive_and_owner_checked() {
        let registry = WaitObjects::default();
        let mutex = object(&registry, WaitObjectSpec::Mutex { owned: true }, T);
        assert_eq!(mutex.begin(T, None).poll(), Some(true));
        let mut blocked = mutex.begin(U, None);
        assert_eq!(blocked.poll(), None);
        assert_eq!(
            mutex.signal(WaitSignal::ReleaseMutex, U),
            Err(WaitSignalError::NotOwner)
        );
        mutex.signal(WaitSignal::ReleaseMutex, T).unwrap();
        assert_eq!(blocked.poll(), None);
        mutex.signal(WaitSignal::ReleaseMutex, T).unwrap();
        assert_eq!(blocked.poll(), Some(true));
        assert_eq!(
            mutex.signal(WaitSignal::ReleaseMutex, T),
            Err(WaitSignalError::NotOwner)
        );
        assert_eq!(
            mutex.signal(WaitSignal::SetEvent, U),
            Err(WaitSignalError::WrongKind)
        );
        // A grant that is cancelled unobserved releases the mutex for the next waiter.
        let cancelled = mutex.begin(T, None);
        let mut successor = mutex.begin(T, None);
        mutex.signal(WaitSignal::ReleaseMutex, U).unwrap();
        drop(cancelled);
        assert_eq!(successor.poll(), Some(true));
    }

    #[test]
    fn semaphore_counts_and_reports_overflow() {
        let registry = WaitObjects::default();
        let semaphore = object(
            &registry,
            WaitObjectSpec::Semaphore {
                initial: 1,
                maximum: 2,
            },
            T,
        );
        assert_eq!(semaphore.begin(T, None).poll(), Some(true));
        let mut first = semaphore.begin(T, None);
        let mut second = semaphore.begin(U, None);
        let mut third = semaphore.begin(U, None);
        assert_eq!(semaphore.signal(WaitSignal::ReleaseSemaphore(2), T), Ok(0));
        assert_eq!(first.poll(), Some(true));
        assert_eq!(second.poll(), Some(true));
        assert_eq!(third.poll(), None);
        drop(third);
        assert_eq!(semaphore.signal(WaitSignal::ReleaseSemaphore(1), T), Ok(0));
        assert_eq!(
            semaphore.signal(WaitSignal::ReleaseSemaphore(2), T),
            Err(WaitSignalError::SemaphoreFull)
        );
        assert_eq!(semaphore.signal(WaitSignal::ForSignalAndWait, T), Ok(1));
        assert_eq!(
            semaphore.signal(WaitSignal::ForSignalAndWait, T),
            Err(WaitSignalError::SemaphoreFull)
        );
    }

    #[test]
    fn wait_any_takes_the_lowest_ready_object_and_returns_the_rest() {
        let registry = WaitObjects::default();
        let event = |signaled| {
            object(
                &registry,
                WaitObjectSpec::Event {
                    manual: false,
                    signaled,
                },
                T,
            )
        };
        let (a, b, c) = (event(false), event(true), event(true));
        let objects = [a.clone(), b.clone(), c.clone()];
        assert_eq!(ObjectWait::any(&objects, T, None).poll(), Some(Some(1)));
        // The object after the granted one was never consumed.
        assert_eq!(c.begin(T, Some(Instant::now())).poll(), Some(true));
        assert_eq!(a.waiter_count(), 0);

        let mut pending = ObjectWait::any(&objects, T, None);
        assert_eq!(pending.poll(), None);
        c.set();
        a.set();
        assert_eq!(pending.poll(), Some(Some(0)));
        // The grant on `c` that lost to `a` went back to the event.
        assert_eq!(c.begin(T, Some(Instant::now())).poll(), Some(true));

        let mut timed = ObjectWait::any(&objects, T, Some(Instant::now() - Duration::from_secs(1)));
        assert_eq!(timed.poll(), Some(None));
        drop(timed);
        assert_eq!(a.waiter_count() + b.waiter_count() + c.waiter_count(), 0);
    }

    #[test]
    fn wait_all_acquires_nothing_until_every_object_is_available() {
        let registry = WaitObjects::default();
        let event = object(
            &registry,
            WaitObjectSpec::Event {
                manual: false,
                signaled: true,
            },
            T,
        );
        let mutex = object(&registry, WaitObjectSpec::Mutex { owned: true }, U);
        let mut wait = ObjectWait::all(vec![event.clone(), mutex.clone(), event.clone()], T, None);
        assert_eq!(wait.poll(), None);
        // The signaled event was left alone while the mutex was held elsewhere.
        assert_eq!(event.begin(U, Some(Instant::now())).poll(), Some(true));
        mutex.signal(WaitSignal::ReleaseMutex, U).unwrap();
        assert_eq!(wait.poll(), None);
        event.set();
        assert_eq!(wait.poll(), Some(Some(0)));
        assert_eq!(event.begin(U, Some(Instant::now())).poll(), Some(false));
        mutex.signal(WaitSignal::ReleaseMutex, T).unwrap();
        let mut timed = ObjectWait::all(
            vec![event],
            T,
            Some(Instant::now() - Duration::from_secs(1)),
        );
        assert_eq!(timed.poll(), Some(None));
    }
}
