use crate::{
    call_types::{
        AlignedReturnBuffer, PInvokeTypedReferenceAbi, TempBuffer, WriteBackSource,
        apply_write_backs, copy_value_type_return_data, ffi_cif_return_layout,
        validate_typed_return_abi,
    },
    loader::NativeLibraries,
    marshal::param_to_type,
};
use dotnet_types::{
    comparer::decompose_type_source,
    error::{ExecutionError, PInvokeError, TypeResolutionError},
    generics::ConcreteType,
    members::MethodDescription,
};
#[cfg(test)]
use dotnet_utils::ByteOffset;
use dotnet_utils::gc::ThreadSafeReadGuard;
use dotnet_value::{
    StackValue,
    object::ObjectRef,
    pointer::{ManagedPtr, PointerOrigin, unmanaged_ptr_from_addr},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::ops::{PInvokeContext, ResolutionOps};
use dotnetdll::prelude::*;
use gc_arena::Gc;
use libffi::middle::*;
use std::{ffi::c_void, marker::PhantomPinned, ptr::NonNull, sync::Arc};

type ObjectReadGuard<'a, 'gc> = ThreadSafeReadGuard<'a, dotnet_value::object::ObjectInner<'gc>>;
struct PinnedGuard<'gc> {
    guard: ObjectReadGuard<'gc, 'gc>,
    _pin: PhantomPinned,
}

impl<'gc> PinnedGuard<'gc> {
    pub unsafe fn new(handle: dotnet_value::object::ObjectHandle<'gc>) -> Self {
        // SAFETY: F1.GcHandleRooted — `handle` is a live GC handle supplied by the marshaling path; its object lock
        // remains valid for `'gc`, and the resulting guard is retained by this PinnedGuard.
        let guard = unsafe {
            let lock_ref: &'gc dotnet_utils::gc::ThreadSafeLock<
                dotnet_value::object::ObjectInner<'gc>,
            > = &*Gc::as_ptr(handle);
            lock_ref.borrow()
        };
        Self {
            guard,
            _pin: PhantomPinned,
        }
    }
}

pub fn external_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    method: MethodDescription,
    libraries: &NativeLibraries,
) -> StepResult {
    ctx.set_current_intrinsic(Some(method.clone()));
    let res = external_call_impl(ctx, method, libraries);
    ctx.set_current_intrinsic(None);
    res
}

/// Invoke an unmanaged function pointer using its standalone call-site signature.
///
/// # Safety
/// `target` must identify a live native function with the specified ABI and signature.
pub unsafe fn indirect_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    signature: &dotnetdll::resolved::signature::MaybeUnmanagedMethod<MethodType>,
    target: NonNull<u8>,
    libraries: &NativeLibraries,
) -> StepResult {
    use dotnetdll::resolved::signature::StandAloneCallingConvention as C;

    if !libraries.allows_indirect_calls() {
        return StepResult::Error(
            ExecutionError::InvalidCil("native indirect calls are disabled".into()).into(),
        );
    }
    if signature.instance || signature.explicit_this {
        return StepResult::Error(
            ExecutionError::NotImplemented("instance unmanaged calli".into()).into(),
        );
    }
    let abi = match signature.calling_convention {
        C::Cdecl => libffi::raw::ffi_abi_FFI_DEFAULT_ABI,
        C::DefaultUnmanaged => {
            #[cfg(all(target_arch = "x86", target_os = "windows"))]
            {
                libffi::raw::ffi_abi_FFI_STDCALL
            }
            #[cfg(not(all(target_arch = "x86", target_os = "windows")))]
            {
                libffi::raw::ffi_abi_FFI_DEFAULT_ABI
            }
        }
        C::Stdcall => {
            #[cfg(target_arch = "x86")]
            {
                libffi::raw::ffi_abi_FFI_STDCALL
            }
            #[cfg(not(target_arch = "x86"))]
            {
                libffi::raw::ffi_abi_FFI_DEFAULT_ABI
            }
        }
        C::Thiscall => {
            #[cfg(target_arch = "x86")]
            {
                libffi::raw::ffi_abi_FFI_THISCALL
            }
            #[cfg(not(target_arch = "x86"))]
            {
                libffi::raw::ffi_abi_FFI_DEFAULT_ABI
            }
        }
        C::Fastcall => {
            #[cfg(target_arch = "x86")]
            {
                libffi::raw::ffi_abi_FFI_FASTCALL
            }
            #[cfg(not(target_arch = "x86"))]
            {
                libffi::raw::ffi_abi_FFI_DEFAULT_ABI
            }
        }
        _ => {
            return StepResult::Error(
                ExecutionError::InvalidCil("managed calli passed to native dispatcher".into())
                    .into(),
            );
        }
    };
    let mut parameters = signature.parameters.clone();
    let fixed = parameters.len();
    if let Some(varargs) = &signature.varargs {
        if !varargs.is_empty() && signature.calling_convention != C::Cdecl {
            return StepResult::Error(
                ExecutionError::InvalidCil("unmanaged varargs require cdecl".into()).into(),
            );
        }
        if !varargs.is_empty() && fixed == 0 {
            return StepResult::Error(
                ExecutionError::NotImplemented("native varargs without a fixed parameter".into())
                    .into(),
            );
        }
        for Parameter(_, parameter) in varargs {
            if let ParameterType::Value(t) = parameter {
                let concrete = dotnet_vm_ops::vm_try!(ctx.make_concrete(t));
                if matches!(
                    concrete.get(),
                    BaseType::Boolean
                        | BaseType::Char
                        | BaseType::Int8
                        | BaseType::UInt8
                        | BaseType::Int16
                        | BaseType::UInt16
                        | BaseType::Float32
                ) {
                    return StepResult::Error(
                        ExecutionError::InvalidCil(
                            "native varargs require default C argument promotions".into(),
                        )
                        .into(),
                    );
                }
            }
        }
        parameters.extend(varargs.iter().cloned());
    }
    if matches!(signature.return_type.1, Some(ParameterType::TypedReference)) {
        return reject_typed_reference_pinvoke_return();
    }
    if let Err(e) = preflight_byref_like_native_aggregates(&parameters, &signature.return_type, ctx)
    {
        return e;
    }
    if ctx.top_of_stack().as_usize() < parameters.len() {
        return StepResult::Error(
            ExecutionError::InvalidCil("calli stack underflow".into()).into(),
        );
    }
    #[cfg(feature = "multithreading")]
    for (i, Parameter(_, p_type)) in parameters.iter().enumerate() {
        let value = ctx.peek_stack_at(parameters.len() - 1 - i);
        if rejects_cross_arena_native_escape(&value, matches!(p_type, ParameterType::Ref(_))) {
            return StepResult::Error(
                ExecutionError::InvalidCil(
                    "cross-arena native pointer escape is unsupported".into(),
                )
                .into(),
            );
        }
    }
    // SAFETY: F11.PInvokeAbiAgreement — the caller guarantees that this address is a live
    // function with the ABI described by `signature`; it remains live for the call.
    let target_fn: unsafe extern "C" fn() = unsafe { std::mem::transmute(target.as_ptr()) };
    let variadic = (fixed < parameters.len()).then_some(fixed);
    marshal_and_call(
        ctx,
        &parameters,
        &signature.return_type,
        target_fn,
        abi,
        variadic,
    )
}

