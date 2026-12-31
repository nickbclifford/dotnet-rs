#[cfg(debug_assertions)]
use crate::gc::coordinator::debug_assert_collection_lock_held;

use crate::{
    Executor, SharedGlobalState,
    gc::coordinator::{
        CommandCompletionGuard, GCCommand, GCCoordinator, MarkPhaseCommand, SweepPhaseCommand,
    },
    stack::GCArena,
    threading::{
        IS_PERFORMING_GC, STWGuardOps, ThreadState,
        native::{HeldArenas, LentArena},
    },
    wake::{WakeEndpoint, WakeSource, WakeSubscription},
};
use dotnet_runtime_memory::flush_write_barrier_buffer;
use dotnet_tracer::Tracer;
use dotnet_utils::{
    ArenaId,
    gc::{
        has_active_thread_safe_write_guard, register_arena, set_currently_tracing,
        take_found_cross_arena_refs, try_acquire_lease_for_identity,
    },
    sync::{
        Arc, AtomicBool, AtomicU64, AtomicUsize, Condvar, MANAGED_THREAD_ID, Mutex, OrderedMutex,
        OrderedMutexGuard, Ordering, Weak, get_current_thread_id, levels,
    },
};
use dotnet_value::object::ObjectPtr;
use std::{
    collections::HashMap,
    marker::PhantomData,
    mem::ManuallyDrop,
    thread::{self, Thread},
    time::{Duration, Instant},
};
use tracing::warn;

#[cfg(feature = "deadlock-diagnostics")]
use parking_lot::deadlock;

/// Starts a VM worker using only owned resolution metadata and shared global state.
pub(crate) fn spawn_thread_start(
    shared: Arc<SharedGlobalState>,
    method: dotnet_types::members::MethodDescription,
    lookup: dotnet_types::generics::GenericLookup,
    start: super::local::WorkerStart,
) -> Option<super::workers::WorkerCompletion> {
    let registry = &shared.workers;
    let worker_shared = shared.clone();
    Some(registry.spawn_managed_owner(start.thread, move |worker| {
        Executor::run_managed_thread_start(worker_shared, method, lookup, start, worker)
    }))
}

#[cfg(test)]
thread_local! {
    static REGISTER_WAIT_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::new(None);
    static STW_COORDINATION_WAIT_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::new(None);
}

#[cfg(debug_assertions)]
macro_rules! debug_assert_top_level_gc_lock_order {
    ($manager:expr, $context:expr) => {
        if $manager.stw_in_progress.load(Ordering::Acquire) {
            debug_assert_collection_lock_held($context);
        }
    };
}

#[cfg(not(debug_assertions))]
macro_rules! debug_assert_top_level_gc_lock_order {
    ($manager:expr, $context:expr) => {
        let _ = (&$manager, &$context);
    };
}

#[cfg(feature = "deadlock-diagnostics")]
fn deadlock_report_interval() -> Duration {
    const ENV_NAME: &str = "DOTNET_DEADLOCK_DIAGNOSTICS_INTERVAL_MS";
    const DEFAULT_MS: u64 = 10_000;

    match std::env::var(ENV_NAME) {
        Ok(raw) => match raw.parse::<u64>() {
            Ok(0) => {
                warn!("{}=0 is invalid, using default {} ms", ENV_NAME, DEFAULT_MS);
                Duration::from_millis(DEFAULT_MS)
            }
            Ok(ms) => Duration::from_millis(ms),
            Err(error) => {
                warn!(
                    "Invalid {} value {:?}: {}. Using default {} ms",
                    ENV_NAME, raw, error, DEFAULT_MS
                );
                Duration::from_millis(DEFAULT_MS)
            }
        },
        Err(_) => Duration::from_millis(DEFAULT_MS),
    }
}

#[cfg(feature = "deadlock-diagnostics")]
struct DeadlockReporter {
    shutdown: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

#[cfg(feature = "deadlock-diagnostics")]
impl DeadlockReporter {
    fn start() -> Self {
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_for_thread = Arc::clone(&shutdown);
        let interval = deadlock_report_interval();

        let thread = thread::Builder::new()
            .name("dotnet-deadlock-reporter".to_string())
            .spawn(move || {
                while !shutdown_for_thread.load(Ordering::Acquire) {
                    thread::park_timeout(interval);
                    if shutdown_for_thread.load(Ordering::Acquire) {
                        break;
                    }

                    let deadlocks = deadlock::check_deadlock();
                    if deadlocks.is_empty() {
                        continue;
                    }

                    warn!(
                        "[deadlock-diagnostics] detected {} deadlock cycle(s)",
                        deadlocks.len()
                    );
                    for (cycle_index, cycle) in deadlocks.iter().enumerate() {
                        warn!(
                            "[deadlock-diagnostics] cycle {} has {} thread(s)",
                            cycle_index + 1,
                            cycle.len()
                        );
                        for thread in cycle {
                            warn!(
                                "[deadlock-diagnostics] cycle {} thread {:?}\n{:?}",
                                cycle_index + 1,
                                thread.thread_id(),
                                thread.backtrace()
                            );
                        }
                    }
                }
            })
            .map_err(|error| {
                warn!(
                    "[deadlock-diagnostics] failed to start reporter thread: {}",
                    error
                );
            })
            .ok();

        Self { shutdown, thread }
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            handle.thread().unpark();
            if handle.join().is_err() {
                warn!("[deadlock-diagnostics] reporter thread panicked during shutdown");
            }
        }
    }
}

#[cfg(feature = "deadlock-diagnostics")]
impl Drop for DeadlockReporter {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Global counter for allocating managed thread IDs across all thread managers.
/// IDs are monotonic and never recycled. The compact ObjectRef codec limits this process
/// to 65,535 managed thread arenas over its lifetime; 0 is reserved for VM allocation.
/// This prevents ArenaId collisions when parallel tests each create their own ThreadManager.
#[cfg(not(loom))]
static NEXT_GLOBAL_THREAD_ID: AtomicU64 = AtomicU64::new(1); // Thread ID 0 is reserved

// Loom atomics have no const constructor.
#[cfg(loom)]
loom::lazy_static! {
    static ref NEXT_GLOBAL_THREAD_ID: AtomicU64 = AtomicU64::new(1);
}

fn allocate_managed_thread_id(counter: &AtomicU64) -> u64 {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            (1..=u64::from(u16::MAX)).contains(&next).then(|| next + 1)
        })
        .expect("managed thread ID exhaustion: compact ObjectRef supports IDs 1..=65535")
}

/// Information about a managed .NET thread.
#[derive(Debug)]
pub(super) struct ManagedThread {
    /// The OS thread, which a collector unparks when it returns the arena
    pub(super) os_thread: Thread,
    /// .NET managed thread ID (stable representation)
    pub(super) managed_id: ArenaId,
    /// Current state of the thread
    pub(super) state: AtomicU64, // Encoded ThreadState
    /// This thread's arena while it is in native code
    pub(super) lent: LentArena,
}

impl ManagedThread {
    pub(super) fn new(os_thread: Thread, managed_id: ArenaId) -> Self {
        Self {
            os_thread,
            managed_id,
            state: AtomicU64::new(ThreadState::Running as u64),
            lent: LentArena::default(),
        }
    }

