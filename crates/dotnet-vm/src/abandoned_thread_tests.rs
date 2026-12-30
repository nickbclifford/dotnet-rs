//! The end of a VM while a worker is in native code. A closure stands for native code.
use super::{
    executor_collection_tests::{PAYLOAD, allocate_unrooted, probe, shared},
    executor_teardown_tests::allocate_witness,
    lent_arena_tests::{allocate_array, collect, recv, root, with_target},
    *,
};
use crate::{
    gc::coordinator::GcCycleGuard,
    test_utils::{
        foreign_reference::{decode_reference, encode_reference},
        reply_wait,
    },
    threading::{
        ThreadManagerOps,
        native::{ABANDONED_TEST_HOOK, HELD_WAIT_TEST_HOOK},
        workers::WorkerCompletion,
    },
};
use dotnet_utils::gc::GCHandleType;
use dotnet_value::layout::Scalar;
use std::{
    sync::{
        atomic::{AtomicPtr, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Fails the test, and does not hang it, if the end of a VM waits for native code.
fn within_deadline(test: impl FnOnce() + Send + 'static) {
    let (done_tx, done_rx) = mpsc::channel();
    let body = thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(test));
        let _ = done_tx.send(());
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    });
    done_rx
        .recv_timeout(reply_wait(Duration::from_secs(60)))
        .expect("the end of the VM waits for native code");
    if let Err(panic) = body.join() {
        std::panic::resume_unwind(panic);
    }
}

/// A foreground worker that has just entered native code. It stays there until [`Self::leave`].
struct NativeWorker<T> {
    completion: WorkerCompletion,
    prepared: T,
    /// What native code does next. It returns when this is dropped.
    actions: mpsc::Sender<Box<dyn FnOnce() + Send>>,
    done: mpsc::Receiver<()>,
    waiting: mpsc::Receiver<()>,
    parked: mpsc::Receiver<()>,
}

impl<T: Send + 'static> NativeWorker<T> {
    fn start(
        shared: &Arc<SharedGlobalState>,
        prepare: impl FnOnce(&mut Executor) -> T + Send + 'static,
    ) -> Self {
        let worker_shared = Arc::clone(shared);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (actions, action_rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        let (done_tx, done) = mpsc::channel();
        let (waiting_tx, waiting) = mpsc::channel();
        let (parked_tx, parked) = mpsc::channel();
        let completion = shared.workers.spawn_owner(move |worker| {
            let mut executor = Executor::new(worker_shared);
            worker.attach_native_caller(executor.own_thread.native_caller());
            HELD_WAIT_TEST_HOOK.set(Some(Box::new(move || waiting_tx.send(()).unwrap())));
            ABANDONED_TEST_HOOK.set(Some(Box::new(move || parked_tx.send(()).unwrap())));
            let prepared = prepare(&mut executor);
            executor
                .in_native(|_| {
                    entered_tx.send(prepared).unwrap();
                    for action in action_rx {
                        action();
                        done_tx.send(()).unwrap();
                    }
                })
                .unwrap();
            // An abandoned thread does not get here.
            executor.serve_retired(worker.complete(ExecutorResult::Exited(0)));
        });
        Self {
            completion,
            prepared: recv(&entered_rx),
            actions,
            done,
            waiting,
            parked,
        }
    }

    fn run_in_native(&self, action: impl FnOnce() + Send + 'static) {
        self.actions.send(Box::new(action)).unwrap();
        recv(&self.done);
    }

    /// Lets the native call return.
    fn leave(self) -> LeftWorker {
        LeftWorker {
            completion: self.completion,
            waiting: self.waiting,
            parked: self.parked,
        }
    }
}

struct LeftWorker {
    completion: WorkerCompletion,
    /// Receives when the thread waits for a collector.
    waiting: mpsc::Receiver<()>,
    /// Receives when the thread parks for good.
    parked: mpsc::Receiver<()>,
}

