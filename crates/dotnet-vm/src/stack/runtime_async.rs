//! Runtime-async methods (draft ECMA-335 I.8.4.5; `docs/plans/40-runtime-async.md`).
//!
//! The IL of a method that carries `MethodImplAttributes.Async` returns the result of the task
//! that its signature names. A call runs that IL at once, as an ordinary callee of its caller, and
//! the frame records who receives what it produces ([`AsyncEntry::Body`]). What a method builder
//! would do for the caller is left to the VM: the frame records the thread's contexts too, and they
//! are restored when the body ends.
//!
//! - A runtime-async caller that awaits the task at once has no use for it. The body returns to
//!   the `Await` call and an exception goes on into the caller
//!   ([`AsyncInvocation::Direct`], `docs/plans/42-direct-async-calls.md`).
//! - Any other caller needs the task ([`AsyncInvocation::Task`],
//!   `docs/plans/43-deferred-activation.md`). When the body returns, throws or suspends, its frame
//!   is replaced by a call to a method of `DotnetRs.RuntimeAsync` that returns a task in that state
//!   to the body's own destination ([`OwedTask`]). Only the one for a suspension creates an
//!   activation.
//!
//! `RuntimeAsync.Suspend` turns the `AsyncHelpers` frame that called it, the method below and that
//! method's direct callers back into values. Each caller gets an object of its own, which the object
//! of the method it awaits refers to. The innermost goes to a new activation if the outermost
//! method owed a task, or else is what the method that called `Resume` returns. The callers
//! continue one at a time: when `Resume` has run a method to its end, its result and its caller make
//! the next invocation, and `Resume` on that rebuilds the caller's frame after its `Await` call. In
//! between, managed code decides which thread and context the caller continues on.
//!
//! Frames are saved as values, not moved, so their homes are released with them and allocated
//! again on the resuming thread; no address into a frame survives.
use super::call_ops_impl::FrameEntry;
use crate::{
    MethodInfo, ResolutionContext, StepResult,
    stack::{
        context::VesContext,
        context_ops::read_thread_reference,
        ops::{
            ArgumentOps, EvalStackOps, ExceptionOps, LoaderOps, LocalOps, RawMemoryOps,
            RuntimeAsyncOps,
        },
    },
};
use dotnet_exceptions::trace::{self, TraceFrame};
use dotnet_types::{
    TypeDescription, WellKnown,
    error::TypeResolutionError,
    generics::{GenericArgs, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    layout::{LayoutManager, Scalar},
    object::{HeapStorage, Object, ObjectRef, OpaqueState},
    pointer::{ManagedPtr, PointerOrigin},
    storage::FieldStorage,
};
use dotnet_vm_data::{
    AsyncBody, AsyncEntry, AsyncReceiver, AsyncReturn, AwaitSite, ContinueOn, FrameAddress,
    FrameReturnDestination, StackFrame, ThreadContexts, exceptions::ExceptionState,
    stack::SynchronizedEntryState,
};
use dotnetdll::prelude::{BaseType, MethodMemberIndex, MethodType, ParameterType, TypeSource};
use std::sync::Arc;

/// What the [`OpaqueState`] of a runtime-async invocation holds beside its values. The constants
/// name the values that come before those of the frames.
enum AsyncRecord {
    /// The innermost method of a suspended chain and, above it, the `AsyncHelpers` member that
    /// called `Suspend`. It can run when the operation in [`Self::AWAITING`] has completed.
    Awaiting { frames: Box<[SavedFrame; 2]> },
    /// A suspended method that called another one directly. It can run when that one has
    /// finished, as part of a `Returned` or `Threw`.
    AwaitingCallee { frame: Box<SavedFrame> },
    /// A method in [`Self::READY`] whose callee has returned. The value the callee returned
    /// follows, unless it returns none.
    Returned,
    /// A method in [`Self::READY`] whose callee ended with the exception that follows.
    Threw,
}

impl AsyncRecord {
    /// In an `Awaiting` or `AwaitingCallee`: the `AwaitingCallee` that awaits this method, or
    /// null if a task receives its result.
    const CALLER: usize = 0;

    /// In an `Awaiting`: the `DotnetRs.Awaiting` it waits for.
    const AWAITING: usize = 1;
    const AWAITING_FRAMES: usize = 2;

    /// In an `AwaitingCallee`: the contexts the method had when it called.
    const EXECUTION: usize = 1;
    const SYNCHRONIZATION: usize = 2;
    /// In an `AwaitingCallee`: the `DotnetRs.SchedulerReturn` if it ran on a task scheduler of
    /// its own, or null.
    const SCHEDULER: usize = 3;
    const AWAITING_CALLEE_FRAME: usize = 4;

    /// In a `Returned` or `Threw`: the `AwaitingCallee` that can run now.
    const READY: usize = 0;
    const OUTCOME: usize = 1;
}

/// A detached frame. Its values are `arguments` arguments, then `locals` locals, then
/// `operands` evaluation-stack entries, lowest first.
struct SavedFrame {
    method: MethodInfo<'static>,
    generics: GenericLookup,
    /// The instruction to run next. For a frame below the topmost this is the call it is
    /// waiting on, which the callee's return steps past.
    ip: usize,
    arguments: usize,
    locals: usize,
    operands: usize,
}

/// How the invocation of a runtime-async method runs.
#[derive(Clone, Copy)]
pub(super) enum AsyncInvocation {
    /// The caller awaits the task at once: the body returns to the `Await` call of this site.
    Direct(AwaitSite),
    /// Something may see the task, so it is made when the body ends or suspends.
    Task,
}

/// The task that the return destination of a body with [`AsyncReceiver::Task`] expects. The
/// method that makes it takes the place of the body's frame.
struct OwedTask {
    returns: AsyncReturn,
    /// The `T` of a `Task<T>` or `ValueTask<T>`, as the method arguments of that method.
    result: GenericLookup,
    /// The first evaluation-stack slot of the body's frame.
    argument_base: crate::StackSlotIndex,
    destination: FrameReturnDestination,
}

/// The state of an [`OwedTask`].
enum TaskOutcome<'gc> {
    /// The body returned `value`, unless it returns none.
    Completed {
        value: Option<StackValue<'gc>>,
        /// The contexts of the call, if the thread now has others.
        restore: Option<ThreadContexts<'gc>>,
    },
    Faulted {
        exception: ObjectRef<'gc>,
        contexts: ThreadContexts<'gc>,
    },
    /// `suspended` is what an activation needs to go on with the body.
    Suspended {
        suspended: ObjectRef<'gc>,
        contexts: ThreadContexts<'gc>,
    },
}

