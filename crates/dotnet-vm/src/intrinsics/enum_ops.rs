use crate::{
    StepResult,
    stack::ops::{
        CachedEnumFormat, EnumInfoCacheEntry, EnumInfoCacheOps, ExceptionOps, HeapOps, LoaderOps,
        RawMemoryOps, TypedStackOps, VesOps,
    },
};
use dotnet_intrinsics_reflection::{ReflectionIntrinsicHost, common::resolve_runtime_type};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, VmError},
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    runtime::RuntimeType,
};
use dotnet_utils::ByteOffset;
use dotnet_value::{
    StackValue,
    layout::{LayoutManager, Scalar},
    object::ObjectRef,
    pointer::PointerOrigin,
    string::CLRString,
};
use dotnet_vm_ops::{StringStackOps, SupportSlotOps};
use dotnetdll::prelude::{
    BaseType, Constant, MethodReferenceParent, MethodType, TypeSource, UserMethod,
};

use super::object_ops::enum_object_from_stack;

fn enum_storage_layout(storage: &ConcreteType) -> Option<(Scalar, usize, bool)> {
    match storage.get() {
        BaseType::Int8 => Some((Scalar::Int8, 8, true)),
        BaseType::UInt8 => Some((Scalar::UInt8, 8, false)),
        BaseType::Int16 => Some((Scalar::Int16, 16, true)),
        BaseType::UInt16 => Some((Scalar::UInt16, 16, false)),
        BaseType::Int32 => Some((Scalar::Int32, 32, true)),
        BaseType::UInt32 => Some((Scalar::Int32, 32, false)),
        BaseType::Int64 => Some((Scalar::Int64, 64, true)),
        BaseType::UInt64 => Some((Scalar::Int64, 64, false)),
        _ => None,
    }
}

fn enum_unsigned_storage_type(enum_type: &TypeDescription) -> Option<ConcreteType> {
    let underlying = enum_type.is_enum()?;
    let method_type: MethodType = underlying.clone().into();
    let MethodType::Base(base) = method_type else {
        return None;
    };
    let storage = match base.as_ref() {
        BaseType::Int8 | BaseType::UInt8 => BaseType::UInt8,
        BaseType::Int16 | BaseType::UInt16 => BaseType::UInt16,
        BaseType::Int32 | BaseType::UInt32 => BaseType::UInt32,
        BaseType::Int64 | BaseType::UInt64 => BaseType::UInt64,
        _ => return None,
    };
    Some(ConcreteType::new(enum_type.resolution, storage))
}

fn constant_bits(value: &Constant) -> Option<u128> {
    match value {
        Constant::Boolean(value) => Some(u128::from(u8::from(*value))),
        Constant::Char(value) => Some(u128::from(*value)),
        Constant::Int8(value) => Some(u128::from(*value as u8)),
        Constant::UInt8(value) => Some(u128::from(*value)),
        Constant::Int16(value) => Some(u128::from(*value as u16)),
        Constant::UInt16(value) => Some(u128::from(*value)),
        Constant::Int32(value) => Some(u128::from(*value as u32)),
        Constant::UInt32(value) => Some(u128::from(*value)),
        Constant::Int64(value) => Some(u128::from(*value as u64)),
        Constant::UInt64(value) => Some(u128::from(*value)),
        Constant::Float32(_) | Constant::Float64(_) | Constant::String(_) | Constant::Null => None,
    }
}

fn method_parent_type_name(
    parent: &MethodType,
    resolution: &dotnetdll::prelude::Resolution<'_>,
) -> Option<String> {
    let MethodType::Base(base) = parent else {
        return None;
    };
    let BaseType::Type { source, .. } = base.as_ref() else {
        return None;
    };
    match source {
        TypeSource::User(user) => Some(user.type_name(resolution)),
        TypeSource::Generic { base, .. } => Some(base.type_name(resolution)),
    }
}

