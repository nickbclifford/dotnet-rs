//! GC/Threading RAII guard conventions.
//!
//! This subsystem intentionally uses three different guard shapes. They are not
//! interchangeable and should not be "normalized" into one style during
//! refactors:
//!
//! 1. **Phantom-typed arm/disarm** (`CommandCompletionGuard<Armed/Disarmed>`;
//!    `ResumeOnPanic<ResumeOnPanicArmed/ResumeOnPanicDisarmed>` in `threading/basic.rs`): use when the
//!    normal path must explicitly transfer/disarm responsibility exactly once.
//!    The type state makes an armed-drop side effect compile-time visible.
//! 2. **Option-wrapped ordered drop** (`GcCycleGuard`): use when one guard owns
//!    multiple resources with a strict panic-safe teardown order. Field
//!    declaration order plus explicit `take()` in `Drop` enforces sequencing
//!    (collection-session cleanup before STW resume).
//! 3. **Inline local struct for sequential cleanup** (`GcFlagGuard` local to
//!    `StopTheWorldGuard::drop`): use when cleanup must run *after* another
//!    operation in the same `drop()` body, including panic unwind from that
//!    operation, by relying on reverse local drop order.
//!
//! Choose the smallest pattern that encodes the required invariant.

#[cfg(feature = "multithreading")]
use crate::stack::GCArena;
#[cfg(feature = "multithreading")]
use crate::{
    sync::{HeldLockLevel, OrderedMutex, OrderedMutexGuard, Ordering, levels},
    threading::{
        StopTheWorldGuard, execute_gc_command, execute_gc_command_for_current_thread,
        native::HeldArenas,
    },
    wake::{WakeEndpoint, WakeSource, WakeSubscription},
};
#[cfg(feature = "multithreading")]
use dotnet_utils::{
    gc::CrossArenaRef,
    sync::{Arc, AtomicBool},
};
#[cfg(feature = "multithreading")]
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    marker::PhantomData,
    mem::ManuallyDrop,
};

#[cfg(all(feature = "multithreading", debug_assertions))]
use std::cell::Cell;

#[cfg(feature = "multithreading")]
pub use dotnet_utils::gc::{
    ALLOCATION_THRESHOLD, ArenaHandle, GCCommand, MarkObjectPointers, MarkPhaseCommand,
    OpaqueObjectPtr, SweepPhaseCommand, clear_tracing_state, get_currently_tracing,
    set_currently_tracing,
};

#[cfg(feature = "multithreading")]
#[derive(Debug, Clone, Copy)]
pub struct ArenaGcPressureMetrics {
    pub collection_trigger_count: u64,
    pub peak_allocation_counter: u64,
}

#[cfg(feature = "multithreading")]
struct CollectionLockRelease<'a> {
    lock: Option<OrderedMutexGuard<'a, levels::CollectionLock, ()>>,
    wake_source: Arc<WakeSource>,
}

#[cfg(feature = "multithreading")]
impl<'a> CollectionLockRelease<'a> {
    fn new(
        lock: OrderedMutexGuard<'a, levels::CollectionLock, ()>,
        wake_source: Arc<WakeSource>,
    ) -> Self {
        Self {
            lock: Some(lock),
            wake_source,
        }
    }

    fn held_level(&self) -> HeldLockLevel<levels::CollectionLock> {
        self.lock
            .as_ref()
            .expect("collection lock release guard is active")
            .held_level()
    }
}

#[cfg(feature = "multithreading")]
impl Drop for CollectionLockRelease<'_> {
    fn drop(&mut self) {
        drop(self.lock.take());
        self.wake_source.notify();
    }
}

#[cfg(feature = "multithreading")]
/// Coordinates stop-the-world collections across multiple thread-local arenas.
pub struct GCCoordinator {
    /// thread_id -> arena metadata
    arenas: OrderedMutex<levels::CoordinatorArenas, HashMap<dotnet_utils::ArenaId, ArenaHandle>>,
    /// Global lock held during collection
    collection_lock: OrderedMutex<levels::CollectionLock, ()>,
    exclusion_wake: Arc<WakeSource>,
    /// Flag indicating if a stop-the-world pause is in progress (shared with arenas)
    stw_in_progress: Arc<AtomicBool>,
    /// Sticky flag set by allocation pressure to accelerate `should_collect`.
    needs_any_collection: Arc<AtomicBool>,
    pub(crate) dependents_changed: AtomicBool,
    /// Cross-arena references found during marking
    cross_arena_refs: OrderedMutex<
        levels::CrossArenaRefs,
        HashMap<dotnet_utils::ArenaId, HashSet<CrossArenaRef>>,
    >,
}

#[cfg(all(feature = "multithreading", debug_assertions))]
thread_local! {
    static COLLECTION_LOCK_DEBUG_DEPTH: Cell<u32> = const { Cell::new(0) };
}

#[cfg(all(feature = "multithreading", debug_assertions))]
fn debug_mark_collection_lock_acquired() {
    COLLECTION_LOCK_DEBUG_DEPTH.with(|depth| depth.set(depth.get() + 1));
}

#[cfg(all(feature = "multithreading", debug_assertions))]
fn debug_mark_collection_lock_released() {
    COLLECTION_LOCK_DEBUG_DEPTH.with(|depth| {
        let current = depth.get();
        assert!(
            current > 0,
            "debug_mark_collection_lock_released: lock-depth underflow"
        );
        depth.set(current - 1);
    });
}

#[cfg(all(feature = "multithreading", debug_assertions))]
pub(crate) fn debug_assert_collection_lock_held(context: &str) {
    COLLECTION_LOCK_DEBUG_DEPTH.with(|depth| {
        debug_assert!(
            depth.get() > 0,
            "{context}: top-level lock order violation: expected GCCoordinator::collection_lock before ThreadManager::gc_coordination",
        );
    });
}

#[cfg(all(feature = "multithreading", debug_assertions))]
struct CollectionLockDebugGuard;

#[cfg(all(feature = "multithreading", debug_assertions))]
impl CollectionLockDebugGuard {
    fn new() -> Self {
        debug_mark_collection_lock_acquired();
        Self
    }
}

#[cfg(all(feature = "multithreading", debug_assertions))]
impl Drop for CollectionLockDebugGuard {
    fn drop(&mut self) {
        debug_mark_collection_lock_released();
    }
}

#[cfg(all(feature = "multithreading", not(debug_assertions)))]
struct CollectionLockDebugGuard;

#[cfg(all(feature = "multithreading", not(debug_assertions)))]
impl CollectionLockDebugGuard {
    fn new() -> Self {
        Self
    }
}

#[cfg(feature = "multithreading")]
impl GCCoordinator {
    pub fn new(stw_in_progress: Arc<AtomicBool>) -> Self {
        Self {
            arenas: OrderedMutex::new(HashMap::new()),
            collection_lock: OrderedMutex::new(()),
            exclusion_wake: Arc::new(WakeSource::default()),
            stw_in_progress,
            needs_any_collection: Arc::new(AtomicBool::new(false)),
            dependents_changed: AtomicBool::new(false),
            cross_arena_refs: OrderedMutex::new(HashMap::new()),
        }
    }

    fn assert_no_pending_commands(
        &self,
        held: HeldLockLevel<levels::CollectionLock>,
        context: &str,
    ) {
        let arenas = self.arenas.lock_after(held);
        for handle in arenas.values() {
            let cmd = handle.current_command().lock_after(arenas.held_level());
            assert!(
                cmd.is_none(),
                "{context}: expected no pending GC command for arena {:?}, found {:?}",
                handle.thread_id(),
                *cmd
            );
        }
    }

    pub(crate) fn bind_collection_pressure_flag(&self, handle: &ArenaHandle) {
        handle.bind_needs_any_collection_flag(Arc::clone(&self.needs_any_collection));
    }

