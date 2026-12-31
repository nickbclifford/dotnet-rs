#![cfg(loom)]

//! Small loom model of the production stop-the-world handoff.
//!
//! Production threaded types are feature-gated out of the `cfg(loom)`,
//! `--no-default-features` build. This deliberately mirrors their relevant
//! Release/Acquire and RAII sequencing instead.

use dotnet_utils::sync::RwLock;
use loom::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering, fence},
    mpsc::{Receiver, Sender, channel},
};
use loom::thread;
use std::panic::{AssertUnwindSafe, catch_unwind};

const MUTATOR_COUNT: usize = 2;

/// Run every STW scenario with one collector/model thread and two mutators.
///
/// The explicit `None` assignments keep this test independent of cutoff
/// environment variables: only the population is bounded.
fn check_stw_model(f: impl Fn() + Send + Sync + 'static) {
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.preemption_bound = None;
    builder.max_permutations = None;
    builder.max_duration = None;
    builder.check(f);
}

struct Shared {
    /// Mirrors `GCCoordinator::stw_in_progress`.
    collection_active: AtomicBool,
    /// Mirrors `ThreadManager::gc_stop_requested`.
    stop_requested: AtomicBool,
    /// Mirrors `ThreadManager::threads_at_safepoint`.
    parked_mutators: AtomicUsize,
    mutator_heap_accesses: AtomicUsize,
    gc_heap_accesses: AtomicUsize,
    resumed_mutators: AtomicUsize,
}

impl Shared {
    fn new() -> Self {
        Self {
            collection_active: AtomicBool::new(false),
            stop_requested: AtomicBool::new(false),
            parked_mutators: AtomicUsize::new(0),
            mutator_heap_accesses: AtomicUsize::new(0),
            gc_heap_accesses: AtomicUsize::new(0),
            resumed_mutators: AtomicUsize::new(0),
        }
    }
}

/// Minimal equivalent of `CollectionSession`.
struct CollectionSession {
    shared: Arc<Shared>,
}

impl CollectionSession {
    fn begin_collection(shared: Arc<Shared>) -> Self {
        assert!(
            !shared.collection_active.load(Ordering::Acquire),
            "begin_collection requires an idle collection state"
        );
        // Production: `GCCoordinator::enter_collecting_state` uses Release.
        shared.collection_active.store(true, Ordering::Release);
        Self { shared }
    }
}

impl Drop for CollectionSession {
    fn drop(&mut self) {
        // Production: `GCCoordinator::finish_collection_inner` uses Release.
        self.shared
            .collection_active
            .store(false, Ordering::Release);
    }
}

/// Minimal equivalent of `ThreadManager`'s stop request and STW guard.
struct ThreadManager {
    shared: Arc<Shared>,
    stop_senders: Vec<Sender<()>>,
    resume_senders: Vec<Sender<()>>,
    parked: Receiver<()>,
}

impl ThreadManager {
    fn request_stop_the_world(self) -> StopTheWorldGuard {
        // Production: `ThreadManager::request_stop_the_world` uses Release.
        self.shared.stop_requested.store(true, Ordering::Release);
        for sender in &self.stop_senders {
            sender.send(()).expect("mutator must be waiting for stop");
        }
        for _ in 0..MUTATOR_COUNT {
            self.parked
                .recv()
                .expect("each mutator must acknowledge its safepoint");
        }

        StopTheWorldGuard {
            shared: self.shared,
            resume_senders: self.resume_senders,
        }
    }
}

/// Minimal equivalent of `StopTheWorldGuard`; its drop resumes mutators.
struct StopTheWorldGuard {
    shared: Arc<Shared>,
    resume_senders: Vec<Sender<()>>,
}

impl Drop for StopTheWorldGuard {
    fn drop(&mut self) {
        // Production: `ThreadManager::resume_threads` uses Release.
        self.shared.stop_requested.store(false, Ordering::Release);
        for sender in &self.resume_senders {
            sender.send(()).expect("parked mutator must be resumable");
        }
    }
}

/// Mirrors `GcCycleGuard`'s required collection-cleanup-before-resume order.
struct GcCycleGuard {
    session: Option<CollectionSession>,
    stw_guard: Option<StopTheWorldGuard>,
}

impl GcCycleGuard {
    fn new(session: CollectionSession, stw_guard: StopTheWorldGuard) -> Self {
        Self {
            session: Some(session),
            stw_guard: Some(stw_guard),
        }
    }
}

impl Drop for GcCycleGuard {
    fn drop(&mut self) {
        // This ordering is the production `GcCycleGuard::drop` contract.
        drop(self.session.take());
        drop(self.stw_guard.take());
    }
}

fn mutator(
    shared: Arc<Shared>,
    ready: Sender<()>,
    stop: Receiver<()>,
    parked: Sender<()>,
    resume: Receiver<()>,
) {
    // A mutator may access its heap before observing a stop request. It must
    // finish that access before publishing its safepoint acknowledgement.
    if !shared.stop_requested.load(Ordering::Acquire) {
        shared.mutator_heap_accesses.fetch_add(1, Ordering::Relaxed);
    }
    ready
        .send(())
        .expect("collector must await mutator readiness");

    stop.recv().expect("collector must request stop");
    assert!(
        shared.stop_requested.load(Ordering::Acquire),
        "a stop notification must publish the stop request"
    );
    // Production safepoints publish with AcqRel after flushing/accessing state.
    shared.parked_mutators.fetch_add(1, Ordering::AcqRel);
    parked
        .send(())
        .expect("collector must await safepoint acknowledgement");

    resume.recv().expect("STW guard must resume parked mutator");
    // The cycle guard must clean up the collection session before resuming us.
    assert!(
        !shared.collection_active.load(Ordering::Acquire),
        "collection cleanup must precede mutator resume"
    );
    assert!(
        !shared.stop_requested.load(Ordering::Acquire),
        "resume notification must publish the cleared stop request"
    );
    shared.mutator_heap_accesses.fetch_add(1, Ordering::Relaxed);
    shared.resumed_mutators.fetch_add(1, Ordering::Release);
}

