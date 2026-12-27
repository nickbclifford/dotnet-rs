use crate::ThreadingIntrinsicHost;
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{error::ExecutionError, generics::GenericLookup, members::MethodDescription};
use dotnet_value::StackValue;
use dotnet_vm_ops::effects::{
    NativeCall, NativeFailure, NativeInvocation, NativeOperandView, NativeResult, NativeSelection,
    NativeValue, NativeWaitTarget, RootedValue, VmAccess, VmEffects, WaitObjectSpec, WaitSignal,
    WaitSignalError,
};
use std::time::{Duration, Instant};

fn reject() -> NativeSelection {
    NativeSelection::Reject(ExecutionError::InternalError("invalid event operands".into()).into())
}

pub fn create_select<'gc, T: ThreadingIntrinsicHost<'gc>>(
    _: &T,
    operands: NativeOperandView<'_, 'gc>,
    method: &MethodDescription,
    _: &GenericLookup,
) -> NativeSelection {
    match (operands.peek_at(1), operands.peek_at(0)) {
        (StackValue::Int32(initial), StackValue::Int32(mode)) => {
            NativeSelection::Async(NativeInvocation {
                start: initial as u32 as usize,
                length: mode as u32 as usize,
                parameter_count: method.signature().parameters.len(),
            })
        }
        _ => reject(),
    }
}

fn call(method: MethodDescription, arguments: Vec<RootedValue>) -> NativeCall {
    NativeCall {
        method,
        generics: GenericLookup::default(),
        arguments,
    }
}

#[dotnet_intrinsic("void System.Threading.EventWaitHandle::CreateEventCore(bool, valuetype System.Threading.EventResetMode)", select = create_select)]
pub async fn create_event(mut fx: VmEffects) -> NativeResult {
    let initial = fx.invocation().start != 0;
    let mode = fx.invocation().length as u32 as i32;
    let (receiver, handle, id, zero, methods) = {
        let mut vm = fx.vm().await?;
        vm.discard_scalars(2)?;
        let receiver = vm.pop_object()?;
        if !(0..=1).contains(&mode) {
            return Err(vm.exception("System.ArgumentException", "Invalid event reset mode.")?);
        }
        let (handle, id, zero, methods) = vm.with(|region| {
            let methods = region.event_methods()?;
            let (handle, id) = region.event_create(mode == 1, initial)?;
            let zero = region.root(StackValue::Int32(0))?;
            Ok::<_, dotnet_types::error::VmError>((handle, id, zero, methods))
        })??;
        (receiver, handle, id, zero, methods)
    };
    fx.call(call(methods.constructor, vec![handle.clone(), id, zero]))
        .await?;
    fx.call(call(methods.setter, vec![receiver, handle]))
        .await?;
    Ok(())
}

async fn update_event(mut fx: VmEffects, instance: bool, set: bool) -> NativeResult {
    let (receiver, methods) = {
        let mut vm = fx.vm().await?;
        let object = vm.pop_object()?;
        let methods = vm.with(|region| region.event_methods())??;
        (object, methods)
    };
    let handle = if instance {
        match fx.call(call(methods.getter, vec![receiver])).await? {
            NativeValue::Value(value) => value,
            NativeValue::Void => {
                return Err(dotnet_vm_ops::effects::NativeFailure::Host(
                    ExecutionError::InternalError("event handle getter returned void".into())
                        .into(),
                ));
            }
        }
    } else {
        receiver
    };
    let closed = match fx
        .call(call(methods.is_closed, vec![handle.clone()]))
        .await?
    {
        NativeValue::Value(value) => {
            fx.vm().await?.with(|region| match region.fetch(&value)? {
                StackValue::Int32(value) => Ok::<_, dotnet_types::error::VmError>(value != 0),
                _ => Err(
                    ExecutionError::InternalError("invalid SafeHandle closed state".into()).into(),
                ),
            })??
        }
        NativeValue::Void => {
            return Err(dotnet_vm_ops::effects::NativeFailure::Host(
                ExecutionError::InternalError("SafeHandle state returned void".into()).into(),
            ));
        }
    };
    if closed {
        return Err(fx.vm().await?.exception(
            "System.ObjectDisposedException",
            "Cannot access a disposed object.",
        )?);
    }
    let id = match fx.call(call(methods.get_handle, vec![handle])).await? {
        NativeValue::Value(value) => {
            fx.vm().await?.with(|region| match region.fetch(&value)? {
                StackValue::NativeInt(value) => Ok::<_, dotnet_types::error::VmError>(value),
                _ => Err(ExecutionError::InternalError("invalid SafeHandle value".into()).into()),
            })??
        }
        NativeValue::Void => {
            return Err(dotnet_vm_ops::effects::NativeFailure::Host(
                ExecutionError::InternalError("SafeHandle value returned void".into()).into(),
            ));
        }
    };
    let mut vm = fx.vm().await?;
    vm.with(|region| region.event_update(id, set))??;
    vm.push_bool(true)?;
    Ok(())
}

