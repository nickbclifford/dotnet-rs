use crate::mem_helpers::fill_one_chunk;
use crate::{
    NULL_REF_MSG, UnsafeIntrinsicHost,
    marshal::{offset_ptr, raw_address},
    ptr_info,
};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_utils::{ByteOffset, atomic::validate_atomic_access};
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, OwnerLayout, Scalar},
    object::ObjectRef,
    pointer::{ManagedPtr, PointerOrigin, RetainedPtr, unmanaged_ptr_from_addr},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::ops::{
    EvalStackOps, ExceptionOps, LoaderOps, MemoryOps, RawMemoryOps, TypedStackOps,
};
use dotnetdll::prelude::{BaseType, MethodType, ParameterType};
use std::{
    mem,
    ptr::{self, NonNull},
};

/// Observes the address without granting access or retaining a storage guard.
pub(crate) fn managed_ptr_address(m: &ManagedPtr<'_>) -> *mut u8 {
    m.observe_address().map_or(ptr::null_mut(), NonNull::as_ptr)
}

// System.Runtime.CompilerServices.Unsafe::AsPointer<T>(ref T source)
#[dotnet_intrinsic("static void* System.Runtime.CompilerServices.Unsafe::AsPointer<T>(T&)")]
#[allow(unused_variables)]
pub fn intrinsic_unsafe_as_pointer<
    'gc,
    T: EvalStackOps<'gc> + TypedStackOps<'gc> + ExceptionOps<'gc> + RawMemoryOps<'gc>,
>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let val = ctx.pop();
    let ptr = match val {
        StackValue::ManagedPtr(m) => {
            // The returned integer outlives the byref's owner guard.
            dotnet_vm_ops::vm_try!(ctx.expose_origin(m.origin()));
            let observed = match m.try_observe_address() {
                Ok(address) => address,
                Err(_) => {
                    return StepResult::not_implemented(
                        "Unsafe.AsPointer cannot convert a Transient managed pointer to an integer",
                    );
                }
            };
            match m.origin() {
                // Origins without an owner to observe: return the cached address.
                PointerOrigin::Static(_) | PointerOrigin::Unmanaged => managed_ptr_address(&m),
                // Heap and cross-arena observation was already performed above.
                _ => observed.map_or(ptr::null_mut(), NonNull::as_ptr),
            }
        }
        StackValue::NativeInt(i) => {
            // SAFETY: F10.RawMemoryAccessValid — `Unsafe.AsPointer` reconstructs an
            // unmanaged address from NativeInt only. The integer does not root storage
            // or grant access; the intrinsic caller must supply provenance, lifetime,
            // range, and synchronization validity.
            unsafe { unmanaged_ptr_from_addr(i as usize) }
        }
        StackValue::UnmanagedPtr(p) => p.0.as_ptr(),
        StackValue::ObjectRef(ObjectRef(None)) => ptr::null_mut(),
        _ => {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The argument must be a managed pointer or native integer.",
            );
        }
    };
    ctx.push_isize(ptr.expose_provenance() as isize);
    StepResult::Continue
}

#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::NullRef<T>()")]
#[dotnet_intrinsic("static M0& System.Runtime.CompilerServices.Unsafe::NullRef<M0>()")]
pub fn intrinsic_unsafe_null_ref<'gc, T: TypedStackOps<'gc> + LoaderOps>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target));
    ctx.push_ptr(ptr::null_mut(), target_type, false, None, None);
    StepResult::Continue
}