    pub(crate) fn try_exclude_collection<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        let lock = self.collection_lock.try_lock()?;
        let lock = CollectionLockRelease::new(lock, Arc::clone(&self.exclusion_wake));
        let result = f();
        drop(lock);
        Some(result)
    }

    /// If exclusion is busy, subscribe and retry before returning a registration to park with.
    /// A successful probe removes its registration before unlocking so it cannot wake itself
    /// merely by checking a predicate that is still false.
    pub(crate) fn try_exclude_collection_or_subscribe<R>(
        &self,
        endpoint: &Arc<WakeEndpoint>,
        f: impl FnOnce() -> R,
    ) -> Result<R, WakeSubscription> {
        let mut f = Some(f);
        if let Some(result) = self.try_exclude_collection(|| f.take().unwrap()()) {
            return Ok(result);
        }
        let mut subscription = Some(self.exclusion_wake.subscribe(endpoint));
        match self.try_exclude_collection(|| {
            drop(subscription.take());
            f.take().unwrap()()
        }) {
            Some(result) => Ok(result),
            None => Err(subscription.unwrap()),
        }
    }

    /// Register a thread-local arena with the coordinator.
    pub fn register_arena(&self, handle: ArenaHandle) {
        self.bind_collection_pressure_flag(&handle);
        if handle.needs_collection().load(Ordering::Acquire) {
            self.needs_any_collection.store(true, Ordering::Release);
        }

        let mut arenas = self.arenas.lock();
        arenas.insert(handle.thread_id(), handle);
    }

    /// Unregister a thread-local arena.
    pub fn unregister_arena(&self, thread_id: dotnet_utils::ArenaId) {
        let mut arenas = self.arenas.lock();
        if let Some(handle) = arenas.remove(&thread_id) {
            // Signal any threads waiting for this arena to finish a GC command.
            // This is critical if the thread is exiting during a stop-the-world pause.
            let mut cmd = handle.current_command().lock_after(arenas.held_level());
            *cmd = None;
            handle.finish_signal().notify_all();
        }

        if arenas.is_empty() {
            // It is race-free to clear the global pressure hint only when no arenas
            // remain: a partial recompute during unregister could otherwise clobber
            // a concurrent arena's `record_allocation` store(true).
            self.needs_any_collection.store(false, Ordering::Release);
        }
    }

    /// Check if any arena requires collection due to allocation pressure.
    pub fn should_collect(&self) -> bool {
        if !self.needs_any_collection.load(Ordering::Acquire) {
            return false;
        }

        let arenas = self.arenas.lock();
        for handle in arenas.values() {
            if handle.needs_collection().load(Ordering::Acquire) {
                return true;
            }
        }
        false
    }

    /// Enter a collection session by acquiring the coordinator lock and
    /// setting `stw_in_progress`.
    pub fn begin_collection(&self) -> Option<CollectionSession<'_>> {
        let lock = self.collection_lock.try_lock()?;
        let lock = CollectionLockRelease::new(lock, Arc::clone(&self.exclusion_wake));
        self.enter_collecting_state(lock.held_level(), "begin_collection");
        Some(CollectionSession::new(self, lock))
    }

    fn enter_collecting_state(&self, held: HeldLockLevel<levels::CollectionLock>, context: &str) {
        let stw_in_progress = self.stw_in_progress.load(Ordering::Acquire);
        assert!(
            !stw_in_progress,
            "{context}: expected idle coordinator before beginning collection, got stw_in_progress={stw_in_progress}",
        );
        self.assert_no_pending_commands(held, &format!("{context} precondition"));

        self.stw_in_progress.store(true, Ordering::Release);
    }

    fn finish_collection_inner(&self, held: HeldLockLevel<levels::CollectionLock>, context: &str) {
        let stw_in_progress = self.stw_in_progress.load(Ordering::Acquire);
        assert!(
            stw_in_progress,
            "{context}: expected active collection before finishing, got stw_in_progress={stw_in_progress}",
        );
        self.assert_no_pending_commands(held, &format!("{context} precondition"));

        self.stw_in_progress.store(false, Ordering::Release);

        // Reset all collection flags and per-cycle allocation counters.
        {
            let arenas = self.arenas.lock_after(held);
            for handle in arenas.values() {
                handle.needs_collection().store(false, Ordering::Release);
                handle.allocation_counter().store(0, Ordering::Release);
            }
        }
        self.needs_any_collection.store(false, Ordering::Release);

        self.assert_no_pending_commands(held, &format!("{context} postcondition"));
        let stw_in_progress = self.stw_in_progress.load(Ordering::Acquire);
        assert!(
            !stw_in_progress,
            "{context}: expected Idle after finishing, got stw_in_progress={stw_in_progress}",
        );
    }

    /// Get the total allocated size across all arenas.
    pub fn total_allocated(&self) -> usize {
        let arenas = self.arenas.lock();
        arenas
            .values()
            .map(|h| h.allocation_counter().load(Ordering::Acquire))
            .sum()
    }

    /// Snapshot per-arena allocation-pressure metrics.
    pub fn arena_gc_pressure_snapshot(
        &self,
    ) -> Vec<(dotnet_utils::ArenaId, ArenaGcPressureMetrics)> {
        let arenas = self.arenas.lock();
        arenas
            .iter()
            .map(|(thread_id, handle)| {
                (
                    *thread_id,
                    ArenaGcPressureMetrics {
                        collection_trigger_count: handle
                            .collection_trigger_count()
                            .load(Ordering::Relaxed),
                        peak_allocation_counter: handle
                            .peak_allocation_counter()
                            .load(Ordering::Relaxed),
                    },
                )
            })
            .collect()
    }

    fn get_arena(&self, thread_id: dotnet_utils::ArenaId) -> Option<ArenaHandle> {
        self.arenas.lock().get(&thread_id).cloned()
    }

    fn get_arena_after_collection_lock(
        &self,
        held: HeldLockLevel<levels::CollectionLock>,
        thread_id: dotnet_utils::ArenaId,
    ) -> Option<ArenaHandle> {
        self.arenas.lock_after(held).get(&thread_id).cloned()
    }

    /// Check if a thread has a pending GC command.
    pub(crate) fn has_command(&self, thread_id: dotnet_utils::ArenaId) -> bool {
        if let Some(handle) = self.get_arena(thread_id) {
            handle.current_command().lock().is_some()
        } else {
            false
        }
    }

    /// Mark a command as finished for a thread.
    pub(crate) fn command_finished(&self, thread_id: dotnet_utils::ArenaId) {
        if let Some(handle) = self.get_arena(thread_id) {
            let mut cmd = handle.current_command().lock();
            assert!(
                cmd.is_some(),
                "command_finished: arena {:?} has no pending command to finish",
                thread_id
            );
            *cmd = None;
            handle.finish_signal().notify_all();
        }
    }

    /// Wait for a command or for the GC to finish.
    /// Returns Some(command) if a command was received, or None if the GC finished.
    pub(crate) fn wait_for_command_or_resume(
        &self,
        thread_id: dotnet_utils::ArenaId,
        stop_requested: &AtomicBool,
    ) -> Option<GCCommand> {
        if let Some(handle) = self.get_arena(thread_id) {
            let mut cmd_guard = handle.current_command().lock();
            while stop_requested.load(Ordering::Acquire) {
                if let Some(cmd) = cmd_guard.clone() {
                    return Some(cmd);
                }
                handle.command_signal().wait(cmd_guard.raw_mut());
            }
        }
        None
    }

    /// Notify all arenas that they should check their resume condition.
    pub(crate) fn notify_resume(&self) {
        let arenas = self.arenas.lock();
        for handle in arenas.values() {
            // Pair the resume predicate with the waiter's command mutex so the
            // notification cannot pass between its check and condvar wait.
            let _command = handle.current_command().lock_after(arenas.held_level());
            handle.command_signal().notify_all();
        }
    }

    /// Record a cross-arena reference found during marking.
    pub(crate) fn record_cross_arena_ref(&self, reference: CrossArenaRef) {
        let stw_in_progress = self.stw_in_progress.load(Ordering::Acquire);
        assert!(
            stw_in_progress,
            "record_cross_arena_ref: requires active collection, got stw_in_progress={stw_in_progress}",
        );
        let mut refs = self.cross_arena_refs.lock();
        refs.entry(reference.identity().arena_id)
            .or_default()
            .insert(reference);
    }

    #[cfg(test)]
    pub(crate) fn take_recorded_refs_for_test(
        &self,
    ) -> HashMap<dotnet_utils::ArenaId, HashSet<CrossArenaRef>> {
        std::mem::take(&mut *self.cross_arena_refs.lock())
    }
}