/// Ends the VM as the CLI does. The caller has requested the abort.
fn tear_down(mut main: Executor) {
    let shared = Arc::clone(&main.shared);
    main.wait_for_foreground_workers();
    let arena = main.extract_arena();
    drop(main);
    shared.shutdown_workers();
    drop(arena);
}

fn pinned_buffer(executor: &mut Executor) -> AtomicPtr<u8> {
    let handle = allocate_array(
        executor,
        BaseType::UInt8,
        Scalar::UInt8,
        8,
        GCHandleType::Pinned,
    );
    with_target(executor, handle, |_, array| {
        // SAFETY: F10.RawMemoryAccessValid — the handle keeps the array, and only native code
        // accesses its elements from here on.
        AtomicPtr::new(unsafe { array.0.unwrap().borrow().storage.raw_data_ptr() })
    })
}

/// Native code keeps writing to its own thread's buffer and to one that the main thread allocated
/// after the VM has ended and another one has collected. Then it returns.
#[test]
fn the_end_of_the_vm_abandons_a_thread_and_keeps_what_its_native_code_uses() {
    within_deadline(|| {
        let ended = shared();
        let mut main = Executor::new(Arc::clone(&ended));
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        allocate_witness(&mut main, Arc::clone(&drops));
        let foreign = pinned_buffer(&mut main);
        let worker = NativeWorker::start(&ended, pinned_buffer);
        let own = AtomicPtr::new(worker.prepared.load(Ordering::Relaxed));
        let buffers = Arc::new([own, foreign]);
        let write = |value: u8| {
            let buffers = Arc::clone(&buffers);
            worker.run_in_native(move || {
                for buffer in buffers.iter() {
                    let last = buffer.load(Ordering::Relaxed).wrapping_add(7);
                    // SAFETY: F11.NativeCallOperandsRetained — each array is eight bytes long and
                    // stays allocated until the call returns, also after the end of its VM.
                    unsafe { last.write_volatile(value) };
                }
            });
        };
        write(1);

        ended.abort_signal().request_abort();
        tear_down(main);
        assert_eq!(worker.completion.phase(), "leaked");
        assert!(ended.thread_manager.has_abandoned_thread());
        assert_eq!(drops.load(Ordering::SeqCst), 0, "native code can reach it");
        write(2);

        let next = shared();
        let mut main = Executor::new(Arc::clone(&next));
        let (_, garbage) = allocate_unrooted(&mut main);
        assert_eq!(collect(&main), 0);
        assert_eq!(probe(&mut main, garbage), None);
        write(3);
        let left = worker.leave();
        recv(&left.parked);
        assert_eq!(collect(&main), 0);
        next.abort_signal().request_abort();
        tear_down(main);
        assert!(ended.thread_manager.has_abandoned_thread());
    });
}

/// Until the VM is gone a collection can still happen. The abandoned thread's arena has the only
/// reference to an object of the main thread, and garbage of its own.
#[test]
fn a_collection_traces_and_sweeps_the_arena_of_an_abandoned_thread() {
    within_deadline(|| {
        let shared = shared();
        let mut main = Executor::new(Arc::clone(&shared));
        let (_, kept) = allocate_unrooted(&mut main);
        let reference = with_target(&mut main, kept, |_, object| encode_reference(object));
        let worker = NativeWorker::start(&shared, |executor| {
            let array = allocate_array(
                executor,
                BaseType::Object,
                Scalar::ObjectRef,
                1,
                GCHandleType::Normal,
            );
            with_target(executor, array, |gc, array| {
                let object = decode_reference(reference, gc);
                array.with_data_mut(gc, |data| object.write(data));
            });
            (array, allocate_unrooted(executor).1)
        });
        let (array, garbage) = worker.prepared;

        shared.abort_signal().request_abort();
        shared.workers.abandon_native_callers();
        assert_eq!(worker.completion.phase(), "leaked");
        for _ in 0..2 {
            assert_eq!(collect(&main), 1);
            assert_eq!(probe(&mut main, kept).as_deref(), Some(PAYLOAD));
            assert_eq!(probe(&mut main, garbage), None);
        }
        let left = worker.leave();
        recv(&left.parked);
        // The thread has not taken its arena back.
        assert_eq!(collect(&main), 1);
        assert_eq!(probe(&mut main, kept).as_deref(), Some(PAYLOAD));
        shared.gc_handles.free(array);
        assert_eq!(collect(&main), 1);
        assert_eq!(probe(&mut main, kept), None);
        tear_down(main);
    });
}

