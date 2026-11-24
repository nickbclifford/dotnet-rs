# Act on the re-trace findings

**Status:** Complete
**Outcome:** Each finding that [28a](28a-trace-capture.md) marked *fix in 28b* is resolved with a
before/after measurement on its named bench cases, or is reclassified with evidence. No change
alters guest-visible behavior or weakens a safety check.

## Problem

28a ranks current hot paths across the benchmark suites. This plan implements the actionable
findings. A profile share alone does not authorize a change: each fix needs an A/B measurement
showing it causes the improvement.

## Scope

**In:** changes that remove measured overhead on the paths 28a names, with regression coverage
where behavior could change, and updates to TRACING_FINDINGS.md and BENCHMARK_WORKFLOW.md.

**Out:**
- Findings 28a marked *needs design*. They go to the plans README and get their own plans.
- Instruction-offset inline caches and any other design that conflicts with the rules in
  TRACING_FINDINGS.md.
- Unchecked indexing or removing a safety, barrier or provenance check without maintainer
  approval.
- Bench-profile flags such as `-align-loops`, unless 28a's evidence covers enough layouts and
  cases to justify one.

## Design

For each fix:
1. Measure the named cases before the change: Criterion time and `perf stat` instructions on the
   same host and configuration.
2. Make the smallest change that targets the mechanism.
3. Measure again, including the cold-track cases when the change trades warm cost for setup cost.
4. Check the other `end_to_end` cases for regressions.

Report the result with Criterion's confidence intervals. If a change does not move its target
outside noise, revert it and mark the finding *refuted*. Any new cache follows the
cache-test rule in TRACING_FINDINGS.md: compare the resolved method and the final dispatch lookup
against the uncached path.

## Slices

### 1. Batches from 28a

28a's final slice filled this table. Each row is one enabled increment: the change lands with its
measurement and tests, and the VM uses the new path.

Record compact outcomes and ignored-artifact indexes in the [28b evidence ledger](evidence/28b-remediation.md).

