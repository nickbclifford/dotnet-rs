//! Runtime-async methods (draft ECMA-335 I.8.4.5; `docs/plans/40-runtime-async.md`).
//!
//! Invoking a method that carries `MethodImplAttributes.Async` does not run its IL. The
//! invocation is saved in a heap object and handed to the support assembly's
//! `DotnetRs.RuntimeAsync.Start*` method for the declared return type, which produces the task.
//! `RuntimeAsync.Resume` runs the saved invocation.
use super::call_ops_impl::FrameEntry;
use crate::{
    MethodInfo, ResolutionContext, StepResult,
    stack::{context::VesContext, ops::EvalStackOps},
};
use dotnet_types::{
    TypeDescription,
    error::TypeResolutionError,
    generics::{GenericArgs, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, ObjectRef, OpaqueState},
};
use dotnet_vm_data::{AsyncReturn, FrameReturnDestination};
use dotnetdll::prelude::{BaseType, MethodMemberIndex, MethodType, ParameterType, TypeSource};
use std::sync::Arc;

/// An invocation that has not started: the method to run, with its arguments held as the
/// values of the [`OpaqueState`] this record belongs to.
struct AsyncStart {
    method: MethodInfo<'static>,
    generics: GenericLookup,
}

/// `DotnetRs.RuntimeAsync`'s start methods, one for each [`AsyncReturn`].
pub(crate) struct StartMethods {
    task: MethodDescription,
    task_of: MethodDescription,
    value_task: MethodDescription,
    value_task_of: MethodDescription,
}

impl StartMethods {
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
            task: method("StartTask")?,
            task_of: method("StartTaskOf")?,
            value_task: method("StartValueTask")?,
            value_task_of: method("StartValueTaskOf")?,
        })
    }

    fn for_kind(&self, kind: AsyncReturn) -> MethodDescription {
        match kind {
            AsyncReturn::Task => self.task.clone(),
            AsyncReturn::TaskOf => self.task_of.clone(),
            AsyncReturn::ValueTask => self.value_task.clone(),
            AsyncReturn::ValueTaskOf => self.value_task_of.clone(),
        }
    }
}

impl<'a, 'gc> VesContext<'a, 'gc> {
    fn start_methods(&self) -> Result<&StartMethods, crate::error::VmError> {
        if let Some(methods) = self.shared.async_start_methods.get() {
            return Ok(methods);
        }
        let methods = StartMethods::find(&self.shared.loader)?;
        Ok(self.shared.async_start_methods.get_or_init(|| methods))
    }

    /// The method arguments of the start method for `method`: the `T` of the `Task<T>` or
    /// `ValueTask<T>` it declares, in the invocation's generic context.
    fn start_method_generics(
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
        let start = self.start_methods()?.for_kind(kind);
        let start_generics = self.start_method_generics(&method, &generic_inst)?;
        let start = self.method_info_for_dispatch(start, &start_generics)?;

        let values = (0..num_args)
            .map(|index| self.evaluation_stack.get_slot(argument_base + index))
            .collect();
        let holder = ObjectRef::new(
            self.gc,
            HeapStorage::Opaque(Some(Box::new(OpaqueState {
                values,
                record: Arc::new(AsyncStart {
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

    /// `RuntimeAsync.Resume`: runs the invocation `frames` holds as a frame above the caller,
    /// which receives the value the method's IL returns as the result of the `Resume` call.
    pub(crate) fn resume_async_frames(&mut self, frames: ObjectRef<'gc>) -> StepResult {
        let Some(state) = frames.take_opaque(self.gc) else {
            return StepResult::internal_error(
                "RuntimeAsync.Resume: the object holds no suspended invocation",
            );
        };
        let OpaqueState { values, record } = *state;
        let Some(start) = record.downcast_ref::<AsyncStart>() else {
            return StepResult::internal_error(
                "RuntimeAsync.Resume: the object holds state of another kind",
            );
        };
        let num_args = values.len();
        let argument_base = self.evaluation_stack.top_of_stack();
        for value in values {
            self.push(value);
        }
        let destination = match self.redirect_destination_for_count(num_args) {
            Ok(destination) => destination,
            Err(error) => return StepResult::Error(error),
        };
        match self.install_invocation_frame(
            start.method.clone(),
            start.generics.clone(),
            argument_base,
            destination,
            FrameEntry::AsyncBody,
        ) {
            Ok(()) => StepResult::FramePushed,
            Err(error) => StepResult::Error(error),
        }
    }
}
