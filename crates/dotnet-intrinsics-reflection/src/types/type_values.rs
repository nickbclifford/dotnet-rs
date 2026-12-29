//! Which values a type accepts, for the support library's reflection classes.
use crate::ReflectionIntrinsicHost;
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_value::StackValue;
use dotnet_vm_data::StepResult;

/// Converts an argument to the type of the parameter it is passed to, as CoreLib's
/// `RuntimeType.CheckValue` does for `MethodBase.Invoke`: the same rules as for a method with a
/// metadata row. A `Nullable<T>` comes back as `null` or a boxed `T`.
#[dotnet_intrinsic("object System.RuntimeType::CheckValue(object)")]
pub fn intrinsic_runtime_type_check_value<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_obj();
    let target = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target))
        .to_concrete(ctx.loader().as_ref());
    let converted = match crate::methods::convert_to_type(ctx, value, &target) {
        Ok(StackValue::ObjectRef(reference)) => reference,
        Ok(value) => dotnet_vm_ops::vm_try!(ctx.box_value(&target, value)),
        Err(result) => return result,
    };
    ctx.push_obj(converted);
    StepResult::Continue
}

#[dotnet_intrinsic("bool System.RuntimeType::IsInstanceOfType(object)")]
pub fn intrinsic_runtime_type_is_instance_of_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let object = ctx.pop_obj();
    let target = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target));
    let is_instance =
        dotnet_vm_ops::vm_try!(crate::invoke_args::is_instance_of(ctx, object, &target));
    ctx.push_i32(i32::from(is_instance));
    StepResult::Continue
}

/// Whether an instance of the closed type `source` is one of the closed type `target`.
#[dotnet_intrinsic("bool System.RuntimeType::CanCastTo(System.Type)")]
pub fn intrinsic_runtime_type_can_cast_to<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let target = ctx.pop_obj();
    let source = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target));
    let source = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, source));
    let can_cast = dotnet_vm_ops::vm_try!(crate::invoke_args::can_cast(ctx, &source, &target));
    ctx.push_i32(i32::from(can_cast));
    StepResult::Continue
}
