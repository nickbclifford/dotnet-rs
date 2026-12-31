#![cfg(all(loom, feature = "multithreading"))]

//! Bounded models using the production registry and Loom-scheduled threads/signals.

use dotnet_vm::ExecutorResult;
pub use dotnet_vm::wake;
use loom::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering, fence},
    },
    thread,
};

#[allow(dead_code)]
#[path = "../src/threading/control.rs"]
mod control;
#[allow(dead_code)]
#[path = "../src/threading/workers.rs"]
mod workers;
use workers::WorkerRegistry;

fn check(f: impl Fn() + Send + Sync + 'static) {
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.preemption_bound = Some(2);
    builder.max_branches = 20_000;
    builder.max_duration = None;
    builder.max_permutations = None;
    builder.check(f);
}

#[test]
fn completion_wait_publication_and_join() {
    check(|| {
        let registry = WorkerRegistry::default();
        let cleaned = Arc::new(AtomicBool::new(false));
        let cleaned_worker = cleaned.clone();
        let completion = registry.spawn_owner(move |running| {
            running
                .complete_with_cleanup(ExecutorResult::Exited(42), || {
                    cleaned_worker.store(true, Ordering::Release);
                })
                .retire();
        });
        assert_eq!(completion.index(), 0);
        let endpoint = std::sync::Arc::new(dotnet_vm::wake::WakeEndpoint::new());
        let observed = endpoint.observe();
        let wake_endpoint = endpoint.clone();
        let _subscription = registry.subscribe_wake(std::sync::Arc::new(move || {
            wake_endpoint.notify();
        }));
        if !completion.is_finished() {
            endpoint.wait(observed, None);
        }
        assert!(completion.is_finished());
        assert!(cleaned.load(Ordering::Acquire));
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(42)))
        ));
        assert!(completion.take_outcome().is_none());
        registry.shutdown(|| {});
        registry.shutdown(|| {});
        assert_eq!(completion.phase(), "retired");
    });
}

#[test]
fn managed_join_subscription_covers_token_gap_and_terminal_completion() {
    check(|| {
        use dotnet_value::object::ObjectPtr;
        use workers::ManagedThreadMetadata;

        // SAFETY: F11.ObjectPointerThreadSafe — this aligned sentinel is used only as an inert
        // registry key and is never dereferenced or interpreted as a live object.
        let thread_key = unsafe {
            ObjectPtr::from_raw(std::ptr::NonNull::dangling().as_ptr())
                .expect("dangling key is non-null")
        };
        let registry = Arc::new(WorkerRegistry::default());
        registry.register_managed_thread(
            thread_key,
            ManagedThreadMetadata {
                id: 1,
                started: true,
                background: false,
                completion_index: None,
                retained: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                control: Default::default(),
            },
        );
        let endpoint = std::sync::Arc::new(dotnet_vm::wake::WakeEndpoint::new());
        let observed = endpoint.observe();
        let wake_endpoint = endpoint.clone();
        let _subscription = registry.subscribe_wake(std::sync::Arc::new(move || {
            wake_endpoint.notify();
        }));
        assert!(registry.managed_completion(thread_key).is_none());

        let release = Arc::new(AtomicBool::new(false));
        let worker_release = release.clone();
        let cleaned = Arc::new(AtomicBool::new(false));
        let worker_cleaned = cleaned.clone();
        let completion = registry.spawn_managed_owner(thread_key, move |running| {
            while !worker_release.load(Ordering::Acquire) {
                thread::yield_now();
            }
            running
                .complete_with_cleanup(ExecutorResult::Exited(42), || {
                    worker_cleaned.store(true, Ordering::Release);
                })
                .retire();
        });
        endpoint.wait(observed, None);
        let token = registry
            .managed_completion(thread_key)
            .expect("token publication follows subscription");
        assert!(
            !token.is_finished(),
            "the worker is still behind the test gate"
        );

        let terminal_observed = endpoint.observe();
        release.store(true, Ordering::Release);
        endpoint.wait(terminal_observed, None);
        assert!(
            token.is_finished(),
            "owner cleanup precedes terminal notification"
        );
        assert!(cleaned.load(Ordering::Acquire));
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(42)))
        ));
        registry.shutdown(|| {});
    });
}

