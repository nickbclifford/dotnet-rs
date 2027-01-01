//! Stack management for the .NET virtual machine execution engine.
//!
//! This module provides the core stack infrastructure for executing .NET bytecode,
//! including the evaluation stack, call frame stack, and execution context management.
//!
//! # Architecture
//!
//! The stack system is organized into several key components:
//!
//! - **[`CallStack`]**: Top-level container for a thread's execution state, including:
//!   - Thread-local execution context ([`ThreadContext`])
//!   - Shared global state (assemblies, intrinsics, etc.)
//!   - Arena-local state (GC-managed heap objects)
//!   - Thread ID tracking
//!
//! - **[`VesContext`]**: The Virtual Execution System context, providing access to:
//!   - Evaluation stack operations (push/pop values)
//!   - Call frame management (method invocation/return)
//!   - Exception handling state
//!   - Memory and type operations
//!
//! - **[`EvaluationStack`]**: Stack of values being computed during instruction execution.
//!   Stores [`StackValue`] instances (primitives, object references, managed pointers).
//!
//! - **[`FrameStack`]**: Stack of method call frames ([`StackFrame`]), tracking:
//!   - Current instruction pointer (IP)
//!   - Local variables and arguments
//!   - Method metadata and generic instantiation
//!   - Exception handling regions
//!
//! # Trait-Based Operations
//!
//! The [`ops`] module defines traits that decompose `VesContext` functionality:
//!
//! - [`StackOps`](StackOps): Push/pop/dup operations on the evaluation stack
//! - [`VmCallOps`](VmCallOps): Method invocation and frame management
//! - [`ExceptionOps`](ExceptionOps): Exception throwing and handling
//! - [`ResolutionOps`](ResolutionOps): Type and method resolution
//! - [`VesOps`](VesOps): Combined capabilities for intrinsic dispatch and VM helpers
//!
//! Generic instruction handlers and intrinsics use these traits to name their required
//! operations. VM-local field handlers can also call inherent `VesContext` methods for
//! accessing static storage and decoding cached managed pointers.
//!
//! # Garbage Collection
//!
//! Stack structures implement `gc_arena::Collect`. The arena root is
//! [`ExecutionEngine`](crate::dispatch::ExecutionEngine) (see [`GCArenaRoot`]), which owns the
//! thread's [`CallStack`] and traces it.
//!
//! Instruction handlers reach this state through a [`VesContext`] borrowed from the
//! `CallStack`; see the [`ops`] traits for the operations it exposes.
use crate::{
    MethodState,
    dispatch::ExecutionEngine,
    state::{ArenaLocalState, SharedGlobalState},
    sync::{Arc, Ordering},
};
use dotnet_tracer::Tracer;
use dotnet_types::generics::GenericLookup;
use dotnet_utils::gc::GCHandle;
use dotnet_value::object::{HeapStorage, ObjectRef};
use gc_arena::{Arena, Collect, Mutation, Rootable, collect::Trace, metrics::Metrics};
use std::cell::Cell;

mod call_ops_impl;
pub mod context;
mod context_ops;
mod enum_info_cache_ops;
mod exception_ops_impl;
mod managed_ptr_decode_cache;
mod memory_ops_impl;
pub(crate) mod native_call;
pub(crate) mod native_effects;
pub mod ops;
pub(crate) mod raw_memory_ops_impl;
mod reflection_ops_impl;
mod resolution_ops_impl;
pub(crate) mod runtime_async;
mod stack_ops_impl;
pub(crate) mod synchronized;

pub use context::{BasePointer, PinnedLocals, ThreadContext, VesContext};
#[cfg(feature = "multithreading")]
pub(crate) use context_ops::write_thread_field;
pub use dotnet_vm_data::{EvaluationStack, ExceptionState, FrameStack, StackFrame};
pub use managed_ptr_decode_cache::{HeapManagedPtrDecodeCache, HeapManagedPtrDecodeCacheStats};
pub use ops::{
    ArgumentOps, CallArgumentBufferOps, EvalStackOps, ExceptionContext, ExceptionOps, HeapOps,
    IntrinsicDispatchOps, LoaderOps, LocalOps, PInvokeContext, RawMemoryOps, ReflectionLookupOps,
    ReflectionOps, ResolutionOps, StackOps, StringStackOps, ThreadOps, TypedStackOps, VariableOps,
    VesBaseOps, VesInternals, VesOps, VmCallOps, VmLoaderOps, VmRawMemoryOps, VmReflectionOps,
    VmResolutionOps, VmStackOps,
};

