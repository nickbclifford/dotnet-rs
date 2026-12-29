//! Execution of the members the VES supplies for array types (ECMA-335 II.14.2): the constructors,
//! `Get`, `Set` and `Address`. They have no metadata row and no frame; `newobj`, `call` and
//! `callvirt` run them in place.
use super::arrays::{
    ARRAY_TYPE_MISMATCH_MSG, INDEX_OUT_OF_RANGE_MSG, INVALID_PROGRAM_MSG, element_address,
    load_element, store_element, store_is_compatible,
};
use crate::{
    StepResult,
    error::ExecutionError,
    instructions::NULL_REF_MSG,
    layout::{create_array_layout, type_layout},
    stack::ops::VesOps,
};
use dotnet_runtime_resolver::{ArrayAccessor, ArrayAccessorTarget, MAX_ARRAY_RANK};
use dotnet_types::{
    TypeDescription,
    comparer::TypeComparer,
    error::TypeResolutionError,
    generics::{ArrayKind, ConcreteType},
};
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, Scalar},
    object::{ArrayShape, ArrayShapeError, HeapStorage, ObjectRef, Vector},
};
use std::sync::Arc;

const OVERFLOW_MSG: &str = "Arithmetic operation resulted in an overflow.";
const ARRAY_DIMENSIONS_MSG: &str = "Array dimensions exceeded supported range.";
const UPPER_BOUND_MSG: &str =
    "Higher indices will exceed Int32.MaxValue because of large lower bound and/or length.";
/// The largest element storage the VM allocates for one array.
const MAX_STORAGE_BYTES: usize = 0x7FFF_FFFF;

/// The error for an instruction that takes a method token and cannot take an array accessor.
#[cold]
pub(crate) fn unsupported_accessor(instruction: &str, target: &ArrayAccessorTarget) -> StepResult {
    StepResult::Error(
        ExecutionError::NotImplemented(
            format!("{instruction} of the array accessor {target}").into(),
        )
        .into(),
    )
}

fn pop<'gc, T: VesOps<'gc>>(ctx: &mut T) -> Result<StackValue<'gc>, StepResult> {
    ctx.pop_safe().map_err(StepResult::Error)
}

/// Pops one `int32` argument. A native int is truncated, as passing one to the CLR's accessors
/// does: C# converts a `long` index with `conv.ovf.i`.
fn pop_int32<'gc, T: VesOps<'gc>>(ctx: &mut T) -> Result<i32, StepResult> {
    match pop(ctx)? {
        StackValue::Int32(value) => Ok(value),
        StackValue::NativeInt(value) => Ok(value as i32),
        _ => Err(invalid_program(ctx)),
    }
}

/// Pops `arguments.len()` `int32` arguments, the last of which is on top of the stack.
fn pop_int32s<'gc, T: VesOps<'gc>>(ctx: &mut T, arguments: &mut [i32]) -> Result<(), StepResult> {
    for argument in arguments.iter_mut().rev() {
        *argument = pop_int32(ctx)?;
    }
    Ok(())
}

/// `newobj` of an array constructor: pops its arguments and pushes the new array.
pub(super) fn construct_array<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    target: &ArrayAccessorTarget,
) -> StepResult {
    match construct(ctx, target) {
        Ok(array) => {
            ctx.push(StackValue::ObjectRef(array));
            StepResult::Continue
        }
        Err(result) => result,
    }
}

fn construct<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    target: &ArrayAccessorTarget,
) -> Result<ObjectRef<'gc>, StepResult> {
    let bounds: Vec<(i32, i32)> = match target.accessor {
        ArrayAccessor::ConstructWithLengths { lengths } => {
            let mut arguments = vec![0; lengths];
            pop_int32s(ctx, &mut arguments)?;
            arguments.into_iter().map(|length| (0, length)).collect()
        }
        ArrayAccessor::ConstructWithBounds => {
            let mut arguments = vec![0; 2 * target.kind.rank()];
            pop_int32s(ctx, &mut arguments)?;
            arguments
                .chunks_exact(2)
                .map(|pair| (pair[0], pair[1]))
                .collect()
        }
        ArrayAccessor::Get | ArrayAccessor::Set | ArrayAccessor::Address => {
            return Err(unsupported_accessor("newobj", target));
        }
    };
    match (target.kind, bounds.as_slice()) {
        (ArrayKind::Vector, _) => allocate_vectors(ctx, &target.element, &bounds),
        // The CLR has no `T[*]` object with lower bound 0; it allocates a vector.
        (ArrayKind::General { rank: 1 }, [(0, length)]) => {
            let shape = checked_shape(ctx, ArrayShape::vector(*length))?;
            allocate(ctx, target.element.clone(), shape, &[])
        }
        (ArrayKind::General { .. }, bounds) => {
            let shape = checked_shape(ctx, ArrayShape::general(bounds))?;
            allocate(ctx, target.element.clone(), shape, &[])
        }
    }
}

