//! The frames an exception has passed through.
//!
//! CoreLib's `Exception._stackTrace` holds an object the runtime owns: `new StackTrace(exception)`
//! and `Exception.TargetSite` read it, and its presence is how CoreLib tells that an exception was
//! thrown. Here that object is a [`HeapStorage::Opaque`] whose record is an [`ExceptionTrace`].

use dotnet_types::{
    TypeDescription, WellKnown, error::MemoryAccessError, members::MethodDescription,
};
use dotnet_utils::gc::GCHandle;
use dotnet_value::object::{HeapStorage, ObjectRef, OpaqueState};
use dotnet_vm_data::FrameAddress;
use dotnet_vm_ops::ops::{ExceptionContext, MemoryOps, VesInternals};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// One method in a stack trace.
#[derive(Clone)]
pub struct TraceFrame {
    pub method: MethodDescription,
    /// The index of the instruction the frame was executing. `None` for a method the VM
    /// implements.
    pub instruction: Option<usize>,
    /// The frames up to this one come from an earlier throw, which `ExceptionDispatchInfo`
    /// carried to where the later frames begin.
    pub ends_captured_trace: bool,
}

impl TraceFrame {
    pub fn new(method: MethodDescription, instruction: Option<usize>) -> Self {
        Self {
            method,
            instruction,
            ends_captured_trace: false,
        }
    }
}

/// The record behind `Exception._stackTrace`.
pub enum ExceptionTrace {
    /// The exception's own trace. The handler search appends each frame it examines.
    Growing(Mutex<GrowingTrace>),
    /// A copy that `Exception.CaptureDispatchState` made. `RestoreDispatchState` puts it back on
    /// the exception, and the throw that follows continues from it.
    Captured(Vec<TraceFrame>),
}

#[derive(Default)]
pub struct GrowingTrace {
    frames: Vec<TraceFrame>,
    /// The activation the last frame describes. A search that starts again in it, after `throw;`
    /// or a filter, must not record it twice.
    last: Option<FrameAddress>,
}

/// The trace is only ever appended to, so one left by a panicking thread is still whole. The
/// record of an opaque object is `Sync` in every build, which `dotnet_utils`' mutex is not.
fn lock(trace: &Mutex<GrowingTrace>) -> MutexGuard<'_, GrowingTrace> {
    trace.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ExceptionTrace {
    /// The frames recorded so far, innermost first.
    pub fn frames(&self) -> Vec<TraceFrame> {
        match self {
            Self::Growing(trace) => lock(trace).frames.clone(),
            Self::Captured(frames) => frames.clone(),
        }
    }

    /// The trace of `exception`, or `None` if it was never thrown.
    pub fn of<'gc>(
        exception: ObjectRef<'gc>,
        exception_type: TypeDescription,
    ) -> Option<Arc<ExceptionTrace>> {
        trace_object(exception, exception_type)?.opaque_record()
    }
}

/// Allocates an object that holds `record`.
pub fn new_record_object<'gc, C: MemoryOps<'gc> + ?Sized>(
    ctx: &C,
    gc: GCHandle<'gc>,
    record: Arc<dyn std::any::Any + Send + Sync>,
) -> ObjectRef<'gc> {
    let object = ObjectRef::new(
        gc,
        HeapStorage::Opaque(Some(Box::new(OpaqueState {
            values: Vec::new(),
            record,
        }))),
    );
    ctx.register_new_object(&object);
    object
}

/// The value of `exception._stackTrace`.
pub fn trace_object<'gc>(
    exception: ObjectRef<'gc>,
    exception_type: TypeDescription,
) -> Option<ObjectRef<'gc>> {
    let object = exception.as_object(|object| {
        object
            .instance_storage
            .field::<ObjectRef<'gc>>(exception_type, "_stackTrace")
            .map(|field| {
                // SAFETY: F1.GcHandleRooted — the live exception retains its trace object
                // through this field in the current mutation.
                unsafe { field.read_reference() }
            })
    })?;
    object.0.is_some().then_some(object)
}

