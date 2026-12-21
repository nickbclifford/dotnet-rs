//! `System.ValueType.Equals(object)` and `System.ValueType.GetHashCode()`.
//!
//! CoreLib implements both by reading the CLR `MethodTable` through a raw pointer, which the VM
//! has no equivalent of. The split it makes is kept: a struct whose storage is tightly packed
//! integers is compared and hashed by its bytes here, and every other struct runs the
//! field-by-field implementation in the support library's `DotnetRs.ValueTypeOps`.
use crate::{
    StepResult,
    stack::ops::{ExceptionOps, TypedStackOps, VmCallOps, VmLoaderOps},
};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_value::{
    layout::{FieldLayoutManager, HasLayout, LayoutManager, Scalar},
    object::{HeapStorage, ObjectRef},
};
use dotnet_vm_ops::NULL_REF_MSG;
use dotnetdll::prelude::MethodMemberIndex;

const SUPPORT_TYPE: &str = "DotnetRs.ValueTypeOps";

/// Whether equal values of this layout always have equal bytes and unequal values never do: every
/// field is an integer scalar and the fields cover the storage without gaps. Floats are excluded
/// (`0.0 == -0.0`, NaN payloads), as are references and nested structs, whose own `Equals` decides.
fn is_bit_comparable(layout: &FieldLayoutManager) -> bool {
    let mut ranges = Vec::with_capacity(layout.fields.len());
    for field in layout.fields.values() {
        match field.layout.as_ref() {
            LayoutManager::Scalar(
                Scalar::Int8
                | Scalar::UInt8
                | Scalar::Int16
                | Scalar::UInt16
                | Scalar::Int32
                | Scalar::Int64
                | Scalar::NativeInt,
            ) => ranges.push(field.as_range()),
            _ => return false,
        }
    }
    ranges.sort_by_key(|range| range.start);
    let mut covered = 0;
    for range in ranges {
        if range.start != covered {
            return false;
        }
        covered = range.end;
    }
    covered == layout.size().as_usize()
}

/// What the native side can decide about a boxed struct without running managed code.
enum Bitwise<R> {
    Decided(R),
    /// The struct needs the field-by-field implementation.
    NeedsFields,
}

fn with_boxed_bytes<'gc, R>(
    object: ObjectRef<'gc>,
    op: impl FnOnce(&dotnet_value::object::Object<'gc>, &[u8]) -> R,
) -> Bitwise<R> {
    object.as_heap_storage(|storage| match storage {
        HeapStorage::Boxed(boxed) if is_bit_comparable(boxed.instance_storage.layout()) => {
            Bitwise::Decided(boxed.instance_storage.with_data(|bytes| op(boxed, bytes)))
        }
        _ => Bitwise::NeedsFields,
    })
}

fn redirect_to_support<'gc, T: VmCallOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    method_name: &str,
) -> StepResult {
    let ty = dotnet_vm_ops::vm_try!(ctx.loader().corlib_type(SUPPORT_TYPE));
    let Some(index) = ty
        .definition()
        .methods
        .iter()
        .position(|method| method.name == method_name)
    else {
        return StepResult::internal_error(format!(
            "support method {SUPPORT_TYPE}.{method_name} not found"
        ));
    };
    let method = MethodDescription::new(
        ty.clone(),
        GenericLookup::default(),
        ty.resolution.clone(),
        MethodMemberIndex::Method(index),
    );
    ctx.redirect_method(method, GenericLookup::default())
}

#[dotnet_intrinsic("bool System.ValueType::Equals(object)")]
pub fn value_type_equals<
    'gc,
    T: TypedStackOps<'gc> + ExceptionOps<'gc> + VmCallOps<'gc> + VmLoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let other = ctx.pop_obj();
    let this = ctx.pop_obj();
    if this.0.is_none() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }
    let decided = if other.0.is_none() {
        Bitwise::Decided(false)
    } else {
        with_boxed_bytes(this, |this_object, this_bytes| {
            matches!(
                with_boxed_bytes(other, |other_object, other_bytes| {
                    this_object.description == other_object.description
                        && this_object.generics == other_object.generics
                        && this_bytes == other_bytes
                }),
                // A differently shaped `other` is a different type.
                Bitwise::Decided(true)
            )
        })
    };
    match decided {
        Bitwise::Decided(equal) => {
            ctx.push_i32(equal as i32);
            StepResult::Continue
        }
        Bitwise::NeedsFields => {
            ctx.push_obj(this);
            ctx.push_obj(other);
            redirect_to_support(ctx, "FieldsEqual")
        }
    }
}

#[dotnet_intrinsic("int System.ValueType::GetHashCode()")]
pub fn value_type_get_hash_code<
    'gc,
    T: TypedStackOps<'gc> + ExceptionOps<'gc> + VmCallOps<'gc> + VmLoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let this = ctx.pop_obj();
    if this.0.is_none() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }
    // FNV-1a over the storage bytes. Managed code may not depend on the value, only on equal
    // structs hashing equally.
    let decided = with_boxed_bytes(this, |_, bytes| {
        bytes.iter().fold(0x811c_9dc5_u32, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
        })
    });
    match decided {
        Bitwise::Decided(hash) => {
            ctx.push_i32(hash as i32);
            StepResult::Continue
        }
        Bitwise::NeedsFields => {
            ctx.push_obj(this);
            redirect_to_support(ctx, "FieldsHash")
        }
    }
}
