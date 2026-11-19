# Performance Trace Findings

This is the current evidence synthesis, not the work queue. The [capture manifest](plans/evidence/28a-capture-manifest.md) is the authoritative inventory of cases, exact commands, retries, quality, estimates, instruction counts, artifacts and reproducible analysis. [Plans](plans/README.md) are the work queue; the [28b handoff](plans/28b-trace-remediation.md) contains the ranked actionable batches; remediation is not yet started.

The canonical source is commit `eaafc193a3e49817223a111df667afe9850a40f6` (C), captured in a detached worktree on an AMD Ryzen 9 9900X, Linux 7.3.4, perf 7.3.4, rustc 1.95.0 and .NET SDK 10.0.114. At C, the registry has 26 cases; 25 are enabled in `end_to_end`. `load_dominated` is cold-start only; `repeated_state_probe` is test-only. The manifest covers the enabled cases in default MT, no-default-features (ST), and instrumentation, plus cold-start, metadata and all five micro targets. It records the missing cold `load_dominated` profiles and estimates, rather than treating them as zero. Smoke and tooling-validation captures are not canonical coverage.

Default captures use `profiling`, `RAYON_NUM_THREADS=4`, `RUSTFLAGS=-Cforce-frame-pointers=yes`, encoded rustflags unset, and auto→perf `cycles:u` at 3,997 Hz with frame-pointer callchains. ST and counters are separate feature lanes. The command pattern, exact executable identities, host settings and per-case effective sample sizes/durations are in [Protocol M](../REVIEW.md#protocol-m-used-verbatim-by-all-capture-steps) and the [manifest](plans/evidence/28a-capture-manifest.md#host-commit-and-settings). Cold/metadata groups override requested 30 samples to 20. Captures retained raw data, resolved inline stacks, logs, estimates and symbol-bearing binaries under ignored `target/perf-traces/`; they are needed for review and 28b, not committed evidence.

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
- **Proposed check:** In `dotnet-types` and VM resolver/dispatch/cache consumers, identify a specific redundant owned clone and A/B borrow, move or reuse without changing arena lifetime, key semantics or final dispatch. Measure generics, conditional weak tables, dispatch, LINQ, EF and both resource tracks, including cache memory and cold first use.
- **Expected reach:** Recurs in call, framework, GC and resource cases and in type/static/small-substring micro cases; not a resource-only optimization.
- **Disposition:** **fix in 28b**, contingent on a semantics-preserving measured change; compact identities require an equally long-lived metadata owner.

<a id="4-evaluation-stack-baseline-open"></a>
### 2. Evaluation-stack and context floor

- **Evidence:** The default work-weighted push/pop self index is 15.271% over all 24 warm cases. Arithmetic has 71.81% self (86,440 samples / 103,925,630,997 period; 235.758 ms, CI 234.486–237.014); `runtime_primitives/eval_stack_push_i32_pop_safe` has 65.25% self (101,858 / 140,462,291,294; 16.510 ns, CI 16.444–16.612). Memory and span also show prominent shares. [Pairings and queries](plans/evidence/28a-capture-manifest.md#warm-recurring-cost-ranking).
- **Mechanism:** Wrapper bookkeeping, tracing, frame-height and fallible vector operations are co-attributed; samples do not separate required safety from avoidable work.
- **Proposed check:** A/B a specific redundant context access or safe implementation in stack wrappers and `EvaluationStack`, with arithmetic, stack, span, memory and the primitive; preserve underflow, rooting, frame and malformed-IL behavior. Do not substitute unchecked indexing or remove checks.
- **Expected reach:** Broad interpreter work, especially floor-style fixtures; the primitive's setup-inclusive process instructions are not per-push counts.
- **Disposition:** **fix in 28b** for a safe, measured improvement, not removal of correctness mechanisms.

### 3. Allocation, temporary keys and dispatch

- **Evidence:** Allocator self has a 9.048% warm weighted index over all 24 cases; dispatch-step and hash/table self are 4.544% and 4.491%, respectively, with an unstable ordering when heavy cases are removed. These exclusive leaf buckets do not imply independent savings. Dispatch inclusive ancestry is not dispatch overhead. [Ranking and sensitivity](plans/evidence/28a-capture-manifest.md#a-recurring-self-cost-rank-default-warm-end_to_end).
- **Mechanism:** Transient descriptor/key construction and allocation may overlap the ownership investigation. Instrumented counters charge selected GC-pressure sources, not all allocations; high cache-hit rates do not make key construction free.
- **Proposed check:** Trace an individual hot allocation or temporary key back to its owning path; A/B materialization or reuse and verify allocator, hash and ownership movement together on generics, conditional weak tables, dispatch, LINQ and EF. Preserve cache semantics and check cold latency and memory.
- **Expected reach:** Broad warm workload; any particular allocation remains a hypothesis until isolated.
- **Disposition:** **fix in 28b** for a demonstrated redundant allocation or construction, coordinated with finding 1 rather than treating the indices as separate budgets.

### 4. Pointer synchronization and localized collection work

- **Evidence:** In default micro traces, heap read `unlock_shared` is 65.54% self and heap-cache hit 79.78%; other pointer variants have different leaves. `substring_large` shows 27.70% **inclusive** collection-path samples, not collection self time. Its visible path includes registry pruning/finalization. [Micro inventory and categories](plans/evidence/28a-capture-manifest.md#f-micro-target-coverage-default-only-no-pooled-score).
- **Mechanism:** Guard acquisition/release and registry/teardown may be locally expensive; a lock leaf does not prove contention, and collection ancestry includes unrelated nested work.
- **Proposed check:** Inspect `dotnet-value` pointer serialization and heap/registry paths; measure safe guard-scope reuse or redundant registry work against heap-hit/miss and substring cases, then corroborate end-to-end and cold paths. Keep provenance, arena lifetime, synchronization and barriers intact.
- **Expected reach:** Localized micro cases with possible wider heap/teardown effects; no suite-wide GC dominance is established.
- **Disposition:** **fix in 28b** only for independently demonstrated redundant work; do not remove guards or provenance checks.

### 5. Cold metadata and first use

- **Evidence:** `load_corlib/lazy` mean is 19.8238 ms (CI 19.7143–19.9419), eager 49.1382 ms (49.0256–49.2535); lazy parse ancestry is 44.23% of 100,629 samples / 123,229,920,091 period, eager latch ancestry 61.91% of 170,613 / 221,955,430,874. These inclusive categories overlap other work and are not phase times. Cold arithmetic lazy shows 87.10% execution ancestry, so it does not isolate startup. [Cold evidence and commands](plans/evidence/28a-capture-manifest.md#cold-track-startup-metadata-and-first-resource-use).
- **Mechanism:** In-memory metadata parsing, allocation/copy and Rayon work vary with read options; cold-start eager currently applies its option after CoreLib initialization. The metadata lazy mode also defers signatures unlike production cold-start lazy.
- **Proposed check:** First repair and remeasure the eager benchmark configuration and stalled load-dominated case below. Then isolate any concrete redundant loader/parse work, compare both modes and first-use latency/RSS, and guard warm workloads. Do not remove support-contract validation or infer cold-disk performance from preloaded bytes.
- **Expected reach:** Startup and metadata only; do not pool with warm indices or subtract unmatched warm timings.
- **Disposition:** **fix in 28b** for the identified benchmark defects; loader optimization is **needs design (Not yet planned)** until a specific safe mechanism and tradeoff are established.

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
| Descriptor/generic Arc traffic | **Confirmed with new numbers** as recurring Arc/Weak and descriptor-path proxies, not the old claim that every sample is atomic traffic on two specific types. **Fix in 28b**, finding 1. |
| Evaluation-stack floor | **Superseded** by 71.81% arithmetic and 65.25% primitive wrapper self, not the old 93% estimate. **Fix in 28b** for safe measured bookkeeping, finding 2. |
| Unicode whitespace | **Confirmed with new numbers** for the amplified fixture only. **Needs design (Not yet planned)**, finding 6. |
| Warm managed resource lookup | **Superseded** by cross-suite shared-ownership evidence: 45.89% Arc/Weak self in a 128-operation primed-VM case, mean 28.269 ms (CI 28.230–28.307). It does not prove an old per-call cost or a target-cache remedy. **Fix in 28b** via finding 1; counters are unavailable. |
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

The instrumented runner lists ordinary and custom functions under duplicate `gc` and `gc_cross_arena` IDs. Their profile and fixed-work instruction results combine both bodies; there are no `gc_pause_p99/` IDs. The custom `gc` mean is 1,731.483 `gc_pause_p99_us` (CI 1,677.817–1,782.900): a mean of per-run p99 values, **not** wall time or a pooled percentile. The retained profile snapshot has only seven pauses. `gc_cross_arena` has no custom estimate after a zero-measurement error; a zero-sample snapshot is not evidence of a zero population p99. The duplicated IDs can overwrite estimates and compare unlike units; ignore those change reports. Ordinary wall estimates are identified separately in the manifest.

## Reproduction

Use the [exact manifest rows](plans/evidence/28a-capture-manifest.md#captures) and [Protocol M](../REVIEW.md#protocol-m-used-verbatim-by-all-capture-steps), rather than the quick benchmark smoke in [Benchmark Workflow](BENCHMARK_WORKFLOW.md), for paired profile/time/stat comparisons. Rebuild the selected feature lane before sampling, prewarm outside recording, check host load, select the exact Cargo target executable and exact Criterion ID, and retain explicit warning-free quality, estimates and symbols. Reproduce numerical shares using the embedded manifest queries over retained raw inline streams; physical `perf report` is a complementary symbol/denominator check. Future isolated warm-loop instruction measurements need a separate design; the fixed-work baseline does not supply them.

## Capture issues and dispositions

Every non-capture issue in the [manifest issue table](plans/evidence/28a-capture-manifest.md#issues-found-not-capture-problems) is accounted for here. Rows reporting no issue do not represent missing work. The following defects do not authorize changes in this documentation slice.

<a id="instrumentation-duplicate-ids"></a>
### Instrumentation duplicate IDs — fix in 28b

Instrumented `gc` and `gc_cross_arena` register ordinary wall time and custom pause under the same IDs, overwriting estimates and producing invalid cross-unit comparisons. Reproduce via `--list` and the exact profile logs in the manifest. **Fix in 28b:** give measurements distinct identities and verify independent outputs and comparisons.

<a id="zero-custom-pause-measurement"></a>
### Zero custom pause measurement — fix in 28b

Exact and unfiltered instrumented `gc_cross_arena` runs report Criterion's zero-measurement error despite exit 0; snapshots have no observed pauses and no custom CI exists. The shared surviving estimate is ordinary wall time. **Fix in 28b:** handle absence of samples honestly and verify an enabled run without an invalid estimate; do not invent a zero tail latency.

<a id="warm-resource-instrumentation-gap"></a>
<a id="warm-resource-instrumentation-gap--not-yet-planned"></a>
### Warm-resource instrumentation gap — needs design (Not yet planned)

The special `resource_warm_lookup` runner emits no snapshot in the exact or unfiltered invocation. Allocation and cache counters are unavailable, not zero. A separately designed metrics path must respect its reused-VM scope; no runner edit is authorized here.

<a id="cold-start-load-dominated-criterion-memory"></a>
### Repeated cold-load Criterion warm-up stalls under memory pressure — fix in 28b

Both lazy and eager exact cold profiles remained in warm-up under cgroup reclaim (`memory.high=12 GiB`, `memory.max=16 GiB`); lazy paired timing also stalled and eager timing was not run. There is no passing profile or Criterion CI for either, although five one-body test/stat repetitions succeeded. See the manifest for commands, RSS, cgroup evidence and fixed-work counts. **Fix in 28b:** diagnose repeated-load memory growth/reclaim while preserving fresh-loader semantics and then remeasure both modes.

<a id="cold-start-eager-option-too-late"></a>
### Cold-start eager option applied after CoreLib initialization — fix in 28b

At C `cold_run` sets options after `AssemblyLoader::new` validates support and loads/caches CoreLib with default options; support itself also uses default options. The recorded eager runs are valid for that partially eager path, not whole-graph eager startup. **Fix in 28b:** establish the intended options before initialization while preserving validation and semantics, verify actual CoreLib mode, and remeasure. The separate load-dominated failure still applies.
