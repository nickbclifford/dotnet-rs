use crate::{
    StepResult,
    instructions::NULL_REF_MSG,
    layout::type_layout,
    stack::ops::{
        EvalStackOps, ExceptionOps, HeapOps, LoaderOps, RawMemoryOps, ReflectionOps, ResolutionOps,
        TypedStackOps, VmResolutionOps,
    },
};
use dotnet_macros::dotnet_instruction;
use dotnet_types::TypeDescription;
use dotnet_utils::ByteOffset;
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, Scalar},
    object::{HeapStorage, ObjectRef},
    pointer::{ManagedPtr, PointerOrigin},
};
use dotnet_vm_ops::instance_of::object_is_instance_of;
use dotnetdll::prelude::*;
use std::ptr::NonNull;

pub(super) const INVALID_PROGRAM_MSG: &str = "Common Language Runtime detected an invalid program.";
pub(super) const INDEX_OUT_OF_RANGE_MSG: &str = "Index was outside the bounds of the array.";
const OVERFLOW_MSG: &str = "Arithmetic operation resulted in an overflow.";
const INVALID_CAST_MSG: &str = "Specified cast is not valid.";
pub(super) const ARRAY_TYPE_MISMATCH_MSG: &str =
    "Attempted to access an element as a type incompatible with the array.";

macro_rules! pop_array_index {
    ($ctx:expr) => {{
        match vm_pop!($ctx) {
            StackValue::Int32(i) => i as usize,
            StackValue::NativeInt(i) => i as usize,
            _ => {
                return $ctx.throw_by_name_with_message(
                    "System.InvalidProgramException",
                    INVALID_PROGRAM_MSG,
                );
            }
        }
    }};
}

macro_rules! check_array_obj {
    ($ctx:expr, $array:expr) => {{
        let array = $array;
        let StackValue::ObjectRef(obj) = array else {
            return $ctx
                .throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG);
        };

        if obj.0.is_none() {
            return $ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
        }

        obj
    }};
    ($ctx:expr, null_first, $array:expr) => {{
        let array = $array;
        if array.is_null() {
            return $ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
        }
        let StackValue::ObjectRef(obj) = array else {
            return $ctx
                .throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG);
        };

        obj
    }};
}

macro_rules! checked_array_element_offset {
    ($ctx:expr, $layout:expr, $index:expr) => {{
        let Some(offset) = ($layout).size().as_usize().checked_mul($index) else {
            return $ctx.throw_by_name_with_message(
                "System.IndexOutOfRangeException",
                INDEX_OUT_OF_RANGE_MSG,
            );
        };
        ByteOffset::new(offset)
    }};
}

#[dotnet_instruction(LoadElement { param0 })]
pub fn ldelem<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
    param0: &MethodType,
) -> StepResult {
    let index = pop_array_index!(ctx);
    let obj = check_array_obj!(ctx, vm_pop!(ctx));

    let res_ctx = ctx.current_context();
    let load_type = dotnet_vm_ops::vm_try!(res_ctx.make_concrete(param0));
    let layout = dotnet_vm_ops::vm_try!(type_layout(load_type.clone(), &res_ctx));
    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(load_type));
    load_element(ctx, obj, index, &layout, target_type)
}

/// Pushes the element of `obj` at flat position `index`, read as a `target_type` with `layout`.
#[inline]
pub(super) fn load_element<'gc, T: EvalStackOps<'gc> + ExceptionOps<'gc> + RawMemoryOps<'gc>>(
    ctx: &mut T,
    obj: ObjectRef<'gc>,
    index: usize,
    layout: &LayoutManager,
    target_type: TypeDescription,
) -> StepResult {
    let offset = checked_array_element_offset!(ctx, layout, index);

    // SAFETY: F10.RawMemoryAccessValid — the origin is the array `obj` itself; heap-origin reads bounds-check `offset` and check `layout` against the array's element layout, so a bad index or element type returns `Err` (thrown below) without reading.
    let value = match unsafe {
        ctx.read_unaligned(PointerOrigin::Heap(obj), offset, layout, Some(target_type))
    } {
        Ok(v) => v,
        Err(_) => {
            return ctx.throw_by_name_with_message(
                "System.IndexOutOfRangeException",
                INDEX_OUT_OF_RANGE_MSG,
            );
        }
    };
    ctx.push(value);
    StepResult::Continue
}