fn gc_only_heap_access(shared: &Shared) {
    // F1.StwParked: both mutators acknowledged their safepoints with
    // AcqRel, and the collector observed those acknowledgements with Acquire.
    assert_eq!(
        shared.parked_mutators.load(Ordering::Acquire),
        MUTATOR_COUNT,
        "F1.StwParked: every mutator must be parked before GC-only access"
    );
    assert!(
        shared.stop_requested.load(Ordering::Acquire),
        "F1.StwParked: the stop request must remain active during GC-only access"
    );

    let accesses_before = shared.mutator_heap_accesses.load(Ordering::Acquire);
    shared.gc_heap_accesses.fetch_add(1, Ordering::Relaxed);
    assert_eq!(
        shared.mutator_heap_accesses.load(Ordering::Acquire),
        accesses_before,
        "F1.StwParked: mutator heap access changed while all mutators were parked"
    );
}

#[test]
fn normal_stop_the_world_parks_every_mutator_before_gc_access_and_resumes_after_cleanup() {
    check_stw_model(|| {
        let shared = Arc::new(Shared::new());
        let (ready, ready_events) = channel();
        let (parked, parked_events) = channel();
        let mut stop_senders = Vec::with_capacity(MUTATOR_COUNT);
        let mut resume_senders = Vec::with_capacity(MUTATOR_COUNT);
        let mut mutators = Vec::with_capacity(MUTATOR_COUNT);

        for _ in 0..MUTATOR_COUNT {
            let (stop_sender, stop_receiver) = channel();
            let (resume_sender, resume_receiver) = channel();
            stop_senders.push(stop_sender);
            resume_senders.push(resume_sender);
            let shared = Arc::clone(&shared);
            let ready = ready.clone();
            let parked = parked.clone();
            mutators.push(thread::spawn(move || {
                mutator(shared, ready, stop_receiver, parked, resume_receiver)
            }));
        }
        drop(ready);
        drop(parked);

        for _ in 0..MUTATOR_COUNT {
            ready_events
                .recv()
                .expect("each mutator must reach its normal access boundary");
        }
        let session = CollectionSession::begin_collection(Arc::clone(&shared));
        let manager = ThreadManager {
            shared: Arc::clone(&shared),
            stop_senders,
            resume_senders,
            parked: parked_events,
        };
        let stw_guard = manager.request_stop_the_world();
        let cycle_guard = GcCycleGuard::new(session, stw_guard);

        gc_only_heap_access(&shared);
        assert_eq!(shared.gc_heap_accesses.load(Ordering::Acquire), 1);

        drop(cycle_guard);
        for mutator in mutators {
            mutator.join().expect("mutator must complete after resume");
        }

        assert_eq!(
            shared.resumed_mutators.load(Ordering::Acquire),
            MUTATOR_COUNT,
            "both mutators must observe the STW guard's resume"
        );
        assert!(
            !shared.collection_active.load(Ordering::Acquire),
            "collection state must be idle after the cycle guard drops"
        );
    });
}

#[test]
fn finalizer_handoff_remains_rooted_while_worker_is_parked() {
    loom::model(|| {
        // The mutex models the shared pending/active queue; the worker transfers the root
        // before entering managed code, and keeps it until after the safepoint resumes.
        let root = Arc::new(loom::sync::Mutex::new((true, false)));
        let (claimed, claimed_rx) = channel();
        let (stop, stop_rx) = channel();
        let (parked, parked_rx) = channel();
        let (resume, resume_rx) = channel();
        let worker_root = root.clone();
        let worker = thread::spawn(move || {
            {
                let mut root = worker_root.lock().unwrap();
                assert!(root.0);
                *root = (false, true);
            }
            claimed.send(()).unwrap();
            stop_rx.recv().unwrap();
            parked.send(()).unwrap();
            resume_rx.recv().unwrap();
            worker_root.lock().unwrap().1 = false;
        });
        claimed_rx.recv().unwrap();
        stop.send(()).unwrap();
        parked_rx.recv().unwrap();
        assert!(
            root.lock().unwrap().1,
            "the active finalizer must be traced"
        );
        resume.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(*root.lock().unwrap(), (false, false));
    });
}

/// Minimal equivalent of an armed `ResumeOnPanic` before ownership transfers
/// to `StopTheWorldGuard`.
struct ResumeOnPanicModel {
    shared: Arc<Shared>,
    resume_senders: Vec<Sender<()>>,
}

impl Drop for ResumeOnPanicModel {
    fn drop(&mut self) {
        // Production: `ResumeOnPanic::drop` calls `resume_threads` while
        // armed; `ThreadManager::resume_threads` clears this with Release.
        self.shared.stop_requested.store(false, Ordering::Release);
        for sender in &self.resume_senders {
            sender
                .send(())
                .expect("an armed panic guard must resume every parked mutator");
        }
    }
}

fn mutator_waiting_for_panic_resume(
    shared: Arc<Shared>,
    stop: Receiver<()>,
    parked: Sender<()>,
    resume: Receiver<()>,
) {
    stop.recv().expect("collector must request stop");
    assert!(
        shared.stop_requested.load(Ordering::Acquire),
        "stop notification must make the request visible before parking"
    );
    shared.parked_mutators.fetch_add(1, Ordering::AcqRel);
    parked.send(()).expect("collector must await parking");

    resume
        .recv()
        .expect("armed ResumeOnPanic must resume this mutator");
    assert!(
        !shared.stop_requested.load(Ordering::Acquire),
        "ResumeOnPanic release must make resume visible to the mutator"
    );
    shared.resumed_mutators.fetch_add(1, Ordering::Release);
}

