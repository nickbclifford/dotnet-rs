use crate::{
    BasePointer, ByteOffset, MethodInfo, ResolutionContext, StepResult,
    instructions::objects::array_accessors::{
        ElementTypeCheck, call_accessor, unsupported_accessor,
    },
    resolution::{TypeResolutionExt, ValueResolution},
    stack::{
        context::{NativeActivity, VesContext},
        ops::{
            ArgumentOps, CallArgumentBufferOps, EvalStackOps, ExceptionOps, IntrinsicDispatchOps,
            LoaderOps, ThreadOps, UnifiedDispatchTarget, VmCallOps, VmLoaderOps, VmResolutionOps,
        },
        receiver_object_generics,
    },
};
use dotnet_runtime_resolver::MethodTokenTarget;
use dotnet_types::{
    TypeDescription,
    error::TypeResolutionError,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, Object as ObjectInstance, ObjectRef},
    pointer::ManagedPtr,
};
use dotnet_vm_data::frame_homes::FrameHomes;
use dotnet_vm_ops::MemoryOps;
use dotnet_vm_ops::NULL_REF_MSG;
use dotnetdll::prelude::{
    BaseType, CallingConvention, Instruction, Kind, MethodSource, TypeSource, UserType,
};
#[cfg(feature = "validation-all")]
use std::sync::OnceLock;

// invariant: VM internal state is inconsistent; continuing would be unsafe.
vm_cold_panic!(
    fn panic_not_enough_values_for_call(method: &MethodInfo<'static>, num_args: usize) =>
        "not enough values on stack for call: args={} in {:?}",
        num_args, method.source
);
// invariant: VM internal state is inconsistent; continuing would be unsafe.
vm_cold_panic!(
    fn panic_expected_boxed_value_type_in_unbox_canonicalization() =>
        "Expected boxed value type in unbox canonicalization"
);
// invariant: VM internal state is inconsistent; continuing would be unsafe.
vm_cold_panic!(fn panic_tail_call_requires_current_frame() => "tail call requires a current frame");
// invariant: VM internal state is inconsistent; continuing would be unsafe.
vm_cold_panic!(fn panic_jmp_requires_current_frame() => "jmp requires a current frame");

/// How an invocation frame comes to be installed, which decides where its arguments are and
/// what form they are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameEntry {
    /// A call from a managed frame, whose operands become the arguments. A boxed value-type
    /// `this` is still in the caller's form.
    Call,
    /// A segment entry point. The VM pushed the arguments itself, in the form the method
    /// expects, and no caller frame accounts for them.
    EntryPoint,
    /// A frame rebuilt by `RuntimeAsync.Resume`: that of a runtime-async method, or of the
    /// `AsyncHelpers` member it was detached with. The arguments were saved in the form the
    /// method expects and pushed back as the caller's operands.
    Resumed,
}

impl FrameEntry {
    fn consumes_caller_operands(self) -> bool {
        matches!(self, Self::Call | Self::Resumed)
    }

    fn takes_caller_form_of_this(self) -> bool {
        matches!(self, Self::Call)
    }
}

const INVALID_CAST_MSG: &str = "Specified cast is not valid.";

#[cfg(feature = "validation-all")]
fn vmt_dispatch_shadow_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED
        .get_or_init(|| std::env::var_os("DOTNET_VMT_DISPATCH_SHADOW").is_some_and(|v| v == "1"))
}

#[cold]
#[inline(never)]
fn no_body_in_executing_method_step_result(method: &MethodDescription) -> StepResult {
    // `MethodDescription::body` drops the reason. Ask again, so that a body dotnetdll could not
    // decode is told apart from a method that has none.
    let reason = match method
        .resolution()
        .definition()
        .method_body(method.method_index())
    {
        Ok(_) => String::new(),
        Err(error) => format!(" ({error})"),
    };
    StepResult::Error(
        crate::error::ExecutionError::NotImplemented(
            format!(
                "no body in executing method: {}.{}{reason}",
                method.parent.type_name(),
                method.method().name
            )
            .into(),
        )
        .into(),
    )
}

fn concrete_from_type_description_and_lookup(
    ty: &TypeDescription,
    lookup: &GenericLookup,
) -> ConcreteType {
    let arity = ty.definition().generic_parameters.len();
    if arity == 0 {
        return (*ty).into();
    }

    let parameters: Vec<_> = lookup.type_generics.iter().take(arity).cloned().collect();
    if parameters.len() != arity {
        return (*ty).into();
    }

    ConcreteType::new(
        ty.resolution,
        BaseType::Type {
            source: TypeSource::Generic {
                base: UserType::Definition(ty.index),
                parameters,
            },
            value_kind: None,
        },
    )
}

fn concrete_from_method_parent(method: &MethodDescription) -> ConcreteType {
    let arity = method.parent.definition().generic_parameters.len();
    if arity == 0 {
        return method.parent.into();
    }

    let parameters: Vec<_> = method
        .parent_generics
        .type_generics
        .iter()
        .take(arity)
        .cloned()
        .collect();
    if parameters.len() != arity {
        return method.parent.into();
    }

    ConcreteType::new(
        method.parent.resolution,
        BaseType::Type {
            source: TypeSource::Generic {
                base: UserType::Definition(method.parent.index),
                parameters,
            },
            value_kind: None,
        },
    )
}

impl<'a, 'gc> CallArgumentBufferOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn pop_call_args_into_buffer(&mut self, count: usize) {
        VesContext::pop_call_args_into_buffer(self, count);
    }

    #[inline]
    fn call_args_buffer_mut(&mut self) -> &mut Vec<StackValue<'gc>> {
        &mut self.call_state.arguments
    }
}

/// Allocates the home block a frame of `method` needs before the frame is pushed, under a
/// fresh serial.
fn allocate_frame_homes(
    frames: &mut dotnet_vm_data::stack::FrameStack<'_>,
    method: &MethodInfo<'static>,
) -> Result<FrameHomes, TypeResolutionError> {
    let Some(layout) = &method.homes else {
        return Ok(FrameHomes::default());
    };
    FrameHomes::allocate(layout.clone(), frames.issue_home_serial()).map_err(|error| {
        TypeResolutionError::MassiveAllocation(
            format!(
                "local home block of {} bytes for {:?}: {error:?}",
                layout.size(),
                method.source
            )
            .into(),
        )
    })
}