#[dotnet_intrinsic("bool System.Threading.EventWaitHandle::Set()")]
pub async fn event_set(fx: VmEffects) -> NativeResult {
    update_event(fx, true, true).await
}
#[dotnet_intrinsic("bool System.Threading.EventWaitHandle::Reset()")]
pub async fn event_reset(fx: VmEffects) -> NativeResult {
    update_event(fx, true, false).await
}
#[dotnet_intrinsic(
    "static bool System.Threading.EventWaitHandle::Set(Microsoft.Win32.SafeHandles.SafeWaitHandle)"
)]
pub async fn event_set_safe(fx: VmEffects) -> NativeResult {
    update_event(fx, false, true).await
}

pub fn wait_select<'gc, T: ThreadingIntrinsicHost<'gc>>(
    _: &T,
    operands: NativeOperandView<'_, 'gc>,
    method: &MethodDescription,
    _: &GenericLookup,
) -> NativeSelection {
    match (
        operands.peek_at(2),
        operands.peek_at(1),
        operands.peek_at(0),
    ) {
        (StackValue::NativeInt(id), StackValue::Int32(timeout), StackValue::Int32(_)) => {
            NativeSelection::Async(NativeInvocation {
                start: id as usize,
                length: timeout as u32 as usize,
                parameter_count: method.signature().parameters.len(),
            })
        }
        _ => reject(),
    }
}

#[dotnet_intrinsic("static int System.Threading.WaitHandle::WaitOneCore(nint, int, bool)", select = wait_select)]
pub async fn wait_one(mut fx: VmEffects) -> NativeResult {
    let id = fx.invocation().start as isize;
    let timeout = fx.invocation().length as u32 as i32;
    fx.vm().await?.discard_scalars(3)?;
    let signaled = fx.event_wait(id, deadline(timeout)).await?;
    fx.vm()
        .await?
        .with(|region| region.push_int(if signaled { 0 } else { 258 }))??;
    Ok(())
}

/// `WaitHandle.WaitTimeout`.
const WAIT_TIMEOUT: i32 = 258;

fn deadline(timeout: i32) -> Option<Instant> {
    (timeout >= 0).then(|| Instant::now() + Duration::from_millis(timeout as u64))
}

fn invalid_handle() -> NativeFailure {
    NativeFailure::Host(ExecutionError::InternalError("unsupported wait handle".into()).into())
}

// CoreLib validates the handle count, null entries and duplicates for wait-any above this
// method; a wait-all over one object twice is rejected here as the native wait rejects it.
#[dotnet_intrinsic(
    "static int System.Threading.WaitHandle::WaitMultipleIgnoringSyncContextCore(System.ReadOnlySpan<nint>, bool, int)"
)]
pub async fn wait_multiple(mut fx: VmEffects) -> NativeResult {
    let (handles, all, timeout) = {
        let mut vm = fx.vm().await?;
        let timeout = vm.pop_int()?;
        let all = vm.pop_int()? != 0;
        let handles = vm.with(|region| region.pop_native_int_span())??;
        if all {
            let mut sorted = handles.clone();
            sorted.sort_unstable();
            if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(vm.exception(
                    "System.DuplicateWaitObjectException",
                    "Duplicate objects in argument.",
                )?);
            }
        }
        (handles, all, timeout)
    };
    let target = if all {
        NativeWaitTarget::All(handles)
    } else {
        NativeWaitTarget::Any(handles)
    };
    let acquired = fx.wait_objects(target, deadline(timeout)).await?;
    let status = acquired.map_or(WAIT_TIMEOUT, |index| index as i32);
    fx.vm().await?.with(|region| region.push_int(status))??;
    Ok(())
}

