use super::native_call::NativeCallState;
use crate::{
    MethodInfo, ResolutionContext, StepResult,
    resolution::{TypeResolutionExt, ValueResolution},
    stack::ops::*,
    state::{ArenaLocalState, SharedGlobalState, StaticStorageManager},
    sync::Arc,
};
use dotnet_tracer::Tracer;
use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, TypeResolutionError, VmError},
    generics::GenericLookup,
    members::MethodDescription,
};
use dotnet_utils::{gc::GCHandle, sync::Ordering};
use dotnet_value::{
    ManagedPtr, StackValue,
    object::{HeapStorage, ObjectRef},
    pointer::{ManagedPtrInfo, ManagedPtrResolver, StaticMetadata},
    storage::FieldStorage,
};
use dotnet_vm_data::{AsyncEntry, AsyncReceiver, frame_homes::FrameHomeLayout};
use dotnetdll::prelude::*;
use gc_arena::{Collect, Mutation};
use std::ptr::NonNull;

pub use dotnet_vm_data::{BasePointer, EvaluationStack, ExceptionState, FrameStack, PinnedLocals};

#[derive(Clone, Copy)]
pub(crate) enum NativeOutput {
    Void,
    String,
    Int32,
    Int64,
    NativeInt,
    NativeFloat,
    Object,
    ValueType,
    ByRef,
    StaticLoad,
    StaticAddress,
    Unsupported,
}

pub(crate) struct NativeFutureOwner {
    pub control: std::rc::Rc<dotnet_vm_ops::effects::NativeControl>,
    pub future: Option<dotnet_vm_ops::effects::NativeFuture>,
}

impl Drop for NativeFutureOwner {
    fn drop(&mut self) {
        self.control.disable();
        drop(self.future.take());
    }
}

#[allow(clippy::large_enum_variant)]
#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub(crate) enum InitializerResumeTarget<'gc> {
    Invocation(PendingInvocation<'gc>),
    NativeParent(dotnet_vm_data::NativeReturnDestination),
}

#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub(crate) struct NativeActivation<'gc> {
    // Registrations retire before the future, and the future before its root set.
    #[collect(require_static)]
    pub wait: Option<super::native_effects::PendingWait>,
    #[collect(require_static)]
    pub owner: NativeFutureOwner,
    #[collect(require_static)]
    pub pending: Option<super::native_effects::PendingCall>,
    pub ambient_exception: Option<ExceptionState<'gc>>,
    pub roots: gc_arena::DynamicRootSet<'gc>,
    pub operands: Vec<StackValue<'gc>>,
    pub outputs: Vec<StackValue<'gc>>,
    /// The single continuation owned by a type initializer, if any.
    pub resume_target: Option<InitializerResumeTarget<'gc>>,
    pub id: dotnet_vm_data::NativeId,
    /// Driver turn of the most recent actual future poll.
    #[collect(require_static)]
    pub last_polled_turn: Option<u64>,
    pub method: crate::CollectableMethodDescription,
    #[collect(require_static)]
    pub generics: dotnet_types::generics::GenericLookup,
    pub parent_destination: Option<dotnet_vm_data::NativeReturnDestination>,
    pub caller_frame: dotnet_vm_data::FrameAddress,
    pub caller_depth: usize,
    pub caller_ip: usize,
    pub stack_height: crate::StackSlotIndex,
    #[collect(require_static)]
    pub output: NativeOutput,
    #[collect(require_static)]
    pub constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
    pub synchronized_entry: bool,
    /// Kind and method name for the profiler; zero-sized unless it records.
    #[collect(require_static)]
    pub profile: dotnet_profiler::ActivationProfile,
}

#[derive(Collect)]
#[collect(require_static)]
pub(crate) struct SelectedSyncBackend {
    pub intrinsic: crate::intrinsics::MethodIntrinsicId,
    pub method: crate::CollectableMethodDescription,
    #[collect(require_static)]
    pub generics: GenericLookup,
    #[collect(require_static)]
    pub destination: Option<dotnet_vm_data::FrameReturnDestination>,
    #[collect(require_static)]
    pub constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
    pub argument_count: usize,
    pub has_return: bool,
    pub caller: dotnet_vm_data::FrameAddress,
    pub caller_depth: usize,
    pub instruction: usize,
    pub stack_base: crate::StackSlotIndex,
}

#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub(crate) struct PendingSyncInvocation<'gc> {
    pub backend: SelectedSyncBackend,
    pub arguments: Vec<StackValue<'gc>>,
}

#[derive(Clone, Copy, Collect, PartialEq, Eq)]
#[collect(require_static)]
pub(crate) enum InvocationResultShape {
    Void,
    Value,
}

impl InvocationResultShape {
    pub(crate) fn from_has_result(has_result: bool) -> Self {
        if has_result { Self::Value } else { Self::Void }
    }

    pub(crate) fn has_result(self) -> bool {
        self == Self::Value
    }
}

#[derive(Clone, Copy, Collect, PartialEq, Eq)]
#[collect(require_static)]
pub(crate) enum InvocationInitialization {
    Unchecked,
    // Initializer completion can permit entry without publishing initialized state.
    Permitted,
}

#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub(crate) struct PendingInvocation<'gc> {
    pub method: crate::CollectableMethodDescription,
    #[collect(require_static)]
    pub generics: dotnet_types::generics::GenericLookup,
    pub arguments: Vec<StackValue<'gc>>,
    #[collect(require_static)]
    pub destination: dotnet_vm_data::FrameReturnDestination,
    /// Result shape of the original call site, when supplied by its dispatcher.
    pub return_contract: Option<InvocationResultShape>,
    pub initialization: InvocationInitialization,
    pub caller: dotnet_vm_data::FrameAddress,
    pub caller_depth: usize,
    pub instruction: usize,
    /// Evaluation-stack top after the transformed arguments were moved into this packet.
    pub stack_height: crate::StackSlotIndex,
}