#[dotnet_instruction(LoadElementPrimitive { param0 })]
pub fn ldelem_primitive<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
    param0: LoadType,
) -> StepResult {
    let index = pop_array_index!(ctx);
    let obj = check_array_obj!(ctx, vm_pop!(ctx));

    let layout = match param0 {
        LoadType::Int8 => Scalar::Int8,
        LoadType::UInt8 => Scalar::UInt8,
        LoadType::Int16 => Scalar::Int16,
        LoadType::UInt16 => Scalar::UInt16,
        LoadType::Int32 | LoadType::UInt32 => Scalar::Int32,
        LoadType::Int64 => Scalar::Int64,
        LoadType::Float32 => Scalar::Float32,
        LoadType::Float64 => Scalar::Float64,
        LoadType::IntPtr => Scalar::NativeInt,
        LoadType::Object => Scalar::ObjectRef,
    };
    let layout = LayoutManager::Scalar(layout);
    let offset = checked_array_element_offset!(ctx, layout, index);

    // SAFETY: F10.RawMemoryAccessValid — the origin is the array `obj` itself; heap-origin reads bounds-check `offset` and check `layout` against the array's element layout, so a bad index or element type returns `Err` (thrown below) without reading.
    let value = match unsafe { ctx.read_unaligned(PointerOrigin::Heap(obj), offset, &layout, None) }
    {
        Ok(v) => v,
        Err(_) => {
            return ctx.throw_by_name_with_message(
                "System.IndexOutOfRangeException",
                INDEX_OUT_OF_RANGE_MSG,
            );
        }
    };
    ctx.push(value);
    StepResult::Continue
}

#[dotnet_instruction(LoadElementAddress { param0 })]
pub fn ldelema<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,

    param0: &MethodType,
) -> StepResult {
    ldelema_internal(ctx, param0, false)
}

#[dotnet_instruction(LoadElementAddressReadonly(param0))]
pub fn ldelema_readonly<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
    param0: &MethodType,
) -> StepResult {
    ldelema_internal(ctx, param0, true)
}

fn ldelema_internal<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
    param0: &MethodType,
    readonly: bool,
) -> StepResult {
    let index = pop_array_index!(ctx);
    let obj = check_array_obj!(ctx, null_first, vm_pop!(ctx));

    let res_ctx = ctx.current_context();
    let element = dotnet_vm_ops::vm_try!(res_ctx.make_concrete(param0));
    let element_layout = dotnet_vm_ops::vm_try!(type_layout(element.clone(), &res_ctx));
    let target_type = ctx
        .loader()
        .find_concrete_type(element)
        .expect("Array element type must exist for ldelema");
    element_address(ctx, obj, index, &element_layout, target_type, readonly)
}

/// Pushes a managed pointer to the element of `obj` at flat position `index`, typed as
/// `target_type`, whose layout is `element_layout`.
#[inline]
pub(super) fn element_address<'gc, T: EvalStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    obj: ObjectRef<'gc>,
    index: usize,
    element_layout: &LayoutManager,
    target_type: TypeDescription,
    readonly: bool,
) -> StepResult {
    let element_offset = checked_array_element_offset!(ctx, element_layout, index);
    let result = dotnet_vm_ops::vm_try!(obj.try_as_vector(|v| {
        if index >= v.layout.length {
            return Err(());
        }
        #[expect(clippy::multiple_unsafe_ops_per_block, reason = "retrieving vector storage and deriving its checked element address share one bounds proof")]
        // SAFETY: F2.DescriptorMatchesEcmaLayout; F10.RawMemoryAccessValid — `index < v.layout.length`
        // and the element stride place `element_offset` within the live Vec payload; `raw_data_ptr`
        // is the allocation base, not a slice-derived pointer. The `ManagedPtr` below separately
        // retains `obj` as its owner; this raw address alone is not a root or access right.
        let ptr = unsafe { v.raw_data_ptr().add(element_offset.as_usize()) };
        Ok(ptr)
    }));

    let ptr = match result {
        Ok(p) => p,
        Err(_) => {
            return ctx.throw_by_name_with_message(
                "System.IndexOutOfRangeException",
                INDEX_OUT_OF_RANGE_MSG,
            );
        }
    };

    ctx.push(StackValue::ManagedPtr(
        ManagedPtr::new(
            NonNull::new(ptr),
            target_type,
            Some(obj),
            readonly,
            Some(element_offset),
        )
        .into(),
    ));

    StepResult::Continue
}

