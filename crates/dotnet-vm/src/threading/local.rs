//! GC-traced, arena-local bookkeeping for managed `System.Threading.Thread` objects.
//!
//! This deliberately lives apart from [`super::ThreadManager`]: the manager is shared between
//! arenas and must never retain arena-branded GC references. These records belong to the parent
//! executor arenas and keep thread objects and their start helpers alive while a worker may use
//! them. A completion flag removes these roots during the next trace or record edit.
//! Unstarted thread records remain rooted until arena teardown.

use super::control::ThreadControl;
use crate::wake::WakeEndpoint;
use dotnet_utils::sync::AtomicI32;
use dotnet_value::object::ObjectRef;
use gc_arena::{Collect, collect::Trace};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(not(loom))]
static NEXT_MANAGED_ID: AtomicI32 = AtomicI32::new(1);

#[cfg(loom)]
loom::lazy_static! {
    static ref NEXT_MANAGED_ID: AtomicI32 = AtomicI32::new(1);
}

/// The ID of a thread that never runs managed code. No `Thread` has it.
#[cfg(feature = "multithreading")]
pub(crate) const NO_MANAGED_ID: i32 = 0;

pub(crate) fn next_managed_id() -> i32 {
    allocate_managed_id(&NEXT_MANAGED_ID)
}

fn allocate_managed_id(counter: &AtomicI32) -> i32 {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("managed thread ID exhaustion")
}

#[cfg(feature = "multithreading")]
pub(crate) struct WorkerStart {
    pub(crate) thread: dotnet_value::object::ObjectPtr,
    /// CoreLib's `Thread.StartHelper`, which holds the delegate, its argument and the captured
    /// `ExecutionContext`.
    pub(crate) start_helper: dotnet_value::object::ObjectPtr,
    pub(crate) id: i32,
    pub(crate) retained: Arc<AtomicBool>,
    pub(crate) control: Arc<ThreadControl>,
}

/// Per-managed-Thread roots retained by a creating or starting executor arena.
pub(crate) struct ManagedThreadRecord<'gc> {
    /// The `Thread.StartHelper` a starting thread hands to its worker. Null before that, while
    /// the Thread object itself still refers to it.
    pub(crate) start_helper: ObjectRef<'gc>,
    pub(crate) retained: Arc<AtomicBool>,
}

#[cfg(any(feature = "multithreading", test))]
impl<'gc> ManagedThreadRecord<'gc> {
    pub(crate) fn new(start_helper: ObjectRef<'gc>, retained: Arc<AtomicBool>) -> Self {
        Self {
            start_helper,
            retained,
        }
    }
}

/// GC-bearing managed-Thread records owned by one executor arena.
///
/// The keys are allocated managed `System.Threading.Thread` objects. The values retain their
/// start helpers while the worker is running.
pub(crate) struct ManagedThreadLocalState<'gc> {
    records: RefCell<HashMap<ObjectRef<'gc>, ManagedThreadRecord<'gc>>>,
    current: RefCell<Option<ObjectRef<'gc>>>,
    current_id: Cell<i32>,
    control: RefCell<Arc<ThreadControl>>,
    #[cfg(not(feature = "multithreading"))]
    background: Cell<bool>,
    #[cfg(not(feature = "multithreading"))]
    finalizer_active: Cell<bool>,
    #[cfg(not(feature = "multithreading"))]
    finalizer_current: RefCell<Option<ObjectRef<'gc>>>,
    #[cfg(not(feature = "multithreading"))]
    finalizer_id: Cell<i32>,
    #[cfg(not(feature = "multithreading"))]
    finalizer_background: Cell<bool>,
    #[cfg(not(feature = "multithreading"))]
    finalizer_control: Arc<ThreadControl>,
}

