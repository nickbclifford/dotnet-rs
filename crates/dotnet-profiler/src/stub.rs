//! Entry points for builds without the `profiler` feature. Each is an empty inline function, so
//! a call compiles to nothing; keep the signatures identical to `imp`.

use std::marker::PhantomData;
use std::path::PathBuf;

use crate::{Activity, EventKind, HostPhase};

/// Zero-sized without the `profiler` feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MethodId;

impl MethodId {
    pub const UNKNOWN: Self = Self;
}

#[inline(always)]
pub fn intern_method<K, N, O, I>(_key: K, _name: N, _opcodes: O) -> MethodId
where
    K: FnOnce() -> u64,
    N: FnOnce() -> String,
    O: FnOnce() -> I,
    I: Iterator<Item = &'static str>,
{
    MethodId
}

/// Zero-sized without the `profiler` feature.
#[derive(Clone, Copy, Debug)]
pub struct ActivationProfile;

impl ActivationProfile {
    #[inline(always)]
    pub fn new(_kind: crate::ActivationKind, _method: MethodId) -> Self {
        Self
    }

    /// Never called in practice: callers publish only when [`crate::ENABLED`].
    #[inline(always)]
    pub fn describe(self, id: u64) -> crate::GuestFrame {
        crate::GuestFrame {
            segment: 0,
            frame: id,
            method: MethodId,
            position: crate::Position::Activation(crate::ActivationKind::Operation),
        }
    }
}

/// Zero-sized without the `profiler` feature.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Detail;

impl Detail {
    pub const NONE: Self = Self;

    #[inline(always)]
    pub fn method(_method: MethodId) -> Self {
        Self
    }
}

#[inline(always)]
pub fn text(_name: impl FnOnce() -> String) -> Detail {
    Detail
}

#[inline(always)]
pub fn static_text(_name: &'static str) -> Detail {
    Detail
}

#[inline(always)]
pub fn start_from_env() {}

#[inline(always)]
pub fn finish() -> Option<PathBuf> {
    None
}

/// Zero-sized without the `profiler` feature; thread-affine, like the real registration.
#[derive(Debug)]
pub struct ThreadRegistration(PhantomData<*const ()>);

#[inline(always)]
pub fn register_thread() -> ThreadRegistration {
    ThreadRegistration(PhantomData)
}

#[inline(always)]
pub fn frame_address() -> usize {
    0
}

/// Zero-sized without the `profiler` feature; thread-affine, like the real scope.
#[derive(Debug)]
pub struct ActivityScope(PhantomData<*const ()>);

#[inline(always)]
pub fn activity(_kind: Activity, _detail: Detail) -> ActivityScope {
    ActivityScope(PhantomData)
}

/// Zero-sized without the `profiler` feature; thread-affine, like the real scope.
#[derive(Debug)]
pub struct MarkerScope(PhantomData<*const ()>);

impl MarkerScope {
    #[inline(always)]
    pub fn end(self) {}
}

#[inline(always)]
pub fn phase(_phase: HostPhase) -> MarkerScope {
    MarkerScope(PhantomData)
}

#[inline(always)]
pub fn iteration() -> MarkerScope {
    MarkerScope(PhantomData)
}

#[inline(always)]
pub fn exception_thrown(_detail: Detail) {}

#[inline(always)]
pub fn event(_kind: EventKind, _detail: impl FnOnce() -> Detail) {}

#[inline(always)]
pub fn allocation(_size: usize, _detail: impl FnOnce() -> Detail) {}

#[inline(always)]
pub fn register_counters<F>(_source: impl FnOnce() -> F)
where
    F: Fn(&mut dyn FnMut(&'static str, &'static str, u64)) -> bool + Send + Sync + 'static,
{
}

pub mod guest {
    use crate::GuestFrame;

    #[inline(always)]
    pub fn instruction(
        _segment: u64,
        _frame: u64,
        _native: u64,
        _ip: usize,
        _anchor: usize,
    ) -> bool {
        true
    }

    #[inline(always)]
    pub fn transition(
        _segment: u64,
        _frame: u64,
        _native: u64,
        _ip: usize,
        _anchor: usize,
    ) -> bool {
        true
    }

    #[inline(always)]
    pub fn republish(
        _len: usize,
        _entry: impl Fn(usize) -> GuestFrame,
        _native: u64,
        _anchor: usize,
        _is_instruction: bool,
    ) {
    }

    #[inline(always)]
    pub fn park() {}

    #[inline(always)]
    pub fn leave_driver() {}

    #[inline(always)]
    pub fn published_depth() -> Option<usize> {
        None
    }
}
