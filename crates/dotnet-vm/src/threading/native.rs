//! Threads in native code, and collectors that use their arenas.
//!
//! A thread in native code cannot reach a safe point, so it lends its arena: [`OwnThread::enter`]
//! puts it in the thread's registry entry. A collector takes it from there for the length of its
//! stop ([`HeldArenas`]), and [`OwnThread::leave`] waits until the collector has put it back.
//!
//! The end of the VM does not wait for native code. It abandons the thread
//! ([`NativeCaller::abandon`]), which then parks for good in [`OwnThread::leave`]. The arena stays
//! in the registry entry, where a later collector still finds it.
use super::{ThreadManager, ThreadState, basic::ManagedThread, workers::NativeCaller};
use crate::stack::GCArena;
use dotnet_runtime_memory::flush_write_barrier_buffer;
use dotnet_utils::{
    ArenaId,
    gc::has_active_thread_safe_write_guard,
    sync::{Arc, Ordering},
};
use std::{
    cell::UnsafeCell, collections::HashMap, fmt, marker::PhantomData, mem::ManuallyDrop, rc::Rc,
    thread,
};

#[cfg(test)]
thread_local! {
    /// Runs once when this thread first waits for a collector to put its arena back.
    pub(crate) static HELD_WAIT_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    /// Runs once when this thread finds that it was abandoned, before it parks for good.
    pub(crate) static ABANDONED_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Where a thread in native code keeps its arena. Empty unless the thread is `Native` or
/// `NativeAbandoned`.
///
/// Dropping it leaks an arena that is still inside: nothing shows that its leases have drained
/// (`F1.ExecutorArenaRetained`).
#[derive(Default)]
pub(super) struct LentArena(UnsafeCell<Option<ManuallyDrop<Box<GCArena>>>>);

// SAFETY: F1.LentArenaExclusive — the cell is accessed only by the thread that made the last
// transition of `ManagedThread::state`, not counting its abandonment, and each transition
// publishes what its maker wrote.
unsafe impl Send for LentArena {}
// SAFETY: F1.LentArenaExclusive — as above.
unsafe impl Sync for LentArena {}

impl fmt::Debug for LentArena {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LentArena")
    }
}

impl LentArena {
    /// # Safety
    /// The caller made the last transition of the thread this cell belongs to, not counting its
    /// abandonment.
    unsafe fn put(&self, arena: Box<GCArena>) {
        // SAFETY: F1.LentArenaExclusive — required of the caller.
        let slot = unsafe { &mut *self.0.get() };
        debug_assert!(slot.is_none(), "the thread has already lent its arena");
        *slot = Some(ManuallyDrop::new(arena));
    }

    /// # Safety
    /// The caller made the last transition of the thread this cell belongs to, not counting its
    /// abandonment.
    unsafe fn take(&self) -> Box<GCArena> {
        // SAFETY: F1.LentArenaExclusive — required of the caller.
        let slot = unsafe { &mut *self.0.get() };
        ManuallyDrop::into_inner(
            slot.take()
                .expect("a thread in native code lends its arena"),
        )
    }
}

impl ManagedThread {
    fn transition(&self, from: ThreadState, to: ThreadState) -> bool {
        self.state
            .compare_exchange(from as u64, to as u64, Ordering::SeqCst, Ordering::Acquire)
            .is_ok()
    }

    /// Makes the transition that `next` gives for the current state, if it gives one.
    fn advance(&self, next: impl Fn(ThreadState) -> Option<ThreadState>) -> bool {
        self.state
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                let state = ThreadState::try_from(state).ok()?;
                next(state).map(|next| next as u64)
            })
            .is_ok()
    }

    /// `Native → NativeHeld` or `NativeAbandoned → AbandonedHeld`, if the thread is in native code.
    fn hold(self: &Arc<Self>) -> Option<HeldArena> {
        self.advance(|state| match state {
            ThreadState::Native => Some(ThreadState::NativeHeld),
            ThreadState::NativeAbandoned => Some(ThreadState::AbandonedHeld),
            _ => None,
        })
        .then(|| HeldArena {
            // SAFETY: F1.LentArenaExclusive — this thread made the transition to a held state.
            arena: ManuallyDrop::new(unsafe { self.lent.take() }),
            thread: Arc::clone(self),
        })
    }

    pub(super) fn is_abandoned(&self) -> bool {
        matches!(
            self.get_state(),
            Ok(ThreadState::NativeAbandoned | ThreadState::AbandonedHeld)
        )
    }
}

impl NativeCaller for ManagedThread {
    /// `Native → NativeAbandoned` or `NativeHeld → AbandonedHeld`. Neither touches the arena: it
    /// stays where it is, or with the collector until that puts it back.
    fn abandon(&self) -> bool {
        self.advance(|state| match state {
            ThreadState::Native => Some(ThreadState::NativeAbandoned),
            ThreadState::NativeHeld => Some(ThreadState::AbandonedHeld),
            _ => None,
        })
    }
}

/// The registry entry of the current thread. Only its holder enters and leaves native code.
pub(crate) struct OwnThread {
    manager: Arc<ThreadManager>,
    thread: Arc<ManagedThread>,
    _affinity: PhantomData<Rc<()>>,
}

