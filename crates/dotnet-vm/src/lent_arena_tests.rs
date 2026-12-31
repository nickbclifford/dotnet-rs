//! Collections that use the arenas of threads in native code. A closure stands for native code.
use super::{
    executor_collection_tests::{PAYLOAD, allocate_unrooted, probe, shared},
    *,
};
use crate::{
    gc::coordinator::GcCycleGuard,
    test_utils::{
        foreign_reference::{decode_reference, encode_reference},
        reply_wait, test_gc_handle,
        worker::Worker,
    },
    threading::{ThreadManagerOps, native::HELD_WAIT_TEST_HOOK},
};
use dotnet_types::{generics::ConcreteType, resolution::ResolutionS};
use dotnet_utils::gc::GCHandleType;
use dotnet_value::{
    layout::{ArrayLayoutManager, HasLayout, LayoutManager, Scalar},
    object::{HeapStorage, Vector},
    storage::FieldStorage,
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

pub(super) fn recv<T>(receiver: &mpsc::Receiver<T>) -> T {
    receiver
        .recv_timeout(reply_wait(Duration::from_secs(30)))
        .unwrap()
}

/// Collects from the executor's thread and returns how many arenas it took from native code.
pub(super) fn collect(executor: &Executor) -> usize {
    let shared = Arc::clone(&executor.shared);
    let session = shared.gc_coordinator.begin_collection().unwrap();
    let mut stw = shared.thread_manager.request_stop_the_world();
    let held = stw.held_arenas().len();
    let mut cycle = GcCycleGuard::new(session, stw);
    cycle.collect_all_arenas(executor.thread_id);
    held
}

/// Allocates a zeroed array and a handle of `kind` to it.
pub(super) fn allocate_array(
    executor: &mut Executor,
    element: BaseType<ConcreteType>,
    scalar: Scalar,
    length: usize,
    kind: GCHandleType,
) -> usize {
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                let layout = LayoutManager::Scalar(scalar);
                let bytes = layout.size().as_usize() * length;
                let vector = Vector::new(
                    ConcreteType::new(ResolutionS::NULL, element),
                    ArrayLayoutManager {
                        element_layout: Arc::new(layout),
                        length,
                    },
                    vec![0; bytes],
                );
                // SAFETY: F1.GcHandleRooted — engine is the live arena root and the handle stays
                // within this mutation.
                let handle = unsafe { test_gc_handle(gc, engine) };
                let array = ObjectRef::new(handle, HeapStorage::Vec(Box::new(vector)));
                engine.stack.shared.gc_handles.alloc(array, kind)
            })
        })
        .unwrap()
}

/// Calls `f` with the object of a handle.
pub(super) fn with_target<R>(
    executor: &mut Executor,
    handle: usize,
    f: impl for<'gc> FnOnce(GCHandle<'gc>, ObjectRef<'gc>) -> R,
) -> R {
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the mutation is active for the whole call of `f`.
                let (object, _) = unsafe { engine.stack.shared.gc_handles.get(handle) }.unwrap();
                // SAFETY: F1.GcHandleRooted — as above, for the engine and its stack.
                f(unsafe { test_gc_handle(gc, engine) }, object)
            })
        })
        .unwrap()
}

pub(super) fn root(executor: &mut Executor, handle: usize) -> usize {
    let shared = Arc::clone(&executor.shared);
    with_target(executor, handle, |_, object| {
        shared.gc_handles.alloc(object, GCHandleType::Normal)
    })
}