/// Gives `exception` the trace its search will extend: the one it has if this throw `continues`
/// an earlier one, the captured one if `ExceptionDispatchInfo` restored it, or else a new one.
pub(crate) fn begin<'gc>(
    ctx: &mut dyn ExceptionContext<'gc>,
    gc: GCHandle<'gc>,
    exception: ObjectRef<'gc>,
    exception_type: TypeDescription,
    continues: bool,
) -> Result<(), MemoryAccessError> {
    let trace = match ExceptionTrace::of(exception, exception_type).as_deref() {
        Some(ExceptionTrace::Growing(_)) if continues => return Ok(()),
        Some(ExceptionTrace::Captured(frames)) => {
            let mut frames = frames.clone();
            if let Some(last) = frames.last_mut() {
                last.ends_captured_trace = true;
            }
            GrowingTrace { frames, last: None }
        }
        Some(ExceptionTrace::Growing(_)) | None => GrowingTrace::default(),
    };
    let record = Arc::new(ExceptionTrace::Growing(Mutex::new(trace)));
    if let Some(method) = ctx.current_intrinsic() {
        record.push(None, TraceFrame::new(method, None));
    }
    // Test CoreLibs can declare Exception without its private fields.
    super::write_exception_reference(ctx, exception, exception_type, "_stackTrace", |ctx| {
        new_record_object(ctx, gc, record)
    })
}

impl ExceptionTrace {
    fn push(&self, address: Option<FrameAddress>, frame: TraceFrame) {
        if let Self::Growing(trace) = self {
            let mut trace = lock(trace);
            trace.frames.push(frame);
            trace.last = address;
        }
    }

    fn ends_at(&self, address: FrameAddress) -> bool {
        match self {
            Self::Growing(trace) => lock(trace).last == Some(address),
            Self::Captured(_) => false,
        }
    }
}

/// Adds a method to the trace of `exception` that the exception passes without reaching a frame
/// of it: a suspended runtime-async caller that has no handler for it.
pub fn append(exception: ObjectRef<'_>, exception_type: TypeDescription, frame: TraceFrame) {
    if let Some(trace) = ExceptionTrace::of(exception, exception_type) {
        trace.push(None, frame);
    }
}

/// Records that the search reached the frame at `frame_index`, and the native methods it was
/// calling.
pub(crate) fn visit<'gc>(
    ctx: &dyn ExceptionContext<'gc>,
    exception: ObjectRef<'gc>,
    frame_index: usize,
) {
    let Ok(exception_type) = ctx.loader().corlib_wkt(WellKnown::Exception) else {
        return;
    };
    let Some(trace) = ExceptionTrace::of(exception, exception_type) else {
        return;
    };
    let frame = &ctx.frame_stack().frames[frame_index];
    let address = FrameAddress {
        segment: frame.segment,
        frame: frame.identity,
    };
    if trace.ends_at(address) {
        return;
    }
    for native in native_calls(ctx, address) {
        trace.push(None, native);
    }
    trace.push(
        Some(address),
        TraceFrame::new(frame.state.info_handle.source.clone(), Some(frame.state.ip)),
    );
}

/// The native methods that the frame at `caller` is running, innermost first.
fn native_calls<'gc, C: VesInternals<'gc> + ?Sized>(
    ctx: &C,
    caller: FrameAddress,
) -> impl Iterator<Item = TraceFrame> + use<'gc, C> {
    ctx.native_boundaries()
        .into_iter()
        .rev()
        .filter(move |(at, ..)| *at == caller)
        .map(|(_, _, method, _)| TraceFrame::new(method, None))
}

/// The frames of the running thread below the one that called into the VM, innermost first.
pub fn capture_callers<'gc, C: VesInternals<'gc> + ?Sized>(ctx: &C) -> Vec<TraceFrame> {
    let mut trace = Vec::new();
    for frame in ctx.frame_stack().frames.iter().rev().skip(1) {
        trace.extend(native_calls(
            ctx,
            FrameAddress {
                segment: frame.segment,
                frame: frame.identity,
            },
        ));
        trace.push(TraceFrame::new(
            frame.state.info_handle.source.clone(),
            Some(frame.state.ip),
        ));
    }
    trace
}