/// The obligation to complete at this destination, transferred to one callee.
pub(crate) struct CallInvocation {
    pub destination: dotnet_vm_data::FrameReturnDestination,
}

impl CallInvocation {
    pub(crate) fn call(destination: dotnet_vm_data::FrameReturnDestination) -> Self {
        Self { destination }
    }
}

#[derive(Collect, Default)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub struct CallState<'gc> {
    pub arguments: Vec<StackValue<'gc>>,
    pub(crate) native: Vec<NativeActivation<'gc>>,
    /// Native calls detached by each running filter; parallel to
    /// `FrameStack::suspended_filters`, and only changed together with it by
    /// `suspend_for_filter` and `resume_from_filter`.
    pub(crate) suspended_native: Vec<Vec<NativeActivation<'gc>>>,
    pub(crate) pending_invocation: Option<PendingInvocation<'gc>>,
    /// The selected synchronous invocation and its sole traced operand ownership across a yield.
    pub(crate) pending_sync_invocation: Option<PendingSyncInvocation<'gc>>,
    pub(crate) native_call: NativeCallState<'gc>,
    /// `errno` as this thread's last native call left it. The VM's own work between two native
    /// calls can change the real one.
    #[collect(require_static)]
    pub(crate) native_errno: i32,
    pub(crate) last_native_id: u64,
    /// Active bounded engine quantum, shared by dispatch, return and native resumption work.
    #[collect(require_static)]
    pub(crate) driver_budget: Option<usize>,
    /// Work consumed by the most recently started engine quantum.
    #[collect(require_static)]
    pub(crate) driver_work_used: usize,
    /// Monotonic identity of the current engine turn, used to scope native access grants.
    #[collect(require_static)]
    pub(crate) driver_turn: u64,
    /// Native poll/dispatch is already owned by the active driver; nested entries only enqueue.
    #[collect(require_static)]
    pub(crate) native_driver_active: bool,
    /// The caller frame ended as a return destination; the driver will pop it iteratively.
    #[collect(require_static)]
    pub(crate) return_pending: bool,
}

impl<'gc> CallState<'gc> {
    /// Hands the prepared native call to the executor, which makes it outside the mutation.
    pub(crate) fn start_native_call(
        &mut self,
    ) -> Option<(dotnet_pinvoke::NativeCall, dotnet_profiler::Detail)> {
        let (mut call, detail) = self.native_call.start()?;
        call.errno = self.native_errno;
        Some((call, detail))
    }

    pub(crate) fn native_call_returned(&mut self, call: dotnet_pinvoke::NativeCall) {
        self.native_errno = call.errno;
        self.native_call.returned(call);
    }

    pub(crate) fn debit_driver_transition(&mut self) -> bool {
        let Some(budget) = &mut self.driver_budget else {
            return true;
        };
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        self.driver_work_used += 1;
        true
    }

    /// Further transitions a burst may run: the remaining quantum budget, capped at `limit`.
    #[inline]
    pub(crate) fn burst_allowance(&self, limit: usize) -> usize {
        self.driver_budget.map_or(limit, |budget| budget.min(limit))
    }

    /// Debit transitions already executed by a burst; the allowance bounded them by the budget.
    #[inline]
    pub(crate) fn debit_driver_transitions(&mut self, count: usize) {
        if let Some(budget) = &mut self.driver_budget {
            *budget = budget.saturating_sub(count);
            self.driver_work_used += count;
        }
    }

    pub(crate) fn begin_driver_turn(&mut self) -> bool {
        let Some(turn) = self.driver_turn.checked_add(1) else {
            return false;
        };
        self.driver_turn = turn;
        true
    }

    pub(crate) fn begin_driver_quantum(&mut self, budget: usize) -> bool {
        if !self.begin_driver_turn() {
            return false;
        }
        self.driver_budget = Some(budget);
        self.driver_work_used = 0;
        true
    }

    pub(crate) fn release_driver_quantum(&mut self) {
        self.driver_budget = None;
    }

    pub(crate) fn prepare_native_waits_for_gc(
        &mut self,
    ) -> Result<(), dotnet_types::error::VmError> {
        for work in self.native.iter_mut().chain(
            self.suspended_native
                .iter_mut()
                .flat_map(|segment| segment.iter_mut()),
        ) {
            use super::native_effects::PendingWait;
            if matches!(work.wait, Some(PendingWait::Initializer(..))) {
                let Some(super::native_effects::PendingWait::Initializer(
                    generation,
                    registration,
                    subscription,
                )) = work.wait.take()
                else {
                    unreachable!("initializer wait changed")
                };
                drop(subscription);
                drop(registration);
                work.owner.control.reply_initializer(generation)?;
            } else if let Some(wait) = work.wait.as_mut() {
                // Keep the guest wait and its roots; a resumed probe subscribes again if needed.
                wait.detach_wake_subscriptions();
            }
        }
        Ok(())
    }