fn enum_has_flags_attribute(enum_type: &TypeDescription) -> Result<bool, StepResult> {
    let resolution = enum_type.resolution.definition();
    let attributes = resolution
        .type_attributes(enum_type.index)
        .map_err(|error| {
            StepResult::Error(VmError::Execution(ExecutionError::TypeMismatch {
                expected: "valid enum type custom attributes",
                actual: error.to_string().into(),
            }))
        })?;
    Ok(attributes.iter().any(|attribute| {
        let type_name = match attribute.constructor {
            UserMethod::Definition(index) => {
                Some(resolution[index.parent_type()].nested_type_name(resolution))
            }
            UserMethod::Reference(index) => match &resolution[index].parent {
                MethodReferenceParent::Type(parent) => method_parent_type_name(parent, resolution),
                MethodReferenceParent::VarargMethod(index) => {
                    Some(resolution[index.parent_type()].nested_type_name(resolution))
                }
                MethodReferenceParent::Module(_) => None,
            },
        };
        type_name.as_deref() == Some("System.FlagsAttribute")
    }))
}

/// `Enum_GetValuesAndNames` yields metadata order. CoreLib's `EnumInfo<TStorage>` leaves
/// already-ordered values alone, otherwise it calls `Array.Sort(values, names)`. Port the
/// unsigned-integral path of `GenericArraySortHelper<TKey, TValue>` so duplicate members
/// undergo the same permutation before formatting chooses a name by index.
fn sort_enum_values(values: &mut [(u128, String)]) {
    if values.windows(2).all(|pair| pair[0].0 <= pair[1].0) {
        return;
    }
    let depth_limit = 2 * (usize::BITS - values.len().leading_zeros()) as usize;
    intro_sort(values, depth_limit);
}

const INTROSORT_SIZE_THRESHOLD: usize = 16;

fn swap_if_greater(values: &mut [(u128, String)], i: usize, j: usize) {
    if values[i].0 > values[j].0 {
        values.swap(i, j);
    }
}

fn intro_sort(mut values: &mut [(u128, String)], mut depth_limit: usize) {
    while values.len() > 1 {
        let size = values.len();
        if size <= INTROSORT_SIZE_THRESHOLD {
            match size {
                2 => swap_if_greater(values, 0, 1),
                3 => {
                    swap_if_greater(values, 0, 1);
                    swap_if_greater(values, 0, 2);
                    swap_if_greater(values, 1, 2);
                }
                _ => insertion_sort(values),
            }
            return;
        }
        if depth_limit == 0 {
            heap_sort(values);
            return;
        }
        depth_limit -= 1;
        let pivot = pick_pivot_and_partition(values);
        let (low, high) = values.split_at_mut(pivot);
        intro_sort(&mut high[1..], depth_limit);
        values = low;
    }
}

fn pick_pivot_and_partition(values: &mut [(u128, String)]) -> usize {
    let high = values.len() - 1;
    let middle = high / 2;
    swap_if_greater(values, 0, middle);
    swap_if_greater(values, 0, high);
    swap_if_greater(values, middle, high);
    let pivot = values[middle].0;
    values.swap(middle, high - 1);
    let (mut left, mut right) = (0, high - 1);
    while left < right {
        left += 1;
        while values[left].0 < pivot {
            left += 1;
        }
        right -= 1;
        while pivot < values[right].0 {
            right -= 1;
        }
        if left >= right {
            break;
        }
        values.swap(left, right);
    }
    values.swap(left, high - 1);
    left
}

fn insertion_sort(values: &mut [(u128, String)]) {
    for i in 1..values.len() {
        let mut j = i;
        while j > 0 && values[j].0 < values[j - 1].0 {
            values.swap(j, j - 1);
            j -= 1;
        }
    }
}

fn heap_sort(values: &mut [(u128, String)]) {
    let n = values.len();
    for i in (1..=n / 2).rev() {
        down_heap(values, i, n);
    }
    for i in (2..=n).rev() {
        values.swap(0, i - 1);
        down_heap(values, 1, i - 1);
    }
}

/// One-based sift-down over the first `n` elements, as in CoreCLR's `DownHeap`.
fn down_heap(values: &mut [(u128, String)], mut i: usize, n: usize) {
    while i <= n / 2 {
        let mut child = 2 * i;
        if child < n && values[child - 1].0 < values[child].0 {
            child += 1;
        }
        if values[i - 1].0 >= values[child - 1].0 {
            break;
        }
        values.swap(i - 1, child - 1);
        i = child;
    }
}

fn type_mismatch(expected: &'static str, actual: impl std::fmt::Debug) -> StepResult {
    StepResult::Error(VmError::Execution(ExecutionError::TypeMismatch {
        expected,
        actual: format!("{actual:?}").into(),
    }))
}