#[test]
fn armed_resume_on_panic_resumes_parked_mutators_before_stw_guard_handoff() {
    check_stw_model(|| {
        let shared = Arc::new(Shared::new());
        let (parked, parked_events) = channel();
        let mut stop_senders = Vec::with_capacity(MUTATOR_COUNT);
        let mut resume_senders = Vec::with_capacity(MUTATOR_COUNT);
        let mut mutators = Vec::with_capacity(MUTATOR_COUNT);

        for _ in 0..MUTATOR_COUNT {
            let (stop_sender, stop_receiver) = channel();
            let (resume_sender, resume_receiver) = channel();
            stop_senders.push(stop_sender);
            resume_senders.push(resume_sender);
            let shared = Arc::clone(&shared);
            let parked = parked.clone();
            mutators.push(thread::spawn(move || {
                mutator_waiting_for_panic_resume(shared, stop_receiver, parked, resume_receiver)
            }));
        }
        drop(parked);

        // This models `request_stop_the_world` after its Release stop store
        // and `ResumeOnPanic::new`, but before `StopTheWorldGuard` is created.
        let unwind = catch_unwind(AssertUnwindSafe(|| {
            shared.stop_requested.store(true, Ordering::Release);
            let _panic_guard = ResumeOnPanicModel {
                shared: Arc::clone(&shared),
                resume_senders,
            };
            for sender in &stop_senders {
                sender
                    .send(())
                    .expect("mutator must await the stop request");
            }
            for _ in 0..MUTATOR_COUNT {
                parked_events
                    .recv()
                    .expect("each mutator must park before injected unwind");
            }

            panic!("inject unwind before StopTheWorldGuard handoff");
        }));
        assert!(unwind.is_err(), "the modeled setup panic must be caught");

        for mutator in mutators {
            mutator
                .join()
                .expect("mutator must make progress after panic-guard resume");
        }
        assert!(
            !shared.stop_requested.load(Ordering::Acquire),
            "armed panic guard must publish that the stop request ended"
        );
        assert_eq!(
            shared.resumed_mutators.load(Ordering::Acquire),
            MUTATOR_COUNT,
            "every parked mutator must observe the panic-guard resume"
        );
    });
}

/// State owned by the collector and a parked command handler.
struct CommandState {
    pending: AtomicBool,
    completions: AtomicUsize,
}

impl CommandState {
    fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            completions: AtomicUsize::new(0),
        }
    }
}

/// Minimal equivalent of an armed `CommandCompletionGuard`.
struct CommandCompletionGuardModel {
    state: Arc<CommandState>,
    completion: Sender<()>,
}

impl Drop for CommandCompletionGuardModel {
    fn drop(&mut self) {
        // Production: `CommandCompletionGuard<Armed>::drop` calls
        // `GCCoordinator::command_finished`, which clears the command under
        // its lock and notifies the collector waiting for completion.
        assert!(
            self.state.pending.swap(false, Ordering::Release),
            "an armed completion guard requires a pending command"
        );
        self.state.completions.fetch_add(1, Ordering::Release);
        self.completion
            .send(())
            .expect("collector must observe command completion after unwind");
    }
}

fn parked_non_command_mutator(
    shared: Arc<Shared>,
    stop: Receiver<()>,
    parked: Sender<()>,
    resume: Receiver<()>,
) {
    stop.recv().expect("collector must request stop");
    assert!(shared.stop_requested.load(Ordering::Acquire));
    shared.parked_mutators.fetch_add(1, Ordering::AcqRel);
    parked.send(()).expect("collector must await parking");
    resume.recv().expect("collector must resume parked mutator");
    assert!(!shared.stop_requested.load(Ordering::Acquire));
}

fn parked_command_mutator(
    shared: Arc<Shared>,
    stop: Receiver<()>,
    parked: Sender<()>,
    command: Receiver<()>,
    completion: Sender<()>,
    command_state: Arc<CommandState>,
    resume: Receiver<()>,
) {
    stop.recv().expect("collector must request stop");
    assert!(shared.stop_requested.load(Ordering::Acquire));
    shared.parked_mutators.fetch_add(1, Ordering::AcqRel);
    parked.send(()).expect("collector must await parking");

    command
        .recv()
        .expect("collector must publish a command while mutators are parked");
    let unwind = catch_unwind(AssertUnwindSafe(|| {
        // Production arms immediately before `execute_gc_command`.
        let _completion_guard = CommandCompletionGuardModel {
            state: command_state,
            completion,
        };
        panic!("inject unwind during GC command execution");
    }));
    assert!(unwind.is_err(), "the modeled command panic must be caught");

    resume.recv().expect("collector must resume parked mutator");
    assert!(!shared.stop_requested.load(Ordering::Acquire));
}