#[test]
fn abort_finalization_and_shutdown_exclude_collection() {
    check(|| {
        let registry = Arc::new(WorkerRegistry::default());
        let abort = Arc::new(AtomicBool::new(false));
        let collection = Arc::new(Mutex::new(()));
        let torn_down = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let (worker_abort, worker_collection, worker_torn, worker_wake, worker_exits) = (
            abort.clone(),
            collection.clone(),
            torn_down.clone(),
            wake.clone(),
            exits.clone(),
        );
        let worker_registry = registry.clone();
        let completion = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(7)).retire();
            if retired.begin_finalizing(|| worker_abort.load(Ordering::Acquire)) {
                assert!(!worker_torn.load(Ordering::Acquire));
                retired.finish_finalizing();
            }
            let mut signaled = worker_wake.0.lock().unwrap();
            while !*signaled {
                signaled = worker_wake.1.wait(signaled).unwrap();
            }
            drop(signaled);
            let _guard = worker_collection.lock().unwrap();
            assert!(worker_abort.load(Ordering::Acquire));
            assert!(worker_registry.is_quiescent(|| true));
            retired.begin_shutdown();
            drop(_guard);
            retired.finish_shutdown(true);
            worker_exits.fetch_add(1, Ordering::SeqCst);
        });
        let (collector_registry, collector_collection, collector_abort, collector_torn) = (
            registry.clone(),
            collection.clone(),
            abort.clone(),
            torn_down.clone(),
        );
        let collector = thread::spawn(move || {
            let _guard = collector_collection.lock().unwrap();
            if collector_abort.load(Ordering::Acquire) && collector_registry.is_quiescent(|| true) {
                collector_torn.store(true, Ordering::Release);
            }
        });
        abort.store(true, Ordering::Release);
        registry.shutdown(|| {
            *wake.0.lock().unwrap() = true;
            wake.1.notify_all();
        });
        collector.join().unwrap();
        registry.shutdown(|| {});
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(completion.phase(), "drained");
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(7)))
        ));
        assert!(completion.take_outcome().is_none());
    });
}

#[test]
fn finalizing_blocks_quiescence_until_finished() {
    check(|| {
        let registry = WorkerRegistry::default();
        let phase = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let worker_phase = phase.clone();
        let completion = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(1)).retire();
            assert!(retired.begin_finalizing(|| false));
            let mut state = worker_phase.0.lock().unwrap();
            state.0 = true;
            worker_phase.1.notify_all();
            while !state.1 {
                state = worker_phase.1.wait(state).unwrap();
            }
            drop(state);
            retired.finish_finalizing();
            retired.begin_shutdown();
            retired.finish_shutdown(false);
        });
        let mut state = phase.0.lock().unwrap();
        while !state.0 {
            state = phase.1.wait(state).unwrap();
        }
        assert!(!registry.is_quiescent(|| true));
        assert_eq!(completion.phase(), "finalizing");
        state.1 = true;
        phase.1.notify_all();
        drop(state);
        registry.shutdown(|| {});
        assert_eq!(completion.phase(), "leaked");
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(1)))
        ));
        assert_eq!(registry.unjoined_count(), 0);
    });
}

#[test]
fn finalizer_lifecycle_publication_wakes_quiescence_recheck() {
    check(|| {
        let registry = Arc::new(WorkerRegistry::default());
        let endpoint = std::sync::Arc::new(dotnet_vm::wake::WakeEndpoint::new());
        let wake_endpoint = std::sync::Arc::clone(&endpoint);
        let _subscription = registry.subscribe_wake(std::sync::Arc::new(move || {
            wake_endpoint.notify();
        }));
        let (entered_tx, entered_rx) = loom::sync::mpsc::channel();
        let (finish_tx, finish_rx) = loom::sync::mpsc::channel();
        let worker_registry = Arc::clone(&registry);
        let completion = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(1)).retire();
            assert!(retired.begin_finalizing(|| false));
            entered_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
            retired.finish_finalizing();
            retired.begin_shutdown();
            retired.finish_shutdown(true);
        });
        entered_rx.recv().unwrap();
        assert!(!worker_registry.is_quiescent(|| true));
        assert_eq!(completion.phase(), "finalizing");

        let observed = endpoint.observe();
        finish_tx.send(()).unwrap();
        endpoint.wait(observed, None);
        assert!(worker_registry.is_quiescent(|| true));
        loop {
            let observed = endpoint.observe();
            if completion.phase() == "drained" {
                break;
            }
            endpoint.wait(observed, None);
        }
        assert_eq!(completion.phase(), "drained");
        registry.shutdown(|| {});
    });
}

