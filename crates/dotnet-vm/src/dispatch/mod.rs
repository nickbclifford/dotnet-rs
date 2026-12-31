//! Execution engine and instruction dispatch.
//!
//! This module implements the main VM execution loop in [`ExecutionEngine`],
//! which orchestrates the fetch-decode-execute cycle. It also provides
//! the [`InstructionRegistry`] for looking up instruction handlers.
use crate::{
    StepResult,
    stack::{
        CallStack, VesContext,
        context::{CallState, DriverAction, NativeActivation},
        ops::*,
    },
    threading::ThreadManagerOps,
};
use dotnet_utils::gc::GCHandle;
use dotnet_vm_data::stack::StackFrame;
use dotnetdll::prelude::*;
use gc_arena::{Collect, collect::Trace};

#[cfg(all(test, feature = "fuzzing"))]
thread_local! {
    pub(crate) static FUZZ_ENTRYPOINT_TRACE_TARGET: std::cell::RefCell<Option<crate::MethodDescription>> = const { std::cell::RefCell::new(None) };
    pub(crate) static FUZZ_EXECUTED_INSTRUCTION_IPS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    pub(crate) static FUZZ_CAPTURE_ALL_METHOD_IPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static FUZZ_DISPATCHED_METHOD_IPS: std::cell::RefCell<Vec<(String, String, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(feature = "bench-instrumentation")]
use dotnet_metrics::OpcodeCategory;

mod profile;
pub mod registry;
pub mod ring_buffer;

pub struct InstructionRegistry;

impl InstructionRegistry {
    #[inline(always)]
    pub fn dispatch(ctx: &mut VesContext<'_, '_>, instr: &Instruction) -> StepResult {
        registry::dispatch_monomorphic(ctx, instr)
    }
}

pub(crate) const DRIVER_WORK_QUANTUM: usize = 32;

/// A scheduling boundary published by the shared execution driver.
#[derive(Debug, PartialEq)]
pub(crate) enum FinalizerAdmission {
    /// A finalizer was installed as a new execution segment.
    Installed,
    /// An installed finalizer segment already owns execution.
    Active,
    /// Admission is temporarily deferred by ST ownership rules.
    #[allow(dead_code)]
    Deferred,
    /// No finalizer is currently available.
    Idle,
    /// A finalizer-only turn has no remaining work.
    Complete,
}

#[derive(Debug, PartialEq)]
pub enum DriverOutcome {
    /// A bounded quantum or cooperative yield ended with work still eligible.
    Runnable,
    /// A native registration remains blocked and owns one bounded sleep action.
    Parked(crate::stack::native_effects::ParkTicket),
    /// The thread calls native code next. The executor makes the call outside the mutation and
    /// hands it back with `CallState::native_call_returned`.
    NativeCall(dotnet_pinvoke::NativeCall, dotnet_profiler::Detail),
    /// A stop-the-world collection must be serviced before guest execution resumes.
    SafepointRequested,
    /// The active entry segment completed and its exit value was validated.
    Completed(Option<u8>),
    /// Exception search reached the segment boundary.
    UnhandledManagedException(dotnet_vm_data::ManagedException),
    /// Guest execution failed on the host side, including an explicit abort.
    HostFailure(crate::error::VmError),
}

/// Most ordinary instructions the driver runs between abort and GC-stop polls.
const INSTRUCTION_BURST: usize = 8;

#[cfg(test)]
thread_local! {
    pub(crate) static MAX_EXECUTION_DRIVER_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static DELEGATE_REDIRECTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static SPAN_REDIRECTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static ABSTRACT_REDIRECTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static EXECUTION_DRIVER_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
struct ExecutionDriverDepthGuard;

#[cfg(test)]
impl ExecutionDriverDepthGuard {
    fn enter() -> Self {
        EXECUTION_DRIVER_DEPTH.with(|depth| {
            let current = depth.get() + 1;
            depth.set(current);
            MAX_EXECUTION_DRIVER_DEPTH.with(|maximum| maximum.set(maximum.get().max(current)));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for ExecutionDriverDepthGuard {
    fn drop(&mut self) {
        EXECUTION_DRIVER_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

#[cold]
#[inline(never)]
fn invalid_ip_step_result(ip: usize) -> StepResult {
    StepResult::Error(crate::error::VmError::Execution(
        crate::error::ExecutionError::InvalidIP(ip),
    ))
}

impl<'gc> CallStack<'gc> {
    #[inline]
    #[must_use]
    pub fn check_gc_safe_point(&self) -> bool {
        let thread_manager = &self.shared.thread_manager;
        thread_manager.is_gc_stop_requested()
    }
}

pub struct ExecutionEngine<'gc> {
    pub stack: CallStack<'gc>,
    pub ring_buffer: ring_buffer::InstructionRingBuffer,
}

// SAFETY: F5.TracesEveryGcRef — `ExecutionEngine` correctly traces its GC-managed fields (`stack`) in its
// `trace` implementation. `ring_buffer` does not contain GC pointers.
unsafe impl<'gc> Collect<'gc> for ExecutionEngine<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.stack.trace(cc);
    }
}

impl<'gc> ExecutionEngine<'gc> {
    pub fn new(stack: CallStack<'gc>) -> Self {
        Self {
            stack,
            ring_buffer: ring_buffer::InstructionRingBuffer::new(),
        }
    }

    pub fn ves_context(&mut self, gc: GCHandle<'gc>) -> crate::stack::VesContext<'_, 'gc> {
        self.stack.ves_context(gc)
    }

    pub(crate) fn admit_pending_finalizer(
        &mut self,
        gc: GCHandle<'gc>,
        finalizers_only: bool,
    ) -> Result<FinalizerAdmission, crate::error::VmError> {
        #[cfg(not(feature = "multithreading"))]
        let force = self
            .stack
            .execution
            .call_state
            .native
            .last()
            .is_some_and(|work| {
                matches!(
                    work.wait,
                    Some(crate::stack::native_effects::PendingWait::Finalizers(..))
                )
            });
        #[cfg(feature = "multithreading")]
        let force = false;
        self.admit_pending_finalizer_with_force(gc, finalizers_only, force)
    }

    fn admit_pending_finalizer_with_force(
        &mut self,
        gc: GCHandle<'gc>,
        finalizers_only: bool,
        _force: bool,
    ) -> Result<FinalizerAdmission, crate::error::VmError> {
        if self.stack.parked_finalizer_caller.is_some() {
            return Ok(FinalizerAdmission::Active);
        }
        if !self.stack.local.heap.has_pending_finalizers() {
            return Ok(if finalizers_only {
                FinalizerAdmission::Complete
            } else {
                FinalizerAdmission::Idle
            });
        }
        #[cfg(not(feature = "multithreading"))]
        if !_force {
            let owner = self.ves_context(gc).thread_id();
            if self.stack.shared.sync_blocks.has_owned_monitor(owner)
                || self
                    .stack
                    .shared
                    .statics
                    .has_initializer_owned_by(owner.into())
            {
                return Ok(FinalizerAdmission::Deferred);
            }
        }
        let prepared = match self.ves_context(gc).prepare_pending_finalizer() {
            Ok(value) => value,
            Err(error) => {
                self.stack.local.heap.processing_finalizer.set(false);
                self.stack.shared.publish_finalizers(
                    &self.stack.local.heap,
                    self.stack.local.heap.has_pending_finalizers(),
                );
                return Err(error);
            }
        };
        let Some((instance, info, generics)) = prepared else {
            return Ok(if finalizers_only {
                FinalizerAdmission::Complete
            } else {
                FinalizerAdmission::Idle
            });
        };
        let mut segment = crate::stack::context::ThreadContext::default();
        // INVARIANT: F10.FrameHomeChecked — the segment continues the thread's serial sequence.
        segment
            .frame_stack
            .inherit_home_serial(&self.stack.execution.frame_stack);
        segment.call_state.last_native_id = self.stack.execution.call_state.last_native_id;
        self.stack.parked_finalizer_caller =
            Some(std::mem::replace(&mut self.stack.execution, segment));
        #[cfg(not(feature = "multithreading"))]
        self.stack.local.managed_threads.set_finalizer_active(true);
        match self.ves_context(gc).entrypoint_frame(
            info,
            generics,
            vec![dotnet_value::StackValue::ObjectRef(instance)],
        ) {
            Ok(()) => {
                self.stack
                    .execution
                    .frame_stack
                    .current_frame_mut()
                    .is_finalizer = true;
                Ok(FinalizerAdmission::Installed)
            }
            Err(error) => {
                let _ = self.finish_finalizer_segment(StepResult::Error(error.clone()));
                Err(error)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn process_pending_finalizers(&mut self, gc: GCHandle<'gc>) -> StepResult {
        let force = {
            #[cfg(not(feature = "multithreading"))]
            {
                self.stack
                    .execution
                    .call_state
                    .native
                    .last()
                    .is_some_and(|work| {
                        matches!(
                            work.wait,
                            Some(crate::stack::native_effects::PendingWait::Finalizers(..))
                        )
                    })
            }
            #[cfg(feature = "multithreading")]
            {
                false
            }
        };
        self.process_pending_finalizers_with_force(gc, force)
    }

    #[cfg(test)]
    pub(crate) fn process_pending_finalizers_with_force(
        &mut self,
        gc: GCHandle<'gc>,
        force: bool,
    ) -> StepResult {
        match self.admit_pending_finalizer_with_force(gc, false, force) {
            Ok(FinalizerAdmission::Installed) => StepResult::FramePushed,
            Ok(
                FinalizerAdmission::Active
                | FinalizerAdmission::Deferred
                | FinalizerAdmission::Idle
                | FinalizerAdmission::Complete,
            ) => StepResult::Continue,
            Err(error) => StepResult::Error(error),
        }
    }

    fn finish_finalizer_segment(&mut self, result: StepResult) -> StepResult {
        if self.stack.parked_finalizer_caller.is_none()
            || !matches!(
                result,
                StepResult::Return | StepResult::MethodThrew(_) | StepResult::Error(_)
            )
        {
            return result;
        }
        self.retire_finalizer_segment();
        if matches!(result, StepResult::Return) {
            StepResult::Continue
        } else {
            result
        }
    }

    fn logical_monitor_owner(&self) -> dotnet_utils::ArenaId {
        #[cfg(not(feature = "multithreading"))]
        if self.stack.parked_finalizer_caller.is_some() {
            return dotnet_utils::ArenaId::new(u64::MAX - 2);
        }
        self.stack.thread_id.get()
    }

    pub(crate) fn cleanup_native_execution(&mut self) {
        let owner = self.logical_monitor_owner();
        let active = &mut self.stack.execution;
        active.call_state.cleanup_native(
            &mut active.frame_stack,
            &mut active.evaluation_stack,
            &self.stack.shared,
            owner,
        );
    }

    fn abandon_active_execution(&mut self) {
        let owner = self.logical_monitor_owner();
        self.cleanup_native_execution();
        let frames = &mut self.stack.execution.frame_stack;
        // Newest first: detached frames are above every frame still on the stack.
        for frame in frames.suspended_frames_mut().rev() {
            crate::stack::synchronized::release_frame_monitor(&self.stack.shared, owner, frame);
        }
        for frame in frames.frames.iter_mut().rev() {
            crate::stack::synchronized::release_frame_monitor(&self.stack.shared, owner, frame);
        }
    }

    pub(crate) fn abandon_execution(&mut self) {
        self.retire_finalizer_segment();
        self.abandon_active_execution();
    }

    pub(crate) fn retire_finalizer_segment(&mut self) {
        if self.stack.parked_finalizer_caller.is_none() {
            return;
        }
        self.abandon_active_execution();
        let mut caller = self.stack.parked_finalizer_caller.take().unwrap();
        let active = &self.stack.execution;
        // INVARIANT: F10.FrameHomeChecked — serials issued by the finalizer remain retired after restoration.
        caller.frame_stack.inherit_home_serial(&active.frame_stack);
        caller.call_state.last_native_id = caller
            .call_state
            .last_native_id
            .max(active.call_state.last_native_id);
        self.stack.execution = caller;
        #[cfg(not(feature = "multithreading"))]
        self.stack.local.managed_threads.set_finalizer_active(false);
        self.stack.local.heap.processing_finalizer.set(false);
        self.stack.shared.publish_finalizers(
            &self.stack.local.heap,
            self.stack.local.heap.has_pending_finalizers(),
        );
    }

    /// Execute through internal transitions to the next bounded instruction boundary.
    #[cfg(not(test))]
    pub fn step(&mut self, gc: GCHandle<'gc>) -> DriverOutcome {
        self.step_outcome(gc)
    }

    /// StepResult-shaped compatibility for focused transition tests. Execution still uses the
    /// same driver and transition consumer as `run`.
    #[cfg(test)]
    pub fn step(&mut self, gc: GCHandle<'gc>) -> StepResult {
        match self.step_outcome(gc) {
            DriverOutcome::Runnable if self.next_driver_action() != DriverAction::Instruction => {
                StepResult::Yield
            }
            DriverOutcome::Runnable => StepResult::Continue,
            DriverOutcome::Parked(_) | DriverOutcome::NativeCall(..) => StepResult::Yield,
            DriverOutcome::SafepointRequested => StepResult::Yield,
            DriverOutcome::Completed(_) => StepResult::Return,
            DriverOutcome::UnhandledManagedException(exception) => {
                StepResult::MethodThrew(exception)
            }
            DriverOutcome::HostFailure(crate::error::VmError::Execution(
                crate::error::ExecutionError::TypeMismatch {
                    expected: "Int32", ..
                },
            )) if self.stack.execution.frame_stack.is_empty() => StepResult::Return,
            DriverOutcome::HostFailure(error) => StepResult::Error(error),
        }
    }

    pub fn step_outcome(&mut self, gc: GCHandle<'gc>) -> DriverOutcome {
        drive_segment::<true, _>(self, gc)
    }

    /// Executes a single instruction in the current frame.
    ///
    /// This method:
    /// 1. Fetches the instruction at the current IP.
    /// 2. Records the original IP and stack height for suspension/retry.
    /// 3. Traces the instruction if enabled.
    /// 4. Dispatches the instruction to its handler.
    /// 5. Handles the result (Continue, Jump, Call, Return, etc.).
    ///
    /// Kept out of line. When plan 16 removed the per-instruction reflection-pending check,
    /// LLVM inlined this function into `run`; the merged multithreaded loop then reloaded each
    /// step's `StepResult` from the stack with wide loads straight after a narrower store, and
    /// `dispatch` slowed by about 41% (store-to-load forwarding stalls) with fewer instructions.
    #[inline(never)]
    pub fn step_normal(&mut self, gc: GCHandle<'gc>) -> StepResult {
        if self.stack.execution.frame_stack.is_empty() {
            return StepResult::Return;
        }

        let ip = self.stack.state().ip;
        let instructions = self.stack.state().info_handle.instructions;
        if vm_unlikely!(ip >= instructions.len()) {
            return invalid_ip_step_result(ip);
        }
        let i = &instructions[ip];
        profile::instruction(
            &self.stack.execution.frame_stack.frames,
            &self.stack.execution.call_state.native,
            dotnet_profiler::frame_address(),
        );

        #[cfg(all(test, feature = "fuzzing"))]
        {
            let source = &self.stack.state().info_handle.source;
            if FUZZ_CAPTURE_ALL_METHOD_IPS.with(std::cell::Cell::get) {
                FUZZ_DISPATCHED_METHOD_IPS.with(|events| {
                    events.borrow_mut().push((
                        source.parent.definition().name.to_string(),
                        source.method().name.to_string(),
                        ip,
                    ));
                });
            }
            if FUZZ_ENTRYPOINT_TRACE_TARGET.with(|target| {
                target
                    .borrow()
                    .as_ref()
                    .is_some_and(|target| target == source)
            }) {
                FUZZ_EXECUTED_INSTRUCTION_IPS.with(|ips| ips.borrow_mut().push(ip));
            }
        }

        self.ring_buffer.push(ip, i);

        let _ = self
            .stack
            .tracer()
            .enabled_emit(self.stack.indent(), |trace| {
                let resolution = self.stack.state().info_handle.source.resolution();
                let instr_text = i.show(resolution.definition());
                trace.instruction(ip, &instr_text);
            });

        tracing::debug!(
            "step_normal: frame={}, ip={}, instr={:?}",
            self.stack.execution.frame_stack.len(),
            ip,
            i.opcode()
        );

        #[cfg(feature = "bench-instrumentation")]
        self.stack
            .shared
            .metrics
            .record_opcode_dispatch(opcode_category_for(i));

        let mut ctx = self.ves_context(gc);
        let res = InstructionRegistry::dispatch(&mut ctx, i);

        tracing::debug!("step_normal: res={:?}", res);

        // Each common outcome builds a fresh result instead of moving `res` through a by-value
        // helper: that copy reloads the wide `StepResult` straight after narrower stores, and
        // the store-forwarding stall costs more cycles than the instructions it removes.
        match res {
            StepResult::Continue => {
                ctx.increment_ip();
                StepResult::Continue
            }
            StepResult::Jump(target) => {
                ctx.branch(target);
                StepResult::Continue
            }
            StepResult::Exception => StepResult::Exception,
            StepResult::Return => {
                let res = ctx.handle_return();
                tracing::debug!("step_normal: handle_return result={:?}", res);
                res
            }
            _ => res,
        }
    }

    /// Run until the active segment reaches a scheduling boundary or terminal outcome.
    #[cfg(not(test))]
    pub fn run(&mut self, gc: GCHandle<'gc>) -> DriverOutcome {
        self.run_outcome(gc)
    }

    /// StepResult-shaped compatibility for existing transition-focused tests.
    #[cfg(test)]
    pub fn run(&mut self, gc: GCHandle<'gc>) -> StepResult {
        match self.run_outcome(gc) {
            DriverOutcome::Runnable
            | DriverOutcome::Parked(_)
            | DriverOutcome::NativeCall(..)
            | DriverOutcome::SafepointRequested => StepResult::Yield,
            DriverOutcome::Completed(_) => StepResult::Return,
            DriverOutcome::UnhandledManagedException(exception) => {
                StepResult::MethodThrew(exception)
            }
            // Direct engine tests historically inspected the handler transition and left
            // entrypoint exit-value validation to Executor::run_inner.
            DriverOutcome::HostFailure(crate::error::VmError::Execution(
                crate::error::ExecutionError::TypeMismatch {
                    expected: "Int32", ..
                },
            )) if self.stack.execution.frame_stack.is_empty() => StepResult::Return,
            DriverOutcome::HostFailure(error) => StepResult::Error(error),
        }
    }

    pub fn run_outcome(&mut self, gc: GCHandle<'gc>) -> DriverOutcome {
        drive_segment::<false, _>(self, gc)
    }

    pub(crate) fn park_ticket_is_current(
        &mut self,
        gc: GCHandle<'gc>,
        ticket: &crate::stack::native_effects::ParkTicket,
    ) -> bool {
        self.ves_context(gc).park_ticket_is_current(ticket)
    }

    /// Validate a wake against the exact registration before allowing the engine to advance it.
    pub(crate) fn run_after_park(
        &mut self,
        gc: GCHandle<'gc>,
        recheck: crate::stack::native_effects::ParkRecheck,
    ) -> Option<DriverOutcome> {
        self.ves_context(gc)
            .park_recheck_is_current(&recheck)
            .then(|| self.run_outcome(gc))
    }

    pub(crate) fn complete_driver_segment(&self) -> Result<Option<u8>, crate::error::VmError> {
        match self.stack.execution.evaluation_stack.stack.first() {
            Some(dotnet_value::StackValue::Int32(value)) => Ok(Some(*value as u8)),
            Some(value) => Err(crate::error::VmError::Execution(
                crate::error::ExecutionError::TypeMismatch {
                    expected: "Int32",
                    actual: format!("{:?}", value).into(),
                },
            )),
            None => Ok(Some(0)),
        }
    }

    #[inline(always)]
    fn next_driver_action(&self) -> DriverAction {
        let execution = &self.stack.execution;
        DriverAction::select(
            &execution.call_state,
            &execution.frame_stack,
            &execution.exception_mode,
        )
    }

    /// Run the already-debited instruction and then up to `INSTRUCTION_BURST - 1` more while each
    /// completes normally and the next transition is still an ordinary instruction.
    ///
    /// Each extra instruction is debited from the quantum, so a burst never exceeds the remaining
    /// budget, and the caller polls abort and GC-stop once per burst.
    #[inline(always)]
    fn run_instruction_burst(&mut self, gc: GCHandle<'gc>) -> StepResult {
        let allowance = self
            .stack
            .execution
            .call_state
            .burst_allowance(INSTRUCTION_BURST - 1);
        let mut extra = 0;
        loop {
            // Only a result that ends the burst is kept, so the common `Continue` is never
            // copied out of the callee's return slot.
            let result = self.step_normal(gc);
            if !matches!(result, StepResult::Continue)
                || extra == allowance
                || self.next_driver_action() != DriverAction::Instruction
            {
                self.stack
                    .execution
                    .call_state
                    .debit_driver_transitions(extra);
                return result;
            }
            extra += 1;
        }
    }
}

/// The engine adds diagnostics and can batch ordinary instructions. The bare VES host
/// executes one instruction per action. Both consume the same internal transition protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DriverStop {
    Abort,
    Safepoint,
}

pub(crate) enum DriverTransition {
    Step(StepResult),
    Parked(crate::stack::native_effects::ParkTicket),
}

/// The managed exception a VM error stands for, when the error reports a condition of the guest
/// program and not a VM defect.
pub(crate) fn managed_exception_for(
    error: &crate::error::VmError,
) -> Option<(&'static str, String)> {
    use crate::error::{TypeResolutionError, VmError};
    match error {
        VmError::TypeResolution(TypeResolutionError::SynchronizedValueType) => Some((
            "System.TypeLoadException",
            "Synchronized Method in Value Type.".to_owned(),
        )),
        VmError::TypeResolution(TypeResolutionError::InvalidAsyncMethod(detail)) => {
            Some(("System.InvalidProgramException", detail.to_string()))
        }
        _ => None,
    }
}

pub(crate) trait DriverHost<'gc> {
    fn call_state(&mut self) -> &mut CallState<'gc>;
    fn driver_stop_reason(&self) -> Option<DriverStop>;
    fn record_driver_stop(&mut self) {}
    fn driver_next_action(&self) -> DriverAction;
    fn driver_action<const STOP_AFTER_INSTRUCTION: bool>(
        &mut self,
        gc: GCHandle<'gc>,
        action: DriverAction,
    ) -> StepResult;
    fn driver_native_action(&mut self, gc: GCHandle<'gc>) -> DriverTransition;
    fn driver_normalize_result(&mut self, gc: GCHandle<'gc>, result: StepResult) -> StepResult;
    fn driver_outcome<const STOP_AFTER_INSTRUCTION: bool>(
        &mut self,
        result: StepResult,
    ) -> DriverOutcome;
    fn driver_branch(&mut self, target: usize);
    /// The active segment's frames and native activations, bottom first, for profiler
    /// publication.
    fn driver_stack(&self) -> (&[StackFrame<'gc>], &[NativeActivation<'gc>]);
}

#[inline(always)]
pub(crate) fn drive_segment<'gc, const STOP_AFTER_INSTRUCTION: bool, T: DriverHost<'gc>>(
    host: &mut T,
    gc: GCHandle<'gc>,
) -> DriverOutcome {
    if !host.call_state().begin_driver_quantum(DRIVER_WORK_QUANTUM) {
        host.record_driver_stop();
        return DriverOutcome::HostFailure(crate::error::VmError::Execution(
            crate::error::ExecutionError::InternalError("engine turn identity exhausted".into()),
        ));
    }
    #[cfg(test)]
    let _driver_depth = ExecutionDriverDepthGuard::enter();
    let mut instruction_executed = false;
    let step_started_at_instruction = host.driver_next_action() == DriverAction::Instruction;
    let mut snapshot = false;
    let result = loop {
        // Check abort and stop-the-world before every action, including the step boundary.
        if let Some(reason) = host.driver_stop_reason() {
            snapshot = true;
            break match reason {
                DriverStop::Abort => DriverOutcome::HostFailure(crate::error::VmError::Execution(
                    crate::error::ExecutionError::Aborted("Requested by user/timeout".into()),
                )),
                DriverStop::Safepoint => DriverOutcome::SafepointRequested,
            };
        }
        if STOP_AFTER_INSTRUCTION
            && (instruction_executed || !step_started_at_instruction)
            && host.driver_next_action() == DriverAction::Instruction
        {
            break DriverOutcome::Runnable;
        }
        if !host.call_state().debit_driver_transition() {
            snapshot = true;
            break DriverOutcome::Runnable;
        }
        let (frames, natives) = host.driver_stack();
        profile::transition(frames, natives, dotnet_profiler::frame_address());

        let action = host.driver_next_action();
        if action == DriverAction::StartNativeCall
            && let Some((call, detail)) = host.call_state().start_native_call()
        {
            break DriverOutcome::NativeCall(call, detail);
        }
        let transition = if action == DriverAction::Native {
            match host.driver_native_action(gc) {
                DriverTransition::Step(step) => step,
                DriverTransition::Parked(ticket) => {
                    snapshot = true;
                    break DriverOutcome::Parked(ticket);
                }
            }
        } else {
            if action == DriverAction::Instruction {
                instruction_executed = true;
            }
            host.driver_action::<STOP_AFTER_INSTRUCTION>(gc, action)
        };
        let transition = host.driver_normalize_result(gc, transition);
        match transition {
            StepResult::Continue
            | StepResult::Exception
            | StepResult::InvocationQueued
            | StepResult::FramePushed
            | StepResult::NativeSuspended(_) => {}
            StepResult::Jump(target) => host.driver_branch(target),
            StepResult::Yield => {
                snapshot = true;
                break DriverOutcome::Runnable;
            }
            terminal @ (StepResult::Return | StepResult::MethodThrew(_) | StepResult::Error(_)) => {
                snapshot = true;
                break host.driver_outcome::<STOP_AFTER_INSTRUCTION>(terminal);
            }
        }
    };
    profile::leave_driver();
    if snapshot || !matches!(&result, DriverOutcome::Runnable) {
        host.record_driver_stop();
    }
    host.call_state().release_driver_quantum();
    result
}

impl<'gc> DriverHost<'gc> for ExecutionEngine<'gc> {
    #[inline(always)]
    fn call_state(&mut self) -> &mut CallState<'gc> {
        &mut self.stack.execution.call_state
    }

    #[inline(always)]
    fn driver_stack(&self) -> (&[StackFrame<'gc>], &[NativeActivation<'gc>]) {
        let execution = &self.stack.execution;
        (&execution.frame_stack.frames, &execution.call_state.native)
    }

    #[inline(always)]
    fn driver_stop_reason(&self) -> Option<DriverStop> {
        if self.stack.shared.is_abort_requested() {
            Some(DriverStop::Abort)
        } else if self.stack.check_gc_safe_point() {
            Some(DriverStop::Safepoint)
        } else {
            None
        }
    }

    fn record_driver_stop(&mut self) {
        *self.stack.shared.last_instructions.lock() = self.ring_buffer.clone();
    }

    #[inline(always)]
    fn driver_next_action(&self) -> DriverAction {
        self.next_driver_action()
    }

    #[inline(always)]
    fn driver_action<const STOP_AFTER_INSTRUCTION: bool>(
        &mut self,
        gc: GCHandle<'gc>,
        action: DriverAction,
    ) -> StepResult {
        if action == DriverAction::Instruction {
            if STOP_AFTER_INSTRUCTION {
                self.step_normal(gc)
            } else {
                self.run_instruction_burst(gc)
            }
        } else {
            self.ves_context(gc).execute_driver_action(action)
        }
    }

    fn driver_native_action(&mut self, gc: GCHandle<'gc>) -> DriverTransition {
        self.ves_context(gc).execute_native_action()
    }

    fn driver_normalize_result(&mut self, gc: GCHandle<'gc>, result: StepResult) -> StepResult {
        match &result {
            StepResult::Error(error) => match managed_exception_for(error) {
                Some((exception, message)) => self
                    .ves_context(gc)
                    .throw_by_name_with_message(exception, &message),
                None => result,
            },
            _ => result,
        }
    }

    fn driver_outcome<const STOP_AFTER_INSTRUCTION: bool>(
        &mut self,
        result: StepResult,
    ) -> DriverOutcome {
        // A bounded step historically drains failing native work before restoring a
        // finalizer's caller. Retirement already drains the finalizer, not its caller.
        if STOP_AFTER_INSTRUCTION
            && matches!(&result, StepResult::Error(_))
            && self.stack.parked_finalizer_caller.is_none()
        {
            self.cleanup_native_execution();
        }
        match self.finish_finalizer_segment(result) {
            StepResult::Continue | StepResult::Yield => DriverOutcome::Runnable,
            StepResult::Return => self
                .complete_driver_segment()
                .map_or_else(DriverOutcome::HostFailure, DriverOutcome::Completed),
            StepResult::MethodThrew(exception) => {
                DriverOutcome::UnhandledManagedException(exception)
            }
            StepResult::Error(error) => DriverOutcome::HostFailure(error),
            other => DriverOutcome::HostFailure(crate::error::VmError::Execution(
                crate::error::ExecutionError::InternalError(
                    format!("unconsumed driver transition at terminal boundary: {other:?}").into(),
                ),
            )),
        }
    }

    fn driver_branch(&mut self, target: usize) {
        self.stack.branch(target);
    }
}

#[cfg(test)]
impl<'gc> DriverHost<'gc> for crate::stack::VesContext<'_, 'gc> {
    #[inline(always)]
    fn call_state(&mut self) -> &mut CallState<'gc> {
        self.call_state
    }

    #[inline(always)]
    fn driver_stack(&self) -> (&[StackFrame<'gc>], &[NativeActivation<'gc>]) {
        (&self.frame_stack.frames, &self.call_state.native)
    }

    #[inline(always)]
    fn driver_stop_reason(&self) -> Option<DriverStop> {
        if self.shared.is_abort_requested() {
            Some(DriverStop::Abort)
        } else if self.shared.thread_manager.is_gc_stop_requested() {
            Some(DriverStop::Safepoint)
        } else {
            None
        }
    }

    #[inline(always)]
    fn driver_next_action(&self) -> DriverAction {
        self.next_driver_action()
    }

    #[inline(always)]
    fn driver_action<const STOP_AFTER_INSTRUCTION: bool>(
        &mut self,
        _gc: GCHandle<'gc>,
        action: DriverAction,
    ) -> StepResult {
        self.execute_driver_action(action)
    }

    fn driver_native_action(&mut self, _gc: GCHandle<'gc>) -> DriverTransition {
        self.execute_native_action()
    }

    fn driver_normalize_result(&mut self, _gc: GCHandle<'gc>, result: StepResult) -> StepResult {
        match &result {
            StepResult::Error(error) => match managed_exception_for(error) {
                Some((exception, message)) => self.throw_by_name_with_message(exception, &message),
                None => result,
            },
            _ => result,
        }
    }

    fn driver_outcome<const STOP_AFTER_INSTRUCTION: bool>(
        &mut self,
        result: StepResult,
    ) -> DriverOutcome {
        match result {
            StepResult::Return => DriverOutcome::Completed(None),
            StepResult::MethodThrew(exception) => {
                DriverOutcome::UnhandledManagedException(exception)
            }
            StepResult::Error(error) => DriverOutcome::HostFailure(error),
            StepResult::Yield => DriverOutcome::Runnable,
            other => DriverOutcome::HostFailure(crate::error::VmError::Execution(
                crate::error::ExecutionError::InternalError(
                    format!("unconsumed driver transition at terminal boundary: {other:?}").into(),
                ),
            )),
        }
    }

    fn driver_branch(&mut self, target: usize) {
        self.branch(target);
    }
}

#[cfg(feature = "bench-instrumentation")]
fn opcode_category_for(instr: &Instruction) -> OpcodeCategory {
    use OpcodeCategory::*;
    let name = format!("{:?}", instr);

    if name.starts_with("Add")
        || name.starts_with("Sub")
        || name.starts_with("Mul")
        || name.starts_with("Div")
        || name.starts_with("Rem")
        || name.starts_with("Neg")
        || name.starts_with("And")
        || name.starts_with("Or")
        || name.starts_with("Xor")
        || name.starts_with("Shift")
    {
        Arithmetic
    } else if name.starts_with("Call")
        || name.starts_with("Jump")
        || name.starts_with("NewObject")
        || name.starts_with("LoadFunction")
    {
        Calls
    } else if name.starts_with("Compare") {
        Comparisons
    } else if name.starts_with("Convert") {
        Conversions
    } else if name.starts_with("Throw") || name.starts_with("EndFinally") || name == "Rethrow" {
        Exceptions
    } else if name.starts_with("Branch") || name.starts_with("Leave") || name.starts_with("Return")
    {
        Flow
    } else if name.starts_with("LoadIndirect")
        || name.starts_with("StoreIndirect")
        || name.starts_with("Initialize")
        || name.starts_with("Copy")
        || name.starts_with("LoadToken")
        || name.starts_with("LoadLength")
        || name.starts_with("LocalMemory")
    {
        Memory
    } else if name.starts_with("LoadElement")
        || name.starts_with("StoreElement")
        || name.starts_with("LoadField")
        || name.starts_with("StoreField")
        || name.starts_with("LoadStaticField")
        || name.starts_with("StoreStaticField")
        || name.starts_with("NewArray")
        || name.starts_with("Box")
        || name.starts_with("Unbox")
        || name.starts_with("CastClass")
        || name.starts_with("IsInstance")
    {
        Objects
    } else if name.starts_with("LoadMethodPointer") || name.starts_with("LoadVirtualMethodPointer")
    {
        Reflection
    } else if name.starts_with("Load")
        || name.starts_with("Store")
        || name.starts_with("Duplicate")
        || name == "Pop"
        || name == "NoOperation"
    {
        Stack
    } else {
        Other
    }
}
