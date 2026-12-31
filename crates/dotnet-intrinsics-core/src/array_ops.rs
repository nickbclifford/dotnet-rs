use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    TypeDescription,
    error::TypeResolutionError,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
};
use dotnet_utils::ByteOffset;
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, Scalar},
    object::{Dimension, HeapStorage, ObjectRef, Vector},
    pointer::PointerOrigin,
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::{
    array_assignability::array_matches_type,
    instance_of::object_is_instance_of,
    intrinsic_args::{ArgPolicy, pop_object_ref},
    ops::{
        ExceptionOps, LoaderOps, MemoryOps, RawMemoryOps, ReflectionOps, ResolutionOps,
        TypedStackOps,
    },
    primitive_widening::Prim,
};
use dotnetdll::prelude::{BaseType, Kind};
use std::ops::Range;

const INDEX_OUT_OF_RANGE_MSG: &str = "Index was outside the bounds of the array.";
const NOT_ARRAY_MSG: &str = "Object must be of type Array.";
const DIMENSION_MSG: &str = "Array does not have that many dimensions.";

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
            ctx.throw_by_name_with_message("System.IndexOutOfRangeException", DIMENSION_MSG)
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

/// Pops a non-null array reference.
fn pop_array<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
) -> Result<ObjectRef<'gc>, StepResult> {
    let array = pop_object_ref(ctx, ArgPolicy::ManagedNullNre)?;
    if array.as_heap_storage(|storage| matches!(storage, HeapStorage::Vec(_))) {
        Ok(array)
    } else {
        Err(ctx.throw_by_name_with_message("System.ArgumentException", NOT_ARRAY_MSG))
    }
}

fn with_vector<'gc, R>(array: ObjectRef<'gc>, read: impl FnOnce(&Vector<'_>) -> R) -> R {
    array.as_heap_storage(|storage| match storage {
        HeapStorage::Vec(v) => read(v),
        _ => unreachable!("pop_array returns only arrays"),
    })
}

fn index_out_of_range<'gc, T: ExceptionOps<'gc>>(ctx: &mut T) -> StepResult {
    ctx.throw_by_name_with_message("System.IndexOutOfRangeException", INDEX_OUT_OF_RANGE_MSG)
}

/// The byte range of `length` elements from `position`, or `None` if the array ends before it.
fn element_range(vector: &Vector<'_>, position: i32, length: i32) -> Option<Range<usize>> {
    let start = usize::try_from(position).ok()?;
    let end = start.checked_add(usize::try_from(length).ok()?)?;
    if end > vector.layout.length {
        return None;
    }
    let size = vector.layout.element_layout.size().as_usize();
    Some(start * size..end * size)
}

/// Replaces the bytes of `array` from byte `offset` on.
fn write_elements<'gc, T: RawMemoryOps<'gc>>(
    ctx: &mut T,
    array: ObjectRef<'gc>,
    offset: usize,
    bytes: &[u8],
) -> StepResult {
    // SAFETY: F10.RawMemoryAccessValid — the origin is the array itself, so the write is bounds-checked and records the references in the range; `bytes` is a separate buffer. Every caller passes whole elements in the array's own representation, or any bytes for an array of primitives.
    dotnet_vm_ops::vm_try!(unsafe {
        ctx.write_bytes(PointerOrigin::Heap(array), ByteOffset::new(offset), bytes)
    });
    StepResult::Continue
}

fn push_flat_index<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    indices: &[i32],
) -> StepResult {
    let array = dotnet_vm_ops::step_try!(pop_array(ctx));
    match with_vector(array, |v| v.shape().flat_index(indices)) {
        Some(position) => {
            ctx.push_i32(position as i32);
            StepResult::Continue
        }
        None => index_out_of_range(ctx),
    }
}

#[dotnet_intrinsic("static int DotnetRs.ArrayOps::FlatIndex(object, int)")]
pub fn intrinsic_array_flat_index<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let index = ctx.pop_i32();
    push_flat_index(ctx, &[index])
}