#[test]
fn stable_indices_and_handles_across_multiple_workers() {
    check(|| {
        let registry = WorkerRegistry::default();
        let first = registry.spawn_owner(|running| {
            running.complete(ExecutorResult::Exited(11)).retire();
        });
        let second = registry.spawn_owner(|running| {
            running.complete(ExecutorResult::Exited(22)).retire();
        });
        assert_eq!((first.index(), second.index()), (0, 1));
        assert_eq!(registry.unjoined_count(), 2);
        registry.shutdown(|| {});
        assert_eq!(registry.unjoined_count(), 0);
        registry.shutdown(|| {});
        assert_eq!(registry.unjoined_count(), 0);
        assert!(matches!(
            first.take_outcome(),
            Some(Ok(ExecutorResult::Exited(11)))
        ));
        assert!(matches!(
            second.take_outcome(),
            Some(Ok(ExecutorResult::Exited(22)))
        ));
        assert!(first.take_outcome().is_none());
        assert!(second.take_outcome().is_none());
    });
}

#[test]
fn shutdown_joins_worker_spawned_after_signal() {
    check(|| {
        let registry = Arc::new(WorkerRegistry::default());
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let late = Arc::new(Mutex::new(None));
        let (owner_registry, owner_wake, owner_late) =
            (registry.clone(), wake.clone(), late.clone());
        let first = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(3)).retire();
            let mut signaled = owner_wake.0.lock().unwrap();
            while !*signaled {
                signaled = owner_wake.1.wait(signaled).unwrap();
            }
            drop(signaled);
            let completion = owner_registry.spawn_owner(|running| {
                running.complete(ExecutorResult::Exited(4)).retire();
            });
            *owner_late.lock().unwrap() = Some(completion);
            retired.begin_shutdown();
            retired.finish_shutdown(true);
        });
        registry.shutdown(|| {
            *wake.0.lock().unwrap() = true;
            wake.1.notify_all();
        });
        assert_eq!(registry.unjoined_count(), 0);
        assert_eq!(first.phase(), "drained");
        let second = late.lock().unwrap().take().unwrap();
        assert_eq!((first.index(), second.index()), (0, 1));
        assert!(matches!(
            first.take_outcome(),
            Some(Ok(ExecutorResult::Exited(3)))
        ));
        assert!(matches!(
            second.take_outcome(),
            Some(Ok(ExecutorResult::Exited(4)))
        ));
        registry.shutdown(|| {});
        assert_eq!(registry.unjoined_count(), 0);
    });
}

#[test]
fn abort_prevents_new_finalization() {
    check(|| {
        let registry = WorkerRegistry::default();
        let aborted = Arc::new(AtomicBool::new(true));
        let worker_abort = aborted.clone();
        let completion = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(0)).retire();
            assert!(!retired.begin_finalizing(|| worker_abort.load(Ordering::Acquire)));
            retired.begin_shutdown();
            retired.finish_shutdown(true);
        });
        registry.shutdown(|| {});
        assert_eq!(completion.phase(), "drained");
    });
}

#[test]
fn panic_publishes_leaked_outcome_and_wakes_waiter() {
    check(|| {
        let registry = WorkerRegistry::default();
        let completion = registry.spawn_owner(|_| panic!("worker failed"));
        let endpoint = std::sync::Arc::new(dotnet_vm::wake::WakeEndpoint::new());
        let observed = endpoint.observe();
        let wake_endpoint = endpoint.clone();
        let _subscription = registry.subscribe_wake(std::sync::Arc::new(move || {
            wake_endpoint.notify();
        }));
        if !completion.is_finished() {
            endpoint.wait(observed, None);
        }
        assert_eq!(completion.phase(), "leaked");
        assert!(matches!(completion.take_outcome(), Some(Err(_))));
        assert!(completion.take_outcome().is_none());
        registry.shutdown(|| {});
        assert_eq!(registry.unjoined_count(), 0);
    });
}