impl<'a, 'gc> VesContext<'a, 'gc> {
    pub(crate) fn allocate_constructor_home(
        &mut self,
        instance: ObjectInstance<'gc>,
    ) -> Result<
        (
            dotnet_vm_data::frame_homes::ConstructorResult,
            StackValue<'gc>,
        ),
        TypeResolutionError,
    > {
        use dotnet_vm_data::frame_homes::{ConstructorResult, FrameHomeLayout};
        let fields = instance.instance_storage.layout().clone();
        let layout = std::sync::Arc::new(FrameHomeLayout::new(
            (*fields).clone(),
            Box::new([]),
            Box::new([]),
        ));
        let serial = self.frame_stack.issue_home_serial();
        let frame = self.frame_stack.current_frame_mut();
        let (address, lease) = frame
            .homes
            .allocate_constructor(layout, serial, &mut frame.state.allocations)
            .map_err(|error| {
                TypeResolutionError::MassiveAllocation(
                    format!("constructor receiver allocation failed: {error:?}").into(),
                )
            })?;
        // The block's serial was issued above and no pointer to it exists yet, so it is
        // unexposed and the copy needs no ordering against other threads.
        let permit = self.transfer_permit();
        instance.instance_storage.with_data(|bytes| {
            // SAFETY: F10.RawMemoryAccessValid — the new home has precisely this instance's
            // layout and size and does not overlap the source instance storage.
            unsafe {
                dotnet_utils::atomic::store_bytes(
                    &permit.acquire(dotnet_utils::sync::Exposure::Unexposed),
                    address.as_ptr(),
                    bytes,
                    dotnet_utils::atomic::AccessKind::Plain,
                )
            };
        });
        let pointer = ManagedPtr::new_frame_home(
            address,
            instance.description,
            serial,
            ByteOffset::new(0),
            false,
        );
        let result = ConstructorResult {
            lease,
            serial,
            description: instance.description,
            generics: instance.generics,
            fields,
        };
        Ok((result, StackValue::ManagedPtr(pointer.into())))
    }

    pub(super) fn extract_constructor_home(
        &mut self,
        result: dotnet_vm_data::frame_homes::ConstructorResult,
    ) -> Result<StackValue<'gc>, TypeResolutionError> {
        use dotnet_value::storage::FieldStorage;
        let address = dotnet_value::pointer::frame_home_window(
            self,
            result.serial,
            0,
            result.fields.total_size,
        )
        .map_err(|error| {
            TypeResolutionError::InvalidLayout(
                format!("constructor receiver is no longer live: {error:?}").into(),
            )
        })?;
        let mut bytes = vec![0; result.fields.total_size];
        // SAFETY: F10.FrameHomeChecked — frame_home_window checked this complete range;
        // the fresh destination does not overlap the receiver and copying cannot safepoint.
        // The constructor may have issued the receiver's address, so the copy out is
        // ordered by the home block's exposure.
        unsafe {
            dotnet_utils::atomic::load_bytes(
                &self
                    .transfer_permit()
                    .acquire(self.frame_home_exposure(result.serial)),
                address.as_ptr(),
                &mut bytes,
                dotnet_utils::atomic::AccessKind::Plain,
            )
        };
        let instance = ObjectInstance::new(
            result.description,
            result.generics,
            FieldStorage::new(result.fields, bytes),
        );
        Ok(StackValue::ValueType(Box::new(instance)))
    }
}

impl<'a, 'gc> VmCallOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn return_frame(&mut self) -> StepResult {
        VesContext::return_frame(self)
    }

    fn construct_intrinsic_value(
        &mut self,
        method: MethodDescription,
        lookup: &GenericLookup,
    ) -> StepResult {
        let instance = dotnet_vm_ops::vm_try!(
            self.current_context()
                .for_type_with_generics(method.parent, lookup)
                .new_object(method.parent)
        );
        let args = self.pop_multiple(method.signature().parameters.len());
        let (home, pointer) = dotnet_vm_ops::vm_try!(self.allocate_constructor_home(instance));
        self.push(pointer);
        for arg in args {
            self.push(arg);
        }
        self.dispatch_intrinsic_constructor(
            method,
            lookup,
            dotnet_vm_ops::effects::NativeConstructorKind::ValueType,
            Some(home),
        )
    }

    fn publish_constructor_home(
        &mut self,
        home: dotnet_vm_data::frame_homes::ConstructorResult,
    ) -> Result<(), TypeResolutionError> {
        let value = self.extract_constructor_home(home)?;
        self.push(value);
        Ok(())
    }

    fn construct_managed(
        &mut self,
        object_type: TypeDescription,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult {
        self.start_managed_construction(object_type, method, lookup)
    }

    fn constructor_frame(
        &mut self,
        instance: ObjectInstance<'gc>,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
    ) -> Result<(), crate::error::VmError> {
        let gc = self.gc;
        let desc = instance.description;

        let is_value_type = desc.is_value_type(&self.current_context())?;
        let num_params = method.signature.parameters.len();
        self.pop_call_args_into_buffer(num_params);
        let mut args = std::mem::take(&mut self.call_state.arguments);
        use dotnet_vm_data::stack::FrameConstruction;
        let completion = if is_value_type {
            let (home, pointer) = self.allocate_constructor_home(instance)?;
            self.push(pointer);
            FrameConstruction::Value(Box::new(home))
        } else {
            let receiver = self.alloc_obj_ref(gc, instance);
            self.push(StackValue::ObjectRef(receiver));
            FrameConstruction::Reference(receiver)
        };
        for arg in args.drain(..) {
            self.push(arg);
        }
        self.call_state.arguments = args;
        let num_args = method.signature.instance as usize + method.signature.parameters.len();
        let destination = self
            .invocation_destination_for_count(num_args)
            .map_err(|_| TypeResolutionError::InvalidHandle)?;
        self.call_frame_with_invocation(
            method,
            generic_inst,
            super::context::CallInvocation::call(destination),
            Some(completion),
        )
    }

    #[inline]
    fn call_frame(
        &mut self,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
    ) -> Result<(), crate::error::VmError> {
        let num_args = method.signature.instance as usize + method.signature.parameters.len();
        let destination = self
            .invocation_destination_for_count(num_args)
            .map_err(|_| TypeResolutionError::InvalidHandle)?;
        self.call_frame_with_invocation(
            method,
            generic_inst,
            super::context::CallInvocation::call(destination),
            None,
        )
    }

    #[inline]
    fn invocation_destination_for_count(
        &self,
        argument_count: usize,
    ) -> Result<dotnet_vm_data::FrameReturnDestination, crate::error::VmError> {
        VesContext::invocation_destination_for_count(self, argument_count)
    }

    #[inline]
    fn redirect_destination_for_count(
        &self,
        argument_count: usize,
    ) -> Result<dotnet_vm_data::FrameReturnDestination, crate::error::VmError> {
        VesContext::redirect_destination_for_count(self, argument_count)
    }

    fn entrypoint_frame(
        &mut self,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        args: Vec<StackValue<'gc>>,
    ) -> Result<(), crate::error::VmError> {
        let argument_base = self.evaluation_stack.top_of_stack();
        for arg in args {
            self.push(arg);
        }
        let segment = self.frame_stack.segment_id();
        self.install_invocation_frame(
            method,
            generic_inst,
            argument_base,
            dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment),
            FrameEntry::EntryPoint,
        )
    }

    unsafe fn call_unmanaged_pointer(
        &mut self,
        signature: &dotnetdll::resolved::signature::MaybeUnmanagedMethod<
            dotnetdll::prelude::MethodType,
        >,
        target: std::ptr::NonNull<u8>,
    ) -> StepResult {
        let argument_count =
            signature.parameters.len() + signature.varargs.as_ref().map_or(0, Vec::len);
        let Some(stack_base) = self.top_of_stack().checked_sub(argument_count) else {
            return StepResult::Error(
                crate::error::ExecutionError::InvalidCil("calli stack underflow".into()).into(),
            );
        };
        let destination =
            dotnet_vm_ops::vm_try!(self.invocation_destination_for_count(argument_count));
        let shared = self.shared.clone();
        // SAFETY: F11.PInvokeAbiAgreement — this function's contract is the callee's.
        let prepared = unsafe {
            dotnet_pinvoke::prepare_indirect_call(self, signature, target, &shared.pinvoke)
        };
        match prepared {
            Ok(prepared) => self.queue_native_call(
                prepared,
                dotnet_profiler::Detail::NONE,
                destination,
                stack_base,
            ),
            Err(step) => step,
        }
    }

    fn dispatch_method(&mut self, method: MethodDescription, lookup: GenericLookup) -> StepResult {
        VesContext::dispatch_method(self, method, lookup)
    }

    fn redirect_method(&mut self, method: MethodDescription, lookup: GenericLookup) -> StepResult {
        self.queue_redirect(method, lookup)
    }

    #[inline]
    fn unified_dispatch(
        &mut self,
        target: UnifiedDispatchTarget<'_>,
        this_type: Option<TypeDescription>,
    ) -> StepResult {
        self.unified_dispatch_common(
            target,
            this_type,
            "unified_dispatch",
            |ctx, method, lookup, count| {
                ctx.dispatch_method_with_arguments(method, lookup, Some(count))
            },
        )
    }

    #[inline]
    fn unified_dispatch_tail(
        &mut self,
        target: UnifiedDispatchTarget<'_>,
        this_type: Option<TypeDescription>,
    ) -> StepResult {
        self.unified_dispatch_common(
            target,
            this_type,
            "unified_dispatch_tail",
            |ctx, method, lookup, _| ctx.dispatch_method_tail(method, lookup),
        )
    }

    fn rebind_lookup_for_ldftn(
        &self,
        lookup: &mut GenericLookup,
        receiver: &ObjectRef<'gc>,
        resolved: &MethodDescription,
    ) {
        // Enrich type generics from the receiver object's instantiated generics, mirroring
        // the merge step done for callvirt in merge_receiver_lookup_for_virtual_dispatch.
        let receiver_lookup = if receiver.0.is_some() {
            receiver_object_generics(*receiver)
        } else {
            GenericLookup::default()
        };
        if receiver_lookup.type_generics.len() > lookup.type_generics.len() {
            lookup.set_type_generics(receiver_lookup.type_generics);
        }
        // Rebind to the resolved declaring-type arity, mirroring rebind_lookup_to_resolved_method.
        self.rebind_lookup_to_resolved_method(lookup, resolved);
    }

    #[inline]
    fn unified_dispatch_jmp(&mut self, source: &MethodSource) -> StepResult {
        let context = self.current_context();

        tracing::debug!("unified_dispatch_jmp: source={:?}", source);

        let (resolved, lookup) = match self.resolver().find_generic_method(source, &context) {
            Ok(MethodTokenTarget::Method(method, lookup)) => (method, lookup),
            Ok(MethodTokenTarget::ArrayAccessor(target)) => {
                return unsupported_accessor("jmp", &target);
            }
            Err(e) => return StepResult::Error(e.into()),
        };

        // jmp is always a direct call (non-virtual)
        self.dispatch_method_jmp(resolved, lookup)
    }
}