pub(crate) fn receiver_object_generics(receiver: ObjectRef<'_>) -> GenericLookup {
    receiver.as_heap_storage(|storage| match storage {
        HeapStorage::Obj(instance) => instance.generics.clone(),
        HeapStorage::Boxed(instance) => instance.generics.clone(),
        HeapStorage::Vec(_) | HeapStorage::Str(_) | HeapStorage::Opaque(_) => {
            GenericLookup::default()
        }
    })
}

pub struct CallStack<'gc> {
    pub execution: ThreadContext<'gc>,
    pub(crate) parked_finalizer_caller: Option<ThreadContext<'gc>>,
    pub shared: Arc<SharedGlobalState>,
    pub local: ArenaLocalState<'gc>,
    pub(crate) heap_managed_ptr_decode_cache: HeapManagedPtrDecodeCache<'gc>,
    pub thread_id: Cell<dotnet_utils::ArenaId>,
    #[cfg(feature = "multithreading")]
    /// Original registry identity of this arena, set at Executor construction.
    pub(crate) arena_identity: Option<dotnet_utils::gc::ArenaIdentity>,
    #[cfg(feature = "multithreading")]
    pub arena: dotnet_utils::gc::ArenaHandle,
}

// SAFETY: F5.TracesEveryGcRef — `trace` visits every field that can hold a `Gc` handle of
// this arena: `execution` and `parked_finalizer_caller` (frames and evaluation stack), `heap_managed_ptr_decode_cache`
// (its cached handles stay live until collection invalidation or completed-execution cleanup),
// `local`, `shared.statics`, shared GC handles, and the shared reflection and string tables. The remaining fields hold no `Gc`
// handles: `thread_id`, `arena_identity` and `arena` are plain identifiers and registry
// handles, and the other `SharedGlobalState` fields hold `'static` metadata, caches and
// runtime services.
unsafe impl<'gc> Collect<'gc> for CallStack<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        // NOTE: tracing_id is managed by execute_gc_command,
        // NOT here. Setting/clearing it here would interfere with gc-arena's
        // deferred work list processing (StackValue traces happen AFTER this returns).
        self.execution.trace(cc);
        self.parked_finalizer_caller.trace(cc);
        self.heap_managed_ptr_decode_cache.trace(cc);
        self.local.trace(cc);
        self.shared.statics.trace(cc);
        let owner = self.thread_id.get();
        // SAFETY: F1.StwParked — `cc` traces this arena, whose ID is `owner`, during a collection.
        unsafe { self.shared.gc_handles.trace(owner, cc) };
        for entry in self.shared.interned_strings.iter() {
            // SAFETY: F1.StwParked; F6.NoEscapeAcrossArena — this table roots each winner.
            // New literals use the long-lived service arena when active; an explicit Intern
            // winner can instead be the original input in a retained live-object arena.
            // Both owner arenas remain registered through collection.
            let object = dotnet_value::object::ObjectRef(Some(unsafe {
                gc_arena::Gc::from_ptr(entry.value().as_ptr().cast())
            }));
            object.trace(cc);
        }
        #[cfg(feature = "multithreading")]
        // SAFETY: F1.StwParked — `cc` traces this arena, whose ID is `owner`, during a collection.
        unsafe {
            self.shared.finalizers.trace(owner, cc)
        };
        #[cfg(feature = "multithreading")]
        self.shared.reflection_registry.trace(cc);
    }
}

pub struct GCArenaRoot;
impl<'gc> Rootable<'gc> for GCArenaRoot {
    type Root = ExecutionEngine<'gc>;
}

pub struct GCArena {
    arena: Arena<GCArenaRoot>,
}

impl GCArena {
    pub fn new<F>(f: F) -> Self
    where
        F: for<'gc> FnOnce(&'gc Mutation<'gc>) -> <GCArenaRoot as Rootable<'gc>>::Root,
    {
        Self {
            arena: Arena::<GCArenaRoot>::new(f),
        }
    }