fn signal_failure(vm: &mut VmAccess<'_>, error: WaitSignalError) -> NativeFailure {
    let exception = match error {
        WaitSignalError::WrongKind => return invalid_handle(),
        WaitSignalError::NotOwner => vm.exception(
            "System.ApplicationException",
            "Object synchronization method was called from an unsynchronized block of code.",
        ),
        WaitSignalError::SemaphoreFull => vm.exception(
            "System.InvalidOperationException",
            "The WaitHandle cannot be signaled because it would exceed its maximum count.",
        ),
    };
    exception.unwrap_or_else(NativeFailure::Host)
}

#[dotnet_intrinsic("static int System.Threading.WaitHandle::SignalAndWaitCore(nint, nint, int)")]
pub async fn signal_and_wait(mut fx: VmEffects) -> NativeResult {
    let (wait_on, timeout) = {
        let mut vm = fx.vm().await?;
        let timeout = vm.pop_int()?;
        let wait_on = vm.pop_native_int()?;
        let to_signal = vm.pop_native_int()?;
        let signaled =
            vm.with(|region| region.wait_object_signal(to_signal, WaitSignal::ForSignalAndWait))??;
        match signaled {
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(signal_failure(&mut vm, error)),
            None => return Err(invalid_handle()),
        }
        (wait_on, timeout)
    };
    let signaled = fx.event_wait(wait_on, deadline(timeout)).await?;
    fx.vm()
        .await?
        .with(|region| region.push_int(if signaled { 0 } else { WAIT_TIMEOUT }))??;
    Ok(())
}

// The support library's Mutex and Semaphore own argument validation and exception types; these
// natives only create and signal the VM object behind the handle.

#[dotnet_intrinsic("static nint DotnetRs.WaitObjects::CreateMutex(bool)")]
pub async fn create_mutex(mut fx: VmEffects) -> NativeResult {
    let mut vm = fx.vm().await?;
    let owned = vm.pop_int()? != 0;
    let id = vm.with(|region| region.wait_object_create(WaitObjectSpec::Mutex { owned }))??;
    vm.with(|region| region.push_native_int(id))??;
    Ok(())
}

#[dotnet_intrinsic("static nint DotnetRs.WaitObjects::CreateSemaphore(int, int)")]
pub async fn create_semaphore(mut fx: VmEffects) -> NativeResult {
    let mut vm = fx.vm().await?;
    let maximum = vm.pop_int()?;
    let initial = vm.pop_int()?;
    let id = vm.with(|region| {
        region.wait_object_create(WaitObjectSpec::Semaphore { initial, maximum })
    })??;
    vm.with(|region| region.push_native_int(id))??;
    Ok(())
}

/// Returns whether the calling thread owned the mutex.
#[dotnet_intrinsic("static bool DotnetRs.WaitObjects::ReleaseMutex(nint)")]
pub async fn release_mutex(mut fx: VmEffects) -> NativeResult {
    let mut vm = fx.vm().await?;
    let id = vm.pop_native_int()?;
    match vm.with(|region| region.wait_object_signal(id, WaitSignal::ReleaseMutex))?? {
        Some(Ok(_)) => vm.push_bool(true),
        Some(Err(WaitSignalError::NotOwner)) => vm.push_bool(false),
        _ => Err(invalid_handle()),
    }
}

/// Returns the previous count, or -1 when the release would exceed the maximum.
#[dotnet_intrinsic("static int DotnetRs.WaitObjects::ReleaseSemaphore(nint, int)")]
pub async fn release_semaphore(mut fx: VmEffects) -> NativeResult {
    let mut vm = fx.vm().await?;
    let count = vm.pop_int()?;
    let id = vm.pop_native_int()?;
    let previous = match vm
        .with(|region| region.wait_object_signal(id, WaitSignal::ReleaseSemaphore(count)))??
    {
        Some(Ok(previous)) => previous,
        Some(Err(WaitSignalError::SemaphoreFull)) => -1,
        _ => return Err(invalid_handle()),
    };
    vm.with(|region| region.push_int(previous))??;
    Ok(())
}