/// The address of a frame-home byref passed to native code, once its frame is confirmed live.
/// Native code receives a raw address, unchecked like any native address from then on.
fn live_frame_home_address<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    pointer: &ManagedPtr<'gc>,
) -> Result<*mut u8, StepResult> {
    // SAFETY: F10.FrameHomeChecked — a zero-byte `read_bytes` resolves the frame-home origin
    // through its live frame and checks the offset; it copies nothing.
    unsafe {
        ctx.read_bytes(
            pointer.origin().clone(),
            pointer
                .byte_offset()
                .map_err(|e| StepResult::Error(e.into()))?,
            &mut [],
        )
    }
    .map_err(|error| StepResult::Error(error.into()))?;
    Ok(pointer
        .observe_address()
        .map_or(std::ptr::null_mut(), NonNull::as_ptr))
}

fn resolve_parameter_base_type<'gc, T>(
    p_type: &ParameterType<MethodType>,
    res_ctx: &T,
    default: BaseType<ConcreteType>,
) -> Result<BaseType<ConcreteType>, TypeResolutionError>
where
    T: ResolutionOps<'gc> + ?Sized,
{
    if let ParameterType::Value(t) = p_type {
        Ok(res_ctx.make_concrete(t)?.get().clone())
    } else {
        Ok(default)
    }
}

#[derive(Clone, Copy)]
enum IntegerArgValue {
    Int32(i32),
    Int64(i64),
    NativeInt(isize),
}

impl IntegerArgValue {
    fn default_parameter_base_type(self) -> BaseType<ConcreteType> {
        match self {
            IntegerArgValue::Int32(_) => BaseType::IntPtr,
            IntegerArgValue::Int64(_) => BaseType::Int64,
            IntegerArgValue::NativeInt(_) => BaseType::IntPtr,
        }
    }

    fn raw_value(self) -> i128 {
        match self {
            IntegerArgValue::Int32(val) => i128::from(val),
            IntegerArgValue::Int64(val) => i128::from(val),
            IntegerArgValue::NativeInt(val) => val as i128,
        }
    }

    fn supports_i32_u32_narrowing(self) -> bool {
        !matches!(self, IntegerArgValue::Int32(_))
    }
}

#[derive(Clone, Copy)]
enum IntegerNarrowTarget {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
}

impl IntegerNarrowTarget {
    fn name(self) -> &'static str {
        match self {
            IntegerNarrowTarget::I8 => "i8",
            IntegerNarrowTarget::U8 => "u8",
            IntegerNarrowTarget::I16 => "i16",
            IntegerNarrowTarget::U16 => "u16",
            IntegerNarrowTarget::I32 => "i32",
            IntegerNarrowTarget::U32 => "u32",
        }
    }
}

fn checked_narrow_integer(
    value: IntegerArgValue,
    target: IntegerNarrowTarget,
) -> Result<Vec<u8>, ExecutionError> {
    let raw_value = value.raw_value();

    let bytes = match target {
        IntegerNarrowTarget::I8 => i8::try_from(raw_value)
            .map(|v| v.to_ne_bytes().to_vec())
            .map_err(|_| {
                ExecutionError::InternalError(
                    format!(
                        "P/Invoke marshalling: value {} out of range for {}",
                        raw_value,
                        target.name()
                    )
                    .into(),
                )
            })?,
        IntegerNarrowTarget::U8 => u8::try_from(raw_value)
            .map(|v| v.to_ne_bytes().to_vec())
            .map_err(|_| {
                ExecutionError::InternalError(
                    format!(
                        "P/Invoke marshalling: value {} out of range for {}",
                        raw_value,
                        target.name()
                    )
                    .into(),
                )
            })?,
        IntegerNarrowTarget::I16 => i16::try_from(raw_value)
            .map(|v| v.to_ne_bytes().to_vec())
            .map_err(|_| {
                ExecutionError::InternalError(
                    format!(
                        "P/Invoke marshalling: value {} out of range for {}",
                        raw_value,
                        target.name()
                    )
                    .into(),
                )
            })?,
        IntegerNarrowTarget::U16 => u16::try_from(raw_value)
            .map(|v| v.to_ne_bytes().to_vec())
            .map_err(|_| {
                ExecutionError::InternalError(
                    format!(
                        "P/Invoke marshalling: value {} out of range for {}",
                        raw_value,
                        target.name()
                    )
                    .into(),
                )
            })?,
        IntegerNarrowTarget::I32 => i32::try_from(raw_value)
            .map(|v| v.to_ne_bytes().to_vec())
            .map_err(|_| {
                ExecutionError::InternalError(
                    format!(
                        "P/Invoke marshalling: value {} out of range for {}",
                        raw_value,
                        target.name()
                    )
                    .into(),
                )
            })?,
        IntegerNarrowTarget::U32 => u32::try_from(raw_value)
            .map(|v| v.to_ne_bytes().to_vec())
            .map_err(|_| {
                ExecutionError::InternalError(
                    format!(
                        "P/Invoke marshalling: value {} out of range for {}",
                        raw_value,
                        target.name()
                    )
                    .into(),
                )
            })?,
    };

    Ok(bytes)
}

/// Pushes pointer-valued argument storage and records its libffi argument pointer.
///
/// # Safety
///
/// `ptr` must remain valid for any access the native callee may perform for the duration of the
/// FFI call. Any guard or pin that provides this validity must outlive the call.
unsafe fn push_ptr_arg(
    temp_buffers: &mut Vec<TempBuffer>,
    arg_buffer_map: &mut [Option<usize>],
    arg_ptrs: &mut [*mut c_void],
    i: usize,
    ptr: *mut u8,
) -> Result<(), StepResult> {
    temp_buffers.push(TempBuffer::Ptr(Box::new(ptr)));
    let idx = temp_buffers.len() - 1;
    arg_buffer_map[i] = Some(idx);
    arg_ptrs[i] = temp_buffers[idx]
        .as_ptr()
        .map_err(|e| StepResult::Error(e.into()))? as *const *mut u8
        as *mut *mut u8 as *mut c_void;
    Ok(())
}

fn set_bytes_arg_ptr(temp_buffer: &TempBuffer) -> Result<*mut c_void, StepResult> {
    temp_buffer
        .as_bytes()
        .map(|buf| buf.as_ptr() as *mut c_void)
        .map_err(|e| StepResult::Error(e.into()))
}

