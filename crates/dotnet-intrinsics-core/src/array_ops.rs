use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, Scalar},
    object::{Dimension, HeapStorage, ObjectRef, Vector},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::{
    intrinsic_args::{ArgPolicy, apply_object_policy, expect_stack_object, pop_object_ref},
    ops::{EvalStackOps, ExceptionOps, LoaderOps, MemoryOps, TypedStackOps},
};
const INDEX_OUT_OF_RANGE_MSG: &str = "Index was outside the bounds of the array.";
const NOT_ARRAY_MSG: &str = "Object must be of type Array.";
const INDEX_ARG_TYPE_MSG: &str = "Index must be Int32, Int64, or Int32[].";
const INDEX_ARRAY_TYPE_MSG: &str = "Indices must be provided as an Int32 array.";
const CLEAR_RANGE_MSG: &str = "Offset and length were out of bounds for the array or count is greater than the number of elements from index to the end of the source collection.";

fn extract_first_index_from_indices_array<'gc, T: ExceptionOps<'gc>>(
    ctx: &mut T,
    indices: &Vector<'gc>,
) -> Result<usize, StepResult> {
    if indices.layout.length == 0 {
        return Err(ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "The number of indices provided does not match the number of dimensions of the array.",
        ));
    }

    // For now only support 1D access via the first index in the array.
    if indices.get().len() < 4 {
        return Err(
            ctx.throw_by_name_with_message("System.ArgumentException", INDEX_ARRAY_TYPE_MSG)
        );
    }

    let Ok(bytes): Result<[u8; 4], _> = indices.get()[0..4].try_into() else {
        return Err(
            ctx.throw_by_name_with_message("System.ArgumentException", INDEX_ARRAY_TYPE_MSG)
        );
    };

    Ok(i32::from_ne_bytes(bytes) as usize)
}

fn resolve_array_index<'gc, T: ExceptionOps<'gc>>(
    ctx: &mut T,
    index_arg: StackValue<'gc>,
) -> Result<usize, StepResult> {
    match index_arg {
        StackValue::Int32(i) => Ok(i as usize),
        StackValue::Int64(i) => Ok(i as usize),
        StackValue::ObjectRef(ObjectRef(Some(indices_handle))) => {
            let heap = indices_handle.borrow();
            let HeapStorage::Vec(v) = &heap.storage else {
                return Err(ctx
                    .throw_by_name_with_message("System.ArgumentException", INDEX_ARRAY_TYPE_MSG));
            };
            extract_first_index_from_indices_array(ctx, v)
        }
        _ => Err(ctx.throw_by_name_with_message("System.ArgumentException", INDEX_ARG_TYPE_MSG)),
    }
}

fn clear_array_range<'gc, T: EvalStackOps<'gc> + ExceptionOps<'gc> + MemoryOps<'gc>>(
    ctx: &mut T,
    array_arg: StackValue<'gc>,
    index: i32,
    length: i32,
) -> StepResult {
    if index < 0 || length < 0 {
        return ctx.throw_by_name_with_message("System.ArgumentException", CLEAR_RANGE_MSG);
    }

    let array_obj = match expect_stack_object(&array_arg, "array object reference") {
        Ok(obj) => obj,
        Err(_) => ObjectRef(None),
    };
    let array_obj = match apply_object_policy(ctx, array_obj, ArgPolicy::ManagedNullNre) {
        Ok(obj) => obj,
        Err(step) => return step,
    };
    let Some(handle) = array_obj.0 else {
        unreachable!("ManagedNullNre policy must reject null object references")
    };

    {
        let heap = handle.borrow();
        let HeapStorage::Vec(v) = &heap.storage else {
            return ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG);
        };

        let array_len = v.layout.length;
        let index = index as usize;
        let length = length as usize;
        if index > array_len || length > array_len.saturating_sub(index) {
            return ctx.throw_by_name_with_message("System.ArgumentException", CLEAR_RANGE_MSG);
        }
    }

    let mut heap = dotnet_value::ThreadSafeLock::borrow_mut(
        handle,
        &ctx.gc_with_token(&ctx.no_active_borrows_token()),
    );
    let HeapStorage::Vec(v) = &mut heap.storage else {
        return ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG);
    };

    let index = index as usize;
    let length = length as usize;
    if length == 0 {
        return StepResult::Continue;
    }

    let elem_size = v.layout.element_layout.size().as_usize();
    let start = index * elem_size;
    let end = (index + length) * elem_size;
    v.get_mut()[start..end].fill(0);

    StepResult::Continue
}

