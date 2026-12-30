use crate::{
    call_types::{CopiedRef, PInvokeTypedReferenceAbi, ReturnBuffer, TempBuffer},
    loader::NativeLibraries,
    marshal::param_to_type,
    native_call::{NativeCall, NativeCallCompletion, NativeReturn, PreparedCall, fail, unpin},
};
use dotnet_types::{
    error::{ExecutionError, PInvokeError, TypeResolutionError},
    generics::ConcreteType,
    members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    object::ObjectRef,
    pointer::{ManagedPtr, PointerOrigin, unmanaged_ptr_from_addr},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::ops::{PInvokeContext, ResolutionOps};
use dotnetdll::prelude::*;
use libffi::middle::*;
use std::{
    ffi::c_void,
    ptr::{NonNull, null_mut},
    sync::Arc,
};

/// Marshals the arguments of a P/Invoke method, which stay on the evaluation stack.
pub fn prepare_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    method: &MethodDescription,
    libraries: &NativeLibraries,
) -> Result<PreparedCall<'gc>, StepResult> {
    ctx.set_current_intrinsic(Some(method.clone()));
    let prepared = prepare_method_call(ctx, method, libraries);
    ctx.set_current_intrinsic(None);
    prepared
}

/// Marshals the arguments of a call through an unmanaged function pointer, using its standalone
/// call-site signature. The arguments stay on the evaluation stack.
///
/// # Safety
/// `target` must identify a native function with the specified ABI and signature that stays
/// loaded until the call has returned.
pub unsafe fn prepare_indirect_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    signature: &dotnetdll::resolved::signature::MaybeUnmanagedMethod<MethodType>,
    target: NonNull<u8>,
    libraries: &NativeLibraries,
) -> Result<PreparedCall<'gc>, StepResult> {
    use dotnetdll::resolved::signature::StandAloneCallingConvention as C;

    if !libraries.allows_indirect_calls() {
        return Err(StepResult::Error(
            ExecutionError::InvalidCil("native indirect calls are disabled".into()).into(),
        ));
    }
    if signature.instance || signature.explicit_this {
        return Err(StepResult::Error(
            ExecutionError::NotImplemented("instance unmanaged calli".into()).into(),
        ));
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
            return Err(StepResult::Error(
                ExecutionError::InvalidCil("managed calli passed to native dispatcher".into())
                    .into(),
            ));
        }
    };
    let mut parameters = signature.parameters.clone();
    let fixed = parameters.len();
    if let Some(varargs) = &signature.varargs {
        if !varargs.is_empty() && signature.calling_convention != C::Cdecl {
            return Err(StepResult::Error(
                ExecutionError::InvalidCil("unmanaged varargs require cdecl".into()).into(),
            ));
        }
        if !varargs.is_empty() && fixed == 0 {
            return Err(StepResult::Error(
                ExecutionError::NotImplemented("native varargs without a fixed parameter".into())
                    .into(),
            ));
        }
        for Parameter(_, parameter) in varargs {
            if let ParameterType::Value(t) = parameter {
                let concrete = ctx.make_concrete(t).map_err(fail)?;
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
                    return Err(StepResult::Error(
                        ExecutionError::InvalidCil(
                            "native varargs require default C argument promotions".into(),
                        )
                        .into(),
                    ));
                }
            }
        }
        parameters.extend(varargs.iter().cloned());
    }
    if matches!(signature.return_type.1, Some(ParameterType::TypedReference)) {
        return Err(reject_typed_reference_pinvoke_return());
    }
    preflight_byref_like_native_aggregates(&parameters, &signature.return_type, ctx)?;
    #[cfg(feature = "multithreading")]
    for (i, Parameter(_, p_type)) in parameters.iter().enumerate() {
        let value = ctx.peek_stack_at(parameters.len() - 1 - i);
        if rejects_cross_arena_native_escape(&value, matches!(p_type, ParameterType::Ref(_))) {
            return Err(StepResult::Error(
                ExecutionError::InvalidCil(
                    "cross-arena native pointer escape is unsupported".into(),
                )
                .into(),
            ));
        }
    }
    // SAFETY: F11.PInvokeAbiAgreement — the caller guarantees that this address is a live
    // function with the ABI described by `signature`; it remains live for the call.
    let target_fn: unsafe extern "C" fn() = unsafe { std::mem::transmute(target.as_ptr()) };
    let variadic = (fixed < parameters.len()).then_some(fixed);
    marshal_call(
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
            pointer.byte_offset().map_err(fail)?,
            &mut [],
        )
    }
    .map_err(fail)?;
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