#[cfg(feature = "multithreading")]
impl Default for GCCoordinator {
    fn default() -> Self {
        Self::new(Arc::new(AtomicBool::new(false)))
    }
}

/// RAII collection session.
///
/// Constructed by [`GCCoordinator::begin_collection`]. While this value is
/// alive, the coordinator lock is held and `stw_in_progress` is set. Dropping
/// this value restores idle coordinator state.
#[cfg(feature = "multithreading")]
pub struct CollectionSession<'coord> {
    coordinator: &'coord GCCoordinator,
    /// Holds the coordinator's `collection_lock` for the duration of the session.
    lock: Option<CollectionLockRelease<'coord>>,
    arena_snapshot_scratch: RefCell<Vec<ArenaHandle>>,
    _debug_lock_guard: CollectionLockDebugGuard,
}

#[cfg(feature = "multithreading")]
impl<'coord> CollectionSession<'coord> {
    fn new(coordinator: &'coord GCCoordinator, lock: CollectionLockRelease<'coord>) -> Self {
        Self {
            coordinator,
            lock: Some(lock),
            arena_snapshot_scratch: RefCell::new(Vec::new()),
            _debug_lock_guard: CollectionLockDebugGuard::new(),
        }
    }

    fn finish_inner(&mut self, context: &str) {
        let Some(lock) = self.lock.take() else {
            return;
        };
        self.coordinator
            .finish_collection_inner(lock.held_level(), context);
        drop(lock);
    }
}