fn marshal_integer_arg<'gc>(
    value: IntegerArgValue,
    p_type: &ParameterType<MethodType>,
    ctx: &mut dyn PInvokeContext<'gc>,
    i: usize,
    temp_buffers: &mut Vec<TempBuffer>,
    arg_buffer_map: &mut [Option<usize>],
    arg_ptrs: &mut [*mut c_void],
) -> Result<(), StepResult> {
    let p_base_type = resolve_parameter_base_type(p_type, ctx, value.default_parameter_base_type())
        .map_err(|e| StepResult::Error(e.into()))?;

    let narrow_target = match p_base_type {
        BaseType::Int8 => Some(IntegerNarrowTarget::I8),
        BaseType::UInt8 | BaseType::Boolean => Some(IntegerNarrowTarget::U8),
        BaseType::Int16 => Some(IntegerNarrowTarget::I16),
        BaseType::UInt16 | BaseType::Char => Some(IntegerNarrowTarget::U16),
        BaseType::Int32 if value.supports_i32_u32_narrowing() => Some(IntegerNarrowTarget::I32),
        BaseType::UInt32 if value.supports_i32_u32_narrowing() => Some(IntegerNarrowTarget::U32),
        _ => None,
    };

    if let Some(target) = narrow_target {
        let bytes =
            checked_narrow_integer(value, target).map_err(|e| StepResult::Error(e.into()))?;
        temp_buffers.push(TempBuffer::Bytes(bytes));
        let buf_idx = temp_buffers.len() - 1;
        arg_buffer_map[i] = Some(buf_idx);
        arg_ptrs[i] = set_bytes_arg_ptr(&temp_buffers[buf_idx])?;
        return Ok(());
    }

    match value {
        IntegerArgValue::Int32(val) => {
            temp_buffers.push(TempBuffer::I32(Box::new(val)));
            let idx = temp_buffers.len() - 1;
            arg_buffer_map[i] = Some(idx);
            arg_ptrs[i] = temp_buffers[idx]
                .as_i32()
                .map_err(|e| StepResult::Error(e.into()))? as *const i32
                as *mut i32 as *mut c_void;
        }
        IntegerArgValue::Int64(val) => {
            temp_buffers.push(TempBuffer::I64(Box::new(val)));
            let idx = temp_buffers.len() - 1;
            arg_buffer_map[i] = Some(idx);
            arg_ptrs[i] = temp_buffers[idx]
                .as_i64()
                .map_err(|e| StepResult::Error(e.into()))? as *const i64
                as *mut i64 as *mut c_void;
        }
        IntegerArgValue::NativeInt(val) => {
            temp_buffers.push(TempBuffer::Isize(Box::new(val)));
            let idx = temp_buffers.len() - 1;
            arg_buffer_map[i] = Some(idx);
            arg_ptrs[i] = temp_buffers[idx]
                .as_isize()
                .map_err(|e| StepResult::Error(e.into()))? as *const isize
                as *mut isize as *mut c_void;
        }
    }

    Ok(())
}

struct PInvokeCallData<'a, 'gc> {
    cif: &'a Cif,
    target_fn: unsafe extern "C" fn(),
    arg_ptrs: &'a mut [*mut c_void],
    write_backs: &'a [(WriteBackSource<'gc>, usize, usize)],
    temp_buffers: &'a [TempBuffer],
}

fn invoke_ffi_call_with_write_backs<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    call_data: &mut PInvokeCallData<'_, 'gc>,
    ret_ptr: *mut c_void,
) -> Result<(), StepResult> {
    // SAFETY: F11.PInvokeAbiAgreement; F10.RawMemoryAccessValid —
    // the selected native function is assumed to use the prepared CIF's calling convention and
    // complete parameter/return ABI. `call_data.cif` is a prepared libffi CIF,
    // `call_data.arg_ptrs` points to
    // marshalling-owned argument storage valid for the duration of the call, and `ret_ptr`
    // points to writable storage matching the return ABI (or is null for void returns).
    unsafe {
        libffi::raw::ffi_call(
            call_data.cif.as_raw_ptr(),
            Some(call_data.target_fn),
            ret_ptr,
            call_data.arg_ptrs.as_mut_ptr(),
        );
    }

    apply_write_backs(ctx, call_data.write_backs, call_data.temp_buffers)
        .map_err(|e| StepResult::Error(e.into()))
}

fn read_pinvoke_return<'gc, T>(
    ctx: &mut dyn PInvokeContext<'gc>,
    call_data: &mut PInvokeCallData<'_, 'gc>,
) -> Result<T, StepResult> {
    validate_typed_return_abi::<T>(call_data.cif).map_err(|e| StepResult::Error(e.into()))?;

    let mut ret = std::mem::MaybeUninit::<T>::uninit();
    invoke_ffi_call_with_write_backs(ctx, call_data, ret.as_mut_ptr() as *mut c_void)?;
    // SAFETY: F11.PInvokeAbiAgreement; F10.RawMemoryAccessValid — `ffi_call` initialized the entire return slot after ABI validation.
    Ok(unsafe { ret.assume_init() })
}

fn narrow_and_push<'gc, T>(
    ctx: &mut dyn PInvokeContext<'gc>,
    call_data: &mut PInvokeCallData<'_, 'gc>,
    arg_count: usize,
    convert: impl FnOnce(T) -> StackValue<'gc>,
) -> StepResult {
    let value = match read_pinvoke_return::<T>(ctx, call_data) {
        Ok(v) => convert(v),
        Err(e) => return e,
    };

    ctx.drop_top(arg_count);
    ctx.push(value);
    StepResult::Continue
}

