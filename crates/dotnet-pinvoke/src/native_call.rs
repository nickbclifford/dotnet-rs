//! The three steps of a native call.
//!
//! 1. `prepare_call` or `prepare_indirect_call`, inside an arena mutation, marshals the arguments.
//! 2. [`NativeCall::invoke`] runs the native function. It touches no managed state, so no borrow
//!    of the arena may be outstanding and no object is locked.
//! 3. [`finish_call`], inside a later mutation, replaces the arguments on the evaluation stack
//!    with the result.
use crate::call_types::{
    CopiedRef, ReturnBuffer, TempBuffer, copy_value_type_return_data, validate_typed_return_abi,
};
use dotnet_tracer::TraceSpan;
use dotnet_types::{TypeDescription, error::VmError, generics::ConcreteType};
use dotnet_value::{StackValue, object::ObjectRef, pointer::ManagedPtr};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::ops::PInvokeContext;
use dotnetdll::prelude::*;
use gc_arena::Collect;
use libffi::middle::Cif;
use std::{ffi::c_void, fmt, ptr::NonNull};

/// A marshalled call, ready to run outside the arena. It owns the storage of its arguments and
/// of its result; the objects and variables that arguments point to belong to the managed thread.
pub struct NativeCall {
    pub(crate) cif: Cif,
    pub(crate) function: unsafe extern "C" fn(),
    /// The address of each argument's bytes, in `_buffers`.
    pub(crate) arguments: Vec<*mut c_void>,
    pub(crate) _buffers: Vec<TempBuffer>,
    pub(crate) result: ReturnBuffer,
    /// Reports the return to the tracer when the call is finished or dropped.
    pub(crate) _trace: Option<Box<TraceSpan>>,
    /// `errno` as the function sees it, and after the call as the function left it.
    pub errno: i32,
}

impl NativeCall {
    /// Calls the native function on the current thread.
    ///
    /// # Safety
    /// The thread that prepared the call makes it, once. The `NativeCallCompletion` prepared with
    /// it is still in place, and the arguments are still on that thread's evaluation stack.
    pub unsafe fn invoke(&mut self) {
        let result = self.result.address();
        errno::set_errno(errno::Errno(self.errno));
        // SAFETY: F11.PInvokeAbiAgreement; F11.NativeCallOperandsRetained — the function is
        // assumed to have the ABI that `cif` describes. `arguments` points to storage this value
        // owns, and `result` has room for the return value. What the arguments point to outlives
        // the call by this function's contract.
        unsafe {
            libffi::raw::ffi_call(
                self.cif.as_raw_ptr(),
                Some(self.function),
                result,
                self.arguments.as_mut_ptr(),
            );
        }
        self.errno = errno::errno().0;
    }

    fn read_result<T: Copy>(&self) -> Result<T, StepResult> {
        validate_typed_return_abi::<T>(&self.cif).map_err(fail)?;
        // SAFETY: F11.PInvokeAbiAgreement; F10.RawMemoryAccessValid — the buffer is zeroed, so it
        // is initialized, and it is aligned and large enough for every scalar.
        Ok(unsafe { self.result.as_bytes().as_ptr().cast::<T>().read() })
    }
}

impl fmt::Debug for NativeCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeCall")
            .field("function", &self.function)
            .field("arguments", &self.arguments.len())
            .finish_non_exhaustive()
    }
}

/// Equal if both call the same function with the same argument storage.
impl PartialEq for NativeCall {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::fn_addr_eq(self.function, other.function) && self.arguments == other.arguments
    }
}

/// The type of a native function's result, resolved before the call.
pub(crate) enum NativeReturn {
    Void,
    Scalar(ConcreteType),
    ValueType {
        description: TypeDescription,
        /// An enum is its underlying type on the evaluation stack (ECMA-335 §III.1.1.1).
        underlying: Option<ConcreteType>,
    },
    Ref(TypeDescription),
}

/// What the managed thread keeps while its native call runs.
#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub struct NativeCallCompletion<'gc> {
    pub(crate) pinned: Vec<ObjectRef<'gc>>,
    pub(crate) copied_refs: Vec<CopiedRef<'gc>>,
    #[collect(require_static)]
    pub(crate) argument_count: usize,
    #[collect(require_static)]
    pub(crate) returns: NativeReturn,
}

impl NativeCallCompletion<'_> {
    pub fn has_result(&self) -> bool {
        !matches!(self.returns, NativeReturn::Void)
    }
}

pub struct PreparedCall<'gc> {
    pub call: NativeCall,
    pub completion: NativeCallCompletion<'gc>,
}

/// Pops the arguments of a call that has returned and pushes its result.
pub fn finish_call<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    call: NativeCall,
    completion: NativeCallCompletion<'gc>,
) -> StepResult {
    let result = completion
        .copied_refs
        .iter()
        .try_for_each(|copied| copied.write_back(ctx))
        .map_err(fail)
        .and_then(|()| native_result(ctx, &call, &completion.returns));
    unpin(ctx, &completion.pinned);
    match result {
        Ok(value) => {
            ctx.drop_top(completion.argument_count);
            if let Some(value) = value {
                ctx.push(value);
            }
            StepResult::Continue
        }
        Err(step) => step,
    }
}