#[test]
fn armed_command_completion_guard_clears_published_command_after_handler_unwind() {
    check_stw_model(|| {
        let shared = Arc::new(Shared::new());
        let command_state = Arc::new(CommandState::new());
        let (parked, parked_events) = channel();
        let (command, command_receiver) = channel();
        let (completion, completion_events) = channel();
        let (stop_first, stop_first_receiver) = channel();
        let (stop_handler, stop_handler_receiver) = channel();
        let (resume_first, resume_first_receiver) = channel();
        let (resume_handler, resume_handler_receiver) = channel();

        let first_shared = Arc::clone(&shared);
        let first_parked = parked.clone();
        let parked_mutator = thread::spawn(move || {
            parked_non_command_mutator(
                first_shared,
                stop_first_receiver,
                first_parked,
                resume_first_receiver,
            )
        });
        let handler_shared = Arc::clone(&shared);
        let handler_parked = parked.clone();
        let handler_state = Arc::clone(&command_state);
        let command_mutator = thread::spawn(move || {
            parked_command_mutator(
                handler_shared,
                stop_handler_receiver,
                handler_parked,
                command_receiver,
                completion,
                handler_state,
                resume_handler_receiver,
            )
        });
        drop(parked);

        // Mirrors the Release stop publication and two safepoint AcqRel
        // acknowledgements before `CollectionSession` dispatches a command.
        shared.stop_requested.store(true, Ordering::Release);
        stop_first.send(()).unwrap();
        stop_handler.send(()).unwrap();
        for _ in 0..MUTATOR_COUNT {
            parked_events.recv().unwrap();
        }
        assert_eq!(
            shared.parked_mutators.load(Ordering::Acquire),
            MUTATOR_COUNT,
            "a command may execute only after every mutator is parked"
        );

        // Production publishes the command under its lock before notifying its
        // handler; the handler's armed guard clears and notifies on unwind.
        command_state.pending.store(true, Ordering::Release);
        command.send(()).unwrap();
        completion_events
            .recv()
            .expect("collector must not remain blocked after handler unwind");
        assert!(
            !command_state.pending.load(Ordering::Acquire),
            "completion notification must make the cleared command visible"
        );
        assert_eq!(command_state.completions.load(Ordering::Acquire), 1);

        shared.stop_requested.store(false, Ordering::Release);
        resume_first.send(()).unwrap();
        resume_handler.send(()).unwrap();
        parked_mutator.join().expect("parked mutator must resume");
        command_mutator
            .join()
            .expect("command handler must resume after caught unwind");
    });
}

/// Minimal state held by the cross-arena registry and its leases.
///
/// This models `dotnet_utils::gc::cross_arena::ArenaState`; the immutable
/// generation is deliberately non-atomic, as in production.
struct LeaseState {
    active_leases: AtomicUsize,
    is_alive: AtomicBool,
    torn_down: AtomicBool,
    generation: u64,
}

impl LeaseState {
    fn new(generation: u64) -> Self {
        Self {
            active_leases: AtomicUsize::new(0),
            is_alive: AtomicBool::new(true),
            torn_down: AtomicBool::new(false),
            generation,
        }
    }
}

/// Models the `VALID_ARENAS` registry's read/write synchronization.
struct LeaseRegistry {
    state: RwLock<Option<Arc<LeaseState>>>,
}

/// Minimal equivalent of `cross_arena::ArenaLease`.
struct Lease {
    state: Arc<LeaseState>,
    generation: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        // Production: `ArenaLease::drop` uses Release before a teardown
        // drain observes this counter with Acquire.
        self.state.active_leases.fetch_sub(1, Ordering::Release);
    }
}

/// Mirrors `try_acquire_lease`: the clone and increment are both under the
/// registry read lock, preventing a writer from removing the state first.
fn acquire_lease(registry: &LeaseRegistry) -> Option<Lease> {
    let registry_guard = registry.state.read();
    let state = registry_guard.as_ref()?.clone();
    let generation = state.generation;
    // Production: `try_acquire_lease` increments with Acquire while its
    // `VALID_ARENAS` read lock is still held.
    state.active_leases.fetch_add(1, Ordering::Acquire);
    drop(registry_guard);

    Some(Lease { state, generation })
}

/// Mirrors the relevant `cross_arena::unregister_arena` lifetime sequence.
fn unregister_and_teardown(
    registry: &LeaseRegistry,
    teardown_published: Sender<u64>,
    teardown_complete: Sender<u64>,
) {
    // Production removes the entry under the `VALID_ARENAS` write lock, so no
    // new read-side acquisition can pass the lease increment after this.
    let state = {
        let mut guard = registry.state.write();
        let state = guard.take();
        if let Some(state) = &state {
            state.is_alive.store(false, Ordering::Release);
        }
        state
    };
    let Some(state) = state else {
        return;
    };

    // The registry lock is released before the lease drain.
    teardown_published
        .send(state.generation)
        .expect("lease holder must observe teardown publication");

    // Production drains using Acquire loads and cooperatively yields. The
    // holder has a handshake that guarantees this loop will terminate without
    // a permutation or duration cutoff.
    while state.active_leases.load(Ordering::Acquire) != 0 {
        loom::thread::yield_now();
    }

    // This is the arena-memory lifetime boundary. It must follow the drain.
    assert_eq!(
        state.active_leases.load(Ordering::Acquire),
        0,
        "final arena teardown must never occur with a live lease"
    );
    state.torn_down.store(true, Ordering::Release);
    teardown_complete
        .send(state.generation)
        .expect("model coordinator must observe final teardown");
}

#[test]
fn cross_arena_lease_holds_teardown_until_release_and_preserves_generation() {
    check_stw_model(|| {
        const GENERATION: u64 = 41;

        let state = Arc::new(LeaseState::new(GENERATION));
        let registry = Arc::new(LeaseRegistry {
            state: RwLock::new(Some(Arc::clone(&state))),
        });
        let (lease_acquired, acquired_generation) = channel();
        let (teardown_published, publication_generation) = channel();
        let (teardown_complete, complete_generation) = channel();
        let (begin_teardown, begin_teardown_signal) = channel();

        let holder_registry = Arc::clone(&registry);
        let holder = thread::spawn(move || {
            let lease = acquire_lease(&holder_registry).expect("registered arena must lease");
            lease_acquired
                .send(lease.generation)
                .expect("model coordinator must observe acquisition");
            let published_generation = publication_generation
                .recv()
                .expect("unregister must publish teardown");

            // `is_alive` is intentionally not an invariant of a held lease:
            // production clears it before its acquire-drain lifetime boundary.
            assert!(!lease.state.is_alive.load(Ordering::Acquire));
            assert_eq!(lease.generation, lease.state.generation);
            assert_eq!(lease.generation, published_generation);
            assert!(
                !lease.state.torn_down.load(Ordering::Acquire),
                "teardown cannot finish while this lease remains live"
            );
            drop(lease);
        });

        let unregister_registry = Arc::clone(&registry);
        let unregister = thread::spawn(move || {
            begin_teardown_signal
                .recv()
                .expect("model coordinator must authorize teardown");
            unregister_and_teardown(&unregister_registry, teardown_published, teardown_complete);
        });

        assert_eq!(acquired_generation.recv().unwrap(), GENERATION);
        begin_teardown.send(()).unwrap();
        assert_eq!(complete_generation.recv().unwrap(), GENERATION);
        holder.join().expect("lease holder must complete");
        unregister.join().expect("unregister must complete");

        assert!(state.torn_down.load(Ordering::Acquire));
        assert_eq!(state.active_leases.load(Ordering::Acquire), 0);
    });
}