#[dotnet_intrinsic("static int DotnetRs.ArrayOps::FlatIndex(object, int[])")]
pub fn intrinsic_array_flat_index_of_indices<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let indices = dotnet_vm_ops::step_try!(pop_array(ctx));
    let indices = with_vector(indices, |v| v.int32_elements().collect::<Vec<_>>());
    push_flat_index(ctx, &indices)
}

/// Pointer elements have no boxed form. The CLR refuses to read or write them as objects.
fn reject_pointer_elements<'gc, T: ExceptionOps<'gc>>(
    ctx: &mut T,
    element: &ConcreteType,
) -> Result<(), StepResult> {
    if is_pointer(element) {
        return Err(ctx.throw_by_name_with_message(
            "System.NotSupportedException",
            "Specified type is not supported",
        ));
    }
    Ok(())
}

fn is_pointer(element: &ConcreteType) -> bool {
    matches!(
        element.get(),
        BaseType::ValuePointer(..) | BaseType::FunctionPointer(_)
    )
}

#[dotnet_intrinsic("static object DotnetRs.ArrayOps::GetFlat(object, int)")]
pub fn intrinsic_array_get_flat<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc> + MemoryOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let position = ctx.pop_i32();
    let array = dotnet_vm_ops::step_try!(pop_array(ctx));
    let element = with_vector(array, |v| v.element.clone());
    dotnet_vm_ops::step_try!(reject_pointer_elements(ctx, &element));

    let value = with_vector(array, |v| {
        element_range(v, position, 1).map(|range| ctx.read_cts_value(&element, &v.get()[range]))
    });
    let Some(value) = value else {
        return index_out_of_range(ctx);
    };
    let value = match dotnet_vm_ops::vm_try!(value).into_stack() {
        StackValue::ObjectRef(value) => value,
        value => dotnet_vm_ops::vm_try!(ctx.box_value(&element, value)),
    };
    ctx.push_obj(value);
    StepResult::Continue
}

/// What `Array.SetValue` writes into an element.
enum StoredElement {
    /// All zeroes: null into an element of any type.
    Zero,
    Bytes(Vec<u8>),
    /// The value is not of the element type and cannot be converted to it.
    InvalidCast,
    /// Both are primitives, but the value's type does not widen to the element's.
    NotWidening,
}

#[dotnet_intrinsic("static void DotnetRs.ArrayOps::SetFlat(object, int, object)")]
pub fn intrinsic_array_set_flat<
    'gc,
    T: TypedStackOps<'gc>
        + ExceptionOps<'gc>
        + ReflectionOps<'gc>
        + ResolutionOps<'gc>
        + RawMemoryOps<'gc>
        + LoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_obj();
    let position = ctx.pop_i32();
    let array = dotnet_vm_ops::step_try!(pop_array(ctx));
    let (range, element, element_layout) = with_vector(array, |v| {
        (
            element_range(v, position, 1),
            v.element.clone(),
            v.layout.element_layout.clone(),
        )
    });
    let Some(range) = range else {
        return index_out_of_range(ctx);
    };
    dotnet_vm_ops::step_try!(reject_pointer_elements(ctx, &element));

    match dotnet_vm_ops::step_try!(convert_for_store(ctx, value, &element, &element_layout)) {
        StoredElement::Zero => write_elements(ctx, array, range.start, &vec![0; range.len()]),
        StoredElement::Bytes(bytes) if bytes.len() == range.len() => {
            write_elements(ctx, array, range.start, &bytes)
        }
        StoredElement::Bytes(_) => {
            StepResult::internal_error("a boxed value and an array element of its type differ in size")
        }
        StoredElement::InvalidCast => ctx.throw_by_name_with_message(
            "System.InvalidCastException",
            "Object cannot be stored in an array of this type.",
        ),
        StoredElement::NotWidening => ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "Cannot widen from source type to target type either because the source type is a not a primitive type or the conversion cannot be accomplished.",
        ),
    }
}

