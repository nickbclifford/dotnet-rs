//! What `System.Diagnostics.StackTrace`, `StackFrame` and `System.Exception` read of the VM's
//! frames.

use crate::{
    StepResult,
    stack::ops::{StringStackOps, TypedStackOps, VesOps},
};
use dotnet_exceptions::trace::{
    ExceptionTrace, TraceFrame, capture_callers, new_record_object, trace_object,
};
use dotnet_intrinsics_reflection::{ReflectionIntrinsicHost, common::get_runtime_method_obj};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    WellKnown,
    error::{ExecutionError, VmError},
    generics::GenericLookup,
    members::MethodDescription,
};
use dotnet_value::{StackValue, object::ObjectRef};
use std::sync::Arc;

/// The record of a `DotnetRs.StackFrames` object.
struct CapturedFrames(Vec<TraceFrame>);

/// `System.Diagnostics.StackFrame.OFFSET_UNKNOWN`.
const OFFSET_UNKNOWN: i32 = -1;

fn frame_at(frames: ObjectRef<'_>, index: i32) -> Result<TraceFrame, VmError> {
    frames
        .opaque_record::<CapturedFrames>()
        .and_then(|frames| frames.0.get(usize::try_from(index).ok()?).cloned())
        .ok_or_else(|| ExecutionError::InternalError("invalid stack frame index".into()).into())
}

fn il_offset(frame: &TraceFrame) -> Option<i32> {
    // A body the VM built itself has no offsets.
    let offsets = frame.method.body()?.decoded_offsets.as_ref()?;
    i32::try_from(offsets.get(frame.instruction?)?).ok()
}

/// Replaces the top `arguments` operands with the reflection object for the method's definition,
/// with its own type parameters in place of any arguments it was running with.
fn return_method<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: &MethodDescription,
    arguments: usize,
) -> StepResult {
    let definition = MethodDescription::new(
        method.parent,
        GenericLookup::default(),
        method.method_member_index,
    );
    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.reflection_push_canonical_on_miss(
        dotnet_vm_ops::effects::CanonicalKey::Method(definition.clone(), GenericLookup::default()),
        arguments,
    ) {
        return step;
    }
    for _ in 0..arguments {
        ctx.pop();
    }
    let object = get_runtime_method_obj(ctx, definition, GenericLookup::default());
    ctx.push_obj(object);
    StepResult::Continue
}

#[dotnet_intrinsic("static object DotnetRs.StackFrames::OfCaller()")]
pub fn stack_frames_of_caller<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let frames = new_record_object(ctx, gc, Arc::new(CapturedFrames(capture_callers(ctx))));
    ctx.push_obj(frames);
    StepResult::Continue
}

#[dotnet_intrinsic("static object DotnetRs.StackFrames::OfException(System.Exception)")]
pub fn stack_frames_of_exception<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let exception = ctx.pop_obj();
    let exception_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Exception));
    let frames = match ExceptionTrace::of(exception, exception_type) {
        Some(trace) => {
            let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
            new_record_object(ctx, gc, Arc::new(CapturedFrames(trace.frames())))
        }
        None => ObjectRef(None),
    };
    ctx.push_obj(frames);
    StepResult::Continue
}

#[dotnet_intrinsic("static int DotnetRs.StackFrames::Count(object)")]
pub fn stack_frames_count<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let Some(frames) = ctx.pop_obj().opaque_record::<CapturedFrames>() else {
        return StepResult::internal_error("not a stack frame capture");
    };
    ctx.push_i32(frames.0.len() as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("static System.Reflection.MethodBase DotnetRs.StackFrames::Method(object, int)")]
pub fn stack_frames_method<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let (StackValue::ObjectRef(frames), StackValue::Int32(index)) =
        (ctx.peek_stack_at(1), ctx.peek_stack_at(0))
    else {
        return StepResult::internal_error("invalid stack frame arguments");
    };
    let frame = dotnet_vm_ops::vm_try!(frame_at(frames, index));
    return_method(ctx, &frame.method, 2)
}

#[dotnet_intrinsic("static int DotnetRs.StackFrames::ILOffset(object, int)")]
pub fn stack_frames_il_offset<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let index = ctx.pop_i32();
    let frames = ctx.pop_obj();
    let frame = dotnet_vm_ops::vm_try!(frame_at(frames, index));
    ctx.push_i32(il_offset(&frame).unwrap_or(OFFSET_UNKNOWN));
    StepResult::Continue
}