fn write_array_element<'gc, T: RawMemoryOps<'gc>>(
    ctx: &mut T,
    array: &ObjectRef<'gc>,
    index: usize,
    stride: usize,
    value: StackValue<'gc>,
    layout: &LayoutManager,
) -> Result<(), StepResult> {
    let offset = ByteOffset::new(index.checked_mul(stride).ok_or_else(|| {
        StepResult::Error(VmError::Execution(ExecutionError::TypeMismatch {
            expected: "a representable enum metadata array offset",
            actual: "array offset overflow".into(),
        }))
    })?);
    // SAFETY: F10.RawMemoryAccessValid — `array` is the registered owner of a newly allocated
    // vector with `index < length`; `stride` is the matching element size and `layout` is the
    // vector's exact element layout.
    unsafe {
        ctx.write_unaligned(PointerOrigin::Heap(*array), offset, value, layout)
            .map_err(|error| StepResult::Error(error.into()))
    }
}

fn create_values_array<'gc, T: HeapOps<'gc> + RawMemoryOps<'gc>>(
    ctx: &mut T,
    storage: &ConcreteType,
    scalar: Scalar,
    width: usize,
    signed: bool,
    values: &[(u128, String)],
) -> Result<ObjectRef<'gc>, StepResult> {
    let vector = ctx
        .new_vector(storage.clone(), values.len())
        .map_err(|error| StepResult::Error(error.into()))?;
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let array = ctx.alloc_vec_ref(gc, vector);
    let layout = LayoutManager::Scalar(scalar);
    let stride = width / 8;
    for (index, (bits, _)) in values.iter().enumerate() {
        let value = match (width, signed) {
            (8, true) => StackValue::Int32(*bits as u8 as i8 as i32),
            (8, false) => StackValue::Int32(*bits as u8 as i32),
            (16, true) => StackValue::Int32(*bits as u16 as i16 as i32),
            (16, false) => StackValue::Int32(*bits as u16 as i32),
            (32, _) => StackValue::Int32(*bits as u32 as i32),
            (64, _) => StackValue::Int64(*bits as u64 as i64),
            _ => unreachable!("enum storage width is validated"),
        };
        write_array_element(ctx, &array, index, stride, value, &layout)?;
    }
    Ok(array)
}

fn create_names_array<'gc, T: HeapOps<'gc> + RawMemoryOps<'gc> + StringStackOps<'gc>>(
    ctx: &mut T,
    enum_type: &TypeDescription,
    names: &[String],
) -> Result<(ObjectRef<'gc>, Vec<ObjectRef<'gc>>), StepResult> {
    let string_type = ConcreteType::new(enum_type.resolution, BaseType::String);
    let vector = ctx
        .new_vector(string_type, names.len())
        .map_err(|error| StepResult::Error(error.into()))?;
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let array = ctx.alloc_vec_ref(gc, vector);
    let layout = LayoutManager::Scalar(Scalar::ObjectRef);
    let stride = ObjectRef::SIZE;
    let mut name_objects = Vec::with_capacity(names.len());
    for (index, name) in names.iter().enumerate() {
        ctx.push_string(CLRString::from(name.as_str()));
        let string = ctx.pop_obj();
        name_objects.push(string);
        write_array_element(
            ctx,
            &array,
            index,
            stride,
            StackValue::ObjectRef(string),
            &layout,
        )?;
    }
    Ok((array, name_objects))
}