/// Pin either an object or a one-element array with a reference beside an integer.
/// The target has only a weak handle outside that storage.
fn pinned_pair(owner: &mut Executor, array: bool) -> (*mut i32, usize) {
    use dotnet_types::TypeDescription;
    use dotnet_value::Object;
    let (_, witness) = allocate_unrooted(owner);
    let shared = Arc::clone(&owner.shared);
    let number = with_target(owner, witness, |gc, target| {
        let layout = dotnet_runtime_resolver::LayoutFactory::create_field_layout(
            [
                (
                    TypeDescription::NULL,
                    "target",
                    None,
                    Arc::new(Scalar::ObjectRef.into()),
                ),
                (
                    TypeDescription::NULL,
                    "number",
                    None,
                    Arc::new(Scalar::Int32.into()),
                ),
            ],
            dotnetdll::prelude::Layout::Automatic,
            0,
            1,
        )
        .unwrap();
        let mut bytes = vec![0; layout.total_size];
        target.write(&mut bytes);
        let storage = if array {
            HeapStorage::Vec(Box::new(Vector::new(
                ConcreteType::new(
                    ResolutionS::NULL,
                    BaseType::valuetype(TypeDescription::NULL.index),
                ),
                ArrayLayoutManager {
                    element_layout: Arc::new(layout.into()),
                    length: 1,
                },
                bytes,
            )))
        } else {
            HeapStorage::Obj(Box::new(Object::new(
                TypeDescription::NULL,
                Default::default(),
                FieldStorage::new(Arc::new(layout), bytes),
            )))
        };
        let object = ObjectRef::new(gc, storage);
        shared.gc_handles.alloc(object, GCHandleType::Pinned);
        // SAFETY: F10.RawMemoryAccessValid — the pinned storage has a writable integer
        // after the reference and stays live throughout the native call.
        let base = unsafe { object.0.unwrap().borrow().storage.raw_data_ptr() };
        base.wrapping_add(ObjectRef::SIZE).cast::<i32>()
    });
    (number, witness)
}

#[test]
fn a_lent_arena_is_swept_while_native_code_writes_to_its_buffer() {
    let mut owner = Executor::new(shared());
    let (_, garbage) = allocate_unrooted(&mut owner);
    let (_, kept) = allocate_unrooted(&mut owner);
    root(&mut owner, kept);
    let (object_number, object_target) = pinned_pair(&mut owner, false);
    let (array_number, array_target) = pinned_pair(&mut owner, true);
    let pinned = allocate_array(
        &mut owner,
        BaseType::UInt8,
        Scalar::UInt8,
        8,
        GCHandleType::Pinned,
    );
    let buffer = with_target(&mut owner, pinned, |_, array| {
        // SAFETY: F10.RawMemoryAccessValid — the handle keeps the array, and only the closure
        // below writes to it.
        unsafe { array.0.unwrap().borrow().storage.raw_data_ptr() }
    });

    let shared = Arc::clone(&owner.shared);
    let (native_tx, native_rx) = mpsc::channel::<()>();
    let collected = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&collected);
    let collector = thread::spawn(move || {
        let executor = Executor::new(shared);
        native_rx.recv().unwrap();
        let held = collect(&executor);
        done.store(true, Ordering::Release);
        held
    });
    let collector = Worker::new(collector, native_tx);
    let mut writes = 0u8;
    owner
        .in_native(|_| {
            collector.resources().send(()).unwrap();
            // The writes have no order with the collection. Perform each at least once,
            // before observing completion, even if the collector finishes immediately.
            for number in [object_number, array_number] {
                // SAFETY: F10.RawMemoryAccessValid — pinned_pair keeps both integers live,
                // and only this thread accesses them during the call.
                unsafe { number.write_unaligned(42) };
            }
            while !collected.load(Ordering::Acquire) {
                writes = writes.wrapping_add(1);
                // SAFETY: F10.RawMemoryAccessValid — the pinned array is eight bytes long, and
                // nothing else accesses its elements until the closure returns.
                unsafe { buffer.wrapping_add(3).write_volatile(writes) };
                thread::yield_now();
            }
        })
        .unwrap();
    assert_eq!(collector.finish().unwrap(), 1);

    for target in [object_target, array_target] {
        assert_eq!(probe(&mut owner, target).as_deref(), Some(PAYLOAD));
    }
    assert_eq!(probe(&mut owner, garbage), None);
    assert_eq!(probe(&mut owner, kept).as_deref(), Some(PAYLOAD));
    with_target(&mut owner, pinned, |_, array| {
        assert_eq!(
            array.with_data(|data| data.to_vec()),
            [0, 0, 0, writes, 0, 0, 0, 0]
        );
    });
    // The arena still works: it allocates, and its own thread collects it.
    let (_, garbage) = allocate_unrooted(&mut owner);
    assert_eq!(collect(&owner), 0);
    assert_eq!(probe(&mut owner, garbage), None);
    assert_eq!(probe(&mut owner, kept).as_deref(), Some(PAYLOAD));
}