/// The frames of a suspending method and its direct callers, turned into objects.
struct DetachedChain<'gc> {
    /// The `Awaiting` of the innermost method.
    suspended: ObjectRef<'gc>,
    /// What the outermost method owes and the contexts of its call, unless `Resume` ran it.
    owed: Option<(OwedTask, ThreadContexts<'gc>)>,
}

#[cfg(test)]
thread_local! {
    /// `Type.Method` of each body this thread ran directly, in call order.
    pub(crate) static DIRECT_ASYNC_CALLS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// The same for each body that ran for a caller that needs a task.
    pub(crate) static DEFERRED_ASYNC_CALLS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Where a detached frame goes on.
enum SavedAt {
    /// After the call it is at, whose result is on its stack.
    AfterCall,
    /// At that call, which has yet to deliver its result.
    Call,
}

/// Why `RuntimeAsync.Suspend` refuses to detach the frames above it.
enum SuspendRejection {
    /// The caller's caller is not a runtime-async method.
    OutsideAsyncMethod,
    /// A frame to detach holds state that cannot be saved as values: it is inside a handler or
    /// filter, or holds a monitor.
    FrameNotSuspendable,
}

/// The fields of CoreLib's `Thread` that hold the current contexts.
pub(crate) const EXECUTION_CONTEXT_FIELD: &str = "_executionContext";
pub(crate) const SYNCHRONIZATION_CONTEXT_FIELD: &str = "_synchronizationContext";
/// The field of CoreLib's `ExecutionContext` that says its flow is suppressed.
pub(crate) const FLOW_SUPPRESSED_FIELD: &str = "m_isFlowSuppressed";

/// Whether the flow of an `ExecutionContext`, null for the default one, is suppressed.
fn suppresses_flow(context: ObjectRef<'_>) -> bool {
    context.0.is_some()
        && context.as_object(|object| {
            object
                .instance_storage
                .field::<u8>(object.description, FLOW_SUPPRESSED_FIELD)
                .expect("System.Threading.ExecutionContext field")
                .read()
                != 0
        })
}

/// The last two arguments of the `RuntimeAsync` methods that restore contexts.
fn context_arguments(contexts: ThreadContexts<'_>) -> [StackValue<'_>; 2] {
    [
        StackValue::ObjectRef(contexts.execution),
        StackValue::ObjectRef(contexts.synchronization),
    ]
}

/// What `value` becomes when its frame is detached. A managed pointer, a typed reference and a
/// byref-like struct can name a frame home, which is released with the frame, or an object the
/// resuming thread must not reach through an interior pointer; each becomes its zero value.
/// `localloc` memory is released with the frame, as it is lost on CoreCLR, so a span over it is
/// zeroed by the same rule.
fn value_across_suspension(value: StackValue<'_>) -> StackValue<'_> {
    match value {
        StackValue::ManagedPtr(_) => StackValue::ManagedPtr(ManagedPtr::null().into()),
        StackValue::TypedRef(_) => StackValue::UninitializedTypedRef,
        StackValue::ValueType(object) if object.instance_storage.layout().has_ref_fields => {
            let layout = object.instance_storage.layout().clone();
            let zeroed = vec![0; layout.total_size];
            StackValue::ValueType(Box::new(Object::new(
                object.description,
                object.generics.clone(),
                FieldStorage::new(layout, zeroed),
            )))
        }
        other => other,
    }
}

/// The `DotnetRs.RuntimeAsync` methods the VM calls.
pub(crate) struct RuntimeAsyncMethods {
    leave: MethodDescription,
    leave_void: MethodDescription,
    task: TaskMethods,
    task_of: TaskMethods,
    value_task: TaskMethods,
    value_task_of: TaskMethods,
}

/// The methods that make a task of one [`AsyncReturn`], one for each [`TaskOutcome`].
struct TaskMethods {
    completed: MethodDescription,
    /// `completed` with contexts to restore first.
    completed_restoring: MethodDescription,
    faulted: MethodDescription,
    activate: MethodDescription,
}

impl RuntimeAsyncMethods {
    fn find(loader: &dotnet_assemblies::AssemblyLoader) -> Result<Self, crate::error::VmError> {
        let missing = |what: &str| {
            crate::error::VmError::from(TypeResolutionError::TypeNotFound(
                format!("DotnetRs.RuntimeAsync: {what}").into(),
            ))
        };
        let support = loader.get_assembly(dotnet_assemblies::SUPPORT_ASSEMBLY)?;
        let (index, _) = support
            .definition()
            .enumerate_type_definitions()
            .find(|(_, ty)| ty.type_name() == "DotnetRs.RuntimeAsync")
            .ok_or_else(|| missing("type"))?;
        let ty = TypeDescription::new(support, index);
        let method = |name: &str, parameters: usize| {
            ty.definition()
                .methods
                .iter()
                .enumerate()
                .filter(|(_, method)| method.name == name)
                .map(|(index, _)| {
                    MethodDescription::new(
                        ty,
                        GenericLookup::default(),
                        MethodMemberIndex::Method(index),
                    )
                })
                .find(|method| method.signature().parameters.len() == parameters)
                .ok_or_else(|| missing(name))
        };
        let task_methods = |kind: &str, results: usize| {
            let completed = format!("Completed{kind}");
            Ok::<_, crate::error::VmError>(TaskMethods {
                completed: method(&completed, results)?,
                completed_restoring: method(&completed, results + 2)?,
                faulted: method(&format!("Faulted{kind}"), 3)?,
                activate: method(&format!("Activate{kind}"), 3)?,
            })
        };
        Ok(Self {
            leave: method("Leave", 3)?,
            leave_void: method("LeaveVoid", 2)?,
            task: task_methods("Task", 0)?,
            task_of: task_methods("TaskOf", 1)?,
            value_task: task_methods("ValueTask", 0)?,
            value_task_of: task_methods("ValueTaskOf", 1)?,
        })
    }

    fn for_task(&self, returns: AsyncReturn, outcome: &TaskOutcome<'_>) -> MethodDescription {
        let methods = match returns {
            AsyncReturn::Task => &self.task,
            AsyncReturn::TaskOf => &self.task_of,
            AsyncReturn::ValueTask => &self.value_task,
            AsyncReturn::ValueTaskOf => &self.value_task_of,
        };
        match outcome {
            TaskOutcome::Completed { restore: None, .. } => &methods.completed,
            TaskOutcome::Completed {
                restore: Some(_), ..
            } => &methods.completed_restoring,
            TaskOutcome::Faulted { .. } => &methods.faulted,
            TaskOutcome::Suspended { .. } => &methods.activate,
        }
        .clone()
    }
}

impl<'a, 'gc> VesContext<'a, 'gc> {
    fn runtime_async_methods(&self) -> Result<&RuntimeAsyncMethods, crate::error::VmError> {
        if let Some(methods) = self.shared.runtime_async_methods.get() {
            return Ok(methods);
        }
        let methods = RuntimeAsyncMethods::find(&self.shared.loader)?;
        Ok(self.shared.runtime_async_methods.get_or_init(|| methods))
    }

    /// The method arguments of `Leave` and of the [`TaskMethods`] for `method`: the `T` of the
    /// `Task<T>` or `ValueTask<T>` it declares, in the invocation's generic context.
    fn result_generics(
        &self,
        method: &MethodInfo<'static>,
        generic_inst: &GenericLookup,
    ) -> Result<GenericLookup, crate::error::VmError> {
        let Some(ParameterType::Value(MethodType::Base(base))) = &method.signature.return_type.1
        else {
            return Ok(GenericLookup::default());
        };
        let BaseType::Type {
            source: TypeSource::Generic { parameters, .. },
            ..
        } = &**base
        else {
            return Ok(GenericLookup::default());
        };
        let resolution_context = ResolutionContext {
            generics: generic_inst,
            state: self.shared.resolution_shared(),
            resolution: method.source.resolution(),
            type_owner: None,
            method_owner: None,
        };
        let result = resolution_context.make_concrete(&parameters[0])?;
        Ok(GenericLookup::from_arcs(
            GenericArgs::EMPTY,
            vec![result].into(),
        ))
    }

    /// Decides how to run the invocation of a runtime-async method with this `body`. Only the
    /// caller's next instruction may receive the task, so the invocation must be a call made by
    /// the instruction the current frame is at, and that must be an await site for the type the
    /// method returns. An override can return `Task<T>` where the site expects `Task`.
    pub(super) fn async_invocation(
        &self,
        body: &AsyncBody,
        return_destination: FrameReturnDestination,
        entry: FrameEntry,
    ) -> AsyncInvocation {
        let site = || {
            if entry != FrameEntry::Call {
                return None;
            }
            let FrameReturnDestination::Caller {
                address,
                instruction,
                ..
            } = return_destination
            else {
                return None;
            };
            let caller = self.frame_stack.frames.last()?;
            let calls_from_here = address
                == FrameAddress {
                    segment: caller.segment,
                    frame: caller.identity,
                }
                && instruction == caller.state.ip;
            caller
                .state
                .info_handle
                .async_body
                .as_ref()
                .filter(|_| calls_from_here)?
                .await_site_at(instruction)
                .filter(|site| site.expects == body.returns)
        };
        match site() {
            Some(site) => AsyncInvocation::Direct(*site),
            None => AsyncInvocation::Task,
        }
    }

    /// Records in the frame just installed who receives what the body produces, and the contexts
    /// to give back. A direct body returns to the `Await` call, which is where its caller now is.
    pub(super) fn enter_async_body(&mut self, invocation: AsyncInvocation) {
        let contexts = self.thread_contexts();
        #[cfg(test)]
        match invocation {
            AsyncInvocation::Direct(_) => &DIRECT_ASYNC_CALLS,
            AsyncInvocation::Task => &DEFERRED_ASYNC_CALLS,
        }
        .with(|calls| {
            let method = &self.frame_stack.current_frame().state.info_handle.source;
            calls.borrow_mut().push(format!(
                "{}.{}",
                method.parent.definition().name,
                method.method().name
            ));
        });
        let receiver = match invocation {
            AsyncInvocation::Direct(site) => {
                let [.., caller, frame] = self.frame_stack.frames.as_mut_slice() else {
                    unreachable!("a direct async call has a caller");
                };
                caller.state.ip = site.awaited;
                if let Some(FrameReturnDestination::Caller { instruction, .. }) =
                    &mut frame.return_destination
                {
                    *instruction = site.awaited;
                }
                AsyncReceiver::Caller(contexts)
            }
            AsyncInvocation::Task => AsyncReceiver::Task(contexts),
        };
        self.frame_stack.current_frame_mut().async_entry = AsyncEntry::Body(Box::new(receiver));
    }

    /// The current thread's contexts. A thread whose `Thread` object nothing has asked for yet
    /// has the default ones.
    pub(super) fn thread_contexts(&self) -> ThreadContexts<'gc> {
        match self.local.managed_threads.current() {
            Some(thread) => ThreadContexts {
                execution: read_thread_reference(thread, EXECUTION_CONTEXT_FIELD),
                synchronization: read_thread_reference(thread, SYNCHRONIZATION_CONTEXT_FIELD),
            },
            None => ThreadContexts {
                execution: ObjectRef(None),
                synchronization: ObjectRef(None),
            },
        }
    }

    /// Ends the current frame, a directly called body about to return, by a call to
    /// `RuntimeAsync.Leave`, which makes `contexts` current and returns the body's result to
    /// the frame's own destination.
    pub(super) fn return_through_context_restore(
        &mut self,
        contexts: ThreadContexts<'gc>,
    ) -> StepResult {
        let frame = self.frame_stack.current_frame();
        let method = frame.state.info_handle.clone();
        let generics = frame.generic_inst.clone();
        let methods = dotnet_vm_ops::vm_try!(self.runtime_async_methods());
        let (leave, generics, result) = if method.body_returns_value() {
            let leave = methods.leave.clone();
            let generics = dotnet_vm_ops::vm_try!(self.result_generics(&method, &generics));
            (leave, generics, Some(self.pop()))
        } else {
            (methods.leave_void.clone(), GenericLookup::default(), None)
        };
        let leave = dotnet_vm_ops::vm_try!(self.method_info_for_dispatch(leave, &generics));

        let frame = self.frame_stack.pop().expect("the returning frame");
        self.trace_method_exit_for_frame(&frame);
        self.clear_evaluation_stack_from(frame.base.arguments);
        let destination = frame
            .return_destination
            .expect("return_frame checked the destination");
        for value in result.into_iter().chain(context_arguments(contexts)) {
            self.push(value);
        }
        dotnet_vm_ops::vm_try!(self.install_invocation_frame(
            leave,
            generics,
            frame.base.arguments,
            destination,
            FrameEntry::Call,
        ));
        StepResult::FramePushed
    }

    /// Calls `RuntimeAsync.LeaveVoid` on behalf of an unwind that has removed a directly called
    /// body. The unwind goes on in the current frame when the call returns.
    pub(super) fn restore_contexts_for_unwind(
        &mut self,
        contexts: ThreadContexts<'gc>,
    ) -> Result<(), crate::error::VmError> {
        let leave = self.runtime_async_methods()?.leave_void.clone();
        let generics = GenericLookup::default();
        let leave = self.method_info_for_dispatch(leave, &generics)?;
        let frame = self.frame_stack.current_frame();
        let caller = FrameAddress {
            segment: frame.segment,
            frame: frame.identity,
        };
        let argument_base = self.evaluation_stack.top_of_stack();
        for value in context_arguments(contexts) {
            self.push(value);
        }
        self.install_invocation_frame(
            leave,
            generics,
            argument_base,
            FrameReturnDestination::Unwind { caller },
            FrameEntry::Call,
        )
    }

    /// What `frame`, a body whose receiver is a task, owes.
    fn owed_task(&self, frame: &StackFrame<'gc>) -> Result<OwedTask, crate::error::VmError> {
        let method = &frame.state.info_handle;
        let (Some(body), Some(destination)) = (&method.async_body, frame.return_destination) else {
            return Err(crate::error::ExecutionError::InternalError(
                "a task is owed by a frame that is no runtime-async body or returns nowhere".into(),
            )
            .into());
        };
        Ok(OwedTask {
            returns: body.returns,
            result: self.result_generics(method, &frame.generic_inst)?,
            argument_base: frame.base.arguments,
            destination,
        })
    }

    /// Calls the method that makes `task`. The frame that owed it has been removed, and the call
    /// returns to that frame's destination.
    fn deliver_task(
        &mut self,
        task: OwedTask,
        outcome: TaskOutcome<'gc>,
    ) -> Result<(), crate::error::VmError> {
        let method = self
            .runtime_async_methods()?
            .for_task(task.returns, &outcome);
        let method = self.method_info_for_dispatch(method, &task.result)?;
        let (value, contexts) = match outcome {
            TaskOutcome::Completed { value, restore } => (value, restore),
            TaskOutcome::Faulted {
                exception: object,
                contexts,
            }
            | TaskOutcome::Suspended {
                suspended: object,
                contexts,
            } => (Some(StackValue::ObjectRef(object)), Some(contexts)),
        };
        if let Some(value) = value {
            self.push(value);
        }
        for context in contexts.into_iter().flat_map(context_arguments) {
            self.push(context);
        }
        self.install_invocation_frame(
            method,
            task.result,
            task.argument_base,
            task.destination,
            FrameEntry::Call,
        )
    }

    /// Ends the current frame, a body about to return whose receiver is a task, by a call that
    /// returns the completed task. `contexts` are those of the call.
    pub(super) fn return_task(&mut self, contexts: ThreadContexts<'gc>) -> StepResult {
        let frame = self.frame_stack.current_frame();
        let returns_value = frame.state.info_handle.body_returns_value();
        let task = dotnet_vm_ops::vm_try!(self.owed_task(frame));
        let outcome = TaskOutcome::Completed {
            value: returns_value.then(|| self.pop()),
            restore: (self.thread_contexts() != contexts).then_some(contexts),
        };
        self.remove_body();
        dotnet_vm_ops::vm_try!(self.deliver_task(task, outcome));
        StepResult::FramePushed
    }

    /// The same for a body that `exception` ended, once its handlers have run and native work it
    /// started is retired. Native work of the frame below stays: it may be what the task goes to.
    pub(super) fn fault_task(
        &mut self,
        exception: ObjectRef<'gc>,
    ) -> Result<(), crate::error::VmError> {
        let frame = self.frame_stack.current_frame();
        let contexts = match &frame.async_entry {
            AsyncEntry::Body(receiver) => match **receiver {
                AsyncReceiver::Task(contexts) => Some(contexts),
                AsyncReceiver::Caller(_) | AsyncReceiver::SuspendedCaller(_) => None,
            },
            AsyncEntry::None => None,
        };
        let Some(contexts) = contexts else {
            return Err(crate::error::ExecutionError::InternalError(
                "an exception ended in a frame that owes no task".into(),
            )
            .into());
        };
        let task = self.owed_task(frame)?;
        self.remove_body();
        self.deliver_task(
            task,
            TaskOutcome::Faulted {
                exception,
                contexts,
            },
        )
    }

    /// Removes the current frame, a body that has ended.
    fn remove_body(&mut self) {
        let frame = self.frame_stack.pop().expect("a body that ended");
        self.trace_method_exit_for_frame(&frame);
        self.clear_evaluation_stack_from(frame.base.arguments);
    }

    /// Allocates an invocation. A suspension always makes a new one, because the object that
    /// `Resume` emptied may belong to another thread's arena.
    fn new_invocation(
        &mut self,
        record: AsyncRecord,
        values: Vec<StackValue<'gc>>,
    ) -> ObjectRef<'gc> {
        let holder = ObjectRef::new(
            self.gc,
            HeapStorage::Opaque(Some(Box::new(OpaqueState {
                values,
                record: Arc::new(record),
            }))),
        );
        self.register_new_object(&holder);
        holder
    }

    /// The invocation of `caller`, whose directly called method has returned `value`.
    pub(super) fn returned_to_suspended_caller(
        &mut self,
        caller: ObjectRef<'gc>,
        value: Option<StackValue<'gc>>,
    ) -> ObjectRef<'gc> {
        let values = std::iter::once(StackValue::ObjectRef(caller))
            .chain(value)
            .collect();
        self.new_invocation(AsyncRecord::Returned, values)
    }

    /// Makes the current frame, which called `Resume`, return `invocation` in place of running the
    /// rest of its IL. Its operands at that call are dropped.
    fn return_from_resumer(&mut self, invocation: ObjectRef<'gc>) -> StepResult {
        let resumer = self.frame_stack.current_frame_mut();
        let operand_base = resumer.base.stack;
        resumer.stack_height = crate::StackSlotIndex::new(0);
        self.clear_evaluation_stack_from(operand_base);
        self.push(StackValue::ObjectRef(invocation));
        StepResult::Return
    }

    /// Runs what `invocation` holds as frames above the current one.
    fn resume_invocation(
        &mut self,
        invocation: ObjectRef<'gc>,
    ) -> Result<StepResult, crate::error::VmError> {
        let invalid = |what: &str| {
            crate::error::VmError::from(crate::error::ExecutionError::InternalError(
                format!("RuntimeAsync.Resume: {what}").into(),
            ))
        };
        let take = |holder: ObjectRef<'gc>, gc| {
            holder
                .take_opaque(gc)
                .map(|state| (state.values, state.record))
                .ok_or_else(|| invalid("the object holds no invocation"))
        };
        let (values, record) = take(invocation, self.gc)?;
        let outcome = match record.downcast_ref::<AsyncRecord>() {
            Some(AsyncRecord::Awaiting { frames }) => {
                self.reinstall_frames(&**frames, values, AsyncRecord::AWAITING_FRAMES)?;
                return Ok(StepResult::FramePushed);
            }
            Some(AsyncRecord::AwaitingCallee { .. }) => {
                return Err(invalid("the method waits for one it called"));
            }
            Some(outcome @ (AsyncRecord::Returned | AsyncRecord::Threw)) => outcome,
            None => return Err(invalid("the object holds state of another kind")),
        };

        let (caller_values, caller) = take(values[AsyncRecord::READY].as_object_ref(), self.gc)?;
        let Some(AsyncRecord::AwaitingCallee { frame }) = caller.downcast_ref::<AsyncRecord>()
        else {
            return Err(invalid("the caller does not wait for a callee"));
        };
        self.reinstall_frames(
            std::slice::from_ref(&**frame),
            caller_values,
            AsyncRecord::AWAITING_CALLEE_FRAME,
        )?;
        let delivered = values.into_iter().nth(AsyncRecord::OUTCOME);
        Ok(match (outcome, delivered) {
            // The caller is at the `Await` call that it gets the exception from.
            (AsyncRecord::Threw, Some(exception)) => {
                self.throw_continuing(exception.as_object_ref())
            }
            (_, value) => {
                if let Some(value) = value {
                    self.push(value);
                }
                self.frame_stack.current_frame_mut().state.ip += 1;
                StepResult::FramePushed
            }
        })
    }

    /// Rebuilds `frames`, detached from one runtime-async method and the `AsyncHelpers` member it
    /// called, above the current frame, lowest first. Their values start at `first_value`. Each
    /// frame is installed as a call from the one below it, so its return is an ordinary return.
    fn reinstall_frames(
        &mut self,
        frames: &[SavedFrame],
        values: Vec<StackValue<'gc>>,
        first_value: usize,
    ) -> Result<(), crate::error::VmError> {
        let caller = values[AsyncRecord::CALLER].as_object_ref();
        let mut values = values.into_iter().skip(first_value);
        let mut next = move || {
            values.next().ok_or_else(|| {
                crate::error::VmError::from(crate::error::ExecutionError::InternalError(
                    "a suspended invocation holds fewer values than its frames name".into(),
                ))
            })
        };
        for (position, frame) in frames.iter().enumerate() {
            let argument_base = self.evaluation_stack.top_of_stack();
            for _ in 0..frame.arguments {
                self.push(next()?);
            }
            // The lowest frame returns to the `Resume` call; each other frame to the call
            // instruction its caller was saved at.
            let destination = if position == 0 {
                self.redirect_destination_for_count(frame.arguments)?
            } else {
                self.invocation_destination_for_count(frame.arguments)?
            };
            self.install_invocation_frame(
                frame.method.clone(),
                frame.generics.clone(),
                argument_base,
                destination,
                FrameEntry::Resumed,
            )?;
            for index in 0..frame.locals {
                self.set_local(crate::LocalIndex::new(index), next()?)?;
            }
            for _ in 0..frame.operands {
                self.push(next()?);
            }
            let installed = self.frame_stack.current_frame_mut();
            installed.state.ip = frame.ip;
            if position == 0 && caller.0.is_some() {
                installed.async_entry =
                    AsyncEntry::Body(Box::new(AsyncReceiver::SuspendedCaller(caller)));
            }
        }
        Ok(())
    }

    /// Removes the current frame and returns what it takes to rebuild it, with the values in the
    /// order that [`SavedFrame`] describes and the entry it had.
    fn detach_frame(&mut self, at: SavedAt) -> (SavedFrame, Vec<StackValue<'gc>>, AsyncEntry<'gc>) {
        let frame = self.frame_stack.current_frame();
        let method = frame.state.info_handle.clone();
        let arguments = method.signature.instance as usize + method.signature.parameters.len();
        let locals = method.locals.len();
        let operands = frame.stack_height.as_usize();
        let operand_base = frame.base.stack;
        let ip = match at {
            SavedAt::AfterCall => frame.state.ip + 1,
            SavedAt::Call => frame.state.ip,
        };

        let mut values = Vec::with_capacity(arguments + locals + operands);
        for index in 0..arguments {
            values.push(value_across_suspension(
                self.get_argument(crate::ArgumentIndex::new(index)),
            ));
        }
        for index in 0..locals {
            let value = self.get_local(crate::LocalIndex::new(index));
            let pinned = self.frame_stack.current_frame().pinned_locals[index];
            // A pinned local stops pinning when its frame goes.
            values.push(if pinned {
                StackValue::null()
            } else {
                value_across_suspension(value)
            });
        }
        for index in 0..operands {
            values.push(value_across_suspension(
                self.evaluation_stack.get_slot(operand_base + index),
            ));
        }

        let mut frame = self
            .frame_stack
            .pop()
            .expect("suspension_base found the frame");
        self.trace_method_exit_for_frame(&frame);
        self.clear_evaluation_stack_from(frame.base.arguments);
        let saved = SavedFrame {
            method,
            generics: frame.generic_inst.clone(),
            ip,
            arguments,
            locals,
            operands,
        };
        (saved, values, std::mem::take(&mut frame.async_entry))
    }

    /// Checks that the frames of the suspending method can be detached: its `AsyncHelpers` frame,
    /// its own and those of its direct callers down to a body that owes a task or that `Resume`
    /// runs. Returns the depth the frame stack has without them.
    fn suspension_base(&self) -> Result<usize, SuspendRejection> {
        let frames = &self.frame_stack.frames;
        // The topmost frame is the `AsyncHelpers` member. A body that was called directly has its
        // caller below it, which is again a runtime-async body.
        let Some(base) = frames.len().checked_sub(2).and_then(|innermost| {
            (0..=innermost).rev().find(|&index| {
                !matches!(&frames[index].async_entry, AsyncEntry::Body(receiver)
                    if matches!(**receiver, AsyncReceiver::Caller(_)))
            })
        }) else {
            return Err(SuspendRejection::OutsideAsyncMethod);
        };
        let body = &frames[base];
        let owes_task = matches!(&body.async_entry, AsyncEntry::Body(receiver)
            if matches!(**receiver, AsyncReceiver::Task(_)));
        // The method that called `Resume` returns what is suspended.
        let resumed = || {
            base.checked_sub(1).is_some_and(|below| {
                let resumer = &frames[below];
                resumer.state.info_handle.body_returns_value()
                    && matches!(
                        body.return_destination,
                        Some(FrameReturnDestination::Caller { address, .. })
                            if address == FrameAddress {
                                segment: resumer.segment,
                                frame: resumer.identity,
                            }
                    )
            })
        };
        if body.state.info_handle.async_body.is_none()
            || !(owes_task || resumed())
            // Native work started by a frame to detach would outlive it.
            || self.call_state.native.iter().any(|work| work.caller_depth > base)
        {
            return Err(SuspendRejection::OutsideAsyncMethod);
        }

        let in_handler = |frame_index: usize| frame_index >= base;
        let handler_running = match &*self.exception_mode {
            ExceptionState::Filtering(filter) => in_handler(filter.handler.frame_index),
            ExceptionState::Unwinding(unwind) | ExceptionState::ExecutingHandler(unwind) => {
                in_handler(unwind.cursor.frame_index)
            }
            ExceptionState::None | ExceptionState::Throwing(..) | ExceptionState::Searching(_) => {
                false
            }
        } || self
            .handler_unwinds
            .iter()
            .any(|saved| in_handler(saved.step.frame_index()));
        let holds_unsaved_state = |frame: &StackFrame<'gc>| {
            !frame.exception_stack.is_empty()
                || frame.constructor_result.is_some()
                || frame.is_finalizer
                || !matches!(frame.sync_entry, SynchronizedEntryState::NotEntered)
        };
        if handler_running || frames[base..].iter().any(holds_unsaved_state) {
            return Err(SuspendRejection::FrameNotSuspendable);
        }
        Ok(base)
    }

    /// Turns the frames from `base` up, which [`Self::suspension_base`] checked, into objects. The
    /// innermost method waits for `awaiting`.
    fn detach_chain(
        &mut self,
        base: usize,
        awaiting: ObjectRef<'gc>,
    ) -> Result<DetachedChain<'gc>, crate::error::VmError> {
        let root = &self.frame_stack.frames[base];
        let owed = match &root.async_entry {
            AsyncEntry::Body(receiver) => match **receiver {
                AsyncReceiver::Task(contexts) => Some((self.owed_task(root)?, contexts)),
                AsyncReceiver::Caller(_) | AsyncReceiver::SuspendedCaller(_) => None,
            },
            AsyncEntry::None => None,
        };

        let (helper, helper_values, _) = self.detach_frame(SavedAt::AfterCall);
        let (innermost, innermost_values, mut entry) = self.detach_frame(SavedAt::Call);

        // An object refers to its caller's, so the outermost has to be made first.
        let mut callers = Vec::new();
        let mut caller = loop {
            match entry {
                AsyncEntry::Body(receiver) => match *receiver {
                    AsyncReceiver::Caller(contexts) => {
                        let (frame, values, next) = self.detach_frame(SavedAt::Call);
                        callers.push((contexts, frame, values));
                        entry = next;
                    }
                    AsyncReceiver::SuspendedCaller(caller) => break caller,
                    AsyncReceiver::Task(_) => break ObjectRef(None),
                },
                AsyncEntry::None => break ObjectRef(None),
            }
        };
        debug_assert_eq!(self.frame_stack.len(), base);
        for (contexts, frame, frame_values) in callers.into_iter().rev() {
            let mut values = vec![
                StackValue::ObjectRef(caller),
                StackValue::ObjectRef(contexts.execution),
                StackValue::ObjectRef(contexts.synchronization),
                StackValue::null(),
            ];
            values.extend(frame_values);
            caller = self.new_invocation(
                AsyncRecord::AwaitingCallee {
                    frame: Box::new(frame),
                },
                values,
            );
        }
        let mut values = vec![
            StackValue::ObjectRef(caller),
            StackValue::ObjectRef(awaiting),
        ];
        values.extend(innermost_values);
        values.extend(helper_values);
        let suspended = self.new_invocation(
            AsyncRecord::Awaiting {
                frames: Box::new([innermost, helper]),
            },
            values,
        );
        Ok(DetachedChain { suspended, owed })
    }

    /// Reads an invocation. `None` for any other object.
    fn read_invocation<R>(
        &self,
        invocation: ObjectRef<'gc>,
        read: impl FnOnce(&AsyncRecord, &[StackValue<'gc>]) -> Option<R>,
    ) -> Option<R> {
        invocation.0?;
        invocation.as_heap_storage(|storage| match storage {
            HeapStorage::Opaque(Some(state)) => {
                read(state.record.downcast_ref::<AsyncRecord>()?, &state.values)
            }
            _ => None,
        })
    }

    /// The value at `index` of the `AwaitingCallee` in `caller`.
    fn suspended_caller_value(
        &self,
        caller: ObjectRef<'gc>,
        index: usize,
    ) -> Option<ObjectRef<'gc>> {
        self.read_invocation(caller, |record, values| {
            matches!(record, AsyncRecord::AwaitingCallee { .. })
                .then(|| values[index].as_object_ref())
        })
    }

    /// Where the method in `caller`, an `AwaitingCallee`, asked to continue.
    fn suspended_caller_continues_on(&self, caller: ObjectRef<'gc>) -> Option<ContinueOn> {
        self.read_invocation(caller, |record, _| {
            let AsyncRecord::AwaitingCallee { frame } = record else {
                return None;
            };
            // The frame is at the `Await` call of the site it called from.
            let body = frame.method.async_body.as_ref()?;
            let site = body
                .await_site_awaited_at(frame.ip)
                .expect("a method that awaits a direct callee is at an await site");
            Some(site.continue_on)
        })
    }

    /// The `AwaitingCallee` that a `Returned` or `Threw` is about to continue.
    fn ready_caller(&self, ready: ObjectRef<'gc>) -> Option<ObjectRef<'gc>> {
        self.read_invocation(ready, |record, values| {
            matches!(record, AsyncRecord::Returned | AsyncRecord::Threw)
                .then(|| values[AsyncRecord::READY].as_object_ref())
        })
    }
}

impl<'a, 'gc> RuntimeAsyncOps<'gc> for VesContext<'a, 'gc> {
    fn resume_async_frames(&mut self, invocation: ObjectRef<'gc>) -> StepResult {
        if self
            .caller_of(invocation)
            .is_some_and(|caller| caller.0.is_some())
        {
            return self.return_from_resumer(invocation);
        }
        self.resume_async_callee(invocation)
    }

    fn resume_async_callee(&mut self, invocation: ObjectRef<'gc>) -> StepResult {
        match self.resume_invocation(invocation) {
            Ok(step) => step,
            Err(error) => StepResult::Error(error),
        }
    }

    fn suspend_async_frames(&mut self, awaiting: ObjectRef<'gc>) -> StepResult {
        let base = match self.suspension_base() {
            Ok(base) => base,
            Err(SuspendRejection::OutsideAsyncMethod) => {
                return self.throw_by_name_with_message(
                    "System.InvalidOperationException",
                    "An await can suspend only a runtime-async method that calls \
                     AsyncHelpers directly.",
                );
            }
            Err(SuspendRejection::FrameNotSuspendable) => {
                return self.throw_by_name_with_message(
                    "System.InvalidProgramException",
                    "A runtime-async method cannot suspend inside a handler or filter, or \
                     while synchronized.",
                );
            }
        };

        let DetachedChain { suspended, owed } =
            dotnet_vm_ops::vm_try!(self.detach_chain(base, awaiting));
        match owed {
            Some((task, contexts)) => {
                dotnet_vm_ops::vm_try!(self.deliver_task(
                    task,
                    TaskOutcome::Suspended {
                        suspended,
                        contexts,
                    },
                ));
                StepResult::FramePushed
            }
            None => self.return_from_resumer(suspended),
        }
    }

    fn awaiting_of(&self, invocation: ObjectRef<'gc>) -> Option<ObjectRef<'gc>> {
        self.read_invocation(invocation, |record, values| {
            matches!(record, AsyncRecord::Awaiting { .. })
                .then(|| values[AsyncRecord::AWAITING].as_object_ref())
        })
    }

    fn caller_of(&self, invocation: ObjectRef<'gc>) -> Option<ObjectRef<'gc>> {
        enum Caller<'gc> {
            Known(ObjectRef<'gc>),
            OfReady(ObjectRef<'gc>),
        }
        let caller = self.read_invocation(invocation, |record, values| {
            Some(match record {
                AsyncRecord::Awaiting { .. } | AsyncRecord::AwaitingCallee { .. } => {
                    Caller::Known(values[AsyncRecord::CALLER].as_object_ref())
                }
                AsyncRecord::Returned | AsyncRecord::Threw => {
                    Caller::OfReady(values[AsyncRecord::READY].as_object_ref())
                }
            })
        })?;
        match caller {
            Caller::Known(caller) => Some(caller),
            Caller::OfReady(ready) => self.suspended_caller_value(ready, AsyncRecord::CALLER),
        }
    }

    fn throw_into_caller(
        &mut self,
        mut caller: ObjectRef<'gc>,
        exception: ObjectRef<'gc>,
    ) -> Result<ObjectRef<'gc>, crate::error::VmError> {
        let exception_type = self.loader().corlib_wkt(WellKnown::Exception)?;
        while caller.0.is_some() {
            let passed = self
                .read_invocation(caller, |record, values| {
                    let AsyncRecord::AwaitingCallee { frame } = record else {
                        return None;
                    };
                    let protected = frame
                        .method
                        .exceptions
                        .iter()
                        .any(|section| section.instructions.contains(&frame.ip));
                    Some((!protected).then(|| {
                        (
                            TraceFrame::new(frame.method.source.clone(), Some(frame.ip)),
                            values[AsyncRecord::CALLER].as_object_ref(),
                        )
                    }))
                })
                .ok_or_else(|| {
                    crate::error::ExecutionError::InternalError(
                        "RuntimeAsync.ThrowInto: the object holds no suspended caller".into(),
                    )
                })?;
            let Some((frame, next)) = passed else {
                let values = vec![
                    StackValue::ObjectRef(caller),
                    StackValue::ObjectRef(exception),
                ];
                return Ok(self.new_invocation(AsyncRecord::Threw, values));
            };
            trace::append(exception, exception_type, frame);
            caller = next;
        }
        Ok(ObjectRef(None))
    }

    fn contexts_of(&self, ready: ObjectRef<'gc>) -> Option<ThreadContexts<'gc>> {
        let caller = self.ready_caller(ready)?;
        Some(ThreadContexts {
            execution: self.suspended_caller_value(caller, AsyncRecord::EXECUTION)?,
            synchronization: self.suspended_caller_value(caller, AsyncRecord::SYNCHRONIZATION)?,
        })
    }

    fn captured_context_of(&self, ready: ObjectRef<'gc>) -> Option<ObjectRef<'gc>> {
        let caller = self.ready_caller(ready)?;
        match self.suspended_caller_continues_on(caller)? {
            ContinueOn::AnyContext => Some(ObjectRef(None)),
            ContinueOn::CapturedContext => {
                let scheduler = self.suspended_caller_value(caller, AsyncRecord::SCHEDULER)?;
                if scheduler.0.is_some() {
                    Some(scheduler)
                } else {
                    self.suspended_caller_value(caller, AsyncRecord::SYNCHRONIZATION)
                }
            }
        }
    }

    fn continues_on_captured_context(&self, caller: ObjectRef<'gc>) -> Option<bool> {
        self.suspended_caller_continues_on(caller)
            .map(|continue_on| continue_on == ContinueOn::CapturedContext)
    }

    fn set_scheduler_return(&mut self, caller: ObjectRef<'gc>, value: ObjectRef<'gc>) -> bool {
        self.suspended_caller_value(caller, AsyncRecord::SCHEDULER)
            .is_some()
            && caller.set_opaque_value(
                self.gc,
                AsyncRecord::SCHEDULER,
                StackValue::ObjectRef(value),
            )
    }

    fn must_restore(&self, context: ObjectRef<'gc>) -> bool {
        self.thread_contexts().execution != context && !suppresses_flow(context)
    }

    fn is_flow_suppressed(&self) -> bool {
        suppresses_flow(self.thread_contexts().execution)
    }

    fn exchange_execution_context(
        &mut self,
        thread: ObjectRef<'gc>,
        context: ObjectRef<'gc>,
    ) -> Result<ObjectRef<'gc>, crate::error::VmError> {
        let previous = read_thread_reference(thread, EXECUTION_CONTEXT_FIELD);
        let offset = thread.as_object(|object| {
            object
                .instance_storage
                .layout()
                .get_field(object.description, EXECUTION_CONTEXT_FIELD)
                .expect("System.Threading.Thread field")
                .position
        });
        // SAFETY: F2.DescriptorMatchesEcmaLayout — `offset` is where the thread's layout has the
        // field, which holds a reference as `read_thread_reference` checked.
        unsafe {
            self.write_unaligned(
                PointerOrigin::Heap(thread),
                offset,
                StackValue::ObjectRef(context),
                &LayoutManager::Scalar(Scalar::ObjectRef),
            )
        }
        .map_err(crate::error::VmError::from)?;
        Ok(previous)
    }
}

#[cfg(test)]
#[path = "runtime_async_tests.rs"]
mod tests;