/// The store check of ECMA-335 III.4.26 and III.4.27: a non-null reference stored into an array
/// must be an instance of the array's own element type, which array covariance lets differ from
/// the static type the instruction names (`object[] a = new string[1]; a[0] = 1;`).
///
/// With an `index`, one that is out of range reports compatible, so the store itself raises the
/// range error first, as the CLR orders the two checks for `stelem`.
pub(super) fn store_is_compatible<'gc, T: ResolutionOps<'gc> + ReflectionOps<'gc> + LoaderOps>(
    ctx: &mut T,
    array: ObjectRef<'gc>,
    index: Option<usize>,
    value: &StackValue<'gc>,
) -> Result<bool, StepResult> {
    let StackValue::ObjectRef(value @ ObjectRef(Some(_))) = value else {
        return Ok(true);
    };
    let value_is_string = value.as_heap_storage(|storage| matches!(storage, HeapStorage::Str(_)));
    let element = array.as_heap_storage(|storage| match storage {
        HeapStorage::Vec(v) if index.is_none_or(|index| index < v.layout.length) => {
            match v.element.get() {
                // The two commonest element types need no hierarchy walk.
                BaseType::Object => None,
                BaseType::String if value_is_string => None,
                _ => Some(v.element.clone()),
            }
        }
        _ => None,
    });
    let Some(element) = element else {
        return Ok(true);
    };
    // Probe with the object header borrowed, so a hit clones nothing.
    let cached = value.as_heap_storage(|stored| {
        STORE_CHECK_MEMO.with_borrow_mut(|memo| memo.get(&element, stored))
    });
    if let Some(compatible) = cached {
        return Ok(compatible);
    }
    let compatible = object_is_instance_of(ctx, *value, element.clone())?;
    let (slot, stored) = value.as_heap_storage(|stored| {
        (
            StoreCheckMemo::slot(&element, stored),
            StoredType::of(stored),
        )
    });
    let entry = StoreCheckEntry {
        element,
        stored,
        compatible,
    };
    STORE_CHECK_MEMO.with_borrow_mut(|memo| memo.insert(slot, entry));
    Ok(compatible)
}

/// The runtime type of a heap object, as its header records it without resolving anything.
enum StoredType {
    Object {
        description: dotnet_types::TypeDescription,
        type_generics: dotnet_types::generics::GenericArgs,
    },
    String,
    Array {
        element: dotnet_types::generics::ConcreteType,
        kind: dotnet_types::generics::ArrayKind,
    },
    /// VM state, which a type query sees as a plain object.
    Opaque,
}

impl StoredType {
    fn of(storage: &HeapStorage<'_>) -> Self {
        match storage {
            HeapStorage::Obj(object) | HeapStorage::Boxed(object) => Self::Object {
                description: object.description,
                type_generics: object.generics.type_generics.clone(),
            },
            HeapStorage::Str(_) => Self::String,
            HeapStorage::Opaque(_) => Self::Opaque,
            HeapStorage::Vec(v) => Self::Array {
                element: v.element.clone(),
                kind: v.shape().kind(),
            },
        }
    }

    fn describes(&self, storage: &HeapStorage<'_>) -> bool {
        match (self, storage) {
            (
                Self::Object {
                    description,
                    type_generics,
                },
                HeapStorage::Obj(object) | HeapStorage::Boxed(object),
            ) => {
                *description == object.description
                    && *type_generics == object.generics.type_generics
            }
            (Self::String, HeapStorage::Str(_)) | (Self::Opaque, HeapStorage::Opaque(_)) => true,
            (Self::Array { element, kind }, HeapStorage::Vec(v)) => {
                *kind == v.shape().kind() && *element == v.element
            }
            _ => false,
        }
    }
}

/// Direct-mapped memo of store-check verdicts, keyed by the array's element type and the stored
/// object's runtime type. A loop storing into an array repeats one such pair, and answering it
/// here skips the type normalisation the shared hierarchy cache needs before it can be probed.
///
/// The memo is a thread-local that outlives any one VM, and its entries hold metadata handles
/// that do not own their arena; `epoch` empties it once any arena has been dropped.
struct StoreCheckMemo {
    slots: [Option<StoreCheckEntry>; Self::SLOTS],
    epoch: dotnet_types::resolution::MetadataEpoch,
}

struct StoreCheckEntry {
    element: dotnet_types::generics::ConcreteType,
    stored: StoredType,
    compatible: bool,
}