/// Model the retired owner's wake predicate and shutdown exclusion against a collector.
#[test]
fn retired_owner_wakes_for_collection_and_shutdown() {
    use loom::sync::{Condvar, Mutex};

    #[derive(Default)]
    struct State {
        stop: bool,
        parked: bool,
        command: bool,
        serviced: bool,
        shutdown: bool,
        registered: bool,
    }
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    // Bound this model to four preemptions; the separate STW models remain unbounded.
    builder.preemption_bound = Some(4);
    builder.check(|| {
        let state = Arc::new((
            Mutex::new(State {
                registered: true,
                ..State::default()
            }),
            Condvar::new(),
        ));
        // Loom mutex try_lock can block on a competing lock operation; the CAS
        // models the production lock's nonblocking success/failure instead.
        let collection = Arc::new(AtomicBool::new(false));
        let worker_state = state.clone();
        let worker_collection = collection.clone();
        let worker = thread::spawn(move || {
            loop {
                let (lock, wake) = &*worker_state;
                let mut s = lock.lock().unwrap();
                while !s.stop && !s.shutdown {
                    s = wake.wait(s).unwrap();
                }
                if s.stop {
                    s.parked = true;
                    wake.notify_all();
                    while s.stop {
                        if s.command {
                            s.command = false;
                            s.serviced = true;
                            wake.notify_all();
                        }
                        s = wake.wait(s).unwrap();
                    }
                    s.parked = false;
                }
                if s.shutdown {
                    break;
                }
            }
            // Production tries the collection lock and continues servicing stops while busy.
            loop {
                if worker_collection
                    .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    let (lock, wake) = &*worker_state;
                    lock.lock().unwrap().registered = false;
                    wake.notify_all();
                    worker_collection.store(false, Ordering::Release);
                    break;
                }
                let (lock, wake) = &*worker_state;
                let mut s = lock.lock().unwrap();
                if s.stop {
                    s.parked = true;
                    wake.notify_all();
                    while s.stop {
                        if s.command {
                            s.command = false;
                            s.serviced = true;
                            wake.notify_all();
                        }
                        s = wake.wait(s).unwrap();
                    }
                    s.parked = false;
                }
                drop(s);
                thread::yield_now();
            }
        });
        let collector_state = state.clone();
        let collector = thread::spawn(move || {
            while collection
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                thread::yield_now();
            }
            let (lock, wake) = &*collector_state;
            let mut s = lock.lock().unwrap();
            if s.registered {
                s.stop = true;
                wake.notify_all();
                while !s.parked {
                    s = wake.wait(s).unwrap();
                }
                s.command = true;
                wake.notify_all();
                while !s.serviced {
                    s = wake.wait(s).unwrap();
                }
                s.stop = false;
                wake.notify_all();
            }
            drop(s);
            collection.store(false, Ordering::Release);
        });
        {
            let (lock, wake) = &*state;
            lock.lock().unwrap().shutdown = true;
            wake.notify_all();
        }
        collector.join().unwrap();
        worker.join().unwrap();
        assert!(!state.0.lock().unwrap().registered);
    });
}

#[test]
fn shutdown_removes_registration_before_draining_leases() {
    use loom::sync::{Condvar, Mutex};

    #[derive(Default)]
    struct State {
        registered: bool,
        leases: usize,
        freed: bool,
    }

    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(4);
    builder.check(|| {
        let shared = Arc::new((
            Mutex::new(State {
                registered: true,
                leases: 1,
                freed: false,
            }),
            Condvar::new(),
        ));
        let worker_shared = shared.clone();
        let worker = thread::spawn(move || {
            let (lock, wake) = &*worker_shared;
            let mut state = lock.lock().unwrap();
            state.registered = false;
            wake.notify_all();
            while state.leases != 0 {
                state = wake.wait(state).unwrap();
            }
            state.freed = true;
        });
        let client_shared = shared.clone();
        let client = thread::spawn(move || {
            let (lock, wake) = &*client_shared;
            let mut state = lock.lock().unwrap();
            if state.registered {
                state.leases += 1;
                drop(state);
                thread::yield_now();
                let mut state = lock.lock().unwrap();
                assert!(!state.freed);
                state.leases -= 1;
                wake.notify_all();
            }
        });
        let (lock, wake) = &*shared;
        let mut state = lock.lock().unwrap();
        while state.registered {
            state = wake.wait(state).unwrap();
        }
        assert!(!state.freed);
        assert!(!state.registered);
        state.leases -= 1;
        wake.notify_all();
        drop(state);
        client.join().unwrap();
        worker.join().unwrap();
        let state = lock.lock().unwrap();
        assert!(state.freed);
        assert_eq!(state.leases, 0);
        assert!(!state.registered);
    });
}

