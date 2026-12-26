# Plan 36 closeout: where the VM spends its time

This review used the [VM profiler](../36-vm-profiler.md) on every benchmark that runs guest code,
next to a fresh timing baseline, to rank the areas worth optimizing. It records leads with their
evidence and code; it changes no VM code. Each lead still needs a matched A/B measurement before
any change is kept.

## Method

**Source.** `main` at 2a4e06f9 plus the profiler fixes listed [below](#profiler-fixes), which
touch only `dotnet-profiler` and `dotnet-profiler-cli`. Rust 1.95.0, Linux 7.3.8, AMD Ryzen 9
9900X (24 logical CPUs), governor `powersave`.

**Timing baseline.** `target/perf-traces/36/baseline/`, run the way
[plan 34](34-vm-operation-performance.md#matched-baseline-capture) ran its own: `bench-fat`
binaries, `taskset -c 8 <exe> --bench <ID> --exact --sample-size 10 --warm-up-time 2
--measurement-time <s> --noplot`, `RAYON_NUM_THREADS=4`, a fresh `CRITERION_HOME` per run, two
ST and two MT runs per ID in ST, MT, MT, ST order, and a monitor that retried any run during which
the host went above 35% busy. 236 runs succeeded; `perf stat -r 5 -e instructions:u` ran once
per lane and ID. ST `synchronized_contended_native_effect` is unsupported (exit 101), as in plan 34.

**Captures.** `target/perf-traces/36/vm/`: `scripts/profile_perf.sh bench --backend vm` on the
default (MT) profiler lane, pinned with `taskset -c 8` and `RAYON_NUM_THREADS=4` like the
baseline, at the default 1 kHz. 47 captures across `end_to_end`, `substring`, `synchronized`,
`static_fields`, `static_fields_cold`, `runtime_type` and `cold_start`. Criterion's
`--profile-time` ran 10 s per case (30 s for `generics` and `conditional_weak_table_ops`, 20 s
for `ef_inmemory`). `static_fields_cold` ran in measured mode (`--sample-size 20 --warm-up-time
0.1 --measurement-time 0.3`) because profile mode builds a VM per iteration until the process
runs out of managed thread IDs ([below](#finalizer-startup-failure-hangs-the-main-thread)).
`metadata_load`, `managed_ptr_serde` and `runtime_primitives` run no guest code; the `perf`
backend is the tool for them.

**Aggregation.** `analyze.py` in the capture root reads every capture's folded stacks, merges
the per-process captures of `cold_start`, and writes `functions.csv`, `entries.csv` and
`cross.md`: each function's mean share over benchmarks (each benchmark weighing the same), with
the count of benchmarks where it reaches 5%. `callers.py` attributes a generic leaf
(`Option::clone`, `Arc::clone`) to its nearest workspace callers. Neither is part of the
repository; both answer a question no single-capture view can (see [Slice 4](#slice-4)).

**Profiler overhead** on the same pinned lane, recorder off against on, 10 Criterion samples:
`memory` +1.3%, `exception_messages` +3.5%, `json` +1.0%, inside the plan's 10% budget.

**Caveat: iteration drift.** In 2 of the 47 pinned captures the later iterations ran slower
than the first, with CPU time rising alongside wall time: `runtime_type` went from 55 ms to a
median of 84 ms, stepping up 1.3 s into the run, and `conditional_weak_table_ops` rose from 5.1 s
to 7.5 s and fell back to 4.8 s. An earlier unpinned run had shown the same pattern in `memory`,
`exception_messages` and `heap_access`, but not in these two. `runtime_type` builds a fresh VM
per iteration, so nothing accumulates. A re-capture was flat at 55 ms, matching the baseline's
56–57 ms, with CPU 8 holding 5.35 GHz throughout; the cause in the drifting runs was not observed.
This review compares shares within each capture, and takes per-iteration costs only from
captures whose totals match the timing baseline (leads 9 and 10).

## Profiler fixes

The review found and fixed four problems in the profiler and its tooling; none changes the VM.

- **First timer expiry.** A thread's CPU timer first fired after a full interval of CPU time, so a
  registration shorter than 1 ms was never sampled: `worker_join` recorded 0 samples in 10 s across
  9,667 threads, each `static_fields_cold` case 0 to 3, and the first millisecond of every thread
  and cold run went unsampled. The timer now first expires after 1 ns, which fires at the first
  scheduler tick that lands on the thread
  ([plan](../36-vm-profiler.md#sampling-per-thread-cpu-timers-and-an-in-thread-handler)).
  `short_registrations_are_sampled_in_proportion_to_their_cpu_time` in
  `crates/dotnet-profiler/tests/capture.rs` fails on the old code ("0 samples weigh 0 ns; expected
  about 1000000000 ns": 20,000 registrations of 50 µs each) and passes on the new.
- **Drop glue in folded stacks.** Folding kept the outermost frame of each run of non-workspace
  frames. Drop glue is named `core::ptr::drop_in_place<…>`, so a VM teardown, which runs entirely
  through drop glue, folded to `_start`: 9% of the MT `cold_first_use_load` capture. Drop glue for a
  type that names a workspace crate now ends a run (`collapse_outside` in
  `crates/dotnet-profiler-cli/src/resolve.rs`). This changes attribution, not totals: the self time
  that sat in `drop_in_place<MethodDescription>` and its siblings now lands on `<Arc<T,A> as
  Drop>::drop`, which is how [the largest lead](#1-reference-counted-metadata-handles) became
  visible.
- **Thread table.** `dnprof summary` listed every thread, so `worker_join`'s summary had 9,676
  thread rows. It now lists the `--top` threads by CPU and counts the rest by name.
- **Artifacts.** `pack_artifacts.py` keeps `quality.txt` and `summary.txt` plain (a cold-start
  run's `quality.txt` reached 126 KiB and was compressed), and `profile_perf.sh` reports the
  per-process Firefox profiles of a cold-start run instead of saying there is none.

One gap remains: the main thread's wait in `wait_for_canonical_startup` (a `WakeTicket` wait) is
not an off-CPU activity, so the summary shows no wall time for the MT finalizer startup
[below](#9-a-finalizer-thread-per-vm).

## Where the time goes

Averaged over the 47 captures, each benchmark weighing the same: `callvirt` and `call` are 31.4%
of CPU, field loads and stores 9.7%, and host code (VM construction and teardown, mostly in the
cold benchmarks) 19.9%. Under the calls, `unified_dispatch_common` is 26.0% inclusive and reaches
5% in 35 benchmarks. The leaf functions with the most self time are generic:

| Leaf | Mean self | Benchmarks at 5% or more inclusive |
|---|---:|---:|
| `<Arc<T,A> as Drop>::drop` | 12.0% | 34 |
| `<Option<T> as Clone>::clone` (all of it from `ResolutionS::clone`) | 5.5% | 27 |
| `<Arc<T,A> as Clone>::clone` | 5.3% | 26 |
| `EvalStackOps::pop_safe` | 4.2% | 18 |
| `std::thread::available_parallelism` | 4.1% | 6 |
| `__memcpy_avx512_unaligned_erms` (15% of the two load-dominated cold starts) | 3.0% | 3 |
| `EvalStackOps::push` | 2.4% | 10 |
| `alloc::fmt::format::format_inner` | 2.3% | 12 |

## Leads

Numbered for reference: leads 1–7 concern executing instructions, 8 and 9 building and starting a
VM, 10 MT locking, and 11 a regression. Shares are of each benchmark's CPU; "mean" is over all 47
captures, each weighing the same.

Leads 1, 2 and 7 are not new. Plan 28a ranked reference counting, temporary keys and the evaluation
stack first to third ([findings 1–3](../../TRACING_FINDINGS.md#findings)), and plan 28b tried one
change for each: a borrowed-key VMT lookup, skipping the temporary `GenericLookup` in
`find_generic_method`, and a direct checked pop. All three improved their target benchmarks and were
reverted because MT `string` ran 2–6% slower with an unchanged instruction count, a code-layout
effect that is still unexplained ([String layout and warm instruction
measurement](../README.md#not-yet-planned)). A new attempt at these three needs that effect
explained or the `string` regression accepted explicitly. This review adds attribution under them
(which handles are cloned and dropped, and where) and the leads 28a did not name: 3, 4, 6 and 8–10.
Lead 5 extends an entry from plan 36's slice 2.

### 1. Reference-counted metadata handles

Reference counting is the largest single cost. `Arc::drop`, `Arc::clone`, `ResolutionS`'s
`Option::clone` and `Weak::drop` together are 45% of `json`'s CPU, 45% of `linq_pipeline`'s, 35%
of `ef_inmemory`'s and 32% of `generics`'. A `perf` capture of `json` on the default lane
(hardware cycles, inline-aware leaves, `target/perf-traces/36/perf-check/json`) agrees: 44.5%
(`Arc::drop` 21.2%, `Arc::clone` 20.9% with the `Option` clone inlined into it, `Weak::drop` 2.4%).

The cause is structural. `ResolutionS` holds an `Arc<MetadataArena>` beside its resolution pointer
(`crates/dotnet-types/src/resolution.rs:95`), and every metadata handle contains one or more:
`TypeDescription` one, `GenericLookup` two (`Arc<[ConcreteType]>` each), `MethodDescription`
four, and the `ResolutionContext` that `current_context()` builds seven
(`crates/dotnet-vm/src/stack/resolution_ops_impl.rs:20`). Each clone is an atomic increment and
each drop an atomic decrement. The drops spread over many sites, none above 1.4% mean; by type
dropped, `MethodDescription` is 2.5% mean, `ResolutionContext` 1.5%, `VmResolverService` 1.1%
(built by every `ctx.resolver()` call, `reflection_ops_impl.rs:141`), `GenericLookup` 0.7% and
`ConcreteType` 0.6%. One `callvirt` builds three resolution contexts: for `find_generic_method`,
for `get_heap_description`, and in `unified_dispatch_common`, which `dispatch_callvirt` passes
none (`crates/dotnet-vm/src/instructions/calls.rs:185`). `current_context` itself is 3.1% mean
inclusive; its doc comment asks for a per-frame cache "if profiling on representative workloads
ever shows this method as a real hot spot".

Two directions, not exclusive. Cutting clones at the hot sites (pass contexts and handles by
reference, reuse one context per instruction) is local and incremental; it is the
[resolution-context entry](../README.md#not-yet-planned) already listed, and 28b's borrowed-key VMT
lookup was one such cut ([row 1](28b-remediation.md#row-1-disposition-2026-11-21)). Making the
handles `Copy` removes the cost everywhere but needs the metadata arena's lifetime to be guaranteed
elsewhere ("compact identities require an equally long-lived metadata owner", [finding
1](../../TRACING_FINDINGS.md#1-descriptor-and-ownership-lifecycle)), which is a soundness design,
not a refactor.

**Disposition (2026-12-22).** The `Copy` direction is done for `ResolutionS`, `TypeDescription` and
`FieldDescription` (`6e46710d`, `72a17449`, `0b12f2bf`): the `AssemblyLoader` owns the arenas, and
`handle-validation` and Miri builds assert arena liveness on every dereference ([descriptor
ownership model](../../ARCHITECTURE.md#descriptor-ownership-model)). Against the previous commit
`6533f7e8`, default-lane release builds on a quiet machine (median of four interleaved rounds of
`perf stat -r 5`):

| Workload | Before | After | Wall | `instructions:u` |
|---|---|---|---|---|
| `json` | 0.200 s | 0.180 s | −10.2% | −2.6% |
| `generics` | 10.60 s | 8.98 s | −15.3% | −2.5% |
| `dispatch` | 0.448 s | 0.399 s | −11.0% | −2.6% |
| `linq_pipeline` | 0.569 s | 0.466 s | −18.2% | −4.0% |
| `ef_inmemory` host rung | 2.197 s | 1.861 s | −15.3% | −3.6% |
| Newtonsoft roundtrip host rung | 0.276 s | 0.245 s | −11.5% | −3.0% |

An atomic increment or decrement is about one instruction, so instruction counts understate this
change several times over; wall time over interleaved rounds is the measure. A throwaway build that
leaked the arenas and did no liveness or epoch work measured within one point of these on every
workload, so the shipped ownership model costs nothing measurable in release. The `string` benchmark
that 28b's reverts turned on was not part of this run.

What remains is `ConcreteType` and `GenericLookup`, whose `Arc`s keep `MethodDescription` clones
atomic. A second throwaway build that leaked those as well gained a further 1 to 6 points of wall
time (−15% `json`, −20% `generics`, −16% `dispatch`, −18% `linq_pipeline`, −15% `ef_inmemory`,
−11% Newtonsoft) and raised peak RSS from 138 MB to 1,106 MB on `generics`, 299 MB to 734 MB on
`ef_inmemory` and 141 MB to 292 MB on `linq_pipeline`: the VM builds the same types and lookups
repeatedly, so removing their reference counts needs interning, not leaking.

### 2. Method-token resolution on every call

`call` and `callvirt` resolve their method token on every execution:
`ResolverService::find_generic_method` (`crates/dotnet-runtime-resolver/src/methods.rs:57`)
rebuilds the generic lookup, makes the parent type concrete and calls `locate_method` each time.
It is 5.8% mean inclusive, 5% or more in 24 benchmarks, and 17.1% of `json`, 18.3% of
`substring_empty_small`. 28b's [row 3](28b-remediation.md#row-3-disposition) removed only the
temporary lookup it allocates.

A cache would replace the rest, within the rules recorded after the [rejected instruction-offset
inline caches](../../TRACING_FINDINGS.md#rejected-design-instruction-offset-inline-caches): that
prototype keyed resolved descriptors and virtual targets by instruction offset and produced wrong
virtual targets and crashes under EF Core, because one offset in shared generic code runs under many
caller lookups. A token-resolution cache has to key on the resolution, the token and the exact
caller `GenericLookup`, as the constrained-call cache does; cache only the token's resolution,
leaving the VMT as the only virtual-target cache; and be tested against the uncached path for both
the method and the final dispatch lookup.

### 3. Non-virtual `callvirt` inserts into the VMT cache

C# compilers emit `callvirt` for instance calls on reference types whether or not the method is
virtual. For a non-virtual target, `resolve_virtual_method` inserts (base method, receiver type,
lookup) → base method into the VMT cache on every call and returns (`methods.rs:366–377`, added in
46980ba3). The insert clones four handles, writes them into the shared sharded cache and, with the
front cache enabled, clones the key and value again for the thread's front LRU
(`Cache::insert_with_front`, `crates/dotnet-vm/src/cache.rs:236`). Nothing reads these entries: the
cache's only lookup (`methods.rs:381`) comes after the non-virtual return. `set_vmt_cached` is 12.7%
of `json`, 13.5% of `substring_empty_small`, 11.5–11.8% of the JSON cold starts, and 5% or more in 6
benchmarks. This is the smallest change of all the leads: return without inserting. It is the kind
of change 28a's [finding 1](../../TRACING_FINDINGS.md#1-descriptor-and-ownership-lifecycle) asked
for, one specific redundant clone, and it cannot change a cache key or a dispatch result because
nothing reads the entries.

**Fixed after the review.** `resolve_virtual_method` now returns a non-virtual target before it
trims the lookup or touches the cache. Per fixture body on `bench-fat`, pinned (instructions from
`perf stat` over 1 and 11 bodies, 101 for `substring_empty_small`): `json` 2.08 → 1.85 G
instructions on ST and 2.11 → 1.88 G on MT (−11%), `substring_empty_small` 1.31 → 1.16 G on both
lanes (−12%); `dispatch` and `string` within 0.1%. Criterion medians, two interleaved runs per
side on a shared host: `json` 173–176 → 141 ms ST, 179–180 → 145 ms MT; `substring_empty_small`
113 → 93 ms ST, 114–116 → 94–95 ms MT; `string` ST 353–355 → 351–357 ms, MT 363–369 → 361–362
ms; `dispatch` ST 358–361 → 361–371 ms, MT 385–395 → 393–397 ms, inside the spread of its own
baseline repeats.

### 4. Intrinsic classification on every resolved call

`dispatch_resolved_method` classifies the callee on every call
(`crates/dotnet-vm/src/stack/call_ops_impl.rs:988`), although its own comment notes that current
workloads report no intrinsic calls there. `IntrinsicRegistry::build_method_key`
(`crates/dotnet-vm/src/intrinsics/mod.rs:295`) allocates two strings per call: `type_name()` formats
the nested name, and after `canonical_type_name` looks it up in the loader's stub map, `replace('/',
"+")` copies it. When the registry misses, a method that carries attributes then has them resolved
through `locate_attribute` (`intrinsics/metadata.rs:142`). Classification is 5.4% mean inclusive, 5%
or more in 21 benchmarks: `gc_handle_ops` 19.0%, `canonical_objects` 15.6%, `json_dom` 14.5%. An
`intrinsic_cache: LockedCache<MethodDescription, bool>` exists, but only `newobj` uses it
(`instructions/objects/mod.rs:226`). Caching the classification result per method would remove the
cost.

### 5. Type names formatted on hot paths

`TypeDescription::type_name()` returns a newly formatted `String`
(`crates/dotnet-types/src/lib.rs:203`). `ldfld` compares it against `"System.String"` and
`"…RawArrayData"` on every object field load (`instructions/objects/fields.rs:140,182`), and other
field paths do the same (`fields.rs:97,283,669,701,767`). `format_inner` is 2.3% mean self, 9.9% of
`conditional_weak_table_ops`, 8.2% of `async_await`, 7.7% of `ef_inmemory` and 7.0% of
`json_dom`. Comparing type identity against well-known types resolved once would replace the
string comparisons. Done on 2026-12-24 for the comparisons against a literal; see the
[cache-hit batch](#re-capture-and-cache-hit-batch-2026-12-24).

### 6. Field-token resolution on every field access

`locate_field` resolves the field token through the loader on every `ldfld`, `stfld` and
`ldflda`, building a resolution context and, for generic parents, making the parent type
concrete (`reflection_ops_impl.rs:866`, `crates/dotnet-assemblies/src/resolution.rs:819`). It is
3.1% mean inclusive: `conditional_weak_table_ops` 19.2%, `static_fields` 15.0%, `linq_pipeline`
12.9%, `gc_cross_arena` 12.7%. A cache like lead 2's applies, under the same rules.

### 7. Evaluation stack operations

`pop_safe` and `push` are 5.7% and 3.9% mean inclusive, and 25.0% and 17.5% of `arithmetic`. 28a
ranked this second ([finding 2](../../TRACING_FINDINGS.md#2-evaluation-stack-and-context-floor));
28b's direct checked pop improved the named benchmarks by 6–17% and was reverted for a 2.2–2.4% MT
`string` slowdown ([row 2](28b-remediation.md#row-2-disposition)). Most of it is their own inlined
code: 20.1% and 10.6% of `arithmetic` is self time. Each operation moves a `StackValue`, which a
compile-time assertion allows up to 120 bytes (`crates/dotnet-value/src/stack_value.rs:155`);
updates the current frame's own `stack_height` count, with a checked subtraction on pop; and checks
whether tracing is enabled (`crates/dotnet-vm/src/stack/context.rs:671–732`). Measure `StackValue`'s
actual size and the share of each part before changing anything: these run on every instruction.

Done on 2026-12-25; see [Stack value size](#stack-value-size-2026-12-25). The size was the cause,
not the bookkeeping.

### 8. VM construction

Building a VM is 23–27 µs (baseline `static_fields_cold/cold_setup_*`: ST 22.9–24.8, MT
24.8–26.5), and `SharedGlobalState::new` is half of it. In the pinned captures:

- `ThreadPool::default` calls `std::thread::available_parallelism()` for every VM
  (`crates/dotnet-vm/src/threading/pool.rs:56`). On Linux std reads `/proc/self/cgroup` and the
  cgroup CPU quota files on every call; its documentation says the value is "not cached and
  instead recomputed every time this function is called". It is 36–42% of each MT `cold_setup_*`
  capture and 49% of setup in the ST capture. The CLR computes the processor count once per
  process.
- `SharedReflectionRegistry` holds 16 DashMaps, and `SharedGlobalState` and the caches more. A
  DashMap allocates its shards up front, and their number follows `available_parallelism`
  (four per CPU, rounded up to a power of two): 4 shards per map when pinned to one CPU, 128 on
  this host unpinned. Pinned, `DashMap::new` is 4–9% of setup; unpinned, 22%.
- Teardown drops the same maps (1–5 µs per VM).

This matters for cold starts and for any benchmark that builds a VM per iteration.

### 9. A finalizer thread per VM

On MT, `Executor::run` spawns an OS finalizer thread for every VM and waits until it has opened
the canonical service (`crates/dotnet-vm/src/executor.rs:991–1031`). In `static_fields_cold`
`cold_first_use_*`, whose timed region is one `run()` on a fresh VM, the baseline measures
8.5–10.5 µs on ST and 21.0–24.6 µs on MT. Matched pinned captures account for the difference, in
CPU per iteration:

| | ST | MT |
|---|---:|---:|
| Main thread: spawning the finalizer thread | — | 5.6 µs |
| Main thread: everything else in `run()` | 9.0 µs | 12.8 µs |
| Finalizer thread, on the same CPU | — | 6.1 µs |
| Total | 9.0 µs | 24.5 µs |

The finalizer thread's own time is mostly futex calls in the startup handshake
(`CanonicalService::open` notifying, `WakeTicket::wait`). On MT the benchmark therefore mostly
measures thread startup, not first use of a static. The CLR starts one finalizer thread per process.
Either move the finalizer start out of the timed region (a benchmark change) or share the thread
across VMs (a runtime change).

### 10. Cross-arena leases on MT

`runtime_type` costs 55.4 ms per iteration on MT and 49.9 ms on ST in matched pinned captures
(baseline: 56.1–57.1 and 49.8). About 3 ms of the extra 5.5 ms is self time that exists only on MT:
`RwLock` reads and guard drops 1.3 ms, `HashMap::get` 0.4 ms, `Arc::new` for
`GenericLookup::default` in `find_generic_method` 0.45 ms (the allocation 28b's row 3 removed),
`DashMap::contains_key` 0.3 ms (`canonical_miss_key` under `ldtoken_type`), lease bookkeeping 0.25
ms and `Vec::swap_remove` 0.2 ms. Reading a stored reference to an object that another arena owns
takes a lease on that arena and records the reference (`ObjectRef::try_from_storage_ptr`,
`crates/dotnet-value/src/object/mod.rs:618`: an `RwLock` read, a `HashMap` lookup, an `Arc` clone
and drop). The `Type` objects that `ldtoken` and `GetTypeFromHandle` return are canonical objects
owned by the canonical service's arena, so `FieldRef::read` under `GetTypeFromHandle` alone costs
1.3 ms per iteration on MT against 0.02 ms on ST. Whether reads of canonical objects can skip the
lease needs a soundness argument against the cross-arena protocol.

### 11. `event_handoff` is 4.7% slower than at plan 34

MT `event_handoff` measured 6.11 and 6.10 ms against plan 34's 5.83 ms; both repeats on each side
agree. Every other shared row is within ±2.4%. Crate changes since plan 34's baseline (b3891846)
are plan 35's (b656ee51, d04982e2) and plan 36's (9c95a1f3, b99dff9f). Plan 36's hooks compile
out of default builds, but its thread naming does not: every VM thread is now spawned with a name
(`crates/dotnet-vm/src/threading/workers.rs`). `event_handoff` spawns about five threads per
iteration (8,256 threads in 1,651 captured iterations), but naming five threads should cost
microseconds against the 0.28 ms difference, which points at plan 35's changes; that is
unverified. The A/B is unrun: build `bench-fat` at b3891846 and at HEAD and interleave them on a
quiet host.

## Re-capture after the handle change (2026-12-22)

`main` at `87b7a83f`, against `6533f7e8` (the commit before the `Copy` handles).

**Timing.** `bench-fat` `end_to_end` binaries on the default lane, run as the
[timing baseline](#method) was (`taskset -c 8`, `RAYON_NUM_THREADS=4`, `--sample-size 10
--warm-up-time 2 --measurement-time 4`, fresh `CRITERION_HOME`), before and after alternating, four
rounds; the figure is the median of the per-round ratios. Another project's test run loaded the
host for part of it, which produced single-round outliers and no disagreement between the
remaining rounds.

| Case | Before | After | Change |
|---|---|---|---|
| `alloc_throughput` | 359.3 ms | 279.5 ms | −22.4% |
| `linq_pipeline` | 488.6 ms | 382.5 ms | −21.7% |
| `gc` | 264.8 ms | 209.2 ms | −21.0% |
| `conditional_weak_table_ops` | 4,774 ms | 3,771 ms | −20.8% |
| `async_await` | 36.1 ms | 29.3 ms | −19.0% |
| `ef_inmemory` | 1,914 ms | 1,562 ms | −18.6% |
| `resource_warm_lookup` | 27.0 ms | 21.8 ms | −18.5% |
| `gc_handle_ops` | 461.5 ms | 378.7 ms | −18.3% |
| `generics` | 10,055 ms | 8,239 ms | −18.1% |
| `json_dom` | 237.4 ms | 195.1 ms | −17.8% |
| `reflection` | 326.9 ms | 270.7 ms | −17.4% |
| `canonical_objects` | 1.42 ms | 1.19 ms | −17.1% |
| `event_ready` | 12.7 ms | 10.4 ms | −16.9% |
| `json` | 144.8 ms | 120.8 ms | −16.5% |
| `exception_messages` | 33.1 ms | 27.7 ms | −16.1% |
| `weak_reference_get` | 83.7 ms | 70.4 ms | −15.5% |
| `gc_cross_arena` | 95.0 ms | 80.7 ms | −15.3% |
| `dispatch` | 384.4 ms | 327.0 ms | −14.9% |
| `resource_cold_load` | 6.54 ms | 5.66 ms | −13.5% |
| `heap_access` | 442.7 ms | 391.1 ms | −10.9% |
| `stack` | 481.6 ms | 452.9 ms | −6.4% |
| `span_equality` | 202.2 ms | 188.2 ms | −6.0% |
| `event_handoff` | 5.79 ms | 5.62 ms | −2.9% |
| `unsafe_buffer` | 279.0 ms | 269.7 ms | −2.8% |
| `arithmetic` | 228.9 ms | 230.2 ms | −0.9% |
| `worker_join` | 9.01 ms | 8.96 ms | −0.5% |
| `span` | 162.1 ms | 163.7 ms | +0.2% |
| `memory` | 333.0 ms | 335.5 ms | +0.4% |
| `string` | 343.0 ms | 340.6 ms | −1.2% |

`json` and `string` are from a second run of six rounds each. `string`, the case plan 28b's
reverts turned on, did not move.

**Captures.** `target/perf-traces/36b/`: the 29 `end_to_end` cases, captured as [above](#method).
Shares are of each case's CPU, averaged with each case weighing the same; "cases" counts those
where the share reaches 5%.

| Cost (inclusive unless noted) | Mean | Cases | Max |
|---|---|---|---|
| `Arc`/`Weak` self time | 18.5% | 21 | 28.6% |
| `classify_intrinsic_with_signature` | 8.5% | 20 | 21.4% |
| `pop_safe` | 7.3% | 14 | 25.5% |
| `find_generic_method` | 7.0% | 19 | 19.8% |
| `push` | 5.1% | 10 | 17.7% |
| `build_method_key` | 5.0% | 14 | 13.9% |
| `TypeDescription::type_name` | 4.3% | 15 | 10.4% |
| `locate_field` | 3.5% | 7 | 19.5% |
| `current_context` | 2.3% | 0 | 4.9% |

`Arc`/`Weak` self time was 32–45% in the four cases [lead 1](#1-reference-counted-metadata-handles)
quotes and is now 21–28% in them. By what is cloned or dropped:

- `GenericLookup`'s two `Arc<[ConcreteType]>`: 5.6% dropping and 4.0% cloning. Cases with no
  generic code (`gc`, `alloc_throughput`) are at 28%, so these are mostly empty argument lists;
  `GenericLookup::default()` allocates two.
- The resolver built by each `ctx.resolver()` call: about 5.5% across `VmResolverService::new` and
  the drops of its `Arc`s (`ResolutionShared`, `VmResolverCaches`, `GlobalCaches`,
  `SharedGlobalState`, `AssemblyLoader`, `LayoutManager`).
- `ConcreteType`'s `Arc<BaseType>`: 1.2%.

### Call-path batch (2026-12-22)

Three changes followed from this capture, each measured against the one before it with the
`end_to_end` method above (three interleaved rounds, median of per-round ratios, times in ms):

1. `69c39750`: `GenericArgs` holds an empty argument list without an `Arc`.
2. `957108a5`: `GlobalCaches::intrinsic_cache` stores each method's classification, so dispatch no
   longer formats a registry key per call.
3. `ed5f5ba6`: `SharedGlobalState` owns one `VmResolverService` and `ctx.resolver()` borrows it.

| Case | Before | After all three | 1 | 2 | 3 | Total |
|---|---|---|---|---|---|---|
| json | 120.89 | 79.06 | −17.0% | −13.2% | −8.9% | −34.6% |
| exception_messages | 27.72 | 19.87 | −13.0% | −10.5% | −7.0% | −28.0% |
| reflection | 271.09 | 198.13 | −15.6% | −9.7% | −4.4% | −26.8% |
| json_dom | 195.03 | 145.44 | −8.2% | −14.6% | −4.4% | −25.4% |
| dispatch | 323.62 | 252.74 | −11.3% | −6.1% | −5.2% | −22.3% |
| generics | 8190.89 | 6404.12 | −7.5% | −12.9% | −3.0% | −22.2% |
| alloc_throughput | 278.06 | 218.02 | −11.3% | −5.1% | −6.9% | −21.3% |
| gc | 206.34 | 163.53 | −11.0% | −5.5% | −5.7% | −20.8% |
| async_await | 29.01 | 22.98 | −7.7% | −10.2% | −4.4% | −20.8% |
| ef_inmemory | 1542.69 | 1244.48 | −7.4% | −9.3% | −4.1% | −19.3% |
| linq_pipeline | 380.84 | 312.06 | −6.7% | −7.8% | −4.7% | −18.2% |
| heap_access | 392.15 | 352.70 | −5.3% | −3.4% | −3.1% | −10.1% |
| stack | 437.81 | 414.58 | −3.1% | −3.1% | −0.7% | −5.9% |
| string | 346.49 | 333.58 | −5.5% | +3.0% | −0.7% | −2.9% |
| arithmetic | 224.32 | 224.20 | +1.0% | −1.4% | −0.6% | −1.0% |
| span | 157.99 | 159.16 | −1.2% | +1.1% | +0.8% | −0.0% |

The other 13 `end_to_end` cases were not run. A first two-way run of change 1 alone showed
`arithmetic` +3.9% and `span` +2.6%; the four-way run put them at +1.0% and
−1.2%, and both end level with the baseline, so those are read as code-layout noise. The
profile was not re-captured after the batch, so the shares in the table above describe the tree
before it.

### Token cache (2026-12-22)

Leads 2 and 6 are closed by two per-runtime caches in `GlobalCaches`. `method_token_cache` holds
`find_generic_method`'s result per `(resolution, token, caller GenericLookup)`, and
`field_token_cache` holds `locate_field`'s result per `FieldDef`, or per `FieldRef` and caller
lookup. Neither is keyed by instruction offset and neither holds a virtual target, as the
[rejected inline caches](../../TRACING_FINDINGS.md#rejected-design-instruction-offset-inline-caches)
require. A `MethodSpec`'s arguments enter the key as a hash and are compared on a hit, so a lookup
does not copy them. Debug builds resolve again on every hit and assert that the method and the
lookup both match, which runs the comparison over every fixture in every test lane.

Measured against `8821e5c6` with the same method (three interleaved rounds, times in ms):

| Case | Before | After | Change |
|---|---|---|---|
| linq_pipeline | 313.11 | 260.08 | −16.8% |
| conditional_weak_table_ops | 3231.71 | 2715.78 | −16.0% |
| json | 79.81 | 66.75 | −15.9% |
| generics | 6468.08 | 5839.03 | −9.8% |
| reflection | 199.72 | 182.05 | −8.7% |
| json_dom | 144.88 | 134.94 | −7.1% |
| async_await | 22.84 | 21.20 | −7.0% |
| ef_inmemory | 1241.98 | 1163.53 | −6.4% |
| heap_access | 348.81 | 333.61 | −4.6% |
| alloc_throughput | 218.54 | 214.61 | −2.5% |
| gc | 163.65 | 160.04 | −2.4% |
| exception_messages | 19.99 | 19.41 | −2.4% |
| span | 158.25 | 154.83 | −2.3% |
| arithmetic | 225.00 | 220.27 | −2.1% |
| dispatch | 257.46 | 254.14 | +0.4% |
| string | 339.92 | 344.44 | +0.4% |
| stack | 407.89 | 410.18 | +0.0% |

`dispatch`, `string` and `stack` are within their per-round spread (−3.1% to +1.3%). The other 12
`end_to_end` cases were not run, and the profile was not re-captured.

### Re-capture and cache-hit batch (2026-12-24)

**Captures.** `target/perf-traces/36c/`: the 29 `end_to_end` cases on `fa28f4b1`, captured as
[above](#method), with no dropped samples or broken chains. Shares as in the `36b` table.

| Cost (inclusive unless noted) | 36b | 36c | Cases | Max |
|---|---|---|---|---|
| Everything in `stack_ops_impl` | n/a | 18.6% | n/a | n/a |
| `Cache::get` | n/a | 9.1% | 22 | 18.4% |
| `pop_safe` | 7.3% | 8.9% | 19 | 24.5% |
| `push` | 5.1% | 6.1% | 13 | 17.0% |
| `Arc`/`Weak` self time | 18.5% | 4.7% | 4 | 8.9% |
| `format_inner` (type names) | n/a | 4.1% | 13 | 13.2% |
| `find_generic_method` | 7.0% | 3.9% | 13 | 11.6% |
| `classify_intrinsic_with_signature`, now `GlobalCaches::classify_intrinsic` | 8.5% | 2.5% | 2 | 5.8% |
| `current_context` | 2.3% | 1.8% | 0 | 3.8% |
| `build_method_key` | 5.0% | 0.04% | 0 | n/a |

The stack rows rose because the totals shrank. `Cache::get` by cache: method token 2.9%, intrinsic
classification 2.1%, instance field layout 1.2%, field token 1.2%, value-type property 0.8%.
`DashMap::get` is 5.0% inclusive and the `LockedStore` `HashMap` 2.6%. Of `format_inner`, 2.6% is
under `ldfld`, `stfld`, `ldflda` and `init_locals`. Dropping each `ResolutionContext`'s
`Arc<ResolutionShared>` is 1.1% and `ConcreteType`'s `Arc<BaseType>` 0.6%, so
[lead 1](#1-reference-counted-metadata-handles)'s remainder is no longer a speed lead.

**Changes.** Two, timed separately against `fa28f4b1`:

- `TypeDescription::has_type_name` compares the namespace and name in place, and rejects a nested
  type without formatting when the wanted name has no `/`. It replaces the 31 comparisons of
  `type_name()` against a literal ([lead 5](#5-type-names-formatted-on-hot-paths)). Debug builds
  assert that it agrees with `type_name()`.
- `ShardedStore` and `LockedStore` (`crates/dotnet-vm/src/cache.rs`) hash with hashbrown's default
  hasher instead of SipHash.

Three interleaved rounds as in the [call-path batch](#call-path-batch-2026-12-22); median ms, and
the median of the per-round ratios against `fa28f4b1`:

| Case | `fa28f4b1` | Names | Names and hasher | Names | Both |
|---|---|---|---|---|---|
| conditional_weak_table_ops | 2678.43 | 2260.33 | 2153.80 | −15.9% | −19.6% |
| async_await | 21.19 | 18.81 | 17.93 | −11.3% | −15.6% |
| linq_pipeline | 259.33 | 235.34 | 224.70 | −8.7% | −13.6% |
| alloc_throughput | 214.49 | 196.73 | 189.11 | −8.3% | −12.3% |
| json_dom | 134.51 | 127.53 | 119.55 | −5.2% | −11.3% |
| ef_inmemory | 1161.22 | 1081.03 | 1033.46 | −7.0% | −10.9% |
| exception_messages | 19.42 | 18.26 | 17.43 | −6.1% | −10.3% |
| string | 348.02 | 328.20 | 317.54 | −5.2% | −7.7% |
| gc_handle_ops | 224.74 | 225.52 | 208.14 | +0.2% | −7.5% |
| reflection | 181.79 | 178.82 | 172.53 | −1.8% | −5.5% |
| json | 67.84 | 67.60 | 64.83 | −0.4% | −4.4% |
| generics | 5809.80 | 5906.05 | 5638.52 | +1.8% | −2.8% |
| dispatch | 259.08 | 257.50 | 253.92 | −0.2% | −2.0% |
| arithmetic | 225.91 | 224.42 | 220.93 | −0.7% | −0.8% |
| heap_access | 322.46 | 333.35 | 321.75 | +3.1% | −0.2% |
| stack | 402.65 | 412.05 | 411.66 | +1.9% | +2.7% |

An earlier run timed two identical binaries against each other and they differed by up to 2% in
either direction, so `arithmetic`, `heap_access`, `stack` and `dispatch` did not move. The other 13
`end_to_end` cases were not run.

**Rejected: front caches for the token and intrinsic caches.** Per-thread `FrontCache`s on
`method_token_cache`, `field_token_cache` and `intrinsic_cache`, timed in the same run on top of the
type-name change and without the hasher: `gc_handle_ops` −8.0%, `conditional_weak_table_ops` −3.4%,
`linq_pipeline` −3.1%, `alloc_throughput` −2.8%, `ef_inmemory` +1.3%, the rest within 2%. The
hasher gains as much or more on every case with less code, and the two were not timed together.

### Stack value size (2026-12-25)

**Measurement.** `perf record -F 4999` on `arithmetic` with a `profiling` build of `8f37562f`,
annotated per instruction. `StackValue` was 112 bytes in release builds (120 with the debug
validation tag) because `ValueType` held an `Object` inline; every other variant needs at most 16.
`pop_safe` and `push` were 21.0% and 16.2% of the benchmark as self time. Within them, 79% of
`pop_safe` and 94% of `push` sat on one 16-byte load in the copy of the value: the bytes it reads
had just been written by narrower stores (the tag byte and a 4- or 8-byte payload, or two
overlapping 16-byte stores around the tag), so the load cannot be forwarded from the store buffer
and waits for the stores to retire. The `stack_height` update and the tracing check were under 2%
of either function.

**Variants tried**, each profiled the same way:

| Variant | `StackValue` | `push` + `pop_safe` in `arithmetic` | Result |
|---|---|---|---|
| `8f37562f` | 112 bytes | 37.1% | baseline |
| `ValueType(Box<Object>)` | 24 bytes | 17.0% | the load of the argument in `push` still stalls |
| also `TypedRef(Box<…>)` | 16 bytes | 22.9% | same: a 16-byte enum is still passed by pointer |
| `#[inline(always)]` only | 112 bytes | inlined | stall moves into `ldc_i4`, `ldloc` and the other callers, which build the value in one temporary and copy it twice |
| 16 bytes and inlined | 16 bytes | inlined | stall gone from the handlers; `coerce_enum_to_underlying`, which takes and returns the value through memory, rose to 30.8% |
| plus an inline tag test in `coerce_enum_to_underlying` | 16 bytes | inlined | kept |

Neither half works alone. At 112 bytes LLVM copies the whole enum through memory even when the
handler is inlined, and at 16 bytes a non-inlined `push` still receives it by pointer.

**Change.** `StackValue::ValueType` and `StackValue::TypedRef` hold a `Box`, and the compile-time
size limit in `crates/dotnet-value/src/stack_value.rs` is 16 bytes. `EvalStackOps::push`, `pop` and
`pop_safe` on `VesContext` are `#[inline(always)]`, with `trace_push` and `trace_pop` cold and out of
line behind `Tracer::is_enabled`. `coerce_enum_to_underlying` tests the tag inline and calls out of
line only for a struct. A struct on the evaluation stack now costs one more allocation.

**Timing** against `8f37562f`, three interleaved rounds as [above](#call-path-batch-2026-12-22),
median of the per-round ratios:

| Case | `8f37562f` (ms) | After (ms) | Change |
|---|---|---|---|
| `arithmetic` | 222.1 | 120.0 | −46.0% |
| `span` | 160.3 | 97.4 | −38.5% |
| `stack` | 408.3 | 287.4 | −29.6% |
| `heap_access` | 323.7 | 237.7 | −27.7% |
| `dispatch` | 253.5 | 190.9 | −24.7% |
| `json` | 65.4 | 52.8 | −19.7% |
| `generics` | 5684 | 4726 | −15.5% |
| `string` | 322.7 | 275.7 | −15.2% |
| `alloc_throughput` | 192.3 | 161.6 | −14.8% |
| `gc` | 141.5 | 122.7 | −13.3% |
| `reflection` | 174.1 | 154.1 | −11.2% |
| `exception_messages` | 17.4 | 15.6 | −10.2% |
| `json_dom` | 120.0 | 110.0 | −8.3% |
| `linq_pipeline` | 222.4 | 208.6 | −6.8% |
| `ef_inmemory` | 1059 | 1005 | −5.5% |
| `async_await` | 18.0 | 17.1 | −5.5% |

The first round of `gc` (306 ms against 123 and 122) and of `alloc_throughput` (198 ms against 162
and 161) are outliers on the changed binary; the machine was still settling from other work when
the run began, and the median discards them. The struct-heavy cases (`linq_pipeline`, `generics`,
`ef_inmemory`) improve despite the extra allocation.

**Next in the same profile.** With the stack cost gone, `ExecutionEngine::step_normal` and
`run_outcome` are 28.2% and 12.2% of `arithmetic`, and 80% of `run_outcome` is again one 16-byte
load in a copy of a large value, this time the `StepResult` returned by each instruction. Not
investigated further.

### Per-step overheads (2026-12-25)

A third capture of all 29 `end_to_end` cases on `5cf66685` is in `target/perf-traces/36d/`.
`pop_safe` self time fell from 6.62% of the mean case to under 0.5% and `push` from 3.72% to
0.60%. Three costs the stack had been hiding were each small to fix:

| Cost | Mean share | Worst case | Cause | Fix |
|---|---|---|---|---|
| Eager error in pop | 3.0% | 8.0% `arithmetic` | `ok_or(VmError::…)` in `EvaluationStack::pop_safe` and `VesContext::on_pop_safe` built a `VmError` before testing the option and dropped it through an out-of-line call on every successful pop | Both are `match` expressions. Clippy's `unnecessary_lazy_evaluations` rejects `ok_or_else` here |
| `Instruction::name` | 2.4% | 8.2% `arithmetic` | `step_normal` computed the opcode name for `InstructionRingBuffer` on every instruction, a second data-dependent indirect branch per step | The buffer stores `&'static Instruction` and calls `name()` in `dump` |
| Layout clone | 2.3% | 7.8% `alloc_throughput` | `RawMemoryAccess::get_layout_from_owner` cloned the object's `FieldLayoutManager`, a hash map of fields, on every heap read and write | It returns `OwnerLayout`, which shares the object's `Arc<FieldLayoutManager>`; the integrity checks walk a borrowed `LayoutRef` |

Three interleaved rounds against `5cf66685`, median of the per-round ratios, times in ms:

| Case | Before | After | Change |
|---|---|---|---|
| `arithmetic` | 118.9 | 100.5 | −15.4% |
| `alloc_throughput` | 161.4 | 139.9 | −12.9% |
| `stack` | 292.3 | 261.3 | −11.5% |
| `async_await` | 17.0 | 15.2 | −11.1% |
| `linq_pipeline` | 209.2 | 187.7 | −10.3% |
| `span` | 96.6 | 87.8 | −9.1% |
| `heap_access` | 233.2 | 212.1 | −9.0% |
| `exception_messages` | 15.5 | 14.2 | −8.6% |
| `gc` | 122.9 | 113.4 | −7.7% |
| `ef_inmemory` | 989.5 | 931.3 | −5.9% |
| `json` | 50.7 | 47.9 | −5.7% |
| `dispatch` | 193.3 | 185.7 | −4.7% |
| `generics` | 4724 | 4565 | −3.4% |
| `reflection` | 153.4 | 150.0 | −2.1% |
| `json_dom` | 110.2 | 108.5 | −1.6% |
| `string` | 271.1 | 276.8 | +2.3% |

That table timed the `ok_or_else` form. The final tree with the `match` form was re-timed over
five rounds on three cases: `arithmetic` −15.4%, `stack` −9.0%, `string` +3.1% (every round
between +2.7% and +5.6%). `string` executes 2.3% fewer instructions with the change
(239.9 against 245.6 billion under `perf stat`) and spends 72% of its time in the native
whitespace loop of `String.IsNullOrWhiteSpace`, which the change does not touch, so the slowdown
is in cycles per instruction there, most likely code placement. Not pursued.

Still leading the capture, as mean inclusive share: `find_generic_method` 3.8%
(9.9% of `gc_handle_ops`), token cache lookups 3.6% (8.8% of `gc_handle_ops`),
`GenericLookup::make_concrete` 3.2% (15.9% of `conditional_weak_table_ops`, mostly under
`get_field_type` in `ldfld`), `init_locals` 2.4% (13.0% of `stack`).

## Finalizer startup failure hangs the main thread

A correctness bug, not a performance finding, but this review hit it; it is now fixed, as the end of
this section describes. Managed thread IDs are never reused and are capped at 65,535 per process
(`allocate_managed_thread_id`, `crates/dotnet-vm/src/threading/basic.rs:198`; R08).
`static_fields_cold` builds a VM, and so a finalizer thread, per iteration, and Criterion's 10 s
profile mode ran out of IDs. In `cold_setup_load` the main thread panicked ("managed thread ID
exhaustion: compact ObjectRef supports IDs 1..=65535: 65536") and the process exited. In
`cold_first_use_load` the finalizer thread panicked with the same message and the main thread waited
forever. `spawn_owner_inner` catches the panic, marks the worker `Lifecycle::Leaked` and notifies
(`crates/dotnet-vm/src/threading/workers.rs:264–279`), but `wait_for_canonical_startup`
(`executor.rs:1015`) leaves its loop only on an abort request or a settled canonical service,
neither of which a dead finalizer thread produces. The process hung for 18 minutes before it was
killed. The evidence is in `target/perf-traces/36/vm/run1/run1-static_fields_cold-failures.md`.

**Fixed after the review.** A panic on the finalizer thread skipped the `canonical.close()` at the
end of `run_finalizer_thread`. The thread's closure in `start_finalizer_thread` now catches the
panic, reports it as the VM's fatal error ("the finalizer thread panicked: …"), which requests an
abort, closes the canonical service and resumes unwinding, so the registry still records the
worker as leaked. The waiting thread wakes and `Executor::run` returns the error. A panic after the
service opened is handled the same way, so requesters no longer queue for an owner that is gone.
`finalizer_startup_panic_closes_the_service` injects a startup panic; without the fix it times
out. The ID cap itself remains (R08 in the plans README).

## Not covered

- `metadata_load`, `managed_ptr_serde` and `runtime_primitives` run no guest code; use the
  `perf` backend for them.
- Lead 9's wall time beyond CPU, the main thread waiting for the finalizer thread, is invisible to
  the VM profiler (see [Profiler fixes](#profiler-fixes)).
- The baseline's other MT/ST differences (for example `alloc_throughput` MT +4%) were not
  attributed.

## Slice 4

This review needed two views that no single capture gives: function shares averaged over many
captures (with per-process captures merged), and a generic leaf such as `Arc::drop` attributed to
the workspace frames that reached it. `analyze.py` and `callers.py` in `target/perf-traces/36/vm/`
answer both from folded stacks. If they are needed again, slice 4 is a multi-capture `dnprof`
report built from them.

## Artifacts

All under `target/perf-traces/36/` (ignored; packed by `scripts/pack_artifacts.py`):

| Path | Contents | Size |
|---|---|---:|
| `baseline/` | timing baseline: per-run Criterion homes (bundled), logs, `timing-summary.csv`, `baseline-table.md`, `stat-summary.csv`, binaries and inputs | 140 MB |
| `vm/` | the 47 pinned captures, `driver.py`, `driver.log`, `analyze.py`, `callers.py`, `reexport.sh`, `cross.md`, `functions.csv`, `entries.csv` | 317 MB without the two runs below |
| `vm/run1/`, `vm/run2-unpinned/` | the first run (before the timer fix) and the unpinned second run | 356 MB, 367 MB |
| `vm-st/`, `vm-recheck/` | the ST captures and the flat MT `runtime_type` re-capture | 5 MB |
| `perf-check/json/` | the `perf` capture that confirms lead 1 | 25 MB |