    pub(crate) fn cleanup_native(
        &mut self,
        frames: &mut FrameStack<'gc>,
        stack: &mut EvaluationStack<'gc>,
        shared: &SharedGlobalState,
        owner: dotnet_utils::ArenaId,
    ) {
        self.pending_invocation = None;
        self.pending_sync_invocation = None;
        self.native_call = NativeCallState::Idle;
        self.driver_budget = None;
        self.native_driver_active = false;
        self.return_pending = false;
        let suspended = std::mem::take(&mut self.suspended_native);
        let had_suspended = !suspended.is_empty();
        let mut retired = Vec::new();
        while let Some(work) = self.native.pop() {
            // Depth is an index into the active segment, not proof of ownership. In
            // particular a stale activation must not truncate a replacement caller.
            let owns_window = work
                .caller_depth
                .checked_sub(1)
                .and_then(|index| frames.frames.get(index))
                .is_some_and(|frame| {
                    frame.segment == work.caller_frame.segment
                        && frame.identity == work.caller_frame.frame
                });
            if work.synchronized_entry
                && let Some(frame) = frames.frame_by_address_mut(work.caller_frame)
                && matches!(
                    frame.sync_entry,
                    dotnet_vm_data::SynchronizedEntryState::Pending(_)
                )
            {
                frame.sync_entry = dotnet_vm_data::SynchronizedEntryState::NotEntered;
            }
            if owns_window {
                while frames.len() > work.caller_depth {
                    let mut frame = frames.pop().expect("native child frame");
                    super::synchronized::release_frame_monitor(shared, owner, &mut frame);
                    stack.truncate(frame.base.arguments);
                    drop(frame);
                }
                stack.truncate(work.stack_height);
                let frame = frames.current_frame_mut();
                frame.stack_height = work
                    .stack_height
                    .checked_sub(frame.base.stack.as_usize())
                    .expect("native stack base");
            }
            retired.push(work);
        }
        if had_suspended {
            for frame in frames.suspended_frames_mut().rev() {
                super::synchronized::release_frame_monitor(shared, owner, frame);
            }
            frames.clear_suspended();
        }
        retired.extend(suspended.into_iter().flatten());
        // A filter can suspend a child while an older activation remains active below it.
        retired.sort_unstable_by_key(|work| std::cmp::Reverse(work.id.0));
        for work in retired {
            work.cleanup();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DriverAction {
    SynchronizedEntry,
    SelectedSync,
    PendingInvocation,
    /// Leave the mutation to run the prepared native call.
    StartNativeCall,
    FinishNativeCall,
    Return,
    Native,
    Instruction,
    Exception,
}

pub struct VesContext<'a, 'gc> {
    pub(crate) gc: GCHandle<'gc>,
    // INVARIANT: F6.ThreadStaticRoot — a resolved block stays allocated for this mutation's
    // accesses even if its owner closes concurrently; STW waits for the mutation to finish.
    pub(crate) static_storage_borrows: std::cell::RefCell<Vec<Arc<crate::statics::StaticStorage>>>,
    pub(crate) evaluation_stack: &'a mut EvaluationStack<'gc>,
    pub(crate) frame_stack: &'a mut FrameStack<'gc>,
    pub(crate) parked_finalizer_caller: &'a Option<ThreadContext<'gc>>,
    pub(crate) shared: &'a Arc<SharedGlobalState>,
    pub(crate) local: &'a mut ArenaLocalState<'gc>,
    pub(crate) exception_mode: &'a mut ExceptionState<'gc>,
    pub(crate) current_intrinsic: &'a mut Option<crate::CollectableMethodDescription>,
    pub(crate) thread_id: &'a std::cell::Cell<dotnet_utils::ArenaId>,
    pub(crate) handler_unwinds: &'a mut Vec<dotnet_vm_data::SavedHandlerUnwind<'gc>>,
    pub(crate) call_state: &'a mut CallState<'gc>,
    pub(crate) heap_managed_ptr_decode_cache: &'a mut super::HeapManagedPtrDecodeCache<'gc>,
}

impl DriverAction {
    fn synchronized_entry_ready(call_state: &CallState<'_>, frame_stack: &FrameStack<'_>) -> bool {
        let Some(frame) = frame_stack.frames.last() else {
            return false;
        };
        if !frame.state.info_handle.synchronized
            || !matches!(
                frame.sync_entry,
                dotnet_vm_data::SynchronizedEntryState::NotEntered
            )
        {
            return false;
        }
        let address = dotnet_vm_data::FrameAddress {
            segment: frame.segment,
            frame: frame.identity,
        };
        !call_state
            .native
            .iter()
            .any(|work| work.synchronized_entry && work.caller_frame == address)
    }

    /// Select the next transition from the passive execution state.
    ///
    /// This reads only the call state, frame stack and exception mode, so the driver can choose
    /// an action without building a full interpreter context. An ordinary instruction needs
    /// no pending packet, deferred return or native activation, which is checked first.
    #[inline]
    pub(crate) fn select(
        call_state: &CallState<'_>,
        frame_stack: &FrameStack<'_>,
        exception_mode: &ExceptionState<'_>,
    ) -> Self {
        if Self::synchronized_entry_ready(call_state, frame_stack) {
            return Self::SynchronizedEntry;
        }
        if call_state.pending_sync_invocation.is_none()
            && call_state.pending_invocation.is_none()
            && !call_state.return_pending
            && matches!(call_state.native_call, NativeCallState::Idle)
            && call_state.native.is_empty()
        {
            return Self::from_exception_mode(exception_mode);
        }
        Self::select_with_work(call_state, frame_stack, exception_mode)
    }

    #[inline]
    fn from_exception_mode(exception_mode: &ExceptionState<'_>) -> Self {
        match exception_mode {
            ExceptionState::None
            | ExceptionState::ExecutingHandler(_)
            | ExceptionState::Filtering(_) => Self::Instruction,
            _ => Self::Exception,
        }
    }

    #[inline(never)]
    fn select_with_work(
        call_state: &CallState<'_>,
        frame_stack: &FrameStack<'_>,
        exception_mode: &ExceptionState<'_>,
    ) -> Self {
        if call_state.pending_sync_invocation.is_some() {
            return Self::SelectedSync;
        }
        if call_state.pending_invocation.is_some() {
            return Self::PendingInvocation;
        }
        match call_state.native_call {
            NativeCallState::Idle => {}
            NativeCallState::Prepared { .. } => return Self::StartNativeCall,
            NativeCallState::Running(_) | NativeCallState::Returned { .. } => {
                return Self::FinishNativeCall;
            }
        }
        if call_state.return_pending {
            return Self::Return;
        }
        let native_runnable = call_state.native.last().is_some_and(|work| {
            let caller_is_current = frame_stack.frames.last().is_some_and(|frame| {
                frame.segment == work.caller_frame.segment
                    && frame.identity == work.caller_frame.frame
            });
            work.pending.is_none()
                || (matches!(
                    exception_mode,
                    ExceptionState::None
                        | ExceptionState::Filtering(_)
                        | ExceptionState::ExecutingHandler(_)
                ) && (caller_is_current || work.caller_depth >= frame_stack.len()))
        });
        if native_runnable {
            return Self::Native;
        }
        Self::from_exception_mode(exception_mode)
    }
}

impl VesContext<'_, '_> {
    #[cfg(test)]
    #[inline]
    pub(crate) fn next_driver_action(&self) -> DriverAction {
        DriverAction::select(self.call_state, self.frame_stack, self.exception_mode)
    }

    pub(crate) fn execute_native_action(&mut self) -> crate::dispatch::DriverTransition {
        use crate::dispatch::DriverTransition;
        match self.advance_native_effect_transition() {
            DriverTransition::Step(StepResult::Jump(target)) => {
                self.branch(target);
                #[cfg(test)]
                crate::stack::native_effects::SYNC_INVOCATION_IP_ADVANCES
                    .with(|advances| advances.set(advances.get() + 1));
                DriverTransition::Step(StepResult::Continue)
            }
            other => other,
        }
    }

    pub(crate) fn execute_driver_action(&mut self, action: DriverAction) -> StepResult {
        match action {
            DriverAction::SynchronizedEntry => self.start_synchronized_frame_entry(),
            DriverAction::SelectedSync => match self.resume_pending_sync_invocation() {
                StepResult::Jump(target) => {
                    self.branch(target);
                    #[cfg(test)]
                    crate::stack::native_effects::SYNC_INVOCATION_IP_ADVANCES
                        .with(|advances| advances.set(advances.get() + 1));
                    StepResult::Continue
                }
                other => other,
            },
            DriverAction::PendingInvocation => match self.dispatch_pending_invocation() {
                StepResult::Jump(target) => {
                    self.branch(target);
                    StepResult::Continue
                }
                other => other,
            },
            DriverAction::Return => {
                self.call_state.return_pending = false;
                self.handle_return()
            }
            DriverAction::FinishNativeCall => match self.finish_native_call() {
                StepResult::Jump(target) => {
                    self.branch(target);
                    StepResult::Continue
                }
                other => other,
            },
            DriverAction::Native | DriverAction::StartNativeCall => unreachable!(),
            DriverAction::Instruction => self.dispatch_current_instruction(),
            DriverAction::Exception => match self.handle_exception() {
                StepResult::Jump(target) => {
                    self.branch(target);
                    StepResult::Continue
                }
                StepResult::Return => self.handle_return(),
                other => other,
            },
        }
    }

    fn dispatch_current_instruction(&mut self) -> StepResult {
        if self.frame_stack.is_empty() {
            return StepResult::Return;
        }
        let ip = self.state().ip;
        let Some(instruction) = self.state().info_handle.instructions.get(ip) else {
            return StepResult::Error(ExecutionError::InvalidIP(ip).into());
        };
        let result = crate::dispatch::InstructionRegistry::dispatch(self, instruction);
        self.complete_driver_instruction(result)
    }

    #[inline(always)]
    pub(crate) fn complete_driver_instruction(&mut self, result: StepResult) -> StepResult {
        match result {
            StepResult::Continue => {
                self.increment_ip();
                StepResult::Continue
            }
            StepResult::Jump(target) => {
                self.branch(target);
                StepResult::Continue
            }
            other => self.complete_driver_transfer(other),
        }
    }

    #[inline(never)]
    fn complete_driver_transfer(&mut self, result: StepResult) -> StepResult {
        match result {
            StepResult::Return => self.handle_return(),
            other => other,
        }
    }
}

struct VesManagedPtrResolver<'a, 'gc> {
    frame_stack: &'a FrameStack<'gc>,
    parked_finalizer_caller: &'a Option<ThreadContext<'gc>>,
    statics: &'a StaticStorageManager,
    actor: u64,
    borrows: &'a std::cell::RefCell<Vec<Arc<crate::statics::StaticStorage>>>,
}

impl<'a, 'gc, 'resolver> ManagedPtrResolver<'resolver> for VesManagedPtrResolver<'a, 'gc> {
    fn static_storage_base(&self, metadata: &StaticMetadata) -> Option<NonNull<u8>> {
        let storage = self.statics.get_for_metadata(metadata, self.actor).ok()?;
        self.borrows.borrow_mut().push(storage.clone());
        storage
            .storage
            .with_data(|data| NonNull::new(data.as_ptr().cast_mut()))
    }

    #[inline]
    fn static_storage_block(&self, metadata: &StaticMetadata) -> Option<(NonNull<u8>, usize)> {
        let storage = self.statics.get_for_metadata(metadata, self.actor).ok()?;
        self.borrows.borrow_mut().push(storage.clone());
        let (base, len) = storage.storage.observe_data_block();
        NonNull::new(base.cast_mut()).map(|base| (base, len))
    }

    fn frame_home_block(
        &self,
        serial: dotnet_value::pointer::FrameHomeSerial,
    ) -> Option<(NonNull<u8>, usize)> {
        self.frame_stack.home_block(serial).or_else(|| {
            self.parked_finalizer_caller
                .as_ref()?
                .frame_stack
                .home_block(serial)
        })
    }
}

impl<'a, 'gc> VmManagedPtrDecodeCacheOps<'gc> for VesContext<'a, 'gc> {
    fn read_managed_ptr_with_heap_cache(
        &mut self,
        source: &[u8],
        gc: &Mutation<'gc>,
    ) -> Result<ManagedPtrInfo<'gc>, dotnet_types::error::PointerDeserializationError> {
        let resolver = VesManagedPtrResolver {
            frame_stack: &*self.frame_stack,
            parked_finalizer_caller: self.parked_finalizer_caller,
            statics: &self.shared.statics,
            actor: self.thread_id().as_u64(),
            borrows: &self.static_storage_borrows,
        };
        // SAFETY: F10.RawMemoryAccessValid — The field reader supplies one complete ManagedPtr encoding
        // from live managed storage. The cache is rooted by this CallStack and
        // GCArena::finish_cycle invalidates its serialized-handle keys after
        // each collection epoch.
        unsafe {
            ManagedPtr::read_resolved_branded_with_heap_cache_unchecked(
                source,
                gc,
                &resolver,
                self.heap_managed_ptr_decode_cache,
            )
        }
    }
}

impl<'a, 'gc> VesContext<'a, 'gc> {
    pub(crate) fn static_storage_for_metadata(
        &self,
        metadata: &StaticMetadata,
    ) -> Result<Arc<crate::statics::StaticStorage>, dotnet_types::error::MemoryAccessError> {
        let storage = self
            .shared
            .statics
            .get_for_metadata(metadata, self.thread_id().as_u64())?;
        // The map can be closed by another owner concurrently. Retain the allocation
        // through this mutation; a collection cannot trace until mutators have stopped.
        self.static_storage_borrows
            .borrow_mut()
            .push(storage.clone());
        Ok(storage)
    }