#[cfg(feature = "multithreading")]
impl CollectionSession<'_> {
    fn collection_lock_level(&self) -> HeldLockLevel<levels::CollectionLock> {
        self.lock
            .as_ref()
            .expect("CollectionSession requires an active collection lock")
            .held_level()
    }

    fn snapshot_other_arenas(
        &self,
        initiating_thread_id: dotnet_utils::ArenaId,
    ) -> std::cell::RefMut<'_, Vec<ArenaHandle>> {
        let mut scratch = self.arena_snapshot_scratch.borrow_mut();
        scratch.clear();

        let arenas = self
            .coordinator
            .arenas
            .lock_after(self.collection_lock_level());
        let additional = arenas
            .len()
            .saturating_sub(1)
            .saturating_sub(scratch.capacity());
        if additional > 0 {
            scratch.reserve(additional);
        }
        scratch.extend(
            arenas
                .values()
                .filter(|handle| handle.thread_id() != initiating_thread_id)
                .cloned(),
        );
        drop(arenas);
        scratch
    }

    fn wait_on_other_arenas(&self, initiating_thread_id: dotnet_utils::ArenaId) {
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::GcWait,
            dotnet_profiler::Detail::NONE,
        );
        let handles = self.snapshot_other_arenas(initiating_thread_id);
        for handle in handles.iter() {
            let mut cmd = handle.current_command().lock();
            while cmd.is_some() {
                handle.finish_signal().wait(cmd.raw_mut());
            }
        }
    }

    fn enqueue_command_for_arena(&self, handle: &ArenaHandle, command: GCCommand, context: &str) {
        let mut cmd = handle.current_command().lock();
        assert!(
            cmd.is_none(),
            "{context}: arena {:?} already has pending command {:?} before dispatching {:?}",
            handle.thread_id(),
            *cmd,
            command
        );
        *cmd = Some(command);
        handle.command_signal().notify_all();
    }

    /// Posts the command to the parked threads, then executes it here for each held arena.
    fn send_command_to_other_arenas_collecting(
        &self,
        initiating_thread_id: dotnet_utils::ArenaId,
        held: &mut HeldArenas,
        command: GCCommand,
    ) {
        {
            let handles = self.snapshot_other_arenas(initiating_thread_id);
            for handle in handles.iter() {
                if !held.contains(handle.thread_id()) {
                    self.enqueue_command_for_arena(
                        handle,
                        command.clone(),
                        "send_command_to_other_arenas",
                    );
                }
            }
        }
        for (owner, arena) in held.iter_mut() {
            self.execute_for_held_arena(owner, arena, command.clone());
        }
    }

    fn execute_for_held_arena(
        &self,
        owner: dotnet_utils::ArenaId,
        arena: &mut GCArena,
        command: GCCommand,
    ) {
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::GcPhase,
            gc_phase_detail(&command),
        );
        execute_gc_command(owner, arena, command, self.coordinator);
    }

    fn send_command_to_all_and_wait(
        &self,
        initiating_thread_id: dotnet_utils::ArenaId,
        held: &mut HeldArenas,
        command: GCCommand,
    ) {
        self.send_command_to_other_arenas_collecting(initiating_thread_id, held, command.clone());
        {
            let _profile = dotnet_profiler::activity(
                dotnet_profiler::Activity::GcPhase,
                gc_phase_detail(&command),
            );
            execute_gc_command_for_current_thread(command, self.coordinator);
        }
        self.wait_on_other_arenas(initiating_thread_id);
    }

    /// Perform a coordinated collection across all registered arenas. `held` has the arenas of
    /// the threads in native code. All other registered threads must be parked.
    pub(crate) fn collect_all_arenas(
        &self,
        initiating_thread_id: dotnet_utils::ArenaId,
        held: &mut HeldArenas,
    ) {
        assert!(
            self.coordinator
                .get_arena_after_collection_lock(self.collection_lock_level(), initiating_thread_id)
                .is_some(),
            "collect_all_arenas precondition: initiating thread {:?} must be registered",
            initiating_thread_id
        );

        // Initial marking: each arena marks its local roots.
        {
            // Clear any stale cross-arena references from previous collections
            let mut refs = self
                .coordinator
                .cross_arena_refs
                .lock_after(self.collection_lock_level());
            refs.clear();
        }

        // Send MarkAll command to all arenas
        self.send_command_to_all_and_wait(
            initiating_thread_id,
            held,
            GCCommand::Mark(MarkPhaseCommand::All),
        );

        self.mark_cross_arena_fixed_point(initiating_thread_id, held);

        // Short weak handles must observe reachability before any arena resurrects a finalizable
        // object. A handle may target an object another arena owns, and that owner's `Finalize`
        // recolors it, so clearing and finalizing cannot share one concurrent phase.
        self.send_command_to_all_and_wait(
            initiating_thread_id,
            held,
            GCCommand::Sweep(SweepPhaseCommand::ClearWeak),
        );

        // Run finalizers.
        self.send_command_to_all_and_wait(
            initiating_thread_id,
            held,
            GCCommand::Sweep(SweepPhaseCommand::Finalize),
        );

        // The finalization roots were selected using the original liveness result. Resume
        // marking only after every owner has selected them, then propagate foreign edges.
        self.send_command_to_all_and_wait(
            initiating_thread_id,
            held,
            GCCommand::Mark(MarkPhaseCommand::TraceDependents),
        );
        self.mark_cross_arena_fixed_point(initiating_thread_id, held);
        self.send_command_to_all_and_wait(
            initiating_thread_id,
            held,
            GCCommand::Sweep(SweepPhaseCommand::ClearLongWeak),
        );

        // Sweep unmarked objects.
        self.send_command_to_all_and_wait(
            initiating_thread_id,
            held,
            GCCommand::Sweep(SweepPhaseCommand::Sweep),
        );
    }

    fn mark_cross_arena_fixed_point(
        &self,
        initiating_thread_id: dotnet_utils::ArenaId,
        held: &mut HeldArenas,
    ) {
        // Fixed-point iteration for cross-arena resurrection.
        // Keep iterating until no new cross-arena references are found
        // Root-barrier retracing can rediscover references already dispatched in
        // earlier rounds. During STW, marking only advances and installed owner
        // roots remain until the next MarkAll; sweeping waits for this fixed point.
        // Remember the full retained pointer and registration identity for this
        // collection only. This set is neither a root nor a substitute for the
        // owner and live-lease checks at command installation.
        let mut dispatched = HashSet::new();
        #[cfg(feature = "bench-instrumentation")]
        let mut fixed_point_iterations = 0u64;
        loop {
            self.coordinator
                .dependents_changed
                .store(false, Ordering::SeqCst);
            self.send_command_to_all_and_wait(
                initiating_thread_id,
                held,
                GCCommand::Mark(MarkPhaseCommand::Dependents),
            );
            let dependents_changed = self.coordinator.dependents_changed.load(Ordering::SeqCst);
            if dependents_changed {
                self.send_command_to_all_and_wait(
                    initiating_thread_id,
                    held,
                    GCCommand::Mark(MarkPhaseCommand::TraceDependents),
                );
            }
            let cross_refs = {
                let mut refs = self
                    .coordinator
                    .cross_arena_refs
                    .lock_after(self.collection_lock_level());
                // Each round needs only genuinely new references. In particular,
                // repeatedly publishing an existing root would dirty the arena
                // root again and could rediscover the same edge indefinitely.
                refs.retain(|_, ptrs| {
                    ptrs.retain(|reference| dispatched.insert(*reference));
                    !ptrs.is_empty()
                });
                if refs.is_empty() {
                    if dependents_changed {
                        continue;
                    }
                    break;
                }
                // Move the current references out without cloning so capacity can be reused.
                std::mem::take(&mut *refs)
            };
            #[cfg(feature = "bench-instrumentation")]
            {
                fixed_point_iterations += 1;
                let cross_arena_object_volume = cross_refs
                    .values()
                    .map(std::collections::HashSet::len)
                    .sum::<usize>() as u64;
                dotnet_metrics::record_active_gc_fixed_point_iteration(
                    fixed_point_iterations,
                    cross_arena_object_volume,
                );
            }
            // For each target arena, send MarkObjects command with the objects to resurrect
            let mut initiator_mark_objs = None;
            let mut held_mark_objs = Vec::new();
            for (target_thread_id, ptrs) in cross_refs {
                // The key is derived from each reference at harvest, never from
                // the pointer. Keep the exact identity and retained pointer intact.
                assert!(
                    ptrs.iter()
                        .all(|r| r.identity().arena_id == target_thread_id)
                );
                let ptrs_for_mark: MarkObjectPointers = ptrs.into_iter().collect();
                if target_thread_id == initiating_thread_id {
                    // Save for direct execution by initiating thread
                    initiator_mark_objs = Some(ptrs_for_mark);
                } else if held.contains(target_thread_id) {
                    // Executed below, once the parked threads have their commands.
                    held_mark_objs.push((target_thread_id, ptrs_for_mark));
                } else if let Some(handle) = self
                    .coordinator
                    .get_arena_after_collection_lock(self.collection_lock_level(), target_thread_id)
                {
                    self.enqueue_command_for_arena(
                        &handle,
                        GCCommand::Mark(MarkPhaseCommand::Objects(ptrs_for_mark)),
                        "collect_all_arenas fixed-point dispatch",
                    );
                }
            }

            for (owner, ptrs) in held_mark_objs {
                if let Some(arena) = held.get_mut(owner) {
                    self.execute_for_held_arena(
                        owner,
                        arena,
                        GCCommand::Mark(MarkPhaseCommand::Objects(ptrs)),
                    );
                }
            }

            // Execute MarkObjects for the initiating thread directly
            if let Some(ptrs) = initiator_mark_objs {
                assert!(
                    !self.coordinator.has_command(initiating_thread_id),
                    "collect_all_arenas fixed-point dispatch: initiating arena {:?} unexpectedly has a pending command",
                    initiating_thread_id
                );
                execute_gc_command_for_current_thread(
                    GCCommand::Mark(MarkPhaseCommand::Objects(ptrs)),
                    self.coordinator,
                );
            }

            // Wait for all MarkObjects commands to complete (excluding initiating thread)
            self.wait_on_other_arenas(initiating_thread_id);

            // Newly marked objects can activate further dependent handles.
        }
        #[cfg(feature = "bench-instrumentation")]
        dotnet_metrics::record_active_gc_fixed_point_cycle(fixed_point_iterations);
    }

    #[cfg(test)]
    pub(crate) fn send_command_to_other_arenas(
        &self,
        initiating_thread_id: dotnet_utils::ArenaId,
        command: GCCommand,
    ) {
        self.send_command_to_other_arenas_collecting(
            initiating_thread_id,
            &mut HeldArenas::default(),
            command,
        );
    }

    /// Finish the collection session early. `Drop` is a no-op afterwards.
    pub fn finish(mut self) {
        self.finish_inner("CollectionSession::finish");
    }
}

#[cfg(feature = "multithreading")]
impl Drop for CollectionSession<'_> {
    fn drop(&mut self) {
        self.finish_inner("CollectionSession::drop");
    }
}

/// Unified guard for a full GC cycle.
///
/// Owns the coordinator collection session and the STW guard in one RAII type
/// with a fixed drop order:
/// 1. [`CollectionSession`] cleanup (`stw_in_progress=false`, lock release)
/// 2. STW guard drop (thread resume)
///
/// This ordering is enforced in [`Drop`] even during panic unwind.
#[cfg(feature = "multithreading")]
pub struct GcCycleGuard<'coord, StwGuard> {
    session: Option<CollectionSession<'coord>>,
    stw_guard: Option<StwGuard>,
}

#[cfg(feature = "multithreading")]
impl<'coord, StwGuard> GcCycleGuard<'coord, StwGuard> {
    pub fn new(session: CollectionSession<'coord>, stw_guard: StwGuard) -> Self {
        Self {
            session: Some(session),
            stw_guard: Some(stw_guard),
        }
    }

    pub fn finish_collection(&mut self) {
        if let Some(session) = self.session.take() {
            session.finish();
        }
    }
}

#[cfg(feature = "multithreading")]
impl GcCycleGuard<'_, StopTheWorldGuard<'_>> {
    pub fn collect_all_arenas(&mut self, initiating_thread_id: dotnet_utils::ArenaId) {
        let (Some(session), Some(stw_guard)) = (&self.session, &mut self.stw_guard) else {
            panic!("GcCycleGuard::collect_all_arenas requires an active collection session");
        };
        session.collect_all_arenas(initiating_thread_id, stw_guard.held_arenas());
    }
}

#[cfg(feature = "multithreading")]
impl<StwGuard> Drop for GcCycleGuard<'_, StwGuard> {
    fn drop(&mut self) {
        // Coordinator cleanup must happen before threads resume.
        self.finish_collection();
        drop(self.stw_guard.take());
    }
}

