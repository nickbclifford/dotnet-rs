//! The recording implementation, compiled with the `profiler` feature.

mod recorder;
mod ring;
mod shadow;
mod signal;
mod thread;

use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use thread::{ThreadRegistration, register_thread};

use crate::format::{Marker, MarkerKind};
use crate::{Activity, HostPhase};
use ring::Ring;
use shadow::Shadow;
use thread::with_current;

/// Words per thread ring: 1 MiB, about a second of deep samples at 1 kHz between drains.
const RING_WORDS: usize = 1 << 17;

/// Markers kept per thread; later ones are counted as dropped.
const MAX_MARKERS: usize = 1 << 20;

/// A method instantiation interned while recording. Zero means "not interned".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MethodId(pub(crate) u32);

impl MethodId {
    pub const UNKNOWN: Self = Self(0);
}

/// Interns a method instantiation. `key` identifies it, as a [`key_of`](crate::key_of) hash of
/// its description; `name` and `opcodes` (the opcode name of each instruction index, empty for a
/// method without a body) run only the first time this thread sees the key, and the capture
/// keeps one method per distinct name. A key collision would misname a method; at 64 bits that is
/// not a practical concern. All three closures run only while recording.
pub fn intern_method<K, N, O, I>(key: K, name: N, opcodes: O) -> MethodId
where
    K: FnOnce() -> u64,
    N: FnOnce() -> String,
    O: FnOnce() -> I,
    I: Iterator<Item = &'static str>,
{
    recorder::intern_method(key, name, opcodes)
}

/// The profiler's description of a native activation: what kind it is and which method it runs.
#[derive(Clone, Copy, Debug)]
pub struct ActivationProfile {
    method: MethodId,
    kind: crate::ActivationKind,
}

impl ActivationProfile {
    pub fn new(kind: crate::ActivationKind, method: MethodId) -> Self {
        Self { method, kind }
    }

    /// The guest-region entry of the activation with native identity `id`.
    pub fn describe(self, id: u64) -> crate::GuestFrame {
        crate::GuestFrame {
            segment: 0,
            frame: id,
            method: self.method,
            position: crate::Position::Activation(self.kind),
        }
    }
}

/// What an activity or marker is about: nothing, a method, or an interned text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Detail(pub(crate) u32);

impl Detail {
    pub const NONE: Self = Self(0);

    pub fn method(method: MethodId) -> Self {
        Self(method.0 & !crate::format::DETAIL_TEXT)
    }
}

/// Interns `name` as a detail. Runs `name` only while recording; use for cold sites, since every
/// call formats and hashes the text.
pub fn text(name: impl FnOnce() -> String) -> Detail {
    recorder::intern_text(name)
}

/// Like [`text`] for a fixed name, cheap enough for hot sites: the name is interned once per
/// thread, keyed by its address and length.
pub fn static_text(name: &'static str) -> Detail {
    recorder::intern_keyed_text(crate::key_of(&(name.as_ptr(), name.len())), || {
        name.to_owned()
    })
}

/// Starts recording if `DOTNET_RS_PROFILE` names an output file. Only the first call reads the
/// environment; a process records at most one capture.
pub fn start_from_env() {
    recorder::start_from_env();
}

/// Stops recording and writes the capture. Also runs at process exit.
pub fn finish() -> Option<PathBuf> {
    recorder::finish()
}

/// Adds a counter source, called by the drain thread every 10 ms while recording. Each call
/// reports cumulative `(group, name, value)` triples and returns `false` once the source is gone;
/// the capture stores the increase since the previous call. A group is one quantity in one unit
/// and its names break it down (an empty name means no breakdown); viewers show one track per
/// group. `source` runs only while recording.
pub fn register_counters<F>(source: impl FnOnce() -> F)
where
    F: Fn(&mut dyn FnMut(&'static str, &'static str, u64)) -> bool + Send + Sync + 'static,
{
    recorder::register_counters(source);
}

/// An address inside the caller's stack frame, used as the anchor that separates the VM's own
/// plumbing frames from the Rust frames that ran under a guest step.
///
/// Inlined into the caller, so the marker local lives in the caller's frame. Frame records of
/// the caller's callees lie below it and the caller's own record lies above it.
#[inline(always)]
pub fn frame_address() -> usize {
    let marker = 0u64;
    std::hint::black_box(&raw const marker).addr()
}

