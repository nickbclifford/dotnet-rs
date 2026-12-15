//! The capture file written by the recorder and read by `dnprof`.
//!
//! A capture is one JSON document. Stacks are stored per thread as a prefix table (each node is a
//! parent node and a frame), so the file grows with the number of distinct stacks, not with the
//! number of samples. Native frames are stored as absolute addresses together with the loaded
//! objects, and `dnprof` symbolizes them offline. The capture describes its own activity,
//! activation and phase names, so `dnprof` does not need the recorder's enums to read it.

use serde::{Deserialize, Serialize};

/// Bumped whenever a reader of an older capture would misread a newer one.
pub const FORMAT_VERSION: u32 = 3;

/// Bit of a detail value that marks an index into [`Capture::texts`]; without it, a nonzero
/// detail is a method ID.
pub const DETAIL_TEXT: u32 = 1 << 31;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Capture {
    pub version: u32,
    pub header: Header,
    /// Indexed by method ID minus one; ID zero means a method interned while not recording.
    pub methods: Vec<Method>,
    /// Opcode names, indexed by [`Method::opcodes`].
    pub opcodes: Vec<String>,
    /// Activity kinds, indexed by [`Frame::Activity::kind`] and [`MarkerKind::Activity`].
    pub activities: Vec<ActivityInfo>,
    /// Native activation kind names, indexed by [`Frame::Activation::kind`].
    pub activation_kinds: Vec<String>,
    /// Host phase names, indexed by [`MarkerKind::Phase`].
    pub phases: Vec<String>,
    /// Event kind names, indexed by [`Event`]'s kind.
    pub event_kinds: Vec<String>,
    /// Detail texts, indexed by a detail value without [`DETAIL_TEXT`].
    pub texts: Vec<String>,
    pub objects: Vec<LoadedObject>,
    pub threads: Vec<Thread>,
    pub counters: Vec<Counter>,
    pub quality: Quality,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Header {
    pub command: Vec<String>,
    pub pid: u32,
    /// Requested CPU time between samples on each thread.
    pub interval_ns: u64,
    /// Mean bytes allocated between allocation samples on each thread; zero when allocations
    /// were not sampled.
    pub allocation_interval_bytes: u64,
    /// Wall-clock start, for the Firefox Profiler reference timestamp.
    pub start_unix_ns: u64,
    /// Every other timestamp in the capture is nanoseconds after this monotonic instant.
    pub start_monotonic_ns: u64,
    pub duration_ns: u64,
    /// Whether the build had `debug_assertions`; such captures are not representative.
    pub debug_assertions: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Method {
    /// Declaring type and method with generic arguments and parameter types.
    pub name: String,
    /// Opcode-table index for each instruction index of the method body.
    pub opcodes: Vec<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivityInfo {
    pub name: String,
    pub category: String,
    /// The activity wraps a blocking wait and its intervals are in [`Thread::off_cpu`].
    pub off_cpu: bool,
}

/// One object (executable or shared library) loaded in the process at the end of the capture.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LoadedObject {
    pub path: String,
    /// Load bias: an address in the process minus this value is the address in the file.
    pub bias: u64,
    /// Executable address ranges in the process, `[start, end)`.
    pub ranges: Vec<(u64, u64)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub tid: u32,
    pub name: String,
    pub registered_ns: u64,
    pub unregistered_ns: Option<u64>,
    pub frames: Vec<Frame>,
    pub stacks: Vec<StackNode>,
    pub samples: Vec<Sample>,
    /// Blocking waits, in the order they ended.
    pub off_cpu: Vec<OffCpu>,
    /// Sampled managed allocations, in the order they happened.
    pub allocations: Vec<Allocation>,
    /// Recorded events, in the order they happened.
    pub events: Vec<Event>,
    /// Markers, in the order they ended.
    pub markers: Vec<Marker>,
    pub quality: ThreadQuality,
}

/// One stack prefix: `parent` is the caller node, `frame` indexes [`Thread::frames`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct StackNode(pub Option<u32>, pub u32);

/// `(nanoseconds after start, CPU nanoseconds this sample represents, stack node)`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Sample(pub u64, pub u64, pub u32);

/// `(start, end, stack node)`: a blocking wait, with the stack at the wait. Times are
/// nanoseconds after start.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct OffCpu(pub u64, pub u64, pub u32);

/// `(nanoseconds after start, bytes the sample stands for, the object's own size in bytes, type
/// detail, stack node)`.
///
/// Allocations are sampled at exponentially distributed byte intervals with the header's mean, so
/// the bytes a sample stands for (the mean times the intervals that ended inside the allocation)
/// are an unbiased estimate of the bytes allocated, and that estimate divided by the object's
/// size estimates the number of objects. The detail is as in [`DETAIL_TEXT`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Allocation(pub u64, pub u64, pub u64, pub u32, pub u32);

/// `(nanoseconds after start, kind, detail, stack node)`: one event, with the stack where it
/// happened. The kind indexes [`Capture::event_kinds`]; the detail is as in [`DETAIL_TEXT`].
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Event(pub u64, pub u8, pub u32, pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "frame")]
pub enum Frame {
    /// A managed method; `method` is a method ID.
    Guest { method: u32 },
    /// A native activation running `method` between two managed frames.
    Activation { method: u32, kind: u8 },
    /// The instruction executing in the top guest frame.
    Opcode { method: u32, ip: u32 },
    /// A driver transition other than an instruction: a native step, an exception step or a
    /// pending invocation.
    Transition,
    /// Driver code between steps, after the anchor function returned.
    Driver,
    /// The scheduler parked on the guest wait at the top of the stack.
    Parked,
    /// Code running outside any execution segment (executor setup, scheduling, teardown).
    Host,
    /// Marks a guest stack deeper than the shadow capacity; the bottom entries were kept.
    Overflow,
    /// VM work on behalf of the frames above it; `detail` as in [`DETAIL_TEXT`].
    Activity { kind: u8, detail: u32 },
    /// A native frame. `addr` is the instruction pointer for the leaf and the return address
    /// minus one for callers, so it always lies inside the instruction being executed.
    Native { addr: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub kind: MarkerKind,
    /// As in [`DETAIL_TEXT`].
    pub detail: u32,
    /// Nanoseconds after start; equal for an instant marker.
    pub start_ns: u64,
    pub end_ns: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MarkerKind {
    /// An activity's interval; indexes [`Capture::activities`].
    Activity(u8),
    /// A host phase; indexes [`Capture::phases`].
    Phase(u8),
    /// One benchmark iteration.
    Iteration,
    /// An exception was thrown; the detail names its type.
    ExceptionThrown,
}

/// A counter: the increase in a runtime metric over each drain period.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Counter {
    /// The quantity counted, such as `Cache misses`. Counters in one group share a unit and
    /// sum to the group's total.
    pub group: String,
    /// The part of the group this counter counts, such as one cache; empty when the group has
    /// no breakdown.
    pub name: String,
    /// `(nanoseconds after start, increase since the previous sample)`.
    pub samples: Vec<(u64, u64)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ThreadQuality {
    pub samples: u64,
    /// Samples lost because the thread's ring was full when the signal arrived.
    pub dropped: u64,
    /// Samples whose guest stack exceeded the shadow capacity.
    pub overflowed: u64,
    /// Samples with more open activities than the shadow keeps.
    pub activity_overflowed: u64,
    /// Samples whose frame-pointer chain broke before reaching the anchor.
    pub broken_chains: u64,
    /// Samples whose native part reached the frame limit.
    pub native_truncated: u64,
    /// Samples taken between instructions, in driver code.
    pub driver: u64,
    /// Samples taken outside any execution segment.
    pub host: u64,
    /// Markers lost because the thread's marker list was full.
    pub dropped_markers: u64,
    /// Off-CPU intervals, allocation samples and events lost because the thread's event buffer
    /// was full.
    pub dropped_events: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Quality {
    /// The sample cap was reached and later samples were discarded.
    pub sample_cap_reached: bool,
    /// Something other than the profiler owned the `SIGPROF` handler at the end of the capture.
    pub handler_replaced: bool,
    /// Threads whose profiling timer could not be created.
    pub timer_failures: u64,
}