    pub(super) fn get_state(&self) -> Result<ThreadState, u64> {
        ThreadState::try_from(self.state.load(Ordering::Acquire))
    }

    pub(super) fn set_state(&self, state: ThreadState) {
        self.state.store(state as u64, Ordering::Release);
    }
}

pub struct ThreadManager {
    /// Map from managed thread ID to thread info
    pub(super) threads: OrderedMutex<levels::ThreadRegistry, HashMap<ArenaId, Arc<ManagedThread>>>,

    gc_stop_requested: AtomicBool,
    wake_source: Arc<WakeSource>,
    retired_wake: Mutex<bool>,
    /// Number of threads that have reached safe point during GC
    threads_at_safepoint: AtomicUsize,
    /// Condvar for notifying when all threads reach safe point
    all_threads_stopped: Condvar,
    /// Mutex for GC coordination
    gc_coordination: OrderedMutex<levels::GcCoordination, ()>,
    /// True while a stop-the-world initiator holds `gc_coordination`. Registration and
    /// unregistration also take that lock briefly; a waiting initiator parks only for
    /// another initiator, never for a registering thread that would itself park on the
    /// pending stop.
    stw_initiator_holds_lock: AtomicBool,
    /// Collection session state, including the period before all mutators park.
    #[cfg(debug_assertions)]
    stw_in_progress: Arc<AtomicBool>,
    /// True only after all registered mutators have parked.
    world_stopped: Arc<AtomicBool>,
    /// Weak GC-coordinator back-reference used for resume signaling.
    ///
    /// This infrastructure mutex is exempt from the ordered-lock DAG: it is
    /// acquired only at the root and released before any domain lock.
    coordinator: Mutex<Option<Weak<GCCoordinator>>>,
    #[cfg(feature = "deadlock-diagnostics")]
    _deadlock_reporter: DeadlockReporter,
}

impl ThreadManager {
    pub fn new(_stw_in_progress: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self {
            threads: OrderedMutex::new(HashMap::new()),

            gc_stop_requested: AtomicBool::new(false),
            wake_source: Arc::new(WakeSource::default()),
            retired_wake: Mutex::new(false),
            threads_at_safepoint: AtomicUsize::new(0),
            all_threads_stopped: Condvar::new(),
            gc_coordination: OrderedMutex::new(()),
            stw_initiator_holds_lock: AtomicBool::new(false),
            #[cfg(debug_assertions)]
            stw_in_progress: _stw_in_progress,
            world_stopped: Arc::new(AtomicBool::new(false)),
            coordinator: Mutex::new(None),
            #[cfg(feature = "deadlock-diagnostics")]
            _deadlock_reporter: DeadlockReporter::start(),
        })
    }

    pub(super) fn resume_threads(&self) {
        self.stw_initiator_holds_lock
            .store(false, Ordering::Release);
        self.world_stopped.store(false, Ordering::Release);
        self.gc_stop_requested.store(false, Ordering::Release);
        self.wake_source.notify();
        self.all_threads_stopped.notify_all();

        // Notify all arenas to check their resume condition
        let coordinator_opt = { self.coordinator.lock().clone() };
        if let Some(weak) = coordinator_opt
            && let Some(coordinator) = weak.upgrade()
        {
            coordinator.notify_resume();
        }
    }

    pub(crate) fn shutdown_retired(&self) {
        *self.retired_wake.lock() = true;
        self.wake_source.notify();
    }

    pub(crate) fn subscribe_wake(&self, endpoint: &Arc<WakeEndpoint>) -> WakeSubscription {
        self.wake_source.subscribe(endpoint)
    }

    /// Whether retired owners may attempt their shutdown transition. Parking is performed on
    /// their executor endpoint so lifecycle and exclusion releases can request another probe.
    pub(crate) fn retired_shutdown_requested(&self) -> bool {
        *self.retired_wake.lock()
    }

    pub fn set_coordinator(&self, coordinator: Weak<GCCoordinator>) {
        let mut guard = self.coordinator.lock();
        *guard = Some(coordinator);
    }

    /// Called by a thread that has just become `Native`: a collector that found it `Running`
    /// checks again.
    pub(super) fn notify_collector_of_native_thread(&self) {
        if self.gc_stop_requested.load(Ordering::SeqCst) {
            self.all_threads_stopped.notify_all();
        }
    }

    /// Whether the end of this VM left a thread in native code behind. That code can still write
    /// to any object it was given, whichever thread allocated it.
    pub(crate) fn has_abandoned_thread(&self) -> bool {
        self.threads
            .lock()
            .values()
            .any(|thread| thread.is_abandoned())
    }

    fn get_coordinator(&self) -> Option<Arc<GCCoordinator>> {
        let guard = self.coordinator.lock();
        guard.as_ref()?.upgrade()
    }
}

impl super::ThreadManagerBackend for ThreadManager {
    type Guard<'a> = StopTheWorldGuard<'a>;

    /// Register a new thread with the thread manager.
    /// Returns the managed thread ID assigned to this thread.
    fn register_thread(&self) -> ArenaId {
        let managed_id_u64 = allocate_managed_thread_id(&NEXT_GLOBAL_THREAD_ID);
        let managed_id = ArenaId::new(managed_id_u64);

        let thread_info = Arc::new(ManagedThread::new(thread::current(), managed_id));

        // INVARIANT: F1.StwParked — a newly registering executor must not appear after the
        // collector has counted participants. A previously registered caller can still join a pending stop while
        // waiting for the coordination lock.
        let coordination = loop {
            if let Some(guard) = self.gc_coordination.try_lock() {
                break guard;
            }
            #[cfg(test)]
            REGISTER_WAIT_TEST_HOOK.with(|hook| {
                if let Some(callback) = hook.borrow_mut().take() {
                    callback();
                }
            });
            if let Some(id) = self.current_thread_id()
                && let Some(coordinator) = self.get_coordinator()
            {
                self.safe_point(id, &coordinator);
            }
            thread::yield_now();
        };
        {
            let mut threads = self.threads.lock_after(coordination.held_level());
            threads.insert(managed_id, thread_info);
        }

        // Cache the managed ID in thread-local storage
        MANAGED_THREAD_ID.set(Some(managed_id));

        // Defensive: clear any leaked state from a previous test on this OS thread
        IS_PERFORMING_GC.set(false);

        register_arena(managed_id, self.world_stopped.clone());
        drop(coordination);

        managed_id
    }

    /// Register a new thread with tracing support
    fn register_thread_traced(&self, tracer: &mut Tracer, name: &str) -> ArenaId {
        let managed_id = self.register_thread();
        tracer.trace_thread_create(0, managed_id, name);
        managed_id
    }

