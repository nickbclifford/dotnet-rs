# VM-semantic profiler

**Status:** Complete. Slices 1 to 3 are done; the recorder (`crates/dotnet-profiler`), the VM
hooks and `dnprof` (`crates/dotnet-profiler-cli`) exist. The
[slice 1 results](#slice-1-results-2026-12-14), the [slice 2 walkthrough](#slice-2-results-2026-12-14)
and the [slice 3 results](#slice-3-results-2026-12-14) meet their exit criteria.
`scripts/profile_perf.sh --backend vm` builds the lane, records and exports. The
[closeout](#closeout-2026-12-15) profiled every benchmark that runs guest code and ranked the leads
in a [review](evidence/36-closeout-review.md). Slice 4 is not started; the closeout names its
candidate. Decisions are recorded in [Decisions](#decisions).

**Outcome:** A separate profiler build lane. Each sample attributes CPU time to the guest (managed)
call stack, the VM activity in progress, the run phase, and the Rust code executing under them.
Captures open in Firefox Profiler and have a text summary. Default builds contain no profiler
code.

## Problem

`perf` and `samply` attribute cycles to Rust frames. In this VM those frames hide most of the
structure that perf work needs:

- **Guest identity is invisible.** A managed call pushes a `StackFrame` onto `FrameStack` and
  returns to the driver loop; the interpreter does not recurse natively. Every guest method
  therefore samples as the same native chain: `Executor::run_inner → drive_segment →
  run_instruction_burst → step_normal → dispatch_monomorphic → <handler>`. A native profile cannot
  say which C# method, call site or opcode the time belongs to.
- **Leaf buckets have no owner.** The 28a findings rank Arc/Weak self time at a 36.178%
  work-weighted index, allocator self at 9.048% and hash/table self at 4.491%, and state that the
  Arc proxy "does not identify an individually removable clone"
  ([findings 1–3](../TRACING_FINDINGS.md#findings)). Inclusive ancestry overlaps and cannot be
  added. The missing information is which VM activity (dispatch, layout, generic lookup, type
  load) each leaf sample was serving, and on behalf of which guest code.
- **Phases are merged.** Each `end_to_end` iteration builds a new `SharedGlobalState` and
  `Executor` (`BenchHarness::prepare_repeated`), so every iteration repeats resolution, first-use
  type loading and static initialization, the steady loop, and worker shutdown. A flamegraph
  merges these phases; the timeline shows them as unlabeled spikes.
- **Plan 34 stalled on attribution.** It closed without runtime changes because "no candidate had
  enough mechanism evidence to justify a production experiment"
  ([plan 34](34-vm-operation-performance.md)). Three 28b candidates were reverted after A/B runs
  found unexpected regressions in other cases.

The fix is to keep the Rust frames and put the VM's own structure above them. A VM-only stack
tells you that `[ldfld]` in `Enumerable.Select` is hot, but not whether the cost is guard
acquisition, descriptor cloning or layout lookup. A Rust-only stack tells you that
`unlock_shared` is hot, but not for which opcode, method or phase. The profiler must answer:

1. Which guest methods, call sites and opcodes the time is spent in, including callers.
2. Which VM activity the time is in, nested correctly under the guest code that caused it. For
   example, a type load during a `callvirt` in `Enumerable.Select`.
3. Which Rust functions are hot inside a given opcode handler or activity, split by guest caller.
4. Which phase of the run the time is in (setup, first use, steady state, GC, teardown), and on
   which thread.
5. How often costly events (type loads, cache misses, allocations) happen and under which guest
   stacks.

## Non-goals

- **Timing evidence.** Profiler-lane timings are never acceptance evidence. A matched,
  unprofiled Criterion A/B and fixed-work instruction counts in the default or ST lane remain the
  evidence, as in [Benchmark Workflow](../BENCHMARK_WORKFLOW.md) and
  [trace findings](../TRACING_FINDINGS.md#how-to-read-the-profiles). The profiler generates and
  ranks hypotheses.
- **Exact counts.** The tracer and `bench-instrumentation` already count calls and cache events.
- **Replacing samply and perf.** Whole-process profiles stay with `profile_perf.sh`. That covers
  kernel time, threads the VM does not register, and work before the capture starts.
- **Other contexts.** There is no guest-visible behavior change and no production telemetry. The
  profiler is Linux-only at first and is not enabled in the Miri, valgrind or fuzz lanes.

## Model: the VM stack

Each sample records a thread, a timestamp, the thread's CPU-time delta and a **mixed stack**. The
VM's structure sits on top: guest frames, an opcode leaf and VM activities. The Rust frames that
were executing sit under the innermost VM entry. Example (structure only; no measured data):

```
Program.Main()
  Bench.Run()
    Enumerable.ToList<Order>(IEnumerable<Order>)
      List`1<Order>..ctor(IEnumerable<Order>) [operation]        native activation
        SelectEnumerableIterator`2<Order,Order>.MoveNext()
          [CallVirtual]                                          opcode leaf
            dotnet_vm::…::unified_dispatch_common                Rust
              <VmtResolve>                                       activity
                dotnet_runtime_resolver::methods::resolve_virtual_method   Rust
                  alloc::sync::Arc<T>::clone  (std, collapsed)   Rust
```

The interpreter's own plumbing (`run_inner`, `drive_segment`, `step_normal`, the dispatch
`match`) does not appear. The VM stack replaces it, and the Rust frames start below the frame that
the innermost VM entry belongs to ([splicing](#native-frames-and-splicing)).

| Entry kind | Source of truth | Label | Firefox category |
|---|---|---|---|
| Guest frame | `FrameStack::frames` | type and method with generic arguments | Managed |
| Native activation | `CallState` native activations (intrinsic, operation, initializer and synchronized-entry futures) | method plus `[intrinsic]`, `[operation]`, `[initializer]` or `[synchronized entry]` | Managed |
| Opcode leaf | current instruction of the top guest frame | dotnetdll's instruction variant name: `[LoadField]`, `[CallVirtual]` and so on, not IL mnemonics | Interpreter |
| Activity | RAII scope at a subsystem boundary | `<Kind>` plus detail | the activity's category |
| Rust frame | frame-pointer walk in the sampling signal handler | symbol, with inline frames from DWARF | the enclosing VM entry's category, `Rust` subcategory |
| Transition leaf | a driver transition other than an instruction (native step, exception step, pending invocation) | `[transition]` | Driver |
| Driver leaf | driver code between steps, after the anchor's frame returned | `[driver]` | Driver |
| Parked leaf | the scheduler parking on the guest wait at the top of the stack (`ticket.wait` in `run_inner`) | `[parked]` | Host |
| Host entry | code outside any execution segment (executor setup, scheduler loop, teardown) | `[host]` | Host |

Rust frames take their category from the VM entry above them. Firefox Profiler colors the activity
graph by the leaf frame's category. With a separate "Rust" category, nearly every sample would be
one color and the phase bands would disappear.

Activities form one enum, grouped into categories that become Firefox Profiler categories
(colors):

| Category | Activities (detail in parentheses) |
|---|---|
| Loader | `AssemblyLoad` (assembly name), `MetadataParse` |
| TypeSystem | `MethodInfoBuild`, `Layout`, `VmtResolve`, `StaticConstrainedResolve` (all on cache misses) |
| Init | `StaticInit` (type; storage creation and claim, while the `.cctor` runs as guest frames under an initializer activation) |
| Call | `Intrinsic` (method), `PInvoke` (method) |
| Exceptions | `ExceptionThrow` (stack-trace capture; exception type), `ExceptionSearch`, `ExceptionUnwind` |
| GC | `GcCollect`, `GcPhase` (phase), `GcSafepoint`, `GcWait` (`stop the world` for the stop request) |
| Wait | `Park` (wait kind), `MonitorContention` |
| Reflection | `DynamicMethodCompile` |

Host phases (setup, run, teardown) are [markers](#markers), not activities, because they enclose
the whole VM stack rather than sitting above it.

`GcSafepoint`, `GcWait`, `Park` and `MonitorContention` are off-CPU. Their time is recorded as
intervals rather than sampled ([off-CPU time](#off-cpu-time)).

Five activities from the original design have no scope: `DynamicAssemblyRegister`,
`GenericInstantiation`, `NativeLibraryLoad`, `FinalizerDispatch` and `ReflectionLookup`.
Finalizer work is identifiable by its thread instead. `InitWait`, `CanonicalWait` and `ThreadJoin`
became `Park` details (`type initializer`, `canonical request`, `thread join`, from
`NativeInitWait::kind()`), because all three reach the scheduler as the same park.

## Collection

### Guest region: published by derivation, not mirrored

The obvious design mirrors every frame push and pop into a shadow stack. That design desyncs:
frames leave `FrameStack` through `return_frame`, `pop_and_recycle_frame_with_trace`,
`unwind_frame`, `cleanup_native` (also reached from `abandon_active_execution`),
`FrameStack::clear`, `suspend_above` and the whole-`ThreadContext` replacement for finalizer
segments (`std::mem::replace` in [`dispatch/mod.rs`](../../crates/dotnet-vm/src/dispatch/mod.rs)).
The tracer's `method_exit` already misses `unwind_frame` and `cleanup_native`.

Instead, the owning thread **publishes** the guest region by deriving it from the authoritative
`FrameStack` at two sites:

1. **At the top of every driver transition** in `drive_segment`, next to the existing
   `driver_stop_reason()` poll. This covers native actions, exception steps, pending
   invocations, returns and finalizer segment swaps.
2. **In `step_normal`, before each instruction dispatch.** Store the current instruction index.
   If the top frame's identity differs from the published top, take an outlined republish path.
   This step is required, not an optimization: `step_normal` handles `ret` itself
   (`handle_return` ends in `return_frame`, which returns `StepResult::Continue`), and the burst
   then runs up to seven more caller instructions before the next transition poll.

Each published entry carries the frame's `(SegmentId, FrameId)`. Republishing compares from the
top down and rewrites only the entries that differ, so a call or return rewrites one entry and an
unchanged stack costs a compare. The fast path in `step_normal` is one load, one compare and one
store per instruction. For scale, the always-on `InstructionRingBuffer::push` already stores a
three-word `Option<(usize, &str)>` and updates a modulo index on every instruction.

Native activations ([slice 2](#2-activities-markers-phases-off-cpu-time-and-counters)) are
interleaved by their `caller_depth`: each is published directly above its caller frame, so the
managed frames it calls appear inside it. An activation whose caller frame is no longer at its
recorded depth is stale and is left out. `dispatch/profile.rs` merges the two stacks without
allocating: a `Region` holds the frames and the live activations (inline up to four) and yields
entries by merged index, so a republish reads only the entries above the highest unchanged one.
The fast-path key is the top frame's identity plus the innermost activation's ID.

### Activity region: RAII scopes within a transition

```rust
let _scope = dotnet_profiler::activity(Activity::Layout, type_key);
```

The driver is not re-entered recursively, and [plan 34](34-vm-operation-performance.md) forbids
reviving recursive driver entry. Activities therefore open and close within one transition (or
within `run_inner` between segments, for GC and parking). They always sit above the guest region
and are LIFO by lexical scope. The guard's `Drop` pops them, including on unwind.

Placement rule: an activity marks work whose role the Rust frames do not make obvious, or whose
guest-side cause is needed. Cold miss paths and waits get scopes. Per-call scopes are limited to
`Intrinsic` and `PInvoke`, because they name which intrinsic or native target ran. Dispatch and
cache hits need no scope. Their time appears under `[callvirt]` and the other call opcodes, and the
Rust frames beneath show which part of dispatch is hot. The initial sites are listed in the
[appendix](#appendix-initial-hook-sites).

Exception search and unwind run one step per transition. Each step is a scope. A throw records an
instant [marker](#markers) with the exception type and an `ExceptionThrow` scope around the
stack-trace capture.

### Shadow stack

Each VM thread registers in `Executor::new`: the executor holds a `ThreadRegistration` whose
drop unregisters. The CLI and benchmark harness also register their host thread for the whole
run, and `init_rayon_pool` registers each metadata worker in rayon's `start_handler`. A
thread-local `Owner` enum (`Idle { kept }` or `Registered { count, profile }`) holds the thread's
reference to its `ThreadProfile` (shadow, ring and timer):

- Registrations are counted, because tests run several executors on one thread. The first
  creates the profile and the last releases it.
- A released profile is kept, and the thread's next registration in the same capture reuses it.
  A benchmark builds an executor per iteration on the same thread, so the capture keeps one track
  per thread.
- The `Owner` also releases the profile if the thread exits while registered.

The shadow holds:

- a fixed-capacity array of entries, a guest depth, an activity depth, and the top instruction
  index
- for each activity, and for the guest region as a whole, an **anchor**: the stack address of the
  Rust frame that owns that entry ([splicing](#native-frames-and-splicing))

The capacity is 1,024 guest entries and 64 activities. A deeper stack sets an overflow count and
keeps its bottom entries. A parked scheduler sets the guest anchor to a `parked` tag
(`guest::park()`) until it re-enters the driver, so samples taken there get a `[parked]` leaf
instead of a stale opcode.

The writer and the reader are the same thread: the sampling signal handler interrupts the owner
and reads its shadow in place. The writer stores an entry before it stores the depth (`Release`
stores or `compiler_fence`), so the handler never sees an unwritten slot. No sequence words,
retries or torn samples exist in this design.

### Sampling: per-thread CPU timers and an in-thread handler

- **Timer.** At thread registration, `timer_create(CLOCK_THREAD_CPUTIME_ID)` with
  `SIGEV_THREAD_ID` targets `SIGPROF` at that thread, with a 1 ms CPU-time interval by default;
  `DOTNET_RS_PROFILE_HZ` changes it. Thread CPU-time timers expire on the scheduler tick, so the
  kernel's `CONFIG_HZ` caps the delivered rate: above it, the extra expirations arrive as timer
  overruns and become sample weight, which keeps CPU totals right but adds no resolution. The
  first expiry is 1 ns, so the timer fires at the first tick that lands on the thread. A
  registration with less CPU time than one tick is then sampled exactly when a tick lands during
  it, and at the default 1 kHz on a 1000 Hz kernel its expected weight is its CPU time; at other
  rates that weight is off by the ratio of interval to tick. Until 2026-12-15 the first expiry
  was a full interval, which never fires for a registration that short: `worker_join` (9,667
  threads) recorded no samples and each `static_fields_cold` case 0 to 3, and the first
  millisecond of each thread and of each cold run (`cold_run_observed`, which registers per run)
  went unsampled.
  The timer is deleted when the thread's last registration drops, or by `finish`, whichever comes
  first. The `SIGPROF` handler is installed once with `SA_SIGINFO | SA_RESTART`. No signal
  handlers exist in the VM today.
- **Handler.** It runs on the sampled thread and is async-signal-safe: no allocation and no locks.
  It saves and restores `errno` and reads `CLOCK_MONOTONIC`. It copies the thread's shadow stack
  and walks frame pointers from the interrupted context's frame pointer, starting from the leaf
  instruction pointer in `ucontext`. It writes one record into the thread's preallocated
  single-producer ring. A full ring drops the sample and counts it.
- **Why CPU time.** A thread's CPU clock stops while it blocks, so these samples measure the same
  thing as today's flamegraphs. The same property keeps the signal away from blocked system calls:
  a signal lands inside a syscall only if the timer expires as the call starts.
- **Drain thread.** One host thread empties the rings every 10 ms and interns stacks into a prefix
  table (the shape of Firefox's `stackTable`), so memory grows with distinct stacks rather than
  samples. It snapshots [counters](#counters) and never reads another thread's stack.
- **Sample cap.** `DOTNET_RS_PROFILE_SECONDS` (default 60 s of samples) bounds long Criterion
  runs. Reaching it ends sampling and marks the capture as truncated.

### Native frames and splicing

The signal handler captures the whole native stack. Splicing it under the VM stack uses stack
addresses:

- When an activity scope opens, it records the stack address of its own Rust frame. Native frames
  deeper than that address ran inside the activity. Frames shallower than it are plumbing that the
  activity's VM entry replaces.
- The guest region's anchor is the address of a local in `step_normal`'s frame for instructions,
  and in the frame of the function `drive_segment` is inlined into for the other transitions
  (`frame_address()`, inlined into the caller). `drive_segment` records it at the top of each
  transition with a low tag bit, `step_normal` records it with the instruction index, and
  `drive_segment` clears it on exit. The walk keeps frame records below the anchor plus the first
  record above it, which holds the return address into the anchor function. When the interrupted
  stack pointer lies above the anchor, the anchor's frame has returned and the sample is a
  `[driver]` sample with no native part. `dnprof` cuts the outermost address's inline chain after
  its last plumbing frame (`step_normal`, `drive_segment`, `run_outcome` and the like).
- The innermost anchor decides the cut. Native frames below it attach under the innermost VM
  entry; everything above it is dropped. Samples taken outside any anchor, such as executor setup
  or the scheduler loop, keep their full native stack under a `Host` entry.

Other rules for Rust frames:

- **Frame pointers.** The profiler lane builds with `-Cforce-frame-pointers=yes`, as
  `profile_perf.sh` does. Prebuilt std and libc may use the frame-pointer register as a general
  register. The walk therefore checks every step against the thread's stack bounds (taken from
  `pthread_getattr_np` at registration) and requires strictly increasing addresses. A broken
  chain truncates the native part and is counted; the leaf instruction pointer is always correct.
- **Symbols.** `dnprof` symbolizes offline with `addr2line` 0.25 (its `Loader`), including inline
  frames from DWARF, and falls back to the symbol table. The capture records each loaded object's
  path, load bias and executable ranges with `dl_iterate_phdr` at finish, so libraries that
  P/Invoke loaded late are included; a library unloaded before finish is not. For stripped
  system libraries `dnprof` reads a separate debug file found by build ID in the debuginfod client
  cache or `/usr/lib/debug/.build-id`, without downloading (run `debuginfod-find debuginfo
  <library>` once to fetch it).
- **Collapsing.** A run of consecutive frames from `core`, `alloc`, `std`, `hashbrown` and other
  non-workspace crates collapses into one frame named after its outermost function, for example
  `alloc::sync::Arc<T>::drop_slow`. Drop glue for a workspace type
  (`core::ptr::drop_in_place<dotnet_types::…>`) ends a run, because a VM teardown runs entirely
  through drop glue and would otherwise collapse into `_start`, hiding what it drops.
  `--all-rust-frames` keeps every frame.

### Off-CPU time

Every off-CPU activity (`GcSafepoint`, `GcWait`, `Park`, `MonitorContention`) records its start
and end, and, when its scope closes, the stack inside the wait: the VM stack plus a
frame-pointer walk, captured in ordinary code on the owning thread with no signal. The record
goes into the thread's [event buffer](#allocation-samples-and-events), not the signal handler's
ring. Nothing polls a parked thread.

The Firefox exporter turns each interval into samples with zero CPU delta and zero weight, one per
sampling interval (at most 2,000 per interval, so a long wait gets sparser samples), plus an
empty sample at its end. The stack chart and activity graph therefore show the waits, while
call-tree totals stay CPU time; samply does the same. `dnprof summary` lists the intervals in an
`off-CPU (wall)` table by activity and detail, with their guest callers.

### Markers

Each thread appends markers to its own list (a mutex only the drain thread also takes), capped at
2^20 per thread; later ones are counted as dropped. Four kinds exist (`format::MarkerKind`):

- **Activity.** Every scope of a marked activity becomes an interval marker with its detail. All
  activities are marked except the per-call ones (`MethodInfoBuild`, `Layout`, `VmtResolve`,
  `StaticConstrainedResolve`, `Intrinsic`, `PInvoke`, `ExceptionSearch`, `ExceptionUnwind`),
  which would flood the timeline. GC pauses therefore appear as `GcCollect` with `GcPhase`
  children per arena, time to safepoint as `GcSafepoint` on each thread, and initializers,
  assembly loads, parks and contention with their details.
- **Phase.** `dotnet_profiler::phase(HostPhase::…)`: `setup`, `run` and `teardown` in the CLI and
  the benchmark harness.
- **Iteration.** `dotnet_profiler::iteration()`, one per Criterion iteration.
- **ExceptionThrown.** An instant marker per throw, with the exception type.

Phase and iteration markers are `MarkerScope`s that end on drop, or earlier with `end()`.

The design proposed CoreCLR event names (`GCStart`, `TypeLoad`, `ContentionStart`). Markers use
the activity names instead, so a marker and the stack entry for the same work have one name;
only `ExceptionThrown` matches its CoreCLR event.

### Counters

`dotnet_profiler::register_counters` adds a source that the drain thread calls every 10 ms. It
reports cumulative `(group, name, value)` triples and returns `false` once its runtime is gone
(`SharedGlobalState::new` registers one holding a `Weak` to its `RuntimeMetrics`). The capture
stores the increase per drain period. Only multithreaded builds register it: single-threaded
builds share `RuntimeMetrics` through executor-confined handles that the drain thread cannot read.

A group is one quantity in one unit, and its names break it down; an empty name means no
breakdown. The groups are `Cache hits` and `Cache misses` (one name per `CacheKind`),
`GC collections`, `GC pause µs`, `Monitor contentions` and `Monitor contention µs`. Groups in
different units are never summed. `dnprof firefox` draws one counter track per group, or one per
name with `--counter-detail`. `dnprof summary` prints each group's total with its largest parts.
Allocations are not counted; they are [sampled](#allocation-samples-and-events).

### Allocation samples and events

Counters say how many cache misses a run had. These records say where each one came from: each
carries the thread's VM stack and a frame-pointer walk, like a CPU sample.

- **Allocation samples.** `ObjectRef::new` (`crates/dotnet-value/src/object/mod.rs`) calls
  `dotnet_profiler::allocation(size, detail)` with `size_of::<ObjectInner>()` plus the storage's
  `size_bytes()`. Each thread counts bytes down to its next sample point, so an allocation that
  crosses no point costs one subtraction and one compare. Intervals between points are
  exponentially distributed with mean `DOTNET_RS_PROFILE_ALLOC_BYTES` (default 16384; `0` turns
  sampling off), which makes the points a Poisson process over allocated bytes: an object is hit in
  proportion to its size, whatever was allocated before it. A sample records `points × mean`
  bytes, an unbiased estimate, together with the object's size and its type name
  (`profiler_type_name`), which is formatted only for a sampled object. The object estimate is
  `Σ bytes / size`.
- **Events.** `dotnet_profiler::event(kind, detail)` records every occurrence, unsampled.
  `EventKind::CacheMiss` comes from `RuntimeMetrics::record_cache`
  (`crates/dotnet-metrics/src/lib.rs`), with the cache's key name as detail, so the events
  account for every miss the `Cache misses` counter group counts. `EventKind::TypeLoad` comes
  from `AssemblyLoader::locate_type` (`crates/dotnet-assemblies/src/resolution.rs`) when a type
  enters the loader's type cache, with the type's name.
- **Recording.** `signal::record_here` runs in ordinary code. It is `#[inline(never)]` and walks
  frame pointers from its caller's frame record, then writes the record (header, payload, native
  frames, VM stack) to the thread's `EventBuffer`, a vector behind a mutex that only the drain
  thread also takes, capped at 2^22 words per drain period. Records past the cap are counted as
  `dropped_events`. Off-CPU intervals use the same path. The signal handler's ring stays
  single-producer, and a record made in ordinary code never displaces a CPU sample, which matters
  at `ef_inmemory`'s rate of about 14,000 cache misses per second.

All three record kinds share the sample's header. The capture (format version 3) stores
`Thread.allocations` (time, bytes estimate, size, type, stack) and `Thread.events` (time, kind,
detail, stack), the sampling interval in the header, and the event kind names in
`Capture.event_kinds`.

### Identity and names

- **Methods.** `dotnet_profiler::MethodId(u32)` is interned in `build_method_info` and stored in
  `MethodInfo::profile_id`, a zero-sized field without the feature. Frames reach it through
  `MethodState::info_handle`, so publishing never hashes a `MethodDescription`.
  `intern_method(key, name, opcodes)` takes three closures. The key is
  `key_of(&(method, generics))`, a fixed-seed hash that agrees across threads. Each thread caches
  keys it has seen, so a repeat `build_method_info` (every benchmark iteration builds a new
  runtime) costs one hash and one lookup. On first sight per thread, the name is formatted with
  generic arguments (`MethodDescription`'s `Debug` omits type generics) and looked up in the
  global name table: one `MethodId` per distinct name in the capture. Native activations and the
  `Intrinsic` and `PInvoke` details intern through the same function, `profiler_method`
  (`crates/dotnet-vm/src/lib.rs`).
- **Opcodes.** The first interning of a name also records the opcode name of each instruction
  index into a shared opcode table. The capture cannot resolve them at export, because a
  `MethodInfo` and its `SharedGlobalState` can be dropped first. `profiler_method` reads the
  opcodes from the method's body on every path. Until slice 3 the native path passed none, and
  when a method ran natively before its IL body ran (EF's reflection), its frames later showed
  as `[il N]`.
- **Texts.** `text(|| …)` interns a formatted detail and is for cold sites. `static_text(&str)`
  is keyed by the string's address and length and is cheap enough for hot ones (the park wait
  kind, the GC phase).
- **Instruction positions.** dotnetdll 0.5.1 keeps instruction indices, not IL byte offsets. The
  profile reports indices. Mapping to C# lines needs portable-PDB sequence points keyed by byte
  offset, which is out of scope.

### Capture lifecycle

A capture is one state value:

```rust
enum Capture {
    Unconfigured,                // DOTNET_RS_PROFILE not read yet
    Disabled,                    // unset, or the recorder could not start
    Recording(Recorder),         // drain thread, registry, start instants
    Finished(Option<PathBuf>),   // the written file, or None if writing failed
}
```

`DOTNET_RS_PROFILE=<path>` starts recording at the first `SharedGlobalState::new`; `{pid}` in the
path is replaced by the process ID. `finish` deletes every timer, stops and joins the drain thread
after a last drain, and writes the file. The CLI's `finish_executor` calls it after the VM threads
stop, and an `atexit` hook calls it in any other process. The file is a self-describing
`serde_json` document (`dotnet_profiler::format`):

- header: command line, pid, interval, start and duration, and whether `debug_assertions` was on
  (slice 1; commit, features and Cargo profile are not recorded, but `profile_perf.sh`'s
  `command.txt` records them)
- string, method and activity tables
- per-thread samples as prefix-table stack indices with timestamps and CPU deltas; native frames
  stored as addresses
- off-CPU intervals, markers and counters
- module maps with build IDs
- quality counts: dropped samples, overflowed shadows, broken native chains, dropped markers

`dnprof` symbolizes and analyzes this file offline, so old captures can be re-exported when the
views improve.

## Output and views

### Firefox Profiler export

`dnprof firefox capture.json` writes a processed profile with `fxprof-processed-profile` 0.8,
the crate samply uses:

- Guest frames are `Frame::Label` with `FrameFlags::IS_JS`. Activities and native activations
  carry `IS_RELEVANT_FOR_JS`. Rust frames carry neither flag.
- Firefox Profiler's call-tree filter switches between views. "JavaScript" shows only the VM stack;
  "All frames" shows the mixed stack. The usual transforms work on both: invert, merge function,
  focus on subtree and focus on category.
- Categories: Managed (guest frames and activations), Interpreter (opcode leaves), Driver
  (`[transition]`, `[driver]`), Host (`[host]`, `[parked]`), and one per activity category, each
  with its own color. The activity graph then shows phases as colored bands instead of unlabeled
  spikes.
- There is one track per registered thread, named by role and OS thread ID: `main`,
  `dotnet thread` (a managed `Thread`), `dotnet pool worker`, `dotnet worker`,
  `dotnet finalizer` and `dotnet metadata N` (the rayon metadata workers). All markers share one
  schema (name, category, detail), so the marker search matches activity names and details.
  Counters get one track per group ([counters](#counters)).
- **Folded iterations.** A thread with more than one iteration marker also gets a synthetic thread,
  `<thread> iterations (×N)`, whose samples are re-based to the start of their iteration, with an
  `#n` marker per iteration. Its activity graph overlays all iterations and shows the typical
  iteration shape.
- **Diff (not built).** `dnprof firefox --diff before.json after.json` would emit before samples
  with weight −1 and after samples with weight +1, a mode `add_sample` supports, so the call tree
  ranks the stacks that grew.
- **Allocation and event tracks.** A thread with allocation samples gets a synthetic thread,
  `<thread> allocated bytes`, whose samples carry the byte estimates as weights
  (`WeightType::Bytes`; Firefox shows "Total Size (bytes)"), with `new <type>` as the leaf frame.
  Each event kind gets `<thread> cache misses` or `<thread> type loads`, weighted by count, with
  `miss <cache>` or `load <type>` as the leaf. The leaf inherits its caller's category, so the
  sidebar's category split says where the bytes or misses arose. Firefox's native allocation
  table is not used: `fxprof-processed-profile` 0.8 files every allocation sample under the
  process's first thread while each thread keeps its own stack table, so a second thread's
  allocations would point at the wrong stacks. The invert button turns these tracks into
  "by type" or "by cache" views, and the plain tree gives the guest call path.
- **Initial visibility.** Firefox hides threads it judges idle, which hid the synthetic tracks. The
  export marks as visible every thread with at least 5% of the busiest thread's CPU, with its
  derived tracks.
- `dnprof folded` writes folded stacks for Inferno: mixed by default, `--vm-only` for the VM
  stack, `--all-rust-frames` to keep std frames uncollapsed. `--weight alloc` weights stacks by
  estimated bytes and `--weight CacheMiss` or `--weight TypeLoad` by event count, each with its
  leaf (`new <type>`, `miss <cache>`, `load <type>`) appended; the default is `--weight cpu`.

### Text summary

`dnprof summary` prints fixed tables for the terminal and for agents that cannot drive the
Firefox UI. `--top` sets the rows per table and `--width` the function-name column. The tables:

- **capture** and **quality**: command, rate, duration, samples and CPU; dropped samples, broken
  and truncated chains, overflowed shadows, `host` and `driver` shares, uncut roots, plumbing
  left, publication gaps, dropped markers and events, and timer failures.
- **threads**: samples and CPU for the `--top` threads with the most CPU, then one line for the
  rest, counted by name (`dotnet finalizer ×3542`: a cold benchmark starts a VM per iteration).
- **category**: each sample counted toward its innermost activity's category, or else its VM
  entry's group (Interpreter, Transition, Driver, Parked, Host).
- **activities (inclusive)** with their top guest callers, and **hot Rust under innermost
  activity (self)**, each leaf with its nearest workspace caller (`leaf ← caller`).
- **VM entry**, **top entries** (opcode and other leaves, inclusive of the Rust below, with their
  hottest Rust leaves) and **hot Rust under VM entry (self)**.
- **Rust functions** and **guest methods**, inclusive and self.
- **host phases**: count, wall and CPU per phase and thread.
- **iterations**: for benchmark captures, the first iteration's wall and CPU against the later
  median, and the category split of each.
  Since slice 3 it also gives allocated bytes and each event kind's count per iteration.
- **off-CPU (wall)**, **markers** (count, wall, longest details) and **counters** (group totals
  with their largest parts).
- **allocations** and one table per **event kind** (`cache misses`, `type loads`): the total,
  then the records split four ways, each row with its top two entries of another dimension. The
  dimensions are the type or cache, the guest caller, the innermost activity or VM entry, and
  the Rust site. The Rust site is the nearest workspace function outside the recording layer
  (`ObjectRef::new`, `MemoryOps::alloc_*`, `Cache<…>`, `record_cache`, `locate_type`), shown as
  `site ← caller`.

An excerpt from the `linq_pipeline` benchmark capture:

```
quality  dropped=0 (0.0%)  broken-chains=0.0%  native-truncated=0.0%  overflowed=0.0%  host=1.1%  driver=0.8%
         uncut-roots=0  plumbing-left=0  publication-gaps=0  dropped-markers=0  dropped-events=0  timer-failures=0
iterations on main (1923476): 5  first wall=507.3ms cpu=505.0ms  later median wall=504.5ms cpu/iteration=501.2ms
  category                                      first   later
  Interpreter (opcodes)                          94.9%   95.6%
  Transition (native, exception, invoke steps)    2.2%    1.8%
  Driver (between steps)                          0.8%    0.8%
```

### Custom viewer: deferred

Build custom views only for questions that slices 1–3 cannot answer in Firefox Profiler on real
work. Candidates are:

- a guest-method × activity-category matrix
- a per-method instruction listing annotated with samples
- a cross-thread stop-the-world view (time to safepoint per thread)
- per-phase distributions across iterations rather than a single folded overlay

A custom viewer would read the same capture file.

## Cost and lanes

- **Feature.** The new `dotnet-profiler` crate has a `profiler` feature. Every instrumented crate
  depends on it unconditionally and forwards the feature, as with `dotnet-metrics`. With the
  feature off, `MethodId`, `ThreadRegistration` and the activity guard are zero-sized, every entry point is an empty
  `#[inline(always)]` function, and a `static_assertions` test checks the sizes.
- **Default lane.** Contains no profiler code. Each slice confirms that by comparing `bench-fat`
  builds of HEAD and the slice function by function, and slice 1 also with a matched Criterion
  run of `arithmetic`, `dispatch` and `string` (the string case is included because of its
  documented code-placement sensitivity). A scope that is only bound to a local compiles away
  in the stub; an explicit `drop(scope)` does not pass clippy's `drop_non_drop` there, and an
  empty `Drop` impl on the stub changes codegen, so a scope that must end early calls
  `MarkerScope::end()`. A value computed only for the profiler is gated on
  `dotnet_profiler::ENABLED` (the park wait detail).
- **Profiler lane.** It needs its own `CARGO_TARGET_DIR` and Criterion home and is never compared
  with default, ST or instrumented timings. It pays two kinds of cost:
  - per-instruction and per-scope publication stores
  - per-sample signal delivery and frame walk: a fixed cost per sample, which shrinks as the rate
    drops

  The target is at most 10% median wall overhead at 1 kHz. Slice 1 measured 1–3% on its four
  cases ([results](#slice-1-results-2026-12-14)), slice 2, with activities and activations,
  1.4–4.8% ([results](#slice-2-results-2026-12-14)), and slice 3, with allocation samples and
  events, 1.5–5.9% ([results](#slice-3-results-2026-12-14)), so instruction positions stay per
  instruction.
  If a later case breaks the target, fall back to per-burst instruction positions and say so in
  the capture header.
- **Quality report.** Each export prints the following, in the spirit of `profile_perf.sh`'s
  `quality.txt`:
  - samples per thread
  - dropped samples
  - overflowed shadows
  - broken native chains
  - dropped markers and dropped events (off-CPU intervals, allocation samples and events)
  - the share of samples cut at no anchor (`Host`)
  - the share whose leaf is a guest frame with no opcode leaf (a publication gap)

## Integration

- **`dotnet-profiler`** depends only on `libc`, `serde` and `serde_json` (`libc` and `serde_json`
  only with the feature), so `dotnet-vm-data`,
  `dotnet-assemblies`, `dotnet-runtime-resolver`, `dotnet-exceptions`, `dotnet-pinvoke`,
  `dotnet-value` and `dotnet-vm` can all call it. `fxprof-processed-profile`, `addr2line` and
  `object` stay in the offline `dnprof` tool (crate `dotnet-profiler-cli`).
- **`dotnet-cli`** registers its thread, marks the `setup`, `run` and `teardown` phases in
  `run_cli`, names and registers the rayon metadata workers, and finishes the capture in
  `finish_executor`. `SharedGlobalState::new` starts the capture from `DOTNET_RS_PROFILE`.
- **`dotnet-benchmarks`** registers its thread and marks `setup` in `prepare_repeated` and
  `teardown` when `BenchmarkExecutor` drops, plus an iteration marker per
  `RepeatedBenchmark::run`. The cold-run path (`cold_run_observed`) marks `setup` and `run`. The `atexit` hook
  finishes the capture when the bench process exits.
- **`profile_perf.sh --backend vm`.** It reuses the script's target selection, untraced prewarm,
  frame-pointer `RUSTFLAGS`, `profiling` profile and `command.txt` manifest. It adds the
  `profiler` feature, builds in `target/vm-profiler` with `CRITERION_HOME` under it, builds `dnprof`
  there, and records with `DOTNET_RS_PROFILE=<output>/capture-{pid}.json`. Bench mode defaults to
  Criterion's `--profile-time 10` loop, so no profiler-lane timing is stored. A run writes
  `capture.json`, `capture.firefox.json`, `summary.txt` and `quality.txt` (the summary's header
  lines). It also writes folded stacks and flamegraphs twice, VM-only and mixed. The manifest
  records the workspace commit, which the capture header does not. Usage is in
  [BENCHMARK_WORKFLOW.md](../BENCHMARK_WORKFLOW.md#backend-vm).
- **No changes** to the tracer, `InstructionRingBuffer` or `bench-instrumentation`. The tracer
  allocates a `String` per event and serves logs; the profiler is a separate mechanism.

## Slices

### 1. Mixed stacks end to end

Start with the signal gate, because the rest of the slice depends on it. The gate is an audit that
the code a `SIGPROF` can interrupt tolerates `EINTR`:

- **Host waits.** `WakeEndpoint` and the thread-manager condvars wait in condition loops, which
  already handle spurious wakeups.
- **`parking_lot`** waits.
- **`std::thread::sleep`**, which retries on `EINTR`.
- **File I/O through `std`**, whose `read_to_end` and `write_all` retry on `Interrupted`.
- **P/Invoke targets through libffi.** These are the least controlled case.

With `SA_RESTART`, Linux restarts most blocking calls. `nanosleep`, `epoll_wait` and `poll` return
`EINTR` regardless (signal(7)). The gate also measures the per-sample signal cost.

Then build:

- the `dotnet-profiler` crate
- guest-region publication (frames only) with anchors
- timers, the handler, rings and the drain thread
- `MethodId` interning and the capture writer
- `dnprof firefox` and `dnprof summary` with guest frames, opcode leaves and spliced, collapsed
  Rust frames

Exit:

- Mixed-stack and VM-only views exist for `dispatch`, `generics`, `linq_pipeline` and
  `ef_inmemory`.
- Every caller→callee edge in sampled guest stacks of a small deterministic fixture appears in the
  tracer's `method_entry` log for the same fixture. The guest depth published at each transition
  boundary equals `FrameStack::len()`; the profiler lane checks this with a debug assertion.
- No sample with an opcode leaf has `step_normal`, `drive_segment` or `run_inner` among its
  spliced Rust frames.
- The broken-chain and dropped-sample shares are reported. The Rust-frame self-time ranking of
  one case agrees with a `profile_perf.sh` capture of the same case, after the VM-stack plumbing
  frames are removed from the latter.
- Default-lane timing is unchanged, and profiler-lane overhead is reported for each case.

If the gate fails, record why. Fall back to a wall-clock sampler thread that reads each
thread's shadow from outside: per-slot sequence words, longest-consistent-prefix reads, and
truncated samples counted. That fallback produces VM stacks without Rust frames, so the
[sampling decision](#decisions) has to be revisited.

#### Slice 1 results (2026-12-14)

Measured on a Ryzen 9 9900X, kernel `CONFIG_HZ=1000`, profiler lane built with
`RUSTFLAGS=-Cforce-frame-pointers=yes --profile profiling --features profiler` in
`target/vm-profiler`.

- **Views.** `dnprof firefox` and `dnprof summary` produce both views for all four cases. Capture
  quality, single runs at 1 kHz:

  | case | samples | dropped | broken chains | host | driver | uncut roots | plumbing left |
  |---|---|---|---|---|---|---|---|
  | `dispatch` | 385 | 0 | 0 | 1.3% | 4.2% | 0 | 0 |
  | `generics` | 9,932 | 0 | 0 | 0.9% | 1.8% | 0 | 0 |
  | `linq_pipeline` | 537 | 0 | 0 | 2.0% | 0.4% | 0 | 0 |
  | `ef_inmemory` | 2,119 | 0 | 0 | 7.8% | 0.8% | 0 | 0 |

  "Plumbing left" counts opcode-leaf samples that still contain a plumbing frame after the cut.
  "Uncut roots" counts multi-frame chains without one; a lone leaf is a callee caught in its
  prologue before it pushed a frame record, and is not counted.
- **Guest edges.** One `linq_pipeline` process recorded both a capture and the tracer's
  `→ CALL` log (`RUST_LOG=method=debug`). All 75 distinct caller→callee edges in sampled guest
  stacks appear among the 133 traced edges, compared as `Type::Method` with generic arguments and
  parameters removed. Swapping caller and callee as a negative control leaves 3 of 75 in the trace,
  all pairs that call each other. The depth `debug_assert` held across the `dotnet-cli` suite run
  with recording on (691 of 693 passed; the two failures assert exact stderr and see the
  recorder's "wrote" line).
- **Rust ranking.** In a single `generics` run sampled at once by the recorder (9,300 samples) and
  `perf record -e task-clock` (37,551 samples), the leaf-symbol self-time rankings share 13 of the
  top 15 entries and each top entry's share agrees within 0.4 points, after plumbing symbols are
  removed from both. The remaining distance is mostly libc: perf leaves those addresses
  unsymbolized. `profile_perf.sh`'s default `cycles:u` event disagrees with both time-based
  samplers on this machine: it doubles `EvalStackOps::push`/`pop_safe` and puts
  `sip::Hasher::write` at a ninth of their share. Precise sampling (IBS) needs
  `perf_event_paranoid` ≤ 1, so which side the skid favours was not settled.
- **Profiler-lane overhead.** Median wall time against the same lane built without the feature
  (9 runs; 4 for `generics`):

  | case | feature built, idle | recording 1 kHz | recording 4 kHz |
  |---|---|---|---|
  | `dispatch` (401 ms) | +0.5% | +2.8% | +3.0% |
  | `linq_pipeline` (547 ms) | −1.0% | +1.2% | +1.5% |
  | `ef_inmemory` (1,891 ms) | +0.0% | +2.1% | +2.0% |
  | `generics` (9,254 ms) | +0.4% | +1.1% | +1.0% |

  The 4 kHz column costs the same as 1 kHz because the tick caps the delivered rate (see
  [Sampling](#sampling-per-thread-cpu-timers-and-an-in-thread-handler)). The per-sample cost is
  below run-to-run noise: on `generics`, 1 kHz against 10 Hz adds 25 ms of user+sys CPU over
  9,204 samples (≤ 3 µs each) with a ±100 ms spread, system time does not rise, and perf puts the
  profiler's own symbols at 0.03% of user cycles. Recording cost is therefore mostly per run: on
  `dispatch` its ~400 samples account for at most 1.2 ms of the 9 ms. The rest is per-run work
  (timer and drain-thread setup, listing loaded objects, writing the capture) and was not broken
  down further.
- **Default lane.** HEAD (d04982e2) and the slice 1 tree were built at matched `bench-fat`
  settings, and both the `dotnet-rs` and `end_to_end` binaries were compared function by function.
  Every VM function is instruction-identical, including `step_normal`, `run_outcome` and
  `run_inner`. The remaining differences are std and libffi call targets, path-string constants
  and padding. The new dependency changes symbol hashes and therefore the fat-LTO link order.
  Criterion (30 samples, alternating rounds against a HEAD baseline) shows:
  - `arithmetic` and `dispatch` unchanged, within the ±1.5% HEAD shows against itself;
  - `string` 3.6% slower in three rounds with both trees at same-length paths (330 ms against
    314–319 ms).

  The `string` hot loop, `intrinsic_string_is_null_or_white_space`, is instruction-identical but
  now starts 16 bytes into a 64-byte line instead of on a line boundary. This is the placement
  effect recorded in Plans 30 and 31, not profiler code, and no layout change was made.

### 2. Activities, markers, phases, off-CPU time and counters

Add the activity scopes in the [appendix](#appendix-initial-hook-sites), native activations in the
guest region, off-CPU intervals, markers, host phases, iteration folding and counter tracks.

Exit: a written walkthrough of `linq_pipeline` and `ef_inmemory`. For the largest non-interpreter
categories it names the responsible guest callers and the hottest Rust functions under each. It
must state whether the first-use/steady-state split changes how the 28a warm ranking should be
read, and whether the Arc/Weak self share concentrates under particular activities or opcodes.

#### Slice 2 results (2026-12-14)

Same machine and profiler lane as slice 1. Shares are of sampled CPU time. Two kinds of capture:

- **CLI runs:** `DOTNET_RS_PROFILE=<path> target/vm-profiler/profiling/dotnet-rs <fixture>.dll`.
- **Benchmark runs:** `DOTNET_RS_PROFILE=<path> cargo bench -p dotnet-benchmarks --features
  profiler --profile profiling --bench end_to_end -- <case> --profile-time <s>`, with the lane's
  `RUSTFLAGS` and `CARGO_TARGET_DIR`.

| capture | samples | threads | iterations | dropped | broken chains, uncut roots, plumbing left, publication gaps |
|---|---|---|---|---|---|
| `linq_pipeline` CLI | 553 | 6 | — | 0 | 0 |
| `ef_inmemory` CLI | 1,979 | 6 | — | 0 | 0 |
| `linq_pipeline` bench, 3 s | 2,508 | 6 | 5 | 0 | 0 |
| `ef_inmemory` bench, 12 s | 11,056 | 7 | 6 | 3 | 0 |

The CLI runs have a main thread, four `dotnet metadata` workers and a finalizer. Each benchmark
iteration starts a new finalizer thread.

**`linq_pipeline` (CLI, 563 ms CPU).** By category: Interpreter 85.8%, Host 6.2%, Loader 3.6%,
Transition 2.1%, Call 1.1%, GC 0.9%.

- **Loader.** `AssemblyLoad` is 3.6%, 34 of its 36 ms in `System.Private.CoreLib`. Under it,
  `MetadataParse` is 3.0%: the hottest leaves are `memcpy` ← dotnetdll `read_impl` and
  `Vec::resize` ← `decode_params`. The metadata workers spend 32 ms of CPU on their own tracks.
- **Host.** At 6.2% (10.7% counting the Rust under `[host]`), this is setup outside any segment.
  It is led by `Box::new` ← `MethodType::from_sig` and thread creation.
- **Call.** All of it is `Intrinsic` (1.1%). Most of that is under
  `DotnetRs.Array::Copy(DotnetRs.Array, int, DotnetRs.Array, int, int)`, which copies element by
  element through `GetValue(int)`.
- **GC.** There are 4 collections with 4.6 ms of pause, and `sweep` is the longest phase.
  `GcSafepoint` (3.9 ms off-CPU) is the finalizer thread held during those collections.

**`ef_inmemory` (CLI, 2,029 ms CPU).** By category: Interpreter 77.1%, GC 5.6%, Call 4.1%, Host
3.6%, Transition 3.0%, TypeSystem 2.8%, Loader 2.6%. The largest guest subtrees are EF static
constructors.

- **GC.** `GcPhase` is 4.4%, split between mark 42%, mark objects 20%, trace dependents 19% and
  sweep 15%. Its hottest leaves are `ArenaLease::drop`, `GcPtr` drops of `HeapStorage` and
  `Resolution`, `lease_under_lock` and `FieldBytes::parts`. `GcCollect` outside its phases is
  1.2%, mostly `cross_arena::try_acquire_lease`. There are 9 collections with 79.6 ms of pause.
  Collections run between segments, so they have no guest caller.
- **Static constructors.** 29.1% of CPU runs under guest `.cctor`s, almost all of it in EF's
  `EnumerableMethods` (19.5%) and `QueryableMethods` (6.9%). Both match LINQ methods by
  reflection; see first use below.
- **Call.** This is `Intrinsic` at 4.1%, mostly reflection: `get_IsValueType`, `GetParameters`,
  `Array.SetValue` and `MakeGenericType`. The top guest caller is EF's
  `QueryableMethods/<>c__DisplayClass210_2::<.cctor>b__72(MethodInfo)`, a predicate EF's static
  constructor runs over every `Queryable` method (11% of `Intrinsic`). The hottest leaves are
  `ResolutionS` and `GenericLookup` Arc clones, an Arc drop in `runtime_type_intrinsic_call`, and
  `nested_type_name` formatting.
- **Transition.** At 3.0%, the leaves are `WakeSource::notify` (a syscall), a `GenericLookup`
  clone and `type_name` allocation.
- **TypeSystem.** `VmtResolve` is 1.5%, with `malloc` in `find_override_implementation` and
  `nested_type_name`. `MethodInfoBuild` is 1.1%, but 18 of its 23 ms is the profiler's own
  first-sight interning; see self-cost below.
- **Host.** At 3.6%, the leaves are `mprotect` and `sysmalloc` under `MethodType::from_sig` and
  `decode_methods` on the metadata workers, and the unlock in
  `shared_reflection_index_get_or_insert`.
- **Off-CPU.** `GcSafepoint` is 52.2 ms across 122 waits. `Park` with the `canonical request`
  detail is 25.0 ms across 8,463 parks, about 3 µs each. Those parks sit under reflection
  `[operation]` activations in EF static constructors and `ParameterInfo::get_ParameterType`.
  The cost is the park count, not the wait.
- **Counters.** 34,651 cache misses (10,244 of them `method_info`) against 2.06 M hits.

**Arc/Weak self time** uses 28a's leaf rule (`^<?alloc::sync::(?:Arc|Weak)<`) on the benchmark
captures, with `dnprof folded --all-rust-frames`. Entry and caller shares are fractions of the
Arc/Weak self time:

| case | Arc/Weak self (28a) | innermost activity or entry | nearest workspace caller |
|---|---|---|---|
| `linq_pipeline` | 45.9% (48.86%) | `[LoadField]` 39.6, `[CallVirtual]` 31.2, `[StoreField]` 5.9, `[Call]` 4.6 | `ResolutionS::clone` 26.6, `GenericLookup::clone` 9.4, `ldfld` 7.5 |
| `ef_inmemory` | 32.7% (40.80%) | `[CallVirtual]` 25.6, `[LoadField]` 20.1, `[Call]` 17.6, `[StoreField]` 5.1, `<Intrinsic>` 4.1 | `ResolutionS::clone` 23.1, `GenericLookup::clone` 12.1, `unified_dispatch_common` 4.8 |

The share concentrates under field-access and call opcodes. Activities hold little of it:
`Intrinsic` is the largest at 4.1% in `ef_inmemory`, and first-use activities hold less. 28a
measured perf `cycles`, and slice 1 found that event ranks short functions differently from CPU
time on this machine, so only the ordering is compared here.

The single largest caller of those clones is `VesContext::current_context`
(`crates/dotnet-vm/src/stack/resolution_ops_impl.rs`). It builds a `ResolutionContext` by
cloning the shared resolution state, the frame's `source_resolution`, the method's parent type
and the method description, on every call. Inclusive of what it calls, it is 5.7% of `linq_pipeline` benchmark CPU and 4.1% of
`ef_inmemory`'s. This is the individually removable clone that 28a's proxy could not name.
Its doc comment defers a per-frame cache until "profiling on representative workloads ever
shows this method as a real hot spot".

**First use against steady state.** Each `end_to_end` iteration builds a new runtime, so every
iteration repeats per-runtime first use. Cache misses per iteration match a cold CLI run: 373
against 396 for `linq_pipeline`, and 34,656 against 34,651 for `ef_inmemory`. Because first use
repeats, the first iteration barely differs from the later ones:

| case | first iteration | later median | VM first-use categories, later iterations | under a guest `.cctor` |
|---|---|---|---|---|
| `linq_pipeline` | 507.3 ms | 504.5 ms (−0.6%) | TypeSystem 0.1%, Init and Loader < 0.1% | 0.0% |
| `ef_inmemory` | 1,909.8 ms | 1,862.8 ms (−2.5%) | TypeSystem 1.7%, Init 0.2% | 31.5% |

The VM's own first-use work is small: at most about 2% of iteration CPU in the TypeSystem, Init
and Loader scopes. Misses in unscoped caches (`hierarchy`, `shared_runtime_types` and others)
are counted but not attributed, so that is a lower bound. Guest first use is not small. In
`ef_inmemory`, 31.5% of benchmark CPU (29.1% of the CLI run) runs under static constructors that
every new runtime reruns. Of that, 21.0% is EF's `EnumerableMethods::.cctor()` and 7.5% is
`QueryableMethods::.cctor()`, both scanning `Enumerable` and `Queryable` methods through
reflection. Static constructors hold 52% of the capture's `Intrinsic` time. The CLR runs them
once per process.

For reading the 28a warm ranking, this means:

- **`linq_pipeline`** is steady state.
- **`ef_inmemory`** "warm" iterations are about one third EF static initialization, which a
  long-lived CLR process would not repeat. The Arc/Weak ranking still holds there: Arc/Weak self
  is 34.3% of CPU inside those constructors and 31.9% outside, under the same opcodes, because the
  constructors are interpreted guest code. Work that speeds up reflection or static
  initialization will show in this benchmark more than in a long-running EF application.

**Leads for later plans.** These were found here and not acted on in this slice:

- **`current_context` clones**, above.
- **`TypeDescription::type_name()`** (`crates/dotnet-types/src/lib.rs`) formats a `String`
  through `nested_type_name` on hot paths. Inclusive, it is 6.3% of `linq_pipeline` benchmark
  CPU and 6.8% of `ef_inmemory`'s. The largest caller is `IntrinsicRegistry::build_method_key`
  (`crates/dotnet-vm/src/intrinsics/mod.rs`), at 3.6% and 5.3%. It runs on every
  `classify_intrinsic_with_signature` from `dispatch_resolved_method`, and also calls
  `canonical_type_name` and `replace('/', "+")`. Other callers are the `ldfld` and `stfld`
  handlers, which compare `field.parent.type_name()` with `"System.String"` and the raw-data type
  names (`crates/dotnet-vm/src/instructions/objects/fields.rs`), plus `resolved_types_equal`,
  `reflection_index_field` and `find_override_implementation`.
- **Canonical-request parks.** One `ef_inmemory` run has 8,463 parks of about 3 µs each. Each
  one is a full scheduler park and wake, with `WakeSource::notify` syscalls in `[transition]`.
- **GC phase cost** on `ef_inmemory`: cross-arena lease acquire and drop, and per-object `GcPtr`
  drops in sweep.
- **Metadata parse** copies (`memcpy` in dotnetdll `read_impl`, `Vec::resize` in
  `decode_params`). These are startup only.
- **`Array.Copy`** copies element by element through `GetValue(int)`.

**Profiler self-cost and attribution fixes.**

- **Misattributed frames.** When a publication or activity-opening function is inlined, LLVM gives
  the call that follows it the inlined function's debug location. The callee's frame (an opcode
  handler, `finalize_arena`) therefore symbolized as `guest::instruction`, `with_current` or
  `ActivityScope::open`. The profiler calls back into workspace code only through closures, so
  `dnprof` (`resolve::drop_misattributed`) drops a publication frame whose callee is workspace
  code reached without one. Profiler frames in the `linq_pipeline` CLI capture fell from 40 ms to
  4 ms, and the hidden handlers returned under their opcodes.
- **Republish.** The first slice 2 version merged frames and activations into a thread-local
  vector on every republish, costing 18 ms in `ef_inmemory`. The `Region` merge reads only the
  entries above the highest unchanged one and costs 5 ms.
- **Interning.** `ef_inmemory` builds about 10,000 `MethodInfo`s. First-sight name formatting and
  opcode collection cost about 18 ms per thread, and keyed lookups make later iterations nearly
  free: 19 ms over the 6-iteration benchmark capture. Read `MethodInfoBuild` with that subtracted
  (about 7 ms per iteration).
- **Overhead.** Median wall time against the lane built without the feature (9 runs; 4 for
  `generics`):

  | case | feature built, idle | recording 1 kHz | slice 1, recording 1 kHz |
  |---|---|---|---|
  | `dispatch` (400 ms) | +1.9% | +4.8% | +2.8% |
  | `linq_pipeline` (545 ms) | +0.4% | +3.1% | +1.2% |
  | `ef_inmemory` (1,902 ms) | −0.1% | +3.5% | +2.1% |
  | `generics` (9,271 ms) | +1.9% | +1.4% | +1.1% |

  All four are within the 10% target.
- **Default lane.** HEAD (d04982e2) and the slice 2 tree were compared at matched `bench-fat`
  settings, as in slice 1. 3,815 of 3,848 shared functions are instruction-identical, including
  `step_normal`, `run_outcome`, `run_inner` and `native_park`. The rest fall into three groups:
  - **Expected new code:** worker thread names in `spawn_owner_inner` and
    `threading_start_managed`; CLI phases and the rayon `start_handler` in `run_cli`;
    `NativeInitWait::kind`; and registration in `SharedGlobalState::new` and `Executor::run`.
  - **Register allocation only**, with the same operations: `dispatch_intrinsic_constructor`
    (+16 instructions), `dispatch_resolved_method` (one fewer stack reload) and
    `RuntimeType::format_name` (−2).
  - **std, libffi and padding.**

  An earlier version changed seven VM functions. The cause was the stub's empty `Drop` impls,
  which existed only to satisfy clippy's `drop_non_drop`. They were replaced by
  `MarkerScope::end()`, and the profiler-only park wait detail was gated on `ENABLED`.

### 3. Attributed events

Add allocation samples at `ObjectRef::new`, with byte-interval sampling so the cost is bounded.
Add type-load and cache-miss events with their VM stacks.

Exit: allocation-by-guest-stack and miss-by-guest-stack views for the four slice 1 cases.

#### Slice 3 results (2026-12-14)

The mechanism is described in [Allocation samples and events](#allocation-samples-and-events), the
views in [Firefox Profiler export](#firefox-profiler-export) and [Text summary](#text-summary).
The plan named Firefox Profiler's allocation track; the export uses weighted synthetic threads
instead, because `fxprof-processed-profile` files allocations under the wrong thread's stacks.

**Captures** at the 16 KiB default, made with the [slice 2 commands](#slice-2-results-2026-12-14).
The fixture path must be absolute; a relative one fails with `failed to scan app directory ''`.
The views below come from `dnprof summary`, `dnprof folded --weight alloc|CacheMiss|TypeLoad`
and the Firefox export.

| capture | CPU samples | allocation samples | estimated bytes | cache misses | type loads |
|---|---|---|---|---|---|
| `dispatch` | 444 | 0 | — | 29 | 10 |
| `generics` | 9,923 | 0 | — | 47 | 17 |
| `linq_pipeline` | 596 | 262 | 4.3 MB | 396 | 173 |
| `ef_inmemory` | 2,145 | 615 | 10.1 MB | 34,683 | 3,007 |
| `linq_pipeline` benchmark (3 s) | 2,659 | 1,294 | 21.3 MB | 1,864 | 225 |
| `ef_inmemory` benchmark (12 s, 5 iterations) | 9,875 | 3,108 | 51.2 MB | 173,383 | 3,183 |

In every capture the cache-miss events equal the `Cache misses` counter total, and no record was
dropped. `dispatch` and `generics` allocate almost nothing: at a 512-byte interval each takes a
single sample. The `ef_inmemory` benchmark capture is 19.9 MB (12.3 MB in slice 2).

**Views for the four slice 1 cases** (CLI captures; shares are of estimated bytes, misses or
loads):

- **`dispatch`** samples no allocation. Its 29 misses are all first use: `method_info` 8 and
  `value_type` 5, mostly under `Program::Main()` (45%), plus `has_finalizer` and
  `instance_field_layout` under each `*Worker::.ctor()` `[operation]`.
  Its 10 type loads are the worker types and their attributes.
- **`generics`** has the same shape: 47 misses, led by `method_info` (11) and `layout` (9) under the
  `MulticastDelegate<int, int, int>` constructor and `Program/<>c::.cctor()`, and 17 type loads.
  Its 9.3 s is steady-state interpretation that neither allocates nor misses.
- **`linq_pipeline`**: 90.5% of its 4.3 MB is boxed `Int32`, all in `[BoxValue]`:
  `GenericEqualityComparer<int>.Equals` 46.9%, `GenericEqualityComparer<int>.GetHashCode` 17.9%,
  `Lookup<int, int>.InternalGetHashCode` 17.9% and `FallbackComparer<int>.Compare` 7.6%. Its 396
  misses spread over LINQ's generic instantiations (`method_info` 30%). 31 of its 173 type loads
  are under `ArgumentOutOfRangeException.ThrowIfNegative<int>`, 30 of them inside
  `<StaticConstrainedResolve>`.
- **`ef_inmemory`** ranks the same leaders in the CLI capture and the benchmark capture, which has
  five times the samples and is described next.

**`ef_inmemory` benchmark views.** Shares are of the capture's estimated bytes or misses.

- **Bytes by type:** `[System.Runtime]System.Type[]` 10.3%, `DotnetRs.ParameterInfo` 8.5%,
  `System.Type[]` 5.8%, `object[]` 5.2%, `DotnetRs.RuntimeType` 4.3%, boxed `Int32` 4.3%.
- **Bytes by guest caller:** EF's `EnumerableMethods/<>c__DisplayClass210_2::<.cctor>b__72`, a
  method-matching lambda, is 11.7% (`ParameterInfo` 5.3%, `Type[]` 3.8%). Under it and its
  `QueryableMethods` counterpart `<>c__DisplayClass191_2::<.cctor>b__65`, the LINQ it calls
  allocates on every call: `Enumerable.Select<ParameterInfo, Type>` (4.0%),
  `Enumerable.SequenceEqual<Type>` (3.9%, all of it the comparer) and
  `SZArrayHelper<Type>.GetEnumerator` (3.3%). In all, 44.8% of bytes are allocated under a guest
  static constructor: 30.2% under `EnumerableMethods::.cctor()` and 11.1% under
  `QueryableMethods::.cctor()`. Static constructors hold 31.5% of CPU
  ([slice 2](#slice-2-results-2026-12-14)).
- **Bytes by innermost activity or VM entry:** `<Intrinsic>` 27.2%, `[NewArray]` 24.2%,
  `[NewObject]` 23.6%, `[BoxValue]` 13.3%.
- **Misses by cache:** `method_info` 29.6% (`GlobalCaches::get_method_info`), `vmt` 11.7%,
  `hierarchy` 11.3%, `instance_field_layout` 8.6%, `layout` 8.3%, `shared_runtime_types` 7.4%.
  Static constructors hold only 10.1% of misses.
- **Misses by guest caller:** `ConventionSet::Add` 8.1%, nearly all of it `hierarchy` misses
  under `[IsInstance]`. 10.7% have no guest frame, mostly `shared_runtime_types` and
  `shared_runtime_methods`.
- **Type loads by Rust site:** `AssemblyLoader::find_concrete_type` 44.9%, `locate_type` (direct)
  17.9%, `locate_method` 14.9%.

**Per iteration.** The summary's new rows for the `ef_inmemory` benchmark:

```
  per iteration                                  first  later median
  allocated (estimated)                         9.3 MB        9.6 MB
  cache misses                                   30966         30966
  type loads                                      3001            43
```

Every iteration repeats every cache miss, because the VM caches belong to the runtime each
iteration rebuilds, while type loads stop after the first, because the assembly loader is shared.
This is the per-runtime first use slice 2 found through counters, now with stacks.

**Leads for later plans.** Recorded, not acted on:

- **Comparer instances.** The `EqualityComparer<T>.Default` and `Comparer<T>.Default` intrinsics
  (`instantiate_comparer`, `crates/dotnet-intrinsics-core/src/math.rs`) allocate a new comparer
  on every call: 7.3% of the `ef_inmemory` benchmark's bytes. The CLR creates each once and keeps
  it in a static field.
- **Boxing for null tests in generic code.** C# `x == null` on an unconstrained type parameter
  compiles to `box` followed by a branch, which the JIT folds away for value types; the
  interpreter allocates. In `linq_pipeline`, `Lookup<int, int>.InternalGetHashCode`
  (`key == null`) is 17.9% of bytes. In `ef_inmemory`, `Dictionary` and `ConcurrentDictionary`
  with value-type keys box 2.7% of bytes in `[BoxValue]`, presumably through the same check; their
  IL was not read. ECMA-335 defines the result of boxing a non-nullable value type as non-null, so
  a `box` whose only use is a null test needs no object.
- **Support comparers.** `DotnetRs.Comparers.Equality.GenericEqualityComparer<T>`
  (`crates/dotnet-assemblies/src/support/Comparers/Equality.cs`) tests `x != null` and
  `y != null` and then calls `x.Equals((object?)y)`, so comparing two value types boxes up to
  three times, and its `GetHashCode` boxes through `obj?.`. `Ordering.FallbackComparer<T>.Compare`
  boxes through `ReferenceEquals` and `is IComparable<T>`. These are 72.4% of `linq_pipeline`'s
  bytes and 5.4% of `ef_inmemory`'s (EF's `ServiceIdentifier` and `ServiceCacheKey` keys,
  `ushort`, `int`). The CLR's `GenericEqualityComparer<T>` calls `IEquatable<T>.Equals` without
  boxing, and `Comparer<int>.Default` is a `GenericComparer<int>`.
- **`GetParameters`.** `MethodBase.GetParameters` (`runtime_method_info_intrinsic_call`,
  `crates/dotnet-intrinsics-reflection/src/methods.rs`) allocates new `DotnetRs.ParameterInfo`
  objects and a new array on every call: 12.3% of bytes, nearly all from EF's static
  constructors. The CLR caches the `ParameterInfo` objects per method and copies only the array.
- **Two names for one type.** The bytes-by-type table lists `[System.Runtime]System.Type[]` and
  `System.Type[]` separately. The first is an array whose element is still EF's `TypeRef` into
  the `System.Runtime` facade; the second's element is the resolved definition. Whether the two
  compare equal as `ConcreteType` cache keys was not checked; if not, every cache keyed by them
  fills twice.
- **Per-iteration misses** in the `ef_inmemory` benchmark: `method_info` alone misses 51,300
  times in the capture, about 9,000 per iteration. Caches shared across runtimes would remove most
  misses from "warm" iterations, as the shared loader does for type loads. A long-running process
  pays them once, so this matters mainly for reading the benchmark.

**Profiler self-cost.**

- **Overhead.** Median wall time against the lane built without the feature (9 runs; 4 for
  `generics`):

  | case | feature built, idle | recording 1 kHz | recording, allocation sampling off | slice 2, recording |
  |---|---|---|---|---|
  | `dispatch` (409 ms) | +1.3% | +5.0% | +5.0% | +4.8% |
  | `linq_pipeline` (552 ms) | +1.5% | +3.7% | +2.0% | +3.1% |
  | `ef_inmemory` (1,890 ms) | +2.0% | +5.9% | +5.9% | +3.5% |
  | `generics` (9,380 ms) | +1.4% | +1.5% | +2.0% | +1.4% |

  All four are within the 10% target. Allocation sampling at 16 KiB costs nothing measurable:
  turning it off moves the median by at most 1.7 points, in both directions. In the
  `ef_inmemory` capture, profiler code is 2.35% of CPU: first-sight method interning 1.13% (as in
  slice 2), the 34,683 cache-miss events 0.63%, and allocation sampling 0.09%. The capture is
  9.0 MB (4.7 MB in slice 2) and takes 9 ms to write at exit. Those account for about half of
  `ef_inmemory`'s rise from 3.5% to 5.9%. The baseline's own median moved 3% between two sessions
  (1,890 and 1,954 ms), and a rerun put the idle cost at +1.4%, so the remainder is within the
  spread. Nothing new runs when the feature is built but idle: `allocation` and `event` read a
  thread-local and find no registered thread.
- **Interval.** On the `ef_inmemory` CLI run, intervals of 64, 16 and 4 KiB cost the same within
  noise (5 runs each). 16 KiB gives 615 samples per run, which puts the standard error of a 5%
  share under one point, and keeps the capture smaller than 4 KiB would.
- **Dropped records.** `dnprof summary`'s quality line now also prints `dropped-markers` and
  `dropped-events`; both were in the capture but not reported. Both are zero in every capture
  above.

- **Default lane.** HEAD (9c95a1f3) and the slice 3 tree were compared at `bench-fat`, as in
  slices 1 and 2. 3,824 of 3,851 shared functions are instruction-identical, including
  `step_normal`, `run_outcome`, `run_inner`, `native_park`, `ObjectRef::new`, `locate_type`,
  `locate_type_ref` and every function that inlines `record_cache`. The other 27 are `main` (a
  different call address into std), std and core functions (panic, backtrace, environment,
  allocation errors, `available_parallelism`), libffi, and `drop_in_place<HandlerKind>`, which
  differs only in padding.
- **Checks.** Workspace tests (1,631), and the `dotnet-vm` and `dotnet-profiler` tests in the
  profiler lane with `DOTNET_RS_PROFILE` set (509), pass. CI has no profiler-lane job; the lane is
  checked by hand with
  `cargo clippy -p dotnet-vm -p dotnet-profiler -p dotnet-value -p dotnet-metrics -p dotnet-assemblies -p dotnet-cli -p dotnet-benchmarks --features dotnet-profiler/profiler --all-targets -- -D warnings`
  and `cargo nextest run -p dotnet-vm -p dotnet-profiler --features dotnet-profiler/profiler`.

### 4. Custom views

Only if slices 1–3, used on real performance work, leave a question unanswerable in Firefox
Profiler. Scope it from that question.

## Closeout (2026-12-15)

The profiler recorded all 47 benchmark cases that run guest code, pinned to one CPU beside a fresh
timing baseline. The [closeout review](evidence/36-closeout-review.md) has the method, the
cross-benchmark tables and eleven leads with code locations; none was implemented at closeout, and
each needs a matched A/B before a change is kept. In brief:

- Reference counting of metadata handles (`ResolutionS` holds an `Arc<MetadataArena>`) is 32–45%
  of CPU in `json`, `linq_pipeline`, `ef_inmemory` and `generics`; a `perf` capture of `json`
  agrees (44.5%). `ResolutionS` has since become a `Copy` handle
  ([disposition](evidence/36-closeout-review.md#1-reference-counted-metadata-handles)).
- `call` and `callvirt` resolve their token and classify intrinsics on every execution; non-virtual
  `callvirt` also inserted an unread VMT cache entry, removed after the review (lead 3).
- Building a VM calls `available_parallelism` and allocates DashMap shards each time; on MT each
  VM also starts its own finalizer thread, which is most of what MT `static_fields_cold`
  `cold_first_use_*` measures.
- A finalizer thread that panicked during startup left the main thread waiting forever; fixed
  since, so the panic now aborts the VM with an error.

The review fixed four problems in the profiler and its tooling: the timer's first expiry (short
registrations went unsampled), drop glue folding into `_start`, the unbounded thread table, and
packing of text reports. Slice 4's candidate is the view the review needed and built from scratch
scripts: function shares aggregated over many captures, and generic leaves attributed to their
workspace callers.

## Decisions

1. **First UI.** Firefox Profiler through `fxprof-processed-profile`, plus the text summary, with
   a custom viewer only after use. Taken as recommended when implementation started.
2. **Sampling mechanism.** Per-thread CPU-time timers with an in-thread `SIGPROF` handler. It is
   the only option that gives exact Rust frames under the VM stack, and it removes cross-thread
   reads entirely. The EINTR audit (slice 1 gate) found no VM code that a restarted or interrupted
   call would break; arbitrary user P/Invoke libraries remain the uncontrolled case. Joining a
   separate samply capture by thread and timestamp is rejected: guest frames change at call rate,
   so a timestamp join attaches Rust frames to the wrong opcode or method.
3. **Overhead budget** for the profiler lane: 10% median wall time at 1 kHz. Slice 1 measured
   1–3% across its four cases.
4. **Where `dnprof` lives:** its own crate, `dotnet-profiler-cli` (binary `dnprof`), so that
   `dotnet-profiler`, which every VM crate depends on, carries no export dependencies, and
   `xtask` does not build them.

## Appendix: initial hook sites

Anchors are at the slice 3 tree (uncommitted on 9c95a1f3).

| Purpose | Site |
|---|---|
| Guest publication and anchor (transition) | `drive_segment` — `crates/dotnet-vm/src/dispatch/mod.rs:698`; cleared at `:733` |
| Guest publication and anchor (instruction) | `ExecutionEngine::step_normal` — `dispatch/mod.rs:435`; merge in `dispatch/profile.rs` |
| Native activation profile | `start_native_inner` — `crates/dotnet-vm/src/stack/native_effects.rs:3169` (`NativeActivation::profile`) |
| Method ID interning, `MethodInfoBuild` | `build_method_info` — `crates/dotnet-vm/src/lib.rs:91` |
| Thread registration | `Executor::new` — `crates/dotnet-vm/src/executor.rs:309`; `run_cli` and `init_rayon_pool` — `crates/dotnet-cli/src/lib.rs:100`, `:90`; `prepare_repeated` and `cold_run_observed` — `crates/dotnet-benchmarks/src/lib.rs:519`, `:647` |
| Host phases | `run_cli` — `dotnet-cli/src/lib.rs:36`, `:101`, `:220`; `prepare_repeated`, `BenchmarkExecutor::drop`, `cold_run_observed` — `dotnet-benchmarks/src/lib.rs:520`, `:606`, `:648`, `:700` |
| Iteration | `RepeatedBenchmark::run` — `dotnet-benchmarks/src/lib.rs:577` |
| Counters | `register_profiler_counters` — `crates/dotnet-vm/src/state.rs:467` |
| `AssemblyLoad` | `AssemblyLoader::load_and_register` — `crates/dotnet-assemblies/src/loader.rs:416` |
| `MetadataParse` | `load_resolution_core` — `crates/dotnet-assemblies/src/resolution.rs:950`; `add_support_library` — `crates/dotnet-assemblies/src/support.rs:162` |
| `Layout` | miss path of `type_layout_cached_with_lookup` — `crates/dotnet-runtime-resolver/src/layout.rs:540` |
| `VmtResolve` | miss path of `resolve_virtual_method` — `crates/dotnet-runtime-resolver/src/methods.rs:386` |
| `StaticConstrainedResolve` | `resolve_static_constrained_method_uncached` — `methods.rs:689` |
| `StaticInit` | `StaticStorageManager::init` — `crates/dotnet-vm/src/statics.rs:921` |
| `Intrinsic`, `PInvoke` | `dispatch_resolved_method` — `crates/dotnet-vm/src/stack/call_ops_impl.rs:1010`, `:1072`; `intrinsic_constructor_call` — `crates/dotnet-vm/src/intrinsics/mod.rs:475` |
| `ExceptionThrown`, `ExceptionThrow`, `ExceptionSearch`, `ExceptionUnwind` | `ExceptionHandlingSystem::handle_exception` — `crates/dotnet-exceptions/src/lib.rs:184`–`198` |
| `GcCollect` | `Executor::perform_full_gc` — `executor.rs:1460` |
| `GcPhase` | `collect_all_arenas` phase steps — `crates/dotnet-vm/src/gc/coordinator.rs:573`; commands executed at a safepoint — `crates/dotnet-vm/src/threading/basic.rs:496` |
| `GcSafepoint` (off-CPU) | `ThreadManager::safe_point` — `threading/basic.rs:482` |
| `GcWait` (off-CPU) | `wait_on_other_arenas` — `coordinator.rs:529`; `request_stop_the_world` (`stop the world`) — `threading/basic.rs:533` |
| `Park` (off-CPU) | scheduler `ticket.wait` in `Executor::run_inner`, with `guest::park()` before it — `executor.rs:1379`–`1387` |
| `MonitorContention` (off-CPU) | `enter`, `enter_with_timeout` — `crates/dotnet-vm/src/sync/threaded.rs:123`, `:162` |
| `DynamicMethodCompile` | `build` — `crates/dotnet-intrinsics-reflection/src/dynamic_method.rs:1225` |
| Allocation samples | `ObjectRef::new` — `crates/dotnet-value/src/object/mod.rs:503`; type name from `HeapStorage::profiler_type_name` — `crates/dotnet-value/src/object/heap_storage.rs:171` |
| `CacheMiss` events | `RuntimeMetrics::record_cache` — `crates/dotnet-metrics/src/lib.rs:497` |
| `TypeLoad` events | `AssemblyLoader::locate_type`, before the type-cache insert — `crates/dotnet-assemblies/src/resolution.rs:326` |

Slice 1 gaps, as resolved in slice 2:

- **Lazy method-body decode** is still unmarked. It is cached inside dotnetdll, so only a
  first-access probe could mark it, and no capture so far shows it as a cost worth a probe.
- **Async-parked monitor and event waits** appear as `Park` with the wait kind as detail
  (`monitor enter`, `monitor wait`, `event`, `finalizers`, `sleep`, or an initializer wait's
  kind). There is still no scope spanning the scheduler turns of one wait.
- **The stop-the-world marker** is `GcWait` with the `stop the world` detail in
  `request_stop_the_world`, which the executor's untraced path reaches.
- **Rayon metadata workers** are registered through `start_handler` as `dotnet metadata N`.