/// The conversions of the CLR's `Array.InternalSetValue`.
fn convert_for_store<'gc, T: ReflectionOps<'gc> + ResolutionOps<'gc> + LoaderOps>(
    ctx: &T,
    value: ObjectRef<'gc>,
    element: &ConcreteType,
    element_layout: &LayoutManager,
) -> Result<StoredElement, StepResult> {
    if value.0.is_none() {
        return Ok(StoredElement::Zero);
    }
    if matches!(element_layout, LayoutManager::Scalar(Scalar::ObjectRef)) {
        let compatible = matches!(element.get(), BaseType::Object)
            || object_is_instance_of(ctx, value, element.clone())?;
        if !compatible {
            return Ok(StoredElement::InvalidCast);
        }
        let mut bytes = vec![0; ObjectRef::SIZE];
        value.write(&mut bytes);
        return Ok(StoredElement::Bytes(bytes));
    }

    let Some((boxed, payload)) = value.as_heap_storage(|storage| match storage {
        HeapStorage::Boxed(o) => {
            Some((o.description, o.instance_storage.with_data(<[u8]>::to_vec)))
        }
        _ => None,
    }) else {
        return Ok(StoredElement::InvalidCast);
    };
    if object_is_instance_of(ctx, value, element.clone())? {
        return Ok(StoredElement::Bytes(payload));
    }
    if element.is_nullable(ctx.loader().as_ref()) {
        let inner = element.make_lookup().type_generics.first().cloned();
        return match inner {
            Some(inner) if object_is_instance_of(ctx, value, inner.clone())? => {
                nullable_bytes(element_layout, &payload)
            }
            _ => Ok(StoredElement::InvalidCast),
        };
    }

    let expected = ctx
        .loader()
        .find_concrete_type(element.clone())
        .map_err(|error| StepResult::Error(error.into()))?;
    // A boxed enum converts like its underlying type, but only its own box goes into an enum array.
    if expected.is_enum().is_some() {
        return Ok(StoredElement::InvalidCast);
    }
    let kinds = (PrimitiveKind::of(&boxed), PrimitiveKind::of(&expected));
    let (Some(from), Some(to)) = kinds else {
        return Ok(StoredElement::InvalidCast);
    };
    let (PrimitiveKind::Sized(from), PrimitiveKind::Sized(to)) = (from, to) else {
        return Ok(StoredElement::NotWidening);
    };
    if !from.can_widen_to(to) {
        return Ok(StoredElement::NotWidening);
    }
    let mut bytes = vec![0; to.size()];
    match from.widen_bytes(to, &payload, &mut bytes) {
        Some(()) => Ok(StoredElement::Bytes(bytes)),
        None => Err(StepResult::internal_error("a boxed primitive is too short")),
    }
}

/// The stored form of a `Nullable<T>` that holds `payload`.
fn nullable_bytes(layout: &LayoutManager, payload: &[u8]) -> Result<StoredElement, StepResult> {
    let malformed =
        || StepResult::internal_error("Nullable<T> layout has no hasValue/value fields");
    let LayoutManager::Field(layout) = layout else {
        return Err(malformed());
    };
    // `Nullable<T>`'s fields are private BCL layout, so they are found by name.
    let field = |names: [&str; 2]| {
        layout
            .fields
            .iter()
            .find(|(key, _)| names.contains(&key.name.as_ref()))
            .map(|(_, field)| field.position.as_usize())
    };
    let mut bytes = vec![0; layout.size().as_usize()];
    let (Some(has_value), Some(value)) =
        (field(["hasValue", "_hasValue"]), field(["value", "_value"]))
    else {
        return Err(malformed());
    };
    *bytes.get_mut(has_value).ok_or_else(malformed)? = 1;
    bytes
        .get_mut(value..value + payload.len())
        .ok_or_else(malformed)?
        .copy_from_slice(payload);
    Ok(StoredElement::Bytes(bytes))
}

#[dotnet_intrinsic("static void DotnetRs.ArrayOps::ClearFlat(object, int, int)")]
pub fn intrinsic_array_clear_flat<
    'gc,
    T: TypedStackOps<'gc> + ExceptionOps<'gc> + MemoryOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let length = ctx.pop_i32();
    let position = ctx.pop_i32();
    let array = dotnet_vm_ops::step_try!(pop_array(ctx));
    let Some(range) = with_vector(array, |v| element_range(v, position, length)) else {
        return index_out_of_range(ctx);
    };
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    array.with_data_mut(gc, |data| data[range].fill(0));
    StepResult::Continue
}