    /// Unregister a thread (called when thread exits).
    fn unregister_thread(&self, managed_id: ArenaId) {
        let mut threads = self.threads.lock();
        if let Some(thread) = threads.get(&managed_id) {
            thread.set_state(ThreadState::Exited);
        }
        threads.remove(&managed_id);

        // Clear thread-local cache
        MANAGED_THREAD_ID.set(None);

        // The Executor or extracted ArenaGuard removes the exact registry entry
        // separately, before draining existing leases. Removal prevents new
        // leases; storage is destroyed only after drain completes, and retained
        // if cleanup is incomplete or unwinds.

        #[cfg(feature = "multithreading")]
        {
            // ALWAYS notify the coordinator when a thread exits, regardless of
            // safepoint count. The GC initiator in request_stop_the_world waits
            // for threads_at_safepoint >= thread_count - 1. When a thread exits,
            // thread_count decreases, potentially satisfying the condition. If we
            // don't notify, the initiator stays blocked on the condvar forever.
            self.all_threads_stopped.notify_all();
        }
    }

    /// Unregister a thread with tracing support
    fn unregister_thread_traced(&self, managed_id: ArenaId, tracer: &mut Tracer) {
        tracer.trace_thread_exit(0, managed_id);
        self.unregister_thread(managed_id);
    }

    /// Get the current thread's managed ID.
    /// Returns None if the thread is not registered.
    fn current_thread_id(&self) -> Option<ArenaId> {
        // Try thread-local cache first
        let cached_id = MANAGED_THREAD_ID.get();
        if let Some(id) = cached_id {
            return Some(id);
        }

        // Fallback to linear search
        let native_id = thread::current().id();
        let threads = self.threads.lock();
        let managed_id = threads
            .values()
            .find(|t| t.os_thread.id() == native_id)
            .map(|t| t.managed_id);

        // Update cache if found
        if managed_id.is_some() {
            MANAGED_THREAD_ID.set(managed_id);
        }

        managed_id
    }

    /// Get the number of currently active threads.
    fn thread_count(&self) -> usize {
        self.threads.lock().len()
    }

    fn is_gc_stop_requested(&self) -> bool {
        self.gc_stop_requested.load(Ordering::Acquire)
    }

    fn safe_point(&self, managed_id: ArenaId, coordinator: &GCCoordinator) {
        if !self.is_gc_stop_requested() {
            return;
        }

        if IS_PERFORMING_GC.get() {
            return;
        }

        // A writer must remain running until its guard drops. Marking traces
        // ThreadSafeLock contents under a read lock, so parking here would leave
        // the collector unable to acquire that lock.
        if has_active_thread_safe_write_guard() {
            return;
        }

        // Safepoint visibility guarantee: flush deferred write-barrier entries
        // before this thread is counted as stopped.
        flush_write_barrier_buffer();

        let thread_info = {
            let threads = self.threads.lock();
            threads.get(&managed_id).cloned()
        };

        let Some(thread) = thread_info else {
            return;
        };
        loop {
            thread.set_state(ThreadState::AtSafePoint);
            self.threads_at_safepoint.fetch_add(1, Ordering::SeqCst);
            self.all_threads_stopped.notify_all();

            loop {
                let command = {
                    let _profile = dotnet_profiler::activity(
                        dotnet_profiler::Activity::GcSafepoint,
                        dotnet_profiler::Detail::NONE,
                    );
                    coordinator.wait_for_command_or_resume(managed_id, &self.gc_stop_requested)
                };
                let Some(command) = command else {
                    break;
                };
                // Arm the guard before executing so that a panic inside
                // `execute_gc_command` still delivers the finish signal to the
                // GC initiator, preventing it from blocking in
                // `wait_on_other_arenas` forever.
                let completion_guard = CommandCompletionGuard::new(managed_id, coordinator);
                let _profile = dotnet_profiler::activity(
                    dotnet_profiler::Activity::GcPhase,
                    crate::gc::coordinator::gc_phase_detail(&command),
                );
                self.execute_gc_command(command, coordinator);
                let _disarmed_guard = completion_guard.disarm();
                coordinator.command_finished(managed_id);
            }

            self.threads_at_safepoint.fetch_sub(1, Ordering::SeqCst);
            thread.set_state(ThreadState::Running);
            // A second collector may have requested its stop after this thread saw the first
            // one end, and counted it as stopped. Its store of the request and this subtraction
            // are both sequentially consistent: either its count excludes this thread, or the
            // load below sees the request and the thread stops again before it runs anything.
            if !self.gc_stop_requested.load(Ordering::SeqCst) {
                break;
            }
        }
    }

    fn execute_gc_command(&self, command: GCCommand, coordinator: &GCCoordinator) {
        execute_gc_command_for_current_thread(command, coordinator);
    }

    fn safe_point_traced(
        &self,
        managed_id: ArenaId,
        coordinator: &GCCoordinator,
        tracer: &mut Tracer,
        location: &str,
    ) {
        if tracer.is_enabled() && self.is_gc_stop_requested() {
            tracer.trace_thread_safepoint(0, managed_id, location);
        }
        self.safe_point(managed_id, coordinator);
    }

