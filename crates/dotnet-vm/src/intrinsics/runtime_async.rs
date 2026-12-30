use crate::{
    StepResult,
    intrinsics::environment::redirect_to,
    stack::ops::{RuntimeAsyncOps, TypedStackOps, VmCallOps, VmLoaderOps},
};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_value::object::ObjectRef;

fn no_invocation(method: &str) -> StepResult {
    StepResult::internal_error(format!(
        "RuntimeAsync.{method}: the object holds no such invocation"
    ))
}

/// DotnetRs.RuntimeAsync::Resume<T>(object) and ResumeVoid(object). The call completes when
/// the resumed method's IL returns, with that method's result.
#[dotnet_intrinsic("static T DotnetRs.RuntimeAsync::Resume<T>(object)")]
#[dotnet_intrinsic("static void DotnetRs.RuntimeAsync::ResumeVoid(object)")]
pub fn intrinsic_runtime_async_resume<'gc, T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let frames = ctx.pop_obj();
    ctx.resume_async_frames(frames)
}

/// DotnetRs.RuntimeAsync::ResumeCallee(object). The call completes when the resumed method's IL
/// returns, with the caller that now has the result.
#[dotnet_intrinsic("static object DotnetRs.RuntimeAsync::ResumeCallee(object)")]
pub fn intrinsic_runtime_async_resume_callee<'gc, T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let frames = ctx.pop_obj();
    ctx.resume_async_callee(frames)
}

/// DotnetRs.RuntimeAsync::Suspend(Awaiting). The call completes when the detached frames are
/// resumed.
#[dotnet_intrinsic("static void DotnetRs.RuntimeAsync::Suspend(DotnetRs.Awaiting)")]
pub fn intrinsic_runtime_async_suspend<'gc, T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let awaiting = ctx.pop_obj();
    ctx.suspend_async_frames(awaiting)
}

/// The CoreLib method behind `RuntimeAsync.RestoreExecutionContext`. `ExecutionContext.Restore`
/// rejects null, which is how CoreLib stores the default context.
pub(crate) const RESTORE_EXECUTION_CONTEXT: (&str, &str) =
    ("System.Threading.ExecutionContext", "RestoreInternal");

/// DotnetRs.RuntimeAsync::RestoreExecutionContext(ExecutionContext). Runs CoreLib's own restore,
/// which calls the change handlers of `AsyncLocal` values.
#[dotnet_intrinsic(
    "static void DotnetRs.RuntimeAsync::RestoreExecutionContext(System.Threading.ExecutionContext)"
)]
pub fn intrinsic_runtime_async_restore_execution_context<
    'gc,
    T: TypedStackOps<'gc> + VmCallOps<'gc> + VmLoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let (type_name, method_name) = RESTORE_EXECUTION_CONTEXT;
    redirect_to(ctx, type_name, method_name, 1)
}

/// DotnetRs.RuntimeAsync::RestoreContextOf(object). Gives a caller about to continue its
/// `ExecutionContext` back, through CoreLib as above, unless the thread already has it or its flow
/// is suppressed.
#[dotnet_intrinsic("static void DotnetRs.RuntimeAsync::RestoreContextOf(object)")]
pub fn intrinsic_runtime_async_restore_context_of<
    'gc,
    T: TypedStackOps<'gc> + VmCallOps<'gc> + VmLoaderOps + RuntimeAsyncOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let ready = ctx.pop_obj();
    let Some(contexts) = ctx.contexts_of(ready) else {
        return no_invocation("RestoreContextOf");
    };
    if !ctx.must_restore(contexts.execution) {
        return StepResult::Continue;
    }
    ctx.push_obj(contexts.execution);
    let (type_name, method_name) = RESTORE_EXECUTION_CONTEXT;
    redirect_to(ctx, type_name, method_name, 1)
}

#[dotnet_intrinsic(
    "static System.Threading.ExecutionContext DotnetRs.RuntimeAsync::ExecutionContextOf(object)"
)]
pub fn intrinsic_runtime_async_execution_context_of<
    'gc,
    T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let ready = ctx.pop_obj();
    let Some(contexts) = ctx.contexts_of(ready) else {
        return no_invocation("ExecutionContextOf");
    };
    ctx.push_obj(contexts.execution);
    StepResult::Continue
}

