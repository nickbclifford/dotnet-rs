# Performance Trace Findings

This is the current evidence synthesis, not the work queue. The [capture manifest](plans/evidence/28a-capture-manifest.md) is the authoritative inventory of cases, exact commands, retries, quality, estimates, instruction counts, artifacts and reproducible analysis. [Plans](plans/README.md) are the work queue; the [28b handoff](plans/28b-trace-remediation.md) contains the ranked actionable batches; the remediation evidence is in the [28b ledger](plans/evidence/28b-remediation.md).

The canonical source is commit `eaafc193a3e49817223a111df667afe9850a40f6` (C), captured in a detached worktree on an AMD Ryzen 9 9900X, Linux 7.3.4, perf 7.3.4, rustc 1.95.0 and .NET SDK 10.0.114. At C, the registry has 26 cases; 25 are enabled in `end_to_end`. `load_dominated` is cold-start only; `repeated_state_probe` is test-only. The manifest covers the enabled cases in default MT, no-default-features (ST), and instrumentation, plus cold-start, metadata and all five micro targets. It records the missing cold `load_dominated` profiles and estimates, rather than treating them as zero. Smoke and tooling-validation captures are not canonical coverage.

Default captures use `profiling`, `RAYON_NUM_THREADS=4`, `RUSTFLAGS=-Cforce-frame-pointers=yes`, encoded rustflags unset, and auto→perf `cycles:u` at 3,997 Hz with frame-pointer callchains. ST and counters are separate feature lanes. The command pattern, exact executable identities, host settings and per-case effective sample sizes/durations are in Protocol M (plan 28a working review `REVIEW.md`, never merged to main) and the [manifest](plans/evidence/28a-capture-manifest.md#host-commit-and-settings). Cold/metadata groups override requested 30 samples to 20. Captures retained raw data, resolved inline stacks, logs, estimates and symbol-bearing binaries under ignored `target/perf-traces/`; they are needed for review and 28b, not committed evidence.

## Post-33 scheduling and operation costs

The frozen post-33 baseline and conditional operation-performance dispositions are recorded in [Plan 34 evidence](plans/evidence/34-vm-operation-performance.md). The MT `substring_large` time fell by 49.26% in the latest paired recheck versus Plan 32. Faster GC-stop/service rendezvous explains the gap; copy work and GC-stop and fixed-point cycle counts are unchanged. The repeatable single-core synchronized contention slowdown (+5.67% in the latest recheck) reverses on four physical cores (-12.13%); its particular fanout/scheduling cause is not isolated. The maintainer accepted that affinity-dependent tradeoff when closing the Plan 33 gate. The older profiles and rankings below remain historical observations, not post-33 proof of removable work or a forecast of speedup.

## How to read the profiles

- **Self/leaf** shares assign each sample to its final inline frame; disjoint categories can be added. **Inclusive** shares count a matching frame anywhere and overlap; never add them or subtract them from time to predict a speedup. Inline attribution may assign work to a wrapper rather than its inlined operation. Inspect the source and test causality with an A/B.
- The denominators below are sampled **cycle periods**, summed over the entire recorded process, including setup, warm-up, worker threads, measurement and teardown. They are not elapsed time or operation counts. Quality OK and symbol names do not prove complete unwinding: workspace/dependency frame pointers were forced, but prebuilt Rust std and libc frame pointers were not established. Naming a stripped libc leaf does not recover missing callers. Inline ancestry can also reflect outer cleanup rather than active work.
- Criterion means and 95% CIs are from the separate unprofiled profiling-build run. `perf stat -r 5` uses one fixed `--test` body per process plus setup, loader, priming and destruction, not isolated warm-loop instructions. It cannot establish tiny per-operation deltas. Sampling shares have no independent-capture CI; neither shares nor weighted indices are speedup forecasts.
- Default, ST and instrumented code differ. Do not mix their samples or use instrumented times as default baselines. ST still uses Rayon=4 and `Arc`; feature changes also alter layout and code generation. Seven MT/ST pairs have different final requested durations; even matched-duration runs were not interleaved and their individual CIs are not a paired-difference CI. See the [per-lane inventory](plans/evidence/28a-capture-manifest.md#multithreading-versus-no-default-features).
- Warm and cold are separate tracks below. A full suite was inspected before ranking: 24 warm `end_to_end` cases per lane and 21 default micro IDs. The ranking weights each warm case by its Criterion mean, not an equal average of percentages. It is a prioritization index for one body of each case, not a product workload or measured category wall time. Generics and conditional weak tables carry much of that weight; removing both retains the first two ranks. Details, all denominators and executable queries are in [warm analysis](plans/evidence/28a-capture-manifest.md#warm-recurring-cost-ranking).

## Findings

Ranks order the warm investigations by measured reach, not guaranteed benefit; cold and measurement-integrity issues are separate priorities. Each proposed check requires enabled-path before/after measurements and no weakened semantics.

<a id="3-descriptor-and-generic-arc-traffic-open"></a>
### 1. Descriptor and ownership lifecycle

- **Evidence:** Default warm Arc/Weak leaf proxy is a 36.178% work-weighted index across 24 cases (23 reach 1% self); it remains first at 31.292% after excluding both generics and conditional weak tables. For generics, 2,386,452 samples / 3,200,297,337,887 cycle-period units give 34.59% Arc/Weak self, with 30.47% in the subset containing a `dotnet_types` frame; mean 9.415 s (95% CI 9.387–9.443). LINQ is 48.86% self, EF 40.80%, and warm resources 45.89%; the subset is not additional to the parent share. [Derivation and all pairings](plans/evidence/28a-capture-manifest.md#legacy-reconciliation).
- **Mechanism:** Descriptor, generic-lookup and metadata-arena ownership involves shared `Arc`s; cache-key construction may clone owned components even on hits. The leaf proxy includes other lifecycle/Weak work and does not identify an individually removable clone. Counter snapshots are corroboration in a perturbed lane, not attribution of all Arc samples.
- **28b result:** The borrowed VMT-key candidate reduced dispatch and generics timing but also showed a reproducible roughly 6% MT string slowdown in two matched build pairs. It was reverted; cold first-use measurements and validation-only final-dispatch equivalence are recorded. [Evidence and limits](plans/evidence/28b-remediation.md#independent-build-investigation-of-arithmetic-and-string-2026-11-21).
- **Proposed check:** In `dotnet-types` and VM resolver/dispatch/cache consumers, identify a specific redundant owned clone and A/B borrow, move or reuse without changing arena lifetime, key semantics or final dispatch. Measure generics, conditional weak tables, dispatch, LINQ, EF and both resource tracks, including cache memory and cold first use.
- **Expected reach:** Recurs in call, framework, GC and resource cases and in type/static/small-substring micro cases; not a resource-only optimization.
- **Disposition:** **Row 1 candidate refuted in 28b.** The related allocation candidate was also refuted in row 3. Compact identities require an equally long-lived metadata owner.
- **Current state:** The metadata-arena part of the mechanism no longer applies: `ResolutionS` is a `Copy`, non-owning handle that takes no reference count (see [Descriptor Ownership Model](ARCHITECTURE.md#descriptor-ownership-model)). `ConcreteType` and `GenericLookup` still hold `Arc`s, so the generic-lookup and cache-key part stands. The evidence above was captured with reference-counted resolutions.

<a id="4-evaluation-stack-baseline-open"></a>
### 2. Evaluation-stack and context floor

- **Evidence:** The default work-weighted push/pop self index is 15.271% over all 24 warm cases. Arithmetic has 71.81% self (86,440 samples / 103,925,630,997 period; 235.758 ms, CI 234.486–237.014); `runtime_primitives/eval_stack_push_i32_pop_safe` has 65.25% self (101,858 / 140,462,291,294; 16.510 ns, CI 16.444–16.612). Memory and span also show prominent shares. [Pairings and queries](plans/evidence/28a-capture-manifest.md#warm-recurring-cost-ranking).
- **Mechanism:** Wrapper bookkeeping, tracing, frame-height and fallible vector operations are co-attributed; samples do not separate required safety from avoidable work.
- **Proposed check:** A/B a specific redundant context access or safe implementation in stack wrappers and `EvaluationStack`, with arithmetic, stack, span, memory and the primitive; preserve underflow, rooting, frame and malformed-IL behavior. Do not substitute unchecked indexing or remove checks.
- **Expected reach:** Broad interpreter work, especially floor-style fixtures; the primitive's setup-inclusive process instructions are not per-push counts.
- **Disposition:** **Row 2 candidate refuted in 28b.** Mapping the checked physical pop directly improved the named warm end-to-end cases by 6.20–17.07% and the default primitive by 9.15%. The MT string slowdown reproduced at 2.43% and 2.23%, so the runtime change was reverted. The underflow, frame-accounting and trace-order regressions were retained. [Matched evidence](plans/evidence/28b-remediation.md#row-2-disposition).

### 3. Allocation, temporary keys and dispatch

- **Evidence:** Allocator self has a 9.048% warm weighted index over all 24 cases; dispatch-step and hash/table self are 4.544% and 4.491%, respectively, with an unstable ordering when heavy cases are removed. These exclusive leaf buckets do not imply independent savings. Dispatch inclusive ancestry is not dispatch overhead. [Ranking and sensitivity](plans/evidence/28a-capture-manifest.md#a-recurring-self-cost-rank-default-warm-end_to_end).
- **Mechanism:** Transient descriptor/key construction and allocation may overlap the ownership investigation. Instrumented counters charge selected GC-pressure sources, not all allocations; high cache-hit rates do not make key construction free.
- **Proposed check:** Trace an individual hot allocation or temporary key back to its owning path; A/B materialization or reuse and verify allocator, hash and ownership movement together on generics, conditional weak tables, dispatch, LINQ and EF. Preserve cache semantics and check cold latency and memory.
- **Expected reach:** Broad warm workload; any particular allocation remains a hypothesis until isolated.
- **Disposition:** **Row 3 candidate refuted in 28b.** The resolver bypassed the temporary generic lookup and improved generics in both lanes. Repeat MT dispatch and other end-to-end regressions led to a revert. [Matched evidence](plans/evidence/28b-remediation.md#row-3-disposition).

### 4. Pointer synchronization and localized collection work

- **Evidence:** In default micro traces, heap read `unlock_shared` is 65.54% self and heap-cache hit 79.78%; other pointer variants have different leaves. `substring_large` shows 27.70% **inclusive** collection-path samples, not collection self time. Its visible path includes registry pruning/finalization. [Micro inventory and categories](plans/evidence/28a-capture-manifest.md#f-micro-target-coverage-default-only-no-pooled-score).
- **Mechanism:** Guard acquisition/release and registry/teardown may be locally expensive; a lock leaf does not prove contention, and collection ancestry includes unrelated nested work.
- **Proposed check:** Inspect `dotnet-value` pointer serialization and heap/registry paths; measure safe guard-scope reuse or redundant registry work against heap-hit/miss and substring cases, then corroborate end-to-end and cold paths. Keep provenance, arena lifetime, synchronization and barriers intact.
- **Disposition:** The checked slab removal candidate was reverted. MT `substring_large` slowed by 1.77% and 1.19% in the reverse-order repeat. The pointer benchmark binaries were byte-identical. [Matched evidence](plans/evidence/28b-remediation.md#row-4-registry-disposition).
- **Expected reach:** Localized micro cases with possible wider heap/teardown effects; no suite-wide GC dominance is established.

### 5. Cold metadata and first use

- **Evidence:** `load_corlib/lazy` mean is 19.8238 ms (CI 19.7143–19.9419), eager 49.1382 ms (49.0256–49.2535); lazy parse ancestry is 44.23% of 100,629 samples / 123,229,920,091 period, eager latch ancestry 61.91% of 170,613 / 221,955,430,874. These inclusive categories overlap other work and are not phase times. Cold arithmetic lazy shows 87.10% execution ancestry, so it does not isolate startup. [Cold evidence and commands](plans/evidence/28a-capture-manifest.md#cold-track-startup-metadata-and-first-resource-use).
- **Mechanism:** In-memory metadata parsing, allocation/copy and Rayon work vary with read options. Cold-start now installs the selected options before support/CoreLib initialization while support method signatures remain eager for contract validation; metadata-load's separately defined lazy mode still defers signatures.
- **Verification:** The 28b cold-option ledger records actual body-decode observations in support, CoreLib and a later framework assembly, all six lazy/eager timings, fixed-work instructions and memory. The pre-fix eager path parsed support and CoreLib with defaults before applying the override, so it is not an equivalent whole-graph eager baseline.
- **Expected reach:** Startup and metadata only; do not pool with warm indices or subtract unmatched warm timings. Do not remove support-contract validation or infer cold-disk performance from preloaded bytes.
- **Disposition:** Benchmark integrity repairs are resolved in 28b; loader optimization remains **needs design (Not yet planned)** until a specific safe mechanism and tradeoff are established.

<a id="5-unicode-whitespace-open"></a>
### 6. Unicode-heavy string outlier

- **Evidence:** In default `string`, 119,500 samples / 146,474,823,878 period give 20.20% self at character conversion and 19.10% at Unicode whitespace lookup, a disjoint 39.30% union. Mean 337.187 ms (CI 334.985–339.120); stat 19,551,008,415 instructions/process includes setup. The fixture repeats 65,536 UTF-16 code units of U+2003 2,000 times. [Raw query](plans/evidence/28a-capture-manifest.md#legacy-reconciliation).
- **Mechanism:** The ASCII probe falls back to per-code-unit conversion and Unicode classification; this workload intentionally amplifies that path.
- **Proposed check:** Design a semantics-preserving path with UTF-16/Unicode and async/safepoint coverage, and representative workloads before A/B testing.
- **Expected reach:** Strong fixture-local signal, not proof of a general Unicode workload.
- **Disposition:** **needs design (Not yet planned)**; correctness checks and safepoints are not candidates for removal.

## Legacy reconciliation

Historical numbers lack sufficiently matched per-case command/settings evidence for a strict before/after subtraction. The full [six-way reconciliation](plans/evidence/28a-capture-manifest.md#legacy-reconciliation) has source paths and raw derivations.

| Previous question | Outcome and disposition |
|---|---|
| Descriptor/generic Arc traffic | **Confirmed with new numbers** as recurring Arc/Weak and descriptor-path proxies, not the old claim that every sample is atomic traffic on two specific types. **Candidate refuted in 28b**, finding 1. |
| Evaluation-stack floor | **Superseded** by 71.81% arithmetic and 65.25% primitive wrapper self, not the old 93% estimate. **Candidate refuted in 28b**, finding 2. |
| Unicode whitespace | **Confirmed with new numbers** for the amplified fixture only. **Needs design (Not yet planned)**, finding 6. |
| Warm managed resource lookup | **Superseded** by cross-suite shared-ownership evidence: 45.89% Arc/Weak self in a 128-operation primed-VM case, mean 28.269 ms (CI 28.230–28.307). It does not prove an old per-call cost or a target-cache remedy. **Candidate refuted in 28b**, finding 1; counters are unavailable. |
| String code-placement sensitivity | **Superseded, unresolved:** one C layout and setup-inclusive instructions cannot reproduce the historical alignment claim. Multiple layouts, isolated warm instructions and frontend measurements need a separate design. **Needs design (Not yet planned)**; no profile alignment flag is justified. |
| Possibly write-only interpreter state | **Superseded; strictly write-only claim refuted:** `native_effects` reads and restores the execution fields during nested dispatch, while exception filters read distinct `FilterState` fields. Whether hot stores are redundant remains unresolved. **Needs design (Not yet planned)** for dataflow and exception/yield/retry correctness before measurement, not deletion based on name search. |

<a id="1-gc-pressure-and-element-wise-vector-tracing-resolved"></a>
<a id="2-repeated-call-resolution-resolved"></a>
The two earlier resolved items remain historical: primitive-array tracing now checks layouts for references and stack pressure is charged for value-type writes; repeated call resolution uses the unified dispatch path, delegate classification cache and exact constrained metadata cache. The current vector primitive is dominated by the layout predicate, not evidence of an element-wise primitive scan. These facts do not establish a matched quantitative improvement since the old capture.

### Rejected design: instruction-offset inline caches

A prototype caching resolved descriptors and monomorphic virtual/constrained targets by instruction offset improved some warm cases but produced wrong virtual targets, managed access violations and host `SIGSEGV`s under EF Core. A `MethodDescription` is not an executable target: caller lookup, method-spec and parent substitution, receiver/constraint arguments, per-ancestor virtual substitution and rebinding to the final declaring arity all matter. Facade/CoreLib bridging and interface variance make slot compatibility broader than descriptor identity; `Arc::ptr_eq` is not a semantic key. The rules remain:

- **VMT is the only virtual-target cache.**
- Cache only exact constrained metadata outcomes keyed by call kind, constraint `ConcreteType`, base `MethodDescription` and exact source `GenericLookup`; rebuild the dispatch lookup live.
- Cache tests compare both the resolved method **and final dispatch lookup** against the uncached path, covering interface variance, facade identity, generic method arguments, open/closed/multicast delegates, tail calls, constrained value/reference types and default/static interface implementations.

## Warm and cold performance tracks

Ordinary `end_to_end` reuses a prepared loader/fixture, but creates a fresh executor and shared state per iteration; the specialized warm-resource runner instead reuses a primed VM. Its 128 lookups are not comparable by subtraction with `resource_cold_load`, which performs first lookups in fresh VMs with a prepared loader. Full-process traces include setup even where Criterion excludes it. Cold-start arithmetic and JSON execute substantial fixture work; `load_dominated` is absent from the warm runner and its cold Criterion runs stalled under reclaim. Metadata captures parse already-read bytes, not cold disk. Consult the [cold analysis](plans/evidence/28a-capture-manifest.md#cold-track-startup-metadata-and-first-resource-use) before making startup claims.

Any ownership, loader or cache change should measure warm execution and cold first use, including memory and initialization. Faster warm caches may cost setup and RSS. Never combine these tracks into one score or remove validation to improve the apparent cold baseline.

## Instrumentation limits

Counters are latest-completed-run snapshots, not sums over Criterion iterations or per-operation rates. Executor metrics reset per run while loader assembly-cache counters can accumulate across iterations. Key-clone counts are explicitly instrumented logical components, not all Arc operations. Pressure counts and bytes are charges from selected sources, not total allocation or live memory; estimated cache bytes omit backing tables and pointed-to storage. For example, an instrumented dispatch snapshot has 1,000,054 logical key-component clones; EF reports 4,626,528 estimated cache bytes. These do not quantify uninstrumented cost. [Snapshot scope, extracts and queries](plans/evidence/28a-capture-manifest.md#instrumentation-interpretation).

At the 28a capture the instrumented runner listed ordinary and custom functions under duplicate `gc` and `gc_cross_arena` IDs, so those profile and fixed-work instruction results combine both bodies. The custom `gc` mean was 1,731.483 `gc_pause_p99_us` (CI 1,677.817–1,782.900): a mean of per-run p99 values, **not** wall time or a pooled percentile. The retained profile snapshot has only seven pauses. Old shared estimates could overwrite each other and compare unlike units; ignore those historical change reports. Ordinary wall estimates are identified separately in the manifest. The current runner uses distinct `gc_pause_p99/` IDs and a fresh instrumented output root; see the [remediation ledger](plans/evidence/28b-remediation.md). `gc_cross_arena` has no custom estimate when its snapshot has zero observed pauses; the enabled reporter now states that absence rather than asking Criterion to estimate zero. A zero-sample snapshot is not evidence of a zero population p99.

## Reproduction

Use the [exact manifest rows](plans/evidence/28a-capture-manifest.md#captures) and Protocol M (plan 28a working review `REVIEW.md`, never merged to main), rather than the quick benchmark smoke in [Benchmark Workflow](BENCHMARK_WORKFLOW.md), for paired profile/time/stat comparisons. Rebuild the selected feature lane before sampling, prewarm outside recording, check host load, select the exact Cargo target executable and exact Criterion ID, and retain explicit warning-free quality, estimates and symbols. Reproduce numerical shares using the embedded manifest queries over retained raw inline streams; physical `perf report` is a complementary symbol/denominator check. Future isolated warm-loop instruction measurements need a separate design; the fixed-work baseline does not supply them.

## Capture issues and dispositions

Every non-capture issue in the [manifest issue table](plans/evidence/28a-capture-manifest.md#issues-found-not-capture-problems) is accounted for here. Rows reporting no issue do not represent missing work. The following defects do not authorize changes in this documentation slice.

<a id="instrumentation-duplicate-ids"></a>
### Instrumentation duplicate IDs — remediated in 28b

The old `gc` and `gc_cross_arena` IDs selected both ordinary and custom measurements, overwriting estimates and producing invalid cross-unit comparisons. The enabled runner now uses distinct `gc_pause_p99/<case>` IDs and independent Criterion directories; the instrumented root is new so retained mixed-unit histories cannot contaminate the first wall comparison. See the [remediation ledger](plans/evidence/28b-remediation.md) for fresh before/after evidence and [Benchmark Workflow](BENCHMARK_WORKFLOW.md) for reproduction.

<a id="zero-custom-pause-measurement"></a>
### Zero custom pause measurement — resolved in 28b

Fresh exact and unfiltered runs reproduced Criterion's zero-measurement error despite exit 0,
with zero observed cross-arena pauses and no valid custom CI. The enabled reporter now stops an
incomplete sample before Criterion analysis and explicitly reports no estimate; it preserves the
latest snapshot and archives any previous active custom history. Observed p99 values of zero
microseconds remain distinct from absence, and a sample with zero total is reported unavailable
rather than passed to Criterion. Positive p99s retain their microsecond unit and strict bound. The
independently stored ordinary wall estimate is not a pause estimate. See the
[remediation evidence](plans/evidence/28b-remediation.md#absent-gc-pause-observations) for matched
captures and limits; there is no inferred zero tail latency or speedup claim.

<a id="warm-resource-instrumentation-gap"></a>
<a id="warm-resource-instrumentation-gap--not-yet-planned"></a>
### Warm-resource instrumentation gap — needs design (Not yet planned)

The special `resource_warm_lookup` runner emits no snapshot in the exact or unfiltered invocation. Allocation and cache counters are unavailable, not zero. A separately designed metrics path must respect its reused-VM scope; no runner edit is authorized here.

<a id="cold-start-load-dominated-criterion-memory"></a>
### Repeated cold-load Criterion warm-up stalls under memory pressure — resolved in 28b

Both lazy and eager exact cold profiles remained in warm-up under cgroup reclaim (`memory.high=12 GiB`, `memory.max=16 GiB`); lazy paired timing also stalled and eager timing was not run. Neither original run produced a passing profile or Criterion confidence interval. Five one-body test/stat repetitions succeeded. The manifest records the commands, RSS, cgroup evidence and fixed-work counts.

The repair runs each fresh-loader iteration in a child process, and
benchmark executors shut down workers in entry-arena order. Both load-dominated profiles now
complete with quality OK; the unprofiled means are 49.271 ms lazy and 50.888 ms eager, with
process launch and exit included. The maintainer chose to retain the fix after a repeated small
JSON timing cost. The idle-window generics and matched EF checks completed; see the
[evidence and limits](plans/evidence/28b-remediation.md#fresh-loader-lifetime-investigation).

<a id="cold-start-eager-option-too-late"></a>
### Cold-start eager option applied after CoreLib initialization — resolved in 28b

The old cold runner constructed `AssemblyLoader` and completed support validation/CoreLib loading before applying the requested options. Its eager captures therefore measured a partially eager graph, not whole-graph eager startup. The cold runner now supplies initial options to `AssemblyLoader::new_with_read_options`; support and CoreLib observe them before initialization, and later dependencies retain them. Support method signatures stay eager for contract validation. Decode-mode tests inspect actual raw method-body/signature state across support, CoreLib and a subsequent dependency, and all six cold cases were captured after the correction. Correct eager timings and RSS are higher than the old partially eager path as expected from the additional eager decode; these are configuration-correction measurements, not equivalent-workload speedups. See the [28b cold-option ledger](plans/evidence/28b-remediation.md#cold-read-options-before-loader-initialization).

### 28b combined timing and async/await

The combined sweep saved 56 matched wall-time pairs across MT, ST, and
cold start. Nine end-to-end cases initially screened higher. None had a
higher non-overlapping interval in both longer repeats. The MT async/await
fixed-work instruction increase reproduced across the worker-shutdown
repair (+0.70–0.71%), whose two isolated timing comparisons moved from
39.387 to 37.486 ms and from 38.612 to 37.372 ms. Process-level counts
include explicit worker shutdown, with the arena kept alive until workers
stop. The loader-options change had overlapping timing intervals in both
isolated repeats. The cold sweep spans different harness and eager-loading
semantics. Use the per-row comparisons above for those effects.
The ST GC and weak-reference timing signals also failed to reproduce in
both repeats. Their five-run fixed-work instruction means changed by
+0.003% and −0.021%, respectively. All nine final recaptures passed replay
quality after retrying ST weak-reference lookup and lazy load-dominated
cold start. The measured end-to-end JSON cost of the lifetime repair
was about 0.46% in the repeat and was accepted by the maintainer. The
eager-mode correction increases decode work during loader initialization.
[Matched results and limits](plans/evidence/28b-remediation.md#final-trace-retries-and-asyncawait-attribution)
