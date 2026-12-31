//! The array members the VES supplies, for the support library's reflection classes
//! (`DotnetRs.ArrayConstructorInfo` and `DotnetRs.ArrayMethodInfo`). Each function runs what
//! `newobj` or `call` of the member runs.
use crate::{
    StepResult,
    instructions::objects::array_accessors::{ElementTypeCheck, call_accessor, construct_array},
    stack::ops::VesOps,
};
use dotnet_intrinsics_reflection::{common::resolve_runtime_type, methods::convert_to_type};
use dotnet_macros::dotnet_intrinsic;
use dotnet_runtime_resolver::{ArrayAccessor, ArrayAccessorTarget};
use dotnet_types::{
    WellKnown,
    generics::{ArrayKind, ConcreteType, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    object::{ObjectRef, Vector},
};
use dotnet_vm_ops::{SupportSlotOps, step_try, vm_try};

/// The member of the array type `array` (a `RuntimeType`) that `accessor` picks from the type's
/// kind and element.
fn target<'gc, T: VesOps<'gc>>(
    ctx: &T,
    array: ObjectRef<'gc>,
    accessor: impl FnOnce(ArrayKind, &ConcreteType) -> Option<ArrayAccessor>,
) -> Result<ArrayAccessorTarget, StepResult> {
    let array = resolve_runtime_type(ctx, array)
        .map_err(|error| StepResult::Error(error.into()))?
        .to_concrete(ctx.loader().as_ref());
    let array = ctx
        .current_context()
        .normalize_type(array)
        .map_err(|error| StepResult::Error(error.into()))?;
    array
        .as_array()
        .and_then(|(kind, element)| {
            Some(ArrayAccessorTarget {
                accessor: accessor(kind, element)?,
                kind,
                element: element.clone(),
            })
        })
        .ok_or_else(|| StepResult::internal_error("the type has no such array accessor"))
}

fn pop_int32s<'gc, T: VesOps<'gc>>(ctx: &mut T) -> Result<Vec<i32>, StepResult> {
    ctx.pop_obj()
        .try_as_vector(|v: &Vector<'gc>| v.int32_elements().collect())
        .map_err(|error| StepResult::Error(error.into()))
}

fn push_int32s<'gc, T: VesOps<'gc>>(ctx: &mut T, values: &[i32]) {
    for value in values {
        ctx.push_i32(*value);
    }
}

#[dotnet_intrinsic("static object DotnetRs.ArrayAccessors::Construct(System.Type, int[])")]
pub fn construct<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let arguments = step_try!(pop_int32s(ctx));
    let array_type = ctx.pop_obj();
    let target = step_try!(target(ctx, array_type, |kind, element| {
        ArrayAccessor::constructor(kind, element, arguments.len())
    }));
    push_int32s(ctx, &arguments);
    construct_array(ctx, &target)
}

/// Runs `Get`, whose result it boxes, on operands that are already popped.
fn get_boxed<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    target: &ArrayAccessorTarget,
    array: ObjectRef<'gc>,
    indices: &[i32],
) -> StepResult {
    debug_assert_eq!(target.accessor, ArrayAccessor::Get);
    ctx.push_obj(array);
    push_int32s(ctx, indices);
    let result = call_accessor(ctx, target, ElementTypeCheck::Exact);
    if !matches!(result, StepResult::Continue) {
        return result;
    }
    match ctx.pop() {
        StackValue::ObjectRef(element) => ctx.push_obj(element),
        value => {
            let boxed = vm_try!(ctx.box_value(&target.element, value));
            ctx.push_obj(boxed);
        }
    }
    StepResult::Continue
}

#[dotnet_intrinsic("static object DotnetRs.ArrayAccessors::Get(System.Type, object, int[])")]
pub fn get<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let indices = step_try!(pop_int32s(ctx));
    let array = ctx.pop_obj();
    let array_type = ctx.pop_obj();
    let target = step_try!(target(ctx, array_type, |_, _| Some(ArrayAccessor::Get)));
    get_boxed(ctx, &target, array, &indices)
}

/// `Address`, returning the element the pointer points to: a pointer can't be boxed.
#[dotnet_intrinsic("static object DotnetRs.ArrayAccessors::Address(System.Type, object, int[])")]
pub fn address<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let indices = step_try!(pop_int32s(ctx));
    let array = ctx.pop_obj();
    let array_type = ctx.pop_obj();
    let mut target = step_try!(target(ctx, array_type, |_, _| Some(ArrayAccessor::Address)));
    // `Address` for its checks, then `Get` to read through the pointer.
    ctx.push_obj(array);
    push_int32s(ctx, &indices);
    let result = call_accessor(ctx, &target, ElementTypeCheck::Exact);
    if !matches!(result, StepResult::Continue) {
        return result;
    }
    let _pointer = ctx.pop();
    target.accessor = ArrayAccessor::Get;
    get_boxed(ctx, &target, array, &indices)
}

/// `Set` of a value that `RuntimeType.CheckValue` returned for the element type.
#[dotnet_intrinsic("static void DotnetRs.ArrayAccessors::Set(System.Type, object, int[], object)")]
pub fn set<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_obj();
    let indices = step_try!(pop_int32s(ctx));
    let array = ctx.pop_obj();
    let array_type = ctx.pop_obj();
    let target = step_try!(target(ctx, array_type, |_, _| Some(ArrayAccessor::Set)));
    let value = step_try!(convert_to_type(ctx, value, &target.element));
    ctx.push_obj(array);
    push_int32s(ctx, &indices);
    ctx.push(value);
    call_accessor(ctx, &target, ElementTypeCheck::Exact)
}

/// A handle that `MethodBase.GetMethodFromHandle` turns back into `method`.
#[dotnet_intrinsic(
    "static System.RuntimeMethodHandle DotnetRs.ArrayAccessors::HandleOf(System.Reflection.MethodBase)"
)]
pub fn handle_of<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let method = ctx.pop_obj();
    let handle_type = vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeMethodHandle));
    let handle = vm_try!(ctx.new_object(handle_type));
    let field = ctx
        .loader()
        .rmh_value_field(&handle.instance_storage, handle_type)
        .expect("validated RuntimeMethodHandle support slot");
    // SAFETY: F1.GcHandleRooted — The method reference belongs to the current VM mutation, and
    // the new RuntimeMethodHandle is traced when placed on the evaluation stack.
    unsafe { field.write_reference(method) };
    ctx.push(StackValue::ValueType(Box::new(handle)));
    StepResult::Continue
}