fn marshal_integer_arg<'gc>(
    value: IntegerArgValue,
    p_type: &ParameterType<MethodType>,
    ctx: &mut dyn PInvokeContext<'gc>,
) -> Result<TempBuffer, StepResult> {
    let p_base_type = resolve_parameter_base_type(p_type, ctx, value.default_parameter_base_type())
        .map_err(fail)?;

    let narrow_target = match p_base_type {
        BaseType::Int8 => Some(IntegerNarrowTarget::I8),
        BaseType::UInt8 | BaseType::Boolean => Some(IntegerNarrowTarget::U8),
        BaseType::Int16 => Some(IntegerNarrowTarget::I16),
        BaseType::UInt16 | BaseType::Char => Some(IntegerNarrowTarget::U16),
        BaseType::Int32 if value.supports_i32_u32_narrowing() => Some(IntegerNarrowTarget::I32),
        BaseType::UInt32 if value.supports_i32_u32_narrowing() => Some(IntegerNarrowTarget::U32),
        _ => None,
    };

    Ok(match (narrow_target, value) {
        (Some(target), _) => {
            TempBuffer::Bytes(checked_narrow_integer(value, target).map_err(fail)?)
        }
        (None, IntegerArgValue::Int32(val)) => TempBuffer::I32(Box::new(val)),
        (None, IntegerArgValue::Int64(val)) => TempBuffer::I64(Box::new(val)),
        (None, IntegerArgValue::NativeInt(val)) => TempBuffer::Isize(Box::new(val)),
    })
}

/// Marshalled arguments, in parameter order.
struct NativeArguments<'gc> {
    addresses: Vec<*mut c_void>,
    buffers: Vec<TempBuffer>,
    pinned: Vec<ObjectRef<'gc>>,
    copied_refs: Vec<CopiedRef<'gc>>,
}

impl<'gc> NativeArguments<'gc> {
    fn with_capacity(count: usize) -> Self {
        Self {
            addresses: Vec::with_capacity(count),
            buffers: Vec::with_capacity(count),
            pinned: Vec::new(),
            copied_refs: Vec::new(),
        }
    }

    fn push(&mut self, buffer: TempBuffer) {
        self.addresses.push(buffer.address());
        self.buffers.push(buffer);
    }

    fn push_ptr(&mut self, ptr: *mut u8) {
        self.push(TempBuffer::Ptr(Box::new(ptr)));
    }

    /// Keeps `object` alive until the call is finished. Objects do not move, so the address of
    /// its data stays valid without a lock.
    fn pin(&mut self, ctx: &mut dyn PInvokeContext<'gc>, object: ObjectRef<'gc>) {
        ctx.pin_object(object);
        self.pinned.push(object);
    }
}

/// The address a managed pointer into the current arena, or outside every arena, refers to.
fn native_address<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    pointer: &ManagedPtr<'gc>,
) -> Result<*mut u8, StepResult> {
    let offset = pointer.byte_offset().map_err(fail)?;
    match pointer.origin() {
        PointerOrigin::FrameHome(_) => live_frame_home_address(ctx, pointer),
        // Without an object the offset is an address. Native code is responsible for its use.
        PointerOrigin::Heap(ObjectRef(None)) => {
            // SAFETY: F10.RawMemoryAccessValid — nothing is accessed here, and the address is
            // only handed to native code.
            Ok(unsafe { unmanaged_ptr_from_addr(offset.as_usize()) })
        }
        // Null for a null byref.
        _ => Ok(pointer
            .observe_address()
            .map_or(null_mut(), NonNull::as_ptr)),
    }
}

