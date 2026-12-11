//! Execution engine and instruction dispatch.
//!
//! This module implements the main VM execution loop in [`ExecutionEngine`],
//! which orchestrates the fetch-decode-execute cycle. It also provides
//! the [`InstructionRegistry`] for looking up instruction handlers.
use crate::{
    StepResult,
    stack::{
        CallStack,
        context::{CallState, DriverAction},
        ops::*,
    },
    threading::ThreadManagerOps,
};
use dotnet_utils::gc::GCHandle;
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

pub mod registry;
pub mod ring_buffer;

pub struct InstructionRegistry;

impl InstructionRegistry {
    #[inline(always)]
    pub fn dispatch<'gc, T: VesOps<'gc>>(ctx: &mut T, instr: &Instruction) -> StepResult {
        registry::dispatch_monomorphic(ctx, instr)
    }
}

pub(crate) const DRIVER_WORK_QUANTUM: usize = 32;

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

    pub(crate) fn process_pending_finalizers(&mut self, gc: GCHandle<'gc>) -> StepResult {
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
        self.process_pending_finalizers_with_force(gc, force)
    }

    pub(crate) fn process_pending_finalizers_with_force(
        &mut self,
        gc: GCHandle<'gc>,
        _force: bool,
    ) -> StepResult {
        if self.stack.parked_finalizer_caller.is_some() {
            return StepResult::Continue;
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
                return StepResult::Continue;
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
                return StepResult::Error(error);
            }
        };
        let Some((instance, info, generics)) = prepared else {
            return StepResult::Continue;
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
        let result = self.ves_context(gc).entrypoint_frame(
            info,
            generics,
            vec![dotnet_value::StackValue::ObjectRef(instance)],
        );
        match result {
            Ok(()) => {
                self.stack
                    .execution
                    .frame_stack
                    .current_frame_mut()
                    .is_finalizer = true;
                StepResult::FramePushed
            }
            Err(error) => self.finish_finalizer_segment(StepResult::Error(error.into())),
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
        for frame in frames
            .frames
            .iter_mut()
            .chain(&mut frames.suspended_frames)
            .rev()
        {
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

    /// Execute a bounded interpreter step, including queued redirects and native progress.
    pub fn step(&mut self, gc: GCHandle<'gc>) -> StepResult {
        let result = drive_segment::<true, _>(self, gc);
        if matches!(result, StepResult::Error(_)) {
            self.cleanup_native_execution();
        }
        self.finish_finalizer_segment(result)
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

        // Synchronize original IP and stack height for suspension/retry logic (e.g. Yield)
        self.stack.execution.original_ip = ip;
        self.stack.execution.original_stack_height =
            self.stack.execution.evaluation_stack.top_of_stack();

        self.ring_buffer.push(ip, i.name());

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
            StepResult::Yield => ctx.park_yielded_sync_invocation(),
            StepResult::Exception => StepResult::Exception,
            StepResult::Return => {
                let res = ctx.handle_return();
                tracing::debug!("step_normal: handle_return result={:?}", res);
                res
            }
            _ => res,
        }
    }

    /// Run the engine until it needs to yield, returns from the entry point, or throws an unhandled exception.
    pub fn run(&mut self, gc: GCHandle<'gc>) -> StepResult {
        let result = drive_segment::<false, _>(self, gc);
        let result = if matches!(
            result,
            StepResult::Error(dotnet_types::error::VmError::TypeResolution(
                dotnet_types::error::TypeResolutionError::SynchronizedValueType
            ))
        ) {
            self.ves_context(gc).throw_by_name_with_message(
                "System.TypeLoadException",
                "Synchronized Method in Value Type.",
            )
        } else {
            result
        };
        self.finish_finalizer_segment(result)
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
/// executes one instruction per action. Both use the same stop, budget and outcome loop.
pub(crate) trait DriverHost<'gc> {
    fn call_state(&mut self) -> &mut CallState<'gc>;
    fn driver_stop_requested(&self) -> bool;
    fn record_driver_stop(&mut self) {}
    fn driver_next_action(&self) -> DriverAction;
    fn driver_action<const STOP_AFTER_INSTRUCTION: bool>(
        &mut self,
        gc: GCHandle<'gc>,
        action: DriverAction,
    ) -> StepResult;
    fn driver_branch(&mut self, target: usize);
}

#[inline(always)]
pub(crate) fn drive_segment<'gc, const STOP_AFTER_INSTRUCTION: bool, T: DriverHost<'gc>>(
    host: &mut T,
    gc: GCHandle<'gc>,
) -> StepResult {
    if !host.call_state().begin_driver_quantum(DRIVER_WORK_QUANTUM) {
        return StepResult::internal_error("engine turn identity exhausted");
    }
    #[cfg(test)]
    let _driver_depth = ExecutionDriverDepthGuard::enter();
    let result = loop {
        // Read abort and GC stop before any managed or native action. A host may run a
        // bounded instruction burst, but cannot batch a transition of another kind.
        if host.driver_stop_requested() || !host.call_state().debit_driver_transition() {
            break StepResult::Yield;
        }
        let action = host.driver_next_action();
        let result = host.driver_action::<STOP_AFTER_INSTRUCTION>(gc, action);
        if !STOP_AFTER_INSTRUCTION && matches!(result, StepResult::Continue) {
            continue;
        }
        if STOP_AFTER_INSTRUCTION
            && action == DriverAction::Instruction
            && result != StepResult::InvocationQueued
        {
            break result;
        }
        match result {
            StepResult::Continue
            | StepResult::Exception
            | StepResult::InvocationQueued
            | StepResult::FramePushed
            | StepResult::NativeSuspended(_) => {
                if STOP_AFTER_INSTRUCTION && host.driver_next_action() == DriverAction::Instruction
                {
                    break result;
                }
            }
            StepResult::Jump(target) => host.driver_branch(target),
            other => break other,
        }
    };
    if matches!(
        result,
        StepResult::Yield | StepResult::Return | StepResult::Error(_)
    ) {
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
    fn driver_stop_requested(&self) -> bool {
        self.stack.shared.is_abort_requested() || self.stack.check_gc_safe_point()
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

    fn driver_branch(&mut self, target: usize) {
        self.stack.branch(target);
    }
}

impl<'gc> DriverHost<'gc> for crate::stack::VesContext<'_, 'gc> {
    #[inline(always)]
    fn call_state(&mut self) -> &mut CallState<'gc> {
        self.call_state
    }

    #[inline(always)]
    fn driver_stop_requested(&self) -> bool {
        self.shared.is_abort_requested() || self.shared.thread_manager.is_gc_stop_requested()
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