impl<'a, 'gc> VesContext<'a, 'gc> {
    /// Installs the frame of every managed invocation: calls, through
    /// `call_frame_with_invocation`, and segment entry points, through `entrypoint_frame`.
    /// Behaviour that must apply to both belongs here.
    ///
    /// The body of a runtime-async method returns something else than its signature says, so its
    /// frame also records who receives that ([`AsyncInvocation`]). Such a body that the VM cannot
    /// run gets a frame too, in which the exception that says so is raised at once: a caller that
    /// needs a task gets a faulted one, as on CoreCLR.
    pub(super) fn install_invocation_frame(
        &mut self,
        mut method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        argument_base: crate::StackSlotIndex,
        return_destination: dotnet_vm_data::FrameReturnDestination,
        entry: FrameEntry,
    ) -> Result<(), crate::error::VmError> {
        let _gc = self.gc;
        if self.frame_stack.depth() >= dotnet_vm_data::stack::MAX_CALL_DEPTH {
            return Err(crate::error::ExecutionError::StackOverflow {
                limit: dotnet_vm_data::stack::MAX_CALL_DEPTH,
            }
            .into());
        }
        if entry.takes_caller_form_of_this() && method.signature.instance {
            self.canonicalize_boxed_value_type_this(&method, argument_base)?;
        }
        let async_invocation = match (&method.async_body, entry) {
            (Some(body), FrameEntry::Call | FrameEntry::EntryPoint) => {
                Some(self.async_invocation(body, return_destination, entry))
            }
            _ => None,
        };
        let rejection = match (self.check_body(&method, &generic_inst), async_invocation) {
            (Ok(()), _) => None,
            (Err(error), None) => return Err(error.into()),
            (Err(error), Some(_)) => {
                // None of the body runs, so none of its handlers applies.
                method.exceptions.clear();
                Some(error)
            }
        };
        self.trace_method_entry_for_call_frame(&method);

        let num_args = method.signature.instance as usize + method.signature.parameters.len();
        if self.evaluation_stack.top_of_stack().as_usize() < argument_base.as_usize() + num_args {
            return Err(TypeResolutionError::InvalidHandle.into());
        }
        let locals_base = self.evaluation_stack.top_of_stack();
        self.evaluation_stack
            .reserve_slots(locals_base.as_usize() + method.locals.len() + method.max_stack);
        let pinned_locals = self.init_locals(
            &method.source,
            method.locals,
            method.homes.as_deref(),
            &generic_inst,
            locals_base,
        )?;
        let homes = allocate_frame_homes(self.frame_stack, &method)?;
        let stack_base = locals_base + pinned_locals.len();

        if entry.consumes_caller_operands()
            && let Some(frame) = self.frame_stack.current_frame_opt_mut()
        {
            frame.stack_height = frame.stack_height.checked_sub(num_args).expect(
                "call argument consumption exceeded current frame stack height: VM invariant violated",
            );
        }
        self.frame_stack.install_frame(
            BasePointer {
                arguments: argument_base,
                locals: locals_base,
                stack: stack_base,
            },
            method,
            generic_inst,
            pinned_locals,
            Some(return_destination),
        );
        if let Some(invocation) = async_invocation {
            self.enter_async_body(invocation);
        }
        self.install_frame_homes(homes)?;
        match rejection {
            Some(error) => self.raise_in_new_frame(error.into()),
            None => Ok(()),
        }
    }

    /// Checks for what the CLR's JIT compiler rejects a method body for.
    fn check_body(
        &self,
        method: &MethodInfo<'static>,
        generic_inst: &GenericLookup,
    ) -> Result<(), TypeResolutionError> {
        if method
            .async_body
            .as_ref()
            .is_some_and(|body| body.contains_jmp)
        {
            return Err(TypeResolutionError::InvalidAsyncMethod(
                "Common Language Runtime detected an invalid program.".into(),
            ));
        }
        let resolution_context = ResolutionContext {
            generics: generic_inst,
            state: self.shared.resolution_shared(),
            resolution: method.source.resolution(),
            type_owner: None,
            method_owner: None,
        };
        for instruction in method.instructions {
            if let Instruction::LoadTokenType(ty) = instruction
                && let Ok(concrete) = resolution_context.make_concrete(ty)
                && matches!(concrete.get(), BaseType::Type { .. })
                && matches!(
                    self.loader().find_concrete_type(concrete),
                    Err(TypeResolutionError::SynchronizedValueType)
                )
            {
                return Err(TypeResolutionError::SynchronizedValueType);
            }
        }
        Ok(())
    }

