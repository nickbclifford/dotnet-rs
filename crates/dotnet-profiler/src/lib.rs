//! VM-semantic sampling profiler ([plan 36](../../../docs/plans/36-vm-profiler.md)).
//!
//! Each VM thread publishes its guest (managed) stack into a per-thread shadow, derived from the
//! authoritative `FrameStack` at driver transitions and before each instruction. A per-thread
//! CPU-time timer delivers `SIGPROF` to the running thread. The signal handler copies the shadow
//! and walks frame pointers down to the shadow's *anchor*, the Rust frame that owns the guest
//! region, so every sample carries the guest stack, the opcode leaf and the Rust frames executing
//! under it. `dnprof` (crate `dotnet-profiler-cli`) symbolizes captures offline.
//!
//! Above the guest region, [`activity`] scopes name what the VM is doing on the guest's behalf
//! (a type load, a VMT resolution, a GC phase). Each scope records the address of the Rust frame
//! that opened it, so the handler can place the activity between the Rust frames that called it
//! and those that ran inside it. Wait activities also record their wall-clock interval as
//! off-CPU time, and some activities, the host [`phase`]s and benchmark [`iteration`]s are kept
//! as timeline markers.
//!
//! Costly VM events ([`event`]: cache misses, type loads) are recorded with their stack each time
//! they happen, and managed allocations ([`allocation`]) are sampled by bytes allocated.
//!
//! Without the `profiler` feature every entry point is an empty inline function and the handle
//! types are zero-sized; callers guard argument computation with [`ENABLED`].
//!
//! # Recording
//!
//! Build with the `profiler` feature (forwarded by `dotnet-vm`, `dotnet-cli` and
//! `dotnet-benchmarks`) and `RUSTFLAGS=-Cforce-frame-pointers=yes`, then set:
//!
//! - `DOTNET_RS_PROFILE`: the capture path. `{pid}` in it is replaced by the process ID.
//! - `DOTNET_RS_PROFILE_HZ`: samples per CPU-second per thread (default 1000). Thread CPU-time
//!   timers expire on the scheduler tick, so rates above the kernel's `CONFIG_HZ` add no samples:
//!   the extra expirations arrive as timer overruns and only raise each sample's weight.
//! - `DOTNET_RS_PROFILE_SECONDS`: samples are capped at `HZ × SECONDS` (default 60).
//! - `DOTNET_RS_PROFILE_ALLOC_BYTES`: mean bytes allocated between allocation samples on each
//!   thread (default 16384); `0` turns allocation sampling off.
//!
//! The first `SharedGlobalState` or thread registration starts the capture; `dotnet-cli`
//! finishes it after the VM threads stop, and an `atexit` hook finishes it in any other process.
//!
//! This crate is host infrastructure rather than VM state: its drain thread runs in
//! single-threaded builds too, and its signal handler needs real lock-free atomics, so it uses
//! `std::sync` directly instead of the `dotnet_utils::sync` stand-ins.

pub mod format;

#[cfg(all(
    feature = "profiler",
    not(all(target_os = "linux", target_arch = "x86_64"))
))]
compile_error!("the `profiler` feature supports x86_64 Linux only");

/// Whether this build records profiles. Guard any work done only to feed the profiler.
pub const ENABLED: bool = cfg!(feature = "profiler");

#[cfg(feature = "profiler")]
mod imp;
#[cfg(feature = "profiler")]
pub use imp::{
    ActivationProfile, ActivityScope, Detail, MarkerScope, MethodId, ThreadRegistration, activity,
    allocation, event, exception_thrown, finish, frame_address, guest, intern_method, iteration,
    phase, register_counters, register_thread, start_from_env, static_text, text,
};

#[cfg(not(feature = "profiler"))]
mod stub;
#[cfg(not(feature = "profiler"))]
pub use stub::{
    ActivationProfile, ActivityScope, Detail, MarkerScope, MethodId, ThreadRegistration, activity,
    allocation, event, exception_thrown, finish, frame_address, guest, intern_method, iteration,
    phase, register_counters, register_thread, start_from_env, static_text, text,
};

/// A 64-bit hash of `value` for [`intern_method`]'s key: cheaper than `std`'s SipHash, and the
/// same on every thread, unlike the randomly seeded hashers. Pointers hashed into it differ
/// between runs, so a key is only meaningful within one process.
pub fn key_of<T: std::hash::Hash + ?Sized>(value: &T) -> u64 {
    use std::hash::Hasher;
    let mut hasher = KeyHasher(0);
    value.hash(&mut hasher);
    hasher.finish()
}

/// Multiply-rotate word hashing (as in rustc's `FxHasher`) with a SplitMix64 finish, so every
/// bit of the key depends on every input word.
struct KeyHasher(u64);

