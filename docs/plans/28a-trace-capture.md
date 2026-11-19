# Re-trace every benchmark suite and record findings

**Status:** Complete
**Outcome:** Every in-scope Criterion case has a quality-checked profile at one recorded commit
or a specific recorded reason it could not be captured. [TRACING_FINDINGS.md](../TRACING_FINDINGS.md)
is rewritten from that evidence, with each finding ranked and given a disposition that hands off to
[28b](28b-trace-remediation.md).

## Problem

Before this plan, the only profile set dated from 2026-08-06. It covered the 17 `end_to_end`
cases that existed then and none of `cold_start`, `metadata_load` or the microbenchmarks. Plans
08–27 subsequently replaced the continuation machinery, added frame homes, canonical reflection
objects, shared GC handles, a finalizer thread, string interning and `DynamicMethod`. The old
findings 3 and 4 needed re-measurement; the warm-resource-lookup and `string` code-placement
items rested on isolated measurements. Cases added since the old capture included `gc_handle_ops`,
`gc_cross_arena`, `heap_access`, `async_await`, `exception_messages`, `resource_cold_load` and
`resource_warm_lookup`. The current capture and its limits are in the
[manifest](evidence/28a-capture-manifest.md).

## Scope

**In:** all Criterion bench targets in `crates/dotnet-benchmarks/benches`:
- `end_to_end`, every case
- `cold_start` (lazy and eager)
- `metadata_load`
- `runtime_primitives`, `runtime_type`, `static_fields`, `substring` and `managed_ptr_serde`

Default features (`multithreading`) are the primary configuration. Also capture
`--no-default-features` for the `end_to_end` cases, because single-threaded is a supported
configuration and lock or atomic costs should show up as a difference between the two. Capture one
`bench-instrumentation` run of `end_to_end` for its counters: allocation pressure by source,
`cache_key_clone_total`, and cache hit/miss rates.

**Out:**
- Integration-test fixtures and host-project rungs as profiling targets. They are one-shot runs
  dominated by startup ([BENCHMARK_WORKFLOW.md](../BENCHMARK_WORKFLOW.md#pick-the-right-target-bench-not-fixture)).
  EF and JSON behavior is already covered by the `ef_inmemory`, `json` and `json_dom` cases.
- Code changes, other than fixing capture tooling that blocks a trace. Fixes belong to 28b.
- New benchmark cases, except where a finding cannot be measured without one. Record that need as
  a 28b item rather than adding the case here.

## Design

Use `scripts/profile_perf.sh bench` with the `profiling` Cargo profile and the default
`--backend auto`. Store captures under `target/perf-traces/`, which is not committed. Record in the
findings doc:
- the commit
- the host CPU and kernel
- the backend and its sampling settings
- the exact command for each capture

A capture counts only if the script's `[quality]` summary has no warnings. Recapture any case that
warns (too short, idle-dominated, or polluted by a subprocess), for example with a longer
`--measurement-time`. Pair each profile with a plain `cargo bench` time and `perf stat`
instruction count for the same case, so later changes can be compared by instructions rather than
by noisy time alone. This matters for `string`.

Follow the reading rules already in TRACING_FINDINGS.md:
- Self and inclusive shares are different measures; never add inclusive shares.
- A share is a hypothesis about cost, not a predicted speedup.
- Keep warm and cold tracks separate.

Look at the whole suite before diagnosing any one case. A cost that recurs across cases, such as
descriptor rebuilding or `Arc` churn, outranks a single-fixture hotspot.

## Slices

### 1. Capture

Build once, then capture each target in the scope list. Keep a capture manifest: case,
configuration, command, quality summary, wall time and instruction count. Every in-scope case
needs a passing capture or a recorded reason it could not be profiled.

### 2. Analyze and rewrite TRACING_FINDINGS.md

Replace the dated snapshot with one for this capture, keeping the durable sections ("How to read
the profiles", the rejected inline-cache design and its rules, "Warm and cold performance
tracks"). For each finding, record:
- **Evidence:** cases, self/inclusive shares, and the hot symbols and call paths.
- **Mechanism:** a hypothesis from reading the source, with code paths.
- **Proposed check:** the A/B measurement that would establish causality.
- **Expected reach:** how many cases are affected, and on which track.
- **Disposition:** *fix in 28b*, *needs design (Not yet planned)*, *accepted*, or *refuted*.

Close out each old finding (3, 4, 5) and the README's "Warm managed resource lookup", "String
benchmark is code-placement sensitive" and "Possibly write-only interpreter state" items. Each is
confirmed with new numbers, superseded, or refuted. Compare old and new shares only where the
configuration matches.

### 3. Hand off

Fill in 28b's batch table with the findings marked *fix in 28b*, in rank order, each naming its
owning files and the bench cases that will verify it. Move *needs design* findings to the plans
README's "Not yet planned" section.

## Done when

Every in-scope case has a passing capture or a recorded reason it has none. TRACING_FINDINGS.md
describes this capture and states every finding's disposition. The old open findings and the
related README items are reconciled. 28b's batches are populated, or 28b is marked
"Complete — nothing actionable" with the reason.

## Ask the maintainer only if

- The host cannot produce clean captures, for example because of `perf_event_paranoid` or
  `mlock` limits that need `sudo`.
- A finding implies a change to a rule in the rejected-design section.
- A cost is attributable only to a correctness or safety mechanism, such as overflow checks,
  barriers or provenance checks, and removing it would be the fix.
