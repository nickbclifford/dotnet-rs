//! # dotnet-vm-data
//!
//! Runtime data types shared across the VES implementation.
//!
//! This crate provides execution-step, call-frame, and cross-safe-point continuation data
//! (`StepResult`, `MethodInfo`, `MethodState`, `VmContinuation`) plus stack and exception state
//! models. It intentionally contains no VM operation traits.
//! Operation traits live in `dotnet-vm-ops` to allow data-only consumers to avoid
//! pulling in the full operation trait surface.
//!
//! Canonical imports:
//! `dotnet_vm_data::{CollectableMethodDescription, MethodInfo, MethodState, StepResult,
//! VmContinuation}`.
use dotnet_types::{
    error::{ExecutionError, VmError},
    members::MethodDescription,
};
use dotnetdll::prelude::*;
use gc_arena::{Collect, static_collect};
use std::sync::Arc;

pub mod exceptions;
pub mod frame_alloc;
pub mod frame_homes;
pub mod stack;

#[cfg(test)]
#[path = "stack_identity_tests.rs"]
mod stack_identity_tests;

pub use exceptions::{
    ExceptionState, FilterState, HandlerAddress, ManagedException, ProtectedSection,
    SavedHandlerUnwind, SearchState, UnwindState, UnwindStep, UnwindTarget,
};
pub use stack::{
    AsyncEntry, AwaitingCaller, BasePointer, EvaluationStack, FrameAddress, FrameId,
    FrameInstallation, FrameReturnDestination, FrameStack, NativeId, NativeReturnDestination,
    PinnedLocals, SegmentId, StackFrame, SuspendedFilter, SynchronizedEntryState, ThreadContexts,
};

/// Per-frame execution state for a single active method invocation.
///
/// This corresponds to the ECMA-335 I.12.3.2 method-state model. `ip` is the
/// current instruction pointer (index into `info_handle.instructions`).
/// `allocations` owns the frame-local blocks used by `localloc`.
pub struct MethodState {
    /// Current instruction pointer into `info_handle.instructions`.
    pub ip: usize,
    /// Parsed method metadata and instruction stream for this frame.
    pub info_handle: MethodInfo<'static>,
    /// Frame-local blocks used by `localloc`.
    pub allocations: frame_alloc::FrameAllocations,
}

impl MethodState {
    pub fn new(info_handle: MethodInfo<'static>) -> Self {
        Self {
            ip: 0,
            info_handle,
            allocations: frame_alloc::FrameAllocations::default(),
        }
    }
}

#[cfg(test)]
static_assertions::assert_not_impl_any!(MethodState: Clone);

static_collect!(MethodState);

/// The declared return type of a runtime-async method (`MethodImplAttributes.Async`, 0x2000).
///
/// The method's IL returns nothing (`Task`, `ValueTask`) or the bare `T` (`TaskOf`,
/// `ValueTaskOf`); the runtime produces the task-shaped value the signature declares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsyncReturn {
    Task,
    TaskOf,
    ValueTask,
    ValueTaskOf,
}

/// Where a method continues after an await that suspended it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinueOn {
    /// On the `SynchronizationContext` or `TaskScheduler` it had, if that is not the default.
    CapturedContext,
    /// Anywhere without one, as `ConfigureAwait(false)` asks for.
    AnyContext,
}

/// A call whose task goes to an `AsyncHelpers.Await` call, directly or through
/// `ConfigureAwait(bool)`. Nothing else sees the task, except that a `ValueTask` to configure is
/// first stored in a local. A direct call leaves that local as it is, as CoreCLR does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AwaitSite {
    /// Index of the call that produces the task.
    pub call: usize,
    /// Index of the `Await` call.
    pub awaited: usize,
    /// The task type that is awaited.
    pub expects: AsyncReturn,
    pub continue_on: ContinueOn,
}

/// What the VM knows about the body of a runtime-async method.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsyncBody {
    pub returns: AsyncReturn,
    /// Ordered by `call`, and also by `awaited`: sites do not overlap.
    pub await_sites: Box<[AwaitSite]>,
    /// Whether a runtime-async caller that awaits the method at once can run the body as an
    /// ordinary callee. Not if the IL contains `jmp`, which replaces the frame that records what
    /// the caller is owed.
    pub runs_directly: bool,
}

impl AsyncBody {
    /// The await site whose call is the instruction at `ip`.
    pub fn await_site_at(&self, ip: usize) -> Option<&AwaitSite> {
        self.await_sites
            .binary_search_by_key(&ip, |site| site.call)
            .ok()
            .map(|index| &self.await_sites[index])
    }

    /// The await site whose `Await` call is the instruction at `ip`.
    pub fn await_site_awaited_at(&self, ip: usize) -> Option<&AwaitSite> {
        self.await_sites
            .binary_search_by_key(&ip, |site| site.awaited)
            .ok()
            .map(|index| &self.await_sites[index])
    }
}