#[dotnet_intrinsic("static bool System.Runtime.CompilerServices.Unsafe::IsNullRef<T>(T&)")]
#[dotnet_intrinsic("static bool System.Runtime.CompilerServices.Unsafe::IsNullRef<M0>(M0&)")]
pub fn intrinsic_unsafe_is_null_ref<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop();
    ctx.push_i32(value.is_null() as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::Add<T>(T&, int)")]
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::Add<T>(T&, IntPtr)")]
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::Add<T>(T&, UIntPtr)")]
#[dotnet_intrinsic("static void* System.Runtime.CompilerServices.Unsafe::Add<T>(void*, int)")]
pub fn intrinsic_unsafe_add<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(target.clone()));

    let offset_val = ctx.pop();
    let offset = match offset_val {
        StackValue::Int32(i) => i as isize,
        StackValue::NativeInt(i) => i,
        _ => {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The argument must be an integer.",
            );
        }
    };

    let m_val = ctx.pop();
    let byte_offset = offset.wrapping_mul(layout.size().as_usize() as isize);
    ctx.push(dotnet_vm_ops::vm_try!(offset_ptr(m_val, byte_offset)));
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static T& System.Runtime.CompilerServices.Unsafe::AddByteOffset<T>(T&, IntPtr)"
)]
#[dotnet_intrinsic(
    "static T& System.Runtime.CompilerServices.Unsafe::AddByteOffset<T>(T&, UIntPtr)"
)]
pub fn intrinsic_unsafe_add_byte_offset<'gc, T: EvalStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let _target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));

    let offset_val = ctx.pop();
    let offset = match offset_val {
        StackValue::Int32(i) => i as isize,
        StackValue::NativeInt(i) => i,
        _ => {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The argument must be an integer.",
            );
        }
    };

    let m_val = ctx.pop();
    ctx.push(dotnet_vm_ops::vm_try!(offset_ptr(m_val, offset)));
    StepResult::Continue
}

#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::Subtract<T>(T&, int)")]
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::Subtract<T>(T&, IntPtr)")]
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::Subtract<T>(T&, UIntPtr)")]
#[dotnet_intrinsic("static void* System.Runtime.CompilerServices.Unsafe::Subtract<T>(void*, int)")]
pub fn intrinsic_unsafe_subtract<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(target.clone()));

    let offset_val = ctx.pop();
    let offset = match offset_val {
        StackValue::Int32(i) => i as isize,
        StackValue::NativeInt(i) => i,
        _ => {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The argument must be an integer.",
            );
        }
    };

    let m_val = ctx.pop();
    let byte_offset = offset
        .wrapping_mul(layout.size().as_usize() as isize)
        .wrapping_neg();
    ctx.push(dotnet_vm_ops::vm_try!(offset_ptr(m_val, byte_offset)));
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static T& System.Runtime.CompilerServices.Unsafe::SubtractByteOffset<T>(T&, IntPtr)"
)]
#[dotnet_intrinsic(
    "static T& System.Runtime.CompilerServices.Unsafe::SubtractByteOffset<T>(T&, UIntPtr)"
)]
pub fn intrinsic_unsafe_subtract_byte_offset<'gc, T: EvalStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let offset_val = ctx.pop();
    let offset = match offset_val {
        StackValue::Int32(i) => i as isize,
        StackValue::NativeInt(i) => i,
        _ => {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The argument must be an integer.",
            );
        }
    };

    let m_val = ctx.pop();
    ctx.push(dotnet_vm_ops::vm_try!(offset_ptr(
        m_val,
        offset.wrapping_neg()
    )));
    StepResult::Continue
}

// System.Runtime.CompilerServices.Unsafe::AreSame<T>(ref T left, ref T right)
#[dotnet_intrinsic("static bool System.Runtime.CompilerServices.Unsafe::AreSame<T>(T&, T&)")]
pub fn intrinsic_unsafe_are_same<'gc, T: EvalStackOps<'gc> + TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let m1 = ctx.pop_address();
    let m2 = ctx.pop_address();
    ctx.push_i32((m1 == m2) as i32);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static bool System.Runtime.CompilerServices.Unsafe::IsAddressLessThan<T>(T&, T&)"
)]
#[dotnet_intrinsic(
    "static bool System.Runtime.CompilerServices.Unsafe::IsAddressLessThan<M0>(M0&, M0&)"
)]
#[dotnet_intrinsic(
    "static bool System.Runtime.CompilerServices.Unsafe::IsAddressGreaterThan<T>(T&, T&)"
)]
#[dotnet_intrinsic(
    "static bool System.Runtime.CompilerServices.Unsafe::IsAddressGreaterThan<M0>(M0&, M0&)"
)]
pub fn intrinsic_unsafe_is_address_ordered<'gc, T: EvalStackOps<'gc> + TypedStackOps<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let right = ctx.pop();
    let left = ctx.pop();
    let ordering = match (&left, &right) {
        (StackValue::ManagedPtr(a), StackValue::ManagedPtr(b))
            if a.origin() == b.origin()
                && matches!(
                    a.pointer_offset(),
                    dotnet_value::pointer::PointerOffset::Managed(_)
                ) =>
        {
            a.partial_cmp(b)
        }
        _ => left.as_ptr().addr().partial_cmp(&right.as_ptr().addr()),
    };

    let method_name = method.method().name.as_ref();
    let is_true = match method_name {
        "IsAddressLessThan" => ordering == Some(std::cmp::Ordering::Less),
        "IsAddressGreaterThan" => ordering == Some(std::cmp::Ordering::Greater),
        _ => false,
    };

    ctx.push_i32(is_true as i32);
    StepResult::Continue
}