#[test]
fn registration_is_serialized_with_stopped_world_publication() {
    check_stw_model(|| {
        let coordination = Arc::new(loom::sync::Mutex::new(()));
        let stopped = Arc::new(AtomicBool::new(false));
        let registered = Arc::new(AtomicBool::new(false));
        let (gc_lock, gc_stopped, gc_registered) =
            (coordination.clone(), stopped.clone(), registered.clone());
        let gc = thread::spawn(move || {
            let _guard = gc_lock.lock().unwrap();
            gc_stopped.store(true, Ordering::Release);
            let initial = gc_registered.load(Ordering::Acquire);
            thread::yield_now();
            assert_eq!(gc_registered.load(Ordering::Acquire), initial);
            gc_stopped.store(false, Ordering::Release);
        });
        let (register_lock, register_stopped, register_done) =
            (coordination.clone(), stopped.clone(), registered.clone());
        let worker = thread::spawn(move || {
            let _guard = register_lock.lock().unwrap();
            assert!(!register_stopped.load(Ordering::Acquire));
            register_done.store(true, Ordering::Release);
        });
        gc.join().unwrap();
        worker.join().unwrap();
        assert!(registered.load(Ordering::Acquire));
    });
}

#[test]
fn production_wake_subscription_recheck_and_condvar_handoff_do_not_lose_publication() {
    use dotnet_vm::wake::{WakeEndpoint, WakeSource};
    use std::sync::Arc as HostArc;

    let mut builder = loom::model::Builder::new();
    builder.max_threads = 2;
    builder.preemption_bound = Some(3);
    builder.check(|| {
        let endpoint = HostArc::new(WakeEndpoint::new());
        let source = HostArc::new(WakeSource::default());
        let published = Arc::new(AtomicBool::new(false));
        let observed = endpoint.observe();
        let publisher_source = HostArc::clone(&source);
        let publisher_state = Arc::clone(&published);
        let publisher = thread::spawn(move || {
            publisher_state.store(true, Ordering::Release);
            publisher_source.notify();
        });

        let subscription = source.subscribe(&endpoint);
        if !published.load(Ordering::Acquire) {
            endpoint.wait(observed, None);
        }
        assert!(published.load(Ordering::Acquire));
        publisher.join().unwrap();

        // A removed registration cannot retain or signal the endpoint in later publications.
        drop(subscription);
        let after_removal = endpoint.observe();
        source.notify();
        assert_eq!(endpoint.observe(), after_removal);
    });
}

#[test]
fn production_wake_cancellation_racing_publication_has_only_a_stale_wake() {
    use dotnet_vm::wake::{WakeEndpoint, WakeSource};
    use std::sync::Arc as HostArc;

    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.preemption_bound = Some(3);
    builder.check(|| {
        let endpoint = HostArc::new(WakeEndpoint::new());
        let source = HostArc::new(WakeSource::default());
        let observed = endpoint.observe();
        let subscription = source.subscribe(&endpoint);
        let cancel = thread::spawn(move || drop(subscription));
        let publish_source = HostArc::clone(&source);
        let publish = thread::spawn(move || publish_source.notify());
        cancel.join().unwrap();
        publish.join().unwrap();

        let after_race = endpoint.observe();
        assert!(after_race == observed || after_race == observed + 1);
        source.notify();
        assert_eq!(endpoint.observe(), after_race);
    });
}

#[test]
fn production_wake_cancellation_race_is_stale_and_control_notifications_are_sticky() {
    use dotnet_vm::wake::{WakeEndpoint, WakeSource};
    use std::sync::Arc as HostArc;

    let mut builder = loom::model::Builder::new();
    builder.max_threads = 2;
    builder.preemption_bound = Some(3);
    builder.check(|| {
        let stop_endpoint = HostArc::new(WakeEndpoint::new());
        let abort_endpoint = HostArc::new(WakeEndpoint::new());
        let stop_source = HostArc::new(WakeSource::default());
        let abort_source = HostArc::new(WakeSource::default());
        let _stop_subscription = stop_source.subscribe(&stop_endpoint);
        let _abort_subscription = abort_source.subscribe(&abort_endpoint);
        let stop_requested = Arc::new(AtomicBool::new(false));
        let abort_requested = Arc::new(AtomicBool::new(false));
        let stop_observed = stop_endpoint.observe();
        let abort_observed = abort_endpoint.observe();

        let stop_signal = Arc::clone(&stop_requested);
        let abort_signal = Arc::clone(&abort_requested);
        let stop_source_signal = HostArc::clone(&stop_source);
        let abort_source_signal = HostArc::clone(&abort_source);
        let publisher = thread::spawn(move || {
            stop_signal.store(true, Ordering::Release);
            stop_source_signal.notify();
            abort_signal.store(true, Ordering::Release);
            abort_source_signal.notify();
        });

        stop_endpoint.wait(stop_observed, None);
        abort_endpoint.wait(abort_observed, None);
        publisher.join().unwrap();
        assert!(stop_requested.load(Ordering::Acquire));
        assert!(abort_requested.load(Ordering::Acquire));
        assert_ne!(stop_endpoint.observe(), stop_observed);
        assert_ne!(abort_endpoint.observe(), abort_observed);

        // An old endpoint reference may notify after closure, but it cannot turn closure into a
        // reusable wake identity.
        let stale = HostArc::clone(&stop_endpoint);
        stop_endpoint.close();
        let closed_sequence = stop_endpoint.observe();
        stale.notify();
        assert_eq!(stop_endpoint.observe(), closed_sequence);
    });
}