fn create_enum_info<'gc, T>(
    ctx: &mut T,
    enum_type: &TypeDescription,
    storage_type: &ConcreteType,
    storage_layout: (Scalar, usize, bool),
    get_names: bool,
) -> Result<EnumInfoCacheEntry<'gc>, StepResult>
where
    T: LoaderOps + HeapOps<'gc> + RawMemoryOps<'gc> + StringStackOps<'gc>,
{
    let (scalar, width, signed) = storage_layout;
    let mask = (1u128 << width) - 1;
    let mut values = enum_type
        .definition()
        .fields
        .iter()
        .filter(|field| field.literal)
        .filter_map(|field| {
            let constant = field.default.as_ref()?;
            let bits = constant_bits(constant)? & mask;
            Some((bits, field.name.to_string()))
        })
        .collect::<Vec<_>>();
    // Enum values are sorted by their unsigned storage representation. Keeping each name beside
    // its value preserves the metadata alignment required by EnumInfo's binary-search callers.
    sort_enum_values(&mut values);

    let flags = enum_has_flags_attribute(enum_type)?;
    // Matches CoreLib's `Enum.AreSequentialFromZero`, which is also true for an enum with no values.
    let sequential_from_zero = values
        .iter()
        .enumerate()
        .all(|(index, (bits, _))| *bits == index as u128);
    let values_array = create_values_array(ctx, storage_type, scalar, width, signed, &values)?;
    let (names_array, name_objects) = if get_names {
        let (array, objects) = create_names_array(
            ctx,
            enum_type,
            &values
                .iter()
                .map(|(_, name)| name.clone())
                .collect::<Vec<_>>(),
        )?;
        (Some(array), objects)
    } else {
        (None, Vec::new())
    };

    let enum_info_type = ctx
        .loader()
        .corlib_type("System.Enum+EnumInfo`1")
        .map_err(|error| StepResult::Error(error.into()))?;
    let lookup = GenericLookup::new(vec![storage_type.clone()]);
    let info = ctx
        .new_object_with_lookup(enum_info_type, &lookup)
        .map_err(|error| StepResult::Error(error.into()))?;
    info.instance_storage
        .field::<u8>(enum_info_type, "HasFlagsAttribute")
        .expect("EnumInfo<TStorage>.HasFlagsAttribute exists in CoreLib")
        .write(u8::from(flags));
    info.instance_storage
        .field::<u8>(enum_info_type, "ValuesAreSequentialFromZero")
        .expect("EnumInfo<TStorage>.ValuesAreSequentialFromZero exists in CoreLib")
        .write(u8::from(sequential_from_zero));
    let slot = info
        .instance_storage
        .field::<ObjectRef<'gc>>(enum_info_type, "Values")
        .expect("EnumInfo<TStorage>.Values is an array reference");
    // SAFETY: F1.GcHandleRooted — the values array is live in this mutation, and the new
    // EnumInfo instance will trace its Values field once published.
    unsafe { slot.write_reference(values_array) };
    if let Some(names_array) = names_array {
        let slot = info
            .instance_storage
            .field::<ObjectRef<'gc>>(enum_info_type, "Names")
            .expect("EnumInfo<TStorage>.Names is an array reference");
        // SAFETY: F1.GcHandleRooted — the names array was allocated in this mutation and
        // will be traced through the EnumInfo's Names slot.
        unsafe { slot.write_reference(names_array) };
    }

    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let info = ctx.alloc_obj_ref(gc, info);
    Ok(EnumInfoCacheEntry {
        info,
        names_cached: get_names,
        has_flags_attribute: flags,
        values_are_sequential_from_zero: sequential_from_zero,
        storage_width: width,
        values,
        name_objects,
    })
}

fn cor_element_type(enum_type: &TypeDescription) -> Result<i32, StepResult> {
    let Some(underlying) = enum_type.is_enum() else {
        return Err(type_mismatch("an enum type", enum_type.type_name()));
    };
    let method_type: MethodType = underlying.clone().into();
    let MethodType::Base(base) = method_type else {
        return Err(type_mismatch("an integral enum storage type", method_type));
    };
    match base.as_ref() {
        BaseType::Int8 => Ok(4),
        BaseType::UInt8 => Ok(5),
        BaseType::Int16 => Ok(6),
        BaseType::UInt16 => Ok(7),
        BaseType::Int32 => Ok(8),
        BaseType::UInt32 => Ok(9),
        BaseType::Int64 => Ok(10),
        BaseType::UInt64 => Ok(11),
        _ => Err(type_mismatch("an integral enum storage type", base)),
    }
}

#[dotnet_intrinsic("System.Reflection.CorElementType System.Enum::InternalGetCorElementType()")]
#[dotnet_intrinsic(
    "static System.Reflection.CorElementType System.Enum::InternalGetCorElementType(System.RuntimeType)"
)]
pub(super) fn enum_internal_get_cor_element_type<
    'gc,
    T: ExceptionOps<'gc> + LoaderOps + TypedStackOps<'gc> + ReflectionIntrinsicHost<'gc>,