impl std::hash::Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, word: u8) {
        self.write_u64(word.into());
    }

    fn write_u16(&mut self, word: u16) {
        self.write_u64(word.into());
    }

    fn write_u32(&mut self, word: u32) {
        self.write_u64(word.into());
    }

    fn write_usize(&mut self, word: usize) {
        self.write_u64(word as u64);
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn finish(&self) -> u64 {
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
}

/// One entry of the guest region as the VM describes it to [`guest::republish`]: a managed
/// frame, or a native activation between two managed frames.
#[derive(Clone, Copy, Debug)]
pub struct GuestFrame {
    /// The frame's segment identity; zero for a native activation.
    pub segment: u64,
    /// The frame's identity within its segment, or the native activation's identity.
    pub frame: u64,
    pub method: MethodId,
    pub position: Position,
}

/// Where a guest-region entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    /// A managed frame at an instruction index: the call site for callers, the next instruction
    /// for the top frame.
    Instruction(usize),
    /// A native activation: Rust code implementing a managed method, which may call back into
    /// managed code above it.
    Activation(ActivationKind),
}

/// What a native activation runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ActivationKind {
    /// An intrinsic implemented as a resumable native body.
    Intrinsic,
    /// A VM operation, such as a delegate or reflection invocation.
    Operation,
    /// A type initializer's run or wait.
    Initializer,
    /// Entry into a synchronized method.
    SynchronizedEntry,
}

impl ActivationKind {
    pub const ALL: [Self; 4] = [
        Self::Intrinsic,
        Self::Operation,
        Self::Initializer,
        Self::SynchronizedEntry,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Intrinsic => "intrinsic",
            Self::Operation => "operation",
            Self::Initializer => "initializer",
            Self::SynchronizedEntry => "synchronized entry",
        }
    }
}

/// Groups of activities; each becomes a Firefox Profiler category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Loader,
    TypeSystem,
    Init,
    Call,
    Exceptions,
    Gc,
    Wait,
    Reflection,
}

impl Category {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Loader => "Loader",
            Self::TypeSystem => "TypeSystem",
            Self::Init => "Init",
            Self::Call => "Call",
            Self::Exceptions => "Exceptions",
            Self::Gc => "GC",
            Self::Wait => "Wait",
            Self::Reflection => "Reflection",
        }
    }
}

/// VM work done on behalf of the guest code above it. Open one with [`activity`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Activity {
    /// Locating, reading and registering an assembly.
    AssemblyLoad,
    /// Parsing an assembly's metadata.
    MetadataParse,
    /// Building a method's `MethodInfo` (a cache miss).
    MethodInfoBuild,
    /// Computing a type's layout (a cache miss).
    Layout,
    /// Resolving a virtual or interface call target (a cache miss).
    VmtResolve,
    /// Resolving a static constrained call target (a cache miss).
    StaticConstrainedResolve,
    /// Creating a type's static storage; the `.cctor` runs as guest frames under an
    /// initializer activation.
    StaticInit,
    /// An intrinsic handler.
    Intrinsic,
    /// A P/Invoke call, including marshalling.
    PInvoke,
    /// Capturing a thrown exception's stack trace.
    ExceptionThrow,
    /// Searching for an exception handler, one frame per step.
    ExceptionSearch,
    /// Unwinding to an exception handler, one frame per step.
    ExceptionUnwind,
    /// A full stop-the-world collection on the initiating thread.
    GcCollect,
    /// One phase of a collection on one arena.
    GcPhase,
    /// Waiting at a safepoint for the next collection command or resumption.
    GcSafepoint,
    /// The initiating thread waiting for other arenas to finish a phase.
    GcWait,
    /// The scheduler parking the thread on the guest wait at the top of its stack until it is
    /// woken; the detail names the kind of wait.
    Park,
    /// Blocking on a contended monitor.
    MonitorContention,
    /// Compiling a `DynamicMethod`.
    DynamicMethodCompile,
}