/// DotnetRs.RuntimeAsync::CapturedContextOf(object). The caller's `SchedulerReturn` if it has one,
/// or else its `SynchronizationContext`; null if it can continue on any context.
#[dotnet_intrinsic("static object DotnetRs.RuntimeAsync::CapturedContextOf(object)")]
pub fn intrinsic_runtime_async_captured_context_of<
    'gc,
    T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let ready = ctx.pop_obj();
    let Some(context) = ctx.captured_context_of(ready) else {
        return no_invocation("CapturedContextOf");
    };
    ctx.push_obj(context);
    StepResult::Continue
}

/// DotnetRs.RuntimeAsync::ContinuesOnCapturedContext(object). False for a suspended method that
/// awaits its callee with `ConfigureAwait(false)`.
#[dotnet_intrinsic("static bool DotnetRs.RuntimeAsync::ContinuesOnCapturedContext(object)")]
pub fn intrinsic_runtime_async_continues_on_captured_context<
    'gc,
    T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let caller = ctx.pop_obj();
    let Some(captured) = ctx.continues_on_captured_context(caller) else {
        return no_invocation("ContinuesOnCapturedContext");
    };
    ctx.push_i32(i32::from(captured));
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static void DotnetRs.RuntimeAsync::SetSchedulerReturn(object, DotnetRs.SchedulerReturn)"
)]
pub fn intrinsic_runtime_async_set_scheduler_return<
    'gc,
    T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_obj();
    let caller = ctx.pop_obj();
    if ctx.set_scheduler_return(caller, value) {
        StepResult::Continue
    } else {
        no_invocation("SetSchedulerReturn")
    }
}

/// DotnetRs.RuntimeAsync::ExchangeExecutionContext(Thread, ExecutionContext). A write that no
/// `AsyncLocal` handler hears of.
#[dotnet_intrinsic(
    "static System.Threading.ExecutionContext DotnetRs.RuntimeAsync::ExchangeExecutionContext(System.Threading.Thread, System.Threading.ExecutionContext)"
)]
pub fn intrinsic_runtime_async_exchange_execution_context<
    'gc,
    T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let context = ctx.pop_obj();
    let thread = ctx.pop_obj();
    let previous = dotnet_vm_ops::vm_try!(ctx.exchange_execution_context(thread, context));
    ctx.push_obj(previous);
    StepResult::Continue
}

/// DotnetRs.RuntimeAsync::ThrowInto(object, Exception). Null if no caller has a handler that the
/// exception can reach.
#[dotnet_intrinsic("static object DotnetRs.RuntimeAsync::ThrowInto(object, System.Exception)")]
pub fn intrinsic_runtime_async_throw_into<'gc, T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let exception = ctx.pop_obj();
    let caller = ctx.pop_obj();
    let ready = dotnet_vm_ops::vm_try!(ctx.throw_into_caller(caller, exception));
    ctx.push_obj(ready);
    StepResult::Continue
}

#[dotnet_intrinsic("static object DotnetRs.RuntimeAsync::CallerOf(object)")]
pub fn intrinsic_runtime_async_caller_of<'gc, T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let invocation = ctx.pop_obj();
    match ctx.caller_of(invocation) {
        Some(caller) => {
            ctx.push_obj(caller);
            StepResult::Continue
        }
        None => no_invocation("CallerOf"),
    }
}

#[dotnet_intrinsic("static DotnetRs.Awaiting DotnetRs.RuntimeAsync::AwaitingOf(object)")]
pub fn intrinsic_runtime_async_awaiting_of<'gc, T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let suspended = ctx.pop_obj();
    match ctx.awaiting_of(suspended) {
        Some(awaiting) => {
            ctx.push_obj(awaiting);
            StepResult::Continue
        }
        None => no_invocation("AwaitingOf"),
    }
}

/// DotnetRs.RuntimeAsync::SimpleAwaitingOf(object). Null if a suspended method awaits the innermost
/// one or the flow of the thread's `ExecutionContext` is suppressed.
#[dotnet_intrinsic("static DotnetRs.Awaiting DotnetRs.RuntimeAsync::SimpleAwaitingOf(object)")]
pub fn intrinsic_runtime_async_simple_awaiting_of<
    'gc,
    T: TypedStackOps<'gc> + RuntimeAsyncOps<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let suspended = ctx.pop_obj();
    let (Some(caller), Some(awaiting)) = (ctx.caller_of(suspended), ctx.awaiting_of(suspended))
    else {
        return no_invocation("SimpleAwaitingOf");
    };
    let simple = caller.0.is_none() && !ctx.is_flow_suppressed();
    ctx.push_obj(if simple { awaiting } else { ObjectRef(None) });
    StepResult::Continue
}