>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let enum_type = if method.signature().instance {
        let this = ctx.pop();
        match enum_object_from_stack(ctx, this) {
            Ok(enum_object) => enum_object.description,
            Err(step) => return step,
        }
    } else {
        let runtime_type_value = ctx.pop();
        let runtime_type_object = match runtime_type_value {
            StackValue::ObjectRef(object) if object.0.is_some() => object,
            other => return type_mismatch("a non-null System.RuntimeType", other),
        };
        let runtime_type = dotnet_vm_ops::vm_try!(resolve_runtime_type(ctx, runtime_type_object));
        match runtime_type {
            RuntimeType::Type(enum_type) | RuntimeType::Generic(enum_type, _) => enum_type,
            other => return type_mismatch("a System.RuntimeType describing an enum", other),
        }
    };

    let element_type = match cor_element_type(&enum_type) {
        Ok(element_type) => element_type,
        Err(step) => return step,
    };
    ctx.push_i32(element_type);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static System.Enum+EnumInfo<TStorage> System.Enum::GetEnumInfo<TStorage>(System.RuntimeType, bool)"
)]
pub(super) fn enum_get_enum_info<
    'gc,
    T: EnumInfoCacheOps<'gc>
        + ExceptionOps<'gc>
        + LoaderOps
        + HeapOps<'gc>
        + RawMemoryOps<'gc>
        + TypedStackOps<'gc>
        + ReflectionIntrinsicHost<'gc>,
>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let get_names = ctx.pop_i32() != 0;
    let runtime_type_value = ctx.pop();
    let runtime_type_object = match runtime_type_value {
        StackValue::ObjectRef(object) if object.0.is_some() => object,
        other => return type_mismatch("a non-null System.RuntimeType", other),
    };
    let runtime_type = dotnet_vm_ops::vm_try!(resolve_runtime_type(ctx, runtime_type_object));
    let enum_type = match runtime_type {
        RuntimeType::Type(enum_type) | RuntimeType::Generic(enum_type, _) => enum_type,
        _ => return type_mismatch("a System.RuntimeType describing an enum", runtime_type),
    };
    if enum_type.is_enum().is_none() {
        return type_mismatch("an enum type", enum_type.type_name());
    }

    let storage_type = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    let Some(storage_layout) = enum_storage_layout(&storage_type) else {
        return type_mismatch("an integral enum storage type", storage_type);
    };
    if let Some((cached_info, names_cached)) = ctx.cached_enum_info(&enum_type, &storage_type)
        && (!get_names || names_cached)
    {
        ctx.push_obj(cached_info);
        return StepResult::Continue;
    }

    let info = match create_enum_info(ctx, &enum_type, &storage_type, storage_layout, get_names) {
        Ok(info) => info,
        Err(step) => return step,
    };
    let info_object = info.info;
    ctx.cache_enum_info(enum_type, storage_type, info);
    ctx.push_obj(info_object);
    StepResult::Continue
}

/// Return the cached metadata arrays used by CoreLib's Enum.GetEnumInfo<TStorage>.
#[dotnet_intrinsic("string[] System.RuntimeType::GetEnumInfoNames()")]
#[dotnet_intrinsic("System.Array System.RuntimeType::GetEnumInfoValues()")]
pub(super) fn runtime_type_enum_info<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let want_names = &*method.method().name == "GetEnumInfoNames";
    let receiver = ctx.pop_obj();
    let runtime_type = dotnet_vm_ops::vm_try!(resolve_runtime_type(ctx, receiver));
    let enum_type = match runtime_type {
        RuntimeType::Type(enum_type) | RuntimeType::Generic(enum_type, _) => enum_type,
        other => return type_mismatch("a runtime enum type", other),
    };
    let Some(storage) = enum_unsigned_storage_type(&enum_type) else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "Type provided must be an Enum.",
        );
    };
    if !ctx
        .cached_enum_info(&enum_type, &storage)
        .is_some_and(|(_, has_names)| !want_names || has_names)
    {
        let Some(layout) = enum_storage_layout(&storage) else {
            return type_mismatch("an integral enum storage type", storage);
        };
        let entry = match create_enum_info(ctx, &enum_type, &storage, layout, want_names) {
            Ok(entry) => entry,
            Err(step) => return step,
        };
        ctx.cache_enum_info(enum_type, storage.clone(), entry);
    }
    let (info, _) = ctx
        .cached_enum_info(&enum_type, &storage)
        .expect("cached enum info");
    let info_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_type("System.Enum+EnumInfo`1"));
    let field = if want_names { "Names" } else { "Values" };
    let array = info
        .try_as_heap_storage(|storage| match storage {
            dotnet_value::object::HeapStorage::Obj(object) => {
                let slot = object
                    .instance_storage
                    .field::<ObjectRef<'gc>>(info_type, field)
                    .expect("EnumInfo array field");
                // SAFETY: F1.GcHandleRooted — the live EnumInfo holds its array in this
                // traced slot in the current mutation.
                unsafe { slot.read_reference() }
            }
            _ => unreachable!("EnumInfo is an object"),
        })
        .expect("EnumInfo is accessible");
    ctx.push_obj(array);
    StepResult::Continue
}