// System.Runtime.CompilerServices.Unsafe::As<T>(object value)
// System.Runtime.CompilerServices.Unsafe::AsRef<T>(ref T source)
#[dotnet_intrinsic("static T System.Runtime.CompilerServices.Unsafe::As<T>(object)")]
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::AsRef<T>(T&)")]
#[allow(unused_variables)]
pub fn intrinsic_unsafe_as<T: ?Sized>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    // Just leave the value on the stack, it's a no-op at runtime
    StepResult::Continue
}

// System.Runtime.CompilerServices.Unsafe::As<TFrom, TTo>(ref TFrom source)
#[dotnet_intrinsic("static TTo& System.Runtime.CompilerServices.Unsafe::As<TFrom, TTo>(TFrom&)")]
pub fn intrinsic_unsafe_as_generic<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let src_type_gen = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    let dest_type_gen = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 1));

    let src_layout = dotnet_vm_ops::vm_try!(ctx.type_layout(src_type_gen));
    let dest_layout = dotnet_vm_ops::vm_try!(ctx.type_layout(dest_type_gen.clone()));

    // Safety Check: Casting ref TFrom to ref TTo
    // TTo must be compatible with TFrom's memory layout regarding References
    dotnet_vm_ops::vm_try!(ctx.unsafe_check_read_safety(
        &dest_layout,
        Some(src_layout.as_ref().into()),
        0
    ));

    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(dest_type_gen));
    let m_val = ctx.pop();
    match m_val {
        StackValue::ManagedPtr(m) => {
            let m = m.with_inner_type(target_type);
            ctx.push(StackValue::ManagedPtr(m.into()));
        }
        StackValue::ObjectRef(o) => {
            ctx.push(StackValue::ManagedPtr(
                ManagedPtr::new(
                    o.pointer(),
                    target_type,
                    o.0.map(|_| o),
                    false,
                    Some(ByteOffset::new(0)),
                )
                .into(),
            ));
        }
        rest => {
            let m = dotnet_vm_ops::vm_try!(raw_address(&rest));
            ctx.push(StackValue::managed_ptr(
                m,
                target_type,
                false,
                Some(ByteOffset::new(m.expose_provenance())),
            ));
        }
    }
    StepResult::Continue
}