/// RAII guard that ensures [`GCCoordinator::command_finished`] is called when the
/// guard is dropped, unless the guard has been explicitly disarmed.
///
/// Used in the safe-point loop to guarantee the completion signal is always sent
/// to the coordinator even when the command handler unwinds due to a panic, so
/// the GC initiator is never left waiting forever for a finish notification.
#[cfg(feature = "multithreading")]
pub(crate) struct Armed;

#[cfg(feature = "multithreading")]
pub(crate) struct Disarmed;

#[cfg(feature = "multithreading")]
pub(crate) trait CompletionGuardState {
    const COMPLETE_ON_DROP: bool;
}

#[cfg(feature = "multithreading")]
impl CompletionGuardState for Armed {
    const COMPLETE_ON_DROP: bool = true;
}

#[cfg(feature = "multithreading")]
impl CompletionGuardState for Disarmed {
    const COMPLETE_ON_DROP: bool = false;
}

#[cfg(feature = "multithreading")]
pub(crate) struct CommandCompletionGuard<'coord, State: CompletionGuardState> {
    coordinator: &'coord GCCoordinator,
    thread_id: dotnet_utils::ArenaId,
    _state: PhantomData<State>,
}

#[cfg(feature = "multithreading")]
impl<'coord> CommandCompletionGuard<'coord, Armed> {
    /// Create a new armed guard for `thread_id` on `coordinator`.
    ///
    /// Call this immediately before executing a GC command so that any
    /// panic inside the command handler still delivers the finish signal.
    pub(crate) fn new(
        thread_id: dotnet_utils::ArenaId,
        coordinator: &'coord GCCoordinator,
    ) -> Self {
        Self {
            coordinator,
            thread_id,
            _state: PhantomData,
        }
    }

    /// Disarm the guard, transitioning from `Armed` to `Disarmed`.
    ///
    /// Call this on the normal completion path after `command_finished` has
    /// already been called manually.
    pub(crate) fn disarm(self) -> CommandCompletionGuard<'coord, Disarmed> {
        let this = ManuallyDrop::new(self);
        CommandCompletionGuard {
            coordinator: this.coordinator,
            thread_id: this.thread_id,
            _state: PhantomData,
        }
    }
}

#[cfg(feature = "multithreading")]
impl<State: CompletionGuardState> Drop for CommandCompletionGuard<'_, State> {
    fn drop(&mut self) {
        if State::COMPLETE_ON_DROP {
            // The scope exited while still `Armed` — either the command handler
            // panicked or a future refactor forgot to disarm. Call
            // `command_finished` so the GC initiator is never left blocked in
            // `wait_on_other_arenas`.
            self.coordinator.command_finished(self.thread_id);
        }
    }
}

#[cfg(not(feature = "multithreading"))]
mod stubs {
    #[derive(Debug, Clone, Copy)]
    pub struct GCCommand;

    pub struct GCCoordinator;

    impl GCCoordinator {
        pub fn new(
            _stw_in_progress: dotnet_utils::sync::Arc<dotnet_utils::sync::AtomicBool>,
        ) -> Self {
            Self
        }
    }

    pub(crate) fn clear_tracing_state() {}

    impl Default for GCCoordinator {
        fn default() -> Self {
            Self::new(dotnet_utils::sync::Arc::new(
                dotnet_utils::sync::AtomicBool::new(false),
            ))
        }
    }
}

#[cfg(not(feature = "multithreading"))]
pub(crate) use stubs::clear_tracing_state;
#[cfg(not(feature = "multithreading"))]
pub use stubs::{GCCommand, GCCoordinator};

#[cfg(all(test, feature = "multithreading"))]
mod tests {
    use super::*;
    use crate::sync::{Arc, AtomicBool, Ordering};
    use crate::threading::{ThreadManager, ThreadManagerOps};

