# Act on the re-trace findings

**Status:** Not started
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

28a's final slice fills this table. Each row is one enabled increment: the change lands with its
measurement and tests, and the VM uses the new path.

| Order | Finding | Owning files | Verifying cases | Result |
|---|---|---|---|---|
| — | *(populated by 28a)* | | | |

### 2. Close

Recapture the cases whose profiles changed, using 28a's commands, and update TRACING_FINDINGS.md
with each finding's final status and numbers. Run the CI checks from [CI.md](../CI.md) for the
combined changes: clippy `-D warnings`, doc-drift, the feature matrix, the `dotnet-vm` unit tests
and the affected Miri/Loom lanes for any unsafe or concurrent code touched. Re-baseline Criterion.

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
