# Measured costs of VM operations and the scheduler

**Status:** Complete without runtime changes.
**Outcome:** Retain only demonstrated, correctness-preserving improvements to the common
operation/invocation path or scheduler, with matched evidence of their benefit and regression
checks. Close without runtime changes if the measurements do not justify one.

The maintainer accepted Plan 33's measured affinity-dependent contention tradeoff; the
one-core slowdown was neither repaired nor fully explained. The frozen post-33 ST and MT
baselines and the disposition of all six conditional slices are recorded in
[the performance evidence](evidence/34-vm-operation-performance.md); no candidate had enough
mechanism evidence to justify a production experiment.

## Scope and prerequisites

This is the optional last stage of the async runtime review (`docs/async-runtime-review.html`, deleted after plans 29–35 completed; last present at commit `5ff1f750`).
Complete [29](29-vm-operation-foundation.md) (operation capabilities and lifecycle),
[30](30-unified-invocation.md) (invocation and trampoline), [31](31-async-vm-workflows.md) (complete workflows),
[32](32-engine-scheduling-boundary.md) (scheduler boundary) and [33](33-async-wait-notification.md)
(wait registration and notification) first. Each predecessor
owns the cost and correctness of its own migration, including preservation of its synchronous
fast paths and diagnosis of regressions. Plan 34 is not a budget for introducing regressions
or postponing required fast paths, progress guarantees or cleanup in 29–33.

The review proposes immediate completion, activation allocation, root storage and similar
opportunities, but did not measure them. The source locations below are starting points in
the pre-migration implementation; follow their replacements in the actual completed
architecture. Do not revive staging/redispatch, recursive driver entry, duplicate synchronous
and asynchronous call semantics, or a second wait protocol to obtain a faster measurement.

Preserve the [invariant registry](../INVARIANT_REGISTRY.md), logical ST owner/finalizer identity
and MT cross-arena protocol, scoped access, root discovery and transfer, exact invocation
commitment, exception/filter ordering, cancellation and shutdown, scheduler fairness and
GC service. No guest coverage changes, weakened runtime checks, unchecked indexing, speculative
instruction-offset caches, new allocator or external async runtime, global compiler/layout
flags, or unrelated metadata/Unicode optimization. The latter problems remain in their
existing backlog. Use safe changes first; any genuinely new safety premise or guest-behavior
change needs a separate decision, not a performance exception.

## 1. Admission and baseline

Freeze the source after 29–33 and record its revision, dependency/toolchain and fixture identities.
Use the [28a capture manifest](evidence/28a-capture-manifest.md), [28b remediation evidence](evidence/28b-remediation.md)
and [benchmark workflow](../BENCHMARK_WORKFLOW.md) for the matched capture procedure; apply
the interpretation and quality rules in [trace findings](../TRACING_FINDINGS.md).
The historical 28b baseline provides context for the program's cumulative cost (compare with
equivalent work/configuration, or identify incompatible harness changes), but the fresh
post-33 source is the control for deciding whether any optional optimization is beneficial.
For later slices also freeze the last accepted increment: isolate the candidate before
combining changes. Retain matched artifacts for the final combined comparison with the post-33
base.

- Use identical verified managed fixtures, support assemblies, work counts and exit/checksum
  results, profile, CPU placement/host conditions, Rayon settings and benchmark arguments.
  Warm fixture builds outside captures; keep cold first-use and reused-VM measurements
  separate. Default benchmark features enable MT; compare default MT to default MT and
  `--no-default-features` ST to ST. If selecting features explicitly, use
  `--no-default-features --features multithreading` for MT. Keep instrumentation and
  validation builds in separate lanes and Criterion homes.
- Capture unprofiled Criterion means and 95% CIs from the same optimized profile on both sides,
  repeated with interleaved order where possible; use exact selected IDs and check the
  requested benchmark actually executed. Use matched fixed-work `perf stat -r 5` instructions
  on the selected executable/one-body test, including the setup and teardown scope. Capture
  separate quality-checked profiles with `profile_perf.sh`; preserve command manifests,
  binary identities/symbols and quality reports. Retry unusable signals, record persistent
  limits, and do not substitute the timing taken during profiling. Fixed-work process counts
  cannot by themselves isolate a tiny per-operation change.