    pub(crate) fn is_byref_home(
        &self,
        serial: dotnet_value::pointer::FrameHomeSerial,
        offset: usize,
    ) -> bool {
        self.frame_stack.is_byref_home(serial, offset)
            || self
                .parked_finalizer_caller
                .as_ref()
                .is_some_and(|caller| caller.frame_stack.is_byref_home(serial, offset))
    }

    #[inline(always)]
    pub(crate) fn on_push(&mut self) {
        if let Some(frame) = self.frame_stack.current_frame_opt_mut() {
            frame.stack_height += 1usize;
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trace_push(&self, value: &StackValue<'gc>) {
        let _ = self.tracer().enabled_emit(self.indent(), |trace| {
            let val_str = format!("{:?}", value);
            trace.stack_op("PUSH", &val_str);
        });
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn trace_pop(&self, value: &StackValue<'gc>) {
        let _ = self.tracer().enabled_emit(self.indent(), |trace| {
            let val_str = format!("{:?}", value);
            trace.stack_op("POP", &val_str);
        });
    }

    #[inline]
    pub(crate) fn trace_method_entry_for_call_frame(&self, method: &MethodInfo<'static>) {
        // Managed-method tracing must follow frame lifecycle: entry is emitted at call setup,
        // and exits are emitted from frame pop/return/unwind paths.
        let _ = self.tracer().enabled_emit(self.indent(), |trace| {
            let method_desc = format!("{:?}", method.source);
            trace.method_entry(&method_desc, "");
        });
    }

    #[inline]
    pub(crate) fn trace_method_exit_for_frame(&self, frame: &dotnet_vm_data::StackFrame<'gc>) {
        let _ = self.tracer().enabled_emit(self.frame_stack.len(), |trace| {
            let method_name = format!("{:?}", frame.state.info_handle.source);
            trace.method_exit(&method_name);
        });
    }

    #[inline]
    pub(crate) fn pop_frame_with_trace(&mut self) -> bool {
        let Some(mut frame) = self.frame_stack.pop() else {
            return false;
        };

        self.trace_method_exit_for_frame(&frame);
        self.release_synchronized_lock(&mut frame);
        drop(frame);
        true
    }

    #[inline(always)]
    pub(crate) fn on_pop_safe(&mut self) -> Result<(), VmError> {
        if let Some(frame) = self.frame_stack.current_frame_opt_mut() {
            // A match, not `ok_or`, for the reason given on `EvaluationStack::pop_safe`.
            frame.stack_height = match frame.stack_height.checked_sub(1usize) {
                Some(height) => height,
                None => return Err(VmError::Execution(ExecutionError::StackUnderflow)),
            };
        }
        Ok(())
    }

    pub(crate) fn init_locals(
        &mut self,
        method: &MethodDescription,
        locals: &[LocalVariable],
        homes: Option<&FrameHomeLayout>,
        generics: &GenericLookup,
        locals_base: crate::StackSlotIndex,
    ) -> Result<PinnedLocals, TypeResolutionError> {
        let mut pinned_locals = PinnedLocals::with_capacity(locals.len());
        // Local initialization only resolves the declared local types and creates their
        // default values. It never exposes this context through reflection, the sole consumer
        // of descriptor owners, so do not clone the method/type descriptors just to carry
        // reflection ownership that this path cannot observe.
        let ctx = ResolutionContext {
            generics,
            state: self.shared.resolution_shared(),
            resolution: method.resolution(),
            type_owner: None,
            method_owner: None,
        };

        for (i, l) in locals.iter().enumerate() {
            use BaseType::*;
            use LocalVariable::*;
            let value = match l {
                TypedReference => {
                    pinned_locals.push(false);
                    StackValue::UninitializedTypedRef
                }
                Variable { pinned, .. } if homes.is_some_and(|h| h.local(i).is_some()) => {
                    // The value lives in the frame's home block; this slot is never read.
                    pinned_locals.push(*pinned);
                    StackValue::null()
                }
                Variable {
                    by_ref: _,
                    var_type,
                    pinned,
                    ..
                } => {
                    pinned_locals.push(*pinned);
                    let concrete_local = ctx.make_concrete(var_type)?;
                    match concrete_local.get() {
                        Boolean | Char | Int8 | UInt8 | Int16 | UInt16 | Int32 | UInt32 => {
                            StackValue::Int32(0)
                        }
                        Int64 | UInt64 => StackValue::Int64(0),
                        Float32 | Float64 => StackValue::NativeFloat(0.0),
                        IntPtr | UIntPtr | FunctionPointer(_) | ValuePointer(_, _) => {
                            StackValue::NativeInt(0)
                        }
                        Object | String | Array(_, _) | Vector(_, _) => StackValue::null(),
                        Type { .. } => {
                            let desc = self.loader().find_concrete_type(concrete_local.clone())?;
                            if desc.has_type_name("System.TypedReference") {
                                StackValue::UninitializedTypedRef
                            } else if desc.is_value_type(&ctx)? {
                                let mut new_lookup = concrete_local.make_lookup();
                                new_lookup.set_method_generics(generics.method_generics.clone());
                                let new_ctx = ctx.with_generics(&new_lookup);
                                let instance = new_ctx.new_object(desc)?;
                                StackValue::ValueType(Box::new(instance))
                            } else {
                                StackValue::null()
                            }
                        }
                    }
                }
            };
            self.evaluation_stack.set_slot_at(locals_base + i, value);
        }
        Ok(pinned_locals)
    }

    #[inline]
    pub(crate) fn pop_call_args_into_buffer(&mut self, count: usize) {
        self.call_state.arguments.clear();
        self.call_state.arguments.reserve(count);
        for _ in 0..count {
            let value = self.pop();
            self.call_state.arguments.push(value);
        }
        self.call_state.arguments.reverse();
    }

    #[inline]
    pub(crate) fn copy_slots_into_call_args_buffer(
        &mut self,
        start: crate::StackSlotIndex,
        count: usize,
    ) {
        self.evaluation_stack
            .copy_slots_into(start, count, &mut self.call_state.arguments);
    }

    pub(crate) fn handle_return(&mut self) -> StepResult {
        if self.frame_stack.is_empty() {
            return StepResult::Return;
        }

        let return_destination = self.frame_stack.current_frame().return_destination;
        let result = self.return_frame();
        if let Some(filter) = self.frame_stack.active_filter()
            && self.frame_stack.len() == filter.handler.frame_index + 1
            && matches!(*self.exception_mode, ExceptionState::None)
        {
            *self.exception_mode = ExceptionState::Filtering(filter);
        }
        if !matches!(result, StepResult::Continue) {
            return result;
        }

        match return_destination {
            Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) => {
                return StepResult::NativeSuspended(destination.id);
            }
            Some(dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment)) => {
                if segment != self.frame_stack.segment_id() || !self.frame_stack.is_empty() {
                    return StepResult::internal_error(
                        "segment root returned with live parent frames",
                    );
                }
                return StepResult::Return;
            }
            Some(dotnet_vm_data::FrameReturnDestination::Unwind { .. }) => {
                return match *self.exception_mode {
                    ExceptionState::ExecutingHandler(state) => self.continue_unwind(state),
                    _ => StepResult::internal_error("the unwind that called a frame is gone"),
                };
            }
            Some(dotnet_vm_data::FrameReturnDestination::Caller { .. }) | None => {}
        }

        if self.frame_stack.is_empty() {
            return StepResult::Return;
        }

        self.frame_stack.increment_ip();
        let out_of_bounds = {
            let frame = self.frame_stack.current_frame();
            frame.state.ip >= frame.state.info_handle.instructions.len()
        };
        if out_of_bounds {
            self.call_state.return_pending = true;
        }
        StepResult::Continue
    }

    pub(super) fn clear_evaluation_stack_from(&mut self, start: crate::StackSlotIndex) {
        for i in start.as_usize()..self.evaluation_stack.top_of_stack().as_usize() {
            self.evaluation_stack
                .set_slot(crate::StackSlotIndex::new(i), StackValue::null());
        }
        self.evaluation_stack.truncate(start);
    }

    pub fn return_frame(&mut self) -> StepResult {
        if matches!(
            self.frame_stack
                .current_frame()
                .state
                .info_handle
                .signature
                .return_type
                .1,
            Some(ParameterType::TypedReference)
        ) {
            return StepResult::Error(
                ExecutionError::InvalidCil(
                    "ECMA-335 typedref values cannot be method return values".into(),
                )
                .into(),
            );
        }

        // VM invariant: `return_frame` is only reached while executing a method body, so the
        // dispatch loop must have an active frame. An empty stack here indicates a bug in frame
        // lifecycle management, not a recoverable runtime condition.
        let active = self.frame_stack.current_frame();
        let result_count = usize::from(active.state.info_handle.body_returns_value());
        let expected_top = active
            .base
            .stack
            .as_usize()
            .checked_add(active.stack_height.as_usize());
        if active.return_destination.is_none() {
            return StepResult::internal_error("managed frame has no installed return destination");
        }
        if active.stack_height.as_usize() != result_count
            || expected_top != Some(self.evaluation_stack.top_of_stack().as_usize())
        {
            return StepResult::internal_error("managed return result shape mismatch");
        }
        let mut suspended_caller = None;
        if let AsyncEntry::Body(receiver) = &active.async_entry {
            match **receiver {
                AsyncReceiver::Caller(contexts) if self.thread_contexts() != contexts => {
                    return self.return_through_context_restore(contexts);
                }
                AsyncReceiver::Caller(_) => {}
                AsyncReceiver::SuspendedCaller(caller) => suspended_caller = Some(caller),
                AsyncReceiver::Task(contexts) => return self.return_task(contexts),
            }
        }
        let mut frame = self
            .frame_stack
            .pop()
            .expect("return_frame called with empty frame stack (ret/dispatch invariant violated)");

        self.trace_method_exit_for_frame(&frame);
        self.release_synchronized_lock(&mut frame);

        if frame.is_finalizer {
            self.local.heap.processing_finalizer.set(false);
        }

        let mut return_value = if frame.state.info_handle.body_returns_value() {
            let return_slot_index = (frame.base.stack + frame.stack_height)
                .checked_sub(1)
                .expect(
                    "non-void return frame lacks a return-value stack slot: VM invariant violated",
                );
            Some(self.evaluation_stack.get_slot(return_slot_index))
        } else {
            None
        };

        self.clear_evaluation_stack_from(frame.base.arguments);

        let destination = frame.return_destination.take();
        let native_destination = match destination {
            Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) => Some(destination),
            _ => None,
        };
        if let Some(result) = frame.constructor_result.take() {
            use dotnet_vm_data::stack::FrameConstruction;
            let value = match result {
                FrameConstruction::Reference(receiver) => StackValue::ObjectRef(receiver),
                FrameConstruction::Value(home) => match self.extract_constructor_home(*home) {
                    Ok(value) => value,
                    Err(error) => {
                        drop(frame);
                        return StepResult::Error(error.into());
                    }
                },
            };
            return_value = Some(value);
        }
        if let Some(caller) = suspended_caller {
            return_value = Some(StackValue::ObjectRef(
                self.returned_to_suspended_caller(caller, return_value),
            ));
        }

        if let Some(destination) = native_destination {
            drop(frame);
            return match self.deliver_native_return(destination, return_value) {
                Ok(()) => StepResult::Continue,
                Err(error) => StepResult::Error(error),
            };
        }

        if let Some(destination) = destination {
            // INVARIANT: F6.InvocationDestinationIdentity — completion is accepted only for the
            // installed frame/segment/native identity and its validated call-site stack window.
            let valid = match destination {
                dotnet_vm_data::FrameReturnDestination::Caller {
                    address,
                    instruction,
                    stack_height,
                    stack_base,
                } => {
                    frame.base.arguments == stack_base
                        && address.segment == self.frame_stack.segment_id()
                        && self
                            .frame_stack
                            .current_frame_opt_mut()
                            .is_some_and(|caller| {
                                caller.segment == address.segment
                                    && caller.identity == address.frame
                                    && caller.state.ip == instruction
                                    && caller.stack_height == stack_height
                                    && caller.base.stack + caller.stack_height == stack_base
                            })
                }
                dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment) => {
                    frame.segment == segment
                        && self.frame_stack.segment_id() == segment
                        && self.frame_stack.is_empty()
                }
                dotnet_vm_data::FrameReturnDestination::Native(_) => true,
                dotnet_vm_data::FrameReturnDestination::Unwind { caller } => {
                    return_value.is_none()
                        && self.frame_stack.frames.last().is_some_and(|frame| {
                            frame.segment == caller.segment && frame.identity == caller.frame
                        })
                }
            };
            if !valid {
                drop(frame);
                return StepResult::internal_error("stale managed frame return destination");
            }
        }