#[test]
fn release_excludes_collection_and_shutdown_joins_once() {
    check(|| {
        let registry = Arc::new(WorkerRegistry::default());
        // This models collection exclusion and registration, not gc-arena marking.
        let registered = Arc::new(Mutex::new(true));
        let drains = Arc::new(AtomicUsize::new(0));
        let (worker_registered, worker_drains) = (registered.clone(), drains.clone());
        let completion = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(42)).retire();
            let releasing = {
                let mut registered = worker_registered.lock().unwrap();
                let releasing = retired.begin_release().unwrap();
                assert!(*registered);
                *registered = false;
                releasing
            };
            // Drain takes place after dropping collection exclusion.
            worker_drains.fetch_add(1, Ordering::SeqCst);
            releasing.finish(true);
        });
        let collector_registered = registered.clone();
        let collector_drains = drains.clone();
        let collector = thread::spawn(move || {
            let registered = collector_registered.lock().unwrap();
            if *registered {
                // A registered owner is still available for this collection snapshot.
                assert_eq!(collector_drains.load(Ordering::SeqCst), 0);
            }
        });
        registry.shutdown(|| {});
        collector.join().unwrap();
        registry.shutdown(|| {});
        assert!(!*registered.lock().unwrap());
        assert_eq!(drains.load(Ordering::SeqCst), 1);
        assert_eq!(registry.joins_completed(), 1);
        assert_eq!(registry.unjoined_count(), 0);
        assert_eq!(completion.phase(), "released");
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(42)))
        ));
        assert!(completion.take_outcome().is_none());
    });
}

#[test]
fn release_reaper_and_shutdown_join_once() {
    check(|| {
        let registry = Arc::new(WorkerRegistry::default());
        let drains = Arc::new(AtomicUsize::new(0));
        let worker_drains = drains.clone();
        let completion = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(17)).retire();
            let releasing = retired.begin_release().unwrap();
            worker_drains.fetch_add(1, Ordering::SeqCst);
            releasing.finish(true);
        });
        let reaper_registry = registry.clone();
        let reaper = thread::spawn(move || reaper_registry.reap_released());
        registry.shutdown(|| {});
        reaper.join().unwrap();
        registry.reap_released();
        registry.shutdown(|| {});
        assert_eq!(drains.load(Ordering::SeqCst), 1);
        assert_eq!(registry.joins_completed(), 1);
        assert!(completion.is_joined());
        assert_eq!(completion.phase(), "released");
        assert_eq!(completion.index(), 0);
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(17)))
        ));
        assert!(completion.take_outcome().is_none());
    });
}

#[test]
fn failed_release_preserves_consumed_outcome_through_shutdown() {
    check(|| {
        let registry = WorkerRegistry::default();
        let phase = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let worker_phase = phase.clone();
        let completion = registry.spawn_owner(move |running| {
            let retired = running.complete(ExecutorResult::Exited(5)).retire();
            let releasing = retired.begin_release().unwrap();
            let mut state = worker_phase.0.lock().unwrap();
            state.0 = true;
            worker_phase.1.notify_all();
            while !state.1 {
                state = worker_phase.1.wait(state).unwrap();
            }
            drop(state);
            // Dropping an unfinished guard publishes Leaked, not Released.
            drop(releasing);
        });
        let mut state = phase.0.lock().unwrap();
        while !state.0 {
            state = phase.1.wait(state).unwrap();
        }
        assert_eq!(completion.phase(), "releasing");
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(5)))
        ));
        state.1 = true;
        phase.1.notify_all();
        drop(state);
        registry.shutdown(|| {});
        assert_eq!(completion.phase(), "leaked");
        assert!(completion.take_outcome().is_none());
        assert_eq!(registry.joins_completed(), 1);
    });
}

/// `ManagedThread` for the registry, as far as abandoning goes. `loom_stw` has its other states.
struct NativeThread {
    state: AtomicUsize,
    arena: loom::cell::UnsafeCell<usize>,
}

const RUNNING: usize = 0;
const NATIVE: usize = 3;
const NATIVE_HELD: usize = 4;
const NATIVE_ABANDONED: usize = 5;
const ABANDONED_HELD: usize = 6;