/// The CLR's body checks that the sizes match, throwing `NotSupportedException` otherwise, and
/// then returns `ReadUnaligned<TTo>(ref Unsafe.As<TFrom, byte>(ref source))`.
#[dotnet_intrinsic("static TTo System.Runtime.CompilerServices.Unsafe::BitCast<TFrom, TTo>(TFrom)")]
pub fn intrinsic_unsafe_bitcast<'gc, T: UnsafeIntrinsicHost<'gc> + MemoryOps<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let src_type = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    let dst_type = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 1));
    // INVARIANT: F5.TracesEveryGcRef — the unchanged stack value retains its traced fields, including byrefs.
    if src_type == dst_type && src_type.is_value_type(ctx.loader().as_ref()) {
        return StepResult::Continue;
    }
    let src_layout = dotnet_vm_ops::vm_try!(ctx.type_layout(src_type));
    let dst_layout = dotnet_vm_ops::vm_try!(ctx.type_layout(dst_type.clone()));
    let src_size = src_layout.size().as_usize();
    let dst_size = dst_layout.size().as_usize();
    if src_size != dst_size {
        return ctx.throw_by_name_with_message(
            "System.NotSupportedException",
            "Specified method is not supported.",
        );
    }

    let value = ctx.pop();
    if matches!(value, StackValue::ValueType(_)) {
        return bitcast_struct(ctx, &value, dst_type, &dst_layout);
    }

    // A non-struct source is a scalar of at most eight bytes.
    let mut bytes = [0u8; 8];
    let Some(src_slice) = bytes.get_mut(..src_size) else {
        return StepResult::not_implemented(format!(
            "Unsafe.BitCast unsupported source layout: {:?}",
            src_layout
        ));
    };

    let as_i32 = |v: &StackValue<'gc>| match v {
        StackValue::Int32(i) => Some(*i),
        StackValue::Int64(i) => Some(*i as i32),
        StackValue::NativeInt(i) => Some(*i as i32),
        _ => None,
    };
    let as_i64 = |v: &StackValue<'gc>| match v {
        StackValue::Int32(i) => Some(*i as i64),
        StackValue::Int64(i) => Some(*i),
        StackValue::NativeInt(i) => Some(*i as i64),
        _ => None,
    };
    let as_isize = |v: &StackValue<'gc>| match v {
        StackValue::Int32(i) => Some(*i as isize),
        StackValue::Int64(i) => Some(*i as isize),
        StackValue::NativeInt(i) => Some(*i),
        _ => None,
    };

    match src_layout.as_ref() {
        LayoutManager::Scalar(Scalar::Int8 | Scalar::UInt8) => {
            let Some(v) = as_i32(&value) else {
                return StepResult::not_implemented(format!(
                    "Unsafe.BitCast source mismatch: expected 1-byte integer, got {:?}",
                    value
                ));
            };
            src_slice[0] = v as u8;
        }
        LayoutManager::Scalar(Scalar::Int16 | Scalar::UInt16) => {
            let Some(v) = as_i32(&value) else {
                return StepResult::not_implemented(format!(
                    "Unsafe.BitCast source mismatch: expected 2-byte integer, got {:?}",
                    value
                ));
            };
            src_slice.copy_from_slice(&(v as i16).to_ne_bytes());
        }
        LayoutManager::Scalar(Scalar::Int32) => {
            let Some(v) = as_i32(&value) else {
                return StepResult::not_implemented(format!(
                    "Unsafe.BitCast source mismatch: expected Int32, got {:?}",
                    value
                ));
            };
            src_slice.copy_from_slice(&v.to_ne_bytes());
        }
        LayoutManager::Scalar(Scalar::Int64) => {
            let Some(v) = as_i64(&value) else {
                return StepResult::not_implemented(format!(
                    "Unsafe.BitCast source mismatch: expected Int64, got {:?}",
                    value
                ));
            };
            src_slice.copy_from_slice(&v.to_ne_bytes());
        }
        LayoutManager::Scalar(Scalar::NativeInt) => {
            let Some(v) = as_isize(&value) else {
                return StepResult::not_implemented(format!(
                    "Unsafe.BitCast source mismatch: expected NativeInt, got {:?}",
                    value
                ));
            };
            if mem::size_of::<isize>() == 8 {
                src_slice.copy_from_slice(&(v as i64).to_ne_bytes());
            } else {
                src_slice.copy_from_slice(&(v as i32).to_ne_bytes());
            }
        }
        LayoutManager::Scalar(Scalar::Float32) => {
            let StackValue::NativeFloat(v) = value else {
                return StepResult::not_implemented(format!(
                    "Unsafe.BitCast source mismatch: expected Float32, got {:?}",
                    value
                ));
            };
            src_slice.copy_from_slice(&(v as f32).to_bits().to_ne_bytes());
        }
        LayoutManager::Scalar(Scalar::Float64) => {
            let StackValue::NativeFloat(v) = value else {
                return StepResult::not_implemented(format!(
                    "Unsafe.BitCast source mismatch: expected Float64, got {:?}",
                    value
                ));
            };
            src_slice.copy_from_slice(&v.to_bits().to_ne_bytes());
        }
        _ => {
            return StepResult::not_implemented(format!(
                "Unsafe.BitCast unsupported source layout: {:?}",
                src_layout
            ));
        }
    }

    let dst_slice = &bytes[..dst_size];
    match dst_layout.as_ref() {
        LayoutManager::Scalar(Scalar::Int8) => {
            ctx.push_i32((dst_slice[0] as i8) as i32);
        }
        LayoutManager::Scalar(Scalar::UInt8) => {
            ctx.push_i32(dst_slice[0] as i32);
        }
        LayoutManager::Scalar(Scalar::Int16) => {
            let mut arr = [0u8; 2];
            arr.copy_from_slice(dst_slice);
            ctx.push_i32(i16::from_ne_bytes(arr) as i32);
        }
        LayoutManager::Scalar(Scalar::UInt16) => {
            let mut arr = [0u8; 2];
            arr.copy_from_slice(dst_slice);
            ctx.push_i32(u16::from_ne_bytes(arr) as i32);
        }
        LayoutManager::Scalar(Scalar::Int32) => {
            let mut arr = [0u8; 4];
            arr.copy_from_slice(dst_slice);
            ctx.push_i32(i32::from_ne_bytes(arr));
        }
        LayoutManager::Scalar(Scalar::Int64) => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(dst_slice);
            ctx.push_i64(i64::from_ne_bytes(arr));
        }
        LayoutManager::Scalar(Scalar::NativeInt) => {
            if mem::size_of::<isize>() == 8 {
                let mut arr = [0u8; 8];
                arr.copy_from_slice(dst_slice);
                ctx.push_isize(i64::from_ne_bytes(arr) as isize);
            } else {
                let mut arr = [0u8; 4];
                arr.copy_from_slice(dst_slice);
                ctx.push_isize(i32::from_ne_bytes(arr) as isize);
            }
        }
        LayoutManager::Scalar(Scalar::Float32) => {
            let mut arr = [0u8; 4];
            arr.copy_from_slice(dst_slice);
            let f = f32::from_bits(u32::from_ne_bytes(arr));
            ctx.push_f64(f as f64);
        }
        LayoutManager::Scalar(Scalar::Float64) => {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(dst_slice);
            let f = f64::from_bits(u64::from_ne_bytes(arr));
            ctx.push_f64(f);
        }
        // A scalar carries no references, so the target must not expect any.
        LayoutManager::Field(_) if !dst_layout.is_or_contains_refs() => {
            let value = dotnet_vm_ops::vm_try!(ctx.read_cts_value(&dst_type, dst_slice));
            ctx.push(value.into_stack());
        }
        _ => {
            return StepResult::not_implemented(format!(
                "Unsafe.BitCast unsupported target layout: {:?}",
                dst_layout
            ));
        }
    }

    StepResult::Continue
}