        if let Some(return_value) = return_value {
            // Note: self.push() calls on_push() which increments stack_height,
            // so we must NOT manually increment stack_height here.
            self.push(return_value);
        }

        drop(frame);
        StepResult::Continue
    }

    #[inline]
    pub(crate) fn handle_exception(&mut self) -> StepResult {
        let gc = self.gc;
        dotnet_exceptions::ExceptionHandlingSystem.handle_exception(self, gc)
    }

    pub(crate) fn unwind_native_at(&mut self, caller: dotnet_vm_data::FrameAddress) {
        while self
            .call_state
            .native
            .last()
            .is_some_and(|work| work.caller_frame == caller)
        {
            if let ExceptionState::Unwinding(state) | ExceptionState::ExecutingHandler(state) =
                *self.exception_mode
                && let dotnet_vm_data::UnwindTarget::Native { destination, .. } = state.target
                && self
                    .call_state
                    .native
                    .last()
                    .is_some_and(|work| work.id == destination.id)
            {
                break;
            }
            let work = self.call_state.native.pop().expect("native boundary");
            if work.synchronized_entry {
                self.cancel_synchronized_entry(work.caller_frame);
            }
            work.cleanup();
        }
    }

    /// Removes the top frame. Returns the contexts to restore if it was the body of a runtime-async
    /// method and the thread's contexts are no longer those of the call.
    pub(crate) fn unwind_frame(&mut self) -> Option<dotnet_vm_data::ThreadContexts<'gc>> {
        // An inline native body can throw without pushing a child frame. Retire only work
        // installed on this exact frame before recycling it; a later frame at this depth is
        // never its continuation.
        let current = self.frame_stack.current_frame();
        self.unwind_native_at(dotnet_vm_data::FrameAddress {
            segment: current.segment,
            frame: current.identity,
        });
        let mut frame = self
            .frame_stack
            .pop()
            .expect("unwind_frame called with empty stack");