/// An executor whose thread enters native code for each message, and leaves it at the next one.
struct NativeThread {
    worker: Worker<(), mpsc::Sender<Task>>,
    replies: mpsc::Receiver<()>,
}

type Task = Box<dyn FnOnce(&mut Executor) + Send>;

impl NativeThread {
    fn start(shared: &Arc<SharedGlobalState>) -> Self {
        let shared = Arc::clone(shared);
        let (task_tx, task_rx) = mpsc::channel::<Task>();
        let (reply_tx, replies) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut executor = Executor::new(shared);
            let mut next = task_rx.recv();
            while let Ok(task) = next {
                task(&mut executor);
                next = executor
                    .in_native(|_| {
                        reply_tx.send(()).unwrap();
                        task_rx.recv()
                    })
                    .unwrap();
            }
        });
        Self {
            worker: Worker::new(handle, task_tx),
            replies,
        }
    }

    /// Runs `task` between two native calls. The thread is in the second when this returns.
    fn run<R: Send + 'static>(&self, task: impl FnOnce(&mut Executor) -> R + Send + 'static) -> R {
        let (result_tx, result_rx) = mpsc::channel();
        let task: Task = Box::new(move |executor| {
            let _ = result_tx.send(task(executor));
        });
        self.worker.resources().send(task).unwrap();
        let result = recv(&result_rx);
        recv(&self.replies);
        result
    }
}

/// `holder`'s array refers to `target`'s string, and only that keeps the string alive.
#[test]
fn a_reference_between_two_lent_arenas_keeps_its_target() {
    let shared = shared();
    let target = NativeThread::start(&shared);
    let holder = NativeThread::start(&shared);
    let (string, reference): (usize, FieldStorage) = target.run(|executor| {
        let (_, handle) = allocate_unrooted(executor);
        let reference = with_target(executor, handle, |_, object| encode_reference(object));
        (handle, reference)
    });
    let array = holder.run(|executor| {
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
        array
    });

    let collector = Executor::new(Arc::clone(&shared));
    for _ in 0..2 {
        assert_eq!(collect(&collector), 2);
        assert_eq!(
            target
                .run(move |executor| probe(executor, string))
                .as_deref(),
            Some(PAYLOAD)
        );
    }
    holder.run(move |executor| executor.shared.gc_handles.free(array));
    collect(&collector);
    assert_eq!(target.run(move |executor| probe(executor, string)), None);
    target.worker.finish().unwrap();
    holder.worker.finish().unwrap();
}

#[test]
fn a_thread_that_unwinds_out_of_native_code_waits_for_its_arena() {
    let mut owner = Executor::new(shared());
    let (_, kept) = allocate_unrooted(&mut owner);
    root(&mut owner, kept);

    let shared = Arc::clone(&owner.shared);
    let (native_tx, native_rx) = mpsc::channel::<()>();
    let (held_tx, held_rx) = mpsc::channel();
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let collected = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&collected);
    let collector = thread::spawn(move || {
        let executor = Executor::new(Arc::clone(&shared));
        native_rx.recv().unwrap();
        let session = shared.gc_coordinator.begin_collection().unwrap();
        let stw = shared.thread_manager.request_stop_the_world();
        held_tx.send(()).unwrap();
        recv(&waiting_rx);
        let mut cycle = GcCycleGuard::new(session, stw);
        cycle.collect_all_arenas(executor.thread_id);
        done.store(true, Ordering::Release);
    });
    let collector = Worker::new(collector, native_tx);
    HELD_WAIT_TEST_HOOK.set(Some(Box::new(move || waiting_tx.send(()).unwrap())));
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        owner.in_native(|_| {
            collector.resources().send(()).unwrap();
            recv(&held_rx);
            std::panic::resume_unwind(Box::new("native"));
        })
    }));
    assert!(unwound.is_err());
    assert!(collected.load(Ordering::Acquire));
    assert_eq!(probe(&mut owner, kept).as_deref(), Some(PAYLOAD));
    collector.finish().unwrap();
}

#[test]
fn the_arena_is_out_of_reach_in_native_code() {
    let mut executor = Executor::new(shared());
    executor
        .in_native(|executor| {
            assert!(executor.with_arena(|_| ()).is_err());
            assert!(executor.extract_arena().is_none());
        })
        .unwrap();
    assert!(executor.with_arena(|_| ()).is_ok());
}