/// Reads the target from the struct source's own storage, as `ReadUnaligned` over the source's
/// bytes does, so references in the source keep their provenance.
fn bitcast_struct<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    source: &StackValue<'gc>,
    dst_type: dotnet_types::generics::ConcreteType,
    dst_layout: &LayoutManager,
) -> StepResult {
    let (origin, offset) = match ptr_info(ctx, source) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(dst_type));
    // SAFETY: F10.RawMemoryAccessValid — `ptr_info` gave a transient origin over the source
    // value's storage at offset 0, the caller checked that the source is exactly as large as
    // `dst_layout`, and `target_type` was resolved for that layout's type.
    match unsafe { ctx.read_unaligned(origin, offset, dst_layout, Some(target_type)) } {
        Ok(value) => {
            ctx.push(value);
            StepResult::Continue
        }
        Err(e) => StepResult::not_implemented(format!("Unsafe.BitCast failed: {e}")),
    }
}

// System.Runtime.CompilerServices.Unsafe::AsRef<T>(in T source)
// System.Runtime.CompilerServices.Unsafe::AsRef<T>(void* ptr)
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::AsRef<T>(T&)")] // in T
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::AsRef<T>(void*)")]
pub fn intrinsic_unsafe_as_ref_any<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let param_type = &method.signature().parameters[0].1;
    if let ParameterType::Value(MethodType::Base(b)) = param_type
        && matches!(**b, BaseType::ValuePointer(_, _))
    {
        return intrinsic_unsafe_as_ref_ptr(ctx, method, generics);
    }
    // Otherwise it's the "in T source" (ByRef) overload, which is a no-op
    intrinsic_unsafe_as(ctx, method, generics)
}

