use crate::UnsafeIntrinsicHost;
use dotnet_macros::{dotnet_intrinsic, dotnet_intrinsic_field};
use dotnet_types::{
    error::ExecutionError,
    generics::GenericLookup,
    members::{FieldDescription, MethodDescription},
};
use dotnet_value::{
    StackValue,
    layout::{FieldLayoutManager, HasLayout, LayoutManager},
    stack_value::stack_value_kind,
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::ops::{EvalStackOps, TypedStackOps};

/// The address a `T&` or `void*` operand holds when it is not a managed pointer.
///
/// Only values that are already raw addresses have one. A typed reference is rejected: its
/// byref names owned storage, and returning that address here would not mark it exposed.
pub(super) fn raw_address(val: &StackValue<'_>) -> Result<*mut u8, ExecutionError> {
    match val {
        StackValue::NativeInt(_) | StackValue::UnmanagedPtr(_) => Ok(val.as_ptr()),
        other => Err(ExecutionError::TypeMismatch {
            expected: "pointer",
            actual: stack_value_kind(other).into(),
        }),
    }
}

pub(super) fn offset_ptr<'gc>(
    val: StackValue<'gc>,
    byte_offset: isize,
) -> Result<StackValue<'gc>, ExecutionError> {
    if let StackValue::ManagedPtr(m) = val {
        let new_m = m.into_inner().checked_offset(byte_offset).map_err(|error| {
            ExecutionError::NotImplemented(
                format!(
                    "managed pointer offset is unrepresentable ({error:?}; outside the compact displacement range or invalid cached address)"
                )
                .into(),
            )
        })?;
        Ok(StackValue::ManagedPtr(new_m.into()))
    } else {
        let ptr = raw_address(&val)?;
        let result_ptr = ptr.wrapping_byte_offset(byte_offset);
        Ok(StackValue::NativeInt(
            result_ptr.expose_provenance() as isize
        ))
    }
}

fn compute_offset_and_layout<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    layout: &FieldLayoutManager,
    field_name: &str,
) -> StepResult {
    if let Some(field) = layout.get_field_by_name(field_name) {
        ctx.push_isize(field.position.as_usize() as isize);
        StepResult::Continue
    } else {
        ctx.throw_by_name_with_message("System.ArgumentException", "Field not found.")
    }
}

#[dotnet_intrinsic("static int System.Runtime.InteropServices.Marshal::GetLastPInvokeError()")]
#[allow(unused_variables)]
pub fn intrinsic_marshal_get_last_pinvoke_error<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.unsafe_get_last_pinvoke_error();
    ctx.push_i32(value);
    StepResult::Continue
}

#[dotnet_intrinsic("static void System.Runtime.InteropServices.Marshal::SetLastPInvokeError(int)")]
#[allow(unused_variables)]
pub fn intrinsic_marshal_set_last_pinvoke_error<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_i32();
    ctx.unsafe_set_last_pinvoke_error(value);
    StepResult::Continue
}

#[dotnet_intrinsic("static int System.Runtime.InteropServices.Marshal::SizeOf(object)")]
#[dotnet_intrinsic("static int System.Runtime.InteropServices.Marshal::SizeOf(System.Type)")]
#[dotnet_intrinsic("static int System.Runtime.InteropServices.Marshal::SizeOf<T>(T)")]
#[dotnet_intrinsic("static int System.Runtime.InteropServices.Marshal::SizeOf<T>()")]
pub fn intrinsic_marshal_size_of<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let concrete_type = if method.signature().parameters.is_empty() {
        dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0))
    } else {
        let type_obj = ctx.pop_obj();
        dotnet_vm_ops::vm_try!(ctx.unsafe_resolve_runtime_type(type_obj))
    };
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(concrete_type));
    ctx.push_i32(layout.size().as_usize() as i32);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static IntPtr System.Runtime.InteropServices.Marshal::OffsetOf(System.Type, string)"
)]
#[dotnet_intrinsic("static IntPtr System.Runtime.InteropServices.Marshal::OffsetOf<T>(string)")]
pub fn intrinsic_marshal_offset_of<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    use dotnet_value::with_string;
    let field_name_val = ctx.pop();
    let field_name = with_string!(ctx, field_name_val, |s| s.as_string());
    let concrete_type = if method.signature().parameters.len() == 1 {
        dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0))
    } else {
        let type_obj = ctx.pop_obj();
        dotnet_vm_ops::vm_try!(ctx.unsafe_resolve_runtime_type(type_obj))
    };
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(concrete_type.clone()));

    if let LayoutManager::Field(flm) = &*layout {
        return compute_offset_and_layout(ctx, flm, &field_name);
    }

    if concrete_type.is_class(ctx.loader().as_ref()) {
        let td = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(concrete_type.clone()));
        let flm = dotnet_vm_ops::vm_try!(ctx.instance_field_layout(td));
        return compute_offset_and_layout(ctx, &flm, &field_name);
    }

    ctx.throw_by_name_with_message(
        "System.ArgumentException",
        "Type must be a structure or a class.",
    )
}

#[dotnet_intrinsic_field("static IntPtr System.IntPtr::Zero")]
pub fn intrinsic_field_intptr_zero<'gc, T: EvalStackOps<'gc> + TypedStackOps<'gc>>(
    ctx: &mut T,
    _field: FieldDescription,
    _type_generics: dotnet_types::generics::GenericArgs,
    _is_address: bool,
) -> StepResult {
    ctx.push(StackValue::NativeInt(0));
    StepResult::Continue
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_types::TypeDescription;
    use dotnet_utils::ByteOffset;
    use dotnet_value::{
        ManagedPtr, TypedReferenceSlot,
        pointer::{FrameHomeSerial, UnmanagedPtr},
    };
    use std::{ptr::NonNull, sync::Arc};

    #[test]
    fn only_raw_addresses_are_offset_as_integers() {
        let mut block = [0u8; 8];
        let base = NonNull::new(block.as_mut_ptr()).unwrap();
        let expected = StackValue::NativeInt(base.as_ptr().addr() as isize + 4);
        for raw in [
            StackValue::NativeInt(base.as_ptr().addr() as isize),
            StackValue::UnmanagedPtr(UnmanagedPtr(base)),
        ] {
            assert_eq!(offset_ptr(raw, 4).unwrap(), expected);
        }

        let home = ManagedPtr::new_frame_home(
            base,
            TypeDescription::NULL,
            FrameHomeSerial::new(1),
            ByteOffset::new(0),
            false,
        );
        let typed = TypedReferenceSlot::new(home.into(), Arc::new(TypeDescription::NULL));
        for other in [StackValue::TypedRef(Box::new(typed)), StackValue::null()] {
            assert!(matches!(
                offset_ptr(other, 4),
                Err(ExecutionError::TypeMismatch { .. })
            ));
        }
    }
}