fn handle_pinvoke_return<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    return_type: &ReturnType<MethodType>,
    arg_count: usize,
    call_data: &mut PInvokeCallData<'_, 'gc>,
) -> StepResult {
    match &return_type.1 {
        None => {
            if let Err(e) = invoke_ffi_call_with_write_backs(ctx, call_data, std::ptr::null_mut()) {
                return e;
            }
            ctx.drop_top(arg_count);
        }
        Some(ParameterType::Value(t)) => {
            let t = match ctx.make_concrete(t) {
                Ok(v) => v,
                Err(e) => return StepResult::Error(e.into()),
            };

            let v = match t.get() {
                BaseType::Boolean => {
                    return narrow_and_push::<u8>(ctx, call_data, arg_count, |v| {
                        StackValue::Int32(v as i32)
                    });
                }
                BaseType::Char => {
                    return narrow_and_push::<u16>(ctx, call_data, arg_count, |v| {
                        StackValue::Int32(v as i32)
                    });
                }
                BaseType::Int8 => {
                    return narrow_and_push::<i8>(ctx, call_data, arg_count, |v| {
                        StackValue::Int32(v as i32)
                    });
                }
                BaseType::UInt8 => {
                    return narrow_and_push::<u8>(ctx, call_data, arg_count, |v| {
                        StackValue::Int32(v as i32)
                    });
                }
                BaseType::Int16 => {
                    return narrow_and_push::<i16>(ctx, call_data, arg_count, |v| {
                        StackValue::Int32(v as i32)
                    });
                }
                BaseType::UInt16 => {
                    return narrow_and_push::<u16>(ctx, call_data, arg_count, |v| {
                        StackValue::Int32(v as i32)
                    });
                }
                BaseType::Int32 => match read_pinvoke_return::<i32>(ctx, call_data) {
                    Ok(v) => StackValue::Int32(v),
                    Err(e) => return e,
                },
                BaseType::UInt32 => {
                    return narrow_and_push::<u32>(ctx, call_data, arg_count, |v| {
                        StackValue::Int32(v as i32)
                    });
                }
                BaseType::Int64 => match read_pinvoke_return::<i64>(ctx, call_data) {
                    Ok(v) => StackValue::Int64(v),
                    Err(e) => return e,
                },
                BaseType::UInt64 => {
                    return narrow_and_push::<u64>(ctx, call_data, arg_count, |v| {
                        StackValue::Int64(v as i64)
                    });
                }
                BaseType::Float32 => match read_pinvoke_return::<f32>(ctx, call_data) {
                    Ok(v) => StackValue::NativeFloat(v as f64),
                    Err(e) => return e,
                },
                BaseType::Float64 => match read_pinvoke_return::<f64>(ctx, call_data) {
                    Ok(v) => StackValue::NativeFloat(v),
                    Err(e) => return e,
                },
                BaseType::IntPtr => match read_pinvoke_return::<isize>(ctx, call_data) {
                    Ok(v) => StackValue::NativeInt(v),
                    Err(e) => return e,
                },
                BaseType::UIntPtr => match read_pinvoke_return::<usize>(ctx, call_data) {
                    Ok(v) => StackValue::NativeInt(v as isize),
                    Err(e) => return e,
                },
                BaseType::ValuePointer(_, _) | BaseType::FunctionPointer(_) => {
                    match read_pinvoke_return::<*mut u8>(ctx, call_data) {
                        Ok(v) => StackValue::unmanaged_ptr(v),
                        Err(e) => return e,
                    }
                }
                BaseType::Type {
                    value_kind: Some(ValueKind::ValueType),
                    source,
                } => {
                    let (_, _type_generics) = decompose_type_source::<ConcreteType>(source);

                    let concrete = ConcreteType::new(
                        t.resolution(),
                        BaseType::Type {
                            source: source.clone(),
                            value_kind: Some(ValueKind::ValueType),
                        },
                    );
                    let td = ctx
                        .loader()
                        .find_concrete_type(concrete)
                        .expect("Failed to resolve type in pinvoke interop");

                    // An enum returned from native code is a value type at the
                    // metadata level, but on the evaluation stack it must be
                    // represented as its underlying primitive (ECMA-335 §III.1.1.1:
                    // the CLI treats enums exactly as their underlying type).
                    // Resolve the underlying type before `td` is consumed below.
                    let enum_underlying = match td.is_enum() {
                        Some(member) => {
                            let mt: MethodType = member.clone().into();
                            match ctx.make_concrete(&mt) {
                                Ok(ct) => Some(ct),
                                Err(e) => return StepResult::Error(e.into()),
                            }
                        }
                        None => None,
                    };

                    let instance = match ctx.new_object(td) {
                        Ok(inst) => inst,
                        Err(e) => return StepResult::Error(e.into()),
                    };

                    let (ffi_size, ffi_align) = match ffi_cif_return_layout(call_data.cif) {
                        Ok(v) => v,
                        Err(e) => return StepResult::Error(e.into()),
                    };
                    let mut temp_buffer = match AlignedReturnBuffer::new_zeroed(ffi_size, ffi_align)
                    {
                        Ok(v) => v,
                        Err(e) => return StepResult::Error(e.into()),
                    };

                    if let Err(e) = invoke_ffi_call_with_write_backs(
                        ctx,
                        call_data,
                        temp_buffer.as_mut_ptr() as *mut c_void,
                    ) {
                        return e;
                    }

                    instance.instance_storage.with_data_mut(|guard| {
                        copy_value_type_return_data(guard, temp_buffer.as_bytes());
                    });

                    match enum_underlying {
                        Some(enum_ct) => {
                            let cts = match instance
                                .instance_storage
                                .with_data(|d| ctx.read_cts_value(&enum_ct, d))
                            {
                                Ok(v) => v,
                                Err(e) => return StepResult::Error(e.into()),
                            };
                            cts.into_stack()
                        }
                        None => StackValue::ValueType(Box::new(instance)),
                    }
                }
                BaseType::Type { .. }
                | BaseType::Array { .. }
                | BaseType::Vector { .. }
                | BaseType::Object
                | BaseType::String => match read_pinvoke_return::<*mut u8>(ctx, call_data) {
                    Ok(v) => StackValue::unmanaged_ptr(v),
                    Err(e) => return e,
                },
            };
            ctx.drop_top(arg_count);
            ctx.push(v);
        }
        Some(ParameterType::Ref(t)) => {
            let ptr = match read_pinvoke_return::<*mut u8>(ctx, call_data) {
                Ok(v) => v,
                Err(e) => return e,
            };
            let concrete = match ctx.make_concrete(t) {
                Ok(v) => v,
                Err(e) => return StepResult::Error(e.into()),
            };
            let td = ctx
                .loader()
                .find_concrete_type(concrete)
                .expect("failed to resolve return type");
            ctx.drop_top(arg_count);
            ctx.push_managed_ptr(ManagedPtr::new(NonNull::new(ptr), td, None, false, None));
        }
        Some(ParameterType::TypedReference) => return reject_typed_reference_pinvoke_return(),
    }

    StepResult::Continue
}

fn reject_typed_reference_pinvoke_return() -> StepResult {
    StepResult::Error(
        ExecutionError::InvalidCil(
            "ECMA-335 typedref values cannot be P/Invoke return values".into(),
        )
        .into(),
    )
}