/// Resolves the type of the result, so that an error is reported before native code runs.
fn native_return<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    return_type: &ReturnType<MethodType>,
) -> Result<NativeReturn, StepResult> {
    let t = match &return_type.1 {
        None => return Ok(NativeReturn::Void),
        Some(ParameterType::TypedReference) => {
            return Err(reject_typed_reference_pinvoke_return());
        }
        Some(ParameterType::Ref(t)) => {
            let target = ctx.make_concrete(t).map_err(fail)?;
            let target = ctx.loader().find_concrete_type(target).map_err(fail)?;
            return Ok(NativeReturn::Ref(target));
        }
        Some(ParameterType::Value(t)) => ctx.make_concrete(t).map_err(fail)?,
    };
    if !matches!(
        t.get(),
        BaseType::Type {
            value_kind: Some(ValueKind::ValueType),
            ..
        }
    ) {
        return Ok(NativeReturn::Scalar(t));
    }
    let description = ctx.loader().find_concrete_type(t).map_err(fail)?;
    let underlying = match description.is_enum() {
        Some(member) => {
            let member: MethodType = member.clone().into();
            Some(ctx.make_concrete(&member).map_err(fail)?)
        }
        None => None,
    };
    Ok(NativeReturn::ValueType {
        description,
        underlying,
    })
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
        if is_byref_like_native_aggregate(p_type, ctx).map_err(fail)? {
            return Err(reject_byref_like_native_aggregate(&format!("argument {i}")));
        }
    }
    if let Some(ret) = &return_type.1
        && is_byref_like_native_aggregate(ret, ctx).map_err(fail)?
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

fn prepare_method_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    method: &MethodDescription,
    libraries: &NativeLibraries,
) -> Result<PreparedCall<'gc>, StepResult> {
    let Some(p) = &method.method().pinvoke else {
        unreachable!()
    };

    preflight_byref_like_native_aggregates(
        &method.signature().parameters,
        &method.signature().return_type,
        ctx,
    )?;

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
            return Err(StepResult::Error(
                ExecutionError::InvalidCil(
                    "cross-arena native pointer escape is unsupported".into(),
                )
                .into(),
            ));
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

    let trace = ctx.tracer().enabled_emit(ctx.indent(), |trace| {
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
            return Err(res);
        }
    };

    let target_fn = *target.as_fun();
    let _ = ctx.tracer().enabled_emit(ctx.indent(), |trace| {
        trace.interop(
            "CALLING",
            &format!("{}::{} with {} args", module, function, arg_count),
        );
    });
    let mut prepared = marshal_call(
        ctx,
        &method.signature().parameters,
        &method.signature().return_type,
        target_fn,
        libffi::raw::ffi_abi_FFI_DEFAULT_ABI,
        None,
    )?;
    prepared.call._trace = trace.map(Box::new);
    Ok(prepared)
}

fn marshal_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    parameters: &[Parameter<MethodType>],
    return_type: &ReturnType<MethodType>,
    function: unsafe extern "C" fn(),
    abi: libffi::middle::FfiAbi,
    fixed_arg_count: Option<usize>,
) -> Result<PreparedCall<'gc>, StepResult> {
    let returns = native_return(ctx, return_type)?;
    let ffi_return = match &return_type.1 {
        None => Type::void(),
        Some(t) => param_to_type(t, ctx).map_err(fail)?,
    };
    let ffi_parameters = parameters
        .iter()
        .map(|Parameter(_, t)| param_to_type(t, ctx))
        .collect::<Result<Vec<_>, _>>()
        .map_err(fail)?;

    let mut arguments = NativeArguments::with_capacity(parameters.len());
    for (i, Parameter(_, p_type)) in parameters.iter().enumerate() {
        let value = ctx.peek_stack_at(parameters.len() - 1 - i);
        if let Err(step) = marshal_argument(ctx, &value, p_type, &ffi_parameters[i], &mut arguments)
        {
            unpin(ctx, &arguments.pinned);
            return Err(step);
        }
    }

    let cif = match fixed_arg_count {
        Some(fixed) => Cif::new_variadic_with_abi(ffi_parameters, fixed, ffi_return, abi),
        None => Cif::new_with_abi(ffi_parameters, ffi_return, abi),
    };
    let result = match returns {
        NativeReturn::Void => ReturnBuffer::Void,
        _ => match ReturnBuffer::for_value(&cif) {
            Ok(result) => result,
            Err(error) => {
                unpin(ctx, &arguments.pinned);
                return Err(fail(error));
            }
        },
    };
    Ok(PreparedCall {
        call: NativeCall {
            cif,
            function,
            arguments: arguments.addresses,
            _buffers: arguments.buffers,
            result,
            _trace: None,
            errno: 0,
        },
        completion: NativeCallCompletion {
            pinned: arguments.pinned,
            copied_refs: arguments.copied_refs,
            argument_count: parameters.len(),
            returns,
        },
    })
}