The first four rows follow the [warm ranking](../TRACING_FINDINGS.md#findings); row 4
is localized rather than a suite-wide GC ranking. Integrity defects follow separately: they have
no comparable warm work-weighted rank. Cold startup and warm execution are not pooled. Each row
is an investigation, not a license to assume its mechanism or a predicted speedup.

For each enabled-path change, reproduce a matched before/after on the named cases using the
[manifest](evidence/28a-capture-manifest.md) and [Protocol M](../../REVIEW.md#protocol-m-used-verbatim-by-all-capture-steps). Use the bounded shared-workstation lane, short matched regression screens and targeted timing/profile measurements described there. Compare default MT and ST for changed `end_to_end` paths; use the separate counters lane only for counter corroboration. Fixed-work instructions include setup and cannot prove a tiny warm-loop delta. Record a baseline, including its absence for broken cases, before changing behavior; retain logs, quality and symbols. Revert or reclassify with evidence if a hypothesized optimization does not move its target outside noise. Preserve regression tests and the enabled application/bench path, not just a helper. Check all other end-to_end cases and relevant cold cases for regressions. Never add overlapping inclusive shares or treat a share as speedup.

| Order | Finding | Owning files (starting points) | Verifying cases/configs and enabled-path acceptance | Result |
|---|---|---|---|---|
| 1 | [Descriptor and ownership lifecycle](../TRACING_FINDINGS.md#1-descriptor-and-ownership-lifecycle) | `crates/dotnet-types/src/generics.rs`, `crates/dotnet-vm/src/cache.rs`, `crates/dotnet-vm/src/stack/resolution_ops_impl.rs`, `crates/dotnet-assemblies/src/loader.rs` | Default MT and ST `generics`, `conditional_weak_table_ops`, `dispatch`, `linq_pipeline`, `ef_inmemory`, `resource_warm_lookup`, `resource_cold_load`; default cold-start arithmetic/json lazy/eager. Identify one redundant clone, A/B the actual resolver/dispatch path, measure cold first use and cache memory; retain arena lifetime and exact keys. Compare resolved method **and final dispatch lookup** against uncached path in cache tests. | Refuted: borrowed-key candidate reverted after a reproducible MT string regression despite dispatch/generics gains. Matched cold, memory, regression and dispatch-equivalence evidence is recorded; see [disposition](evidence/28b-remediation.md#row-1-disposition-2026-11-21). |
| 2 | [Evaluation-stack and context floor](../TRACING_FINDINGS.md#2-evaluation-stack-and-context-floor) | `crates/dotnet-vm/src/stack/stack_ops_impl.rs`, `crates/dotnet-vm/src/stack/context.rs`, `crates/dotnet-vm-data/src/stack.rs` | Default MT and ST `arithmetic`, `stack`, `span`, `memory`; default `runtime_primitives/eval_stack_push_i32_pop_safe`. A/B a specific safe redundant access/bookkeeping change in the enabled interpreter and primitive; test underflow, rooting, frame and malformed-IL behavior without weakening checks. | Refuted. The direct physical-pop candidate was reverted after a reproducible MT string regression. The correctness tests and [matched evidence](evidence/28b-remediation.md#row-2-disposition) are retained. |
| 3 | [Allocation, temporary keys and dispatch](../TRACING_FINDINGS.md#3-allocation-temporary-keys-and-dispatch) | `crates/dotnet-vm/src/cache.rs`, `crates/dotnet-vm/src/stack/resolution_ops_impl.rs`, `crates/dotnet-types/src/generics.rs`, `crates/dotnet-assemblies/src/loader.rs` | Default MT and ST `generics`, `conditional_weak_table_ops`, `dispatch`, `linq_pipeline`, `ef_inmemory`; default cold-start arithmetic/json lazy/eager and metadata `load_corlib/lazy`, `load_corlib/eager`. Trace one construction to its owner; A/B actual allocation/key reuse, report allocator/hash/ownership movement together, cold latency and memory. Coordinate with row 1; do not count overlapping effects twice. | Refuted and reverted after repeat MT dispatch and other end-to-end regressions. See the [matched evidence](evidence/28b-remediation.md#row-3-disposition). |
| 4 | [Pointer synchronization and localized collection work](../TRACING_FINDINGS.md#4-pointer-synchronization-and-localized-collection-work) | `crates/dotnet-value/src/pointer/serde.rs`, `crates/dotnet-value/src/pointer/mod.rs`, `crates/dotnet-vm/src/stack/managed_ptr_decode_cache.rs`, `crates/dotnet-vm/src/gc/mod.rs` | Default `ManagedPtr::read_resolved_unchecked/heap`, `ManagedPtr::read_resolved_with_heap_cache_unchecked/heap_hit`, `ManagedPtr::read_resolved_with_heap_cache_unchecked/heap_miss`, `substring_empty_small`, `substring_large`; default MT and ST `heap_access`, `memory`, plus default cold-start arithmetic/json lazy/eager. A/B a demonstrated redundant guard scope or registry operation on the enabled path, with pointer/arena lifetime, concurrency, barriers and provenance tests intact. | Registry candidate refuted and reverted after a repeat substring regression. [Matched evidence](evidence/28b-remediation.md#row-4-registry-disposition). |
| 5 | [Duplicate instrumentation IDs](../TRACING_FINDINGS.md#instrumentation-duplicate-ids) | `crates/dotnet-benchmarks/benches/end_to_end.rs` | Instrumented `gc` and `gc_cross_arena`: before `--list` shows duplicate IDs and shared estimates; after, enabled ordinary wall and custom pause runs have distinct listed IDs, units, independent artifacts and no cross-unit comparisons. Run both exact and unfiltered selection; record appropriate before/after behavior and measures, not fictitious separate pre-fix instructions. | Separated: 27 unique IDs, independent histories and a clean instrumented output root; exact and unfiltered exercised. Before gc wall 402.432 ms and custom 2,214.533 gc_pause_p99_us; after 404.734 ms and 1,783.417 gc_pause_p99_us. The cross-arena custom estimate remains unavailable (row 6); pre-fix instruction scope was combined. [Evidence and limits](evidence/28b-remediation.md#instrumented-wall-and-pause-identities). |
| 6 | [Zero custom pause measurement](../TRACING_FINDINGS.md#zero-custom-pause-measurement) | `crates/dotnet-benchmarks/benches/end_to_end.rs`, `crates/dotnet-metrics/src/lib.rs` | Instrumented `gc_cross_arena` and `gc`, exact and unfiltered. Reproduce zero-sample error before; after, an enabled run reports absence honestly without an invalid estimate, and real observed pauses retain correct units and bounds. Do not fabricate zero p99; verify snapshots and wall/custom separation with row 5. | Enabled reporter cancels absent/zero-total custom samples before Criterion analysis, preserves the last snapshot and archives stale custom history; positive p99 remains in microseconds and obeys the bound. Exact and unfiltered runs pass without the zero-measurement diagnostic; regression tests, guard, and benchmark checks pass. The cross-arena custom estimate is honestly unavailable (0 observations), not a speedup. [Evidence and limits](evidence/28b-remediation.md#absent-gc-pause-observations). |
| 7 | [Repeated cold-load warm-up memory pressure](../TRACING_FINDINGS.md#cold-start-load-dominated-criterion-memory) | `crates/dotnet-benchmarks/benches/cold_start.rs`, `crates/dotnet-benchmarks/src/lib.rs`, `crates/dotnet-assemblies/src/loader.rs` | Default `cold_start/load_dominated/lazy` and `eager`: retain before stalled logs, RSS/reclaim and five one-body stat results (no valid prior CI/profile); diagnose growth while preserving fresh-loader semantics. After, obtain warning-free full Criterion/profile and stat, measure peak memory and compare fixed-work counts; check arithmetic/json lazy/eager and first use. | Repaired: fresh-child cold runs and worker shutdown enabled; both cold profiles and timings pass. The maintainer accepted the observed JSON timing cost. Matched regression checks and measurement limits are recorded in the [evidence](evidence/28b-remediation.md#fresh-loader-lifetime-investigation). |
| 8 | [Cold eager options applied too late](../TRACING_FINDINGS.md#cold-start-eager-option-too-late) | `crates/dotnet-benchmarks/src/lib.rs`, `crates/dotnet-benchmarks/benches/cold_start.rs`, `crates/dotnet-assemblies/src/loader.rs` | Default `cold_start/arithmetic`, `json` and `load_dominated` lazy/eager: document before partially eager CoreLib; after, verify options before support/CoreLib initialization while retaining validation, then remeasure full enabled path and memory. Compare against old measurements only as differently configured paths; row 7 must resolve the missing load-dominated CI/profile first or record its continued absence. | Resolved as a configuration correction: support/CoreLib and later dependencies use initial options, with support signatures forced eager. Correct eager means for arithmetic/JSON/load-dominated are 307.17/249.42/65.288 ms versus the partially eager baseline 282.68/223.00/50.405 ms; lazy means are 285.64/223.65/48.805 versus 282.34/224.15/47.745 ms. These are not whole-graph speedups; repeats, CIs, instructions, memory and decode observations are in the [ledger](evidence/28b-remediation.md#cold-read-options-before-loader-initialization). |

VMT remains the only virtual-target cache; constrained exact metadata outcomes retain their exact
semantic keys and live dispatch lookup. No instruction-offset target cache or safety-check removal
is authorized. Row ordering does not imply the unranked integrity fixes must wait if needed to
make another measurement valid.

### 2. Close

Recapture the cases whose profiles changed, using 28a's commands, and update TRACING_FINDINGS.md
with each finding's final status and numbers. Run the CI checks from [CI.md](../CI.md) for the
combined changes: clippy `-D warnings`, doc-drift, the feature matrix, the `dotnet-vm` unit tests
and the affected Miri/Loom lanes for any unsafe or concurrent code touched. Re-baseline Criterion.

The combined sweep covered 56 matched pairs. None of the nine flagged
end-to-end timing increases reproduced in both longer repeats. All nine
final profiles passed quality review after two recaptures. The full feature
matrix and diagnostic guards passed across the isolated run and standalone
retries. Final Criterion baselines and the trace mirror were verified outside
the workspace target. [Closure evidence](evidence/28b-remediation.md#closure-artifact-index)

## Done when

Every *fix in 28b* finding is resolved with recorded before/after numbers or refuted with
evidence. No `end_to_end` or `cold_start` case regresses outside noise without an accepted reason
recorded in TRACING_FINDINGS.md. The prescribed checks pass.

## Ask the maintainer only if

- A fix would trade one track for the other, for example a warm speedup that costs cold-start or
  RSS.
- A fix would change a documented invariant in
  [TYPE_RESOLUTION_AND_CACHING.md](../TYPE_RESOLUTION_AND_CACHING.md) or
  [GC_AND_MEMORY_SAFETY.md](../GC_AND_MEMORY_SAFETY.md).
- A finding needs a larger redesign than its batch row describes.