/// `Enum.ToString()` over the same per-arena metadata `GetEnumInfo<TStorage>` returns.
///
/// Every other format and parse path runs CoreLib's shared code. This one stays direct because
/// interpreting CoreLib's generic-math `ToStringInlined`/`FormatFlagNames` costs several times as
/// much per call; `EnumInfoCacheEntry::format_value` follows those methods' member selection,
/// including which of several duplicate-valued names is returned.
#[dotnet_intrinsic("string System.Enum::ToString()")]
pub(super) fn enum_to_string<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let receiver = ctx.pop();
    let enum_object = match enum_object_from_stack(ctx, receiver.clone()) {
        Ok(object) => object,
        Err(step) => return step,
    };
    let Some((enum_type, value_bits)) = super::object_ops::read_enum_bits(&enum_object) else {
        return type_mismatch("an enum value", enum_object.description.type_name());
    };
    let Some(storage_type) = enum_unsigned_storage_type(&enum_type) else {
        return type_mismatch("an integral enum storage type", enum_type.type_name());
    };
    if !ctx
        .cached_enum_info(&enum_type, &storage_type)
        .is_some_and(|(_, names_cached)| names_cached)
    {
        let Some(storage_layout) = enum_storage_layout(&storage_type) else {
            return type_mismatch("an integral enum storage type", storage_type);
        };
        let entry = match create_enum_info(ctx, &enum_type, &storage_type, storage_layout, true) {
            Ok(entry) => entry,
            Err(step) => return step,
        };
        ctx.cache_enum_info(enum_type, storage_type.clone(), entry);
    }
    match ctx.format_cached_enum_type(&enum_type, &storage_type, value_bits) {
        Some(CachedEnumFormat::Name(name)) => ctx.push_obj(name),
        Some(CachedEnumFormat::Text(text)) => ctx.push_string(CLRString::from(text.as_str())),
        None => {
            // CoreLib uses the underlying integer's current-culture formatting for unnamed values.
            use dotnetdll::prelude::{MethodMemberIndex, ParameterType};
            let Some(index) = method.parent.definition().methods.iter().position(|candidate| {
                candidate.name == "ToString" && candidate.signature.instance && matches!(
                    candidate.signature.parameters.as_slice(),
                    [parameter] if matches!(&parameter.1, ParameterType::Value(MethodType::Base(ty)) if matches!(ty.as_ref(), BaseType::String))
                )
            }) else {
                return StepResult::not_implemented("CoreLib Enum.ToString(string) is missing");
            };
            let decimal_format = MethodDescription::new(
                method.parent,
                GenericLookup::default(),
                MethodMemberIndex::Method(index),
            );
            ctx.push(receiver);
            ctx.push_string(CLRString::from("D"));
            return ctx.redirect_method(decimal_format, GenericLookup::default());
        }
    }
    StepResult::Continue
}