/// Whether a by-value P/Invoke parameter or return type is a value type whose
/// layout contains a ref field (a byref-like aggregate such as `Span<T>`).
///
/// VM storage gives every ref field the three-word managed-pointer encoding,
/// while `layout_to_ffi` declares it as one native pointer. Passing such
/// storage to libffi hands native code encoded words 0/1 (word 1 is a byte
/// offset or, for cross-arena origins, the arena identity word), and native
/// return bytes would be decoded as a managed pointer. ECMA-335 §II.15.5.4
/// does not require managed pointers to be marshaled, so these signatures are
/// rejected in every configuration instead. Top-level `ref` parameters
/// (`ParameterType::Ref`) are unaffected: they marshal as one pinned or
/// copied native pointer.
fn is_byref_like_native_aggregate(
    p_type: &ParameterType<MethodType>,
    ctx: &dyn PInvokeContext<'_>,
) -> Result<bool, TypeResolutionError> {
    let ParameterType::Value(t) = p_type else {
        return Ok(false);
    };
    let concrete = ctx.make_concrete(t)?;
    Ok(match concrete.get() {
        BaseType::Type {
            value_kind: Some(ValueKind::ValueType),
            source,
        } => crate::marshal::type_to_layout(concrete.resolution(), source, ctx).has_ref_fields,
        _ => false,
    })
}

fn reject_byref_like_native_aggregate(what: &str) -> StepResult {
    StepResult::Error(
        ExecutionError::NotImplemented(
            format!(
                "P/Invoke {what} is a byref-like value type containing managed pointer fields; \
                 marshaling ref fields across the native ABI is unsupported"
            )
            .into(),
        )
        .into(),
    )
}

/// Reject byref-like aggregates in the signature before any argument is
/// marshaled, pinned or copied, and before native code runs.
fn preflight_byref_like_native_aggregates(
    parameters: &[Parameter<MethodType>],
    return_type: &ReturnType<MethodType>,
    ctx: &dyn PInvokeContext<'_>,
) -> Result<(), StepResult> {
    for (i, Parameter(_, p_type)) in parameters.iter().enumerate() {
        if is_byref_like_native_aggregate(p_type, ctx).map_err(|e| StepResult::Error(e.into()))? {
            return Err(reject_byref_like_native_aggregate(&format!("argument {i}")));
        }
    }
    if let Some(ret) = &return_type.1
        && is_byref_like_native_aggregate(ret, ctx).map_err(|e| StepResult::Error(e.into()))?
    {
        return Err(reject_byref_like_native_aggregate("return type"));
    }
    Ok(())
}

// Reject unguarded native escape before marshalling pins any earlier arguments.
// This fail-closed restriction stays until native-call rooting, guard lifetime and
// callback/safepoint behavior are handled; see "Native call boundary" in docs/plans/README.md.
#[cfg(feature = "multithreading")]
fn rejects_cross_arena_native_escape(value: &StackValue<'_>, is_ref: bool) -> bool {
    match value {
        StackValue::TypedRef(slot) => {
            matches!(slot.value().origin(), PointerOrigin::CrossArenaObjectRef(_))
        }
        StackValue::ManagedPtr(ptr) => {
            !is_ref && matches!(ptr.origin(), PointerOrigin::CrossArenaObjectRef(_))
        }
        _ => false,
    }
}

fn external_call_impl<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    method: MethodDescription,
    libraries: &NativeLibraries,
) -> StepResult {
    let Some(p) = &method.method().pinvoke else {
        unreachable!()
    };

    if matches!(
        method.signature().return_type.1,
        Some(ParameterType::TypedReference)
    ) {
        return reject_typed_reference_pinvoke_return();
    }

    if let Err(e) = preflight_byref_like_native_aggregates(
        &method.signature().parameters,
        &method.signature().return_type,
        ctx,
    ) {
        return e;
    }

    let arg_count = method.signature().parameters.len();
    // The former `peek_multiple(arg_count)` validated the complete range here,
    // before library resolution or marshaling. Preserve that eager underflow
    // behavior now that arguments are read individually below.
    assert!(
        ctx.top_of_stack().as_usize() >= arg_count,
        "Evaluation stack underflow"
    );

    #[cfg(feature = "multithreading")]
    for (i, Parameter(_, p_type)) in method.signature().parameters.iter().enumerate() {
        let value = ctx.peek_stack_at(arg_count - 1 - i);
        if rejects_cross_arena_native_escape(&value, matches!(p_type, ParameterType::Ref(_))) {
            return StepResult::Error(
                ExecutionError::InvalidCil(
                    "cross-arena native pointer escape is unsupported".into(),
                )
                .into(),
            );
        }
    }

    let res = method.resolution();
    let module = if !res.is_null() {
        res.definition()[p.import_scope].name.as_ref()
    } else {
        "UNKNOWN_MODULE"
    };
    let function = p.import_name.as_ref();
    let type_name = method.parent.type_name();

    let _pinvoke_scope = ctx.tracer().enabled_emit(ctx.indent(), |trace| {
        trace.interop_span_with_exit(
            "CALL",
            &format!(
                "Invoking P/Invoke: [{}] function [{}] in type [{}]",
                module, function, type_name
            ),
            "RETURN",
        )
    });

    let target_res = if ctx.tracer_enabled() {
        let guard = ctx.tracer();
        libraries.get_function(module, function, Some(guard))
    } else {
        libraries.get_function(module, function, None)
    };

    let target = match target_res {
        Ok(t) => t,
        Err(e) => {
            let (exc_name, msg) = match e {
                PInvokeError::LibraryNotFound(lib) => (
                    "System.DllNotFoundException",
                    format!("Unable to load DLL '{}' or one of its dependencies.", lib),
                ),
                PInvokeError::SymbolNotFound(lib, sym) => (
                    "System.EntryPointNotFoundException",
                    format!(
                        "Unable to find an entry point named '{}' in DLL '{}'.",
                        sym, lib
                    ),
                ),
                PInvokeError::LoadError(lib, err) => (
                    "System.DllNotFoundException",
                    format!("Unable to load DLL '{}': {}", lib, err),
                ),
            };

            let res = ctx.throw_by_name_with_message(exc_name, msg.as_str());
            if res == StepResult::Exception {
                ctx.drop_top(arg_count);
            }
            return res;
        }
    };

    let target_fn = *target.as_fun();
    let _ = ctx.tracer().enabled_emit(ctx.indent(), |trace| {
        trace.interop(
            "CALLING",
            &format!("{}::{} with {} args", module, function, arg_count),
        );
    });
    marshal_and_call(
        ctx,
        &method.signature().parameters,
        &method.signature().return_type,
        target_fn,
        libffi::raw::ffi_abi_FFI_DEFAULT_ABI,
        None,
    )
}