#[dotnet_intrinsic("static bool DotnetRs.StackFrames::EndsCapturedTrace(object, int)")]
pub fn stack_frames_ends_captured_trace<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let index = ctx.pop_i32();
    let frames = ctx.pop_obj();
    let frame = dotnet_vm_ops::vm_try!(frame_at(frames, index));
    ctx.push_i32(i32::from(frame.ends_captured_trace));
    StepResult::Continue
}

#[dotnet_intrinsic("static int DotnetRs.StackFrames::MethodToken(object, int)")]
pub fn stack_frames_method_token<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    const FIRST_METHOD_DEF: i32 = 0x0600_0001;
    let index = ctx.pop_i32();
    let frames = ctx.pop_obj();
    let method = dotnet_vm_ops::vm_try!(frame_at(frames, index)).method;
    let row = method
        .resolution()
        .raw_method_row(method.parent.index, method.method_member_index);
    ctx.push_i32(row.map_or(0, |row| FIRST_METHOD_DEF + row as i32));
    StepResult::Continue
}

#[dotnet_intrinsic("static string DotnetRs.StackFrames::AssemblyPath(object, int)")]
pub fn stack_frames_assembly_path<'gc, T: StringStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let index = ctx.pop_i32();
    let frames = ctx.pop_obj();
    let method = dotnet_vm_ops::vm_try!(frame_at(frames, index)).method;
    match method.resolution().image_path() {
        Some(path) => ctx.push_string(path.to_string_lossy().as_ref().into()),
        None => ctx.push_obj(ObjectRef(None)),
    }
    StepResult::Continue
}

/// What `Exception.TargetSite` reads when it has no cached value.
#[dotnet_intrinsic(
    "System.Reflection.MethodBase System.Exception::GetExceptionMethodFromStackTrace()"
)]
pub fn exception_method_from_stack_trace<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let StackValue::ObjectRef(exception) = ctx.peek_stack_at(0) else {
        return StepResult::internal_error("invalid exception receiver");
    };
    let exception_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Exception));
    let thrower = ExceptionTrace::of(exception, exception_type)
        .and_then(|trace| trace.frames().into_iter().next());
    match thrower {
        Some(frame) => return_method(ctx, &frame.method, 1),
        None => {
            ctx.pop();
            ctx.push_obj(ObjectRef(None));
            StepResult::Continue
        }
    }
}

/// What `ExceptionDispatchInfo.Capture` keeps. A later throw of the exception leaves the captured
/// copy as it is.
#[dotnet_intrinsic("System.Exception/DispatchState System.Exception::CaptureDispatchState()")]
pub fn exception_capture_dispatch_state<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let exception = ctx.pop_obj();
    let exception_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Exception));
    let state_type =
        dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::ExceptionDispatchState));
    let state = dotnet_vm_ops::vm_try!(ctx.new_object(state_type));

    let trace = match ExceptionTrace::of(exception, exception_type).as_deref() {
        Some(growing @ ExceptionTrace::Growing(_)) => {
            let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
            let captured = Arc::new(ExceptionTrace::Captured(growing.frames()));
            Some(new_record_object(ctx, gc, captured))
        }
        Some(ExceptionTrace::Captured(_)) => trace_object(exception, exception_type),
        None => None,
    };
    let remote_trace = exception.as_object(|object| {
        object
            .instance_storage
            .field::<ObjectRef<'gc>>(exception_type, "_remoteStackTraceString")
            .map(|field| {
                // SAFETY: F1.GcHandleRooted — the live exception's traced field retains the
                // remote trace for this mutation.
                unsafe { field.read_reference() }
            })
    });
    for (name, value) in [("StackTrace", trace), ("RemoteStackTrace", remote_trace)] {
        if let (Some(value), Some(field)) = (
            value,
            state
                .instance_storage
                .field::<ObjectRef<'gc>>(state_type, name),
        ) {
            // SAFETY: F1.GcHandleRooted — both traces are live in this mutation and the
            // new dispatch state will trace them when placed on the evaluation stack.
            unsafe { field.write_reference(value) };
        }
    }
    ctx.push_value_type(state);
    StepResult::Continue
}