/// Allocates a vector of `element` whose length is the first of `bounds`, and for each further one
/// a level of vectors inside it.
fn allocate_vectors<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    element: &ConcreteType,
    bounds: &[(i32, i32)],
) -> Result<ObjectRef<'gc>, StepResult> {
    let Some((&(_, length), nested)) = bounds.split_first() else {
        return Err(StepResult::internal_error(
            "array constructor without a length",
        ));
    };
    let shape = checked_shape(ctx, ArrayShape::vector(length))?;
    let mut elements = Vec::new();
    if !nested.is_empty()
        && let Some((_, nested_element)) = element.as_array()
    {
        let nested_element = ctx
            .current_context()
            .normalize_type(nested_element.clone())
            .map_err(|error| StepResult::Error(error.into()))?;
        for _ in 0..length {
            elements.push(allocate_vectors(ctx, &nested_element, nested)?);
        }
    }
    allocate(ctx, element.clone(), shape, &elements)
}

fn checked_shape<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    shape: Result<ArrayShape, ArrayShapeError>,
) -> Result<ArrayShape, StepResult> {
    shape.map_err(|error| {
        let (exception, message) = match error {
            ArrayShapeError::NegativeLength => ("System.OverflowException", OVERFLOW_MSG),
            ArrayShapeError::UpperBoundOverflow => {
                ("System.ArgumentOutOfRangeException", UPPER_BOUND_MSG)
            }
            ArrayShapeError::TooLarge => ("System.OutOfMemoryException", ARRAY_DIMENSIONS_MSG),
        };
        ctx.throw_by_name_with_message(exception, message)
    })
}

/// Allocates a zeroed array of `shape`, with `elements` as its first elements if there are any.
fn allocate<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    element: ConcreteType,
    shape: ArrayShape,
    elements: &[ObjectRef<'gc>],
) -> Result<ObjectRef<'gc>, StepResult> {
    let layout = match shape.total_length() {
        Some(length) => create_array_layout(element.clone(), length, &ctx.current_context()),
        None => Err(TypeResolutionError::MassiveAllocation(
            ARRAY_DIMENSIONS_MSG.into(),
        )),
    };
    let layout = match layout {
        Ok(layout) if layout.size().as_usize() <= MAX_STORAGE_BYTES => layout,
        Ok(_) | Err(TypeResolutionError::MassiveAllocation(_)) => {
            return Err(
                ctx.throw_by_name_with_message("System.OutOfMemoryException", ARRAY_DIMENSIONS_MSG)
            );
        }
        Err(error) => return Err(StepResult::Error(error.into())),
    };
    let storage = vec![0; layout.size().as_usize()];
    let mut array = Vector::with_shape(element, layout, storage, shape);
    if !elements.is_empty() {
        array.write_object_ref_elements_mut(elements);
    }
    let array = ObjectRef::new(
        ctx.gc_with_token(&ctx.no_active_borrows_token()),
        HeapStorage::Vec(Box::new(array)),
    );
    ctx.register_new_object(&array);
    Ok(array)
}

/// Whether `Address` checks that the array's element type is exactly the one the call names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ElementTypeCheck {
    /// A plain call. The pointer can be written through, so the types must be the same.
    Exact,
    /// A call with the `readonly.` prefix (ECMA-335 III.2.3). The caller may not write through the
    /// pointer, so an array of a derived element type is accepted, as for `readonly. ldelema`.
    Skipped,
}

/// `call` or `callvirt` of `Get`, `Set` or `Address`: pops the arguments and the array, and pushes
/// the result if there is one. `check` only affects `Address`.
pub(crate) fn call_accessor<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    target: &ArrayAccessorTarget,
    check: ElementTypeCheck,
) -> StepResult {
    match call(ctx, target, check) {
        Ok(result) | Err(result) => result,
    }
}