impl StoreCheckMemo {
    const SLOTS: usize = 64;

    fn slot(element: &dotnet_types::generics::ConcreteType, stored: &HeapStorage<'_>) -> usize {
        use std::hash::{Hash, Hasher};
        // `ConcreteType` hashes to a value computed when it was built, so this is a few words of
        // hashing whatever the types' shapes.
        let mut hasher = WordMixer(0);
        element.hash(&mut hasher);
        match stored {
            HeapStorage::Obj(object) | HeapStorage::Boxed(object) => {
                object.description.index.hash(&mut hasher);
            }
            HeapStorage::Str(_) | HeapStorage::Opaque(_) => {}
            HeapStorage::Vec(v) => {
                v.element.hash(&mut hasher);
                v.shape().kind().hash(&mut hasher);
            }
        }
        hasher.finish() as usize % Self::SLOTS
    }

    /// Empties every slot if a metadata arena has been dropped since the last access.
    fn discard_stale(&mut self) {
        if self.epoch.changed() {
            self.slots = [const { None }; Self::SLOTS];
        }
    }

    fn get(
        &mut self,
        element: &dotnet_types::generics::ConcreteType,
        stored: &HeapStorage<'_>,
    ) -> Option<bool> {
        self.discard_stale();
        self.slots[Self::slot(element, stored)]
            .as_ref()
            .filter(|entry| entry.element == *element && entry.stored.describes(stored))
            .map(|entry| entry.compatible)
    }

    fn insert(&mut self, slot: usize, entry: StoreCheckEntry) {
        self.discard_stale();
        self.slots[slot] = Some(entry);
    }
}

thread_local! {
    static STORE_CHECK_MEMO: std::cell::RefCell<StoreCheckMemo> =
        const {
            std::cell::RefCell::new(StoreCheckMemo {
                slots: [const { None }; StoreCheckMemo::SLOTS],
                epoch: dotnet_types::resolution::MetadataEpoch::new(),
            })
        };
}

/// Slot selector for [`StoreCheckMemo`]: a multiply-rotate mix, since the inputs are already
/// well-distributed hashes and small indices.
struct WordMixer(u64);

impl std::hash::Hasher for WordMixer {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn finish(&self) -> u64 {
        self.0 >> 32
    }
}

macro_rules! check_array_store {
    ($ctx:expr, $array:expr, $index:expr, $value:expr) => {{
        match store_is_compatible($ctx, $array, Some($index), $value) {
            Ok(true) => {}
            Ok(false) => {
                return $ctx.throw_by_name_with_message(
                    "System.ArrayTypeMismatchException",
                    ARRAY_TYPE_MISMATCH_MSG,
                );
            }
            Err(result) => return result,
        }
    }};
}

#[dotnet_instruction(StoreElement { param0 })]
pub fn stelem<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + ReflectionOps<'gc>
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
    param0: &MethodType,
) -> StepResult {
    let value = vm_pop!(ctx);
    let index = pop_array_index!(ctx);
    let obj = check_array_obj!(ctx, null_first, vm_pop!(ctx));
    check_array_store!(ctx, obj, index, &value);

    let res_ctx = ctx.current_context();
    let store_type = dotnet_vm_ops::vm_try!(res_ctx.make_concrete(param0));
    let layout = dotnet_vm_ops::vm_try!(type_layout(store_type, &res_ctx));
    store_element(ctx, obj, index, value, &layout)
}

/// Stores `value` into the element of `obj` at flat position `index`, whose layout is `layout`.
/// The caller has done the store check.
#[inline]
pub(super) fn store_element<'gc, T: ExceptionOps<'gc> + RawMemoryOps<'gc>>(
    ctx: &mut T,
    obj: ObjectRef<'gc>,
    index: usize,
    value: StackValue<'gc>,
    layout: &LayoutManager,
) -> StepResult {
    let offset = checked_array_element_offset!(ctx, layout, index);

    // SAFETY: F10.RawMemoryAccessValid — the origin is the array `obj` itself; heap-origin writes bounds-check `offset`, check reference slots against the array's layout and apply write barriers, so a bad index returns `Err` (thrown below) without writing.
    match unsafe { ctx.write_unaligned(PointerOrigin::Heap(obj), offset, value, layout) } {
        Ok(_) => StepResult::Continue,
        Err(_) => ctx
            .throw_by_name_with_message("System.IndexOutOfRangeException", INDEX_OUT_OF_RANGE_MSG),
    }
}

