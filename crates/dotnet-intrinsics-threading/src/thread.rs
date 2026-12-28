use crate::ThreadingIntrinsicHost;
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_value::StackValue;
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::effects::{
    NativeInvocation, NativeOperandView, NativeResult, NativeSelection, VmEffects,
};
use std::time::{Duration, Instant};

const PROCESSOR_ID_FALLBACK: i32 = 0;

/// What every constructor calls once it has stored the delegate, its argument type and the stack
/// size, which the VM does not use: a guest frame takes no native stack.
#[dotnet_intrinsic("void System.Threading.Thread::Initialize()")]
pub fn intrinsic_thread_initialize<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let thread = ctx.pop_obj();
    ctx.threading_initialize_thread(thread)
}

/// What every Start and UnsafeStart overload calls once it has stored the argument and captured
/// the ExecutionContext.
#[dotnet_intrinsic("void System.Threading.Thread::StartCore()")]
pub fn intrinsic_thread_start_core<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let thread = ctx.pop_obj();
    ctx.threading_start_managed_thread(thread)
}

#[dotnet_intrinsic("System.Threading.ThreadState System.Threading.Thread::get_ThreadState()")]
pub fn intrinsic_thread_get_state<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let thread = ctx.pop_obj();
    ctx.threading_state(thread)
}

#[dotnet_intrinsic("void System.Threading.Thread::Interrupt()")]
pub fn intrinsic_thread_interrupt<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let thread = ctx.pop_obj();
    ctx.threading_interrupt(thread)
}

/// The getter is CoreLib's: it reads the field this sets.
#[dotnet_intrinsic("void System.Threading.Thread::set_Priority(System.Threading.ThreadPriority)")]
pub fn intrinsic_thread_set_priority<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let priority = ctx.pop_i32();
    let thread = ctx.pop_obj();
    ctx.threading_set_priority(thread, priority)
}

#[dotnet_intrinsic("int System.Threading.Thread::get_ManagedThreadId()")]
pub fn intrinsic_thread_managed_id<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let thread = ctx.pop_obj();
    ctx.threading_managed_id(thread)
}

#[dotnet_intrinsic("bool System.Threading.Thread::get_IsBackground()")]
pub fn intrinsic_thread_get_background<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let thread = ctx.pop_obj();
    ctx.threading_background(thread, None)
}

#[dotnet_intrinsic("void System.Threading.Thread::set_IsBackground(bool)")]
pub fn intrinsic_thread_set_background<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_i32() != 0;
    let thread = ctx.pop_obj();
    ctx.threading_background(thread, Some(value))
}

/// CoreLib stores the name on the managed Thread object; only its optional OS notification is absent.
#[dotnet_intrinsic("void System.Threading.Thread::ThreadNameChanged(string)")]
pub fn intrinsic_thread_name_changed<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _name = ctx.pop_obj();
    let _thread = ctx.pop_obj();
    StepResult::Continue
}

/// System.Threading.Thread::Join()
#[dotnet_intrinsic("void System.Threading.Thread::Join()")]
pub async fn thread_join(fx: VmEffects) -> NativeResult {
    join_effect(fx, false).await
}

#[dotnet_intrinsic("bool System.Threading.Thread::Join(int)", select = sleep_select)]
pub async fn thread_join_timeout(fx: VmEffects) -> NativeResult {
    join_effect(fx, true).await
}

async fn join_effect(mut fx: VmEffects, timed: bool) -> NativeResult {
    let timeout = if timed {
        fx.invocation().start as u32 as i32
    } else {
        -1
    };
    let deadline = (timeout >= 0).then(|| Instant::now() + Duration::from_millis(timeout as u64));
    let (_receiver, completion) = {
        let mut vm = fx.vm().await?;
        let (receiver, _, _) = vm.prepare_monitor(timed, false)?;
        if timeout < -1 {
            return Err(vm.exception(
                "System.ArgumentOutOfRangeException",
                "The timeout must be greater than or equal to -1.",
            )?);
        }
        if vm.is_null(&receiver)? {
            return Err(vm.exception("System.NullReferenceException", dotnet_vm_ops::NULL_REF_MSG)?);
        }
        let completion = vm.with(|region| region.thread_join(&receiver))??;
        match completion {
            dotnet_vm_ops::effects::NativeThreadJoin::Unstarted => {
                return Err(vm.exception(
                    "System.Threading.ThreadStateException",
                    "Thread has not been started.",
                )?);
            }
            dotnet_vm_ops::effects::NativeThreadJoin::Waiting(completion) => (receiver, completion),
        }
    };
    let outcome = fx.join_thread(completion, deadline).await?;
    let mut vm = fx.vm().await?;
    if let Some(Err(message)) = &outcome {
        return Err(vm.exception("System.InvalidOperationException", message)?);
    }
    if timed {
        vm.push_bool(outcome.is_some())?;
    }
    Ok(())
}

