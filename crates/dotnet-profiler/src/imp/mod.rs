//! The recording implementation, compiled with the `profiler` feature.

mod recorder;
mod ring;
mod shadow;
mod signal;
mod thread;

use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

pub use thread::{ThreadRegistration, register_thread};

use crate::format::{Marker, MarkerKind};
use crate::{Activity, EventKind, HostPhase};
use ring::{EventBuffer, Ring};
use shadow::Shadow;
use signal::RecordKind;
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
                    signal::record_here(profile, RecordKind::OffCpu, self.start, [end, 0, 0]);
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

/// Records one `kind` event with the calling thread's stack. `detail` runs only while the thread
/// is being sampled.
#[inline(always)]
pub fn event(kind: EventKind, detail: impl FnOnce() -> Detail) {
    with_current(|profile| {
        let detail = detail();
        signal::record_here(
            profile,
            RecordKind::Event,
            signal::monotonic_ns(),
            [kind as u64, u64::from(detail.0), 0],
        );
    });
}

/// Counts a managed allocation of `size` bytes toward the calling thread's sampling interval and
/// records a sample with its stack when an interval ends inside it. `detail` names the allocated
/// type and runs only for a sampled allocation.
#[inline(always)]
pub fn allocation(size: usize, detail: impl FnOnce() -> Detail) {
    with_current(|profile| {
        let intervals = profile.allocations.count(size);
        if intervals > 0 {
            record_allocation(profile, size, intervals, detail);
        }
    });
}

#[cold]
#[inline(never)]
fn record_allocation(
    profile: &ThreadProfile,
    size: usize,
    intervals: u64,
    detail: impl FnOnce() -> Detail,
) {
    let detail = detail();
    signal::record_here(
        profile,
        RecordKind::Allocation,
        signal::monotonic_ns(),
        [
            intervals.saturating_mul(profile.allocations.mean),
            size as u64,
            u64::from(detail.0),
        ],
    );
}

/// Byte-interval allocation sampling for one thread.
///
/// The bytes between samples are exponentially distributed with mean `mean`, so samples land at
/// the points of a Poisson process over the bytes allocated: an allocation of `size` bytes
/// contains `size / mean` sample points on average, whatever its size and whatever came before
/// it. Each point stands for `mean` bytes, which makes the per-stack byte totals unbiased.
pub(crate) struct AllocationSampler {
    /// Bytes left before the next sample point. Only the owning thread reads and writes it.
    left: AtomicI64,
    /// xorshift64* state; only the owning thread reads and writes it.
    random: AtomicU64,
    /// Mean bytes between sample points; zero disables sampling.
    pub(crate) mean: u64,
}

impl AllocationSampler {
    pub(crate) fn new(mean: u64, seed: u64) -> Self {
        let sampler = Self {
            left: AtomicI64::new(i64::MAX),
            random: AtomicU64::new(seed | 1),
            mean,
        };
        if mean > 0 {
            sampler
                .left
                .store(sampler.next_interval(), Ordering::Relaxed);
        }
        sampler
    }

    /// Counts `size` bytes and returns the number of sample points that fell inside them.
    #[inline(always)]
    fn count(&self, size: usize) -> u64 {
        let left = self
            .left
            .load(Ordering::Relaxed)
            .saturating_sub(i64::try_from(size).unwrap_or(i64::MAX));
        if left > 0 {
            self.left.store(left, Ordering::Relaxed);
            return 0;
        }
        self.cross(left)
    }

    #[cold]
    #[inline(never)]
    fn cross(&self, mut left: i64) -> u64 {
        if self.mean == 0 {
            self.left.store(i64::MAX, Ordering::Relaxed);
            return 0;
        }
        let mut points = 0;
        while left <= 0 {
            points += 1;
            left = left.saturating_add(self.next_interval());
        }
        self.left.store(left, Ordering::Relaxed);
        points
    }

    /// An exponentially distributed interval with mean `mean`, at least one byte.
    fn next_interval(&self) -> i64 {
        let mut x = self.random.load(Ordering::Relaxed);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.random.store(x, Ordering::Relaxed);
        // 53 random bits, as a uniform value in (0, 1).
        let bits = x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11;
        let uniform = (bits as f64 + 0.5) / (1u64 << 53) as f64;
        (-uniform.ln() * self.mean as f64)
            .round()
            .clamp(1.0, i64::MAX as f64 / 2.0) as i64
    }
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
    /// Samples, written by the signal handler.
    pub(crate) ring: Ring,
    /// Off-CPU intervals, allocation samples and events, written by ordinary code.
    pub(crate) events: EventBuffer,
    pub(crate) allocations: AllocationSampler,
    /// Top of the thread's stack; the frame walk never reads at or above it.
    pub(crate) stack_top: usize,
    /// Samples lost to a full ring; incremented by the signal handler.
    pub(crate) dropped: AtomicU64,
    /// Records lost to a full event buffer.
    pub(crate) dropped_events: AtomicU64,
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
    /// `allocation_mean` is the mean bytes between allocation samples, zero for none.
    pub(crate) fn new(name: String, registered_ns: u64, allocation_mean: u64) -> Self {
        let tid = signal::current_tid() as u32;
        Self {
            shadow: Shadow::new(),
            ring: Ring::new(RING_WORDS),
            events: EventBuffer::default(),
            allocations: AllocationSampler::new(
                allocation_mean,
                crate::key_of(&(tid, signal::monotonic_ns())),
            ),
            stack_top: signal::current_stack_top().unwrap_or(0),
            dropped: AtomicU64::new(0),
            dropped_events: AtomicU64::new(0),
            tid,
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

#[cfg(test)]
mod tests {
    use super::AllocationSampler;

    /// Sampled bytes estimate allocated bytes per allocation size, including sizes far below and
    /// far above the mean interval.
    #[test]
    fn allocation_samples_estimate_bytes_without_size_bias() {
        let mean = 256;
        let sampler = AllocationSampler::new(mean, 0x1234_5678);
        let sizes = [24_usize, 200, 4096, 100_000];
        let mut estimated = [0u64; 4];
        let mut allocated = [0u64; 4];
        for round in 0..400_000 {
            let which = round % sizes.len();
            // The large size is rare, so each size class allocates a similar byte total.
            if which == 3 && round % 1_000 != 3 {
                continue;
            }
            let size = sizes[which];
            allocated[which] += size as u64;
            estimated[which] += sampler.count(size) * mean;
        }
        for (estimate, actual) in estimated.iter().zip(allocated) {
            let error = (*estimate as f64 - actual as f64).abs() / actual as f64;
            assert!(error < 0.05, "estimated {estimate} for {actual} bytes");
        }
    }

    #[test]
    fn zero_mean_never_samples() {
        let sampler = AllocationSampler::new(0, 1);
        assert_eq!(sampler.count(usize::MAX), 0);
        assert_eq!(sampler.count(1 << 40), 0);
    }
}