#[test]
fn retired_wait_rechecks_shutdown_lifecycle_and_exclusion_release() {
    use dotnet_vm::wake::{WakeEndpoint, WakeSource, WakeTicket};
    use std::sync::Arc as HostArc;

    let mut builder = loom::model::Builder::new();
    builder.max_threads = 2;
    builder.preemption_bound = Some(4);
    builder.max_branches = 20_000;
    builder.check(|| {
        let endpoint = HostArc::new(WakeEndpoint::new());
        let lifecycle = HostArc::new(WakeSource::default());
        let exclusion = HostArc::new(WakeSource::default());
        let control = HostArc::new(WakeSource::default());
        let _lifecycle_subscription = lifecycle.subscribe(&endpoint);
        let _exclusion_subscription = exclusion.subscribe(&endpoint);
        let _control_subscription = control.subscribe(&endpoint);
        let stop_requested = Arc::new(AtomicBool::new(false));
        let abort_requested = Arc::new(AtomicBool::new(false));
        let quiescent = Arc::new(AtomicBool::new(false));
        let collection_lock = Arc::new(loom::sync::Mutex::new(()));
        let collection_guard = collection_lock.lock().unwrap();
        let (failed_probe_tx, failed_probe_rx) = channel();

        let waiter_endpoint = HostArc::clone(&endpoint);
        let waiter_collection = Arc::clone(&collection_lock);
        let waiter_stop = Arc::clone(&stop_requested);
        let waiter_abort = Arc::clone(&abort_requested);
        let waiter_quiescent = Arc::clone(&quiescent);
        let waiter = thread::spawn(move || {
            let mut failed = false;
            loop {
                let ticket = WakeTicket::observe(&waiter_endpoint, None);
                let ready = (waiter_stop.load(Ordering::Acquire)
                    || waiter_abort.load(Ordering::Acquire))
                    && waiter_quiescent.load(Ordering::Acquire);
                if ready && let Ok(guard) = waiter_collection.try_lock() {
                    drop(guard);
                    break;
                }
                if !failed {
                    failed = true;
                    failed_probe_tx.send(()).unwrap();
                }
                ticket.wait(&waiter_endpoint);
            }
            assert!(waiter_stop.load(Ordering::Acquire));
            assert!(waiter_abort.load(Ordering::Acquire));
            assert!(waiter_quiescent.load(Ordering::Acquire));
        });

        failed_probe_rx.recv().unwrap();
        // Publish controls and lifecycle state while authoritative collection exclusion is held.
        stop_requested.store(true, Ordering::Release);
        control.notify();
        abort_requested.store(true, Ordering::Release);
        control.notify();
        quiescent.store(true, Ordering::Release);
        lifecycle.notify();
        drop(collection_guard);
        exclusion.notify();

        waiter.join().unwrap();
    });
}

/// Mirrors `ManagedThread` for one thread that makes native calls, and the parts of
/// `ThreadManager` that a stop uses.
struct NativeThread {
    /// A `ThreadState`: one of the constants below.
    state: AtomicUsize,
    /// The arena. Loom fails the model if two accesses can overlap.
    arena: loom::cell::UnsafeCell<usize>,
    stop_requested: AtomicBool,
    at_safepoint: AtomicUsize,
    exited: AtomicBool,
}

const RUNNING: usize = 0;
const NATIVE: usize = 3;
const NATIVE_HELD: usize = 4;
const NATIVE_ABANDONED: usize = 5;
const ABANDONED_HELD: usize = 6;

impl NativeThread {
    fn new() -> Self {
        Self {
            state: AtomicUsize::new(RUNNING),
            arena: loom::cell::UnsafeCell::new(0),
            stop_requested: AtomicBool::new(false),
            at_safepoint: AtomicUsize::new(0),
            exited: AtomicBool::new(false),
        }
    }

    /// Mirrors `ManagedThread::advance` for two alternative transitions.
    fn advance(&self, transitions: [(usize, usize); 2]) -> bool {
        self.state
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                let transition = transitions.iter().find(|(from, _)| *from == state);
                transition.map(|(_, to)| *to)
            })
            .is_ok()
    }

    fn abandon(&self) -> bool {
        self.advance([(NATIVE, NATIVE_ABANDONED), (NATIVE_HELD, ABANDONED_HELD)])
    }

    fn transition(&self, from: usize, to: usize) -> bool {
        self.state
            .compare_exchange(from, to, Ordering::SeqCst, Ordering::Acquire)
            .is_ok()
    }

    fn use_arena(&self) {
        // SAFETY: F1.LentArenaExclusive — loom checks this claim in every interleaving.
        self.arena.with_mut(|uses| unsafe { *uses += 1 });
    }

    /// A native call between two mutations, then a safe point. Returns `false` where the
    /// production thread finds that it was abandoned and parks for good.
    fn call_native(&self) -> bool {
        self.use_arena();
        self.state.store(NATIVE, Ordering::SeqCst);
        while !self.transition(NATIVE, RUNNING) {
            if matches!(
                self.state.load(Ordering::Acquire),
                NATIVE_ABANDONED | ABANDONED_HELD
            ) {
                return false;
            }
            while self.state.load(Ordering::Acquire) == NATIVE_HELD {
                thread::park();
            }
        }
        self.use_arena();
        if self.stop_requested.load(Ordering::Acquire) {
            self.at_safepoint.fetch_add(1, Ordering::AcqRel);
            while self.stop_requested.load(Ordering::Acquire) {
                thread::yield_now();
            }
            self.at_safepoint.fetch_sub(1, Ordering::AcqRel);
        }
        true
    }

    /// A stop as in `request_stop_the_world`, and the release in `StopTheWorldGuard::drop`.
    /// Returns whether it held the arena.
    fn collect(&self, owner: &thread::Thread) -> bool {
        self.stop_requested.store(true, Ordering::SeqCst);
        let held = loop {
            if self.advance([(NATIVE, NATIVE_HELD), (NATIVE_ABANDONED, ABANDONED_HELD)]) {
                break true;
            }
            if self.at_safepoint.load(Ordering::Acquire) == 1 || self.exited.load(Ordering::Acquire)
            {
                break false;
            }
            // Stands for the bounded wait on `all_threads_stopped`.
            thread::yield_now();
        };
        if held {
            self.use_arena();
        }
        self.stop_requested.store(false, Ordering::Release);
        if held {
            assert!(self.advance([(NATIVE_HELD, NATIVE), (ABANDONED_HELD, NATIVE_ABANDONED)]));
            owner.unpark();
        }
        held
    }
}