#[dotnet_intrinsic("static void System.Array::Clear(System.Array)")]
pub fn intrinsic_array_clear<'gc, T: EvalStackOps<'gc> + ExceptionOps<'gc> + MemoryOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let array_arg = ctx.pop();
    let length = {
        let array_obj = match expect_stack_object(&array_arg, "array object reference") {
            Ok(obj) => obj,
            Err(_) => ObjectRef(None),
        };
        let array_obj = match apply_object_policy(ctx, array_obj, ArgPolicy::ManagedNullNre) {
            Ok(obj) => obj,
            Err(step) => return step,
        };
        let Some(handle) = array_obj.0 else {
            unreachable!("ManagedNullNre policy must reject null object references")
        };

        let heap = handle.borrow();
        let HeapStorage::Vec(v) = &heap.storage else {
            return ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG);
        };
        v.layout.length as i32
    };

    clear_array_range(ctx, array_arg, 0, length)
}

#[dotnet_intrinsic("static void System.Array::Clear(System.Array, int, int)")]
pub fn intrinsic_array_clear_range<
    'gc,
    T: EvalStackOps<'gc> + TypedStackOps<'gc> + ExceptionOps<'gc> + MemoryOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let length = ctx.pop_i32();
    let index = ctx.pop_i32();
    let array_arg = ctx.pop();

    clear_array_range(ctx, array_arg, index, length)
}

#[dotnet_intrinsic("int System.Array::get_Length()")]
pub fn intrinsic_array_get_length<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = match pop_object_ref(ctx, ArgPolicy::ManagedNullNre) {
        Ok(obj) => obj,
        Err(step) => return step,
    };
    let Some(handle) = obj.0 else {
        unreachable!("ManagedNullNre policy must reject null object references")
    };

    let heap = handle.borrow();
    let len = match &heap.storage {
        HeapStorage::Vec(v) => v.layout.length,
        _ => return ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG),
    };

    ctx.push_i32(len as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("int System.Array::get_Rank()")]
pub fn intrinsic_array_get_rank<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = match pop_object_ref(ctx, ArgPolicy::ManagedNullNre) {
        Ok(obj) => obj,
        Err(step) => return step,
    };
    let Some(handle) = obj.0 else {
        unreachable!("ManagedNullNre policy must reject null object references")
    };

    let heap = handle.borrow();
    let rank = match &heap.storage {
        HeapStorage::Vec(v) => v.shape().rank() as i32,
        _ => return ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG),
    };

    ctx.push_i32(rank);
    StepResult::Continue
}

/// Pops a dimension number and an array, and returns that dimension of the array.
fn pop_dimension<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
) -> Result<Dimension, StepResult> {
    let index = ctx.pop_i32();
    let obj = pop_object_ref(ctx, ArgPolicy::ManagedNullNre)?;
    let Some(handle) = obj.0 else {
        unreachable!("ManagedNullNre policy must reject null object references")
    };

    let heap = handle.borrow();
    let HeapStorage::Vec(v) = &heap.storage else {
        return Err(ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG));
    };
    usize::try_from(index)
        .ok()
        .and_then(|index| v.shape().dimension(index))
        .ok_or_else(|| {
            ctx.throw_by_name_with_message(
                "System.IndexOutOfRangeException",
                INDEX_OUT_OF_RANGE_MSG,
            )
        })
}

#[dotnet_intrinsic("int System.Array::GetLength(int)")]
pub fn intrinsic_array_get_dimension_length<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let dimension = match pop_dimension(ctx) {
        Ok(dimension) => dimension,
        Err(step) => return step,
    };
    ctx.push_i32(dimension.length as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("int System.Array::GetLowerBound(int)")]
pub fn intrinsic_array_get_lower_bound<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let dimension = match pop_dimension(ctx) {
        Ok(dimension) => dimension,
        Err(step) => return step,
    };
    ctx.push_i32(dimension.lower_bound);
    StepResult::Continue
}

