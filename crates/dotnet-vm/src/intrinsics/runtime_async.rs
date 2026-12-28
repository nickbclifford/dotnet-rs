use crate::{
    StepResult,
    stack::ops::{TypedStackOps, VmCallOps},
};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};

/// DotnetRs.RuntimeAsync::Resume<T>(object) and ResumeVoid(object). The call completes when
/// the resumed method's IL returns, with that method's result.
#[dotnet_intrinsic("static T DotnetRs.RuntimeAsync::Resume<T>(object)")]
#[dotnet_intrinsic("static void DotnetRs.RuntimeAsync::ResumeVoid(object)")]
pub fn intrinsic_runtime_async_resume<'gc, T: TypedStackOps<'gc> + VmCallOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let frames = ctx.pop_obj();
    ctx.resume_async_frames(frames)
}

/// DotnetRs.RuntimeAsync::Suspend(Awaiting). The call completes when the detached frames are
/// resumed.
#[dotnet_intrinsic("static void DotnetRs.RuntimeAsync::Suspend(DotnetRs.Awaiting)")]
pub fn intrinsic_runtime_async_suspend<'gc, T: TypedStackOps<'gc> + VmCallOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let awaiting = ctx.pop_obj();
    ctx.suspend_async_frames(awaiting)
}

#[dotnet_intrinsic("static DotnetRs.Awaiting DotnetRs.RuntimeAsync::AwaitingOf(object)")]
pub fn intrinsic_runtime_async_awaiting_of<'gc, T: TypedStackOps<'gc> + VmCallOps<'gc>>(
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
        None => StepResult::internal_error(
            "RuntimeAsync.AwaitingOf: the object holds no suspended invocation",
        ),
    }
}