impl OwnThread {
    pub(crate) fn new(manager: &Arc<ThreadManager>, managed_id: ArenaId) -> Self {
        let thread = manager
            .threads
            .lock()
            .get(&managed_id)
            .cloned()
            .expect("the current thread is registered");
        assert_eq!(
            thread.os_thread.id(),
            thread::current().id(),
            "a thread enters native code only for itself"
        );
        Self {
            manager: Arc::clone(manager),
            thread,
            _affinity: PhantomData,
        }
    }

    /// What the end of the VM needs to abandon this thread.
    pub(crate) fn native_caller(&self) -> Arc<dyn NativeCaller> {
        Arc::<ManagedThread>::clone(&self.thread)
    }

    /// `Running → Native`. From here on a stop does not wait for this thread, and a collector may
    /// use `arena`.
    pub(crate) fn enter(&self, arena: Box<GCArena>) {
        assert_eq!(self.thread.get_state(), Ok(ThreadState::Running));
        debug_assert!(
            !has_active_thread_safe_write_guard(),
            "a collector could not trace the locked object"
        );
        // As in `safe_point`: deferred entries must be visible before the thread counts as stopped.
        flush_write_barrier_buffer();
        // SAFETY: F1.LentArenaExclusive — the thread is `Running`, and only it can change that.
        unsafe { self.thread.lent.put(arena) };
        // This store and the collector's store of the stop request are both sequentially
        // consistent. Either the check below sees the request, or the collector sees `Native`.
        self.thread
            .state
            .store(ThreadState::Native as u64, Ordering::SeqCst);
        self.manager.notify_collector_of_native_thread();
    }

    /// `Native → Running`. Waits while a collector holds the arena, and never returns if the VM
    /// ended during the call.
    pub(crate) fn leave(&self) -> Box<GCArena> {
        while !self
            .thread
            .transition(ThreadState::Native, ThreadState::Running)
        {
            if self.thread.is_abandoned() {
                park_for_good();
            }
            self.wait_until_released();
        }
        // SAFETY: F1.LentArenaExclusive — this thread made the transition to `Running`.
        unsafe { self.thread.lent.take() }
    }

    #[cold]
    fn wait_until_released(&self) {
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::GcSafepoint,
            dotnet_profiler::Detail::NONE,
        );
        #[cfg(test)]
        if let Some(hook) = HELD_WAIT_TEST_HOOK.take() {
            hook();
        }
        while matches!(
            self.thread.get_state(),
            Ok(ThreadState::NativeHeld | ThreadState::AbandonedHeld)
        ) {
            // `HeldArena::drop` unparks after its transition, so the wake-up cannot be missed.
            thread::park();
        }
    }
}

/// Where an abandoned thread stays until the process exits. It must not return: the frames below
/// own the executor and the buffers of the call, and other parts of the VM may be gone.
#[cold]
fn park_for_good() -> ! {
    #[cfg(test)]
    if let Some(hook) = ABANDONED_TEST_HOOK.take() {
        hook();
    }
    loop {
        thread::park();
    }
}

/// The arena of a thread in `NativeHeld` or `AbandonedHeld`. Dropping it is the transition back to
/// `Native` or `NativeAbandoned`.
struct HeldArena {
    thread: Arc<ManagedThread>,
    arena: ManuallyDrop<Box<GCArena>>,
}

impl Drop for HeldArena {
    fn drop(&mut self) {
        // SAFETY: F1.LentArenaExclusive — the box is moved out once, here.
        let arena = unsafe { ManuallyDrop::take(&mut self.arena) };
        // SAFETY: F1.LentArenaExclusive — `hold` made the transition to a held state. Only this
        // drop ends that; abandoning the thread meanwhile leaves the arena with its holder.
        unsafe { self.thread.lent.put(arena) };
        let released = self.thread.advance(|state| match state {
            ThreadState::NativeHeld => Some(ThreadState::Native),
            ThreadState::AbandonedHeld => Some(ThreadState::NativeAbandoned),
            _ => None,
        });
        debug_assert!(released, "only the holder leaves a held state");
        self.thread.os_thread.unpark();
    }
}

/// The arenas a collector took from threads in native code, for the length of its stop.
#[derive(Default)]
pub(crate) struct HeldArenas(HashMap<ArenaId, HeldArena>);

impl HeldArenas {
    /// Takes the arena of `thread` if that thread is in native code.
    pub(super) fn claim(&mut self, thread: &Arc<ManagedThread>) {
        if let Some(held) = thread.hold() {
            self.0.insert(thread.managed_id, held);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn contains(&self, owner: ArenaId) -> bool {
        self.0.contains_key(&owner)
    }

    pub(crate) fn get_mut(&mut self, owner: ArenaId) -> Option<&mut GCArena> {
        self.0.get_mut(&owner).map(|held| &mut **held.arena)
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (ArenaId, &mut GCArena)> {
        self.0
            .iter_mut()
            .map(|(owner, held)| (*owner, &mut **held.arena))
    }
}