/// Opens an activity on the calling thread until the returned scope drops.
///
/// The scope's anchor is the frame of the function that calls `activity`, so call it directly in
/// the function whose callees do the work, and keep the scope in a local there: a helper that
/// returns the scope would anchor it to a frame that is already gone.
#[inline(always)]
pub fn activity(kind: Activity, detail: Detail) -> ActivityScope {
    ActivityScope::open(kind, detail, frame_address())
}

/// An open activity. Thread-affine; dropping it closes the activity and every activity opened
/// inside it.
#[derive(Debug)]
pub struct ActivityScope {
    /// The profile the activity was pushed onto; compared, never dereferenced. Null when the
    /// thread was not being sampled.
    profile: *const ThreadProfile,
    depth: usize,
    kind: Activity,
    detail: u32,
    /// Monotonic start, for marked and off-CPU activities.
    start: u64,
}

impl ActivityScope {
    #[inline]
    fn open(kind: Activity, detail: Detail, anchor: usize) -> Self {
        let opened = with_current(|profile| {
            let depth = profile
                .shadow
                .push_activity(shadow::activity_word(kind, detail.0), anchor);
            let start = if kind.marked() || kind.off_cpu() {
                signal::monotonic_ns()
            } else {
                0
            };
            (ptr::from_ref(profile), depth, start)
        });
        let (profile, depth, start) = opened.unwrap_or((ptr::null(), 0, 0));
        Self {
            profile,
            depth,
            kind,
            detail: detail.0,
            start,
        }
    }
}

impl Drop for ActivityScope {
    #[inline]
    fn drop(&mut self) {
        if self.profile.is_null() {
            return;
        }
        with_current(|profile| {
            if !ptr::eq(profile, self.profile) {
                return;
            }
            if self.kind.marked() || self.kind.off_cpu() {
                let end = signal::monotonic_ns();
                if self.kind.off_cpu() {
                    signal::record_off_cpu(profile, self.start, end);
                }
                if self.kind.marked() {
                    profile.push_marker(Marker {
                        kind: MarkerKind::Activity(self.kind as u8),
                        detail: self.detail,
                        start_ns: self.start,
                        end_ns: end,
                    });
                }
            }
            profile.shadow.truncate_activities(self.depth);
        });
    }
}

/// An interval marker that ends when dropped. Thread-affine.
#[derive(Debug)]
pub struct MarkerScope {
    /// Compared, never dereferenced; null when the thread was not being sampled.
    profile: *const ThreadProfile,
    kind: MarkerKind,
    start: u64,
}

impl MarkerScope {
    /// Ends the marker here rather than at the end of the scope.
    pub fn end(self) {}

    fn open(kind: MarkerKind) -> Self {
        let profile = with_current(ptr::from_ref).unwrap_or(ptr::null());
        Self {
            profile,
            kind,
            start: signal::monotonic_ns(),
        }
    }
}

impl Drop for MarkerScope {
    fn drop(&mut self) {
        if self.profile.is_null() {
            return;
        }
        with_current(|profile| {
            if ptr::eq(profile, self.profile) {
                profile.push_marker(Marker {
                    kind: self.kind,
                    detail: 0,
                    start_ns: self.start,
                    end_ns: signal::monotonic_ns(),
                });
            }
        });
    }
}

/// Marks a host phase on the calling thread until the returned scope drops.
pub fn phase(phase: HostPhase) -> MarkerScope {
    MarkerScope::open(MarkerKind::Phase(phase as u8))
}

/// Marks one benchmark iteration on the calling thread until the returned scope drops.
pub fn iteration() -> MarkerScope {
    MarkerScope::open(MarkerKind::Iteration)
}

/// Records an instant marker for a thrown exception.
pub fn exception_thrown(detail: Detail) {
    with_current(|profile| {
        let now = signal::monotonic_ns();
        profile.push_marker(Marker {
            kind: MarkerKind::ExceptionThrown,
            detail: detail.0,
            start_ns: now,
            end_ns: now,
        });
    });
}

/// Guest-region publication, called by the VM's driver.
pub mod guest {
    use super::shadow::{ANCHOR_PARKED, ANCHOR_TRANSITION};
    use super::thread::with_current;
    use crate::GuestFrame;