- Where allocation motivates the change, measure allocations/count/bytes and live/peak
  memory or retained capacity for equivalent work and at lifecycle boundaries, using appropriate
  allocation profiling or scoped counters. Existing instrumentation reports selected pressure
  charges and cache estimates, not total allocator traffic; the reused-VM warm-resource runner
  has no such snapshot. Keep instrumented timings separate and do not read missing metrics as
  zero. Where GC/parking matters, record observed pause counts and distributions, wait/resume
  latency and CPU use in addition to wall time. Existing instrumented `gc_pause_p99/gc` and
  `gc_pause_p99/gc_cross_arena` IDs are custom GC observations, not scheduler latency or pooled
  p99s; treat unavailable estimates honestly.
- Attribute the mechanism before changing code: locate the work in production, identify
  repeated activity or a real allocation/check/transition cost, and show reach on a relevant
  enabled workload. Do not add overlapping inclusive sample shares or interpret them as
  removable time. Compare actual work, not merely the sampled symbol.
- Historical controls matter: [plan 13's Substring experiment](13-async-intrinsic-api.md#substring-fast-path-measurement)
  established a material small-input cost from indiscriminate future setup, with large-input
  controls. [Plan 16's dispatch history](16-retire-legacy-continuations.md#accepted-costs)
  found a large MT regression from inlining `step_normal` and code-placement sensitivity
  of MT `string`. Repeat unexpected wall changes across fresh builds/layouts as appropriate,
  inspect instruction counts, generated code and frontend/store-forwarding evidence where
  needed. Equal instruction counts do not prove equal speed, nor does a moved hot loop
  demonstrate that the candidate removed work. Do not reintroduce the rejected 28b candidates
  on the strength of one improved benchmark.

Screen all registered ordinary `end_to_end` IDs in both configurations against this base.
In particular keep `dispatch`, `stack`, `reflection`, `string`, `alloc_throughput`, `gc`,
`gc_cross_arena`, `heap_access`, `span`, `span_equality`, `memory`, `generics`, `async_await`,
`json_dom`, `linq_pipeline` and `ef_inmemory` as throughput and representative regressions.
The registry is `BENCHMARK_CASES` in `crates/dotnet-benchmarks/src/lib.rs`, with actual
selection in `benches/end_to_end.rs`; `load_dominated` runs only in cold_start.
`async_await` exercises guest TaskCompletionSource and already-completed ValueTask awaits,
not the host Rust future protocol. `gc_cross_arena` exercises shared static roots and can
run with one arena; it does not establish a contended wait or multiple active guest arenas.
For a host operation or wait claim, add narrowly scoped measurement of the actual enabled
path only if existing benchmarks cannot distinguish the mechanism. Require fixed counts,
verified outputs, real managed/native calls and actual suspension/collection/notification
where claimed, not a mocked control object or setup that supplies the result.

Admit an individual candidate only with a reproducible baseline cost and a concrete
hypothesis of removing it without changing contracts. A cost already eliminated by the
predecessors, absent in relevant workloads, below resolution, or not identifiable with a
reliable measurement is a documented skip. Do not implement all slices by default. Decide
whether an admitted isolated experiment survives based on the matched results below.

## 2. Conditional measured slices

Each row is a possible production experiment, not a finding or a mandatory implementation.
Choose the smallest enabled change affecting the measured mechanism. For each row run the
named controls in both ST and MT except where the benchmark manifest requires MT; use explicit
separate MT contention cases where necessary. Run all other ordinary end-to-end IDs as a
regression screen before retaining the change.

| Candidate and admission evidence | Production starting point and allowed experiment | Target/control evidence and required behavior |
|---|---|---|
| Immediate completion: measured setup/poll/reply activity despite a ready result | `start_native_inner`, `advance_native_effect_once` in `stack/native_effects.rs`, and `VmEffects::call_inner` in `dotnet-vm-ops/src/effects.rs`. Remove demonstrably redundant work in the common destination/trampoline for immediate results. Retain initialized/ready synchronous probes and the existing measured bounded selectors; no alternate semantics or recursive polling. | `substring`: `substring_empty_small`, `substring_large`; `end_to_end`: `span_equality`, `dispatch`, `reflection`, `string`. A targeted real managed/native invocation workload contrasts immediate and suspended children, exception and success, zero/one result. Check transparent/capturing filters, constructor publication, result transfer and bounded turns. |
| Activation allocation: measured repeated future/control or auxiliary-vector allocation, not merely allocator self samples | `NativeActivation` and `CallState` in `stack/context.rs`, `NativeFuture`, `NativeControl` in `effects.rs`, and the enabled successors. Measure sizes and allocation origins; consider avoiding an auxiliary allocation or reusing owned capacity via safe ownership. Retain pinning, destruction order, thread affinity and stable identities; no pooling of live references or controls shared by independent activations. | `substring_empty_small`, `substring_large`; `end_to_end`: `span`, `memory`, `reflection`, `alloc_throughput`, `gc`; measure real nested native calls and roots after success, abandonment/panic and retirement, retained capacity at idle/shutdown, and cold-start overhead if setup changes. |
| Root storage: measured unnecessary root-cell allocation, clone or scan work | `RootedValue`, `RootCell`, `NativeRegion::root` / fetch in `effects.rs` and transfer in `stack/native_effects.rs`. Explore a safe representation or eliminating redundant copies within one actual owner; keep all live GC references traced, pointer descriptors validated, destination rooted before source removal, stale identifiers rejected, no raw cached address across await. | `end_to_end`: `reflection`, `heap_access`, `gc`, `gc_cross_arena`, `alloc_throughput`; `substring_large`; actual suspended reference/value/byref calls across collection and MT foreign-arena access. Inspect root counts, allocation/capacity and GC pause observations; verify alias preservation, nested pointers and cleanup after abort. |
| Access grants: measured transition/entry overhead in bounded leaf work | `NativeControl::enter`, `VmAccess::with`, `poll_native_impl` in `effects.rs`. Where redundant setup is proven, group compatible bounded accesses under the existing scoped grant and proof. Retain generative closure, exclusive access and adapter reset, bounded grant/safepoint policy, no lease or lock spanning suspension. | `end_to_end`: `span`, `span_equality`, `string`, `memory`, `heap_access`, `static_fields` target separately; `substring_large` and small-input control. Measure grants/turns and GC responsiveness, including exhaustion, contention, nested calls and panic cleanup. No unrestricted larger quantum justified by throughput alone. |
| Dispatch: measured redundant preparation, descriptor movement or bookkeeping on the common path | `stack/call_ops_impl.rs` (`prepare_method_initialization`), `dispatch_pending_native_call` in `stack/native_effects.rs`, and the common invocation successor. Reuse exact prepared metadata where its ownership permits; eliminate a proven redundant operation, not a check. Existing VMT/exact constrained metadata cache rules remain; compare resolved method and final dispatch lookup with the uncached path. Do not infer unused execution fields from a name search. | `end_to_end`: `dispatch`, `generics`, `stack`, `reflection`, `linq_pipeline`, `ef_inmemory`; `static_fields` and `runtime_type` targets; `runtime_primitives/eval_stack_push_i32_pop_safe` as a stack floor control. Verify interface variance, generic identity, tail/jmp, delegate redirection and capture semantics; add cold-start measurements if preparation/setup changes. |
| Parking: measured excess wakeups/CPU activity or avoidable wake-to-resume latency after 33 | The scheduler/outcome and registration successor to `PendingWait::sleep_action`, `NativeWaitSleep` in `stack/native_effects.rs` and the current executor wait path in `executor.rs`. Change only redundant scheduling work within the established notification, predicate and deadline protocol. No polling fallback introduced to mask lost wakeups, no delay/batch adjustment at the expense of service or correctness. | `end_to_end`: `async_await` (guest workload control), `gc`, `gc_cross_arena`, `dispatch`; measured real MT monitor/event/Join or canonical/init waits with signal-before-park race, timeout and shutdown, actual two-owner contention and forced GC/service wake. ST logical waits, deadlines and finalizer deferral are separate controls. Compare signal-to-resume/deadline lateness distributions with observation counts, CPU/idle wakeups and throughput; test repeated progress and cancellation under load. |

The `substring` target's IDs are registered in `benches/substring.rs`;
`static_fields` and `runtime_type` are both target and single exact ID (respective
`benches/*.rs`), and the eval-stack ID is registered in `benches/runtime_primitives.rs`.
For cold setup tradeoffs use `cold_start/arithmetic`, `json` and `load_dominated` cases
(exact IDs `cold_start/<case>/lazy` and `cold_start/<case>/eager` within the cold_start executable);
compare equivalent loader modes and fresh-child runner/RSS. A new targeted benchmark is
an admission instrument, not evidence of a benefit until a matched experiment is run.

## 3. Retention, validation and closure

- Retain a candidate only when repeated matched measurements show improvement outside noise
  on its stated target, with corroborating evidence consistent with the proposed mechanism
  (e.g. allocation reduction, fixed-work instructions or wait latency). Check for displaced
  costs, including other workloads, ST versus MT, startup/retained memory and pause/progress
  behavior. Investigate repeatable regressions and screen changes larger than 5% with longer
  matched repetitions; smaller reproducible material costs also matter. A flat target,
  non-reproducing signal, unexplained layout-only improvement, degraded safety/progress or a
  demonstrated material regression means revert and record the refuted or inconclusive
  candidate. A real tradeoff requires maintainer decision supported by evidence, not a
  predicted speedup or an aggregate that hides the regression.
- Preserve and run the predecessor regressions for operation lifecycle, invocation, static
  initialization, construction, canonical identity, synchronized entry, reflection, filters,
  scheduler and wait races. Run affected differential guest cases, ST and MT feature
  validation and `./check.sh --fast`; apply the deeper [CI](../CI.md) lanes for changed
  premises. Maintain compile-fail doctests for scoped access/no escape and thread affinity.
  Run the pinned Tree Borrows Miri selections for real-context collection/root transfer,
  stale handles, adapter reset and abort, pointers and receiver homes, and add focused
  regressions for changed unsafe premises. Run applicable Loom STW/worker/wait races for
  synchronization changes. No zero-match or unexpectedly ignored test, unbounded deadlock,
  absent pause estimate or failed measurement counts as passing evidence.
- Record fresh evidence in `docs/plans/evidence/34-vm-operation-performance.md` when the
  plan is executed: frozen revisions and exact commands/IDs/features, fixture identities,
  artifact index (raw binaries, timing estimates, stat repetitions, quality and profiles,
  allocation/latency observations as applicable), test results, and disposition of each
  candidate (skipped, retained, reverted/refuted or inconclusive with reason). Record
  accepted costs and limits explicitly. Update [TRACING_FINDINGS.md](../TRACING_FINDINGS.md)
  with the measured conclusions, and owning subsystem/invariant docs for retained changes.
  Do not record speculative improvements as findings.
- Close when all admitted experiments have a disposition with evidence, the combined
  retained production path passes the regression/feature gates and matched post-33
  comparison, and no unresolved demonstrated regression from the program is hidden here.
  Re-baseline the affected Criterion histories deliberately. If no candidate qualifies, close
  on the recorded admission measurements and skip/refutation reasons, with the completed
  predecessor architecture unchanged. No minimum speedup, number of accepted changes,
  or performance-driven safety compromise is required.

Ask the maintainer only if a measured speedup makes a material tradeoff in another workload
or lifecycle cost, if new safety or guest-behavior assumptions are needed, or if the candidate
requires a wider redesign than the measured mechanism warrants.
