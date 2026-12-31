use super::objects::array_accessors::unsupported_accessor;
use crate::{StepResult, resolution::ValueResolution, stack::ops::VesOps};
use dotnet_assemblies::support_contract::SupportSlotOps;
use dotnet_macros::dotnet_instruction;
use dotnet_runtime_resolver::MethodTokenTarget;
use dotnet_types::WellKnown;
use dotnet_value::StackValue;
use dotnetdll::prelude::*;

#[dotnet_instruction(LoadMethodPointer(param0))]
pub fn ldftn<'gc, T: VesOps<'gc>>(ctx: &mut T, param0: &MethodSource) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(
        ctx.resolver()
            .find_generic_method(param0, &ctx.current_context())
    );
    let (method, lookup) = match target {
        MethodTokenTarget::Method(method, lookup) => (method, lookup),
        MethodTokenTarget::ArrayAccessor(target) => return unsupported_accessor("ldftn", &target),
    };

    let index = ctx.get_runtime_method_index(method, lookup);
    ctx.push_isize(dotnet_types::runtime::managed_method_pointer(index));
    StepResult::Continue
}

#[dotnet_instruction(LoadVirtualMethodPointer { param0, skip_null_check })]
pub fn ldvirtftn<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    param0: &MethodSource,
    skip_null_check: bool,
) -> StepResult {
    let obj = dotnet_vm_ops::vm_try!(vm_pop!(ctx).try_as_object_ref());
    if !skip_null_check && obj.0.is_none() {
        return ctx.throw_by_name_with_message(
            "System.NullReferenceException",
            "Object reference not set to an instance of an object.",
        );
    }

    let target = dotnet_vm_ops::vm_try!(
        ctx.resolver()
            .find_generic_method(param0, &ctx.current_context())
    );
    let (base_method, mut lookup) = match target {
        MethodTokenTarget::Method(method, lookup) => (method, lookup),
        MethodTokenTarget::ArrayAccessor(target) => {
            return unsupported_accessor("ldvirtftn", &target);
        }
    };

    let this_type = dotnet_vm_ops::vm_try!(ctx.get_heap_description(obj));

    // Virtual dispatch
    let resolved_method = dotnet_vm_ops::vm_try!(ctx.resolver().resolve_virtual_method(
        base_method,
        this_type,
        &lookup
    ));

    // Enrich the stored lookup with the receiver's instantiated type generics and rebind to
    // the resolved declaring-type arity. Without this, a method reference through a base-class
    // type (e.g. EnumerableSorter`1) loses the subclass type arguments (e.g. TKey on
    // EnumerableSorter`2), causing GenericIndexOutOfBounds when the delegate is later invoked.
    ctx.rebind_lookup_for_ldftn(&mut lookup, &obj, &resolved_method);

    let index = ctx.get_runtime_method_index(resolved_method, lookup);
    ctx.push_isize(dotnet_types::runtime::managed_method_pointer(index));
    StepResult::Continue
}

#[dotnet_instruction(LoadTokenType(param0))]
pub fn ldtoken_type<'gc, T: VesOps<'gc>>(ctx: &mut T, param0: &MethodType) -> StepResult {
    // Resolve before constructing the runtime type: its infallible fallback otherwise loses
    // type-load errors.
    let concrete = dotnet_vm_ops::vm_try!(ctx.current_context().make_concrete(param0));
    if matches!(concrete.get(), BaseType::Type { .. }) {
        dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(concrete));
    }
    let runtime_type = {
        let res_ctx = ctx.current_context();
        ctx.make_runtime_type(&res_ctx, param0)
    };

    #[cfg(feature = "multithreading")]
    if let Some(step) =
        ctx.await_token_object(crate::stack::ops::ReflectionObjectKey::Type(&runtime_type))
    {
        return step;
    }
    let rt_obj = ctx.get_runtime_type(runtime_type);

    let result = dotnet_vm_ops::vm_try!(complete_type_token(ctx, rt_obj));
    ctx.push(result);
    StepResult::Continue
}

