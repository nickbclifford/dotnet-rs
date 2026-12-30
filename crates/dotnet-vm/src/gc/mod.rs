//! Garbage collection subsystem for the dotnet-rs VM.
//!
//! This module contains all GC-related functionality:
//! - Arena-based memory management
//! - Cross-thread GC coordination (when multithreading feature is enabled)
//! - Runtime execution tracing for GC events
use crate::stack::GCArenaRoot;
use gc_arena::arena::MarkedArena;

#[cfg(feature = "multithreading")]
pub(crate) mod arena;
pub mod coordinator;

#[cfg(feature = "multithreading")]
pub use coordinator::{
    ALLOCATION_THRESHOLD, ArenaHandle, CollectionSession, GCCommand, GCCoordinator, GcCycleGuard,
    MarkObjectPointers, MarkPhaseCommand, OpaqueObjectPtr, SweepPhaseCommand, clear_tracing_state,
    get_currently_tracing, set_currently_tracing,
};

#[cfg(not(feature = "multithreading"))]
pub use coordinator::{GCCommand, GCCoordinator};

/// How much single-threaded collection work to do.
#[cfg(not(feature = "multithreading"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectionWork {
    /// Pay the arena's allocation debt incrementally.
    Debt,
    /// Run a complete collection cycle, as `GC.Collect` requests.
    Full,
}

/// Clear this arena's short weak handles whose targets are unreachable. It only reads colors, so
/// every arena can run it concurrently; it must complete everywhere before any arena finalizes.
#[cfg(feature = "multithreading")]
pub fn clear_weak_arena(marked: MarkedArena<'_, GCArenaRoot>) {
    marked.finalize(|fc, c| {
        let owner = c.stack.thread_id.get();
        // SAFETY: F1.StwParked — ClearWeak runs on every key owner before sweeping.
        unsafe { c.stack.shared.gc_handles.clear_dead_dependents(owner, fc) };
        // SAFETY: F1.StwParked — ClearWeak runs on each parked owner before any arena sweeps.
        unsafe {
            c.stack.shared.gc_handles.clear_dead(
                owner,
                fc,
                dotnet_utils::gc::GCHandleType::Weak,
                &Default::default(),
            )
        };
    });
}

/// Perform post-marking finalization check for a GC arena.
/// This handles object finalization by checking which objects are no longer reachable.
pub fn finalize_arena(marked: MarkedArena<'_, GCArenaRoot>) {
    marked.finalize(|fc, c| {
        let owner = c.stack.thread_id.get();
        #[cfg(feature = "multithreading")]
        for (ptr, registered) in c.stack.shared.finalizers.take_registrations(owner) {
            // SAFETY: F1.FinalizerPublication — weak registrations are drained by their owner before sweep.
            let object = dotnet_value::object::ObjectRef(Some(unsafe {
                gc_arena::Gc::from_ptr(ptr.as_ptr().cast())
            }));
            if let Some(inner) = dotnet_value::ThreadSafeLock::borrow_mut(object.0.unwrap(), fc)
                .storage
                .as_obj_mut()
            {
                inner.finalizer_suppressed = !registered;
            }
            if registered {
                let mut queue = c.stack.local.heap.finalization_queue.borrow_mut();
                if !queue.contains(&object) {
                    queue.push(object);
                }
            }
        }
        c.stack
            .local
            .heap
            .finalize_check(owner, fc, c.stack.shared.as_ref(), c.stack.indent());
        #[cfg(feature = "multithreading")]
        if c.stack
            .shared
            .finalizer_started
            .load(dotnet_utils::sync::Ordering::Acquire)
        {
            for object in c
                .stack
                .local
                .heap
                .pending_finalization
                .borrow_mut()
                .drain(..)
            {
                c.stack.shared.finalizers.enqueue(object);
            }
        }
        let heap = &c.stack.local.heap;
        c.stack.shared.publish_finalizers(
            heap,
            heap.has_pending_finalizers() || c.stack.parked_finalizer_caller.is_some(),
        );
    });
}

/// Clear long weak handles and prune object registries after promotion has been marked.
pub fn finish_finalization_arena(marked: MarkedArena<'_, GCArenaRoot>) {
    marked.finalize(|fc, c| {
        let owner = c.stack.thread_id.get();
        c.stack
            .local
            .heap
            .finish_finalization(owner, fc, c.stack.shared.as_ref());
    });
}
