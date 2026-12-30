//! Cross-arena finalizer handoff. Entries remain rooted until execution finishes.
use crate::wake::{WakeEndpoint, WakeSource, WakeSubscription};
use dotnet_utils::{
    ArenaId,
    sync::{Arc, Mutex},
};
use dotnet_value::object::{ObjectPtr, ObjectRef};
use gc_arena::{Gc, collect::Trace};
use std::collections::VecDeque;

#[derive(Default)]
pub(crate) struct Finalizers {
    state: Mutex<State>,
    wake_source: Arc<WakeSource>,
}

#[derive(Default)]
struct State {
    pending: VecDeque<ObjectPtr>,
    enqueued: u64,
    completed: u64,
    active: Option<ObjectPtr>,
    registrations: Vec<(ObjectPtr, bool)>,
}

impl Finalizers {
    pub(crate) fn subscribe_wake(&self, endpoint: &Arc<WakeEndpoint>) -> WakeSubscription {
        self.wake_source.subscribe(endpoint)
    }

    pub(crate) fn enqueue(&self, object: ObjectRef<'_>) {
        {
            let mut state = self.state.lock();
            state.enqueued = state
                .enqueued
                .checked_add(1)
                .expect("finalizer generation overflow");
            state
                .pending
                .push_back(object.as_ptr().expect("finalizer object"));
        }
        self.wake_source.notify();
    }

    pub(crate) fn is_pending(&self) -> bool {
        let state = self.state.lock();
        state.active.is_some() || !state.pending.is_empty()
    }

    // FIFO claim order makes completed a contiguous prefix of enqueue generations.
    pub(crate) fn snapshot(&self) -> u64 {
        self.state.lock().enqueued
    }

    pub(crate) fn completed(&self, generation: u64) -> bool {
        self.state.lock().completed >= generation
    }

    pub(crate) fn claim(&self) -> Option<ObjectPtr> {
        let mut state = self.state.lock();
        debug_assert!(state.active.is_none());
        let object = state.pending.pop_front()?;
        state.active = Some(object);
        Some(object)
    }

    pub(crate) fn complete(&self) {
        let completed = {
            let mut state = self.state.lock();
            if state.active.take().is_some() {
                state.completed += 1;
                true
            } else {
                false
            }
        };
        if completed {
            self.wake_source.notify();
        }
    }

    pub(crate) fn set_registered(&self, object: ObjectRef<'_>, registered: bool) {
        let ptr = object.as_ptr().expect("finalizer object");
        let mut state = self.state.lock();
        state.registrations.push((ptr, registered));
    }

    /// Drain the weak registrations of `owner`'s objects on its finalization pass, before sweep.
    pub(crate) fn take_registrations(&self, owner: ArenaId) -> Vec<(ObjectPtr, bool)> {
        let mut state = self.state.lock();
        let mut result = Vec::new();
        state.registrations.retain(|(ptr, registered)| {
            if ptr.owner_id() == owner {
                result.push((*ptr, *registered));
                false
            } else {
                true
            }
        });
        result
    }

    /// Traces the queued and active objects of the arena `owner`. The collector's final root
    /// barrier sees publications made during incremental marking, as for the shared reflection
    /// registry. Registrations are weak and are consumed before the owner's sweep.
    ///
    /// # Safety
    /// `cc` must be tracing the arena `owner`, and no mutator may run.
    pub(crate) unsafe fn trace<'gc, Tr: Trace<'gc>>(&self, owner: ArenaId, cc: &mut Tr) {
        let state = self.state.lock();
        for ptr in state.pending.iter().chain(state.active.iter()) {
            if ptr.owner_id() == owner {
                // SAFETY: F1.FinalizerPublication — STW keeps the owner alive and the handle stays within tracing.
                cc.trace(&ObjectRef(Some(unsafe {
                    Gc::from_ptr(ptr.as_ptr().cast())
                })));
            }
        }
    }
}