    /// Exercise the actual
    /// fixed-point dispatcher and command slot with a simulated worker that
    /// rediscovers an old edge alongside a new one. This is command-transport
    /// evidence, not a real multi-arena collection/root test.
    #[test]
    fn arena_lifetime_fixed_point_command_retains_identity() {
        use dotnet_utils::gc::{
            OpaqueObjectPtr, ThreadSafeLock, register_arena, try_acquire_lease, unregister_arena,
        };
        use dotnet_value::{
            object::{HeapStorage, ObjectInner},
            string::CLRString,
        };
        use gc_arena::{Arena, Gc, Rootable};
        use std::{
            sync::mpsc,
            thread,
            time::{Duration, Instant},
        };

        let initiator = dotnet_utils::ArenaId::new(8_001_045);
        let worker = dotnet_utils::ArenaId::new(8_001_046);
        let flag = Arc::new(AtomicBool::new(false));
        register_arena(worker, Arc::clone(&flag));
        let identity = try_acquire_lease(worker).unwrap().identity();
        let arena = Arena::<Rootable![()]>::new(|_| ());
        let ptr = arena.mutate(|gc, _| {
            let object = Gc::new(
                gc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("fixed point")),
                    worker,
                )),
            );
            // SAFETY: F11.ObjectPointerThreadSafe — this is a direct pointer
            // to the still-live GC allocation with the required concrete pointee.
            unsafe { OpaqueObjectPtr::from_raw(Gc::as_ptr(object).cast()) }
        });
        // SAFETY: F1.ArenaGenerationMatch — the allocation was created for
        // this original registration and stays live until the worker joins.
        let reference = unsafe { CrossArenaRef::new(identity, ptr) };
        let second_ptr = arena.mutate(|gc, _| {
            let object = Gc::new(
                gc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("new edge")),
                    worker,
                )),
            );
            // SAFETY: F11.ObjectPointerThreadSafe — a live allocation of the
            // required concrete type, kept in this uncollected arena.
            unsafe { OpaqueObjectPtr::from_raw(Gc::as_ptr(object).cast()) }
        });
        // SAFETY: F1.ArenaGenerationMatch — the same live registration owns this allocation.
        let second = unsafe { CrossArenaRef::new(identity, second_ptr) };
        let coordinator = Arc::new(GCCoordinator::new(Arc::clone(&flag)));
        coordinator.register_arena(ArenaHandle::new(initiator));
        let worker_handle = ArenaHandle::new(worker);
        coordinator.register_arena(worker_handle.clone());
        let worker_coordinator = Arc::clone(&coordinator);
        let (tx, rx) = mpsc::channel();
        let worker_thread = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut finished = false;
            let mut rounds = 0;
            while !finished {
                assert!(Instant::now() < deadline, "worker command deadline");
                let command = worker_handle.current_command().lock().clone();
                if let Some(command) = command {
                    match command {
                        GCCommand::Mark(
                            MarkPhaseCommand::Dependents | MarkPhaseCommand::TraceDependents,
                        ) => {}
                        GCCommand::Mark(MarkPhaseCommand::All) => {
                            worker_coordinator.record_cross_arena_ref(reference);
                        }
                        GCCommand::Mark(MarkPhaseCommand::Objects(objects)) => {
                            tx.send(objects.into_iter().collect::<HashSet<_>>())
                                .unwrap();
                            // Model a root retrace rediscovering the first edge,
                            // plus a new edge that still requires a later round.
                            if rounds == 0 {
                                worker_coordinator.record_cross_arena_ref(reference);
                                worker_coordinator.record_cross_arena_ref(second);
                            } else if rounds == 1 {
                                worker_coordinator.record_cross_arena_ref(reference);
                            }
                            rounds += 1;
                        }
                        GCCommand::Sweep(SweepPhaseCommand::Sweep) => finished = true,
                        GCCommand::Sweep(
                            SweepPhaseCommand::ClearWeak
                            | SweepPhaseCommand::Finalize
                            | SweepPhaseCommand::ClearLongWeak,
                        ) => {}
                    }
                    worker_coordinator.command_finished(worker);
                } else {
                    thread::yield_now();
                }
            }
        });
        let session = coordinator.begin_collection().unwrap();
        session.collect_all_arenas(initiator, &mut HeldArenas::default());
        session.finish();
        worker_thread.join().unwrap();
        let received: Vec<_> = rx.try_iter().collect();
        coordinator.unregister_arena(initiator);
        coordinator.unregister_arena(worker);
        unregister_arena(worker);
        assert_eq!(
            received,
            vec![HashSet::from([reference]), HashSet::from([second])]
        );
        drop(arena);
    }

    #[test]
    fn test_coordinator_registration() {
        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = GCCoordinator::new(stw_flag);
        let handle = ArenaHandle::new(dotnet_utils::ArenaId::new(1));

        handle.allocation_counter().store(100, Ordering::Release);

        coordinator.register_arena(handle.clone());
        assert_eq!(coordinator.total_allocated(), 100);

        handle.record_allocation(*ALLOCATION_THRESHOLD);
        assert!(coordinator.should_collect());

        let session = coordinator.begin_collection().unwrap();
        session.finish();

        assert!(!coordinator.should_collect());
        assert!(!handle.needs_collection().load(Ordering::Acquire));

        coordinator.unregister_arena(dotnet_utils::ArenaId::new(1));
        assert_eq!(coordinator.total_allocated(), 0);
    }

    #[test]
    fn test_allocation_pressure_trigger() {
        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = GCCoordinator::new(stw_flag);
        let handle = ArenaHandle::new(dotnet_utils::ArenaId::new(1));

        coordinator.register_arena(handle.clone());

        // Allocate just below threshold using the handle directly
        handle.record_allocation(*ALLOCATION_THRESHOLD - 100);
        assert!(!handle.needs_collection().load(Ordering::Acquire));

        // Allocate to cross threshold
        handle.record_allocation(200);
        assert!(handle.needs_collection().load(Ordering::Acquire));
        assert!(coordinator.should_collect());

        // Reset via coordinator
        let session = coordinator.begin_collection().unwrap();
        session.finish();
        assert!(!handle.needs_collection().load(Ordering::Acquire));
        assert_eq!(handle.allocation_counter().load(Ordering::Acquire), 0);
        assert!(!coordinator.should_collect());

        // A tiny allocation after collection should not immediately re-trigger GC.
        handle.record_allocation(1);
        assert!(!handle.needs_collection().load(Ordering::Acquire));
        assert!(!coordinator.should_collect());
    }

    #[test]
    fn test_arena_gc_pressure_snapshot_reports_per_arena_metrics() {
        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = GCCoordinator::new(stw_flag);
        let handle = ArenaHandle::new(dotnet_utils::ArenaId::new(7));

        coordinator.register_arena(handle.clone());

        handle.record_allocation(*ALLOCATION_THRESHOLD - 32);
        handle.record_allocation(64);
        handle.record_allocation(128);

        let snapshot = coordinator.arena_gc_pressure_snapshot();
        let (_, metrics) = snapshot
            .into_iter()
            .find(|(thread_id, _)| *thread_id == dotnet_utils::ArenaId::new(7))
            .expect("expected registered arena in snapshot");

        assert_eq!(metrics.collection_trigger_count, 1);
        assert!(metrics.peak_allocation_counter >= (*ALLOCATION_THRESHOLD + 32) as u64);
    }

    #[test]
    fn test_collect_all_arenas_no_deadlock() {
        use std::thread;
        use std::time::Duration;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));

        let handle1 = ArenaHandle::new(dotnet_utils::ArenaId::new(1));
        let handle2 = ArenaHandle::new(dotnet_utils::ArenaId::new(2));

        coordinator.register_arena(handle1);
        coordinator.register_arena(handle2.clone());

        let done = Arc::new(AtomicBool::new(false));
        let done_clone = done.clone();
        let coordinator_clone = coordinator.clone();

        let t = thread::spawn(move || {
            // Wait until we actually have a command
            while !done_clone.load(Ordering::Relaxed) {
                let has_cmd = {
                    let cmd = handle2.current_command().lock();
                    cmd.is_some()
                };

                if has_cmd {
                    // Command received! Now call command_finished.
                    coordinator_clone.command_finished(dotnet_utils::ArenaId::new(2));
                } else {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        });

        // Initiator (Thread 1) calls collect_all_arenas.
        // This used to deadlock because wait_on_other_arenas held the arenas lock
        // while waiting for command_finished, which also needed the arenas lock.
        let session = coordinator.begin_collection().unwrap();
        session.collect_all_arenas(dotnet_utils::ArenaId::new(1), &mut HeldArenas::default());
        session.finish();

        done.store(true, Ordering::Relaxed);
        t.join().unwrap();
    }

    #[test]
    fn test_collect_all_arenas_unregister_race() {
        use std::thread;
        use std::time::Duration;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));

        let handle1 = ArenaHandle::new(dotnet_utils::ArenaId::new(1));
        let handle2 = ArenaHandle::new(dotnet_utils::ArenaId::new(2));

        coordinator.register_arena(handle1);
        coordinator.register_arena(handle2.clone());

        let coordinator_clone = coordinator.clone();

        let t = thread::spawn(move || {
            // Wait until a command is sent to arena 2
            loop {
                let cmd = handle2.current_command().lock();
                if cmd.is_some() {
                    break;
                }
                drop(cmd);
                thread::sleep(Duration::from_millis(10));
            }

            // Instead of finishing the command, unregister the arena!
            coordinator_clone.unregister_arena(dotnet_utils::ArenaId::new(2));
        });

        // Initiator (Thread 1) calls collect_all_arenas.
        // It will send a command to Thread 2 and wait for it.
        // If unregister_arena doesn't notify, this will hang.
        let session = coordinator.begin_collection().unwrap();
        session.collect_all_arenas(dotnet_utils::ArenaId::new(1), &mut HeldArenas::default());
        session.finish();

        t.join().unwrap();
    }

    #[test]
    #[should_panic(expected = "collect_all_arenas precondition")]
    fn test_collect_all_arenas_requires_registered_initiator() {
        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = GCCoordinator::new(stw_flag);
        let handle1 = ArenaHandle::new(dotnet_utils::ArenaId::new(1));
        coordinator.register_arena(handle1);

        let session = coordinator
            .begin_collection()
            .expect("collection should start");
        session.collect_all_arenas(dotnet_utils::ArenaId::new(2), &mut HeldArenas::default());
    }

    #[test]
    #[should_panic(expected = "command_finished")]
    fn test_command_finished_requires_pending_command() {
        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = GCCoordinator::new(stw_flag);
        let handle1 = ArenaHandle::new(dotnet_utils::ArenaId::new(1));
        coordinator.register_arena(handle1);
        let _session = coordinator.begin_collection().unwrap();

        coordinator.command_finished(dotnet_utils::ArenaId::new(1));
    }

    // ------------------------------------------------------------------
    // Stress: concurrent register/unregister racing with collection cycles
    //
    // Invariant: start_collection/finish_collection must never deadlock or
    // panic regardless of how many arenas are concurrently registered or
    // unregistered around the collection window.
    // ------------------------------------------------------------------
    #[test]
    fn stress_concurrent_register_unregister_with_collection_cycles() {
        use std::sync::Barrier;
        use std::thread;

        const WORKER_THREADS: usize = 4;
        const ITERATIONS: usize = 60;
        const GC_CYCLES: usize = 20;
        // Use arena IDs in a range that won't collide with other tests.
        const BASE_ID: u64 = 900_000;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));
        let barrier = Arc::new(Barrier::new(WORKER_THREADS + 1));

        let mut handles = vec![];

        // Worker threads: each cyclically registers and unregisters an arena,
        // recording allocations to ensure `should_collect` can fire.
        for t in 0..WORKER_THREADS {
            let coordinator = coordinator.clone();
            let barrier = barrier.clone();
            handles.push(thread::spawn(move || {
                barrier.wait();
                for i in 0..ITERATIONS {
                    let id = dotnet_utils::ArenaId::new(BASE_ID + (t * ITERATIONS + i) as u64);
                    let handle = ArenaHandle::new(id);
                    coordinator.register_arena(handle.clone());
                    // Simulate some allocation pressure so the coordinator
                    // exercises the should_collect path in some iterations.
                    if i % 5 == 0 {
                        handle.record_allocation(*ALLOCATION_THRESHOLD / 2);
                    }
                    coordinator.unregister_arena(id);
                }
            }));
        }

        // GC driver thread (this thread): loops calling start/finish_collection
        // while worker threads hammer register/unregister concurrently.
        barrier.wait();
        for _ in 0..GC_CYCLES {
            // start_collection returns None when another collection is already
            // in progress; we simply skip and yield in that case.
            if let Some(session) = coordinator.begin_collection() {
                session.finish();
            }
            thread::yield_now();
        }

        for h in handles {
            h.join().unwrap();
        }
    }

    // ------------------------------------------------------------------
    // Stress: register/unregister races with safepoint command dispatch
    //
    // Fires collect_all_arenas while arenas register and unregister
    // concurrently, exercising the "unregister beats command" path where
    // unregister_arena notifies all_threads_stopped.
    // ------------------------------------------------------------------
    #[test]
    fn stress_collect_all_arenas_with_concurrent_unregisters() {
        use std::sync::Barrier;
        use std::thread;
        use std::time::Duration;

        const WORKER_THREADS: usize = 3;
        const ROUNDS: usize = 10;
        const BASE_ID: u64 = 950_000;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));
        let barrier = Arc::new(Barrier::new(WORKER_THREADS + 1));

        let mut handles = vec![];

        for t in 0..WORKER_THREADS {
            let coordinator = coordinator.clone();
            let barrier = barrier.clone();
            handles.push(thread::spawn(move || {
                barrier.wait();
                for round in 0..ROUNDS {
                    let id = dotnet_utils::ArenaId::new(BASE_ID + (t * ROUNDS + round) as u64);
                    let handle = ArenaHandle::new(id);

                    coordinator.register_arena(handle.clone());

                    // Brief pause so the initiator can race the command send.
                    thread::sleep(Duration::from_micros(50));

                    // Unregistering mid-collection: coordinator must not hang
                    // waiting for this arena's command_finished, because
                    // unregister_arena removes it from the pending set.
                    coordinator.unregister_arena(id);
                }
            }));
        }

        barrier.wait();
        // GC initiator: register a stable arena representing "this thread" so
        // collect_all_arenas can be invoked (it requires an initiating_thread_id).
        let initiator_id = dotnet_utils::ArenaId::new(BASE_ID - 1);
        coordinator.register_arena(ArenaHandle::new(initiator_id));

        for _ in 0..ROUNDS {
            if let Some(session) = coordinator.begin_collection() {
                session.collect_all_arenas(initiator_id, &mut HeldArenas::default());
                session.finish();
            }
            thread::yield_now();
        }

        coordinator.unregister_arena(initiator_id);

        for h in handles {
            h.join().unwrap();
        }
    }

    // ------------------------------------------------------------------
    // Lock-order stress harness: repeatedly exercise the canonical top-level
    // acquisition order `collection_lock -> gc_coordination` while worker
    // threads are live and polling safe points.
    // ------------------------------------------------------------------
    #[test]
    fn stress_lock_order_gc_cycle_guard_with_live_safepoints() {
        use std::sync::Barrier;
        use std::thread;

        const WORKER_THREADS: usize = 2;
        const CYCLES: usize = 10;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(Arc::clone(&stw_flag)));
        let manager = ThreadManager::new(stw_flag);
        manager.set_coordinator(Arc::downgrade(&coordinator));

        let initiator_id = manager.register_thread();
        coordinator.register_arena(ArenaHandle::new(initiator_id));

        let done = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(Barrier::new(WORKER_THREADS + 1));
        let mut workers = vec![];

        for _ in 0..WORKER_THREADS {
            let manager = Arc::clone(&manager);
            let coordinator = Arc::clone(&coordinator);
            let done = Arc::clone(&done);
            let barrier = Arc::clone(&barrier);
            workers.push(thread::spawn(move || {
                let managed_id = manager.register_thread();
                coordinator.register_arena(ArenaHandle::new(managed_id));
                barrier.wait();

                while !done.load(Ordering::Acquire) {
                    manager.safe_point(managed_id, &coordinator);
                    thread::yield_now();
                }

                manager.safe_point(managed_id, &coordinator);
                coordinator.unregister_arena(managed_id);
                manager.unregister_thread(managed_id);
            }));
        }

        barrier.wait();

        for _ in 0..CYCLES {
            let session = coordinator
                .begin_collection()
                .expect("collection session must start");
            let stw_guard = manager.request_stop_the_world();
            let mut gc_cycle = GcCycleGuard::new(session, stw_guard);
            gc_cycle.collect_all_arenas(initiator_id);
            drop(gc_cycle);

            assert!(
                !manager.is_gc_stop_requested(),
                "gc_stop_requested must be cleared after each GC cycle"
            );
            assert!(
                !coordinator.stw_in_progress.load(Ordering::Acquire),
                "coordinator must be idle after each GC cycle"
            );
        }

        done.store(true, Ordering::Release);

        for worker in workers {
            worker.join().unwrap();
        }

        coordinator.unregister_arena(initiator_id);
        manager.unregister_thread(initiator_id);
        assert!(
            !manager.is_gc_stop_requested(),
            "gc_stop_requested must be clear after lock-order stress harness"
        );
    }

    // ------------------------------------------------------------------
    // Panic-injection: CollectionSession must restore Idle state
    // when the caller unwinds mid-collection.
    //
    // Without the guard the coordinator would be stuck in an active collection
    // forever after a mid-collection panic, making all subsequent GC
    // attempts silently skip (`begin_collection` returns `None`).
    // ------------------------------------------------------------------
    #[test]
    fn failed_exclusion_attempt_is_woken_after_collection_unlock() {
        use crate::wake::{WakeEndpoint, WakeTicket};
        use std::{sync::mpsc, thread};

        let coordinator = Arc::new(GCCoordinator::new(Arc::new(AtomicBool::new(false))));
        let endpoint = Arc::new(WakeEndpoint::new());
        let session = coordinator.begin_collection().unwrap();
        let observed = endpoint.observe();
        let ticket = WakeTicket::new(observed, None);

        let (ready_tx, ready_rx) = mpsc::channel();
        let (woke_tx, woke_rx) = mpsc::channel();
        let waiting_endpoint = Arc::clone(&endpoint);
        let waiting_coordinator = Arc::clone(&coordinator);
        let waiter = thread::spawn(move || {
            let _subscription = waiting_coordinator
                .try_exclude_collection_or_subscribe(&waiting_endpoint, || ())
                .expect_err("collection should hold exclusion");
            ready_tx.send(()).unwrap();
            ticket.wait(&waiting_endpoint);
            woke_tx.send(waiting_endpoint.observe()).unwrap();
        });
        let watchdog = std::time::Duration::from_secs(5);
        ready_rx.recv_timeout(watchdog).unwrap();
        drop(session);
        assert!(woke_rx.recv_timeout(watchdog).unwrap() > observed);
        waiter.join().unwrap();

        // A successful exclusion probe that finds no work must not invalidate its own ticket.
        let after_release = endpoint.observe();
        assert!(matches!(
            coordinator.try_exclude_collection_or_subscribe(&endpoint, || false),
            Ok(false)
        ));
        assert_eq!(endpoint.observe(), after_release);
    }

    #[test]
    fn test_collection_session_cleanup_on_panic() {
        use std::panic;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));

        // Baseline: a clean start/finish cycle works.
        {
            let session = coordinator
                .begin_collection()
                .expect("initial session must start");
            session.finish();
        }

        // Inject a panic mid-collection. Session drop must drive the
        // coordinator back to Idle even though the caller never reaches
        // the explicit `finish()` call.
        let coordinator_clone = Arc::clone(&coordinator);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let _session = coordinator_clone
                .begin_collection()
                .expect("session must start inside catch_unwind");
            // Simulate work that panics before finish() is called.
            panic!("simulated mid-collection panic");
        }));

        assert!(result.is_err(), "the closure should have panicked");

        // After unwind: session Drop called finish_collection_inner, which must
        // have cleared stw_in_progress. Check this BEFORE starting a new session
        // (which would re-set stw_in_progress).
        assert!(
            !coordinator.stw_in_progress.load(Ordering::Acquire),
            "stw_in_progress must be false after guard-driven finish_collection"
        );

        // The coordinator must be back in Idle — a fresh session must succeed.
        let session = coordinator
            .begin_collection()
            .expect("coordinator must be Idle after CollectionSession cleanup on unwind");
        session.finish();
    }

    // ------------------------------------------------------------------
    // Panic-injection: CommandCompletionGuard must deliver command_finished
    // when the command handler unwinds.
    //
    // Without the guard, a panic inside `execute_gc_command` would leave the
    // arena's command slot occupied and the GC initiator blocked forever in
    // `wait_on_other_arenas`.
    // ------------------------------------------------------------------
    #[test]
    fn test_command_completion_guard_sends_signal_on_panic() {
        use std::panic;

        // Use arena IDs unlikely to collide with other tests.
        let initiator_id = dotnet_utils::ArenaId::new(800_001);
        let worker_id = dotnet_utils::ArenaId::new(800_002);

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));

        coordinator.register_arena(ArenaHandle::new(initiator_id));
        coordinator.register_arena(ArenaHandle::new(worker_id));

        // Start a collection session so command dispatch is valid.
        let session = coordinator
            .begin_collection()
            .expect("collection must start");

        // Dispatch a command to the worker arena (but not the initiator).
        session.send_command_to_other_arenas(initiator_id, GCCommand::Mark(MarkPhaseCommand::All));

        assert!(
            coordinator.has_command(worker_id),
            "worker must have a pending command after send_command_to_other_arenas"
        );

        // Simulate a panic inside execute_gc_command while the guard is live.
        // The guard's Drop must call command_finished even though the command
        // handler never returned normally.
        let coordinator_clone = Arc::clone(&coordinator);
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let _guard = CommandCompletionGuard::new(worker_id, &coordinator_clone);
            // Simulate the command handler panicking mid-execution.
            panic!("simulated panic during GC command execution");
        }));

        assert!(result.is_err(), "the closure should have panicked");

        // The guard's Drop must have called command_finished, clearing the
        // command slot so the GC initiator would not be left hanging.
        assert!(
            !coordinator.has_command(worker_id),
            "command slot must be cleared after CommandCompletionGuard drop on unwind"
        );

        // Verify the disarmed path: a normally-completing guard must NOT call
        // command_finished a second time (which would panic due to no pending cmd).
        session.send_command_to_other_arenas(initiator_id, GCCommand::Mark(MarkPhaseCommand::All));
        assert!(coordinator.has_command(worker_id));
        {
            let guard = CommandCompletionGuard::new(worker_id, &coordinator);
            // Normal completion: disarm before manual call.
            let _disarmed_guard = guard.disarm();
            coordinator.command_finished(worker_id);
            // guard drops here — must be a no-op since it was disarmed.
        }
        assert!(
            !coordinator.has_command(worker_id),
            "command slot must be cleared by the manual command_finished call"
        );

        session.finish();
        coordinator.unregister_arena(initiator_id);
        coordinator.unregister_arena(worker_id);
    }

    // ------------------------------------------------------------------
    // Panic-injection: when `GcCycleGuard` owns both collection session and
    // STW guard, coordinator cleanup must complete before thread resume.
    // ------------------------------------------------------------------
    #[test]
    fn test_session_cleanup_precedes_stw_resume_on_unwind() {
        use std::panic;

        struct ProbeStwGuard<'a, InnerGuard> {
            inner: Option<InnerGuard>,
            coordinator: &'a GCCoordinator,
            saw_collecting_before_resume: &'a AtomicBool,
        }

        impl<InnerGuard> Drop for ProbeStwGuard<'_, InnerGuard> {
            fn drop(&mut self) {
                // This observes coordinator state immediately before the wrapped
                // STW guard resumes threads.
                let collecting = self.coordinator.stw_in_progress.load(Ordering::Acquire);
                self.saw_collecting_before_resume
                    .store(collecting, Ordering::Release);
                drop(self.inner.take());
            }
        }

        let stw_flag = Arc::new(AtomicBool::new(false));
        let coordinator = Arc::new(GCCoordinator::new(Arc::clone(&stw_flag)));
        let manager = ThreadManager::new(stw_flag);
        manager.set_coordinator(Arc::downgrade(&coordinator));

        let saw_collecting_before_resume = AtomicBool::new(false);
        let coordinator_for_unwind = Arc::clone(&coordinator);
        let manager_for_unwind = Arc::clone(&manager);

        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let session = coordinator_for_unwind
                .begin_collection()
                .expect("collection session must start");
            let stw_guard = manager_for_unwind.request_stop_the_world();
            let probe_stw_guard = ProbeStwGuard {
                inner: Some(stw_guard),
                coordinator: coordinator_for_unwind.as_ref(),
                saw_collecting_before_resume: &saw_collecting_before_resume,
            };
            let _gc_cycle = GcCycleGuard::new(session, probe_stw_guard);
            panic!("simulated panic mid-GC");
        }));

        assert!(result.is_err(), "closure should panic");
        assert!(
            !saw_collecting_before_resume.load(Ordering::Acquire),
            "collection session cleanup must complete before STW guard drop resumes threads"
        );
        assert!(
            !manager.is_gc_stop_requested(),
            "STW resume must clear gc_stop_requested on unwind"
        );
        assert!(
            !coordinator.stw_in_progress.load(Ordering::Acquire),
            "coordinator must be Idle after unwind cleanup"
        );
    }
}

/// The profiler's detail for one GC phase command: the phase name.
#[cfg(feature = "multithreading")]
pub(crate) fn gc_phase_detail(command: &GCCommand) -> dotnet_profiler::Detail {
    use dotnet_utils::gc::{MarkPhaseCommand, SweepPhaseCommand};
    let name = match command {
        GCCommand::Mark(MarkPhaseCommand::All) => "mark",
        GCCommand::Mark(MarkPhaseCommand::Dependents) => "mark dependents",
        GCCommand::Mark(MarkPhaseCommand::TraceDependents) => "trace dependents",
        GCCommand::Mark(MarkPhaseCommand::Objects(_)) => "mark objects",
        GCCommand::Sweep(SweepPhaseCommand::ClearWeak) => "clear weak",
        GCCommand::Sweep(SweepPhaseCommand::Finalize) => "finalize",
        GCCommand::Sweep(SweepPhaseCommand::ClearLongWeak) => "clear long weak",
        GCCommand::Sweep(SweepPhaseCommand::Sweep) => "sweep",
    };
    dotnet_profiler::static_text(name)
}