    pub fn mutate<R>(
        &self,
        f: impl for<'gc> FnOnce(&'gc Mutation<'gc>, &<GCArenaRoot as Rootable<'gc>>::Root) -> R,
    ) -> R {
        self.arena.mutate(f)
    }

    pub fn mutate_root<R>(
        &mut self,
        f: impl for<'gc> FnOnce(&'gc Mutation<'gc>, &mut <GCArenaRoot as Rootable<'gc>>::Root) -> R,
    ) -> R {
        self.arena.mutate_root(f)
    }

    pub fn finish_marking(&mut self) -> Option<gc_arena::arena::MarkedArena<'_, GCArenaRoot>> {
        self.arena.finish_marking()
    }

    pub fn finish_cycle(&mut self) {
        self.arena.finish_cycle();
        self.cycle_completed();
    }

    /// Advances a single-threaded arena's collection without ever sweeping an unfinalized cycle.
    ///
    /// The finalization queue holds finalizable objects weakly, so `finalize_check` must see every
    /// cycle at the fully marked point. Otherwise the sweep frees dead objects the queue still
    /// points to. gc-arena's `collect_debt` passes through that point on its own, so every cycle
    /// here stops when fully marked, runs `finalize_arena`, and only then starts sweeping.
    /// `cycle_debt` finishes a sweep without starting the next cycle's marking.
    #[cfg(not(feature = "multithreading"))]
    pub fn collect_single_threaded(&mut self, work: crate::gc::CollectionWork) {
        use gc_arena::arena::CollectionPhase;

        match work {
            crate::gc::CollectionWork::Debt => {
                if self.arena.collection_phase() == CollectionPhase::Sweeping {
                    self.arena.cycle_debt();
                    if self.arena.collection_phase() == CollectionPhase::Sleeping {
                        self.cycle_completed();
                    }
                } else {
                    if self.arena.collection_phase() == CollectionPhase::Sleeping {
                        self.arena
                            .mutate_root(|_, c| c.stack.shared.gc_handles.reset_dependents());
                    }
                    if self.arena.mark_debt().is_some() {
                        self.finish_single_dependents();
                        self.start_sweeping();
                    }
                }
            }
            crate::gc::CollectionWork::Full => {
                if self.arena.collection_phase() == CollectionPhase::Sweeping {
                    // Finish the cycle in progress; it was finalized before it began sweeping.
                    // The requested full collection still needs a fresh cycle.
                    self.finish_cycle();
                }
                if self.arena.collection_phase() == CollectionPhase::Sleeping {
                    self.arena
                        .mutate_root(|_, c| c.stack.shared.gc_handles.reset_dependents());
                }
                if self.arena.finish_marking().is_some() {
                    self.finish_single_dependents();
                    self.start_sweeping();
                }
                self.finish_cycle();
            }
        }
    }

    #[cfg(not(feature = "multithreading"))]
    fn finish_single_dependents(&mut self) {
        while let Some(marked) = self.arena.finish_marking() {
            let mut changed = false;
            marked.finalize(|fc, c| {
                // SAFETY: F1.StwParked — the single arena is fully marked and its mutator is stopped.
                changed = unsafe {
                    c.stack
                        .shared
                        .gc_handles
                        .activate_dependents(c.stack.thread_id.get(), fc)
                };
            });
            if !changed {
                break;
            }
            self.arena.mutate_root(|_, _| {});
        }
        if let Some(marked) = self.arena.finish_marking() {
            crate::gc::finalize_arena(marked);
        }
    }

    /// Marks what finalization resurrected, then moves the arena from fully marked to sweeping.
    #[cfg(not(feature = "multithreading"))]
    fn start_sweeping(&mut self) {
        // Resurrection can make the arena gray again. The arena is not sweeping yet, so
        // `finish_marking` marks the rest and returns the fully marked arena.
        if let Some(marked) = self.arena.finish_marking() {
            crate::gc::finish_finalization_arena(marked);
        }
        if let Some(marked) = self.arena.finish_marking() {
            marked.start_sweeping();
        }
    }

    fn cycle_completed(&mut self) {
        // A completed cycle is the single collection-epoch boundary for every
        // per-CallStack decode cache. Entries remain traced during the cycle,
        // then must be discarded before an old serialized handle address can be
        // reused in the next mutator epoch.
        self.arena.mutate_root(|_, engine| {
            engine
                .stack
                .heap_managed_ptr_decode_cache
                .invalidate_after_collection();
        });
    }

    pub fn metrics(&self) -> &Metrics {
        self.arena.metrics()
    }
}