fn marshal_and_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    parameters: &[Parameter<MethodType>],
    return_signature: &ReturnType<MethodType>,
    target_fn: unsafe extern "C" fn(),
    abi: libffi::middle::FfiAbi,
    fixed_arg_count: Option<usize>,
) -> StepResult {
    let arg_count = parameters.len();
    let mut pinned_objects: Vec<ObjectRef<'gc>> = Vec::new();
    let mut local_guards: Vec<PinnedGuard<'gc>> = Vec::new();
    let mut args: Vec<Type> = vec![];
    {
        for Parameter(_, p) in parameters {
            args.push(match param_to_type(p, ctx) {
                Ok(v) => v,
                Err(e) => return StepResult::Error(e.into()),
            });
        }
    }

    let return_type = match &return_signature.1 {
        None => Type::void(),
        Some(s) => match param_to_type(s, ctx) {
            Ok(v) => v,
            Err(e) => return StepResult::Error(e.into()),
        },
    };
    let mut temp_buffers: Vec<TempBuffer> = vec![];
    let mut write_backs: Vec<(WriteBackSource<'gc>, usize, usize)> = vec![];
    let mut arg_buffer_map: Vec<Option<usize>> = vec![None; arg_count];
    let mut arg_ptrs: Vec<*mut c_void> = vec![std::ptr::null_mut(); arg_count];

    // Pass 1: Prepare buffers
    for (i, Parameter(_, p_type)) in parameters.iter().enumerate() {
        let v = ctx.peek_stack_at(arg_count - 1 - i);

        // SAFETY: F10.RawMemoryAccessValid — `args` contains libffi Type values constructed for every signature parameter;
        // their raw pointers remain valid for the duration of this marshaling loop.
        let ffi_size = unsafe { (*args[i].as_raw_ptr()).size };
        match &v {
            StackValue::Int32(val) => {
                if let Err(e) = marshal_integer_arg(
                    IntegerArgValue::Int32(*val),
                    p_type,
                    ctx,
                    i,
                    &mut temp_buffers,
                    &mut arg_buffer_map,
                    &mut arg_ptrs,
                ) {
                    return e;
                }
            }
            StackValue::Int64(val) => {
                if let Err(e) = marshal_integer_arg(
                    IntegerArgValue::Int64(*val),
                    p_type,
                    ctx,
                    i,
                    &mut temp_buffers,
                    &mut arg_buffer_map,
                    &mut arg_ptrs,
                ) {
                    return e;
                }
            }
            StackValue::NativeInt(val) => {
                if let Err(e) = marshal_integer_arg(
                    IntegerArgValue::NativeInt(*val),
                    p_type,
                    ctx,
                    i,
                    &mut temp_buffers,
                    &mut arg_buffer_map,
                    &mut arg_ptrs,
                ) {
                    return e;
                }
            }
            StackValue::NativeFloat(val) => {
                temp_buffers.push(TempBuffer::F64(Box::new(*val)));
                let idx = temp_buffers.len() - 1;
                arg_buffer_map[i] = Some(idx);
                arg_ptrs[i] = match temp_buffers[idx].as_f64() {
                    Ok(v) => v as *const f64 as *mut f64 as *mut c_void,
                    Err(e) => return StepResult::Error(e.into()),
                };
            }
            StackValue::UnmanagedPtr(val) => {
                // SAFETY: F10.RawMemoryAccessValid — The unmanaged pointer's validity contract is carried by StackValue;
                // this helper only keeps the pointer-valued argument storage alive for the call.
                if let Err(e) = unsafe {
                    push_ptr_arg(
                        &mut temp_buffers,
                        &mut arg_buffer_map,
                        &mut arg_ptrs,
                        i,
                        val.0.as_ptr(),
                    )
                } {
                    return e;
                }
            }
            StackValue::ValueType(o) => {
                let mut data = o.with_data(|d: &[u8]| d.to_vec());
                if data.len() < ffi_size {
                    data.resize(ffi_size, 0);
                }

                if data.is_empty() {
                    temp_buffers.push(TempBuffer::Bytes(vec![0]));
                } else {
                    temp_buffers.push(TempBuffer::Bytes(data));
                }
                let idx = temp_buffers.len() - 1;
                arg_buffer_map[i] = Some(idx);
                arg_ptrs[i] = match set_bytes_arg_ptr(&temp_buffers[idx]) {
                    Ok(ptr) => ptr,
                    Err(e) => return e,
                };
            }
            StackValue::ObjectRef(obj) => {
                let ptr = if let Some(h) = obj.0 {
                    ctx.pin_object(*obj);
                    pinned_objects.push(*obj);
                    // SAFETY: F1.GcHandleRooted; F10.BorrowedStorageStable — `h` is pinned above for the full call duration, so the underlying
                    // object storage address remains stable while libffi uses this pointer.
                    let guard = unsafe { PinnedGuard::new(h) };
                    // SAFETY: F10.BorrowedStorageStable — The pinned guard guarantees stable backing storage and a valid data
                    // pointer for the lifetime of `guard`.
                    let ptr = unsafe { guard.guard.storage.raw_data_ptr() };
                    local_guards.push(guard);
                    ptr
                } else {
                    std::ptr::null_mut()
                };
                // SAFETY: F10.RawMemoryAccessValid — Non-null object storage is pinned and its guard remains in
                // `local_guards`; null is a valid pointer argument value.
                if let Err(e) = unsafe {
                    push_ptr_arg(
                        &mut temp_buffers,
                        &mut arg_buffer_map,
                        &mut arg_ptrs,
                        i,
                        ptr,
                    )
                } {
                    return e;
                }
            }
            StackValue::TypedRef(slot) => {
                let p = slot.value();
                let value = match p.origin() {
                    PointerOrigin::Heap(ObjectRef(Some(handle))) => {
                        ctx.pin_object(ObjectRef(Some(*handle)));
                        pinned_objects.push(ObjectRef(Some(*handle)));
                        // SAFETY: F1.GcHandleRooted; F10.BorrowedStorageStable — The heap owner is pinned above, and this guard is retained in
                        // `local_guards` for the whole synchronous native call.
                        let guard = unsafe { PinnedGuard::new(*handle) };
                        // `guard` keeps the pinned object storage stable through the native call.
                        // Observation uses the retained allocation base; the resulting address itself
                        // retains no root or guard and grants no access right. The pin and guard are
                        // retained separately in `pinned_objects`/`local_guards`.
                        let value = guard
                            .guard
                            .storage
                            .observe_address(dotnet_vm_ops::vm_try!(p.byte_offset()).as_usize())
                            .map_or(std::ptr::null_mut(), NonNull::as_ptr);
                        local_guards.push(guard);
                        value
                    }
                    PointerOrigin::Heap(ObjectRef(None)) => {
                        return StepResult::Error(
                            ExecutionError::InvalidCil(
                                "cannot marshal a typedref with a null heap origin".into(),
                            )
                            .into(),
                        );
                    }
                    #[cfg(feature = "multithreading")]
                    PointerOrigin::CrossArenaObjectRef(_) => {
                        // A scoped lease cannot protect a pointer throughout arbitrary FFI.
                        // Not yet handled: cross-arena native-call lifetime and callbacks.
                        // See docs/plans/README.md.
                        return StepResult::Error(
                            ExecutionError::InvalidCil(
                                "cross-arena typedrefs cannot escape to native code".into(),
                            )
                            .into(),
                        );
                    }
                    PointerOrigin::FrameHome(_) => match live_frame_home_address(ctx, p) {
                        Ok(address) => address,
                        Err(error) => return error,
                    },
                    _ => {
                        dotnet_vm_ops::vm_try!(p.byte_offset());
                        // SAFETY: F10.RawMemoryAccessValid — a zero-length window only reads
                        // the cached address of a non-heap origin; no payload bytes are accessed
                        // here. The address retains no owner or guard: for Stack, Static and
                        // Unmanaged origins the P/Invoke caller supplies its lifetime; Transient
                        // clones share their owner.
                        unsafe { p.with_data(0, |data| data.as_ptr().cast_mut()) }
                    }
                };
                let abi = PInvokeTypedReferenceAbi {
                    value,
                    // The frame slot remains on `ctx` until the call returns, retaining this Arc.
                    type_handle: Arc::as_ptr(slot.type_desc()),
                };

                temp_buffers.push(TempBuffer::TypedReference(abi));
                let idx = temp_buffers.len() - 1;
                arg_buffer_map[i] = Some(idx);
                arg_ptrs[i] = match temp_buffers[idx].as_typed_reference() {
                    Ok(abi) => {
                        abi as *const PInvokeTypedReferenceAbi as *mut PInvokeTypedReferenceAbi
                            as *mut c_void
                    }
                    Err(e) => return StepResult::Error(e.into()),
                };
            }
            StackValue::ManagedPtr(p) => {
                let buf_len = ffi_size;
                let mut buf = vec![0u8; buf_len];
                if buf.is_empty() {
                    buf.push(0);
                }

                let is_ref = matches!(p_type, ParameterType::Ref(_));

                if is_ref {
                    if matches!(p.origin(), PointerOrigin::FrameHome(_)) {
                        // A frame-home byref is read through its frame check: the whole native
                        // buffer must lie inside the live frame's home block.
                        // SAFETY: F10.FrameHomeChecked — `read_bytes` resolves the frame-home
                        // origin through its live frame and checks the range before copying.
                        let read = unsafe {
                            ctx.read_bytes(
                                p.origin().clone(),
                                dotnet_vm_ops::vm_try!(p.byte_offset()),
                                &mut buf[..buf_len],
                            )
                        };
                        if let Err(error) = read {
                            return StepResult::Error(error.into());
                        }
                    } else {
                        #[expect(
                            clippy::multiple_unsafe_ops_per_block,
                            reason = "the explicitly clamped managed read and copy share one bounds proof"
                        )]
                        // SAFETY: F10.RawMemoryAccessValid — For Heap/CrossArena origins,
                        // `with_data_up_to` clamps to the actual payload extent (not accounting
                        // `size_bytes()`) while the read guard is held. Other origins read through
                        // the cached address, whose range the P/Invoke caller supplies. The
                        // destination buffer is at least `buf_len` bytes and
                        // its untouched tail remains zero-filled.
                        unsafe {
                            p.with_data_up_to(buf_len, |data| {
                                std::ptr::copy_nonoverlapping(
                                    data.as_ptr(),
                                    buf.as_mut_ptr(),
                                    data.len(),
                                );
                            });
                        }
                    }
                    temp_buffers.push(TempBuffer::Bytes(buf));
                    let buf_idx = temp_buffers.len() - 1;
                    arg_buffer_map[i] = Some(buf_idx);

                    if let Some(owner) = p.owner() {
                        ctx.pin_object(owner);
                        pinned_objects.push(owner);
                    }

                    write_backs.push((
                        WriteBackSource::Managed(
                            p.origin().clone(),
                            dotnet_vm_ops::vm_try!(p.byte_offset()),
                        ),
                        buf_idx,
                        buf_len,
                    ));

                    arg_ptrs[i] = match set_bytes_arg_ptr(&temp_buffers[buf_idx]) {
                        Ok(ptr) => ptr,
                        Err(e) => return e,
                    };
                } else {
                    #[cfg(feature = "multithreading")]
                    if matches!(p.origin(), PointerOrigin::CrossArenaObjectRef(_)) {
                        return StepResult::Error(
                            ExecutionError::InvalidCil(
                                "cross-arena pointers cannot escape to native code".into(),
                            )
                            .into(),
                        );
                    }
                    if let Some(owner) = p.owner() {
                        ctx.pin_object(owner);
                        pinned_objects.push(owner);
                    }
                    let frame_home_address = match p.origin() {
                        PointerOrigin::FrameHome(_) => match live_frame_home_address(ctx, p) {
                            Ok(address) => Some(address),
                            Err(error) => return error,
                        },
                        _ => None,
                    };

                    #[expect(
                        clippy::multiple_unsafe_ops_per_block,
                        reason = "heap observation and cached-address forwarding share one managed-pointer marshaling proof"
                    )]
                    let ptr =
                        // SAFETY: F10.RawMemoryAccessValid — The explicit Heap-owner branch
                        // observes the retained allocation base; that address itself is not a
                        // root/guard or access right. Its pin/guard is retained separately in
                        // `local_guards`. A frame-home address was checked against its live
                        // frame above. Other accepted origins forward their cached address,
                        // whose lifetime the P/Invoke caller supplies. CrossArena escape is
                        // rejected above; Transient clones share their owner.
                        unsafe {
                        if let Some(address) = frame_home_address {
                            address
                        } else if let PointerOrigin::Heap(obj) = p.origin() {
                            if let Some(h) = obj.0 {
                                let guard = PinnedGuard::new(h);
                                let ptr = guard
                                    .guard
                                    .storage
                                    .observe_address(dotnet_vm_ops::vm_try!(p.byte_offset()).as_usize())
                                    .map_or(std::ptr::null_mut(), NonNull::as_ptr);
                                local_guards.push(guard);
                                ptr
                            } else {
                                // SAFETY: F10.RawMemoryAccessValid — A handle-less Heap origin
                                // reaches this raw-address fallback only. Rebuilding
                                // its address from integer bits does not root an allocation or grant
                                // access; native-call validity remains the caller's contract.
                                unmanaged_ptr_from_addr(dotnet_vm_ops::vm_try!(p.byte_offset()).as_usize())
                            }
                        } else {
                            dotnet_vm_ops::vm_try!(p.byte_offset());
                            p.with_data(0, |data| data.as_ptr().cast_mut())
                        }
                    };

                    // SAFETY: F10.RawMemoryAccessValid — The explicit Heap owner is pinned
                    // and its guard remains in `local_guards`; the raw address itself does
                    // not provide that lifetime or an access right. For other origins the
                    // P/Invoke caller supplies native-call validity. Transient clones share
                    // their owner; CrossArena escape is rejected above.
                    if let Err(e) = unsafe {
                        push_ptr_arg(
                            &mut temp_buffers,
                            &mut arg_buffer_map,
                            &mut arg_ptrs,
                            i,
                            ptr,
                        )
                    } {
                        return e;
                    }
                }
            }
            StackValue::UninitializedTypedRef => {
                return StepResult::Error(
                    ExecutionError::InvalidCil(
                        "cannot marshal an uninitialized typedref local".into(),
                    )
                    .into(),
                );
            }
        }
    }

    let cif = match fixed_arg_count {
        Some(fixed) => Cif::new_variadic_with_abi(args, fixed, return_type, abi),
        None => Cif::new_with_abi(args, return_type, abi),
    };

    let mut call_data = PInvokeCallData {
        cif: &cif,
        target_fn,
        arg_ptrs: arg_ptrs.as_mut_slice(),
        write_backs: &write_backs,
        temp_buffers: &temp_buffers,
    };

    let call_result = handle_pinvoke_return(ctx, return_signature, arg_count, &mut call_data);

    for obj in pinned_objects {
        ctx.unpin_object(obj);
    }

    call_result
}