        let caller = self
            .frame_stack
            .frames
            .last()
            .map(|caller| dotnet_vm_data::FrameAddress {
                segment: caller.segment,
                frame: caller.identity,
            });
        if let Some(caller) = caller {
            self.unwind_native_at(caller);
        }
        self.release_synchronized_lock(&mut frame);

        if frame.is_finalizer {
            self.local.heap.processing_finalizer.set(false);
        }
        self.clear_evaluation_stack_from(frame.base.arguments);
        let entry = std::mem::take(&mut frame.async_entry);
        drop(frame);
        match entry {
            AsyncEntry::Body(receiver) => match *receiver {
                // An exception passes a body that owes a task only if it is not an `Exception`.
                AsyncReceiver::Caller(contexts) | AsyncReceiver::Task(contexts) => {
                    (self.thread_contexts() != contexts).then_some(contexts)
                }
                AsyncReceiver::SuspendedCaller(_) => None,
            },
            AsyncEntry::None => None,
        }
    }

    #[inline]
    pub(crate) fn tracer_enabled(&self) -> bool {
        self.shared.tracer_enabled.load(Ordering::Relaxed)
    }

    #[inline(always)]
    pub(crate) fn tracer(&self) -> &Tracer {
        &self.shared.tracer
    }

    #[inline]
    pub(crate) fn indent(&self) -> usize {
        self.frame_stack.len()
    }

    pub fn locate_type(&self, handle: UserType) -> TypeDescription {
        let f = self.current_frame();
        self.resolver()
            .locate_type(f.source_resolution, handle)
            .expect("Type resolution failed")
    }

    pub fn new_instance_fields(
        &self,
        td: TypeDescription,
    ) -> Result<FieldStorage, TypeResolutionError> {
        self.resolver()
            .new_instance_fields(td, &self.current_context())
    }

    pub fn new_static_fields(
        &self,
        td: TypeDescription,
    ) -> Result<FieldStorage, TypeResolutionError> {
        self.resolver()
            .new_static_fields(td, &self.current_context())
    }

    #[inline]
    pub(crate) fn register_new_object(&self, instance: &ObjectRef<'gc>) {
        if let Some(ptr) = instance.0 {
            self.local.heap.register_object(*instance);

            // Add to finalization queue if it has a finalizer.
            if let HeapStorage::Obj(o) = &ptr.borrow().storage
                && o.has_finalizer
            {
                self.local
                    .heap
                    .finalization_queue
                    .borrow_mut()
                    .push(*instance);
            }
        }
    }

    #[inline]
    pub(crate) fn pin_object(&mut self, object: ObjectRef<'gc>) {
        self.local.heap.pin_object(object);
    }

    #[inline]
    pub(crate) fn unpin_object(&mut self, object: ObjectRef<'gc>) {
        self.local.heap.unpin_object(object);
    }
}