// SAFETY: F1.LentArenaExclusive — as for the production `LentArena`. Loom fails the model if two
// accesses to the cell can overlap.
unsafe impl Sync for NativeThread {}

impl NativeThread {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            state: AtomicUsize::new(RUNNING),
            arena: loom::cell::UnsafeCell::new(0),
        })
    }

    fn advance(&self, transitions: [(usize, usize); 2]) -> bool {
        self.state
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                let transition = transitions.iter().find(|(from, _)| *from == state);
                transition.map(|(_, to)| *to)
            })
            .is_ok()
    }

    /// `OwnThread::enter` and the check in `Executor::invoke_native`. Returns whether the thread
    /// calls.
    fn enter(&self, abort: &AtomicBool) -> bool {
        self.state.store(NATIVE, Ordering::SeqCst);
        fence(Ordering::SeqCst);
        !abort.load(Ordering::SeqCst)
    }

    fn use_arena(&self) {
        // SAFETY: F1.LentArenaExclusive — loom checks this claim in every interleaving.
        self.arena.with_mut(|uses| unsafe { *uses += 1 });
    }

    /// Returns `false` where the production thread parks for good.
    fn leave(&self) -> bool {
        loop {
            match self.state.load(Ordering::SeqCst) {
                NATIVE => {
                    if self.advance([(NATIVE, RUNNING), (NATIVE, RUNNING)]) {
                        return true;
                    }
                }
                NATIVE_HELD => thread::yield_now(),
                _ => return false,
            }
        }
    }
}

/// `AbortSignal::request_abort`. Loom gives sequentially consistent accesses only acquire and
/// release semantics. The fences here and in `enter` stand for their total order.
fn request_abort(abort: &AtomicBool) {
    abort.store(true, Ordering::SeqCst);
    fence(Ordering::SeqCst);
}

impl workers::NativeCaller for NativeThread {
    fn abandon(&self) -> bool {
        self.advance([(NATIVE, NATIVE_ABANDONED), (NATIVE_HELD, ABANDONED_HELD)])
    }
}

/// The native call returns only after shutdown has. The worker enters native code before, during
/// or after the search for such threads.
#[test]
fn shutdown_does_not_wait_for_a_native_call() {
    use std::sync::atomic::{AtomicUsize as HostUsize, Ordering as HostOrdering};
    static CALLED: HostUsize = HostUsize::new(0);
    static SKIPPED: HostUsize = HostUsize::new(0);
    check(|| {
        let registry = WorkerRegistry::default();
        let abort = Arc::new(AtomicBool::new(false));
        let returned = Arc::new((Mutex::new(false), Condvar::new()));
        let native = NativeThread::new();
        let (worker_abort, worker_returned, worker_native) =
            (abort.clone(), returned.clone(), native.clone());
        let completion = registry.spawn_owner(move |running| {
            running.attach_native_caller(worker_native.clone());
            worker_native.use_arena();
            if !worker_native.enter(&worker_abort) {
                SKIPPED.fetch_add(1, HostOrdering::Relaxed);
            } else {
                CALLED.fetch_add(1, HostOrdering::Relaxed);
                let mut returned = worker_returned.0.lock().unwrap();
                while !*returned {
                    returned = worker_returned.1.wait(returned).unwrap();
                }
            }
            if worker_native.leave() {
                worker_native.use_arena();
                running.complete(ExecutorResult::Exited(0)).retire();
            }
        });
        request_abort(&abort);
        registry.shutdown(|| {});
        if native.state.load(Ordering::SeqCst) == NATIVE_ABANDONED {
            assert_eq!(completion.phase(), "leaked");
            assert!(completion.take_outcome().is_none());
            // Exclusive although the thread still runs.
            native.use_arena();
        } else {
            assert_eq!(completion.phase(), "retired");
        }
        assert_eq!(registry.unjoined_count(), 0);
        *returned.0.lock().unwrap() = true;
        returned.1.notify_all();
    });
    assert!(CALLED.load(HostOrdering::Relaxed) > 0 && SKIPPED.load(HostOrdering::Relaxed) > 0);
}