/// The worker registry owns native handles independently of the managed Thread object.
#[dotnet_intrinsic("void System.Threading.Thread::InternalFinalize()")]
pub fn intrinsic_thread_internal_finalize<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _ = ctx.pop_obj();
    StepResult::Continue
}

pub fn sleep_select<'gc, T: ThreadingIntrinsicHost<'gc>>(
    _ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    method: &MethodDescription,
    _generics: &GenericLookup,
) -> NativeSelection {
    match operands.peek_at(0) {
        StackValue::Int32(ms) => NativeSelection::Async(NativeInvocation {
            start: ms as u32 as usize,
            length: 0,
            parameter_count: method.signature().parameters.len(),
        }),
        _ => NativeSelection::Reject(
            dotnet_types::error::ExecutionError::InternalError(
                "Sleep timeout is not an int32".into(),
            )
            .into(),
        ),
    }
}

#[dotnet_intrinsic("static void System.Threading.Thread::Sleep(int)", select = sleep_select)]
pub async fn thread_sleep(mut fx: VmEffects) -> NativeResult {
    let ms = fx.invocation().start as u32 as i32;
    let deadline = (ms > 0).then(|| Instant::now() + Duration::from_millis(ms as u64));
    let mut vm = fx.vm().await?;
    vm.discard_scalars(1)?;
    if ms < -1 {
        return Err(vm.exception(
            "System.ArgumentOutOfRangeException",
            "The timeout must be greater than or equal to -1.",
        )?);
    }
    drop(vm);
    if ms == 0 {
        std::thread::yield_now();
        fx.yield_now().await?;
        // Even a zero sleep receives a pending interrupt.
        fx.sleep_until(Some(Instant::now())).await
    } else {
        fx.sleep_until(deadline).await
    }
}

#[dotnet_intrinsic("static bool System.Threading.Thread::Yield()")]
pub async fn thread_yield(mut fx: VmEffects) -> NativeResult {
    std::thread::yield_now();
    fx.yield_now().await?;
    fx.vm().await?.push_bool(true)
}

pub fn spin_select<'gc, T: ThreadingIntrinsicHost<'gc>>(
    _ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    method: &MethodDescription,
    _generics: &GenericLookup,
) -> NativeSelection {
    match operands.peek_at(0) {
        StackValue::Int32(count) => NativeSelection::Async(NativeInvocation {
            start: usize::from(count > 0),
            length: 0,
            parameter_count: method.signature().parameters.len(),
        }),
        _ => NativeSelection::Reject(
            dotnet_types::error::ExecutionError::InternalError(
                "SpinWait count is not an int32".into(),
            )
            .into(),
        ),
    }
}

#[dotnet_intrinsic("static void System.Threading.Thread::SpinWait(int)", select = spin_select)]
pub async fn thread_spin_wait(mut fx: VmEffects) -> NativeResult {
    let positive = fx.invocation().start != 0;
    fx.vm().await?.discard_scalars(1)?;
    if positive {
        std::thread::yield_now();
        fx.yield_now().await?;
    }
    Ok(())
}

/// System.Threading.Thread::get_CurrentThread()
///
#[dotnet_intrinsic("static System.Threading.Thread System.Threading.Thread::get_CurrentThread()")]
pub fn intrinsic_thread_get_current_thread<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    ctx.threading_current_thread(method.parent)
}

/// System.Threading.Thread::GetCurrentProcessorNumber()
/// System.Threading.Thread::GetCurrentProcessorId()
///
/// These APIs are used by pool partitioning heuristics (e.g., ArrayPool in
/// System.Text.Json dispose paths). Returning a stable fallback keeps managed
/// execution deterministic without requiring native `libSystem.Native` entrypoints.
#[dotnet_intrinsic("static int System.Threading.Thread::GetCurrentProcessorNumber()")]
#[dotnet_intrinsic("static int System.Threading.Thread::GetCurrentProcessorId()")]
pub fn intrinsic_thread_get_current_processor_fallback<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    ctx.push_i32(PROCESSOR_ID_FALLBACK);
    StepResult::Continue
}

/// CoreLib task waits notify the pool before blocking. No compensation worker is available.
#[dotnet_intrinsic("static bool System.Threading.ThreadPool::NotifyThreadBlocked()")]
pub fn intrinsic_threadpool_notify_thread_blocked<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    ctx.push_i32(0);
    StepResult::Continue
}

#[dotnet_intrinsic("static void System.Threading.ThreadPool::NotifyThreadUnblocked()")]
pub fn intrinsic_threadpool_notify_thread_unblocked<'gc, T: ThreadingIntrinsicHost<'gc>>(
    _ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    StepResult::Continue
}