/// Boxes a non-generic `Enum.Parse`, `Enum.TryParse` or `Enum.ToObject` result.
///
/// CoreLib's body forwards to `RuntimeHelpers.Box(ref byte, RuntimeTypeHandle)`, which reaches
/// `RuntimeType`'s native box cache. The value arrives sign- or zero-extended to `long` from the
/// enum's underlying type, so truncating it to the storage width preserves the enum value.
#[dotnet_intrinsic("static object System.Enum::InternalBoxEnum(System.RuntimeTypeHandle, long)")]
pub(super) fn enum_internal_box_enum<
    'gc,
    T: ExceptionOps<'gc>
        + LoaderOps
        + HeapOps<'gc>
        + TypedStackOps<'gc>
        + ReflectionIntrinsicHost<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_i64();
    let handle = ctx.pop_value_type();
    let field = ctx
        .loader()
        .rth_value_field(&handle.instance_storage, handle.description)
        .expect("validated RuntimeTypeHandle support slot");
    // SAFETY: F1.GcHandleRooted — The VM supplied the RuntimeTypeHandle in the current mutation.
    // Its traced value slot retains the referenced runtime type.
    let runtime_type_object = unsafe { field.read_reference() };
    if runtime_type_object.0.is_none() {
        return type_mismatch("a non-null RuntimeTypeHandle", runtime_type_object);
    }
    let runtime_type = dotnet_vm_ops::vm_try!(resolve_runtime_type(ctx, runtime_type_object));
    let enum_type = match runtime_type {
        RuntimeType::Type(enum_type) | RuntimeType::Generic(enum_type, _) => enum_type,
        other => return type_mismatch("a RuntimeTypeHandle describing an enum", other),
    };
    let element_type = match cor_element_type(&enum_type) {
        Ok(element_type) => element_type,
        Err(step) => return step,
    };
    // ELEMENT_TYPE_I8 and ELEMENT_TYPE_U8 use the full value; narrower storage takes the low bits.
    let stack_value = if matches!(element_type, 10 | 11) {
        StackValue::Int64(value)
    } else {
        StackValue::Int32(value as i32)
    };
    let enum_concrete = ConcreteType::from(enum_type);
    let boxed = dotnet_vm_ops::vm_try!(ctx.box_value(&enum_concrete, stack_value));
    ctx.push_obj(boxed);
    StepResult::Continue
}

#[cfg(test)]
mod tests {
    use super::sort_enum_values;

    fn sorted_names(members: &[(&str, u128)]) -> String {
        let mut values = members
            .iter()
            .map(|(name, value)| (*value, (*name).to_string()))
            .collect::<Vec<_>>();
        sort_enum_values(&mut values);
        values
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }

    // Expected orders are `Enum.GetNames<T>()` output from .NET 10.0.14 for the same declarations.
    #[test]
    fn small_unsorted_enums_keep_duplicate_metadata_order() {
        let members = [("S3", 3), ("A", 1), ("B", 1), ("S2", 2), ("C", 1)];
        assert_eq!(sorted_names(&members), "A,B,C,S2,S3");
    }

    #[test]
    fn partitioned_enums_reorder_duplicates_like_coreclr() {
        let mut middle = (0..16)
            .map(|i| (format!("X{i}"), i as u128))
            .collect::<Vec<_>>();
        middle.extend([("D1", 3), ("D2", 3), ("D3", 3)].map(|(n, v)| (n.to_string(), v)));
        let members = middle
            .iter()
            .map(|(name, value)| (name.as_str(), *value))
            .collect::<Vec<_>>();
        assert_eq!(
            sorted_names(&members),
            "X0,X1,X2,D1,D2,D3,X3,X4,X5,X6,X7,X8,X9,X10,X11,X12,X13,X14,X15"
        );

        let mut reversed = (0..21)
            .map(|i| (format!("R{i}"), 20 - i as u128))
            .collect::<Vec<_>>();
        reversed.extend([("RA", 5), ("RB", 5)].map(|(n, v)| (n.to_string(), v)));
        let members = reversed
            .iter()
            .map(|(name, value)| (name.as_str(), *value))
            .collect::<Vec<_>>();
        assert_eq!(
            sorted_names(&members),
            "R20,R19,R18,R17,R16,RB,R15,RA,R14,R13,R12,R11,R10,R9,R8,R7,R6,R5,R4,R3,R2,R1,R0"
        );
    }

    #[test]
    fn already_sorted_enums_keep_metadata_order() {
        let members = (0..20)
            .map(|i| (format!("N{i}"), (i / 3) as u128))
            .collect::<Vec<_>>();
        let members = members
            .iter()
            .map(|(name, value)| (name.as_str(), *value))
            .collect::<Vec<_>>();
        let expected = (0..20)
            .map(|i| format!("N{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(sorted_names(&members), expected);
    }
}