// System.Runtime.CompilerServices.Unsafe::AsRef<T>(void* ptr)
// Note: This is a helper, registration is on intrinsic_unsafe_as_ref_any or separate if needed.
// But as_ref_any handles dispatch.
pub fn intrinsic_unsafe_as_ref_ptr<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target_type_gen = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    let dest_layout = dotnet_vm_ops::vm_try!(ctx.type_layout(target_type_gen.clone()));

    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target_type_gen));

    let val = ctx.pop();
    let (ptr, pinned, origin, original) = match val {
        StackValue::NativeInt(p) => {
            // SAFETY: F10.RawMemoryAccessValid — `Unsafe.AsRef(void*)` reconstructs an
            // unmanaged address from NativeInt only. The integer does not root storage
            // or grant access; the intrinsic caller must supply provenance, lifetime,
            // range, and synchronization validity.
            (
                unsafe { unmanaged_ptr_from_addr(p as usize) },
                false,
                PointerOrigin::Unmanaged,
                None,
            )
        }
        StackValue::ManagedPtr(m) => (
            managed_ptr_address(&m),
            m.is_pinned(),
            m.origin().clone(),
            Some(m),
        ),
        StackValue::UnmanagedPtr(p) => (p.0.as_ptr(), false, PointerOrigin::Unmanaged, None),
        _ => {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The argument must be a managed pointer or native integer.",
            );
        }
    };

    // Safety Check: Casting ptr to ref T
    let (src_layout_obj, base_addr) = ctx.unsafe_lookup_owner_layout_and_base(ptr, &origin);

    if let Some(base_addr) = base_addr {
        let ptr_addr = ptr.addr();
        let offset = ptr_addr.wrapping_sub(base_addr);
        dotnet_vm_ops::vm_try!(ctx.unsafe_check_read_safety(
            &dest_layout,
            src_layout_obj.as_ref().map(OwnerLayout::as_layout_ref),
            offset
        ));
    } else if dest_layout.is_or_contains_refs() {
        // panic!("Heap Corruption: Casting unmanaged pointer to Ref type is unsafe");
    }

    let m = if let Some(original) = original {
        original.with_inner_type(target_type)
    } else {
        ManagedPtr::new(NonNull::new(ptr), target_type, None, pinned, None).with_origin(origin)
    };
    ctx.push(StackValue::ManagedPtr(m.into()));
    StepResult::Continue
}

#[dotnet_intrinsic("static void System.Runtime.CompilerServices.Unsafe::SkipInit<T>(T&)")]
pub fn intrinsic_unsafe_skip_init<'gc, T: EvalStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    ctx.pop();
    StepResult::Continue
}

#[dotnet_intrinsic("static int System.Runtime.CompilerServices.Unsafe::SizeOf<T>()")]
#[allow(unused_variables)]
pub fn intrinsic_unsafe_size_of<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(target.clone()));
    ctx.push_i32(layout.size().as_usize() as i32);
    StepResult::Continue
}

// System.Runtime.CompilerServices.Unsafe::ByteOffset<T>(ref T origin, ref T target)
#[dotnet_intrinsic("static IntPtr System.Runtime.CompilerServices.Unsafe::ByteOffset<T>(T&, T&)")]
pub fn intrinsic_unsafe_byte_offset<
    'gc,
    T: EvalStackOps<'gc> + TypedStackOps<'gc> + RawMemoryOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let target = ctx.pop();
    let origin = ctx.pop();
    dotnet_vm_ops::vm_try!(ctx.expose_difference_operands(&target, &origin));
    let offset = target.pointer_byte_offset(&origin);
    ctx.push_isize(offset);
    StepResult::Continue
}