/// A thread enters and leaves native code during stops. A stop always ends, the collector and
/// the thread never use the arena at once, and the thread always gets it back.
fn check_native_transitions(calls: usize, collections: usize) {
    use std::sync::{
        Arc as HostArc,
        atomic::{AtomicBool as HostBool, Ordering as HostOrdering},
    };
    let any_held = HostArc::new(HostBool::new(false));
    let any_stopped = HostArc::new(HostBool::new(false));
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 2;
    builder.preemption_bound = None;
    builder.max_permutations = None;
    builder.max_duration = None;
    builder.max_branches = 20_000;
    let (model_held, model_stopped) = (HostArc::clone(&any_held), HostArc::clone(&any_stopped));
    builder.check(move || {
        let shared = Arc::new(NativeThread::new());
        let caller = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                for _ in 0..calls {
                    assert!(shared.call_native());
                }
                shared.exited.store(true, Ordering::Release);
            })
        };
        let mut held = 0;
        for _ in 0..collections {
            if shared.collect(caller.thread()) {
                held += 1;
                model_held.store(true, HostOrdering::Relaxed);
            } else {
                model_stopped.store(true, HostOrdering::Relaxed);
            }
        }
        caller.join().unwrap();
        // SAFETY: F1.LentArenaExclusive — the other thread has ended.
        let uses = shared.arena.with(|uses| unsafe { *uses });
        assert_eq!(uses, 2 * calls + held);
    });
    // Both ways to stop the thread were explored.
    assert!(any_held.load(HostOrdering::Relaxed) && any_stopped.load(HostOrdering::Relaxed));
}

#[test]
fn a_stop_and_a_thread_that_enters_and_leaves_native_code_share_its_arena_exclusively() {
    check_native_transitions(2, 1);
}

#[test]
fn a_thread_in_native_code_is_held_by_consecutive_stops() {
    check_native_transitions(1, 2);
}

/// The end of the VM gives up a thread at any point of its native call and of two stops. If it
/// succeeds, the thread never uses the arena again, and each later stop still gets it. Otherwise
/// the thread carries on.
#[test]
fn an_abandoned_thread_leaves_its_arena_to_the_collectors() {
    use std::sync::{Arc as HostArc, Mutex as HostMutex};
    let outcomes = HostArc::new(HostMutex::new(std::collections::HashSet::new()));
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.preemption_bound = Some(3);
    builder.max_permutations = None;
    builder.max_duration = None;
    builder.max_branches = 20_000;
    let seen = HostArc::clone(&outcomes);
    builder.check(move || {
        let shared = Arc::new(NativeThread::new());
        let caller = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                let returned = shared.call_native();
                if returned {
                    shared.exited.store(true, Ordering::Release);
                }
                returned
            })
        };
        let collector = {
            let shared = Arc::clone(&shared);
            let owner = caller.thread().clone();
            thread::spawn(move || [shared.collect(&owner), shared.collect(&owner)])
        };
        let abandoned = shared.abandon();
        let held = collector.join().unwrap();
        assert_eq!(caller.join().unwrap(), !abandoned);
        assert_eq!(
            shared.state.load(Ordering::Acquire),
            if abandoned { NATIVE_ABANDONED } else { RUNNING }
        );
        // SAFETY: F1.LentArenaExclusive — the other threads have ended.
        let uses = shared.arena.with(|uses| unsafe { *uses });
        let held_count = held.iter().filter(|held| **held).count();
        assert_eq!(uses, held_count + if abandoned { 1 } else { 2 });
        seen.lock().unwrap().insert((abandoned, held));
    });
    let outcomes = outcomes.lock().unwrap();
    // A stop that does not get the arena comes after the call, so the thread was not abandoned.
    for expected in [
        (true, [true, true]),
        (false, [true, true]),
        (false, [true, false]),
        (false, [false, false]),
    ] {
        assert!(outcomes.contains(&expected), "{expected:?}: {outcomes:?}");
    }
}

/// A thread leaving `ThreadManager::safe_point` after one stop, against a second collector that
/// requests the next stop and counts the stopped threads. Mirrors the sequentially consistent
/// operations on `gc_stop_requested` and `threads_at_safepoint`. Loom gives such accesses only
/// acquire and release semantics, so a fence after each write stands for their total order.
#[test]
fn thread_leaving_a_safe_point_stops_again_for_the_next_collector() {
    struct Leaving {
        stop_requested: AtomicBool,
        at_safepoint: AtomicUsize,
        runs_managed_code: AtomicBool,
        collecting: AtomicBool,
    }

    check_stw_model(|| {
        // The thread has seen the first stop end and is still counted.
        let shared = Arc::new(Leaving {
            stop_requested: AtomicBool::new(false),
            at_safepoint: AtomicUsize::new(1),
            runs_managed_code: AtomicBool::new(false),
            collecting: AtomicBool::new(false),
        });
        let leaving = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || {
                shared.at_safepoint.fetch_sub(1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                if shared.stop_requested.load(Ordering::SeqCst) {
                    // Stops again, as at the top of the loop in `safe_point`.
                    shared.at_safepoint.fetch_add(1, Ordering::SeqCst);
                    return false;
                }
                shared.runs_managed_code.store(true, Ordering::SeqCst);
                assert!(
                    !shared.collecting.load(Ordering::SeqCst),
                    "a thread that left its safe point ran during a collection"
                );
                true
            })
        };
        shared.stop_requested.store(true, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        // Production waits and counts again if the thread is not stopped; the model ends here.
        let collected = shared.at_safepoint.load(Ordering::SeqCst) == 1;
        if collected {
            shared.collecting.store(true, Ordering::SeqCst);
            assert!(
                !shared.runs_managed_code.load(Ordering::SeqCst),
                "the collector counted a thread that runs managed code"
            );
        }
        let ran = leaving.join().unwrap();
        assert!(!(ran && collected));
    });
}