/// A primitive type or an enum stored as one, in the terms of the CLR's `CorElementType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimitiveKind {
    Sized(Prim),
    /// `nint` or `nuint`, which widen to nothing and from nothing.
    Native,
}

impl PrimitiveKind {
    fn of(td: &TypeDescription) -> Option<Self> {
        if let Some(kind) = Prim::of_type(td) {
            return Some(Self::Sized(kind));
        }
        let definition = td.definition();
        (definition.namespace.as_deref() == Some("System")
            && matches!(definition.name.as_ref(), "IntPtr" | "UIntPtr"))
        .then_some(Self::Native)
    }

    fn of_element<T: LoaderOps>(
        ctx: &T,
        element: &ConcreteType,
    ) -> Result<Option<Self>, TypeResolutionError> {
        // The loader describes a pointer as an `IntPtr`, but it is no primitive.
        if is_pointer(element) {
            return Ok(None);
        }
        Ok(Self::of(&ctx.loader().find_concrete_type(element.clone())?))
    }
}

/// How `Array.Copy` turns the elements of one array into the elements of another: the CLR's
/// `ArrayAssignType`. The support library's `ArrayCopyKind` has the same values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
enum ArrayCopyKind {
    Mismatch = 0,
    Unchanged = 1,
    Widen = 2,
    Box = 3,
    Unbox = 4,
    Cast = 5,
}

/// The CLR's `Array.CanAssignArrayType`.
fn classify_copy<'gc, T: ResolutionOps<'gc> + LoaderOps>(
    ctx: &T,
    source: &ConcreteType,
    destination: &ConcreteType,
) -> Result<ArrayCopyKind, TypeResolutionError> {
    let loader = ctx.loader().as_ref();
    if source == destination
        || loader
            .comparer()
            .concrete_types_equal(source, destination)?
    {
        return Ok(ArrayCopyKind::Unchanged);
    }
    if is_pointer(source) || is_pointer(destination) {
        return Ok(ArrayCopyKind::Mismatch);
    }
    let casts = |from: &ConcreteType, to: &ConcreteType| {
        if let Some((kind, element)) = from.as_array()
            && array_matches_type(loader, kind, element, to)?
        {
            return Ok(true);
        }
        ctx.is_a(from.clone(), to.clone())
    };
    let is_interface = |ty: &ConcreteType| -> Result<bool, TypeResolutionError> {
        Ok(ty.as_array().is_none()
            && matches!(
                loader
                    .find_concrete_type(ty.clone())?
                    .definition()
                    .flags
                    .kind,
                Kind::Interface
            ))
    };
    match (
        source.try_is_value_type(loader)?,
        destination.try_is_value_type(loader)?,
    ) {
        (true, false) => Ok(if casts(source, destination)? {
            ArrayCopyKind::Box
        } else {
            ArrayCopyKind::Mismatch
        }),
        (false, true) => Ok(if casts(destination, source)? {
            ArrayCopyKind::Unbox
        } else {
            ArrayCopyKind::Mismatch
        }),
        (true, true) => {
            let kinds = (
                PrimitiveKind::of_element(ctx, source)?,
                PrimitiveKind::of_element(ctx, destination)?,
            );
            Ok(match kinds {
                (Some(PrimitiveKind::Native), Some(PrimitiveKind::Native)) => {
                    ArrayCopyKind::Unchanged
                }
                (Some(PrimitiveKind::Sized(from)), Some(PrimitiveKind::Sized(to))) => {
                    if from.same_representation(to) {
                        ArrayCopyKind::Unchanged
                    } else if from.can_widen_to(to) {
                        ArrayCopyKind::Widen
                    } else {
                        ArrayCopyKind::Mismatch
                    }
                }
                _ => ArrayCopyKind::Mismatch,
            })
        }
        (false, false) => Ok(if casts(source, destination)? {
            ArrayCopyKind::Unchanged
        } else if casts(destination, source)? || is_interface(source)? || is_interface(destination)?
        {
            ArrayCopyKind::Cast
        } else {
            ArrayCopyKind::Mismatch
        }),
    }
}