pub(crate) fn complete_type_token<'gc>(
    ctx: &mut impl VesOps<'gc>,
    rt_obj: dotnet_value::object::ObjectRef<'gc>,
) -> Result<StackValue<'gc>, dotnet_types::error::VmError> {
    let res_ctx = ctx.current_context();
    let rth = ctx.loader().corlib_wkt(WellKnown::RuntimeTypeHandle)?;
    let instance = res_ctx.new_object(rth)?;
    let field = ctx
        .loader()
        .rth_value_field(&instance.instance_storage, rth)
        .expect("validated RuntimeTypeHandle support slot");
    // SAFETY: F1.GcHandleRooted — The runtime type is live through its reflection cache, and the new
    // RuntimeTypeHandle is traced when placed on the evaluation stack.
    unsafe { field.write_reference(rt_obj) };

    Ok(StackValue::ValueType(Box::new(instance)))
}

#[dotnet_instruction(LoadTokenMethod(param0))]
pub fn ldtoken_method<'gc, T: VesOps<'gc>>(ctx: &mut T, param0: &MethodSource) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(
        ctx.resolver()
            .find_generic_method(param0, &ctx.current_context())
    );
    let (method, lookup) = match target {
        MethodTokenTarget::Method(method, lookup) => (method, lookup),
        MethodTokenTarget::ArrayAccessor(target) => {
            return unsupported_accessor("ldtoken", &target);
        }
    };

    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.await_token_object(crate::stack::ops::ReflectionObjectKey::Method(
        &method, &lookup,
    )) {
        return step;
    }
    let method_obj = ctx.get_runtime_method_obj(method, lookup);

    let result = dotnet_vm_ops::vm_try!(complete_method_token(ctx, method_obj));
    ctx.push(result);
    StepResult::Continue
}

pub(crate) fn complete_method_token<'gc>(
    ctx: &mut impl VesOps<'gc>,
    method_obj: dotnet_value::object::ObjectRef<'gc>,
) -> Result<StackValue<'gc>, dotnet_types::error::VmError> {
    let res_ctx = ctx.current_context();
    let rmh = ctx.loader().corlib_wkt(WellKnown::RuntimeMethodHandle)?;
    let instance = res_ctx.new_object(rmh)?;
    let field = ctx
        .loader()
        .rmh_value_field(&instance.instance_storage, rmh)
        .expect("validated RuntimeMethodHandle support slot");
    // SAFETY: F1.GcHandleRooted — The method reference belongs to the current VM mutation, and
    // the new RuntimeMethodHandle is traced when placed on the evaluation stack.
    unsafe { field.write_reference(method_obj) };

    Ok(StackValue::ValueType(Box::new(instance)))
}

#[dotnet_instruction(LoadTokenField(param0))]
pub fn ldtoken_field<'gc, T: VesOps<'gc>>(ctx: &mut T, param0: &FieldSource) -> StepResult {
    let (field, lookup) = dotnet_vm_ops::vm_try!(ctx.locate_field(*param0));

    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.await_token_object(crate::stack::ops::ReflectionObjectKey::Field(
        &field, &lookup,
    )) {
        return step;
    }
    let field_obj = ctx.get_runtime_field_obj(field, lookup);

    let result = dotnet_vm_ops::vm_try!(complete_field_token(ctx, field_obj));
    ctx.push(result);
    StepResult::Continue
}

pub(crate) fn complete_field_token<'gc>(
    ctx: &mut impl VesOps<'gc>,
    field_obj: dotnet_value::object::ObjectRef<'gc>,
) -> Result<StackValue<'gc>, dotnet_types::error::VmError> {
    let res_ctx = ctx.current_context();
    let rfh = ctx.loader().corlib_wkt(WellKnown::RuntimeFieldHandle)?;
    let instance = res_ctx.new_object(rfh)?;
    let field = ctx
        .loader()
        .rfh_value_field(&instance.instance_storage, rfh)
        .expect("validated RuntimeFieldHandle support slot");
    // SAFETY: F1.GcHandleRooted — The reflected field object is live in the current mutation, and
    // the new RuntimeFieldHandle is traced when placed on the evaluation stack.
    unsafe { field.write_reference(field_obj) };

    Ok(StackValue::ValueType(Box::new(instance)))
}