/// The VM ends while a collector holds the arena. `returned` says whether the thread already waits
/// for that collector.
fn abandon_during_a_collection(returned: bool) {
    within_deadline(move || {
        let shared = shared();
        let mut main = Executor::new(Arc::clone(&shared));
        let worker = NativeWorker::start(&shared, |executor| {
            let (_, kept) = allocate_unrooted(executor);
            root(executor, kept);
            kept
        });
        let kept = worker.prepared;
        let mut worker = Some(worker);

        let session = shared.gc_coordinator.begin_collection().unwrap();
        let mut stw = shared.thread_manager.request_stop_the_world();
        assert_eq!(stw.held_arenas().len(), 1);
        let left = returned.then(|| {
            let left = worker.take().unwrap().leave();
            recv(&left.waiting);
            left
        });
        shared.abort_signal().request_abort();
        shared.workers.abandon_native_callers();
        let mut cycle = GcCycleGuard::new(session, stw);
        cycle.collect_all_arenas(main.thread_id);
        drop(cycle);

        let left = left.unwrap_or_else(|| worker.take().unwrap().leave());
        assert_eq!(left.completion.phase(), "leaked");
        recv(&left.parked);
        // The collector put the arena back where the next one finds it.
        assert_eq!(collect(&main), 1);
        assert_eq!(probe(&mut main, kept).as_deref(), Some(PAYLOAD));
        tear_down(main);
    });
}

#[test]
fn a_thread_is_abandoned_while_a_collector_holds_its_arena() {
    abandon_during_a_collection(false);
}

#[test]
fn a_thread_that_waits_for_a_collector_is_abandoned() {
    abandon_during_a_collection(true);
}

/// A call that returns after the abort, before anything looked for threads in native code: the
/// worker ends as usual, and its arena is freed.
#[test]
fn a_call_that_returns_before_its_thread_is_abandoned_completes() {
    within_deadline(|| {
        let shared = shared();
        let main = Executor::new(Arc::clone(&shared));
        let drops = std::sync::Arc::new(AtomicUsize::new(0));
        let witness = Arc::clone(&drops);
        let worker = NativeWorker::start(&shared, move |executor| {
            allocate_witness(executor, witness);
        });
        shared.abort_signal().request_abort();
        let left = worker.leave();
        let deadline = Instant::now() + reply_wait(Duration::from_secs(30));
        while !left.completion.is_finished() && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(left.completion.is_finished());
        tear_down(main);
        assert_eq!(left.completion.phase(), "drained");
        assert!(!shared.thread_manager.has_abandoned_thread());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(left.parked.try_recv().is_err());
    });
}

/// A foreground thread in native code keeps the VM alive until something requests the abort.
#[test]
fn a_foreground_thread_in_native_code_delays_the_end() {
    within_deadline(|| {
        let shared = shared();
        let mut main = Executor::new(Arc::clone(&shared));
        let worker = NativeWorker::start(&shared, |_| ());
        assert!(
            !shared
                .workers
                .foreground_quiescent(|| true, || panic!("a foreground worker still runs"))
        );
        assert_eq!(worker.completion.phase(), "running");
        let completion = worker.leave().completion;
        main.wait_for_foreground_workers();
        assert!(completion.is_finished());
        assert!(!shared.is_abort_requested());
        tear_down(main);
        assert_eq!(completion.phase(), "drained");
    });
}