#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub struct ThreadContext<'gc> {
    pub evaluation_stack: EvaluationStack<'gc>,
    pub frame_stack: FrameStack<'gc>,
    pub exception_mode: ExceptionState<'gc>,
    pub current_intrinsic: Option<crate::CollectableMethodDescription>,
    /// Handler unwinds suspended by control flow inside a handler, innermost last. While a filter
    /// runs these are the ones it started; the others are in its `SuspendedFilter`.
    pub handler_unwinds: Vec<dotnet_vm_data::SavedHandlerUnwind<'gc>>,
    pub call_state: CallState<'gc>,
}

impl Default for ThreadContext<'_> {
    fn default() -> Self {
        Self {
            evaluation_stack: EvaluationStack::new(),
            frame_stack: FrameStack::new(),
            exception_mode: ExceptionState::None,
            current_intrinsic: None,
            handler_unwinds: Vec::new(),
            call_state: CallState::default(),
        }
    }
}

#[cfg(test)]
mod host_adapter_trait_tests {
    use super::VesContext;
    use crate::StepResult;
    use dotnet_types::{
        generics::GenericLookup,
        members::{FieldDescription, MethodDescription},
    };
    use dotnet_vm_ops::ops as vm_ops;

    #[test]
    fn ves_context_implements_vm_ops_host_traits() {
        fn assert_impls()
        where
            for<'a, 'gc> VesContext<'a, 'gc>: vm_ops::StringIntrinsicHost<'gc>
                + dotnet_intrinsics_string::IntrinsicStringHost<'gc>
                + vm_ops::DelegateIntrinsicHost<'gc>
                + dotnet_intrinsics_span::SpanIntrinsicHost<'gc>
                + vm_ops::SimdIntrinsicHost<'gc>
                + dotnet_intrinsics_unsafe::UnsafeIntrinsicHost<'gc>
                + dotnet_intrinsics_threading::ThreadingIntrinsicHost<'gc>
                + dotnet_intrinsics_reflection::ReflectionIntrinsicHost<'gc>,
        {
        }

        assert_impls();
    }

