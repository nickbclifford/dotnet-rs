//! Runtime-async methods (draft ECMA-335 I.8.4.5; `docs/plans/40-runtime-async.md`).
//!
//! Invoking a method that carries `MethodImplAttributes.Async` normally does not run its IL.
//! The invocation is saved in a heap object and handed to the support assembly's
//! `DotnetRs.RuntimeAsync.Start*` method for the declared return type, which produces the task.
//! `RuntimeAsync.Resume` runs the saved invocation.
//!
//! A runtime-async caller that awaits the task at once has no use for it. If the method cannot
//! suspend, its body then runs as an ordinary callee that returns to the `Await` call
//! ([`AsyncInvocation::Direct`], `docs/plans/42-direct-async-calls.md`). What a method builder
//! would do for the caller is left to the VM: the frame records the thread's contexts, and they
//! are restored when it returns or unwinds.
//!
//! `RuntimeAsync.Suspend` ends that run early. It turns the method's frame and the
//! `AsyncHelpers` frame above it back into values in a new heap object, and makes the method
//! that called `Resume` return that object. `Resume` on it rebuilds both frames and continues
//! after the `Suspend` call. Frames are saved as values, not moved, so their homes are released
//! with them and allocated again on the resuming thread; no address into a frame survives.
use super::call_ops_impl::FrameEntry;
use crate::{
    MethodInfo, ResolutionContext, StepResult,
    stack::{
        context::VesContext,
        context_ops::read_thread_reference,
        ops::{ArgumentOps, EvalStackOps, ExceptionOps, LocalOps},
    },
};
use dotnet_types::{
    TypeDescription,
    error::TypeResolutionError,
    generics::{GenericArgs, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, Object, ObjectRef, OpaqueState},
    pointer::ManagedPtr,
    storage::FieldStorage,
};
use dotnet_vm_data::{
    AsyncBody, AsyncEntry, AsyncReturn, AwaitSite, FrameAddress, FrameReturnDestination,
    StackFrame, ThreadContexts, exceptions::ExceptionState, stack::SynchronizedEntryState,
};
use dotnetdll::prelude::{BaseType, MethodMemberIndex, MethodType, ParameterType, TypeSource};
use std::sync::Arc;

/// What the [`OpaqueState`] of a runtime-async invocation holds beside its values.
enum AsyncRecord {
    /// The invocation has not started. The values are the method's arguments.
    Start {
        method: MethodInfo<'static>,
        generics: GenericLookup,
    },
    /// The invocation is suspended at an await. The first value is the `DotnetRs.Awaiting` it
    /// waits for; the values of each frame follow, the method's own frame first.
    Suspended { frames: Vec<SavedFrame> },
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
    /// The caller awaits the task at once: the body runs as its callee and returns to the
    /// `Await` call of this site.
    Direct(AwaitSite),
    /// Something may see the task, so a start method produces it.
    Task(AsyncReturn),
}