fn call<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    target: &ArrayAccessorTarget,
    check: ElementTypeCheck,
) -> Result<StepResult, StepResult> {
    match target.accessor {
        ArrayAccessor::Get => {
            let (array, index) = pop_element(ctx, target.kind)?;
            let index = in_range(ctx, index)?;
            let layout = element_layout(ctx, target)?;
            let element = element_description(ctx, target)?;
            Ok(load_element(ctx, array, index, &layout, element))
        }
        ArrayAccessor::Set => {
            let value = pop(ctx)?;
            let (array, index) = pop_element(ctx, target.kind)?;
            // Unlike `stelem`, the CLR checks the type before the indices.
            if !store_is_compatible(ctx, array, None, &value)? {
                return Err(array_type_mismatch(ctx));
            }
            let index = in_range(ctx, index)?;
            let layout = element_layout(ctx, target)?;
            Ok(store_element(ctx, array, index, value, &layout))
        }
        ArrayAccessor::Address => {
            let (array, index) = pop_element(ctx, target.kind)?;
            if check == ElementTypeCheck::Exact
                && !has_exact_element_type(ctx, array, &target.element)?
            {
                return Err(array_type_mismatch(ctx));
            }
            let index = in_range(ctx, index)?;
            let layout = element_layout(ctx, target)?;
            let element = element_description(ctx, target)?;
            Ok(element_address(ctx, array, index, &layout, element, false))
        }
        ArrayAccessor::ConstructWithLengths { .. } | ArrayAccessor::ConstructWithBounds => {
            Err(unsupported_accessor("call", target))
        }
    }
}

fn element_layout<'gc, T: VesOps<'gc>>(
    ctx: &T,
    target: &ArrayAccessorTarget,
) -> Result<Arc<LayoutManager>, StepResult> {
    type_layout(target.element.clone(), &ctx.current_context())
        .map_err(|error| StepResult::Error(error.into()))
}

fn element_description<'gc, T: VesOps<'gc>>(
    ctx: &T,
    target: &ArrayAccessorTarget,
) -> Result<TypeDescription, StepResult> {
    ctx.loader()
        .find_concrete_type(target.element.clone())
        .map_err(|error| StepResult::Error(error.into()))
}

/// Pops one index per dimension and then the array, and returns the array with the element's flat
/// position, or `None` if an index is out of range.
fn pop_element<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    kind: ArrayKind,
) -> Result<(ObjectRef<'gc>, Option<usize>), StepResult> {
    let mut indices = [0; MAX_ARRAY_RANK];
    let indices = &mut indices[..kind.rank()];
    pop_int32s(ctx, indices)?;
    let array = match pop(ctx)? {
        StackValue::ObjectRef(array @ ObjectRef(Some(_))) => array,
        StackValue::ObjectRef(ObjectRef(None)) => {
            return Err(
                ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG)
            );
        }
        _ => return Err(invalid_program(ctx)),
    };
    let index = array.as_heap_storage(|storage| match storage {
        HeapStorage::Vec(v) => Some(v.shape().flat_index(indices)),
        _ => None,
    });
    match index {
        Some(index) => Ok((array, index)),
        None => Err(invalid_program(ctx)),
    }
}

fn in_range<'gc, T: VesOps<'gc>>(ctx: &mut T, index: Option<usize>) -> Result<usize, StepResult> {
    index.ok_or_else(|| {
        ctx.throw_by_name_with_message("System.IndexOutOfRangeException", INDEX_OUT_OF_RANGE_MSG)
    })
}

fn invalid_program<'gc, T: VesOps<'gc>>(ctx: &mut T) -> StepResult {
    ctx.throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG)
}

fn array_type_mismatch<'gc, T: VesOps<'gc>>(ctx: &mut T) -> StepResult {
    ctx.throw_by_name_with_message("System.ArrayTypeMismatchException", ARRAY_TYPE_MISMATCH_MSG)
}

/// Whether a `T&` with `T` = `element` can point into `array`. A reference must be of exactly the
/// array's element type, or a write through the pointer could store an object the array does not
/// accept. Value types are only ever viewed as another type of the same reduced type.
fn has_exact_element_type<'gc, T: VesOps<'gc>>(
    ctx: &T,
    array: ObjectRef<'gc>,
    element: &ConcreteType,
) -> Result<bool, StepResult> {
    let different = array.as_heap_storage(|storage| match storage {
        HeapStorage::Vec(v)
            if matches!(
                v.layout.element_layout.as_ref(),
                LayoutManager::Scalar(Scalar::ObjectRef)
            ) && v.element != *element =>
        {
            Some(v.element.clone())
        }
        _ => None,
    });
    let Some(actual) = different else {
        return Ok(true);
    };
    // The same type can be written in two ways, such as through two references to it.
    TypeComparer::new(ctx.loader().as_ref())
        .concrete_types_equal(&actual, element)
        .map_err(|error| StepResult::Error(error.into()))
}