    fn request_stop_the_world(&self) -> Self::Guard<'_> {
        assert!(
            !has_active_thread_safe_write_guard(),
            "cannot initiate stop-the-world collection while holding a ThreadSafeLock write guard",
        );

        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::GcWait,
            dotnet_profiler::static_text("stop the world"),
        );
        let start_time = Instant::now();
        const WARN_TIMEOUT: Duration = Duration::from_secs(1);
        #[cfg(feature = "multithreading")]
        const WAIT_RECHECK_INTERVAL: Duration = Duration::from_millis(10);
        let mut warned = false;

        // Signal all threads to stop.
        // Multiple threads might do this simultaneously, which is fine.
        {
            let _wake = self.retired_wake.lock();
            self.gc_stop_requested.store(true, Ordering::SeqCst);
        }
        self.wake_source.notify();

        // Initiator thread may not pass through `safe_point`, so flush its
        // deferred write-barrier buffer explicitly before waiting for mark.
        flush_write_barrier_buffer();

        // Panic guard: if anything below panics before we hand ownership to
        // `StopTheWorldGuard`, resume threads so they are never left hanging.
        // Disarmed only on the successful return path via `panic_guard.disarm()`.
        let panic_guard = ResumeOnPanic::new(self);

        let mut guard = loop {
            if let Some(g) = self.gc_coordination.try_lock() {
                debug_assert_top_level_gc_lock_order!(
                    self,
                    "ThreadManager::request_stop_the_world"
                );
                break g;
            }

            #[cfg(test)]
            STW_COORDINATION_WAIT_TEST_HOOK.with(|hook| {
                if let Some(callback) = hook.borrow_mut().take() {
                    callback();
                }
            });

            // Another initiator holding the coordination lock is waiting for this thread to
            // park. A registering thread holds it only briefly, and parking for it would
            // deadlock: this thread's own request is the stop it would wait out.
            if self.stw_initiator_holds_lock.load(Ordering::Acquire)
                && let Some(id) = self.current_thread_id()
                && let Some(coordinator) = self.get_coordinator()
            {
                self.safe_point(id, &coordinator);
            }
            thread::yield_now();
        };
        self.stw_initiator_holds_lock.store(true, Ordering::Release);
        // A previous initiator's resume can clear the request while this one waits for the
        // lock; re-assert it now that no other initiator can resume.
        {
            let _wake = self.retired_wake.lock();
            self.gc_stop_requested.store(true, Ordering::SeqCst);
        }
        self.wake_source.notify();

        // Declared after the lock, so an unwind returns the arenas before another collector can
        // claim them.
        let mut held = HeldArenas::default();
        loop {
            let (thread_count, current_id) = {
                let native_id = thread::current().id();
                let threads = self.threads.lock_after(guard.held_level());
                let current_id = MANAGED_THREAD_ID.get().or_else(|| {
                    threads
                        .values()
                        .find(|t| t.os_thread.id() == native_id)
                        .map(|t| t.managed_id)
                });
                if current_id.is_some() {
                    MANAGED_THREAD_ID.set(current_id);
                }
                for thread in threads.values() {
                    if Some(thread.managed_id) != current_id {
                        held.claim(thread);
                    }
                }
                (threads.len(), current_id)
            };
            let target_stopped = if current_id.is_some() {
                thread_count.saturating_sub(1)
            } else {
                thread_count
            };

            // Sequentially consistent, for a thread that is leaving `safe_point`.
            if self.threads_at_safepoint.load(Ordering::SeqCst) + held.len() >= target_stopped {
                break;
            }

            if !warned && start_time.elapsed() > WARN_TIMEOUT {
                warn!("[GC WARNING] Stop-the-world pause taking longer than expected:");
                warn!("  Total threads: {}", thread_count);
                warn!(
                    "  Threads at safe point: {}",
                    self.threads_at_safepoint.load(Ordering::Acquire)
                );

                let threads = self.threads.lock_after(guard.held_level());
                warn!("  Threads not at safe point:");
                for (tid, thread) in threads.iter() {
                    if !matches!(
                        thread.get_state(),
                        Ok(ThreadState::AtSafePoint
                            | ThreadState::NativeHeld
                            | ThreadState::AbandonedHeld)
                    ) {
                        warn!(
                            "    - Thread ID {}: {:?} (native: {:?})",
                            tid,
                            thread.get_state(),
                            thread.os_thread.id()
                        );
                    }
                }
                drop(threads);
                warned = true;
            }

            // Re-check periodically to avoid a lost-notify deadlock window:
            // thread_count / threads_at_safepoint are updated outside
            // gc_coordination, so a notify can race with this wait call.
            #[cfg(feature = "multithreading")]
            {
                self.all_threads_stopped
                    .wait_for(guard.raw_mut(), WAIT_RECHECK_INTERVAL);
            }
            #[cfg(not(feature = "multithreading"))]
            {
                self.all_threads_stopped.wait(guard.raw_mut());
            }
        }

        if warned {
            warn!(
                "[GC] Stop-the-world completed after {} ms",
                start_time.elapsed().as_millis()
            );
        }

        // Disarm: StopTheWorldGuard takes over responsibility for resume.
        let _disarmed_guard = panic_guard.disarm();
        StopTheWorldGuard::new(self, held, guard, start_time)
    }

    fn request_stop_the_world_traced(&self, tracer: &mut Tracer) -> Self::Guard<'_> {
        let thread_count = self.thread_count();
        if tracer.is_enabled() {
            tracer.trace_stw_start(0, thread_count);
        }
        self.request_stop_the_world()
    }
}

pub struct StopTheWorldGuard<'a> {
    manager: &'a ThreadManager,
    /// Returned after the drop below has resumed the other threads, and before the lock is
    /// released, so no other collector claims an arena in between.
    held: HeldArenas,
    _lock: OrderedMutexGuard<'a, levels::GcCoordination, ()>,
    start_time: Instant,
}

impl<'a> StopTheWorldGuard<'a> {
    pub(super) fn new(
        manager: &'a ThreadManager,
        held: HeldArenas,
        lock: OrderedMutexGuard<'a, levels::GcCoordination, ()>,
        start_time: Instant,
    ) -> Self {
        IS_PERFORMING_GC.set(true);
        manager.world_stopped.store(true, Ordering::Release);
        Self {
            manager,
            held,
            _lock: lock,
            start_time,
        }
    }

    pub(crate) fn held_arenas(&mut self) -> &mut HeldArenas {
        &mut self.held
    }
}

impl STWGuardOps for StopTheWorldGuard<'_> {
    fn elapsed_micros(&self) -> u64 {
        self.start_time.elapsed().as_micros() as u64
    }
}

impl Drop for StopTheWorldGuard<'_> {
    fn drop(&mut self) {
        // Ensure IS_PERFORMING_GC is always cleared even if resume_threads
        // panics, so the thread-local flag is never left in a stale "true" state.
        // GcFlagGuard is declared before the resume call so it is dropped last
        // (reverse declaration order), guaranteeing the flag is cleared on both
        // the normal path and any panic unwind from resume_threads.
        struct GcFlagGuard;
        impl Drop for GcFlagGuard {
            fn drop(&mut self) {
                IS_PERFORMING_GC.set(false);
            }
        }
        let _flag_guard = GcFlagGuard;
        self.manager.resume_threads();
        // _flag_guard drops here (or on unwind), clearing IS_PERFORMING_GC.
    }
}

/// Marker type for an armed [`ResumeOnPanic`] guard.
pub(super) struct ResumeOnPanicArmed;

/// Marker type for a disarmed [`ResumeOnPanic`] guard.
pub(super) struct ResumeOnPanicDisarmed;

pub(super) trait ResumeOnPanicState {
    const RESUME_ON_DROP: bool;
}

impl ResumeOnPanicState for ResumeOnPanicArmed {
    const RESUME_ON_DROP: bool = true;
}

impl ResumeOnPanicState for ResumeOnPanicDisarmed {
    const RESUME_ON_DROP: bool = false;
}

/// RAII panic guard used inside [`ThreadManager::request_stop_the_world`].
///
/// Calls [`ThreadManager::resume_threads`] on drop unless explicitly
/// [`disarm`](Self::disarm)ed, ensuring threads are never left suspended if the
/// caller unwinds before handing responsibility to [`StopTheWorldGuard`].
///
/// # Composition
/// This guard intentionally mirrors the `disarm()`-before-handover discipline
/// used by other panic-safe GC drop guards in the codebase.
/// `Executor::perform_full_gc` composes this with
/// `gc::coordinator::GcCycleGuard`, which guarantees `CollectionSession`
/// cleanup runs before `StopTheWorldGuard` drop on unwind.
pub(super) struct ResumeOnPanic<'m, State: ResumeOnPanicState> {
    manager: &'m ThreadManager,
    _state: PhantomData<State>,
}

impl<'m> ResumeOnPanic<'m, ResumeOnPanicArmed> {
    /// Create a new armed guard for `manager`.
    pub(super) fn new(manager: &'m ThreadManager) -> Self {
        Self {
            manager,
            _state: PhantomData,
        }
    }

    /// Disarm the guard so that `Drop` does **not** call `resume_threads`.
    ///
    /// Call this on the normal completion path once [`StopTheWorldGuard`] has
    /// taken over responsibility for resuming threads.
    pub(super) fn disarm(self) -> ResumeOnPanic<'m, ResumeOnPanicDisarmed> {
        let this = ManuallyDrop::new(self);
        ResumeOnPanic {
            manager: this.manager,
            _state: PhantomData,
        }
    }
}