    /// Per-instruction fast path. `native` is the identity of the innermost native activation,
    /// or zero. Returns `false` when the top frame or that activation is not the published one,
    /// in which case the caller must call [`republish`].
    #[inline(always)]
    pub fn instruction(segment: u64, frame: u64, native: u64, ip: usize, anchor: usize) -> bool {
        with_current(|profile| profile.shadow.touch(segment, frame, native, ip, anchor))
            .unwrap_or(true)
    }

    /// Like [`instruction`], for the top of a driver transition.
    #[inline(always)]
    pub fn transition(segment: u64, frame: u64, native: u64, ip: usize, anchor: usize) -> bool {
        instruction(segment, frame, native, ip, anchor | ANCHOR_TRANSITION)
    }

    /// Publishes the `len` entries of the guest region that `entry` returns by index (bottom
    /// first). Only the entries above the highest unchanged one are read, and they are
    /// rewritten.
    #[inline(never)]
    pub fn republish(
        len: usize,
        entry: impl Fn(usize) -> GuestFrame,
        native: u64,
        anchor: usize,
        is_instruction: bool,
    ) {
        let anchor = if is_instruction {
            anchor
        } else {
            anchor | ANCHOR_TRANSITION
        };
        with_current(|profile| profile.shadow.republish(len, entry, native, anchor));
    }

    /// Marks the thread as parked on the wait at the top of the published stack, until
    /// [`leave_driver`]. Only valid when no guest frame has run since the stack was published.
    #[inline(always)]
    pub fn park() {
        with_current(|profile| {
            profile
                .shadow
                .anchor
                .store(ANCHOR_PARKED, std::sync::atomic::Ordering::Relaxed)
        });
    }

    /// Marks the thread as outside any execution segment.
    #[inline(always)]
    pub fn leave_driver() {
        with_current(|profile| {
            profile
                .shadow
                .anchor
                .store(0, std::sync::atomic::Ordering::Relaxed)
        });
    }

    /// The published guest depth, activations included, for consistency assertions.
    pub fn published_depth() -> Option<usize> {
        with_current(|profile| {
            profile
                .shadow
                .depth
                .load(std::sync::atomic::Ordering::Relaxed)
        })
    }
}

/// Everything recorded for one registered thread.
pub(crate) struct ThreadProfile {
    pub(crate) shadow: Shadow,
    pub(crate) ring: Ring,
    /// Set while ordinary code writes the ring; the signal handler then drops its sample.
    pub(crate) writing: AtomicBool,
    /// Top of the thread's stack; the frame walk never reads at or above it.
    pub(crate) stack_top: usize,
    /// Samples lost to a full ring or a busy writer; incremented by the signal handler.
    pub(crate) dropped: AtomicU64,
    pub(crate) tid: u32,
    pub(crate) name: String,
    /// When the thread first registered.
    pub(crate) registered_ns: u64,
    /// When the thread last unregistered; zero while registered. A thread that registers again
    /// reuses its profile, so its track spans every registration.
    pub(crate) unregistered_ns: AtomicU64,
    /// The thread's timer; whoever takes it deletes it.
    pub(crate) timer: Mutex<Option<usize>>,
    /// Markers with monotonic timestamps, taken by the drain thread.
    pub(crate) markers: Mutex<Vec<Marker>>,
    pub(crate) dropped_markers: AtomicU64,
}

impl ThreadProfile {
    pub(crate) fn new(name: String, registered_ns: u64) -> Self {
        Self {
            shadow: Shadow::new(),
            ring: Ring::new(RING_WORDS),
            writing: AtomicBool::new(false),
            stack_top: signal::current_stack_top().unwrap_or(0),
            dropped: AtomicU64::new(0),
            tid: signal::current_tid() as u32,
            name,
            registered_ns,
            unregistered_ns: AtomicU64::new(0),
            timer: Mutex::new(None),
            markers: Mutex::new(Vec::new()),
            dropped_markers: AtomicU64::new(0),
        }
    }

    pub(crate) fn stop_timer(&self) {
        let timer = self
            .timer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(timer) = timer {
            signal::delete_timer(timer);
        }
    }

    fn push_marker(&self, marker: Marker) {
        let mut markers = self
            .markers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if markers.len() < MAX_MARKERS {
            markers.push(marker);
        } else {
            self.dropped_markers.fetch_add(1, Ordering::Relaxed);
        }
    }
}