fn marshal_argument<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    value: &StackValue<'gc>,
    p_type: &ParameterType<MethodType>,
    ffi_type: &Type,
    arguments: &mut NativeArguments<'gc>,
) -> Result<(), StepResult> {
    match value {
        StackValue::Int32(val) => {
            arguments.push(marshal_integer_arg(
                IntegerArgValue::Int32(*val),
                p_type,
                ctx,
            )?);
        }
        StackValue::Int64(val) => {
            arguments.push(marshal_integer_arg(
                IntegerArgValue::Int64(*val),
                p_type,
                ctx,
            )?);
        }
        StackValue::NativeInt(val) => {
            arguments.push(marshal_integer_arg(
                IntegerArgValue::NativeInt(*val),
                p_type,
                ctx,
            )?);
        }
        StackValue::NativeFloat(val) => {
            let is_float32 = match p_type {
                ParameterType::Value(t) => {
                    matches!(ctx.make_concrete(t).map_err(fail)?.get(), BaseType::Float32)
                }
                _ => false,
            };
            arguments.push(if is_float32 {
                TempBuffer::F32(Box::new(*val as f32))
            } else {
                TempBuffer::F64(Box::new(*val))
            });
        }
        StackValue::UnmanagedPtr(val) => arguments.push_ptr(val.0.as_ptr()),
        StackValue::ValueType(o) => {
            // SAFETY: F10.RawMemoryAccessValid — `ffi_type` is a live libffi type.
            let ffi_size = unsafe { (*ffi_type.as_raw_ptr()).size };
            let mut data = o.with_data(|d: &[u8]| d.to_vec());
            if data.len() < ffi_size.max(1) {
                data.resize(ffi_size.max(1), 0);
            }
            arguments.push(TempBuffer::Bytes(data));
        }
        StackValue::ObjectRef(ObjectRef(None)) => arguments.push_ptr(null_mut()),
        StackValue::ObjectRef(object @ ObjectRef(Some(handle))) => {
            arguments.pin(ctx, *object);
            // SAFETY: F11.NativeCallOperandsRetained — the object is pinned until the call is
            // finished, and its data does not move. The read lock ends with this statement.
            let ptr = unsafe { handle.borrow().storage.raw_data_ptr() };
            arguments.push_ptr(ptr);
        }
        StackValue::TypedRef(slot) => {
            let p = slot.value();
            match p.origin() {
                PointerOrigin::Heap(object @ ObjectRef(Some(_))) => arguments.pin(ctx, *object),
                PointerOrigin::Heap(ObjectRef(None)) => {
                    return Err(fail(ExecutionError::InvalidCil(
                        "cannot marshal a typedref with a null heap origin".into(),
                    )));
                }
                #[cfg(feature = "multithreading")]
                PointerOrigin::CrossArenaObjectRef(_) => {
                    // A scoped lease cannot protect a pointer throughout arbitrary FFI.
                    // Not yet handled: cross-arena native-call lifetime and callbacks.
                    // See docs/plans/README.md.
                    return Err(fail(ExecutionError::InvalidCil(
                        "cross-arena typedrefs cannot escape to native code".into(),
                    )));
                }
                _ => {}
            }
            arguments.push(TempBuffer::TypedReference(Box::new(
                PInvokeTypedReferenceAbi {
                    value: native_address(ctx, p)?,
                    // The slot stays on the evaluation stack until the call is finished,
                    // retaining this Arc.
                    type_handle: Arc::as_ptr(slot.type_desc()),
                },
            )));
        }
        #[cfg(feature = "multithreading")]
        StackValue::ManagedPtr(p)
            if matches!(p.origin(), PointerOrigin::CrossArenaObjectRef(_)) =>
        {
            if !matches!(p_type, ParameterType::Ref(_)) {
                return Err(fail(ExecutionError::InvalidCil(
                    "cross-arena pointers cannot escape to native code".into(),
                )));
            }
            // Native code can index past the referenced element, as with `ref buffer[0]`, so
            // the copy extends to the end of the object.
            // SAFETY: F10.RawMemoryAccessValid — a cross-arena read is clamped to the payload
            // while its lease and read guard are held.
            let original = unsafe { p.with_data_up_to(usize::MAX, <[u8]>::to_vec) };
            let mut copy = original.clone();
            arguments.push_ptr(copy.as_mut_ptr());
            arguments.copied_refs.push(CopiedRef {
                origin: p.origin().clone(),
                offset: p.byte_offset().map_err(fail)?,
                original,
                copy,
            });
        }
        StackValue::ManagedPtr(p) => {
            if let Some(owner) = p.owner() {
                arguments.pin(ctx, owner);
            }
            arguments.push_ptr(native_address(ctx, p)?);
        }
        StackValue::UninitializedTypedRef => {
            return Err(fail(ExecutionError::InvalidCil(
                "cannot marshal an uninitialized typedref local".into(),
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call_types::{copy_value_type_return_data, validate_typed_return_abi};
    use std::mem::{align_of, size_of};

    /// Native escape is
    /// rejected before marshalling; ref arguments use the existing copy path.
    #[cfg(feature = "multithreading")]
    #[test]
    fn arena_identity_native_escape_preflight() {
        use dotnet_utils::{
            ArenaId, ByteOffset,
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
    fn only_bytes_changed_by_native_code_are_written_back() {
        use crate::call_types::changed_runs;
        let runs = |current: &[u8]| {
            changed_runs(&[1, 2, 3, 4, 5], current)
                .map(|(start, bytes)| (start, bytes.to_vec()))
                .collect::<Vec<_>>()
        };
        assert_eq!(runs(&[1, 2, 3, 4, 5]), []);
        assert_eq!(runs(&[9, 2, 8, 7, 5]), [(0, vec![9]), (2, vec![8, 7])]);
        assert_eq!(runs(&[1, 2, 3, 4, 6]), [(4, vec![6])]);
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
    }

    #[test]
    fn typed_reference_argument_keeps_its_address_as_arguments_are_added() {
        let mut buffers = vec![TempBuffer::TypedReference(Box::new(
            PInvokeTypedReferenceAbi {
                value: std::ptr::null_mut(),
                type_handle: std::ptr::null(),
            },
        ))];
        let before = buffers[0].address();
        buffers.reserve_exact(1000);
        assert_eq!(buffers[0].address(), before);
        let list = buffers.as_ptr_range();
        assert!(!(list.start.addr()..list.end.addr()).contains(&before.addr()));
    }

    #[test]
    fn typed_reference_pinvoke_return_is_rejected() {
        assert!(matches!(
            reject_typed_reference_pinvoke_return(),
            StepResult::Error(_)
        ));
    }

    #[test]
    fn return_buffer_is_aligned_zeroed_and_as_long_as_the_result() {
        for (ty, len) in [(Type::u8(), 1), (Type::structure(vec![Type::f64(); 5]), 40)] {
            let mut buffer = ReturnBuffer::for_value(&Cif::new(Vec::new(), ty)).unwrap();
            assert_eq!(buffer.address().addr() % 16, 0);
            assert_eq!(buffer.as_bytes(), vec![0; len]);
        }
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