impl<'gc> ManagedThreadLocalState<'gc> {
    /// State for a thread that sleeps on `wake`.
    pub(crate) fn new(wake: &Arc<WakeEndpoint>, id: i32) -> Self {
        let control = || {
            let control = ThreadControl::default();
            control.attach(wake);
            #[cfg_attr(
                not(feature = "multithreading"),
                expect(
                    clippy::arc_with_non_send_sync,
                    reason = "single-threaded builds use compat locks"
                )
            )]
            Arc::new(control)
        };
        Self {
            records: RefCell::new(HashMap::new()),
            current: RefCell::new(None),
            current_id: Cell::new(id),
            control: RefCell::new(control()),
            #[cfg(not(feature = "multithreading"))]
            background: Cell::new(false),
            #[cfg(not(feature = "multithreading"))]
            finalizer_active: Cell::new(false),
            #[cfg(not(feature = "multithreading"))]
            finalizer_current: RefCell::new(None),
            #[cfg(not(feature = "multithreading"))]
            finalizer_id: Cell::new(next_managed_id()),
            #[cfg(not(feature = "multithreading"))]
            finalizer_background: Cell::new(true),
            #[cfg(not(feature = "multithreading"))]
            finalizer_control: control(),
        }
    }

    pub(crate) fn current(&self) -> Option<ObjectRef<'gc>> {
        #[cfg(not(feature = "multithreading"))]
        if self.finalizer_active.get() {
            return *self.finalizer_current.borrow();
        }
        *self.current.borrow()
    }

    pub(crate) fn set_current(&self, thread: ObjectRef<'gc>) {
        #[cfg(not(feature = "multithreading"))]
        if self.finalizer_active.get() {
            *self.finalizer_current.borrow_mut() = Some(thread);
            return;
        }
        *self.current.borrow_mut() = Some(thread);
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn clear_current(&self) {
        *self.current.borrow_mut() = None;
    }

    pub(crate) fn current_id(&self) -> i32 {
        #[cfg(not(feature = "multithreading"))]
        if self.finalizer_active.get() {
            return self.finalizer_id.get();
        }
        self.current_id.get()
    }

    /// The running thread's control.
    pub(crate) fn control(&self) -> Arc<ThreadControl> {
        #[cfg(not(feature = "multithreading"))]
        if self.finalizer_active.get() {
            return self.finalizer_control.clone();
        }
        self.control.borrow().clone()
    }

    /// Takes on the identity the thread was given when its Thread object was created.
    #[cfg(feature = "multithreading")]
    pub(crate) fn adopt(
        &self,
        thread: ObjectRef<'gc>,
        id: i32,
        control: Arc<ThreadControl>,
        wake: &Arc<WakeEndpoint>,
    ) {
        self.set_current(thread);
        self.current_id.set(id);
        control.attach(wake);
        *self.control.borrow_mut() = control;
    }

    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn set_finalizer_active(&self, active: bool) {
        self.finalizer_active.set(active);
    }

    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn id_for(&self, thread: ObjectRef<'gc>) -> Option<i32> {
        if *self.current.borrow() == Some(thread) {
            Some(self.current_id.get())
        } else if *self.finalizer_current.borrow() == Some(thread) {
            Some(self.finalizer_id.get())
        } else {
            None
        }
    }

    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn control_for(&self, thread: ObjectRef<'gc>) -> Option<Arc<ThreadControl>> {
        if *self.current.borrow() == Some(thread) {
            Some(self.control.borrow().clone())
        } else if *self.finalizer_current.borrow() == Some(thread) {
            Some(self.finalizer_control.clone())
        } else {
            None
        }
    }

    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn background_for(
        &self,
        thread: ObjectRef<'gc>,
        value: Option<bool>,
    ) -> Option<bool> {
        let flag = if *self.current.borrow() == Some(thread) {
            &self.background
        } else if *self.finalizer_current.borrow() == Some(thread) {
            &self.finalizer_background
        } else {
            return None;
        };
        if let Some(value) = value {
            flag.set(value);
        }
        Some(flag.get())
    }

    #[cfg(any(feature = "multithreading", test))]
    pub(crate) fn records_write(
        &self,
    ) -> std::cell::RefMut<'_, HashMap<ObjectRef<'gc>, ManagedThreadRecord<'gc>>> {
        let mut records = self.records.borrow_mut();
        records.retain(|_, record| record.retained.load(Ordering::Acquire));
        records
    }
}