    /// Raises the managed exception that `error` stands for in the frame just installed, before
    /// its first instruction.
    fn raise_in_new_frame(
        &mut self,
        error: crate::error::VmError,
    ) -> Result<(), crate::error::VmError> {
        let Some((name, message)) = crate::dispatch::managed_exception_for(&error) else {
            return Err(error);
        };
        match self.throw_by_name_with_message(name, &message) {
            StepResult::Error(error) => Err(error),
            _ => Ok(()),
        }
    }

    /// A call on a boxed value type passes the box; the method expects a pointer to its data.
    fn canonicalize_boxed_value_type_this(
        &mut self,
        method: &MethodInfo<'static>,
        argument_base: crate::StackSlotIndex,
    ) -> Result<(), crate::error::VmError> {
        let this_val = self.evaluation_stack.get_slot(argument_base);
        if let StackValue::ObjectRef(obj) = this_val {
            let td = method.source.parent;
            if td.is_value_type(&self.current_context())? {
                let ptr = obj.as_heap_storage(|storage| match storage {
                    // SAFETY: F1.GcHandleRooted — The active object borrow keeps the matched instance storage
                    // stable while its base address is captured into an owner-backed ManagedPtr.
                    HeapStorage::Boxed(o) | HeapStorage::Obj(o) => unsafe {
                        o.instance_storage.raw_data_ptr()
                    },
                    _ => panic_expected_boxed_value_type_in_unbox_canonicalization(),
                });
                let managed_ptr = ManagedPtr::new(
                    std::ptr::NonNull::new(ptr),
                    td,
                    Some(obj),
                    false,
                    Some(ByteOffset::new(0)),
                );
                self.evaluation_stack
                    .set_slot_at(argument_base, StackValue::ManagedPtr(managed_ptr.into()));
            }
        }
        Ok(())
    }

    fn call_frame_with_invocation(
        &mut self,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        invocation: super::context::CallInvocation,
        constructor_result: Option<dotnet_vm_data::stack::FrameConstruction<'gc>>,
    ) -> Result<(), crate::error::VmError> {
        let num_args = method.signature.instance as usize + method.signature.parameters.len();
        let Some(argument_base) = self.evaluation_stack.top_of_stack().checked_sub(num_args) else {
            panic_not_enough_values_for_call(&method, num_args);
        };
        self.install_invocation_frame(
            method,
            generic_inst,
            argument_base,
            invocation.destination,
            FrameEntry::Call,
        )?;
        if let Some(completion) = constructor_result {
            self.frame_stack.current_frame_mut().constructor_result = Some(completion);
        }
        Ok(())
    }

    pub(crate) fn dispatch_method(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult {
        self.dispatch_method_with_arguments(method, lookup, None)
    }

    /// Dispatch `method`, using an operand count the caller already read from its signature.
    pub(crate) fn dispatch_method_with_arguments(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
        known_argument_count: Option<usize>,
    ) -> StepResult {
        let _gc = self.gc;
        let signature_argument_count = || {
            let signature = method.signature();
            signature.parameters.len() + usize::from(signature.instance)
        };
        let argument_count = known_argument_count.unwrap_or_else(signature_argument_count);
        debug_assert!(
            known_argument_count.is_none() || argument_count == signature_argument_count()
        );
        let destination = match self.invocation_destination_for_count(argument_count) {
            Ok(destination) => destination,
            Err(error) => return StepResult::Error(error),
        };
        let invocation = super::context::CallInvocation::call(destination);
        let initialized = self.prepare_method_initialization(&method, &lookup, &invocation);
        if initialized == StepResult::Continue {
            self.dispatch_resolved_method(method, lookup, invocation)
        } else {
            initialized
        }
    }

    pub(crate) fn redirect_destination_for_count(
        &self,
        argument_count: usize,
    ) -> Result<dotnet_vm_data::FrameReturnDestination, crate::error::VmError> {
        if let Some(destination) = self.call_state.native.last().and_then(|work| {
            let caller = self.frame_stack.frames.last()?;
            let NativeActivity::Calling(pending) = &work.activity else {
                return None;
            };
            (work.caller_depth == self.frame_stack.len()
                && work.caller_frame.segment == caller.segment
                && work.caller_frame.frame == caller.identity)
                .then_some(pending.destination)
        }) {
            return Ok(dotnet_vm_data::FrameReturnDestination::Native(destination));
        }
        self.invocation_destination_for_count(argument_count)
    }

    pub(crate) fn invocation_destination_for_count(
        &self,
        argument_count: usize,
    ) -> Result<dotnet_vm_data::FrameReturnDestination, crate::error::VmError> {
        let Some(caller) = self.frame_stack.frames.last() else {
            return Ok(dotnet_vm_data::FrameReturnDestination::SegmentRoot(
                self.frame_stack.segment_id(),
            ));
        };
        let stack_base = self
            .top_of_stack()
            .checked_sub(argument_count)
            .ok_or_else(|| {
                crate::error::ExecutionError::InternalError(
                    "invocation destination operand window underflow".into(),
                )
            })?;
        let stack_height = caller
            .stack_height
            .checked_sub(argument_count)
            .ok_or_else(|| {
                crate::error::ExecutionError::InternalError(
                    "invocation destination escaped caller stack window".into(),
                )
            })?;
        if caller.base.stack + stack_height != stack_base {
            return Err(crate::error::ExecutionError::InternalError(
                "invocation destination stack window is inconsistent".into(),
            )
            .into());
        }
        Ok(dotnet_vm_data::FrameReturnDestination::Caller {
            address: dotnet_vm_data::FrameAddress {
                segment: caller.segment,
                frame: caller.identity,
            },
            instruction: caller.state.ip,
            stack_height,
            stack_base,
        })
    }

    pub(crate) fn queue_redirect(
        &mut self,
        method: MethodDescription,
        generics: GenericLookup,
    ) -> StepResult {
        self.queue_redirect_with_contract(method, generics, None, None)
    }

    pub(crate) fn queue_redirect_with_contract(
        &mut self,
        method: MethodDescription,
        generics: GenericLookup,
        return_contract: Option<super::context::InvocationResultShape>,
        destination: Option<dotnet_vm_data::FrameReturnDestination>,
    ) -> StepResult {
        if self.call_state.pending_invocation.is_some() {
            return StepResult::internal_error("redirect transition already queued");
        }
        let string_constructor =
            method.method().name == ".ctor" && method.parent.has_type_name("System.String");
        let count = method.signature().parameters.len()
            + usize::from(method.signature().instance && !string_constructor);
        let destination = match destination {
            Some(destination) => destination,
            None => match self.redirect_destination_for_count(count) {
                Ok(destination) => destination,
                Err(error) => return StepResult::Error(error),
            },
        };
        match self.retain_invocation(method, generics, destination, count, return_contract) {
            Ok(invocation) => self.enqueue_invocation(invocation),
            Err(result) => result,
        }
    }

    fn retain_invocation(
        &mut self,
        method: MethodDescription,
        generics: GenericLookup,
        destination: dotnet_vm_data::FrameReturnDestination,
        argument_count: usize,
        return_contract: Option<super::context::InvocationResultShape>,
    ) -> Result<super::context::PendingInvocation<'gc>, StepResult> {
        let Some(caller) = self.frame_stack.frames.last() else {
            return Err(StepResult::internal_error(
                "invocation has no live caller frame",
            ));
        };
        if caller.stack_height.as_usize() < argument_count {
            return Err(StepResult::internal_error(
                "invocation argument window underflow",
            ));
        }
        let caller_address = dotnet_vm_data::FrameAddress {
            segment: caller.segment,
            frame: caller.identity,
        };
        let instruction = caller.state.ip;
        let caller_depth = self.frame_stack.len();
        let mut arguments = self.pop_multiple(argument_count);
        // INVARIANT: F6.NativePointerDescriptor — static addresses are re-resolved from their
        // owner and offset when the retained target is dispatched after a collection.
        for value in &mut arguments {
            if let StackValue::ManagedPtr(pointer) = value
                && matches!(
                    pointer.origin(),
                    dotnet_value::pointer::PointerOrigin::Static(_)
                )
            {
                *pointer = dotnet_value::pointer::ManagedPtr::from_info_full(
                    dotnet_value::pointer::ManagedPtrInfo {
                        address: None,
                        origin: pointer.origin().clone(),
                        offset: pointer.pointer_offset(),
                    },
                    pointer.inner_type(),
                    pointer.is_pinned(),
                )
                .into();
            }
        }
        Ok(super::context::PendingInvocation {
            method: crate::CollectableMethodDescription(method),
            generics,
            arguments,
            destination,
            return_contract,
            initialization: super::context::InvocationInitialization::Unchecked,
            caller: caller_address,
            caller_depth,
            instruction,
            stack_height: self.top_of_stack(),
        })
    }