impl<'gc> CallStack<'gc> {
    pub fn new(shared: Arc<SharedGlobalState>, local: ArenaLocalState<'gc>) -> Self {
        Self {
            execution: ThreadContext::default(),
            parked_finalizer_caller: None,
            shared,
            local,
            heap_managed_ptr_decode_cache: HeapManagedPtrDecodeCache::default(),
            thread_id: Cell::new(dotnet_utils::ArenaId::INVALID),
            #[cfg(feature = "multithreading")]
            arena_identity: None,
            #[cfg(feature = "multithreading")]
            arena: dotnet_utils::gc::ArenaHandle::new(dotnet_utils::ArenaId::INVALID),
        }
    }

    #[cfg(feature = "multithreading")]
    /// Returns the arena inner handle with the GC lifetime.
    ///
    /// # Safety
    ///
    /// The caller must ensure that the arena handle lives as long as the GC arena.
    /// In our case, `CallStack` is stored in the arena root, so it's safe.
    pub unsafe fn arena_inner_gc(&self) -> &'gc dotnet_utils::gc::ArenaHandleInner {
        // SAFETY: F1.GcHandleRooted — The rooted CallStack retains its arena handle for
        // the GC lifetime; this shared reborrow narrows the interior mutable representation
        // to its immutable arena view.
        unsafe { &*(self.arena.as_inner() as *const _) }
    }

    pub fn ves_context(&mut self, gc: GCHandle<'gc>) -> VesContext<'_, 'gc> {
        VesContext {
            gc,
            static_storage_borrows: Default::default(),
            evaluation_stack: &mut self.execution.evaluation_stack,
            frame_stack: &mut self.execution.frame_stack,
            parked_finalizer_caller: &self.parked_finalizer_caller,
            shared: &self.shared,
            local: &mut self.local,
            exception_mode: &mut self.execution.exception_mode,
            current_intrinsic: &mut self.execution.current_intrinsic,
            thread_id: &self.thread_id,
            handler_unwinds: &mut self.execution.handler_unwinds,
            call_state: &mut self.execution.call_state,
            heap_managed_ptr_decode_cache: &mut self.heap_managed_ptr_decode_cache,
        }
    }

    pub fn current_frame(&self) -> &StackFrame<'gc> {
        self.execution.frame_stack.current_frame()
    }

    pub fn current_frame_mut(&mut self) -> &mut StackFrame<'gc> {
        self.execution.frame_stack.current_frame_mut()
    }

    pub fn state(&self) -> &MethodState {
        self.execution.frame_stack.state()
    }

    pub fn state_mut(&mut self) -> &mut MethodState {
        self.execution.frame_stack.state_mut()
    }

    pub fn branch(&mut self, target: usize) {
        crate::vm_trace_branch!(self, "BR", target, true);
        self.execution.frame_stack.branch(target);
    }

    pub fn conditional_branch(&mut self, condition: bool, target: usize) -> bool {
        crate::vm_trace_branch!(self, "BR_COND", target, condition);
        self.execution
            .frame_stack
            .conditional_branch(condition, target)
    }

    pub fn increment_ip(&mut self) {
        self.execution.frame_stack.increment_ip();
    }

    pub fn tracer_enabled(&self) -> bool {
        self.shared.tracer_enabled.load(Ordering::Relaxed)
    }

    pub fn indent(&self) -> usize {
        self.execution.frame_stack.len().saturating_sub(1)
    }

    pub fn tracer(&self) -> &Tracer {
        &self.shared.tracer
    }
}

impl<'gc: 'gc> CallStack<'gc> {
    // Tracer-integrated dump methods for comprehensive state capture
}
