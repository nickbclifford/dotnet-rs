//! Guest-stack publication for the VM profiler (plan 36).
//!
//! The owning thread derives the published guest region from its authoritative `FrameStack` and
//! native activation stack at two sites: before each instruction in `step_normal`, and at the top
//! of each driver transition in `drive_segment`. Every function here compiles to nothing unless
//! `dotnet-profiler` is built with its `profiler` feature.
//!
//! A native activation is published directly above its caller frame, so managed frames that the
//! activation calls appear inside it. An activation whose caller frame is no longer at its
//! recorded depth is stale (it is retired at the next cleanup) and is left out.

use std::cmp::Ordering;

use dotnet_profiler::{GuestFrame, Position, guest};
use dotnet_vm_data::stack::StackFrame;
use smallvec::SmallVec;

use crate::stack::context::NativeActivation;

fn describe(frame: &StackFrame<'_>) -> GuestFrame {
    GuestFrame {
        segment: frame.segment.0.get(),
        frame: frame.identity.0.get(),
        method: frame.state.info_handle.profile_id,
        position: Position::Instruction(frame.state.ip),
    }
}

#[inline(always)]
fn top(frames: &[StackFrame<'_>]) -> (u64, u64, usize) {
    frames.last().map_or((0, 0, 0), |frame| {
        (
            frame.segment.0.get(),
            frame.identity.0.get(),
            frame.state.ip,
        )
    })
}

/// Identity of the innermost activation, the fast path's second key; zero when there is none.
#[inline(always)]
fn innermost(natives: &[NativeActivation<'_>]) -> u64 {
    natives.last().map_or(0, |activation| activation.id.0.get())
}

/// Publishes the stack about to run an instruction. `anchor` is a
/// [`dotnet_profiler::frame_address`] taken in `step_normal`.
#[inline(always)]
pub(crate) fn instruction(
    frames: &[StackFrame<'_>],
    natives: &[NativeActivation<'_>],
    anchor: usize,
) {
    if dotnet_profiler::ENABLED {
        let (segment, frame, ip) = top(frames);
        let native = innermost(natives);
        if !guest::instruction(segment, frame, native, ip, anchor) {
            republish(frames, natives, native, anchor, true);
        }
        check_depth(frames, natives);
    }
}

/// Publishes the stack at the top of a driver transition. `anchor` is a
/// [`dotnet_profiler::frame_address`] taken in the function `drive_segment` is inlined into.
#[inline(always)]
pub(crate) fn transition(
    frames: &[StackFrame<'_>],
    natives: &[NativeActivation<'_>],
    anchor: usize,
) {
    if dotnet_profiler::ENABLED {
        let (segment, frame, ip) = top(frames);
        let native = innermost(natives);
        if !guest::transition(segment, frame, native, ip, anchor) {
            republish(frames, natives, native, anchor, false);
        }
        check_depth(frames, natives);
    }
}

/// Marks the thread as having left the driver; later samples are host time.
#[inline(always)]
pub(crate) fn leave_driver() {
    if dotnet_profiler::ENABLED {
        guest::leave_driver();
    }
}

#[inline(never)]
fn republish(
    frames: &[StackFrame<'_>],
    natives: &[NativeActivation<'_>],
    native: u64,
    anchor: usize,
    is_instruction: bool,
) {
    let region = Region::new(frames, natives);
    guest::republish(
        region.len(),
        |index| region.entry(index),
        native,
        anchor,
        is_instruction,
    );
}

/// The published guest region: `frames` bottom first, each followed by the live activations it
/// called. Locating the activations reads each once, so the profiler can read the few entries it
/// rewrites without the region being copied.
struct Region<'r, 'f, 'n> {
    frames: &'r [StackFrame<'f>],
    /// The live activations in call order, each with its index in the region.
    live: SmallVec<[(usize, &'r NativeActivation<'n>); 4]>,
}

impl<'r, 'f, 'n> Region<'r, 'f, 'n> {
    fn new(frames: &'r [StackFrame<'f>], natives: &'r [NativeActivation<'n>]) -> Self {
        let mut live: SmallVec<[(usize, &'r NativeActivation<'n>); 4]> = SmallVec::new();
        let mut emitted = 0;
        for activation in natives {
            let depth = activation.caller_depth;
            // Activations are pushed in call order, so live ones never descend; one that would is
            // stale, like one whose caller frame has been replaced.
            let Some(caller) = depth.checked_sub(1).and_then(|index| frames.get(index)) else {
                continue;
            };
            if depth < emitted
                || caller.segment != activation.caller_frame.segment
                || caller.identity != activation.caller_frame.frame
            {
                continue;
            }
            emitted = depth;
            live.push((depth + live.len(), activation));
        }
        Self { frames, live }
    }

    fn len(&self) -> usize {
        self.frames.len() + self.live.len()
    }

    fn entry(&self, index: usize) -> GuestFrame {
        let mut activations_below = 0;
        for &(at, activation) in &self.live {
            match at.cmp(&index) {
                Ordering::Less => activations_below += 1,
                Ordering::Equal => return activation.profile.describe(activation.id.0.get()),
                Ordering::Greater => break,
            }
        }
        describe(&self.frames[index - activations_below])
    }
}

#[inline(always)]
fn check_depth(frames: &[StackFrame<'_>], natives: &[NativeActivation<'_>]) {
    if cfg!(debug_assertions)
        && let Some(depth) = guest::published_depth()
    {
        debug_assert_eq!(
            depth,
            Region::new(frames, natives).len(),
            "the profiler's published guest depth diverged from the frame and activation stacks"
        );
    }
}