    pub(crate) fn enqueue_invocation(
        &mut self,
        invocation: super::context::PendingInvocation<'gc>,
    ) -> StepResult {
        if self.call_state.pending_invocation.is_some() {
            return StepResult::internal_error("redirect transition already queued");
        }
        self.call_state.pending_invocation = Some(invocation);
        StepResult::InvocationQueued
    }

    pub(crate) fn prepare_method_initialization(
        &mut self,
        method: &MethodDescription,
        lookup: &GenericLookup,
        invocation: &super::context::CallInvocation,
    ) -> StepResult {
        let target = match self.method_initialization_target(method, lookup) {
            Ok(target) => target,
            Err(error) => return StepResult::Error(error),
        };
        let Some(target) = target else {
            return StepResult::Continue;
        };

        let signature = method.signature();
        let string_constructor =
            method.method().name == ".ctor" && method.parent.has_type_name("System.String");
        let argument_count =
            signature.parameters.len() + usize::from(signature.instance && !string_constructor);
        let pending = match self.retain_invocation(
            method.clone(),
            lookup.clone(),
            invocation.destination,
            argument_count,
            Some(super::context::InvocationResultShape::from_has_result(
                string_constructor || signature.return_type.1.is_some(),
            )),
        ) {
            Ok(invocation) => invocation,
            Err(result) => return result,
        };
        self.initialize_type_then(
            target,
            lookup,
            Some(super::context::InitializerResumeTarget::Invocation(pending)),
        )
    }

    pub(crate) fn method_initialization_target(
        &self,
        method: &MethodDescription,
        lookup: &GenericLookup,
    ) -> Result<Option<TypeDescription>, crate::error::VmError> {
        // ECMA-335 §II.10.5.3.3: initialize before static, value-type instance,
        // and constructor calls when the type is not beforefieldinit.
        if method.parent.before_field_init() {
            return Ok(None);
        }
        let is_static = !method.signature().instance;
        let is_value_type = method
            .parent
            .clone()
            .is_value_type(&self.current_context())?;
        if !(is_static || is_value_type || method.method().name == ".ctor") {
            return Ok(None);
        }
        // Static storage is keyed per declaring-type instantiation, so the ready check trims
        // the call-site generics exactly as `initialize_type_then` does; a method-generic call
        // would otherwise never observe its type as initialized.
        let key = crate::stack::native_effects::initializer_key(&method.parent, lookup);
        let state = self.shared.statics.get_init_state(method.parent, &key);
        if state == crate::statics::InitState::Initialized
            || state == crate::statics::InitState::Initializing(self.thread_id().as_u64())
        {
            Ok(None)
        } else {
            Ok(Some(method.parent))
        }
    }