/// Fully parsed, cache-ready view of a resolved managed method.
///
/// `MethodInfo` bundles the decoded method signature, locals, exception metadata,
/// and instruction stream used by the dispatch loop. The `'a` lifetime is tied to
/// metadata-backed method structures allocated by `dotnetdll` and borrowed by the
/// runtime caches.
#[derive(Clone, Debug)]
pub struct MethodInfo<'a> {
    /// Decoded method signature (parameter list, generic context, and return type).
    pub signature: &'a ManagedMethod<MethodType>,
    /// Declared local variable slots from method metadata.
    pub locals: &'a [LocalVariable],
    /// Maximum evaluation stack depth declared for this method body.
    pub max_stack: usize,
    /// Parsed protected sections (`try`/handler regions) used during SEH dispatch.
    pub exceptions: Vec<Arc<ProtectedSection>>,
    /// Decoded IL instruction stream for interpreter dispatch.
    pub instructions: &'a [Instruction],
    /// Method identity key used for cache lookup and intrinsic interception.
    pub source: MethodDescription,
    /// Whether the method is a static type initializer (`.cctor`).
    pub is_cctor: bool,
    /// Whether the method is `MethodImplOptions.Synchronized` (ECMA-335 §II.23.1.11). Its
    /// instruction stream starts with a reserved `break` slot at index 0 where the VM acquires
    /// the method's monitor; the body's own instructions start at index 1.
    pub synchronized: bool,
    /// `Some` when the method is a runtime-async method: a CIL method definition that carries
    /// `MethodImplAttributes.Async` and declares one of the four task return types.
    pub async_body: Option<Arc<AsyncBody>>,
    /// Home block layout for the locals and arguments this method addresses with `ldloca`
    /// and `ldarga`, if any.
    pub homes: Option<Arc<frame_homes::FrameHomeLayout>>,
    /// The method's identity in the VM profiler's capture; zero-sized unless the `profiler`
    /// feature of `dotnet-profiler` is enabled.
    pub profile_id: dotnet_profiler::MethodId,
}

impl MethodInfo<'_> {
    /// Whether the method's IL leaves a value on the stack at `ret`. A runtime-async method's
    /// IL returns the task's result, or nothing, where its signature names the task type.
    pub fn body_returns_value(&self) -> bool {
        match self.async_body.as_ref().map(|body| body.returns) {
            Some(AsyncReturn::Task | AsyncReturn::ValueTask) => false,
            Some(AsyncReturn::TaskOf | AsyncReturn::ValueTaskOf) => true,
            None => self.signature.return_type.1.is_some(),
        }
    }
}

// SAFETY: F5.TracesEveryGcRef — MethodInfo<'static> contains only 'static metadata borrows, ordinary
// values, and Arc-owned metadata; it contains no GC handles that need tracing.
unsafe impl<'gc> Collect<'gc> for MethodInfo<'static> {
    const NEEDS_TRACE: bool = false;
}

/// GC-collectable wrapper around [`MethodDescription`] for storage in runtime state.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Collect)]
#[collect(require_static)]
pub struct CollectableMethodDescription(
    /// Method identity preserved across intrinsic/dispatch bookkeeping.
    pub MethodDescription,
);

#[must_use]
#[derive(Clone, Debug, PartialEq)]
pub enum StepResult {
    /// Instruction completed successfully. The dispatch loop advances IP by one.
    Continue,
    /// Branch to the given instruction index. The dispatch loop sets IP to this value.
    Jump(usize),
    /// A callee frame was pushed. The dispatch loop does not advance the current frame IP.
    FramePushed,
    /// A native activation is parked while its managed child runs.
    NativeSuspended(NativeId),
    /// A resolved managed invocation was queued for the bounded execution driver.
    InvocationQueued,
    /// The current frame returned. The dispatch loop pops the frame.
    Return,
    /// The current frame did not handle this exception. The dispatch loop propagates it.
    MethodThrew(ManagedException),
    /// An exception was thrown. The dispatch loop calls exception handling (`handle_exception`).
    Exception,
    /// Cooperative GC/thread yield point.
    Yield,
    /// Host-side VM error surfaced to the dispatch loop.
    ///
    /// This is for Rust-side runtime, metadata, or environment failures. It is
    /// distinct from managed .NET exceptions represented by `MethodThrew` or
    /// `Exception`.
    Error(VmError),
}

impl StepResult {
    pub fn internal_error(msg: impl Into<Box<str>>) -> Self {
        Self::Error(VmError::Execution(ExecutionError::InternalError(
            msg.into(),
        )))
    }

    pub fn not_implemented(msg: impl Into<Box<str>>) -> Self {
        Self::Error(VmError::Execution(ExecutionError::NotImplemented(
            msg.into(),
        )))
    }

    pub fn type_error(expected: &'static str, actual: impl Into<Box<str>>) -> Self {
        Self::Error(VmError::Execution(ExecutionError::TypeMismatch {
            expected,
            actual: actual.into(),
        }))
    }
}