impl<State: ResumeOnPanicState> Drop for ResumeOnPanic<'_, State> {
    fn drop(&mut self) {
        if State::RESUME_ON_DROP {
            // Scope exited while still `Armed` — either the caller panicked
            // or forgot to transfer ownership to StopTheWorldGuard.
            // Resume threads so none are left hanging at a safe point forever.
            self.manager.resume_threads();
        }
    }
}

fn record_found_cross_arena_refs(coordinator: &GCCoordinator) {
    for reference in take_found_cross_arena_refs() {
        let identity = reference.identity();
        // Exact-registration lease: a replacement registration of the same ID is rejected
        // here, before the pointer is used. There is no wildcard generation under STW.
        if let Some(_lease) = try_acquire_lease_for_identity(identity) {
            // F8.LockOrderRespected: the registry read is already released; no
            // lease drain is performed while taking the coordinator refs lock.
            // This lease prevents teardown through enqueue, not collection/rooting.
            coordinator.record_cross_arena_ref(reference);
        } else {
            warn!(
                "Ignoring found cross-arena reference to unavailable arena registration {:?} (generation {})",
                identity.arena_id, identity.generation
            );
        }
    }
}

/// Executes a collector's command on the current thread's own arena.
pub fn execute_gc_command_for_current_thread(command: GCCommand, coordinator: &GCCoordinator) {
    let sweep = matches!(command, GCCommand::Sweep(SweepPhaseCommand::Sweep));
    crate::gc::arena::with_current(|arena| {
        if let Some(arena) = arena {
            execute_gc_command(get_current_thread_id(), arena, command, coordinator);
            if sweep {
                COMPLETED_SWEEPS.set(COMPLETED_SWEEPS.get().wrapping_add(1));
            }
        }
    });
}