    pub(super) fn method_info_for_dispatch(
        &self,
        method: MethodDescription,
        lookup: &GenericLookup,
    ) -> Result<MethodInfo<'static>, crate::error::VmError> {
        self.shared
            .caches
            .get_method_info(method, lookup, self.shared.clone())
            .map_err(Into::into)
    }

    fn is_owned_managed_initializer(
        &self,
        method: &MethodDescription,
        lookup: &GenericLookup,
    ) -> bool {
        let signature = method.signature();
        if method.method().name != ".cctor"
            || !method.method().runtime_special_name
            || method.method().pinvoke.is_some()
            || signature.instance
            || !signature.parameters.is_empty()
            || method.body().is_none()
        {
            return false;
        }

        let key = crate::stack::native_effects::initializer_key(&method.parent, lookup);
        matches!(
            self.shared
                .statics
                .get_init_state(method.parent, &key),
            crate::statics::InitState::Initializing(owner)
                if owner == crate::stack::ops::ThreadOps::thread_id(self).as_u64()
        ) && !crate::intrinsics::metadata::may_intercept_cctor(method, self.loader())
    }

    fn dispatch_managed_method_frame(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
        invocation: super::context::CallInvocation,
    ) -> StepResult {
        let info = dotnet_vm_ops::vm_try!(self.method_info_for_dispatch(method, &lookup));
        dotnet_vm_ops::vm_try!(self.call_frame_with_invocation(info, lookup, invocation, None,));
        StepResult::FramePushed
    }

    pub(super) fn complete_immediate_dispatch(
        &self,
        destination: Option<dotnet_vm_data::FrameReturnDestination>,
        stack_base: crate::StackSlotIndex,
        has_return: bool,
    ) -> StepResult {
        let expected_top = stack_base.as_usize() + usize::from(has_return);
        if self.top_of_stack().as_usize() != expected_top {
            return StepResult::internal_error("synchronous invocation result shape mismatch");
        }
        match destination {
            Some(dotnet_vm_data::FrameReturnDestination::Caller {
                address,
                instruction,
                stack_height,
                stack_base: expected_base,
            }) => {
                let Some(caller) = self.frame_stack.frames.last() else {
                    return StepResult::internal_error(
                        "synchronous caller destination disappeared",
                    );
                };
                if address.segment != caller.segment
                    || address.frame != caller.identity
                    || instruction != caller.state.ip
                    || expected_base != stack_base
                    || caller.base.stack + stack_height != stack_base
                    || caller.stack_height.as_usize()
                        != stack_height.as_usize() + usize::from(has_return)
                {
                    return StepResult::internal_error(
                        "synchronous invocation return destination changed",
                    );
                }
            }
            Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) => {
                let Some((expected_return, base)) = self.native_return_contract(destination) else {
                    return StepResult::internal_error(
                        "synchronous invocation native destination changed",
                    );
                };
                if expected_return != has_return || base != stack_base {
                    return StepResult::internal_error(
                        "synchronous invocation native result contract changed",
                    );
                }
            }
            Some(dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment))
                if segment != self.frame_stack.segment_id() =>
            {
                return StepResult::internal_error("synchronous root destination changed");
            }
            Some(dotnet_vm_data::FrameReturnDestination::Unwind { .. }) => {
                return StepResult::internal_error(
                    "synchronous invocation cannot return to an unwind",
                );
            }
            Some(dotnet_vm_data::FrameReturnDestination::SegmentRoot(_)) => {}
            None => {}
        }
        StepResult::Continue
    }

    pub(crate) fn dispatch_resolved_method(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
        invocation: super::context::CallInvocation,
    ) -> StepResult {
        let signature = method.signature();
        // Preflight already ran. An owned, bodied .cctor with no possible interceptor
        // can go straight to the managed frame path.
        if self.is_owned_managed_initializer(&method, &lookup) {
            return self.dispatch_managed_method_frame(method, lookup, invocation);
        }

        let intrinsic_metadata = self
            .shared
            .caches
            .classify_intrinsic(&method, self.loader());
        // Instrumented benchmarks for current workloads report intrinsic_call_total=0.
        if vm_unlikely!(intrinsic_metadata.is_some()) {
            let metadata = intrinsic_metadata.expect("intrinsic metadata must exist");
            let argument_count = signature.parameters.len() + usize::from(signature.instance);
            let Some(base) = self.top_of_stack().checked_sub(argument_count) else {
                return StepResult::internal_error("synchronous invocation operand underflow");
            };
            let stack_base = base;
            let has_return = signature.return_type.1.is_some();
            let destination = Some(invocation.destination);
            #[cfg(test)]
            if crate::intrinsics::method_intrinsic_has_sync_retry(metadata.handler) {
                crate::stack::native_effects::SYNC_INVOCATION_SELECTIONS
                    .with(|selections| selections.set(selections.get() + 1));
            }
            let _profile = dotnet_profiler::activity(
                dotnet_profiler::Activity::Intrinsic,
                dotnet_profiler::Detail::method(crate::profiler_method(&method, &lookup)),
            );
            // Native entry selects and parks its own synchronous fallback. Only a direct
            // synchronous handler needs the dispatcher to retain a descriptor for retry.
            let result = if metadata.uses_native_entry {
                crate::intrinsics::dispatch_method_intrinsic(
                    metadata.handler,
                    self,
                    method,
                    &lookup,
                    dotnet_vm_ops::effects::NativeDispatchMode::CallWithDestination(
                        invocation.destination,
                    ),
                )
            } else {
                let native_depth = self.call_state.native.len();
                let result = crate::intrinsics::dispatch_method_intrinsic(
                    metadata.handler,
                    self,
                    method.clone(),
                    &lookup,
                    dotnet_vm_ops::effects::NativeDispatchMode::CallWithDestination(
                        invocation.destination,
                    ),
                );
                if matches!(result, StepResult::Yield)
                    && self.call_state.native.len() == native_depth
                    && self.call_state.pending_sync_invocation.is_none()
                {
                    let backend = self.selected_sync_backend(
                        method,
                        &lookup,
                        metadata.handler,
                        argument_count,
                        has_return,
                        stack_base,
                        destination,
                        None,
                    );
                    return self.retain_yielded_sync_invocation(backend);
                }
                result
            };
            return match result {
                StepResult::Continue => {
                    self.complete_immediate_dispatch(destination, stack_base, has_return)
                }
                other => other,
            };
        }

        if method.method().pinvoke.is_some() {
            let argument_count = signature.parameters.len() + usize::from(signature.instance);
            let Some(base) = self.top_of_stack().checked_sub(argument_count) else {
                return StepResult::internal_error("P/Invoke operand underflow");
            };
            let shared = self.shared.clone();
            let detail = dotnet_profiler::Detail::method(crate::profiler_method(&method, &lookup));
            let _profile = dotnet_profiler::activity(dotnet_profiler::Activity::PInvoke, detail);
            return match dotnet_pinvoke::prepare_call(self, &method, &shared.pinvoke) {
                Ok(prepared) => {
                    self.queue_native_call(prepared, detail, invocation.destination, base)
                }
                Err(step) => step,
            };
        }

        if method.body().is_none() {
            if let Some(result) =
                self.try_start_multicast(method.clone(), &lookup, invocation.destination)
            {
                return result;
            }
            let delegate_result = dotnet_intrinsics_delegates::try_delegate_dispatch(
                self,
                method.clone(),
                &lookup,
                invocation.destination,
            );
            if let Some(result) = delegate_result {
                return result;
            }

            // Some interface implementation bodies use `call` to reach an abstract
            // virtual/interface slot. Resolve those like a last-chance callvirt
            // instead of executing the declaration itself.
            if let Some(result) = self.try_dispatch_no_body_abstract_virtual(
                method.clone(),
                lookup.clone(),
                invocation.destination,
            ) {
                return result;
            }

            return no_body_in_executing_method_step_result(&method);
        }

        self.dispatch_managed_method_frame(method, lookup, invocation)
    }

    fn try_dispatch_no_body_abstract_virtual(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
        destination: dotnet_vm_data::FrameReturnDestination,
    ) -> Option<StepResult> {
        let signature = method.signature();
        if !signature.instance
            || !method.method().virtual_member
            || !method.method().abstract_member
        {
            return None;
        }

        let receiver_offset = signature.parameters.len();
        let num_args = 1 + receiver_offset;
        let this_value = self.peek_stack_at(receiver_offset);
        let this_type = match this_value {
            StackValue::ObjectRef(ObjectRef(None)) => {
                self.drop_top(num_args);
                return Some(
                    self.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG),
                );
            }
            StackValue::ObjectRef(ObjectRef(Some(o))) => {
                match self.resolver().get_heap_description(o) {
                    Ok(v) => v,
                    Err(e) => return Some(StepResult::Error(e.into())),
                }
            }
            StackValue::ManagedPtr(m) => m.inner_type(),
            rest => {
                self.drop_top(num_args);
                return Some(StepResult::type_error(
                    "ObjectRef or ManagedPtr",
                    format!("{:?}", rest),
                ));
            }
        };

        let mut dispatch_lookup = lookup;
        self.merge_receiver_lookup_for_virtual_dispatch(receiver_offset, &mut dispatch_lookup);

        let resolved = match self.resolver().resolve_virtual_method(
            method.clone(),
            this_type,
            &dispatch_lookup,
        ) {
            Ok(v) => v,
            Err(e) => {
                if let Some(result) = self.try_interface_method_not_found_invalid_cast(
                    &method,
                    &this_type,
                    &dispatch_lookup,
                    &e,
                ) {
                    return Some(result);
                }
                return Some(StepResult::Error(e.into()));
            }
        };

        if resolved == method {
            return None;
        }

        self.rebind_lookup_to_resolved_method(&mut dispatch_lookup, &resolved);
        #[cfg(test)]
        crate::dispatch::ABSTRACT_REDIRECTS.with(|count| count.set(count.get() + 1));
        let has_return = signature.return_type.1.is_some();
        Some(self.queue_redirect_with_contract(
            resolved,
            dispatch_lookup,
            Some(super::context::InvocationResultShape::from_has_result(
                has_return,
            )),
            Some(destination),
        ))
    }

    fn try_interface_method_not_found_invalid_cast(
        &mut self,
        base_method: &MethodDescription,
        this_type: &TypeDescription,
        lookup: &GenericLookup,
        err: &TypeResolutionError,
    ) -> Option<StepResult> {
        if !matches!(err, TypeResolutionError::MethodNotFound(_)) {
            return None;
        }

        if !matches!(base_method.parent.definition().flags.kind, Kind::Interface) {
            return None;
        }

        let receiver_type = concrete_from_type_description_and_lookup(this_type, lookup);
        let interface_type = concrete_from_method_parent(base_method);
        match self
            .loader()
            .comparer()
            .is_assignable_to(&receiver_type, &interface_type)
        {
            Ok(true) => None,
            Ok(false) => Some(
                self.throw_by_name_with_message("System.InvalidCastException", INVALID_CAST_MSG),
            ),
            Err(error) => Some(StepResult::Error(error.into())),
        }
    }

    #[inline]
    fn unified_dispatch_common(
        &mut self,
        target: UnifiedDispatchTarget<'_>,
        this_type: Option<TypeDescription>,
        dispatch_label: &str,
        dispatch_fn: fn(&mut Self, MethodDescription, GenericLookup, usize) -> StepResult,
    ) -> StepResult {
        tracing::debug!(
            "{}: pre_resolved={}, this_type={:?}",
            dispatch_label,
            matches!(&target, UnifiedDispatchTarget::Resolved(..)),
            this_type
        );

        let (resolved, mut lookup) = match target {
            UnifiedDispatchTarget::Source(source) => {
                let context = self.current_context();
                match self.resolver().find_generic_method(source, &context) {
                    Ok(MethodTokenTarget::Method(method, lookup)) => (method, lookup),
                    // The VES runs an accessor in place, so there is no frame to push or, for a
                    // tail call, to replace.
                    Ok(MethodTokenTarget::ArrayAccessor(target)) => {
                        return call_accessor(self, &target, ElementTypeCheck::Exact);
                    }
                    Err(e) => return StepResult::Error(e.into()),
                }
            }
            UnifiedDispatchTarget::Resolved(method, lookup) => (method, lookup),
        };

        let resolved_signature = resolved.signature();
        let argument_count =
            resolved_signature.parameters.len() + usize::from(resolved_signature.instance);
        if resolved_signature.calling_convention == CallingConvention::Vararg {
            return self.throw_by_name_with_message(
                "System.InvalidProgramException",
                "Vararg calling convention not supported.",
            );
        }

        if this_type.is_some() {
            self.merge_receiver_lookup_for_virtual_dispatch(
                resolved_signature.parameters.len(),
                &mut lookup,
            );
        }

        let had_receiver = this_type.is_some();
        #[cfg(feature = "validation-all")]
        let mut shadow_method = None;
        let final_method = if let Some(this_type) = this_type {
            #[cfg(feature = "validation-all")]
            if vmt_dispatch_shadow_enabled() {
                crate::resolver::take_vmt_cache_hit();
            }
            match self
                .resolver()
                .resolve_virtual_method(resolved.clone(), this_type, &lookup)
            {
                Ok(v) => {
                    #[cfg(feature = "validation-all")]
                    if vmt_dispatch_shadow_enabled() && crate::resolver::take_vmt_cache_hit() {
                        let uncached = crate::resolver::with_uncached_vmt(|| {
                            self.resolver().resolve_virtual_method(
                                resolved.clone(),
                                this_type,
                                &lookup,
                            )
                        })
                        .expect("uncached VMT resolution failed during dispatch shadow check");
                        shadow_method = Some(uncached);
                    }
                    v
                }
                Err(e) => {
                    if let Some(result) = self.try_interface_method_not_found_invalid_cast(
                        &resolved, &this_type, &lookup, &e,
                    ) {
                        return result;
                    }
                    return StepResult::Error(e.into());
                }
            }
        } else {
            resolved
        };

        if had_receiver {
            #[cfg(feature = "validation-all")]
            let shadow_lookup = shadow_method.as_ref().map(|_| lookup.clone());
            self.rebind_lookup_to_resolved_method(&mut lookup, &final_method);
            #[cfg(feature = "validation-all")]
            if let (Some(shadow_method), Some(mut shadow_lookup)) = (shadow_method, shadow_lookup) {
                self.rebind_lookup_to_resolved_method(&mut shadow_lookup, &shadow_method);
                assert_eq!(
                    final_method, shadow_method,
                    "cached VMT method differs from uncached dispatch"
                );
                assert_eq!(
                    lookup, shadow_lookup,
                    "cached VMT dispatch lookup differs from uncached dispatch"
                );
                crate::resolver::record_vmt_dispatch_shadow_check();
            }
        }

        dispatch_fn(self, final_method, lookup, argument_count)
    }

    fn rebind_lookup_to_resolved_method(
        &self,
        lookup: &mut GenericLookup,
        final_method: &MethodDescription,
    ) {
        let parent_arity = final_method.parent.definition().generic_parameters.len();
        if parent_arity == 0 {
            lookup.set_type_generics(Vec::new().into());
            return;
        }

        if final_method.parent_generics.type_generics.len() == parent_arity {
            lookup.set_type_generics(final_method.parent_generics.type_generics.clone());
            return;
        }

        // Fallback for edge cases where virtual resolution returns the right method but
        // an incomplete declaring-type lookup. Preserve receiver-instantiated generics,
        // trimmed to the declaring type's arity.
        let type_generics = lookup
            .type_generics
            .iter()
            .take(parent_arity)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        lookup.set_type_generics(type_generics);
    }

    fn merge_receiver_lookup_for_virtual_dispatch(
        &self,
        receiver_offset: usize,
        lookup: &mut GenericLookup,
    ) {
        // Virtual/interface calls can originate from non-generic call sites (e.g. IEnumerator)
        // while the receiver object itself is a closed generic type. Preserve that receiver
        // generic context for downstream field/type resolution when caller lookup is empty.
        let this_value = self.peek_stack_at(receiver_offset);

        let receiver_lookup = match this_value {
            StackValue::ObjectRef(ObjectRef(Some(obj))) => {
                receiver_object_generics(ObjectRef(Some(obj)))
            }
            StackValue::ManagedPtr(ptr) => match ptr.origin().owner() {
                Some(owner) => receiver_object_generics(owner),
                None => GenericLookup::default(),
            },
            _ => GenericLookup::default(),
        };

        if !receiver_lookup.type_generics.is_empty() {
            // For instance/virtual dispatch the receiver's instantiated type arguments are
            // authoritative for `!0`, `!1`, ... on the target method's declaring type.
            // Preserve them even when the caller already has same-arity type generics from an
            // unrelated generic context (e.g. Expression<TDelegate>), otherwise `typeof(!0)` in
            // the callee can resolve against the caller and leak incorrect runtime types.
            lookup.set_type_generics(receiver_lookup.type_generics);
        }
    }

    fn should_honor_tail_call(&self, arg_count: usize) -> bool {
        let frame = self.frame_stack.current_frame();

        // ECMA-335: tail. is ignored when exiting a synchronized method.
        if frame.state.info_handle.source.method().synchronized {
            return false;
        }

        // Avoid tail-call frame replacement for special frames that have deferred-return semantics
        // in `return_frame()` (cctor initialization, finalizer processing, native returns,
        // runtime-async bodies, etc.).
        if frame.state.info_handle.is_cctor
            || frame.is_finalizer
            || matches!(
                frame.return_destination,
                Some(dotnet_vm_data::FrameReturnDestination::Native(_))
            )
            || frame.constructor_result.is_some()
            || !matches!(frame.async_entry, dotnet_vm_data::AsyncEntry::None)
        {
            return false;
        }

        // ECMA-335: tail. call must be immediately followed by `ret`.
        let ip = frame.state.ip;
        let instrs = frame.state.info_handle.instructions;
        if ip + 1 >= instrs.len() {
            return false;
        }
        if !matches!(instrs[ip + 1], Instruction::Return) {
            return false;
        }

        // ECMA-335: stack must be empty except for the call arguments.
        if frame.stack_height != crate::StackSlotIndex::new(arg_count) {
            return false;
        }

        // ECMA-335: cannot be used to transfer control out of try/filter/catch/finally blocks.
        !frame
            .state
            .info_handle
            .exceptions
            .iter()
            .any(|section| section.contains(ip))
    }

    fn dispatch_method_tail(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult {
        // If we can't safely tail-call, fall back to the regular call path.
        if self
            .shared
            .caches
            .classify_intrinsic(&method, self.loader())
            .is_some()
        {
            return self.dispatch_method(method, lookup);
        }
        if method.method().pinvoke.is_some() {
            return self.dispatch_method(method, lookup);
        }

        if method.body().is_none() {
            // Delegate dispatch may emulate a call without a managed body; do not attempt to
            // tail-call optimize it.
            return self.dispatch_method(method, lookup);
        }

        let info = dotnet_vm_ops::vm_try!(self.method_info_for_dispatch(method, &lookup));

        let arg_count = info.signature.instance as usize + info.signature.parameters.len();
        if !self.should_honor_tail_call(arg_count) {
            dotnet_vm_ops::vm_try!(self.call_frame(info, lookup));
            return StepResult::FramePushed;
        }

        // Preserve the call arguments.
        let (args_base, clear_from, old_top, inherited_destination) = {
            let frame = self.frame_stack.current_frame();
            (
                frame.base.stack,
                frame.base.arguments,
                self.evaluation_stack.top_of_stack(),
                frame.return_destination,
            )
        };
        self.copy_slots_into_call_args_buffer(args_base, arg_count);
        let mut args = std::mem::take(&mut self.call_state.arguments);

        // Pop/discard the current frame and clear its stack slots.
        if !self.pop_frame_with_trace() {
            panic_tail_call_requires_current_frame();
        }

        for i in clear_from.as_usize()..old_top.as_usize() {
            self.evaluation_stack
                .set_slot(crate::StackSlotIndex::new(i), StackValue::null());
        }
        self.evaluation_stack.truncate(clear_from);

        // Re-push arguments onto the (now) caller stack, or directly onto the eval stack if this
        // was the last frame.
        if self.frame_stack.current_frame_opt_mut().is_some() {
            for a in args.drain(..) {
                self.push(a);
            }
        } else {
            for a in args.drain(..) {
                self.evaluation_stack.push(a);
            }
        }
        self.call_state.arguments = args;

        let destination = inherited_destination.unwrap_or_else(|| {
            dotnet_vm_data::FrameReturnDestination::SegmentRoot(self.frame_stack.segment_id())
        });
        dotnet_vm_ops::vm_try!(self.call_frame_with_invocation(
            info,
            lookup,
            super::context::CallInvocation::call(destination),
            None,
        ));
        StepResult::FramePushed
    }

    fn dispatch_method_jmp(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult {
        let target_sig = method.signature();
        let (arg_count, clear_from) = {
            let frame = self.frame_stack.current_frame();

            // ECMA-335: evaluation stack shall be empty.
            if frame.stack_height != crate::StackSlotIndex::new(0) {
                return StepResult::Error(crate::error::VmError::Execution(
                    crate::error::ExecutionError::Aborted(
                        "jmp requires empty evaluation stack".into(),
                    ),
                ));
            }

            // ECMA-335: cannot be used to transfer control out of
            // try/filter/catch/fault/finally blocks.
            let ip = frame.state.ip;
            if frame
                .state
                .info_handle
                .exceptions
                .iter()
                .any(|section| section.contains(ip))
            {
                return StepResult::Error(crate::error::VmError::Execution(
                    crate::error::ExecutionError::Aborted(
                        "jmp out of a try block or exception handler".into(),
                    ),
                ));
            }

            // Signature matching check
            let current_sig = &frame.state.info_handle.signature;

            let loader = self.loader_arc();
            let comparer = dotnet_types::comparer::TypeComparer::new(loader.as_ref());
            let res_ctx = self.current_context();
            let res_s = &res_ctx.resolution;

            if !comparer.signatures_equal(
                res_s,
                current_sig,
                Some(res_ctx.generics), // Current generics
                res_s,
                target_sig,
                Some(&lookup), // Target generics
            ) {
                return StepResult::Error(crate::error::VmError::Execution(
                    crate::error::ExecutionError::Aborted("jmp signature mismatch".into()),
                ));
            }

            (
                target_sig.instance as usize + target_sig.parameters.len(),
                frame.base.arguments,
            )
        };

        // Argument homes are authoritative after starg or an indirect write.
        self.call_state.arguments.clear();
        for index in 0..arg_count {
            let value = self.get_argument(crate::ArgumentIndex::new(index));
            self.call_state.arguments.push(value);
        }
        let mut args = std::mem::take(&mut self.call_state.arguments);

        let constructor_result = self
            .frame_stack
            .current_frame_mut()
            .constructor_result
            .take();
        let return_destination = self
            .frame_stack
            .current_frame_mut()
            .return_destination
            .take();

        // Discard the current frame and its locals/eval stack
        let old_top = self.evaluation_stack.top_of_stack();

        if !self.pop_frame_with_trace() {
            panic_jmp_requires_current_frame();
        }

        for i in clear_from.as_usize()..old_top.as_usize() {
            self.evaluation_stack
                .set_slot(crate::StackSlotIndex::new(i), StackValue::null());
        }
        self.evaluation_stack.truncate(clear_from);

        // Push arguments back onto the stack for the new call
        for a in args.drain(..) {
            self.push(a);
        }
        self.call_state.arguments = args;

        // Push new frame
        let info = dotnet_vm_ops::vm_try!(self.method_info_for_dispatch(method, &lookup));

        let destination = return_destination.unwrap_or_else(|| {
            dotnet_vm_data::FrameReturnDestination::SegmentRoot(self.frame_stack.segment_id())
        });
        dotnet_vm_ops::vm_try!(self.call_frame_with_invocation(
            info,
            lookup,
            super::context::CallInvocation::call(destination),
            constructor_result,
        ));
        StepResult::FramePushed
    }
}