    #[test]
    fn vm_ops_hosts_cover_intrinsic_handler_bounds() {
        fn assert_string_handler<'gc, T: vm_ops::StringIntrinsicHost<'gc>>() {
            let _handler: fn(
                &mut T,
                FieldDescription,
                dotnet_types::generics::GenericArgs,
                bool,
            ) -> StepResult =
                dotnet_intrinsics_string::accessors::intrinsic_field_string_empty::<T>;
        }

        fn assert_delegate_handler<
            'gc,
            T: vm_ops::DelegateIntrinsicHost<'gc>
                + dotnet_intrinsics_delegates::DelegateInvokeHost<'gc>,
        >() {
            let _handler: fn(
                &mut T,
                MethodDescription,
                &GenericLookup,
                dotnet_vm_data::FrameReturnDestination,
            ) -> Option<StepResult> =
                dotnet_intrinsics_delegates::helpers::try_delegate_dispatch::<T>;
        }

        fn assert_span_handler<'gc, T: dotnet_intrinsics_span::SpanIntrinsicHost<'gc>>() {
            let _handler: fn(&mut T, MethodDescription, &GenericLookup) -> StepResult =
                dotnet_intrinsics_span::equality::intrinsic_memory_extensions_sequence_equal::<T>;
        }

        fn assert_simd_handler<'gc, T: vm_ops::SimdIntrinsicHost<'gc>>() {
            let _handler: fn(&mut T, MethodDescription, &GenericLookup) -> StepResult =
                dotnet_intrinsics_core::simd::intrinsic_vector128_is_hardware_accelerated::<T>;
        }

        fn assert_unsafe_handler<'gc, T: dotnet_intrinsics_unsafe::UnsafeIntrinsicHost<'gc>>() {
            let _handler: fn(&mut T, MethodDescription, &GenericLookup) -> StepResult =
                dotnet_intrinsics_unsafe::marshal::intrinsic_marshal_offset_of::<T>;
        }

        fn assert_threading_handler<
            'gc,
            T: dotnet_intrinsics_threading::ThreadingIntrinsicHost<'gc>,
        >() {
            let _handler: fn(&mut T, MethodDescription, &GenericLookup) -> StepResult =
                dotnet_intrinsics_threading::monitor::intrinsic_monitor_exit::<T>;
        }

        fn assert_reflection_handler<
            'gc,
            T: dotnet_intrinsics_reflection::ReflectionIntrinsicHost<'gc>,
        >() {
            let _handler: fn(&mut T, MethodDescription, &GenericLookup) -> StepResult =
                dotnet_intrinsics_reflection::methods::runtime_method_info_intrinsic_call::<T>;
        }

        type TestContext = VesContext<'static, 'static>;
        assert_string_handler::<'static, TestContext>();
        assert_delegate_handler::<'static, TestContext>();
        assert_span_handler::<'static, TestContext>();
        assert_simd_handler::<'static, TestContext>();
        assert_unsafe_handler::<'static, TestContext>();
        assert_threading_handler::<'static, TestContext>();
        assert_reflection_handler::<'static, TestContext>();
    }
}