impl Activity {
    pub const ALL: [Self; 19] = [
        Self::AssemblyLoad,
        Self::MetadataParse,
        Self::MethodInfoBuild,
        Self::Layout,
        Self::VmtResolve,
        Self::StaticConstrainedResolve,
        Self::StaticInit,
        Self::Intrinsic,
        Self::PInvoke,
        Self::ExceptionThrow,
        Self::ExceptionSearch,
        Self::ExceptionUnwind,
        Self::GcCollect,
        Self::GcPhase,
        Self::GcSafepoint,
        Self::GcWait,
        Self::Park,
        Self::MonitorContention,
        Self::DynamicMethodCompile,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::AssemblyLoad => "AssemblyLoad",
            Self::MetadataParse => "MetadataParse",
            Self::MethodInfoBuild => "MethodInfoBuild",
            Self::Layout => "Layout",
            Self::VmtResolve => "VmtResolve",
            Self::StaticConstrainedResolve => "StaticConstrainedResolve",
            Self::StaticInit => "StaticInit",
            Self::Intrinsic => "Intrinsic",
            Self::PInvoke => "PInvoke",
            Self::ExceptionThrow => "ExceptionThrow",
            Self::ExceptionSearch => "ExceptionSearch",
            Self::ExceptionUnwind => "ExceptionUnwind",
            Self::GcCollect => "GcCollect",
            Self::GcPhase => "GcPhase",
            Self::GcSafepoint => "GcSafepoint",
            Self::GcWait => "GcWait",
            Self::Park => "Park",
            Self::MonitorContention => "MonitorContention",
            Self::DynamicMethodCompile => "DynamicMethodCompile",
        }
    }

    pub const fn category(self) -> Category {
        match self {
            Self::AssemblyLoad | Self::MetadataParse => Category::Loader,
            Self::MethodInfoBuild
            | Self::Layout
            | Self::VmtResolve
            | Self::StaticConstrainedResolve => Category::TypeSystem,
            Self::StaticInit => Category::Init,
            Self::Intrinsic | Self::PInvoke => Category::Call,
            Self::ExceptionThrow | Self::ExceptionSearch | Self::ExceptionUnwind => {
                Category::Exceptions
            }
            Self::GcCollect | Self::GcPhase | Self::GcSafepoint | Self::GcWait => Category::Gc,
            Self::Park | Self::MonitorContention => Category::Wait,
            Self::DynamicMethodCompile => Category::Reflection,
        }
    }

    /// Whether the scope wraps a blocking wait. Its wall-clock interval is recorded as off-CPU
    /// time, with the stack at the wait.
    pub const fn off_cpu(self) -> bool {
        matches!(
            self,
            Self::GcSafepoint | Self::GcWait | Self::Park | Self::MonitorContention
        )
    }

    /// Whether each scope also becomes a timeline marker. Per-call activities do not.
    pub const fn marked(self) -> bool {
        !matches!(
            self,
            Self::MethodInfoBuild
                | Self::Layout
                | Self::VmtResolve
                | Self::StaticConstrainedResolve
                | Self::Intrinsic
                | Self::PInvoke
                | Self::ExceptionSearch
                | Self::ExceptionUnwind
        )
    }
}

/// A VM event recorded with its stack every time it happens. Record one with [`event`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EventKind {
    /// A lookup in one of the runtime's caches missed; the detail names the cache. Every miss
    /// that the `Cache misses` counters count is recorded.
    CacheMiss,
    /// The loader resolved a type token of a module for the first time; the detail names the
    /// type. A type referenced from several modules loads once per module.
    TypeLoad,
}

impl EventKind {
    pub const ALL: [Self; 2] = [Self::CacheMiss, Self::TypeLoad];

    pub const fn name(self) -> &'static str {
        match self {
            Self::CacheMiss => "CacheMiss",
            Self::TypeLoad => "TypeLoad",
        }
    }
}

/// A phase of the host program around the VM, recorded as a timeline marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HostPhase {
    /// Loading assemblies and building the runtime and its first executor.
    Setup,
    /// Running the entry point to completion.
    Run,
    /// Stopping workers and releasing the runtime.
    Teardown,
}

impl HostPhase {
    pub const ALL: [Self; 3] = [Self::Setup, Self::Run, Self::Teardown];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Run => "run",
            Self::Teardown => "teardown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Activity, EventKind};

    #[test]
    fn activity_table_is_indexed_by_discriminant() {
        for (index, activity) in Activity::ALL.iter().enumerate() {
            assert_eq!(*activity as usize, index, "{}", activity.name());
        }
        for (index, kind) in EventKind::ALL.iter().enumerate() {
            assert_eq!(*kind as usize, index, "{}", kind.name());
        }
    }

    #[test]
    fn keys_agree_across_threads_and_separate_values() {
        let value = ("System.String::Concat", 3_u32, [7_u64, 9]);
        let here = super::key_of(&value);
        let there = std::thread::spawn(move || super::key_of(&value))
            .join()
            .unwrap();
        assert_eq!(here, there);
        let keys: std::collections::HashSet<u64> = (0..10_000_u64)
            .map(|n| super::key_of(&(n, n / 3)))
            .collect();
        assert_eq!(keys.len(), 10_000);
    }

    #[cfg(not(feature = "profiler"))]
    #[test]
    fn disabled_build_adds_no_state() {
        static_assertions::assert_eq_size!(super::MethodId, ());
        static_assertions::assert_eq_size!(super::ThreadRegistration, ());
        static_assertions::assert_eq_size!(super::ActivityScope, ());
        static_assertions::assert_eq_size!(super::MarkerScope, ());
        static_assertions::assert_eq_size!(super::Detail, ());
        static_assertions::assert_eq_size!(super::ActivationProfile, ());
        const { assert!(!super::ENABLED) };
        assert_eq!(super::frame_address(), 0);
    }
}