// System.Runtime.CompilerServices.Unsafe::ReadUnaligned<T>(void* ptr)
// System.Runtime.CompilerServices.Unsafe::ReadUnaligned<T>(ref byte ptr)
#[dotnet_intrinsic("static T System.Runtime.CompilerServices.Unsafe::ReadUnaligned<T>(void*)")]
#[dotnet_intrinsic("static T System.Runtime.CompilerServices.Unsafe::ReadUnaligned<T>(byte&)")]
pub fn intrinsic_unsafe_read_unaligned<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let source = ctx.pop();
    if source.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    let (origin, offset) = match ptr_info(ctx, &source) {
        Ok(v) => v,
        Err(e) => return e,
    };

    let target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(target.clone()));

    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target.clone()));

    // SAFETY: F10.RawMemoryAccessValid, F10.RawMemoryAccessValid — `ptr_info` validates the source pointer's origin and offset, and `layout` and
    // `target_type` were resolved for the requested generic type.
    match unsafe { ctx.read_unaligned(origin, offset, &layout, Some(target_type)) } {
        Ok(v) => {
            // If we read a ManagedPtr, we need to supply the target type,
            // because read_unaligned returns ManagedPtr with void/unknown type.
            if let StackValue::ManagedPtr(m) = v {
                let target_type =
                    dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target.clone()));
                let m = m.with_inner_type(target_type);
                ctx.push(StackValue::ManagedPtr(m.into()));
            } else {
                ctx.push(v);
            }
        }
        Err(e) => {
            return StepResult::not_implemented(format!("Unsafe.ReadUnaligned failed: {}", e));
        }
    }

    StepResult::Continue
}

// System.Runtime.CompilerServices.Unsafe::WriteUnaligned<T>(void* ptr, T value)
// System.Runtime.CompilerServices.Unsafe::WriteUnaligned<T>(ref byte ptr, T value)
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::WriteUnaligned<T>(void*, T)"
)]
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::WriteUnaligned<T>(byte&, T)"
)]
pub fn intrinsic_unsafe_write_unaligned<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(target.clone()));
    let value = ctx.pop();

    let dest = ctx.pop();
    if dest.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    let (origin, offset) = match ptr_info(ctx, &dest) {
        Ok(v) => v,
        Err(e) => return e,
    };

    // SAFETY: F10.RawMemoryAccessValid, F10.RawMemoryAccessValid — `ptr_info` validates the destination pointer's origin and offset, while `layout`
    // was resolved for the requested generic type before this write.
    match unsafe { ctx.write_unaligned(origin, offset, value, &layout) } {
        Ok(_) => {}
        Err(e) => {
            return StepResult::not_implemented(format!("Unsafe.WriteUnaligned failed: {}", e));
        }
    }

    StepResult::Continue
}

// Returns a managed reference to the payload of a box, after the same null/type validation as
// `unbox T`. Keep the box as the pointer owner so the byref remains rooted and typed.
#[dotnet_intrinsic("static T& System.Runtime.CompilerServices.Unsafe::Unbox<T>(object)")]
pub fn intrinsic_unsafe_unbox<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target_type = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    let boxed = ctx.pop_obj();
    if boxed.0.is_none() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    let expected_description =
        dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target_type.clone()));
    let expected_generics = match target_type.get() {
        BaseType::Type { source, .. } => dotnet_types::comparer::decompose_type_source(source).1,
        _ => Vec::new(),
    };
    let exact_box_type = boxed.as_heap_storage(|storage| match storage {
        dotnet_value::object::HeapStorage::Boxed(value) => {
            value.description == expected_description
                && value.generics.type_generics.as_ref() == expected_generics.as_slice()
        }
        _ => false,
    });
    if !exact_box_type || !target_type.is_value_type(ctx.loader().as_ref()) {
        return ctx.throw_by_name_with_message(
            "System.InvalidCastException",
            "Unable to cast object to the requested value type.",
        );
    }

    let Some(pointer) = boxed.pointer() else {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    };
    let target_description = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target_type));
    let managed = ManagedPtr::new(
        Some(pointer),
        target_description,
        Some(boxed),
        false,
        Some(ByteOffset::new(0)),
    )
    .with_origin(PointerOrigin::Heap(boxed));
    ctx.push(StackValue::ManagedPtr(managed.into()));
    StepResult::Continue
}