pub(crate) fn unpin<'gc>(ctx: &mut dyn PInvokeContext<'gc>, objects: &[ObjectRef<'gc>]) {
    for object in objects {
        ctx.unpin_object(*object);
    }
}

pub(crate) fn fail(error: impl Into<VmError>) -> StepResult {
    StepResult::Error(error.into())
}

fn native_result<'gc>(
    ctx: &mut dyn PInvokeContext<'gc>,
    call: &NativeCall,
    returns: &NativeReturn,
) -> Result<Option<StackValue<'gc>>, StepResult> {
    Ok(Some(match returns {
        NativeReturn::Void => return Ok(None),
        NativeReturn::Scalar(t) => match t.get() {
            BaseType::Boolean | BaseType::UInt8 => {
                StackValue::Int32(call.read_result::<u8>()?.into())
            }
            BaseType::Char | BaseType::UInt16 => {
                StackValue::Int32(call.read_result::<u16>()?.into())
            }
            BaseType::Int8 => StackValue::Int32(call.read_result::<i8>()?.into()),
            BaseType::Int16 => StackValue::Int32(call.read_result::<i16>()?.into()),
            BaseType::Int32 => StackValue::Int32(call.read_result()?),
            BaseType::UInt32 => StackValue::Int32(call.read_result::<u32>()?.cast_signed()),
            BaseType::Int64 => StackValue::Int64(call.read_result()?),
            BaseType::UInt64 => StackValue::Int64(call.read_result::<u64>()?.cast_signed()),
            BaseType::Float32 => StackValue::NativeFloat(call.read_result::<f32>()?.into()),
            BaseType::Float64 => StackValue::NativeFloat(call.read_result()?),
            BaseType::IntPtr => StackValue::NativeInt(call.read_result()?),
            BaseType::UIntPtr => StackValue::NativeInt(call.read_result::<usize>()?.cast_signed()),
            BaseType::ValuePointer(..)
            | BaseType::FunctionPointer(_)
            | BaseType::Type { .. }
            | BaseType::Array { .. }
            | BaseType::Vector { .. }
            | BaseType::Object
            | BaseType::String => StackValue::unmanaged_ptr(call.read_result::<*mut u8>()?),
        },
        NativeReturn::ValueType {
            description,
            underlying,
        } => {
            let instance = ctx.new_object(*description).map_err(fail)?;
            instance
                .instance_storage
                .with_data_mut(|data| copy_value_type_return_data(data, call.result.as_bytes()));
            match underlying {
                Some(underlying) => instance
                    .instance_storage
                    .with_data(|data| ctx.read_cts_value(underlying, data))
                    .map_err(fail)?
                    .into_stack(),
                None => StackValue::ValueType(Box::new(instance)),
            }
        }
        NativeReturn::Ref(target) => {
            let address = NonNull::new(call.read_result::<*mut u8>()?);
            StackValue::ManagedPtr(ManagedPtr::new(address, *target, None, false, None).into())
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use libffi::middle::Type;

    extern "C" fn fail_with(code: i32) -> i32 {
        errno::set_errno(errno::Errno(code));
        -1
    }

    extern "C" fn last_error() -> i32 {
        errno::errno().0
    }

    fn call(function: unsafe extern "C" fn(), arguments: &[i32], errno: i32) -> NativeCall {
        let buffers: Vec<_> = arguments
            .iter()
            .map(|value| TempBuffer::I32(Box::new(*value)))
            .collect();
        let cif = Cif::new(vec![Type::i32(); arguments.len()], Type::i32());
        NativeCall {
            result: ReturnBuffer::for_value(&cif).unwrap(),
            cif,
            function,
            arguments: buffers.iter().map(TempBuffer::address).collect(),
            _buffers: buffers,
            _trace: None,
            errno,
        }
    }

    #[test]
    fn errno_passes_from_one_call_to_the_next() {
        // SAFETY: F11.PInvokeAbiAgreement — `call` describes a function that takes and returns i32.
        let function = unsafe {
            std::mem::transmute::<extern "C" fn(i32) -> i32, unsafe extern "C" fn()>(fail_with)
        };
        let mut failing = call(function, &[9], 0);
        // SAFETY: F11.PInvokeAbiAgreement; F11.NativeCallOperandsRetained — no argument is a pointer.
        unsafe { failing.invoke() };
        assert_eq!(failing.read_result::<i32>(), Ok(-1));
        assert_eq!(failing.errno, 9);

        // What the VM does between two calls can fail too.
        errno::set_errno(errno::Errno(2));

        // SAFETY: F11.PInvokeAbiAgreement — `call` describes a function that returns i32.
        let function = unsafe {
            std::mem::transmute::<extern "C" fn() -> i32, unsafe extern "C" fn()>(last_error)
        };
        let mut reading = call(function, &[], failing.errno);
        // SAFETY: F11.PInvokeAbiAgreement; F11.NativeCallOperandsRetained — there are no arguments.
        unsafe { reading.invoke() };
        assert_eq!(reading.read_result::<i32>(), Ok(9));
    }
}