/// Executes a collector's command on `arena`, which belongs to the thread `owner`. That is the
/// current thread, or one in native code whose arena the current thread holds.
pub(crate) fn execute_gc_command(
    owner: ArenaId,
    arena: &mut GCArena,
    command: GCCommand,
    coordinator: &GCCoordinator,
) {
    match command {
        GCCommand::Mark(mark_command) => match mark_command {
            MarkPhaseCommand::All => {
                set_currently_tracing(Some(owner));

                #[cfg(feature = "bench-instrumentation")]
                let clear_cross_arena_roots_start = Instant::now();
                // `cross_arena_roots` is a manually traced root, so every edit to it
                // goes through `mutate_root` (the root barrier).
                arena.mutate_root(|_, c| {
                    c.stack.local.heap.cross_arena_roots.borrow_mut().clear();
                    // All owners complete MarkAll before activation begins.
                    c.stack.shared.gc_handles.reset_dependents();
                });
                #[cfg(feature = "bench-instrumentation")]
                dotnet_metrics::record_active_gc_trace_root_timing(
                    "mark_all.clear_cross_arena_roots",
                    clear_cross_arena_roots_start.elapsed(),
                );

                #[cfg(feature = "bench-instrumentation")]
                let finish_marking_start = Instant::now();
                let _ = arena.finish_marking();
                // Do not finalize or sweep yet.
                #[cfg(feature = "bench-instrumentation")]
                dotnet_metrics::record_active_gc_trace_root_timing(
                    "mark_all.finish_marking",
                    finish_marking_start.elapsed(),
                );

                set_currently_tracing(None);

                #[cfg(feature = "bench-instrumentation")]
                let harvest_cross_arena_refs_start = Instant::now();
                record_found_cross_arena_refs(coordinator);
                #[cfg(feature = "bench-instrumentation")]
                dotnet_metrics::record_active_gc_trace_root_timing(
                    "mark_all.harvest_cross_arena_refs",
                    harvest_cross_arena_refs_start.elapsed(),
                );
            }
            MarkPhaseCommand::Dependents => {
                if let Some(marked) = arena.finish_marking() {
                    let mut changed = false;
                    marked.finalize(|fc, c| {
                        // SAFETY: F1.StwParked — no mutator runs, and `fc` belongs to `owner`.
                        changed =
                            unsafe { c.stack.shared.gc_handles.activate_dependents(owner, fc) };
                    });
                    if changed {
                        coordinator
                            .dependents_changed
                            .store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
            MarkPhaseCommand::TraceDependents => {
                set_currently_tracing(Some(owner));
                arena.mutate_root(|_, _| {});
                let _ = arena.finish_marking();
                set_currently_tracing(None);
                record_found_cross_arena_refs(coordinator);
            }
            MarkPhaseCommand::Objects(ptrs) => {
                set_currently_tracing(Some(owner));

                #[cfg(feature = "bench-instrumentation")]
                let install_roots_start = Instant::now();
                // `cross_arena_roots` is a manually traced root; publishing after
                // marking began must go through the root barrier or the second
                // `finish_marking` may not retrace it.
                arena.mutate_root(|_, c| {
                    for reference in ptrs {
                        let identity = reference.identity();
                        if identity.arena_id != owner || c.stack.arena_identity != Some(identity) {
                            warn!("Ignoring cross-arena mark command for registration {:?} in arena {:?} (registration {:?})", identity, owner, c.stack.arena_identity);
                            continue;
                        }
                        let Some(_lease) = try_acquire_lease_for_identity(identity) else {
                            warn!("Ignoring cross-arena mark command for unavailable arena registration {:?} (generation {})", identity.arena_id, identity.generation);
                            continue;
                        };
                        // SAFETY: F1.ArenaGenerationMatch, F6.NoEscapeAcrossArena —
                        // identity is checked against this owning arena and an exact
                        // live lease before conversion. The retained pointer was
                        // captured from this registration; STW excludes sweep during
                        // fixed-point marking, and `arena` is the owning arena. The lease itself is not a GC root; the root is
                        // published through `mutate_root` (the root barrier).
                        let ptr = unsafe { ObjectPtr::from_opaque(reference.ptr()) };
                        c.stack.local.heap.cross_arena_roots.borrow_mut().insert(ptr);
                    }
                });
                #[cfg(feature = "bench-instrumentation")]
                dotnet_metrics::record_active_gc_trace_root_timing(
                    "mark_objects.install_cross_arena_roots",
                    install_roots_start.elapsed(),
                );

                #[cfg(feature = "bench-instrumentation")]
                let finish_marking_start = Instant::now();
                let _ = arena.finish_marking();
                // Do not finalize or sweep yet.
                #[cfg(feature = "bench-instrumentation")]
                dotnet_metrics::record_active_gc_trace_root_timing(
                    "mark_objects.finish_marking",
                    finish_marking_start.elapsed(),
                );

                set_currently_tracing(None);

                #[cfg(feature = "bench-instrumentation")]
                let harvest_cross_arena_refs_start = Instant::now();
                record_found_cross_arena_refs(coordinator);
                #[cfg(feature = "bench-instrumentation")]
                dotnet_metrics::record_active_gc_trace_root_timing(
                    "mark_objects.harvest_cross_arena_refs",
                    harvest_cross_arena_refs_start.elapsed(),
                );
            }
        },
        GCCommand::Sweep(sweep_command) => match sweep_command {
            SweepPhaseCommand::ClearWeak => {
                if let Some(marked) = arena.finish_marking() {
                    crate::gc::clear_weak_arena(marked);
                }
            }
            SweepPhaseCommand::Finalize => {
                #[cfg(test)]
                finalize_test_hook(FinalizeStage::Before);
                // Ensure we are in Marked phase
                if let Some(marked) = arena.finish_marking() {
                    crate::gc::finalize_arena(marked);
                }
                #[cfg(test)]
                finalize_test_hook(FinalizeStage::After);
            }
            SweepPhaseCommand::ClearLongWeak => {
                if let Some(marked) = arena.finish_marking() {
                    crate::gc::finish_finalization_arena(marked);
                }
            }
            // Finish the collection (finalize and sweep)
            SweepPhaseCommand::Sweep => arena.finish_cycle(),
        },
    }
}

thread_local! {
    // Owner-local progress: only a completed Sweep command advances this boundary.
    static COMPLETED_SWEEPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) fn completed_sweeps() -> u64 {
    COMPLETED_SWEEPS.get()
}

/// Where a thread is relative to its own `Finalize` command.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinalizeStage {
    Before,
    After,
}

#[cfg(test)]
use std::sync::Arc as StdArc;

#[cfg(test)]
type FinalizeHook = StdArc<dyn Fn(FinalizeStage) + Send + Sync>;

/// Lets a test order the arenas' `Finalize` commands, which the coordinator otherwise runs
/// concurrently. The hook runs on whichever thread executes the command and must identify
/// itself (for example by `std::thread::current().id()`).
#[cfg(test)]
pub(crate) static FINALIZE_TEST_HOOK: std::sync::Mutex<Option<FinalizeHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
fn finalize_test_hook(stage: FinalizeStage) {
    let hook = FINALIZE_TEST_HOOK.lock().unwrap().clone();
    if let Some(hook) = hook {
        hook(stage);
    }
}

#[cfg(all(test, feature = "multithreading"))]
mod tests {
    use super::*;
    use crate::threading::ThreadManagerOps;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn stop_and_resume_publications_wake_registered_endpoints() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));
        let endpoint = Arc::new(WakeEndpoint::new());
        let _subscription = manager.subscribe_wake(&endpoint);
        let initial = endpoint.observe();

        let guard = manager.request_stop_the_world();
        assert!(manager.is_gc_stop_requested());
        let stopped = endpoint.observe();
        assert!(
            stopped >= initial + 2,
            "initial and reasserted stops publish wakes"
        );

        drop(guard);
        assert!(!manager.is_gc_stop_requested());
        assert!(
            endpoint.observe() > stopped,
            "resume publication wakes subscribers"
        );
    }

    #[test]
    fn registration_waits_until_stopped_world_resumes() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));
        let guard = manager.request_stop_the_world();
        assert!(manager.world_stopped.load(Ordering::Acquire));
        let (attempt_tx, attempt_rx) = mpsc::channel();
        let (registered_tx, registered_rx) = mpsc::channel();
        let other = manager.clone();
        let child = thread::spawn(move || {
            REGISTER_WAIT_TEST_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    attempt_tx.send(()).unwrap();
                }))
            });
            let id = other.register_thread();
            registered_tx.send(()).unwrap();
            other.unregister_thread(id);
        });
        attempt_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(manager.thread_count(), 0);
        assert!(registered_rx.try_recv().is_err());
        drop(guard);
        registered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        child.join().unwrap();
        assert!(!manager.world_stopped.load(Ordering::Acquire));
    }

    /// Harvest preserves a
    /// live identity and discards a queued stale generation before conversion.
    #[test]
    fn arena_lifetime_harvest_rejects_stale_registration() {
        use dotnet_utils::gc::{
            CrossArenaRef, OpaqueObjectPtr, ThreadSafeLock, record_cross_arena_ref,
            try_acquire_lease, unregister_arena,
        };
        use dotnet_value::{
            object::{HeapStorage, ObjectInner},
            string::CLRString,
        };
        use gc_arena::{Arena, Gc, Rootable};

        let id = ArenaId::new(8_001_043);
        let flag = Arc::new(AtomicBool::new(false));
        register_arena(id, Arc::clone(&flag));
        let identity = try_acquire_lease(id).unwrap().identity();
        let arena = Arena::<Rootable![()]>::new(|_| ());
        let ptr = arena.mutate(|gc, _| {
            let obj = Gc::new(
                gc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("harvest")),
                    id,
                )),
            );
            // SAFETY: F11.ObjectPointerThreadSafe — pointer comes directly from
            // the live GC object of the required concrete lock/pointee type.
            unsafe { OpaqueObjectPtr::from_raw(Gc::as_ptr(obj).cast()) }
        });
        // SAFETY: F1.ArenaGenerationMatch — this allocation was made under
        // the captured registration; it remains allocated during both checks.
        let reference = unsafe { CrossArenaRef::new(identity, ptr) };
        let coordinator = GCCoordinator::new(Arc::clone(&flag));
        let session = coordinator.begin_collection().unwrap();

        set_currently_tracing(Some(ArenaId::new(8_001_044)));
        assert!(record_cross_arena_ref(reference));
        assert!(record_cross_arena_ref(reference));
        set_currently_tracing(None);
        record_found_cross_arena_refs(&coordinator);
        let mut found = coordinator.take_recorded_refs_for_test();
        assert_eq!(
            found.remove(&id).unwrap(),
            std::collections::HashSet::from([reference])
        );
        assert!(found.is_empty());
        session.finish();

        set_currently_tracing(Some(ArenaId::new(8_001_044)));
        assert!(record_cross_arena_ref(reference));
        set_currently_tracing(None);
        unregister_arena(id);
        register_arena(id, Arc::clone(&flag));
        assert_ne!(try_acquire_lease(id).unwrap().identity(), identity);
        let session = coordinator.begin_collection().unwrap();
        record_found_cross_arena_refs(&coordinator);
        assert!(coordinator.take_recorded_refs_for_test().is_empty());

        session.finish();
        unregister_arena(id);
        drop(arena);
    }

    /// Compact managed-ID exhaustion.
    #[test]
    fn managed_id_exhaustion() {
        let first = AtomicU64::new(1);
        assert_eq!(allocate_managed_thread_id(&first), 1);
        assert_eq!(allocate_managed_thread_id(&first), 2);
        let counter = AtomicU64::new(65535);
        assert_eq!(allocate_managed_thread_id(&counter), 65535);
        for _ in 0..2 {
            let exhausted = std::panic::catch_unwind(|| allocate_managed_thread_id(&counter));
            let message = exhausted.expect_err("managed ID 65536 was issued");
            assert!(
                message
                    .downcast_ref::<String>()
                    .unwrap()
                    .contains("managed thread ID exhaustion")
            );
            assert_eq!(counter.load(Ordering::Relaxed), 65536);
        }
        for invalid in [0, u64::MAX] {
            let counter = AtomicU64::new(invalid);
            assert!(std::panic::catch_unwind(|| allocate_managed_thread_id(&counter)).is_err());
            assert_eq!(counter.load(Ordering::Relaxed), invalid);
        }
    }

    // ---------------------------------------------------------------------------
    // Helpers — `ResumeOnPanic` is defined at module level (above) and is
    // available here via `use super::*`.
    // ---------------------------------------------------------------------------

    #[test]
    fn stw_guard_drop_resets_gc_flags() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));

        assert!(!manager.is_gc_stop_requested());
        assert!(!IS_PERFORMING_GC.get());

        {
            let _guard = manager.request_stop_the_world();
            assert!(manager.is_gc_stop_requested());
            assert!(IS_PERFORMING_GC.get());
        }

        assert!(!manager.is_gc_stop_requested());
        assert!(!IS_PERFORMING_GC.get());
    }

    #[test]
    fn stw_guard_holds_gc_coordination_lock_until_drop() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));
        let first_guard = manager.request_stop_the_world();

        let manager_clone = Arc::clone(&manager);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let join = thread::spawn(move || {
            let _second_guard = manager_clone.request_stop_the_world();
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        });

        assert!(
            entered_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "second request_stop_the_world unexpectedly acquired coordination lock early"
        );

        drop(first_guard);

        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second request_stop_the_world did not acquire coordination lock after drop");
        release_tx.send(()).unwrap();
        join.join().unwrap();
    }

    /// A registered initiator that finds the coordination lock held by a registering thread
    /// must not park at its own safepoint: no other initiator exists to resume it.
    #[test]
    fn registered_initiator_waits_out_registration_without_parking() {
        let stw_flag = Arc::new(AtomicBool::new(false));
        let manager = ThreadManager::new(stw_flag.clone());
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));
        manager.set_coordinator(Arc::downgrade(&coordinator));

        let initiator_manager = Arc::clone(&manager);
        let initiator_coordinator = Arc::clone(&coordinator);
        let (registered_tx, registered_rx) = mpsc::channel();
        let (locked_tx, locked_rx) = mpsc::channel::<()>();
        let (contended_tx, contended_rx) = mpsc::channel();
        let (stopped_tx, stopped_rx) = mpsc::channel();
        let initiator = thread::spawn(move || {
            let id = initiator_manager.register_thread();
            initiator_coordinator.register_arena(dotnet_utils::gc::ArenaHandle::new(id));
            registered_tx.send(()).unwrap();
            locked_rx.recv().unwrap();
            STW_COORDINATION_WAIT_TEST_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || contended_tx.send(()).unwrap()));
            });
            drop(initiator_manager.request_stop_the_world());
            stopped_tx.send(()).unwrap();
            initiator_coordinator.unregister_arena(id);
            initiator_manager.unregister_thread(id);
        });
        registered_rx.recv().unwrap();
        // Stands in for another thread's `register_thread` holding the coordination lock.
        let registration = manager.gc_coordination.try_lock().unwrap();
        locked_tx.send(()).unwrap();
        contended_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("registered initiator must observe the held coordination lock");
        drop(registration);

        let stopped = stopped_rx.recv_timeout(Duration::from_secs(5));
        if stopped.is_err() {
            manager.resume_threads();
        }
        initiator.join().unwrap();
        stopped.expect("the initiator parked waiting for its own stop request");
    }

    /// The previous initiator's resume clears the stop request while a second initiator waits
    /// for the lock; the second must re-assert it before counting parked threads.
    #[test]
    fn queued_initiator_reasserts_stop_request_after_previous_resume() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));
        let first_guard = manager.request_stop_the_world();
        let second_manager = Arc::clone(&manager);
        let (contended_tx, contended_rx) = mpsc::channel();
        let second = thread::spawn(move || {
            STW_COORDINATION_WAIT_TEST_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || contended_tx.send(()).unwrap()));
            });
            let _guard = second_manager.request_stop_the_world();
            second_manager.is_gc_stop_requested()
        });
        contended_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second initiator must contend on the coordination lock");
        drop(first_guard);
        assert!(
            second.join().unwrap(),
            "the second stop-the-world ran without a stop request"
        );
    }

    #[test]
    fn request_stop_the_world_rejects_active_thread_safe_write_guard() {
        use dotnet_utils::gc::ThreadSafeLock;
        use gc_arena::{Arena, Gc, Rootable};
        use std::panic;

        type TestArena = Arena<Rootable![Gc<'_, ThreadSafeLock<i32>>]>;

        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));
        let mut arena = TestArena::new(|mc| Gc::new(mc, ThreadSafeLock::new(0)));
        arena.mutate_root(|mc, lock| {
            let _writer = ThreadSafeLock::borrow_mut(*lock, mc);
            let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
                let _guard = manager.request_stop_the_world();
            }));

            let payload = result.expect_err(
                "stop-the-world collection must reject an active ThreadSafeLock writer",
            );
            let message = if let Some(message) = payload.downcast_ref::<&str>() {
                *message
            } else if let Some(message) = payload.downcast_ref::<String>() {
                message.as_str()
            } else {
                "<non-string panic payload>"
            };
            assert!(
                message.contains(
                    "cannot initiate stop-the-world collection while holding a ThreadSafeLock write guard"
                ),
                "unexpected panic payload: {message}",
            );
        });

        assert!(!manager.is_gc_stop_requested());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn lock_order_request_stop_the_world_rejects_inverted_top_level_order() {
        use std::panic;

        // Simulate a caller requesting STW while the coordinator reports an
        // active collection but the current thread does not hold
        // GCCoordinator::collection_lock.
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(true)));

        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let _guard = manager.request_stop_the_world();
        }));

        let panic_payload =
            result.expect_err("inverted top-level lock order must panic in debug builds");
        let message = if let Some(msg) = panic_payload.downcast_ref::<&str>() {
            (*msg).to_string()
        } else if let Some(msg) = panic_payload.downcast_ref::<String>() {
            msg.clone()
        } else {
            "<non-string panic payload>".to_string()
        };

        assert!(
            message.contains("top-level lock order violation"),
            "unexpected panic payload: {message}"
        );
        assert!(
            !manager.is_gc_stop_requested(),
            "panic guard must clear gc_stop_requested on unwind"
        );
    }

    /// `resume_threads` is idempotent: calling it multiple times must not panic
    /// and must leave `gc_stop_requested` cleared.
    #[test]
    fn resume_threads_is_idempotent() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));

        // Prime the flag as if STW was in progress.
        manager.gc_stop_requested.store(true, Ordering::Release);
        assert!(manager.is_gc_stop_requested());

        manager.resume_threads();
        assert!(!manager.is_gc_stop_requested());

        // Second call: must be a no-op, not a panic or corruption.
        manager.resume_threads();
        assert!(!manager.is_gc_stop_requested());
    }

    /// When the `ResumeOnPanic` guard is armed and then dropped (simulating an
    /// unwind before `StopTheWorldGuard` is constructed), it calls
    /// `resume_threads` so that no other thread hangs waiting for resume.
    #[test]
    fn stw_panic_guard_armed_resumes_threads_on_drop() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));

        // Simulate: gc_stop_requested was set by request_stop_the_world, then
        // a panic fires before the StopTheWorldGuard is returned.
        manager.gc_stop_requested.store(true, Ordering::Release);
        assert!(manager.is_gc_stop_requested());

        {
            let _guard = ResumeOnPanic::new(&manager);
            // Drop without disarming → resume_threads() is called.
        }

        assert!(
            !manager.is_gc_stop_requested(),
            "armed ResumeOnPanic must clear gc_stop_requested on drop"
        );
    }

    /// When the `ResumeOnPanic` guard is disarmed (normal STW success path),
    /// dropping it must NOT call `resume_threads` again.
    #[test]
    fn stw_panic_guard_disarmed_does_not_resume_on_drop() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));

        manager.gc_stop_requested.store(true, Ordering::Release);

        {
            let guard = ResumeOnPanic::new(&manager);
            let _disarmed_guard = guard.disarm(); // disarm — StopTheWorldGuard takes ownership
            // Drop: disarmed state is a no-op, so resume_threads is NOT called.
        }

        // gc_stop_requested is still true: the guard was correctly disarmed and
        // did not interfere with the subsequent StopTheWorldGuard.
        assert!(
            manager.is_gc_stop_requested(),
            "disarmed ResumeOnPanic must not call resume_threads"
        );

        // Clean up.
        manager.resume_threads();
    }

    /// Dropping `StopTheWorldGuard` clears `IS_PERFORMING_GC` — the
    /// `GcFlagGuard` inside `Drop` ensures the flag is always reset.
    #[test]
    fn stw_guard_gc_flag_cleared_on_drop() {
        let manager = ThreadManager::new(Arc::new(AtomicBool::new(false)));

        IS_PERFORMING_GC.set(false);
        let guard = manager.request_stop_the_world();
        assert!(
            IS_PERFORMING_GC.get(),
            "IS_PERFORMING_GC must be true while guard is live"
        );

        drop(guard);
        assert!(
            !IS_PERFORMING_GC.get(),
            "IS_PERFORMING_GC must be false after StopTheWorldGuard drop"
        );
    }

    #[test]
    fn test_managed_thread_get_state_valid_and_invalid() {
        let managed_id = ArenaId::new(1);
        let thread = ManagedThread::new(thread::current(), managed_id);

        // Initial state should be Running (0)
        assert_eq!(thread.get_state(), Ok(ThreadState::Running));

        // Set to AtSafePoint (1)
        thread.set_state(ThreadState::AtSafePoint);
        assert_eq!(thread.get_state(), Ok(ThreadState::AtSafePoint));

        // Set to Exited (2)
        thread.set_state(ThreadState::Exited);
        assert_eq!(thread.get_state(), Ok(ThreadState::Exited));

        // The first value without a state
        thread.state.store(7, Ordering::Release);
        assert_eq!(thread.get_state(), Err(7));

        // Manually set to another invalid value
        thread.state.store(255, Ordering::Release);
        assert_eq!(thread.get_state(), Err(255));
    }

    // ------------------------------------------------------------------
    // Stress: register/unregister interleaved with repeated STW cycles
    //
    // N worker threads register, spin calling safe_point, then unregister.
    // An unregistered GC driver thread fires request_stop_the_world in a loop.
    // All threads must quiesce at each safepoint and resume cleanly; no
    // deadlocks, panics, or leaked gc_stop_requested state are permitted.
    // ------------------------------------------------------------------
    #[test]
    fn stress_register_unregister_interleaved_with_stw() {
        use std::sync::Arc as StdArc;
        use std::sync::Barrier;

        const WORKER_THREADS: usize = 3;
        const STW_CYCLES: usize = 5;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let manager = ThreadManager::new(stw_flag.clone());
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));
        manager.set_coordinator(Arc::downgrade(&coordinator));

        let barrier = StdArc::new(Barrier::new(WORKER_THREADS + 1));
        let done = Arc::new(AtomicBool::new(false));

        let mut handles = vec![];

        for _ in 0..WORKER_THREADS {
            let manager = Arc::clone(&manager);
            let coordinator = Arc::clone(&coordinator);
            let barrier = barrier.clone();
            let done = done.clone();
            handles.push(thread::spawn(move || {
                let managed_id = manager.register_thread();
                barrier.wait(); // synchronise: all workers registered before GC starts

                // Spin at safepoints until the GC driver signals completion.
                while !done.load(Ordering::Acquire) {
                    manager.safe_point(managed_id, &coordinator);
                    thread::yield_now();
                }

                // One final pass to drain any in-flight STW.
                manager.safe_point(managed_id, &coordinator);
                manager.unregister_thread(managed_id);
            }));
        }

        // GC driver is not a registered managed thread.
        barrier.wait();

        for _ in 0..STW_CYCLES {
            // Guard drop calls resume_threads(), clearing gc_stop_requested.
            let _guard = manager.request_stop_the_world();
        }

        // Tell workers to exit, then wake any still blocked in safe_point.
        done.store(true, Ordering::Release);
        manager.resume_threads();

        for h in handles {
            h.join().unwrap();
        }

        assert!(
            !manager.is_gc_stop_requested(),
            "gc_stop_requested must be clear after stress"
        );
        assert!(
            !IS_PERFORMING_GC.get(),
            "IS_PERFORMING_GC must be clear after stress"
        );
    }

    // ------------------------------------------------------------------
    // Stress: unregister during STW wait must not deadlock
    //
    // The GC driver waits for threads_at_safepoint >= thread_count.  When a
    // thread unregisters instead of hitting a safepoint, thread_count
    // decreases and all_threads_stopped is notified.  The driver must detect
    // the reduced thread count and proceed without hanging.
    // ------------------------------------------------------------------
    #[test]
    fn stress_unregister_during_stw_wait_does_not_deadlock() {
        use std::sync::Arc as StdArc;
        use std::sync::Barrier;

        const WORKER_THREADS: usize = 3;
        const ROUNDS: usize = 4;

        let stw_flag = Arc::new(AtomicBool::new(false));
        let manager = ThreadManager::new(stw_flag.clone());
        let coordinator = Arc::new(GCCoordinator::new(stw_flag));
        manager.set_coordinator(Arc::downgrade(&coordinator));

        for _ in 0..ROUNDS {
            let barrier = StdArc::new(Barrier::new(WORKER_THREADS + 1));

            let mut handles = vec![];

            for _ in 0..WORKER_THREADS {
                let manager = Arc::clone(&manager);
                let coordinator = Arc::clone(&coordinator);
                let barrier = barrier.clone();
                handles.push(thread::spawn(move || {
                    let managed_id = manager.register_thread();
                    barrier.wait(); // let GC driver start STW before we react

                    // Each worker either hits a safe_point OR simply unregisters
                    // without going through a safepoint, interleaved by thread
                    // scheduling.  Both paths must allow the GC driver to make
                    // forward progress (no hang).
                    manager.safe_point(managed_id, &coordinator);
                    manager.unregister_thread(managed_id);
                }));
            }

            // GC driver fires STW right after all workers are registered.
            barrier.wait();
            {
                let _guard = manager.request_stop_the_world();
                // Guard drops here: resume_threads() fires.
            }

            for h in handles {
                h.join().unwrap();
            }
        }

        assert!(!manager.is_gc_stop_requested());
        assert!(!IS_PERFORMING_GC.get());
    }
}