#[cfg(test)]
use crate::call_types::apply_write_backs_with;

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_types::error::MemoryAccessError;
    use std::mem::{align_of, size_of};

    /// Native escape is
    /// rejected before marshalling; ref arguments use the existing copy path.
    #[cfg(feature = "multithreading")]
    #[test]
    fn arena_identity_native_escape_preflight() {
        use dotnet_utils::{
            ArenaId,
            gc::{ThreadSafeLock, register_arena, try_acquire_lease, unregister_arena},
            sync::{Arc, AtomicBool},
        };
        use dotnet_value::{
            CLRString, HeapStorage, ObjectPtr, StackManagedPtr, TypedReferenceSlot,
            object::ObjectInner,
        };
        let id = ArenaId::new(190_434);
        register_arena(id, Arc::new(AtomicBool::new(false)));
        let raw = Box::into_raw(Box::new(ThreadSafeLock::new(ObjectInner::new(
            HeapStorage::Str(CLRString::from("x")),
            id,
        ))));
        // SAFETY: F10.RawAllocationOwnership — the box stays live until test cleanup.
        let ptr = unsafe { ObjectPtr::from_raw(raw) }.unwrap();
        // SAFETY: F1.ArenaGenerationMatch; F10.RawAllocationOwnership — the live allocation belongs to the original registration.
        let managed = unsafe {
            ManagedPtr::new_cross_arena(
                None,
                dotnet_types::TypeDescription::NULL,
                ptr,
                &try_acquire_lease(id).unwrap(),
                ByteOffset::ZERO,
            )
        };
        let value = StackValue::ManagedPtr(StackManagedPtr::new(managed.clone()));
        let typed = StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
            StackManagedPtr::new(managed),
            Arc::new(dotnet_types::TypeDescription::NULL),
        )));
        assert!(rejects_cross_arena_native_escape(&value, false));
        assert!(!rejects_cross_arena_native_escape(&value, true));
        assert!(rejects_cross_arena_native_escape(&typed, true));
        assert!(!rejects_cross_arena_native_escape(
            &StackValue::Int32(0),
            false
        ));
        unregister_arena(id);
        // SAFETY: F10.RawAllocationOwnership — no later accesses, uniquely owned box.
        unsafe {
            drop(Box::from_raw(raw));
        }
    }

    #[test]
    fn by_ref_write_back_propagates_managed_write_failures() {
        let temp_buffers = vec![TempBuffer::Bytes(vec![1, 2, 3, 4])];
        let write_backs = vec![(
            WriteBackSource::Managed(PointerOrigin::Unmanaged, ByteOffset::new(0)),
            0usize,
            4usize,
        )];

        let err = apply_write_backs_with(&write_backs, &temp_buffers, |_origin, _offset, _data| {
            Err(MemoryAccessError::InvalidOrigin)
        })
        .expect_err("managed write-back failure should be surfaced");

        assert_eq!(err, MemoryAccessError::InvalidOrigin);
    }

    #[test]
    fn by_ref_write_back_sends_managed_bytes_and_offset_to_writer() {
        let temp_buffers = vec![TempBuffer::Bytes(vec![9, 8, 7, 6])];
        let origin = PointerOrigin::Unmanaged;
        let offset = ByteOffset::new(12);
        let write_backs = vec![(
            WriteBackSource::Managed(origin.clone(), offset),
            0usize,
            4usize,
        )];
        let mut observed = None;

        apply_write_backs_with(
            &write_backs,
            &temp_buffers,
            |actual_origin, actual_offset, data| {
                observed = Some((actual_origin.clone(), actual_offset, data.to_vec()));
                Ok(())
            },
        )
        .expect("managed write-back should reach the writer");

        assert_eq!(observed, Some((origin, offset, vec![9, 8, 7, 6])));
    }

    #[test]
    fn typed_reference_input_abi_is_a_two_pointer_temporary() {
        assert_eq!(
            size_of::<PInvokeTypedReferenceAbi>(),
            size_of::<[*mut u8; 2]>(),
        );
        assert_eq!(
            align_of::<PInvokeTypedReferenceAbi>(),
            align_of::<*mut u8>(),
        );

        let temporary = TempBuffer::TypedReference(PInvokeTypedReferenceAbi {
            value: std::ptr::null_mut(),
            type_handle: std::ptr::null(),
        });
        let abi = temporary
            .as_typed_reference()
            .expect("typedref temporary must retain its ABI pair");
        assert!(abi.value.is_null());
        assert!(abi.type_handle.is_null());
    }

    #[test]
    fn typed_reference_pinvoke_return_is_rejected() {
        assert!(matches!(
            reject_typed_reference_pinvoke_return(),
            StepResult::Error(_)
        ));
    }

    #[test]
    fn value_type_return_buffer_honors_alignment_and_zero_init() {
        let mut buffer =
            AlignedReturnBuffer::new_zeroed(32, 16).expect("buffer allocation should succeed");
        assert_eq!(buffer.as_mut_ptr().addr() % 16, 0);
        assert!(buffer.as_bytes().iter().all(|b| *b == 0));
    }

    #[test]
    fn value_type_return_copy_truncates_to_destination_size() {
        let mut destination = [0u8; 4];
        let source = [1u8, 2, 3, 4, 5, 6];
        copy_value_type_return_data(&mut destination, &source);
        assert_eq!(destination, [1, 2, 3, 4]);
    }

    #[test]
    fn typed_return_abi_mismatch_is_rejected() {
        let cif = Cif::new(Vec::new(), Type::u64());
        let err = validate_typed_return_abi::<u32>(&cif)
            .expect_err("mismatched ffi/rust return ABI should fail");
        assert!(matches!(err, ExecutionError::InternalError(_)));
    }
}