#[dotnet_intrinsic("int System.Array::GetUpperBound(int)")]
pub fn intrinsic_array_get_upper_bound<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let dimension = match pop_dimension(ctx) {
        Ok(dimension) => dimension,
        Err(step) => return step,
    };
    // `lower_bound + length - 1`, wrapping for an empty dimension at `int.MinValue`.
    ctx.push_i32(
        dimension
            .lower_bound
            .wrapping_add(dimension.length as i32)
            .wrapping_sub(1),
    );
    StepResult::Continue
}

#[dotnet_intrinsic("object System.Array::GetValue(int)")]
#[dotnet_intrinsic("object System.Array::GetValue(long)")]
#[dotnet_intrinsic("object System.Array::GetValue(int[])")]
pub fn intrinsic_array_get_value<'gc, T: EvalStackOps<'gc> + ExceptionOps<'gc> + MemoryOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    // Handles GetValue(int), GetValue(long), and GetValue(params int[]) overloads.
    let arg = ctx.pop();
    let this_val = ctx.pop();
    let this_obj = match expect_stack_object(&this_val, "array object reference") {
        Ok(obj) => obj,
        Err(_) => ObjectRef(None),
    };
    let this_obj = match apply_object_policy(ctx, this_obj, ArgPolicy::ManagedNullNre) {
        Ok(obj) => obj,
        Err(step) => return step,
    };
    let Some(handle) = this_obj.0 else {
        unreachable!("ManagedNullNre policy must reject null object references")
    };

    let index = match resolve_array_index(ctx, arg) {
        Ok(index) => index,
        Err(step) => return step,
    };

    let heap = handle.borrow();
    let HeapStorage::Vec(v) = &heap.storage else {
        return ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG);
    };

    if index >= v.layout.length {
        return ctx
            .throw_by_name_with_message("System.IndexOutOfRangeException", INDEX_OUT_OF_RANGE_MSG);
    }

    let elem_size = v.layout.element_layout.size();
    let start = (elem_size * index).as_usize();
    let end = (elem_size * (index + 1)).as_usize();
    let val =
        dotnet_vm_ops::vm_try!(ctx.read_cts_value(&v.element, &v.get()[start..end])).into_stack();
    // The result is typed `object`: a value-type element is returned boxed.
    let val = match val {
        StackValue::ObjectRef(_) => val,
        value => {
            let element = v.element.clone();
            drop(heap);
            StackValue::ObjectRef(dotnet_vm_ops::vm_try!(ctx.box_value(&element, value)))
        }
    };

    ctx.push(val);
    StepResult::Continue
}