fn intrinsic_unsafe_copy_typed<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target_type = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(target_type.clone()));
    let resolved_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target_type));

    let source = ctx.pop();
    let destination = ctx.pop();
    if destination.is_null() || source.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    let (source_origin, source_offset) = match ptr_info(ctx, &source) {
        Ok(info) => info,
        Err(error) => return error,
    };
    let (destination_origin, destination_offset) = match ptr_info(ctx, &destination) {
        Ok(info) => info,
        Err(error) => return error,
    };

    // Use the typed memory paths, not a raw block copy: these preserve embedded managed references,
    // write barriers, owner retention, and bounds validation for both operands.
    // SAFETY: F10.RawMemoryAccessValid — `ptr_info` retains each managed origin, and the typed
    // memory operations check the full resolved layout range. Unmanaged ranges follow Unsafe.Copy's
    // guest contract; the source is read before the destination is written.
    let value = match unsafe {
        ctx.read_unaligned(source_origin, source_offset, &layout, Some(resolved_type))
    } {
        Ok(value) => value,
        Err(error) => {
            return StepResult::not_implemented(format!("Unsafe.Copy read failed: {error}"));
        }
    };
    // SAFETY: F10.RawMemoryAccessValid — same retained and bounds-checked typed-access contract as
    // the read above; `value` retains every traced managed reference until the write completes.
    match unsafe { ctx.write_unaligned(destination_origin, destination_offset, value, &layout) } {
        Ok(()) => StepResult::Continue,
        Err(error) => StepResult::not_implemented(format!("Unsafe.Copy write failed: {error}")),
    }
}

#[dotnet_intrinsic("static void System.Runtime.CompilerServices.Unsafe::Copy<T>(void*, T&)")]
#[dotnet_intrinsic("static void System.Runtime.CompilerServices.Unsafe::Copy<T>(T&, void*)")]
pub fn intrinsic_unsafe_copy<'gc, T: UnsafeIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    intrinsic_unsafe_copy_typed(ctx, method, generics)
}

#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::CopyBlock(void*, void*, uint)"
)]
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::CopyBlock(byte&, byte&, uint)"
)]
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::CopyBlockUnaligned(void*, void*, uint)"
)]
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::CopyBlockUnaligned(byte&, byte&, uint)"
)]
pub fn intrinsic_unsafe_copy_block<
    'gc,
    T: EvalStackOps<'gc> + TypedStackOps<'gc> + ExceptionOps<'gc> + RawMemoryOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let size = ctx.pop_i32() as u32 as usize;
    let src = dotnet_vm_ops::vm_try!(RetainedPtr::try_from_stack_value(ctx.pop()));
    let dest = dotnet_vm_ops::vm_try!(RetainedPtr::try_from_stack_value(ctx.pop()));

    let source = dotnet_vm_ops::vm_try!(ctx.retained_range(&src, size));
    let destination = dotnet_vm_ops::vm_try!(ctx.retained_range(&dest, size));
    if source.is_null() || destination.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    validate_atomic_access(source, false);
    validate_atomic_access(destination, false);

    // SAFETY: F10.RawMemoryAccessValid — both checked ranges stay retained through the copy.
    // Unmanaged validity and synchronization follow the guest intrinsic contract.
    dotnet_vm_ops::vm_try!(unsafe {
        ctx.copy_retained_block((&src, source), (&dest, destination), size, 0, usize::MAX)
    });
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::InitBlock(void*, byte, uint)"
)]
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::InitBlock(byte&, byte, uint)"
)]
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::InitBlockUnaligned(void*, byte, uint)"
)]
#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.Unsafe::InitBlockUnaligned(byte&, byte, uint)"
)]
pub fn intrinsic_unsafe_init_block<
    'gc,
    T: EvalStackOps<'gc> + TypedStackOps<'gc> + ExceptionOps<'gc> + RawMemoryOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let size = ctx.pop_i32() as u32 as usize;
    let val = ctx.pop_i32() as u8;
    let addr = dotnet_vm_ops::vm_try!(RetainedPtr::try_from_stack_value(ctx.pop()));

    let destination = dotnet_vm_ops::vm_try!(ctx.retained_range(&addr, size));
    if destination.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    validate_atomic_access(destination, false);

    // SAFETY: F10.RawMemoryAccessValid — retained_range checked the full managed range; retained operands stay alive through the call. Unmanaged validity and synchronization follow the guest intrinsic contract.

    unsafe { fill_one_chunk(destination, size, val) }
}