/// The call returns, a collector takes and returns the arena, and the VM ends, in any order.
#[test]
fn shutdown_races_with_a_returning_call_and_a_collector() {
    check(|| {
        let registry = WorkerRegistry::default();
        let abort = Arc::new(AtomicBool::new(false));
        let native = NativeThread::new();
        let (worker_abort, worker_native) = (abort.clone(), native.clone());
        let completion = registry.spawn_owner(move |running| {
            running.attach_native_caller(worker_native.clone());
            // The call, if there is one, returns at once.
            worker_native.enter(&worker_abort);
            if worker_native.leave() {
                worker_native.use_arena();
                running.complete(ExecutorResult::Exited(0)).retire();
            }
        });
        let collector_native = native.clone();
        let collector = thread::spawn(move || {
            if collector_native.advance([(NATIVE, NATIVE_HELD), (NATIVE_ABANDONED, ABANDONED_HELD)])
            {
                collector_native.use_arena();
                assert!(
                    collector_native
                        .advance([(NATIVE_HELD, NATIVE), (ABANDONED_HELD, NATIVE_ABANDONED)])
                );
            }
        });
        request_abort(&abort);
        registry.shutdown(|| {});
        collector.join().unwrap();
        match native.state.load(Ordering::SeqCst) {
            NATIVE_ABANDONED => assert_eq!(completion.phase(), "leaked"),
            RUNNING => assert_eq!(completion.phase(), "retired"),
            state => panic!("unexpected state {state}"),
        }
        assert_eq!(registry.unjoined_count(), 0);
        native.use_arena();
    });
}

/// The entry thread enters native code while two workers stop, one of which has ended the VM. The
/// call returns only when the exit hook has run (`blocks`), or at once.
fn entry_thread_in_native_code(blocks: bool) -> (usize, usize) {
    use std::sync::atomic::{AtomicUsize as HostUsize, Ordering as HostOrdering};
    let abandoned = std::sync::Arc::new(HostUsize::new(0));
    let stopped = std::sync::Arc::new(HostUsize::new(0));
    let (model_abandoned, model_stopped) = (abandoned.clone(), stopped.clone());
    check(move || {
        let registry = WorkerRegistry::default();
        let entry = Arc::new(workers::EntryThread::default());
        entry.set_hook(|_| unreachable!("the model counts instead"));
        let abort = Arc::new(AtomicBool::new(false));
        let hooks = Arc::new((Mutex::new(0), Condvar::new()));
        let native = NativeThread::new();
        for ends_vm in [true, false] {
            let (entry, abort, hooks) = (entry.clone(), abort.clone(), hooks.clone());
            registry.spawn_owner(move |running| {
                if ends_vm {
                    request_abort(&abort);
                }
                running.complete(ExecutorResult::Exited(0)).retire();
                // `Executor::end_process_without_entry_thread`.
                if abort.load(Ordering::SeqCst) && entry.abandon().is_some() {
                    *hooks.0.lock().unwrap() += 1;
                    hooks.1.notify_all();
                }
            });
        }

        let running = entry.run(native.clone());
        native.use_arena();
        if native.enter(&abort) && blocks {
            // If no worker abandons this thread, loom reports a deadlock.
            let mut count = hooks.0.lock().unwrap();
            while *count == 0 {
                count = hooks.1.wait(count).unwrap();
            }
        }
        let returned = native.leave();
        if returned {
            native.use_arena();
            drop(running);
            model_stopped.fetch_add(1, HostOrdering::Relaxed);
        } else {
            std::mem::forget(running);
            model_abandoned.fetch_add(1, HostOrdering::Relaxed);
        }
        registry.shutdown(|| {});
        assert_eq!(*hooks.0.lock().unwrap(), usize::from(!returned));
    });
    (
        abandoned.load(HostOrdering::Relaxed),
        stopped.load(HostOrdering::Relaxed),
    )
}

#[test]
fn one_worker_ends_the_process_for_an_entry_thread_that_stays_in_native_code() {
    let (abandoned, stopped) = entry_thread_in_native_code(true);
    assert!(abandoned > 0 && stopped > 0);
}

#[test]
fn the_exit_hook_runs_only_if_the_entry_thread_does_not_come_back() {
    let (abandoned, stopped) = entry_thread_in_native_code(false);
    assert!(abandoned > 0 && stopped > 0);
}