#[dotnet_intrinsic("void System.Array::SetValue(object, int)")]
#[dotnet_intrinsic("void System.Array::SetValue(object, long)")]
#[dotnet_intrinsic("void System.Array::SetValue(object, int[])")]
pub fn intrinsic_array_set_value<
    'gc,
    T: EvalStackOps<'gc> + ExceptionOps<'gc> + MemoryOps<'gc> + LoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let index_arg = ctx.pop();
    let value = ctx.pop();
    let this_val = ctx.pop();

    let this_obj = match expect_stack_object(&this_val, "array object reference") {
        Ok(obj) => obj,
        Err(_) => ObjectRef(None),
    };
    let this_obj = match apply_object_policy(ctx, this_obj, ArgPolicy::ManagedNullNre) {
        Ok(obj) => obj,
        Err(step) => return step,
    };
    let Some(handle) = this_obj.0 else {
        unreachable!("ManagedNullNre policy must reject null object references")
    };

    let index = match resolve_array_index(ctx, index_arg) {
        Ok(index) => index,
        Err(step) => return step,
    };

    let (element, reference_elements, elem_size) = {
        let heap = handle.borrow();
        let HeapStorage::Vec(v) = &heap.storage else {
            drop(heap);
            return ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG);
        };

        if index >= v.layout.length {
            drop(heap);
            return ctx.throw_by_name_with_message(
                "System.IndexOutOfRangeException",
                INDEX_OUT_OF_RANGE_MSG,
            );
        }
        (
            v.element.clone(),
            matches!(
                v.layout.element_layout.as_ref(),
                LayoutManager::Scalar(Scalar::ObjectRef)
            ),
            v.layout.element_layout.size(),
        )
    };

    // Convert before locking the destination for writing: the source can itself be an array.
    // Two stores with reversed source and destination must not acquire locks in opposite order.
    let invalid_cast = |ctx: &mut T| {
        ctx.throw_by_name_with_message(
            "System.InvalidCastException",
            "Object cannot be stored in this array.",
        )
    };
    let converted = match value {
        StackValue::ObjectRef(ObjectRef(None)) if !reference_elements => None,
        StackValue::ObjectRef(value) if !reference_elements => {
            use dotnet_vm_ops::primitive_widening::{Prim, widen_boxed};
            let expected = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(element.clone()));
            let Some(handle) = value.0 else {
                unreachable!("null handled above")
            };
            let boxed = handle.borrow();
            let HeapStorage::Boxed(object) = &boxed.storage else {
                drop(boxed);
                return invalid_cast(ctx);
            };
            if object.description == expected && object.generics == element.make_lookup() {
                let decoded = object
                    .instance_storage
                    .with_data(|bytes| ctx.read_cts_value(&element, bytes));
                Some(dotnet_vm_ops::vm_try!(decoded))
            } else {
                let from = Prim::of_type(&object.description);
                drop(boxed);
                // Only an exact enum box may be stored into an enum array.
                let Some(to) = Prim::of_type(&expected).filter(|_| expected.is_enum().is_none())
                else {
                    return invalid_cast(ctx);
                };
                let Some(from) = from.filter(|from| from.can_widen_to(to)) else {
                    return invalid_cast(ctx);
                };
                let Some(widened) = widen_boxed(value, from, to) else {
                    return invalid_cast(ctx);
                };
                Some(dotnet_vm_ops::vm_try!(ctx.new_cts_value(&element, widened)))
            }
        }
        value => Some(dotnet_vm_ops::vm_try!(ctx.new_cts_value(&element, value))),
    };

    let mut heap = dotnet_value::ThreadSafeLock::borrow_mut(
        handle,
        &ctx.gc_with_token(&ctx.no_active_borrows_token()),
    );
    let HeapStorage::Vec(v) = &mut heap.storage else {
        unreachable!("array storage already checked")
    };
    let start = (elem_size * index).as_usize();
    let end = (elem_size * (index + 1)).as_usize();
    let bytes = &mut v.get_mut()[start..end];
    if let Some(converted) = converted {
        converted.write(bytes);
    } else {
        bytes.fill(0);
    }

    StepResult::Continue
}

/// The element representation when it is a primitive that can be copied bytewise.
fn blittable_element(vector: &Vector<'_>) -> Option<Scalar> {
    match vector.layout.element_layout.as_ref() {
        LayoutManager::Scalar(Scalar::ObjectRef | Scalar::ManagedPtr) => None,
        LayoutManager::Scalar(scalar) => Some(scalar.clone()),
        _ => None,
    }
}

/// Support `Array.Copy` checks the arguments and ranges before calling this.
#[dotnet_intrinsic("static bool DotnetRs.ArrayOps::TryBlit(object, int, object, int, int)")]
pub fn intrinsic_array_try_blit<'gc, T: TypedStackOps<'gc> + MemoryOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let length = ctx.pop_i32() as usize;
    let destination_index = ctx.pop_i32() as usize;
    let destination = ctx.pop_obj();
    let source_index = ctx.pop_i32() as usize;
    let source = ctx.pop_obj();
    let (Some(source), Some(destination)) = (source.0, destination.0) else {
        ctx.push_i32(0);
        return StepResult::Continue;
    };

    // The source is copied out before the destination is locked, so two copies with reversed
    // arguments cannot acquire the locks in opposite order, and one array may be both.
    let copied = {
        let heap = source.borrow();
        let HeapStorage::Vec(v) = &heap.storage else {
            ctx.push_i32(0);
            return StepResult::Continue;
        };
        blittable_element(v).map(|scalar| {
            let size = v.layout.element_layout.size().as_usize();
            let start = source_index * size;
            (scalar, size, v.get()[start..start + length * size].to_vec())
        })
    };

    let blitted = copied.is_some_and(|(scalar, size, bytes)| {
        let mut heap = dotnet_value::ThreadSafeLock::borrow_mut(
            destination,
            &ctx.gc_with_token(&ctx.no_active_borrows_token()),
        );
        let HeapStorage::Vec(v) = &mut heap.storage else {
            return false;
        };
        if blittable_element(v) != Some(scalar) {
            return false;
        }
        let start = destination_index * size;
        v.get_mut()[start..start + bytes.len()].copy_from_slice(&bytes);
        true
    });

    ctx.push_i32(i32::from(blitted));
    StepResult::Continue
}