// SAFETY: F5.TracesEveryGcRef — both segment Threads and every retained record's Thread key and
// start helper are traced. Completed records are removed before tracing so no untraced `Gc`
// remains in this root. IDs, controls and retention flags contain no GC-managed references.
unsafe impl<'gc> Collect<'gc> for ManagedThreadLocalState<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.current.borrow().trace(cc);
        #[cfg(not(feature = "multithreading"))]
        self.finalizer_current.borrow().trace(cc);
        let mut records = self.records.borrow_mut();
        records.retain(|_, record| record.retained.load(Ordering::Acquire));
        for (thread, record) in records.iter() {
            thread.trace(cc);
            record.start_helper.trace(cc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(loom))]
    #[test]
    fn managed_ids_are_monotonic_and_do_not_wrap() {
        let counter = AtomicI32::new(i32::MAX - 1);
        assert_eq!(allocate_managed_id(&counter), i32::MAX - 1);
        assert!(std::panic::catch_unwind(|| allocate_managed_id(&counter)).is_err());
        assert_eq!(counter.load(Ordering::Relaxed), i32::MAX);
    }

    #[cfg(loom)]
    #[test]
    fn managed_ids_are_unique_under_loom() {
        loom::model(|| {
            let counter = loom::sync::Arc::new(AtomicI32::new(1));
            let other = counter.clone();
            let worker = loom::thread::spawn(move || allocate_managed_id(&other));
            let current = allocate_managed_id(&counter);
            let other = worker.join().unwrap();
            assert_eq!(current.min(other), 1);
            assert_eq!(current.max(other), 2);
        });
    }

    #[test]
    fn records_trace_parent_local_roots_and_prune_completed_workers() {
        use crate::{
            state::SharedGlobalState,
            sync::Arc as VmArc,
            test_utils::{new_test_arena, test_gc_handle},
        };
        use dotnet_assemblies::AssemblyLoader;
        use dotnet_value::{object::HeapStorage, string::CLRString};

        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT test loader stays inside its single-threaded arenas"
        )]
        let shared = VmArc::new(SharedGlobalState::new(VmArc::new(
            AssemblyLoader::new_bare("managed-thread-records".into()).unwrap(),
        )));
        let mut parent = new_test_arena(&shared);
        let mut other_parent = new_test_arena(&shared);
        let unstarted_retained = Arc::new(AtomicBool::new(true));
        let parent_retained = Arc::new(AtomicBool::new(true));
        let other_retained = Arc::new(AtomicBool::new(true));

        parent.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the engine is this arena's live root for the whole mutation.
            let handle = unsafe { test_gc_handle(gc, engine) };
            let unstarted_thread = ObjectRef::new(
                handle,
                HeapStorage::Str(CLRString::from("unstarted thread")),
            );
            let thread = ObjectRef::new(handle, HeapStorage::Str(CLRString::from("parent thread")));
            let helper = ObjectRef::new(handle, HeapStorage::Str(CLRString::from("parent helper")));
            let state = &engine.stack.local.managed_threads;
            state.records_write().insert(
                unstarted_thread,
                ManagedThreadRecord::new(ObjectRef(None), unstarted_retained.clone()),
            );
            let record = ManagedThreadRecord::new(helper, parent_retained.clone());
            state.records_write().insert(thread, record);

            let records = state.records.borrow();
            assert_eq!(records.len(), 2);
            let unstarted = records
                .get(&unstarted_thread)
                .expect("unstarted Thread record");
            assert_eq!(unstarted.start_helper, ObjectRef(None));
            let record = records.get(&thread).expect("parent Thread record");
            assert_ne!(thread, ObjectRef(None));
            assert_ne!(record.start_helper, ObjectRef(None));
            assert!(matches!(
                record.start_helper.0.unwrap().borrow().storage,
                HeapStorage::Str(ref text) if text.as_string() == "parent helper"
            ));
        });

        other_parent.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the engine is this arena's live root for the whole mutation.
            let handle = unsafe { test_gc_handle(gc, engine) };
            let thread = ObjectRef::new(handle, HeapStorage::Str(CLRString::from("other thread")));
            let helper = ObjectRef::new(handle, HeapStorage::Str(CLRString::from("other helper")));
            let state = &engine.stack.local.managed_threads;
            let record = ManagedThreadRecord::new(helper, other_retained.clone());
            state.records_write().insert(thread, record);
            assert_eq!(state.records.borrow().len(), 1);

            // Completing one parent's worker prunes only that parent's record.
            parent_retained.store(false, Ordering::Release);
            assert!(state.records_write().contains_key(&thread));
            other_retained.store(false, Ordering::Release);
            assert!(state.records_write().is_empty());
        });

        parent.mutate_root(|_, engine| {
            let records = engine.stack.local.managed_threads.records_write();
            assert_eq!(
                records.len(),
                1,
                "the parent state prunes only completed workers"
            );
            let (thread, record) = records
                .iter()
                .next()
                .expect("unstarted Thread record remains");
            assert_ne!(*thread, ObjectRef(None));
            assert_eq!(record.start_helper, ObjectRef(None));
            assert!(
                record.retained.load(Ordering::Acquire),
                "unstarted Thread roots remain until arena teardown"
            );
        });
    }
}
