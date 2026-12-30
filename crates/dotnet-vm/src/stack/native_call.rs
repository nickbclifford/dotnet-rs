//! The native call of a managed thread: a P/Invoke or an unmanaged `calli`.
//!
//! Native code runs in [`crate::Executor`], outside the arena mutation. [`NativeCallState`] is
//! what stays in the arena until the thread is driven again.
use super::context::VesContext;
use crate::StepResult;
use dotnet_pinvoke::{NativeCall, NativeCallCompletion, PreparedCall};
use dotnet_profiler::Detail;
use dotnet_vm_data::FrameReturnDestination;
use gc_arena::Collect;

/// Where the result of a native call goes. The arguments stay on the evaluation stack, starting
/// at `stack_base`, until the call is finished.
#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub(crate) struct PendingNativeCall<'gc> {
    completion: NativeCallCompletion<'gc>,
    #[collect(require_static)]
    destination: FrameReturnDestination,
    #[collect(require_static)]
    stack_base: crate::StackSlotIndex,
}

/// `Idle → Prepared → Running → Returned → Idle`. Only the executor runs a prepared call, so the
/// driver never sees `Running`.
#[derive(Collect, Default)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub(crate) enum NativeCallState<'gc> {
    #[default]
    Idle,
    Prepared {
        #[collect(require_static)]
        call: NativeCall,
        /// The called method, for the profiler.
        #[collect(require_static)]
        detail: Detail,
        pending: PendingNativeCall<'gc>,
    },
    Running(PendingNativeCall<'gc>),
    Returned {
        #[collect(require_static)]
        call: NativeCall,
        pending: PendingNativeCall<'gc>,
    },
}

impl<'gc> NativeCallState<'gc> {
    /// `Prepared → Running`. Hands out the call and its profiler detail.
    pub(crate) fn start(&mut self) -> Option<(NativeCall, Detail)> {
        match std::mem::take(self) {
            Self::Prepared {
                call,
                detail,
                pending,
            } => {
                *self = Self::Running(pending);
                Some((call, detail))
            }
            other => {
                *self = other;
                None
            }
        }
    }

    /// `Running → Returned`.
    pub(crate) fn returned(&mut self, call: NativeCall) {
        *self = match std::mem::take(self) {
            Self::Running(pending) => Self::Returned { call, pending },
            _ => unreachable!("a native call returned to a thread that did not make it"),
        };
    }

    /// `Returned → Idle`.
    fn take_returned(&mut self) -> Option<(NativeCall, PendingNativeCall<'gc>)> {
        match std::mem::take(self) {
            Self::Returned { call, pending } => Some((call, pending)),
            other => {
                *self = other;
                None
            }
        }
    }
}

impl<'gc> VesContext<'_, 'gc> {
    /// `Idle → Prepared`.
    pub(super) fn queue_native_call(
        &mut self,
        prepared: PreparedCall<'gc>,
        detail: Detail,
        destination: FrameReturnDestination,
        stack_base: crate::StackSlotIndex,
    ) -> StepResult {
        if !matches!(self.call_state.native_call, NativeCallState::Idle) {
            return StepResult::internal_error("a native call is already pending");
        }
        self.call_state.native_call = NativeCallState::Prepared {
            call: prepared.call,
            detail,
            pending: PendingNativeCall {
                completion: prepared.completion,
                destination,
                stack_base,
            },
        };
        StepResult::InvocationQueued
    }

    pub(super) fn finish_native_call(&mut self) -> StepResult {
        let Some((call, pending)) = self.call_state.native_call.take_returned() else {
            return StepResult::internal_error("missing returned native call");
        };
        let has_result = pending.completion.has_result();
        let destination = Some(pending.destination);
        match dotnet_pinvoke::finish_call(self, call, pending.completion) {
            StepResult::Continue => {}
            other => return other,
        }
        match self.complete_immediate_dispatch(destination, pending.stack_base, has_result) {
            StepResult::Continue => {
                self.complete_retained_invocation(destination, pending.stack_base, has_result, None)
            }
            other => other,
        }
    }
}