#[dotnet_instruction(StoreElementPrimitive { param0 })]
pub fn stelem_primitive<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + ReflectionOps<'gc>
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
    param0: StoreType,
) -> StepResult {
    let value = vm_pop!(ctx);
    let index = pop_array_index!(ctx);
    let obj = check_array_obj!(ctx, null_first, vm_pop!(ctx));
    if matches!(param0, StoreType::Object) {
        check_array_store!(ctx, obj, index, &value);
    }

    let layout = match param0 {
        StoreType::Int8 => Scalar::Int8,
        StoreType::Int16 => Scalar::Int16,
        StoreType::Int32 => Scalar::Int32,
        StoreType::Int64 => Scalar::Int64,
        StoreType::Float32 => Scalar::Float32,
        StoreType::Float64 => Scalar::Float64,
        StoreType::IntPtr => Scalar::NativeInt,
        StoreType::Object => Scalar::ObjectRef,
    };
    let layout = LayoutManager::Scalar(layout);
    let offset = checked_array_element_offset!(ctx, layout, index);

    // SAFETY: F10.RawMemoryAccessValid — the origin is the array `obj` itself; heap-origin writes bounds-check `offset`, check reference slots against the array's layout and apply write barriers, so a bad index returns `Err` (thrown below) without writing.
    match unsafe { ctx.write_unaligned(PointerOrigin::Heap(obj), offset, value, &layout) } {
        Ok(_) => StepResult::Continue,
        Err(_) => ctx
            .throw_by_name_with_message("System.IndexOutOfRangeException", INDEX_OUT_OF_RANGE_MSG),
    }
}

#[dotnet_instruction(NewArray(param0))]
pub fn newarr<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
    param0: &MethodType,
) -> StepResult {
    // Check for GC safe point before large allocations
    // Threshold: arrays with > 1024 elements
    const LARGE_ARRAY_THRESHOLD: usize = 1024;

    let length = match vm_pop!(ctx) {
        StackValue::Int32(i) => {
            if i < 0 {
                return ctx.throw_by_name_with_message("System.OverflowException", OVERFLOW_MSG);
            }
            i as usize
        }
        StackValue::NativeInt(i) => {
            if i < 0 {
                return ctx.throw_by_name_with_message("System.OverflowException", OVERFLOW_MSG);
            }
            i as usize
        }
        _ => {
            return ctx
                .throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG);
        }
    };

    if length > LARGE_ARRAY_THRESHOLD && ctx.check_gc_safe_point() {
        return StepResult::Yield;
    }

    let res_ctx = ctx.current_context();
    let elem_type = dotnet_vm_ops::vm_try!(
        res_ctx.normalize_type(dotnet_vm_ops::vm_try!(res_ctx.make_concrete(param0)))
    );

    let v = dotnet_vm_ops::vm_try!(ctx.new_vector(elem_type, length));
    let o = ctx.alloc_vec_ref(ctx.gc_with_token(&ctx.no_active_borrows_token()), v);
    ctx.push(StackValue::ObjectRef(o));
    StepResult::Continue
}

#[dotnet_instruction(LoadLength)]
pub fn ldlen<
    'gc,
    T: EvalStackOps<'gc>
        + ExceptionOps<'gc>
        + ResolutionOps<'gc>
        + VmResolutionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + HeapOps<'gc>
        + TypedStackOps<'gc>,
>(
    ctx: &mut T,
) -> StepResult {
    let array = vm_pop!(ctx);
    if array.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }
    let StackValue::ObjectRef(obj) = array else {
        return ctx
            .throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG);
    };

    let h = obj.0.expect("ObjectRef cannot be null after is_null check");

    let inner = h.borrow();
    let len = match &inner.storage {
        HeapStorage::Vec(v) => v.layout.length as isize,
        HeapStorage::Str(s) => s.len() as isize,
        HeapStorage::Obj(_) | HeapStorage::Opaque(_) => {
            return ctx.throw_by_name_with_message("System.InvalidCastException", INVALID_CAST_MSG);
        }
        HeapStorage::Boxed(_) => {
            return ctx.throw_by_name_with_message("System.InvalidCastException", INVALID_CAST_MSG);
        }
    };
    ctx.push(StackValue::NativeInt(len));
    StepResult::Continue
}