#[dotnet_intrinsic("static int DotnetRs.ArrayOps::ClassifyCopy(object, object)")]
pub fn intrinsic_array_classify_copy<
    'gc,
    T: TypedStackOps<'gc> + ExceptionOps<'gc> + ResolutionOps<'gc> + LoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let destination = dotnet_vm_ops::step_try!(pop_array(ctx));
    let source = dotnet_vm_ops::step_try!(pop_array(ctx));
    let source = with_vector(source, |v| v.element.clone());
    let destination = with_vector(destination, |v| v.element.clone());
    let kind = dotnet_vm_ops::vm_try!(classify_copy(ctx, &source, &destination));
    ctx.push_i32(kind as i32);
    StepResult::Continue
}

/// The operands of `CopyFlat` and `WidenFlat`, with the source elements copied out.
///
/// The destination is written only after the source is released, so two copies with reversed
/// arguments cannot acquire the locks in opposite order, and one array may be both.
struct CopyOperands<'gc> {
    source: ObjectRef<'gc>,
    elements: Vec<u8>,
    destination: ObjectRef<'gc>,
    destination_bytes: Range<usize>,
}

fn pop_copy_operands<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
) -> Result<CopyOperands<'gc>, StepResult> {
    let length = ctx.pop_i32();
    let destination_position = ctx.pop_i32();
    let destination = pop_array(ctx)?;
    let source_position = ctx.pop_i32();
    let source = pop_array(ctx)?;
    let elements = with_vector(source, |v| {
        element_range(v, source_position, length).map(|range| v.get()[range].to_vec())
    });
    let destination_bytes = with_vector(destination, |v| {
        element_range(v, destination_position, length)
    });
    match (elements, destination_bytes) {
        (Some(elements), Some(destination_bytes)) => Ok(CopyOperands {
            source,
            elements,
            destination,
            destination_bytes,
        }),
        _ => Err(index_out_of_range(ctx)),
    }
}

#[dotnet_intrinsic("static void DotnetRs.ArrayOps::CopyFlat(object, int, object, int, int)")]
pub fn intrinsic_array_copy_flat<
    'gc,
    T: TypedStackOps<'gc> + ExceptionOps<'gc> + RawMemoryOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let operands = dotnet_vm_ops::step_try!(pop_copy_operands(ctx));
    if operands.elements.len() != operands.destination_bytes.len() {
        return StepResult::internal_error("CopyFlat between arrays of different element sizes");
    }
    write_elements(
        ctx,
        operands.destination,
        operands.destination_bytes.start,
        &operands.elements,
    )
}

#[dotnet_intrinsic("static void DotnetRs.ArrayOps::WidenFlat(object, int, object, int, int)")]
pub fn intrinsic_array_widen_flat<
    'gc,
    T: TypedStackOps<'gc> + ExceptionOps<'gc> + RawMemoryOps<'gc> + LoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let operands = dotnet_vm_ops::step_try!(pop_copy_operands(ctx));
    let source = with_vector(operands.source, |v| v.element.clone());
    let destination = with_vector(operands.destination, |v| v.element.clone());
    let kinds = (
        dotnet_vm_ops::vm_try!(PrimitiveKind::of_element(ctx, &source)),
        dotnet_vm_ops::vm_try!(PrimitiveKind::of_element(ctx, &destination)),
    );
    let (Some(PrimitiveKind::Sized(from)), Some(PrimitiveKind::Sized(to))) = kinds else {
        return StepResult::internal_error("WidenFlat between arrays that are not primitive");
    };
    let mut widened = vec![0; operands.destination_bytes.len()];
    let pairs = operands
        .elements
        .chunks_exact(from.size())
        .zip(widened.chunks_exact_mut(to.size()));
    for (element, out) in pairs {
        if from.widen_bytes(to, element, out).is_none() {
            return StepResult::internal_error("WidenFlat between kinds that do not widen");
        }
    }
    write_elements(
        ctx,
        operands.destination,
        operands.destination_bytes.start,
        &widened,
    )
}