#[cfg(test)]
thread_local! {
    /// `Type.Method` of each body this thread ran directly, in call order.
    pub(crate) static DIRECT_ASYNC_CALLS: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Why `RuntimeAsync.Suspend` refuses to detach the frames above it.
enum SuspendRejection {
    /// The caller's caller is not a runtime-async method that `RuntimeAsync.Resume` is running.
    OutsideAsyncMethod,
    /// A frame to detach holds state that cannot be saved as values: it is inside a handler or
    /// filter, or holds a monitor.
    FrameNotSuspendable,
}

/// The number of frames `RuntimeAsync.Suspend` detaches: the `AsyncHelpers` member that called
/// it and the runtime-async method that called that.
const SUSPENDED_FRAMES: usize = 2;

/// The fields of CoreLib's `Thread` that hold the current contexts.
pub(crate) const EXECUTION_CONTEXT_FIELD: &str = "_executionContext";
pub(crate) const SYNCHRONIZATION_CONTEXT_FIELD: &str = "_synchronizationContext";

/// The last two arguments of `RuntimeAsync.Leave` and `LeaveVoid`.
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
    /// The start methods, one for each [`AsyncReturn`].
    task: MethodDescription,
    task_of: MethodDescription,
    value_task: MethodDescription,
    value_task_of: MethodDescription,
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
        let method = |name: &str| {
            ty.definition()
                .methods
                .iter()
                .position(|method| method.name == name)
                .map(|index| {
                    MethodDescription::new(
                        ty,
                        GenericLookup::default(),
                        MethodMemberIndex::Method(index),
                    )
                })
                .ok_or_else(|| missing(name))
        };
        Ok(Self {
            leave: method("Leave")?,
            leave_void: method("LeaveVoid")?,
            task: method("StartTask")?,
            task_of: method("StartTaskOf")?,
            value_task: method("StartValueTask")?,
            value_task_of: method("StartValueTaskOf")?,
        })
    }

    fn start(&self, kind: AsyncReturn) -> MethodDescription {
        match kind {
            AsyncReturn::Task => self.task.clone(),
            AsyncReturn::TaskOf => self.task_of.clone(),
            AsyncReturn::ValueTask => self.value_task.clone(),
            AsyncReturn::ValueTaskOf => self.value_task_of.clone(),
        }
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

    /// The method arguments of the start method and of `Leave` for `method`: the `T` of the `Task<T>` or
    /// `ValueTask<T>` it declares, in the invocation's generic context.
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
            if entry != FrameEntry::Call || !body.runs_directly {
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
            None => AsyncInvocation::Task(body.returns),
        }
    }

    /// Makes the frame just installed for a call at `site` return to the `Await` call, which is
    /// where its caller now is, and records the contexts to give back.
    pub(super) fn enter_direct_async_body(&mut self, site: AwaitSite) {
        let contexts = self.thread_contexts();
        let [.., caller, frame] = self.frame_stack.frames.as_mut_slice() else {
            unreachable!("a direct async call has a caller");
        };
        #[cfg(test)]
        DIRECT_ASYNC_CALLS.with(|calls| {
            let method = &frame.state.info_handle.source;
            calls.borrow_mut().push(format!(
                "{}.{}",
                method.parent.definition().name,
                method.method().name
            ));
        });
        caller.state.ip = site.awaited;
        if let Some(FrameReturnDestination::Caller { instruction, .. }) =
            &mut frame.return_destination
        {
            *instruction = site.awaited;
        }
        frame.async_entry = AsyncEntry::Direct(Box::new(contexts));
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

    /// Replaces the invocation of a runtime-async method, whose arguments are the top of the
    /// evaluation stack from `argument_base`, with an invocation of its start method on an
    /// object that holds the original. The start method returns the task the signature names,
    /// so `return_destination` receives what it expects.
    pub(super) fn start_async_invocation(
        &mut self,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        kind: AsyncReturn,
        argument_base: crate::StackSlotIndex,
        return_destination: FrameReturnDestination,
        entry: FrameEntry,
    ) -> Result<(), crate::error::VmError> {
        let num_args = method.signature.instance as usize + method.signature.parameters.len();
        if self.evaluation_stack.top_of_stack().as_usize() != argument_base.as_usize() + num_args {
            return Err(crate::error::ExecutionError::InternalError(
                "runtime-async invocation arguments are not the top of the stack".into(),
            )
            .into());
        }
        let start = self.runtime_async_methods()?.start(kind);
        let start_generics = self.result_generics(&method, &generic_inst)?;
        let start = self.method_info_for_dispatch(start, &start_generics)?;

        let values = (0..num_args)
            .map(|index| self.evaluation_stack.get_slot(argument_base + index))
            .collect();
        let holder = ObjectRef::new(
            self.gc,
            HeapStorage::Opaque(Some(Box::new(OpaqueState {
                values,
                record: Arc::new(AsyncRecord::Start {
                    method,
                    generics: generic_inst,
                }),
            }))),
        );
        self.register_new_object(&holder);
        self.clear_evaluation_stack_from(argument_base);
        self.evaluation_stack.push(StackValue::ObjectRef(holder));
        if entry == FrameEntry::Call
            && let Some(caller) = self.frame_stack.current_frame_opt_mut()
        {
            // The caller's operands are now the holder alone.
            caller.stack_height = (caller.stack_height + 1).checked_sub(num_args).expect(
                "call argument consumption exceeded current frame stack height: VM invariant violated",
            );
        }
        self.install_invocation_frame(
            start,
            start_generics,
            argument_base,
            return_destination,
            entry,
        )
    }

    /// `RuntimeAsync.Resume`: runs the invocation `frames` holds as frames above the caller,
    /// which receives the value the method's IL returns as the result of the `Resume` call.
    pub(crate) fn resume_async_frames(&mut self, frames: ObjectRef<'gc>) -> StepResult {
        let Some(state) = frames.take_opaque(self.gc) else {
            return StepResult::internal_error(
                "RuntimeAsync.Resume: the object holds no suspended invocation",
            );
        };
        let OpaqueState { values, record } = *state;
        let Some(record) = record.downcast_ref::<AsyncRecord>() else {
            return StepResult::internal_error(
                "RuntimeAsync.Resume: the object holds state of another kind",
            );
        };
        let installed = match record {
            AsyncRecord::Start { method, generics } => {
                let argument_base = self.evaluation_stack.top_of_stack();
                let num_args = values.len();
                for value in values {
                    self.push(value);
                }
                self.redirect_destination_for_count(num_args)
                    .and_then(|destination| {
                        self.install_invocation_frame(
                            method.clone(),
                            generics.clone(),
                            argument_base,
                            destination,
                            FrameEntry::Resumed,
                        )
                    })
            }
            AsyncRecord::Suspended { frames } => {
                // The first value is the awaited operation, which has completed.
                self.reinstall_frames(frames, values.into_iter().skip(1))
            }
        };
        match installed {
            Ok(()) => StepResult::FramePushed,
            Err(error) => StepResult::Error(error),
        }
    }

    /// Rebuilds `frames` above the current frame from `values`, lowest frame first. Each frame
    /// is installed as a call from the one below it, so its return is an ordinary return.
    fn reinstall_frames(
        &mut self,
        frames: &[SavedFrame],
        mut values: impl Iterator<Item = StackValue<'gc>>,
    ) -> Result<(), crate::error::VmError> {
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
            self.frame_stack.current_frame_mut().state.ip = frame.ip;
        }
        Ok(())
    }

    /// `RuntimeAsync.Suspend`, called by an `AsyncHelpers` member on behalf of the runtime-async
    /// method that called it. Detaches both frames into a new object and makes the method that
    /// called `RuntimeAsync.Resume` return it; the `Resume` call itself never returns.
    pub(crate) fn suspend_async_frames(&mut self, awaiting: ObjectRef<'gc>) -> StepResult {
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

        // Frames come off the top, so they are saved highest first and reversed below.
        let mut frames = Vec::with_capacity(SUSPENDED_FRAMES);
        let mut frame_values = Vec::with_capacity(SUSPENDED_FRAMES);
        while self.frame_stack.len() > base {
            let frame = self.frame_stack.current_frame();
            let method = frame.state.info_handle.clone();
            let arguments = method.signature.instance as usize + method.signature.parameters.len();
            let locals = method.locals.len();
            let operands = frame.stack_height.as_usize();
            let operand_base = frame.base.stack;
            // The topmost frame continues after its `Suspend` call. A lower frame stays at the
            // call it made, as it would be while that call runs.
            let ip = frame.state.ip + usize::from(frames.is_empty());

            let mut values = Vec::with_capacity(arguments + locals + operands);
            for index in 0..arguments {
                values.push(self.get_argument(crate::ArgumentIndex::new(index)));
            }
            for index in 0..locals {
                let value = self.get_local(crate::LocalIndex::new(index));
                let pinned = self.frame_stack.current_frame().pinned_locals[index];
                // A pinned local stops pinning when its frame goes.
                values.push(if pinned { StackValue::null() } else { value });
            }
            for index in 0..operands {
                values.push(self.evaluation_stack.get_slot(operand_base + index));
            }
            frame_values.push(values);

            let frame = self
                .frame_stack
                .pop()
                .expect("the loop condition found a frame");
            self.trace_method_exit_for_frame(&frame);
            frames.push(SavedFrame {
                method,
                generics: frame.generic_inst.clone(),
                ip,
                arguments,
                locals,
                operands,
            });
            self.clear_evaluation_stack_from(frame.base.arguments);
        }
        frames.reverse();
        let values = std::iter::once(StackValue::ObjectRef(awaiting))
            .chain(
                frame_values
                    .into_iter()
                    .rev()
                    .flatten()
                    .map(value_across_suspension),
            )
            .collect();

        // A new object, because the one `Resume` emptied may belong to another thread's arena.
        let holder = ObjectRef::new(
            self.gc,
            HeapStorage::Opaque(Some(Box::new(OpaqueState {
                values,
                record: Arc::new(AsyncRecord::Suspended { frames }),
            }))),
        );
        self.register_new_object(&holder);

        // The frame now on top is the one that called `Resume`. Its operands at that call are
        // dropped and it returns the holder in place of running the rest of its IL.
        let caller = self.frame_stack.current_frame_mut();
        let operand_base = caller.base.stack;
        caller.stack_height = crate::StackSlotIndex::new(0);
        self.clear_evaluation_stack_from(operand_base);
        self.push(StackValue::ObjectRef(holder));
        StepResult::Return
    }

    /// Checks that the two topmost frames can be detached and returns the depth the frame stack
    /// has without them.
    fn suspension_base(&self) -> Result<usize, SuspendRejection> {
        let frames = &self.frame_stack.frames;
        // Below the two frames to detach is the one that called `Resume`.
        let Some(base) = frames
            .len()
            .checked_sub(SUSPENDED_FRAMES)
            .filter(|&base| base > 0)
        else {
            return Err(SuspendRejection::OutsideAsyncMethod);
        };
        let body = &frames[base];
        let resumer = &frames[base - 1];
        let resumed_by_caller = matches!(
            body.return_destination,
            Some(FrameReturnDestination::Caller { address, .. })
                if address == FrameAddress { segment: resumer.segment, frame: resumer.identity }
        );
        // A directly called body is above its caller, which would have to be detached with it.
        // Its own IL cannot get here, but a delegate to an `AsyncHelpers` member can.
        if body.state.info_handle.async_body.is_none()
            || matches!(body.async_entry, AsyncEntry::Direct(_))
            || !resumed_by_caller
            || !resumer.state.info_handle.body_returns_value()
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

    /// `RuntimeAsync.AwaitingOf`: the operation the suspended invocation in `suspended` waits
    /// for.
    pub(crate) fn awaiting_of(&self, suspended: ObjectRef<'gc>) -> Option<ObjectRef<'gc>> {
        suspended.0?;
        suspended.as_heap_storage(|storage| {
            let HeapStorage::Opaque(Some(state)) = storage else {
                return None;
            };
            let AsyncRecord::Suspended { .. } = state.record.downcast_ref::<AsyncRecord>()? else {
                return None;
            };
            match state.values.first() {
                Some(StackValue::ObjectRef(awaiting)) => Some(*awaiting),
                _ => None,
            }
        })
    }
}