/// The length in bytes of an array argument of a `System.Buffer` member, which must be an array
/// of primitives or enums.
fn buffer_byte_length<'gc, T: ExceptionOps<'gc> + LoaderOps>(
    ctx: &mut T,
    array: ObjectRef<'gc>,
    param_name: &str,
) -> Result<usize, StepResult> {
    let (element, length) = array.as_heap_storage(|storage| match storage {
        HeapStorage::Vec(vector) => (vector.element.clone(), storage.payload_len()),
        _ => unreachable!("Buffer requires an array"),
    });
    match PrimitiveKind::of_element(ctx, &element) {
        Ok(Some(_)) => Ok(length),
        Ok(None) => Err(ctx.throw_argument_exception(
            "System.ArgumentException",
            "Object must be an array of primitives.",
            Some(param_name),
        )),
        Err(error) => Err(StepResult::Error(error.into())),
    }
}

/// `Buffer.ByteLength` and `Buffer.BlockCopy` are handled at the public members because CoreLib's
/// bodies read the array's `MethodTable`. The rest of `System.Buffer` runs CoreLib's IL.
#[dotnet_intrinsic("static int System.Buffer::ByteLength(System.Array)")]
pub fn intrinsic_buffer_byte_length<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc> + LoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let array = ctx.pop_obj();
    if array.0.is_none() {
        return ctx.throw_argument_null(Some("array"));
    }
    let length = dotnet_vm_ops::step_try!(buffer_byte_length(ctx, array, "array"));
    match i32::try_from(length) {
        Ok(length) => {
            ctx.push_i32(length);
            StepResult::Continue
        }
        Err(_) => ctx.throw_by_name_with_message(
            "System.OverflowException",
            "Arithmetic operation resulted in an overflow.",
        ),
    }
}

/// Checks for null, then the element types, then the signs, then the ranges, as CoreLib does.
#[dotnet_intrinsic(
    "static void System.Buffer::BlockCopy(System.Array, int, System.Array, int, int)"
)]
pub fn intrinsic_buffer_block_copy<
    'gc,
    T: TypedStackOps<'gc> + ExceptionOps<'gc> + RawMemoryOps<'gc> + LoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let count = ctx.pop_i32();
    let destination_offset = ctx.pop_i32();
    let destination = ctx.pop_obj();
    let source_offset = ctx.pop_i32();
    let source = ctx.pop_obj();
    for (array, param_name) in [(source, "src"), (destination, "dst")] {
        if array.0.is_none() {
            return ctx.throw_argument_null(Some(param_name));
        }
    }
    let source_length = dotnet_vm_ops::step_try!(buffer_byte_length(ctx, source, "src"));
    let destination_length = dotnet_vm_ops::step_try!(buffer_byte_length(ctx, destination, "dst"));

    let [source_offset, destination_offset, count] = {
        let mut unsigned = [0; 3];
        for (slot, (value, param_name)) in unsigned.iter_mut().zip([
            (source_offset, "srcOffset"),
            (destination_offset, "dstOffset"),
            (count, "count"),
        ]) {
            let Ok(value) = usize::try_from(value) else {
                return ctx.throw_argument_exception(
                    "System.ArgumentOutOfRangeException",
                    &format!("{param_name} ('{value}') must be a non-negative value."),
                    Some(param_name),
                );
            };
            *slot = value;
        }
        unsigned
    };
    // The offsets and the count each fit in 31 bits, so the sums cannot overflow.
    if source_length < source_offset + count || destination_length < destination_offset + count {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "Offset and length were out of bounds for the array or count is greater than the number of elements from index to the end of the source collection.",
        );
    }
    // The source is released before the destination is locked, as in `CopyOperands`.
    let bytes = with_vector(source, |v| {
        v.get()[source_offset..source_offset + count].to_vec()
    });
    write_elements(ctx, destination, destination_offset, &bytes)
}
