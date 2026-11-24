# 28b remediation evidence ledger

This is the compact evidence index for 28b. The [governing plan](../28b-trace-remediation.md)
owns scope and outcomes; [Protocol M](../../../REVIEW.md#protocol-m-used-verbatim-by-all-capture-steps)
owns capture commands and acceptance. Raw traces, full logs, Cargo JSON, exact lists, estimates,
samples and binaries remain under ignored `target/perf-traces/28b/`; no raw artifacts are committed.
The preflight smoke below is **not a row baseline** and supports no speedup claim.

## Capture-readiness preflight

- **Source:** `79a8b723c42c01c863740ef9258166a9f6b7ca26`, branch `supervised/benched-optimizations`; the source tree was clean when captured. No runtime source changed for preflight.
- **Host:** AMD Ryzen 9 9900X, 24 logical CPUs; Linux `7.3.4-arch1-2`; `perf 7.3.4-1`; `rustc`/Cargo 1.95.0. .NET SDK 10.0.114 and runtime 10.0.14 are installed (also SDK/runtime 8.0.133/8.0.33).
- **Fixtures:** `cargo run -p xtask -- fixtures build` succeeded, 0 errors, 244 .NET warnings; 8,955 files under `target/debug/dotnet-fixtures`. `output-dir --profile debug` returned `target/debug/dotnet-fixtures`; cache key was `b55f1da4798bc211`. The benchmark's actual arithmetic fixture was also built and its exact one-body execution succeeded. The SDK build warnings are not Protocol M trace or Criterion warnings.
- **Disk and idle host:** capture and `TMPDIR` are on `/home` (ext4), not `/tmp` tmpfs. At the smoke, `/home` had about 106 GiB free; `/tmp` had 3.7 GiB free (77% used); `TMPDIR` was `target/perf-traces/28b/preflight/tmp`. The 24-CPU host load was 1.69/2.29/2.82 before tracing and 2.33/2.21/2.64 before unprofiled timing. No Cargo/rustc/build/runner process was active before profile, time or stat. Persistent MSBuild/VBCSCompiler servers were sleeping in `futex_do_wait`; the VBCSCompiler CPU time stayed at 2 seconds across the idle confirmation. Snapshots are retained with the smoke.
- **Perf access:** `perf_event_paranoid=2`, `perf_event_mlock_kb=516`, `perf_event_max_sample_rate=50000`. `perf stat` and `perf record` both succeeded without changing permissions. The profile used user callchains and passed quality checks.
- **Fixture/matrix probes:** `cargo run -q -p xtask -- matrix test-features --format lines` passed all ten matrix legs (including the empty feature leg); `cargo run -q -p xtask -- verify-slots` verified 21 support-slot accessors. Commands and outputs are indexed under [preflight logs](../../../target/perf-traces/28b/preflight/logs/).
- **GNU time:** `/usr/bin/time` and `/bin/time` are not installed. For the smoke-only fixed-work peak-RSS observation, Linux `wait4(2)` reported the measured process's `ru_maxrss`; the exact helper, command and output are retained. This is a peak for one fixed-work process, not evidence about repeated cold-load growth. Do not treat a smoke RSS observation as a substitute for the per-PID `/proc` and cgroup monitoring required on repeated cold loops.

## Enabled profiling-binary inventory

Every listed ID below was selected from the exact package/target Cargo JSON executable, and every unique ID was re-run with `ID --exact --list`; exit status and selected registration cardinality were checked. These are current `profiling`-profile builds with frame pointers, not the earlier dev-only registration probes.

| Lane | Built targets and full registrations | Exact selectors | Result |
|---|---|---:|---|
| Default MT | `end_to_end` 25; `cold_start` 6; `metadata_load` 4; `runtime_primitives` 2; `substring` 2; `managed_ptr_serde` 15; `static_fields` 1; `runtime_type` 1 | 56 | All 8 full lists and 56 exact selectors passed; ordinary `end_to_end` has 25 unique IDs. |
| ST (`--no-default-features`) | `end_to_end` 25; `cold_start` 6; `metadata_load` 4; `runtime_primitives` 2; `substring` 2; `static_fields` 1; `runtime_type` 1 | 41 | All 7 full lists and 41 exact selectors passed; `end_to_end` has the same 25 unique ordinary IDs. `managed_ptr_serde` is excluded by its declared `multithreading` requirement. |
| Counters (`--features bench-instrumentation`) | `end_to_end` 27 registrations / 25 unique IDs | 25 | Full and exact lists passed. Exact `gc` and `gc_cross_arena` each select two registrations, confirming the existing duplicate-ID issue; counts are not separated by assumption. |

The default/ST/counters Cargo JSON and build diagnostics, executable hashes, full lists, and per-ID exact-list outputs are in [inventory artifacts](../../../target/perf-traces/28b/preflight/inventory/). Profile builds used `CARGO_BUILD_JOBS=2`, disk-backed `TMPDIR`, `RAYON_NUM_THREADS=4`, `RUSTFLAGS=-Cforce-frame-pointers=yes`, and unset `CARGO_ENCODED_RUSTFLAGS`; all completed without Rust build warnings. The profile wrapper's extra duplicated frame-pointer flag is separately represented in the smoke executable identity.

## Protocol M smoke: default `end_to_end/arithmetic` (not a row baseline)

The trace and separate unprofiled Criterion time run used the same host, default MT feature lane, exact `arithmetic` ID, profiling Cargo profile, 30 samples, 3 s warm-up and requested 10 s measurement; measured builds and postprocessing did not overlap. The instruction and RSS runs used that exact ID as one `--test` body per process. Environment was `RAYON_NUM_THREADS=4`, disk-backed `TMPDIR`, one frame-pointer flag for time/stat/RSS, and `CARGO_ENCODED_RUSTFLAGS` unset. The trace wrapper records its own second frame-pointer flag. Fixed-work counts and RSS include setup/loader/priming/destruction; they do not isolate warm-loop work.

- **Profile:** `profile_perf.sh bench --bench-target end_to_end --name arithmetic --profile profiling --backend auto --event cycles --frequency 3997 --call-graph fp --sample-size 30 --output-dir <smoke-dir> -- --exact --warm-up-time 3 --measurement-time 10`. It built/selected `end_to_end-e660f1f95646e356` (SHA-256 `c389427e6220f712a5333d09a6b7537b3ba36395bbc1b41b2d7c355b6aa31f11`; build ID `6d9f7625cf9e5cd57c918f68d77ed0548ecf4645`). The full profile executable list contained 25 registrations; exact selection contained only `arithmetic`. A separate exact one-body test-mode run printed `Success`, and the fixture DLL existed before tracing. Perf recorded nonempty 14.575 MB raw data / 82,081 samples. Explicit quality was **`[quality] OK`**: zero empty stacks, 3 single-frame stacks (0% by count), period-weighted unresolved/foreign/single-frame shares all 0.0%. No quality or Criterion warning occurred.
- **Unprofiled Criterion:** `cargo bench --profile profiling -p dotnet-benchmarks --bench end_to_end -- arithmetic --exact --sample-size 30 --warm-up-time 3 --measurement-time 10`. Mean **238.250 ms**, 95% CI **236.749–239.832 ms**, 30 samples; requested N=10 s, Criterion's effective collection estimate was 14.368 s. It exited 0 without warnings; Criterion noted one high-mild outlier (1/30, 3.33%), not a warning. Its printed change line is not a matched Protocol M comparison and is not used as evidence.
- **Fixed-work instructions:** `perf stat -r 5 -e instructions:u ... -- <plain one-flag executable> --bench arithmetic --exact --test` succeeded five times. Mean **14,849,225,923 instructions:u/process**, perf-reported spread **±0.00%**; the five test bodies each printed `Success`. The exact executable was `end_to_end-42e14205a8f4f8c8` (SHA-256 `2eb267208f3f8fd3b325b84047f28680ad091258e29dc715bd49d952b398f9ae`; build ID `196efae18888af8c14621168f2bbdd84482290f6`).
- **Fixed-work peak RSS observation:** Linux `wait4.ru_maxrss` was 283,892 KiB for one exact `--test` body; exit status 0. This is supplementary smoke evidence, not a row measurement or repeated-load result.

The trace itself includes a profiled Criterion summary/change line as part of its sampled run. It is not the unprofiled result above; neither it nor the time run's change output is a matched Protocol M baseline or speedup. There is no 28b row baseline or optimization disposition in this preflight.

Raw profile, inline streams, record and quality logs, both Criterion output sets, Cargo JSON, executable identities, exact commands, idle snapshots, instruction output, RSS observation and the full profile executable/list evidence are retained in [the ignored smoke directory](../../../target/perf-traces/28b/preflight/smoke/arithmetic/20261119T190258Z/). The directory is about 587 MiB; all raw artifacts remain ignored.

## Documentation and reference verification

Preflight restores current finding links to actual headings (`1-descriptor-and-ownership-lifecycle`, `2-evaluation-stack-and-context-floor`, rows 3–8 to their current headings/explicit IDs) while preserving the descriptor/stack legacy aliases. `REVIEW.md#protocol-m-used-verbatim-by-all-capture-steps` remains the shared protocol anchor. The plan Status and queue note are **In progress**. `bash scripts/check_doc_drift.sh` passed 59 checks/0 failures, including its negative regression. `DOTNET_SKIP_BUILD=1 RUSTDOCFLAGS='-D rustdoc::broken_intra_doc_links' cargo doc --no-deps --no-default-features` passed the broken-link deny check; rustdoc still prints the pre-existing private-intra-doc-link warning at `crates/dotnet-vm/src/stack/managed_ptr_decode_cache.rs:71`. The explicit Markdown anchor check passed all eight current finding anchors, both retained legacy aliases, Protocol M, and the ledger references. Raw check logs are indexed under [preflight logs](../../../target/perf-traces/28b/preflight/logs/markdown-anchors.txt).

## Instrumented wall and pause identities

**Disposition:** separated, not a runtime speedup. This repairs the identity/output collision;
the distinct no-observation defect remains for the next batch. The enabled instrumented runner
uses bare wall IDs and `gc_pause_p99/<case>` custom IDs, with an isolated
`end_to_end-instrumented` Criterion root so even an old bare-ID pause estimate cannot become a
wall baseline. Latest-run snapshots remain `<case>.json` and `<case>_gc_pause_p99.json`.

**Provenance and commands.** Before source was clean `79a8b723c42c01c863740ef9258166a9f6b7ca26`;
after used that commit plus the `end_to_end.rs` binary diff SHA-256
`8010149391e400494a34901c189b82cb3e174113b8180f94cfb9f38610635e04`. The guard script SHA-256
was `f68db715324d0a4276f89b733d7af14e167457d6c8b38714862ea155657eb4ea`. Host, SDK and kernel
are those in the preflight above. Captures ran 2026-11-19 19:18–19:55 UTC, default MT plus
`bench-instrumentation`, `profiling`, `RAYON_NUM_THREADS=4`, disk-backed `TMPDIR`,
`RUSTFLAGS=-Cforce-frame-pointers=yes`, encoded flags unset; the profile wrapper adds a second
frame-pointer flag. The plain before executable SHA-256 was
`ed47be4976a928a6513dc93eaf505a3f9b0ab535e040af50f580228d3f33844e` (build ID
`6ac49475920c2df5d920e90ebd59d97ccdfde3ad`); after was
`1450cc07076a28814f9343fb279390e3b023dd17d75d206b165af34b99f9a554` (build ID
`2dc08b3b85a0b753ab6ac84e906be7a5ad105f56`). Profile binaries were respectively
`565963ee167c2a40d4d6e719b678de2d53342e95e7dca2d1a2e87e106ac1375b` (build ID
`f9c7d76888dbc90d701c1aab44a6896108c4599c`) and
`c56b5a1d1d6f679c6a8535f00e4703ffb60dba380a427d0514fa2177d31e9106` (build ID
`49e448e6a38778a2f68fa75493bf51fe923aba7e`). Binaries, Cargo JSON, full/exact lists,
idle records, commands, quality, raw/inline traces, snapshots, estimates and logs are under
[before](../../../target/perf-traces/28b/identity/before/) and
[after](../../../target/perf-traces/28b/identity/after/). The first profile build was intentionally
stopped before recording to select a fresh Criterion home; the retained retry is the capture.

Both sides used the exact Protocol M `profile_perf.sh bench --bench-target end_to_end --name ID
--profile profiling --backend auto --event cycles --frequency 3997 --call-graph fp --sample-size 30
--features bench-instrumentation --output-dir D -- --exact --warm-up-time 3 --measurement-time N`,
followed separately by `cargo bench --profile profiling -p dotnet-benchmarks --bench end_to_end
--features bench-instrumentation -- ID --exact --sample-size 30 --warm-up-time 3
--measurement-time N` and `perf stat -r 5 -e instructions:u -- EXE --bench ID --exact --test`.
Before IDs were `gc` and `gc_cross_arena`; after IDs were each of those plus their
`gc_pause_p99/` counterparts. N=20 s for gc, N=10 s for cross-arena, 30 samples effective.
The pre-fix selector ran **both** bodies: separate pre-fix instruction counts cannot be recovered.
The gc before profiles collected 60 iterations per body, cross-arena 90; after profiles and
unprofiled timings likewise collected 60 or 90 respectively. Actual collection estimates are in
the logs. The two trace `quality.txt` files before report 266,454 and 175,231 samples; after
wall/custom gc report 131,084/133,064 and cross-arena 95,756/88,343. All show `[quality] OK`
with period-weighted unresolved, foreign and single-frame shares 0.0%. The cross-arena combined
before and custom after traces are **qualified, not warning-free valid custom measurements**:
Criterion emitted the known zero-measurement error. Frame-pointer traces do not establish complete
unwinding through prebuilt system libraries.

| Measurement | Before mean (95% CI) | After mean (95% CI) |
|---|---|---|
| `gc` wall | 402.432 ms (401.121–403.809) | 404.734 ms (402.843–406.764) |
| `gc` custom | 2,214.533 gc_pause_p99_us (2,095.517–2,338.150) | 1,783.417 gc_pause_p99_us (1,703.217–1,864.484) |
| `gc_cross_arena` wall | 160.037 ms (159.675–160.417) | 158.666 ms (158.268–159.061) |
| `gc_cross_arena` custom | unavailable: zero observations / Criterion error | unavailable: zero observations / Criterion error |

The gc custom statistic is a mean of per-run p99s, neither wall time nor a pooled percentile;
these non-interleaved runs are not a paired-difference experiment and make no speedup claim.
Before, wall and pause wrote the same `gc/new/estimates.json`; the wall estimate was archived
before the custom run overwrote it, and the latter falsely printed a ~100% improvement in unlike
units. After, wall and custom estimates coexist at `gc/new/estimates.json` and
`gc_pause_p99/gc/new/estimates.json`, with independent same-unit histories. Cross-arena's custom
estimate is absent, not zero; its snapshot reports zero samples. The gc snapshot had seven pauses.

Five fixed-work repetitions printed success for every selected body. Before combined gc was
23,178,775,217 instructions:u/process (±0.00%), cross-arena 16,580,730,489 (±0.01%). After,
gc wall/custom were 17,113,564,504/17,109,080,756 (each ±0.01%); cross-arena wall/custom were
13,810,703,824/13,810,790,487 (each ±0.01%). The combined and separate processes have different
setup scopes and must not be summed or subtracted as isolated loop work. `wait4.ru_maxrss` for
one fixed-work process was before 386,100/289,136 KiB (combined gc/cross); after wall/custom gc
287,664/270,004 KiB and cross 298,656/179,080 KiB. These differently scoped peaks are not a
matched RSS tradeoff conclusion. Latest instrumented snapshots estimated 860/1,405 cache bytes
before combined gc/cross, and 708/1,253 bytes in the after wall timing snapshots: they omit deep
heap/table storage and reflect latest runs/loader accumulation, not total RSS or a cache-size A/B.

**Selection and controls.** Before full list contained 27 registrations but 25 unique names;
each exact gc selector returned two registrations. After the full list contains 27 unique IDs;
each of the four exact selectors returns one and executes one successful body. Default MT and ST
ordinary 25-name lists match preflight exactly and their `gc`, `gc_cross_arena`, and `arithmetic`
exact test bodies succeeded. An unfiltered instrumented test invocation executed all 27 bodies;
a separate unfiltered timed functionality run produced 26 independent estimates and the expected
one cross-arena custom diagnostic with no custom estimate. Its deliberately short 10-sample/1 s
settings caused Criterion duration warnings and are **not** performance evidence. Sampling started
partway through that unfiltered process: RSS grew from 1,203,992 to 4,080,732 KiB, cgroup high
was 12 GiB, max 16 GiB, and sampled high/max/OOM events stayed zero. This covers multiple cases,
not repeated cold-load growth or a before/after RSS comparison.

An unrelated instrumented `arithmetic` exact 30-sample N=20 s control was 570.618 ms
(556.027–587.860) before and 561.899 ms (554.807–570.024) after. Four default cold-start
arithmetic/json lazy/eager one-body first-use controls also succeeded, using the unchanged preflight
cold binary (SHA-256 `0e484b7121e66c099777c2c5b4edb852ceca29b90b81be2867df72f5d42e4a6a`):
process elapsed 0.410/0.396/0.333/0.326 s and peak RSS 280,456/270,428/273,696/271,312 KiB
respectively. These are after-only, setup-inclusive fixed-work controls, not cold CIs or a cold A/B;
the changed benchmark registration is not used by `cold_start`. No fresh repeated-cold growth
baseline was taken in this harness-only increment; the separate cold-load investigation remains open.

The enabled guard `python3 scripts/check_benchmark_measurement_ids.py <instrumented-exe>` passed,
checking full/exact uniqueness, four real exact bodies, snapshot separation, old mixed-unit
sentinel isolation, units, independent estimates, and same-unit repeat comparisons. Instrumented
benchmark clippy passed; metrics tests passed 12/12; benchmark nextest passed 1/1 with prebuilt
fixtures; format check passed. Doc drift passed 59/0 and rustdoc's broken-link deny passed with
the pre-existing private-link warning. The exact checks and outputs are indexed in `after/`.

## Absent GC pause observations

The fresh instrumentation-lane A/B used the row-5 unique IDs, 4 Rayon threads, profiling profile,
frame pointers, S=30, 3 s warm-up and N=20 s for `gc` and N=10 s for `gc_cross_arena`.
Raw logs, build JSON, both retained binaries and hashes, snapshots, estimates, fixed-work stat/RSS,
quality reports and traces are indexed under ignored `target/perf-traces/28b/absence/{before,after}/`.
The pre-change tree is `f049cae5`; the post-change source patch and added files are retained there.
The timing/stat binaries have SHA-256 `1450cc07076a28814f9343fb279390e3b023dd17d75d206b165af34b99f9a554`
and `b4adf8fffa571310339d0e9d54879059d57141394f1f7fb56f5f9c297a37d5ac` respectively;
the profiling script uses its separately built double-frame-pointer executable.

| exact ID | before mean (95% CI) | after mean (95% CI) | last snapshot, before → after |
|---|---|---|---|
| `gc` wall | 395.680 ms (394.702–396.725) | 405.034 ms (403.776–406.273) | 7 → 7 pauses |
| `gc_pause_p99/gc` | 1,656.183 (1,573.133–1,743.434) `gc_pause_p99_us` | 2,112.567 (2,063.483–2,164.817) `gc_pause_p99_us` | 7 → 7; p99 1,933 → 2,179 us, max 1,942 → 2,363 us |
| `gc_cross_arena` wall | 159.093 ms (158.716–159.464) | 161.564 ms (161.163–161.965) | 0 → 0 pauses |
| `gc_pause_p99/gc_cross_arena` | unavailable: Criterion zero-measurement diagnostic | unavailable: explicit `No estimate`, no zero-measurement diagnostic | 0 → 0; compatibility percentile fields zero, not a measured p99 |

The estimates are distinct wall/custom units and the positive custom mean is a mean of per-run
p99s, not a pooled p99 or wall latency. No speedup claim is made. Exact before and unfiltered
before both reproduced the diagnostic despite exit 0. After, both exact and unfiltered use the
actual enabled reporter, preserve the last snapshot, and terminate the custom sample before
Criterion analysis on absence. A measured zero remains distinguishable by the positive count;
a zero-total sample is also unavailable to Criterion. Partial samples with a missing iteration
are rejected rather than biased. The guard independently checks an old custom estimate is archived,
positive snapshot units and strict bound, ID isolation, and same-unit histories.

All four raw before profiles and the three positive/wall after profiles reported `[quality] OK`
with 90,541–134,131 samples and no quality warnings. The after absent-pause trace also reports
quality OK (5,886 samples) but ends during warm-up after one observed-empty run; it is not a
matched-duration profile or a pause estimate. Absence prevents a meaningful custom Criterion CI;
no fallback or fabricated zero is used. The unfiltered test selected 27 IDs on both sides: before
27 successes; after 26 successes and one explicit unavailable report. Short unfiltered timed
runs cover all IDs and reproduce/remove the diagnostic, but their duration warnings make them
integration evidence only, not regression CIs.

Fixed-work r=5 user instructions, setup/loader/destruction inclusive, before → after: wall `gc`
17,111,839,531 → 17,112,375,168; custom `gc` 17,107,933,711 → 17,111,848,749; wall
`gc_cross_arena` 13,808,585,570 → 13,810,656,434; custom `gc_cross_arena` 13,810,597,584 →
13,810,445,349 (reported spread 0.01–0.02%). The custom `--test` still executes one body on both
sides, unlike a timed no-observation run which now stops early. Linux `wait4` one-body peak RSS
KiB before → after respectively: 289,568 → 289,624; 275,384 → 269,632; 287,068 → 288,052;
176,680 → 179,400. These are process peaks, not repeated-cold growth, and no cache was added.

The initially separated wall CIs moved up on both cases. Two interleaved, same-host rechecks of
the retained exact pre/post binaries (same S/N and fixture path; logs in `recheck-wall/`) did not
reproduce a consistent post-change increase: `gc` before/after means 405.711/406.888 ms and
405.231/402.873 ms; cross-arena 161.712/160.726 ms and 161.170/160.761 ms. Those repetitions
show temporal variation; do not turn either the initial difference or the tiny fixed-work counts
into a performance claim. Prebuilt libc/std unwind completeness remains unproven.

Current-worktree verification rebuilt the instrumented `end_to_end` executable from Cargo JSON and
ran `python3 scripts/check_benchmark_measurement_ids.py` against it; exact IDs, positive bounds,
unit-separated histories, stale-history archival and snapshot isolation passed. Its full list had
27 unique registrations. The current profiling executable's unfiltered `--bench --test` run completed
26 bodies and reported one explicit unavailable cross-arena estimate, with no Criterion zero-time
diagnostic. Logs, Cargo JSON and selected executable identity are indexed under
[the current verification artifacts](../../../target/perf-traces/28b/absence/current/). Focused
checks passed: metrics instrumentation tests 13/13, pause reporter tests 3/3, benchmark-package
nextest 4/4 (none skipped), instrumented benchmark clippy with `-D warnings`, and rustfmt. A first
unfiltered debug-profile attempt stopped at fixture setup because the benchmark project saw duplicate
assembly attributes from existing source and output `obj` trees; the profiling-binary retry completed
all registrations. No tracked fixture files were changed. The profile trace for the absent custom case
is quality-OK but ends during warm-up immediately after observing absence; it is not a matched-duration
profile or a pause estimate. These captures establish reporting behavior, not full std/libc unwind
completeness, repeated-cold memory growth, or a performance win.

## Fresh-loader lifetime investigation

The fresh baseline is clean source `f26dd8078a4c116bd3b80cae7e9eb379b900afbe`, default MT,
`profiling`, frame pointers, `RAYON_NUM_THREADS=4`. Raw commands, binaries, outputs and process/cgroup
observations are under [cold-lifetime](../../../target/perf-traces/28b/cold-lifetime/). This is a
new row baseline, not the older 28a capture. Full and exact lists selected the six intended IDs.

The unprofiled exact N=10 and N=20 attempts for both load-dominated modes were deliberately stopped
at the 5 GiB RSS safety threshold, before the 12 GiB cgroup high watermark; 0 `memory.events` high
or OOM events were observed in these bounded attempts. At the last 2.0 s sample, lazy had 5,860,200
KiB RSS and 50 threads; eager had 6,165,172 KiB and 49 threads. Sampling overshot the threshold;
there is **no before Criterion CI or complete before profile**. The recorded 28a reclaim observations
are historical, not evidence that these bounded fresh attempts entered reclaim. Both original IDs
passed five individual one-body instruction runs: lazy 1,656,614,330 / 1,656,087,586 /
1,656,453,974 / 1,657,357,238 / 1,656,171,812; eager 1,707,762,883 / 1,707,887,348 /
1,707,508,051 / 1,707,044,190 / 1,706,696,702. Separate `perf stat -r 5` means were
1,656,724,537 (±0.01%) and 1,707,782,791 (±0.02%) respectively. These include harness setup and
one body per process; they are not isolated warm-loop counts.

Owner probes on the actual runner identified more than allocator high-water retention. Before any
cleanup the weak shared-state witness survived the call. Dropping the entry executor, shutting down
workers, then dropping its extracted arena released both weak shared-state and loader witnesses,
but a separate weak metadata-arena witness remained after its retained descriptor was dropped.
In an isolated single-test diagnostic process, clearing 114 generic lookup entries and 152 VM front
entries still left that arena live; subsequently resetting the process-global static managed-pointer
registry made the witness expire. That reset was diagnostic only, after this test's VM had stopped;
the implementation does **not** reset the registry or recycle identifiers. Thus the cache and
registry each hold owning descriptors, while the worker leak is a separate source of unbounded
thread/runtime retention. The trace and weak witnesses do not establish the entire retained-byte
breakdown or disprove intentional drain-or-leak behavior.

The current candidate shuts down workers in the existing safe entry-arena order, and runs each cold
body in a fresh child process; the measured scope now **includes process launch and exit**. A
repeated exact test observed and reaped one distinct child for each of three lazy and three eager
bodies. The descriptor witness remains valid after loader/shared-state drop. For an instrumented,
debug-profile diagnostic retaining shared state solely to inspect it after the actual runner, each
mode reported 65,803 bytes of VM cache key/value pointer storage, excluding allocation overhead,
deep metadata, TLS fronts, loader caches and the process-global pointer registry. This is not RSS.

An initial post-change N=10 diagnostic finished both full loops but Criterion warned that it could
not fit the requested sampling time; it is excluded. Matched N=20 retry of the before path again
hit the safety cap. The post-change lazy profile at N=20 has nonempty raw data and `[quality] OK`
(147,878 samples, 0 empty, 986 single-frame; weighted unresolved/foreign/single-frame all 0.0%);
the reported process-name test treats benchmark children with the same executable name as signal,
so “in-process” in the quality text does not mean one OS process. The separate warning-free lazy
Criterion retry reports mean 50.265 ms (95% CI 49.945–50.602 ms), and five-run fixed-work mean
1,660,135,203 instructions (±0.03%); the post-change one-body scope now includes parent and child
startup. An earlier timed attempt overlapping another user's Rust build was retained as `time-busy`
and excluded. These are measurement-semantics and bounded-lifetime evidence, not a speedup claim.
Later current-source captures below supersede these initial post-change figures.

An attempted baseline `resource_cold_load` profile with the retained `capture-resources.sh`
was stopped by its 8 GiB cgroup safety cap after 16.81 seconds, during the 30-sample
collection. The monitor recorded 2,251,240 KiB benchmark RSS and 1,703 benchmark threads at
the final sample; it returned 124. The incomplete capture is not a valid profile or comparison.
Its output directory contains remnants from an earlier attempt and must not be treated as a
single completed capture. `BenchHarness::run_prepared_with_metrics` creates a new executor per
iteration, so its lifetime needs investigation before this regression can be measured safely.

The end-to-end harness now uses the same entry-arena extraction, executor drop and worker
shutdown order as the cold runner. A three-run weak shared-state test passes in MT and ST, as
do the benchmark nextest suite and benchmark clippy in both configurations. An unprofiled
30-sample `resource_cold_load` run completed at 7.677 ms (95% CI 7.654–7.696 ms), with a
sampled peak of 344,816 KiB and 6 threads. RSS still rose over the run; this does not prove
bounded memory for arbitrarily long end-to-end runs. Its old baseline was stopped and has no
valid CI. Worker shutdown is now included in end-to-end timing, so old estimates are not
equivalent. A separate trace recorded 67,349 samples with the quality script reporting OK,
but the server interrupted post-processing; its 20% unresolved-leaf share and incomplete
post-processing limit its use. The initial timing setup built a fixture before measurement;
its output is retained under `after-resource-shutdown`. The new monitor used a 1,500 MiB
benchmark RSS cap and a 10 GiB cgroup cap because cached files already exceeded the old 8 GiB
cgroup cap; no host limit was changed. Further matched capture and row acceptance remain open.

After the end-to-end teardown change, all six cold IDs completed independent unprofiled
20-sample runs (requested 30, group override 20), without Criterion warnings. Mean and 95% CI:
load-dominated lazy 49.271 ms (48.998–49.473), eager 50.888 ms (50.600–51.157); arithmetic
lazy 284.98 ms (284.02–286.02), eager 284.21 ms (283.45–284.98); JSON lazy 222.91 ms
(222.47–223.34), eager 223.50 ms (222.82–224.18). Sampled combined parent/child RSS peaked
at 318,468 / 314,820 KiB for load-dominated lazy/eager and at 270,540–290,192 KiB for
arithmetic/JSON. Five-run one-body instructions were 1,660,336,995 lazy and 1,711,423,974 eager
for load-dominated. These counts include process startup, fixture setup and teardown. The old
arithmetic and JSON timed attempts also reached their 5 GiB caps, so there are no before CIs
for these controls. Their before one-body instruction means were 6,261,254,990 / 6,261,866,106
for arithmetic lazy/eager and 3,771,320,278 / 3,773,302,934 for JSON; after means were
6,338,310,985 / 6,337,928,258 and 3,848,261,986 / 3,848,170,827. Scopes differ by child
startup and teardown; these are not isolated load counts or speedup claims.

Current `resource_warm_lookup` measured 28.614 ms (28.586–28.647), versus the retained before
30.036 ms (29.640–30.330); its reusable VM shuts down after the measured loop. These numbers
are from separate runs, not a claim about the teardown's effect on the timed lookup. Following
the daemon restart, `debuginfod-find` could not update its read-only cache. A copy in the ignored
capture directory restored symbol resolution. New lazy and eager full sampling traces each
reported quality OK with zero unresolved-leaf percentage; lazy inline expansion was stopped by
the monitor's cgroup cap after sampling and quality analysis. Subsequent separate retries
completed both full profile pipelines (exit 0): lazy 148,046 samples and eager 143,851,
each quality OK with 0.0% period-weighted unresolved leaves. They used the writable debug cache
and the 11 GiB cgroup guard; the interrupted attempts remain retained. Later checks are recorded
below.

The current instrumented binary lists and exercises all 27 IDs in unfiltered `--bench --test`,
including a truthful no-estimate report for cross-arena pauses. All four GC wall/pause IDs also
passed individual exact one-body selection. The unfiltered process peaked at 2,134,580 KiB
(`RUSAGE_CHILDREN`); its monitor used a 3 GiB process RSS and 11 GiB cgroup guard. A prior run
stopped at the smaller guard and another failed EF fixture compilation because pre-existing
project `obj` files were included alongside the alternate intermediate directory. The final
run temporarily moved and restored those original files; fixture builds used `NuGetAudit=false`
because the restricted network could not reach the audit service. These one-body runs do not
replace full timed measurements; the subsequent timed selection checks are recorded below.

An initial matched default end-to-end check found arithmetic at 238.34 ms before
(237.05–239.68) and 238.33 ms after (237.33–239.32). JSON measured 172.01 ms before
(171.72–172.30) and 173.06 ms after (172.61–173.60); a separate repeat measured 171.99 ms
(171.69–172.26) and 172.78 ms (172.35–173.23). The repeat indicates an approximately 0.46%
increase in this workload with shutdown included. The choice to accept a cross-track timing
cost was accepted by the maintainer, who chose to retain the shutdown fix. The broader end-to-end
timing captures are under `after-resource-shutdown/regressions`.

The first span-equality pair showed 201.57 ms before (200.90–202.27) and 203.78 ms after
(203.31–204.30); a separate repeat reversed the movement, measuring 201.49 ms before
(201.02–201.96) and 200.36 ms after (199.95–200.79). The first increase did not reproduce.

The default EF Core baseline at N=60 warned that 30 samples could not fit; its apparent
1.969 s mean is excluded. The matching N=60 after run measured 2.055 s. A repeat at N=120
stopped the baseline at the 11 GiB cgroup guard after 101 seconds (1,862,432 KiB sampled
benchmark RSS, 56 threads), without a completed interval. The N=120 after run finished
warning-free at 1.947 s (1.932–1.964 s). Thus an EF before/after regression conclusion is
unavailable from those attempts; neither the excluded baseline nor the different-duration after
runs establishes it. A later matched retry is reported below.

The broader default and ST timing sweep is retained under `after-resource-shutdown/regressions`.
Single-threaded EF retry completed at 1.707 s before (1.703–1.711) and 1.683 s after
(1.679–1.686). Reversed-order repeats for ST async overlapped: 34.572 ms before
(34.534–34.611), 34.526 ms after (34.468–34.601). Repeats for ST allocation, GC, span
equality and weak references overlapped or reversed the initial increases. ST dispatch varied:
the longer retry gave 369.71 ms before (369.21–370.27) and 366.65 ms after (366.22–367.09),
reversing the initial increase. MT weak-reference reads remained higher in two repeats:
83.532/84.470 ms and 83.842/84.702 ms before/after. The maintainer chose to retain the
shutdown fix after the JSON cost was presented; these measurements are not proof of a causal
mechanism or a blanket claim that all cases improved.

The long ST generics after capture was stopped twice by the cgroup guard. A later retry
finished at 8.767 s (8.743–8.793), versus 8.728 s before (8.701–8.751), but a separate host
watch observed a `rustc` process during sampling. Protocol M requires an idle host, so that
retry is retained as diagnostic and is not an accepted matched comparison. Several additional
short attempts were stopped by the guard and successfully repeated. A separate idle observation
also recorded an npm build in another sandbox in the shared cgroup; later a headless browser
used several cores and caused further stops. No other process was stopped or modified. The
current host cgroup has no configured high/max limit and 30 GiB physical memory; retries used
a 16 GiB cgroup guard plus 3 GiB benchmark RSS guard, without changing host limits. The ST
generics comparison and remaining rechecks required an uninterrupted idle host; the later runs
are recorded below.

A further ST generics retry reached the 16 GiB cgroup guard after 165 seconds while the
benchmark itself remained at roughly 166 MiB RSS. The retained host watch shows an npm build
and headless-browser processes beginning during sampling, with one browser process reporting
over 1,300% CPU. The earlier completed retry also overlapped a `rustc` process. These are not
idle-host Protocol M comparisons. The independent process tree was not stopped or modified;
an uninterrupted idle-host window was needed to finish the comparison.

The subsequent idle-window ST generics after run completed without Criterion warnings: mean
8.613 s (95% CI 8.585–8.639), versus the retained before 8.728 s (8.701–8.751), S=30,
N=300; this is a regression check, not an attributed speedup. The 5-second host watch did not
sample a competing compiler, build or browser; benchmark RSS peaked at 298,076 KiB. The
completed capture, host watch and memory log are `st-generics-retry3-after` and
`st-generics-host-watch3.txt` under `after-resource-shutdown`.

The default EF baseline and after were subsequently repeated at S=30, N=120 with the same
executables and settings: before mean 1.864 s (1.858–1.871), after 1.873 s (1.868–1.878),
with overlapping intervals. Their peak process RSS was 3,136,128 and 472,808 KiB respectively.
The preceding after run at 1.947 s shows temporal variation; it should not be paired with this
later baseline to infer a 4.5% regression. The host watches sampled no competing build. The
baseline needed a 4 GiB benchmark RSS guard and a 20 GiB cgroup guard because the old harness
retained workers and the cgroup included approximately 9.4 GiB of file cache. The after used
a 3 GiB benchmark guard and the same cgroup guard. No host limits were changed; logs are in
`ef-retry2-before`, `ef-retry2-after` and their host watches.

The current instrumented executable also completed a short unfiltered timed run across all 27
IDs and four individual timed GC selections. The wall and pause outputs used their respective
units, and cross-arena pause reported no estimate. These S=10, N=1 integration runs produced
expected duration warnings and are not performance evidence. An initial unfiltered run stopped
at the 16 GiB cgroup guard with benchmark RSS below 1 GiB and about 9.4 GiB of file cache;
the successful retry used the 20 GiB cgroup and 3 GiB benchmark guards, peaked at 1,401,356 KiB
RSS, and restored the pre-existing EF project `obj`. Raw logs and separate Criterion roots are
under `instrumented-timed-current-retry` and `instrumented-timed-exact-*`.

## Cold read options before loader initialization

The before executable was built from the clean row-7 source at `026262812dad24b0636d3e64f603ed0c954c52f3`; the after executable contains the loader/runner changes in this worktree. Both used the default-MT `profiling` profile, frame pointers, `RAYON_NUM_THREADS=4`, and an unset `CARGO_ENCODED_RUSTFLAGS`. Exact plain-binary SHA-256 values are `5077cd6e95866d51264ba0309ea1a258a3c2767cc56ec9178875e8225b2852b2` before and `6d4a69c84d149807fe8b80e3f235691e8cf918522d46170f107f22725a64d568` after. Cargo JSON, build IDs, retained executables, full lists and six exact-list selections are in the [before captures](../../../target/perf-traces/28b/cold-options/before/) and [after captures](../../../target/perf-traces/28b/cold-options/after/).

Before, `cold_run` called `AssemblyLoader::new`, whose constructor parsed the embedded support library with production defaults and validated support before the caller applied its requested options. That validation resolved and cached CoreLib using those defaults as well. The later override therefore made the requested eager mode apply to the fixture and later dependencies, but left support and CoreLib lazy. After, `cold_run` calls `new_with_read_options`; the constructor stores options before `add_support_library`, support parsing inherits them except that support method signatures are forced eager, validation remains enabled, and CoreLib/subsequent dependency loads keep the selected options.

`loader::tests::initial_read_options_reach_support_corelib_and_later_assemblies` checks raw method-body state (not the options getter) in support, CoreLib, and subsequently loaded `System.Console` for lazy and eager modes. It also requests lazy signatures in the lazy case and confirms support raw method signatures are materialized for contract validation. The constructor still runs support validation; the existing valid/invalid support-contract tests continue to pass. `new`, `new_bare`, and their default lazy-body/attribute, eager-signature settings are preserved.

All six enabled cold-start IDs were selected in full and exact lists and exercised in one-body test mode. Each exact profile used `profile_perf.sh` with `--backend auto` (resolved to `perf`, as samply is unavailable at `perf_event_paranoid=2`), cycles at 3997 Hz, frame-pointer call graphs, requested S=30 (cold group effective S=20), 3 s warm-up, and N=10 s for arithmetic/JSON or N=20 s for load-dominated. Each was paired with an unprofiled run at the same settings, five `perf stat -r 5 -e instructions:u` repetitions, and process-tree memory samples. Every profile had nonzero raw samples, `[quality] OK`, 0.0% period-weighted unresolved and foreign-process samples, and no Criterion/quality warning. Profile sample counts before/after by case were 69,620/70,180; 68,761/82,177; 72,966/76,311; 75,511/68,421; 145,051/152,317; and 154,623/257,950. The after lazy load-dominated trace had one empty stack (0% of samples) and still passed quality.

The paired unprofiled Criterion results are mean and 95% CI; the group ran 20 effective samples. Instructions are mean user instructions per exact one-body process, r=5, with loader/setup/first-use/execution/teardown scope, not isolated decode-loop work. RSS is the exact fixed-work monitor's `RUSAGE_CHILDREN` peak in KiB. All six full-loop and fixed-work RSS series, stat outputs, Criterion estimates, profile logs and traces are indexed under the before/after case directories.

| Cold case | Before mean (95% CI) | Correct-mode mean (95% CI) | Instructions before → after | Fixed-work peak RSS KiB before → after |
|---|---:|---:|---:|---:|
| arithmetic/lazy | 282.34 ms (281.33–283.33) | 285.64 ms (284.40–287.05) | 6,338,586,519 → 6,338,549,744 | 157,832 → 156,764 |
| arithmetic/eager | 282.68 ms (281.82–283.56) | 307.17 ms (306.33–308.11) | 6,338,233,388 → 6,735,222,465 | 159,112 → 202,128 |
| json/lazy | 224.15 ms (223.46–224.85) | 223.65 ms (222.89–224.37) | 3,847,586,574 → 3,847,661,127 | 154,332 → 157,484 |
| json/eager | 223.00 ms (222.38–223.73) | 249.42 ms (248.66–250.13) | 3,849,260,232 → 4,243,183,451 | 158,256 → 201,992 |
| load_dominated/lazy | 47.745 ms (47.574–47.912) | 48.805 ms (48.296–49.321) | 1,660,366,028 → 1,660,097,872 | 161,408 → 158,732 |
| load_dominated/eager | 50.405 ms (50.185–50.630) | 65.288 ms (65.002–65.561) | 1,711,621,715 → 2,062,598,262 | 167,740 → 211,800 |

The corrected eager path's longer times, extra instructions and approximately 42–43 MiB higher fixed-work peak RSS reflect eager support/CoreLib decoding that the old eager label did not perform. These are configuration-correction results, not speedups or equivalent-workload regressions. Lazy one-body instruction counts and RSS remain effectively level. Because the first lazy timing pair showed small non-overlapping arithmetic/load intervals, two additional arithmetic pairs (including reversed order) plus another JSON and load pair were captured under `lazy-rechecks/`. The arithmetic direction reversed in the last pair; JSON/load directions also differed between repeats. These small timing shifts have no matching instruction-work movement and are not a stable attributable cost; no speedup is claimed. Recheck means/CIs are retained in the [lazy rechecks](../../../target/perf-traces/28b/cold-options/lazy-rechecks/) directory.

For the repeated timed loops, the sampled maximum single benchmark-process RSS (before → after, KiB) was arithmetic lazy 137,428 → 136,212, arithmetic eager 137,096 → 193,260, JSON lazy 158,324 → 162,052, JSON eager 148,716 → 193,764, load lazy 163,468 → 151,824, and load eager 163,672 → 212,856. Sampled parent-plus-child peak RSS sums (KiB) were respectively 272,768 → 271,172; 273,112 → 328,240; 287,040 → 289,856; 290,552 → 348,356; 312,640 → 300,664; and 311,820 → 364,236. Each iteration launches a fresh child and includes cold first method use; these measurements do not pool warm steady-state work.

This host has no `/usr/bin/time` executable. The first fixed-work `/usr/bin/time -v` attempt failed and is preserved at `before/attempts/arithmetic-lazy-time-command-unavailable/`; accepted runs use the same exact fixed-work selector under the tree monitor, which records `/proc` RSS, cgroup peaks, and `RUSAGE_CHILDREN`, in addition to the repeated-loop process-tree samples above. The monitor exited 0 for all 12 accepted fixed-work/timed selections. The [capture summary](../../../target/perf-traces/28b/cold-options/capture-summary.txt) is the compact 12-selection check; the separate capture verifier found 0 issues (exact/full IDs, successful `--test`, nonempty quality-OK traces, Criterion intervals, five instruction repetitions and monitor exits).

## Descriptor ownership investigation (in progress)

Fresh baseline source is `5e7a2819085aacdba379387a5168a73617757122`, with a clean
tracked tree at capture start; no resolver change or post-change result yet. The actual VMT
lookup constructs a three-component owned key on every virtual hit. The separate instrumented
one-body `dispatch` run recorded 199,997 VMT front hits, three misses and 600,018 logical
VMT key-component clones; `generics` recorded 2,519,998 front hits and 7,560,006 VMT key
clones. These counters corroborate reach and count logical clones, not elapsed time. Snapshot
pointer-footprint estimates were 816 and 544 bytes respectively for VMT (not deep memory).

Fresh default/ST `dispatch` pre-change unprofiled means were 387.935 ms (95% CI
387.422–388.434) / 367.363 ms (366.853–367.887); both used 30 samples, N=15 s and
3 s warmup. Quality-OK profiles had 122,079 / 115,311 samples, no Criterion or quality
warnings, zero period-weighted unresolved/foreign/single-frame shares. Five fixed-work
instruction repetitions averaged 15,659,742,030 (±0.01%) / 15,434,801,163 (±0.00%);
the separate fixed-work process-tree `RUSAGE_CHILDREN` peaks were 289,956 / 289,000 KiB.
These counts include setup and execution, and the RSS figures are process peaks rather than
cache-only memory. Fresh default/ST `generics` before means were 9.3105 s (95% CI
9.2880–9.3322) / 8.9435 s (8.9094–8.9753), 30 samples at N=300 s; profiles were
quality-OK with 2,294,448 / 2,127,423 samples and no quality or Criterion warnings. Fixed-work
instructions were 145,398,735,581 (±0.03%) / 139,548,209,917 (±0.07%); separate fixed-work
peak RSS was 288,612 / 287,224 KiB. The default/ST `conditional_weak_table_ops`
before means were 4.6235 s (95% CI 4.5958–4.6547) / 4.3647 s (4.3375–4.3935), at
N=160 s, 30 samples. Profiles were quality-OK (1,148,681 / 1,068,630 samples); one-body
instructions were 70,458,794,716 (±0.77%) / 67,364,929,324 (±0.59%); fixed-work peak RSS
was 285,700 / 287,752 KiB. For the default/ST CWT profiles, the monitor recorded cgroup
`memory.high` activity only in trace postprocessing (first at 703 / 619 s, after approximately
287 / 266 s sample collection); unprofiled timing and fixed-work measurements showed no
additional high events. Fresh default/ST `linq_pipeline` means were 514.233 ms (95% CI
513.408–515.172) / 484.813 ms (484.569–485.094), at N=20 s and 30 samples; profiles
were quality-OK with 143,256 / 136,328 samples. Fixed-work instructions were 16,401,481,303 /
16,230,196,092 (both ±0.01%) and fixed-work peak RSS was 291,828 / 292,628 KiB.
No A/B result or optimization claim is implied.

The remaining named warm before results (mean and 95% CI in ms, instructions per one-body
process, process peak RSS in KiB) are:

| Case | Default MT | ST |
|---|---|---|
| `ef_inmemory` | 1899.763 (1886.000–1913.650); 31,504,088,209 instructions; 436,240 KiB | 1660.490 (1657.429–1663.596); 29,974,564,088; 436,364 KiB |
| `resource_cold_load` | 7.612 (7.589–7.638); 10,240,706,093; 271,360 KiB | 5.622 (5.609–5.637); 10,238,379,253; 272,964 KiB |
| `resource_warm_lookup` | 28.482 (28.445–28.518); 10,930,681,552; 179,020 KiB | 27.346 (27.328–27.367); 10,909,268,307; 187,452 KiB |

All six profiles were quality-OK with respectively 486,440 / 432,955, 67,781 / 70,322,
and 131,464 / 126,687 samples. All six had 30 effective timing samples and r=5 fixed-work
counts; requested N was 60/80 s for EF, 10 s for cold resource and 20 s for warm resource.
Instruction spread was ±0.03% / ±0.02% for EF and ±0.01% for each resource run.
During default EF symbol postprocessing another host process became active; the capture shell
was paused before timing, resumed after three idle observations, and a host watch confirmed no
such work during timing. The profile collection had completed before the other process started.

The default cold first-use before runs have 20 effective samples (requested 30), N=10 s,
quality-OK profiles and the following mean/95% CI, setup-inclusive instructions and fixed-work
RSS. Each observation includes a fresh loader and child execution; it is not a warm-loop cost.

| Case | Mean and 95% CI (ms) | Instructions (r=5) | Peak KiB | Profile samples |
|---|---:|---:|---:|---:|
| arithmetic/lazy | 282.684 (281.616–283.882) | 6,338,496,338 | 151,236 | 68,718 |
| arithmetic/eager | 306.390 (305.635–307.067) | 6,735,537,189 | 201,768 | 80,972 |
| json/lazy | 221.536 (221.065–222.023) | 3,847,395,157 | 159,432 | 74,941 |
| json/eager | 246.309 (245.533–247.091) | 4,243,828,249 | 202,268 | 91,377 |

Instruction spread was ±0.00% for arithmetic and ±0.01% for JSON.

The initial ST `memory` regression profile at manifest N=10 s emitted Criterion's short-sample
warning and is excluded; the ignored attempt is preserved and the fresh baseline is being retried
at N=20 s, which must also be used after the candidate. No result from the warned attempt is
counted. CPU activity watches have also identified brief unrelated desktop work in some
non-target measurement windows; those affected cases need clean recapture before comparison.

The profile smoke passed (`[quality] OK`, 75,960 samples), and default/ST, counter and
cold-start executable lists and Cargo JSON identities are retained with the pending capture at
[descriptor investigation](../../../target/perf-traces/28b/descriptor/). A first smoke build
failed because the shared target retained a build script compiled against a removed old checkout;
the retry used `target/28b-shutdown` with the correct current manifest path and passed. The
separate counters lane lacks warm-resource snapshots by design. Complete the remaining fresh
before captures, actual change, matched after captures, application checks and equivalence tests
before recording a disposition.

### Additional before captures and interruption

A second, independent capture set is retained under ignored `target/perf-traces/28b/row1-before/`: named MT/ST end-to-end cases, the four default cold-start arithmetic/JSON cases, and full non-target end-to-end timing in both lanes. Stack text was compressed and gzip-validated; raw recordings and estimates remain local and are not committed. The initial MT dispatch, generics, conditional-weak-table, LINQ and EF runs lacked host-visible idle checks, so their acceptance is unresolved. A host-checked MT generics recapture completed. The host-checked MT conditional-weak-table recapture was stopped by user request after a quality-OK physical trace; its inline processing and paired timing/instruction runs are incomplete. Two other profile postprocessing interruptions were retried from retained raw data and compressed directly, with quality OK. ST allocation N=10 emitted a short-sample warning; the retained N=13 retry passed and its after comparison needs the same duration. Fixed-work RSS used Linux child `ru_maxrss` because GNU time was unavailable. Criterion's automatic cross-lane comparisons are not A/B results.

A possible candidate is the non-virtual branch of `resolve_virtual_method`: it inserts a VMT entry but returns before the only VMT read, so the insertion and associated owned key clones appear redundant. This remains an unimplemented hypothesis. No after measurements, cache/final-lookup equivalence tests or disposition have been completed; the checklist remains unchecked.

### Resumed captures and trace processing

On the same pre-change runtime, a dispatch recapture with an idle check after the profiler's
build and prewarm produced 122,843 samples and quality OK. The separate dispatch timing mean
was 390.907 ms (95% CI 390.110–391.751 ms); five fixed-work repetitions averaged
15,657,500,033 instructions (±0.00%), and Linux child peak RSS was 288,396 KiB. Retained
artifacts and host activity logs are in `target/perf-traces/28b/row1-before/dispatch-mt-hooked/`
and `dispatch-mt-rechecked/`; the latter profile lacks a post-prewarm idle check and is not the
replacement capture. These are before observations, not an A/B comparison.

The interrupted CWT trace was reprocessed with quality OK (1,158,754 samples) and retained under
`cwt-mt-reprocessed/`. Host-visible symbolization resolved more leaves than the original pass
(0% versus 15.1% unresolved); both logs remain available. The separate timing mean was
4.667964 s (95% CI 4.643445–4.695866 s), instructions averaged 70,950,748,237 per process
(r=5, ±1.20%), and child peak RSS was 286,692 KiB. Host activity includes brief desktop work.
The original capture lacks a post-prewarm idle check. The corrected profile under
`cwt-mt-hooked/` has 1,151,410 samples, quality OK and no slice fallback; the host log and
post-prewarm idle check are retained there.

The post-prewarm-checked default generics profile under `generics-mt-hooked/` has 2,311,810
samples, quality OK and no slice fallback. Desktop activity near the end of recording is retained
in the host log. Its earlier host-checked separate timing under `generics-mt-verified/` averaged
9.416217 s (95% CI 9.384091–9.448553 s), 144,874,933,035 instructions per process (r=5,
±0.38%), and 287,776 KiB child peak RSS. This remains before-only evidence.

Postprocessing now runs the physical and inline passes concurrently, with optional four-way
inline time slicing and a sample-sequence check with sequential fallback. On the dispatch
recording, the four-slice and ordinary inline outputs matched after normalizing random VDSO
paths; four-slice expansion took 79 s plus 13 s for resolution, while the runs partly overlapped.
The larger retained CWT trace processed in 6m06s and passed the sequence check. These observations
do not establish that concurrent benchmark recordings preserve timing or profile attribution.

An exploratory serial-versus-concurrent recording experiment pinned dispatch and LINQ one-body
`--test` workloads to separate physical cores, using five repeats at 997 Hz. All processes
succeeded. Setup-inclusive mean elapsed time was 2.47% higher for dispatch and 2.12% higher for
LINQ when the recordings overlapped. Per-run results, commands and raw data are retained under
`target/perf-traces/28b/parallel-check-host/concurrent-captures-retry/`; the first interrupted
attempt is separate. These short probes do not validate the profiles' attribution or establish
whether full-length paired timings remain comparable, and are not Protocol M A/B evidence.
Flat reports were also generated for these recordings, but approximately 1,000 samples per
run and unresolved symbol offsets make them too shallow to validate attribution equivalence.

The LINQ default capture under `linq_pipeline-mt-hooked/` passed quality (147,455 samples);
its timing mean was 517.800 ms (95% CI 516.679–518.936 ms), and fixed-work instructions
averaged 16,402,438,269 per process (r=5, ±0.00%). The run was paused before the separate
RSS observation, which remains outstanding. No after measurements or disposition exist.

### Split perf recording smoke (2026-11-21)

At source `09b3c9e5b510b26c30eaebd9520321e391277eae` plus the in-progress
harness patch, one serial arithmetic Protocol M smoke ran using the commands and
host checks in ignored `target/perf-traces/28b/split-smoke-retry-20261121/run.sh`
and `run.log`. The first build failed on a stale shared-target build script;
its separate attempt is retained in `target/perf-traces/28b/split-smoke-20261121/`.
The retry used `CARGO_TARGET_DIR=target/28b-shutdown`, `RAYON_NUM_THREADS=4`,
frame pointers, 30 samples, N=10 s and 3 s warmup. Host-visible idle checks
were made before the build, profile, timing, stat and RSS, including after the
profiler build and prewarm. The combined command used perf cycles, 3997 Hz and
FP; the timing/stat binary and profiler binary have separate Cargo identities.
The build JSON, exact list, hashes, logs, raw trace, manifests, symbol copies and
outputs are in the retry directory. `DEBUGINFOD_URLS` was empty, so this result
is specific to the locally available symbols.

The combined profile recorded 76,704 samples and quality OK (26 single-frame;
3.4% period-weighted unresolved, 0% foreign and 0% single-frame). The unprofiled
Criterion mean was 233.866 ms (95% CI 232.583–235.157 ms); the five fixed-work
instruction repetitions averaged 14,921,638,345 (±0.01%). Child `ru_maxrss` was
287,604 KiB; GNU time was unavailable. Estimates and samples are retained under
`timing-estimates/`. These are smoke results, not a row baseline.

The process entry point replayed `combined/recording.json` into `deferred/`.
`compare.txt` compares every ordered physical and inline line and the complete
quality report; all match after replacing only the random suffix in
`/tmp/perf-vdso.so-<random>`. The initial comparison in `run.log` reported
stack differences because its VDSO pattern was wrong; the corrected streaming
comparison is retained in `compare.txt`. No other normalization was applied.
The smoke preceded subsequent hardening of attempt logging and perf cache identity
checks; the final implementation's combined, split, mismatch and interruption/retry
paths were exercised by the profiler tests using fake tools, not by a second
Protocol M recording. The earlier smoke manifest predates the added cache identity
fields and is retained as historical evidence, not as a compatible final manifest.

### Final-schema live record-only and replay verification (2026-11-21)

The final committed implementation at `ae060f89d833048312f1cd53909287a4ba8ecac2`
was exercised with two serial `end_to_end/arithmetic` recordings under
`target/perf-traces/28b/final-replay-20261121-0812/`. Existing split-smoke artifacts
were left untouched. The source worktree was clean; both new manifests recorded an
empty dirty status, the empty-patch SHA-256
`e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`, and commit
`ae060f89d833048312f1cd53909287a4ba8ecac2`. The profiling executable was
`target/28b-shutdown/profiling/deps/end_to_end-e660f1f95646e356`, SHA-256
`2bacb9e8999100c6ab8b8f2054aba0f00943cb15c1b7fe5e7e4bd34921b8f177`, ELF build ID
`bfde06a0ab4ad8444730c877ffba651841eb16c4`.

The retained `run.sh` sets `CARGO_TARGET_DIR=target/28b-shutdown`,
`CARGO_BUILD_JOBS=2`, `RAYON_NUM_THREADS=4`,
`RUSTFLAGS='-Cforce-frame-pointers=yes'`, `DEBUGINFOD_URLS=''`, a disk-backed
`TMPDIR`, and an idle hook. The exact profile commands were:

```bash
D="$PWD/target/perf-traces/28b/final-replay-20261121-0812"
export CARGO_TARGET_DIR="$PWD/target/28b-shutdown" CARGO_BUILD_JOBS=2
export RAYON_NUM_THREADS=4 RUSTFLAGS='-Cforce-frame-pointers=yes'
export TMPDIR="$D/tmp" DEBUGINFOD_URLS=''
export PROFILE_PERF_PRE_CAPTURE_HOOK="$D/host-idle.sh"
unset CARGO_ENCODED_RUSTFLAGS
./scripts/profile_perf.sh bench --bench-target end_to_end --name arithmetic \
  --profile profiling --backend perf --event cycles --frequency 3997 \
  --call-graph fp --sample-size 30 --record-only --output-dir "$D/record-only" \
  -- --exact --warm-up-time 3 --measurement-time 10
./scripts/profile_perf.sh process --manifest "$D/record-only/recording.json" \
  --output-dir "$D/record-only-replay-1"
./scripts/profile_perf.sh process --manifest "$D/record-only/recording.json" \
  --output-dir "$D/record-only-replay-2"
./scripts/profile_perf.sh bench --bench-target end_to_end --name arithmetic \
  --profile profiling --backend perf --event cycles --frequency 3997 \
  --call-graph fp --sample-size 30 --output-dir "$D/combined" \
  -- --exact --warm-up-time 3 --measurement-time 10
./scripts/profile_perf.sh process --manifest "$D/combined/recording.json" \
  --output-dir "$D/combined-replay"
```

The recorder was perf 7.3.4-1 on Linux 7.3.4-arch1-2, with
`perf_event_paranoid=2` and `perf_event_mlock_kb=516`. The build was reused from the
existing profiling target; each profile still performed the script's untraced
prewarm and post-prewarm idle hook. The hook saw no Cargo, rustc, dotnet or MSBuild
processes. The initial host check recorded 25,043,472 kB `MemAvailable`; the later
check recorded 25,125,976 kB. CPU pressure stayed at 0.00% in the hook snapshots.
The final manifest format is `dotnet-rs-perf-recording-v2`; each contains the raw
and executable hashes, three symbol entries with retained content-addressed copies,
tool/script/hook hashes, exact recorder argv and a verified raw header. Both
process-only invocations completed from the record-only manifest, and the combined
wrapper emitted its manifest before immediate processing. All outputs are indexed
by `processed.json` with the input-manifest digest and resolver hash.

| Path | Raw samples | Empty stacks | Single-frame samples | Period-weighted unresolved / foreign / single-frame | Quality |
|---|---:|---:|---:|---:|---|
| record-only, replayed twice | 76,956 | 0 | 13 | 3.6% / 0.0% / 0.0% | OK |
| combined wrapper and replay | 77,658 | 0 | 14 | 3.5% / 0.0% / 0.0% | OK |

The first ordered comparison found one folded-stack difference in each comparison:
the only differing token was the random suffix in `[perf-vdso.so-G9Opwk]` versus
`[perf-vdso.so-iFA3lE]` (and the corresponding combined-run suffixes), on the same
`getrandom` leaf and with the same sample weight. The initial comparator normalized
only a `/tmp/perf-vdso.so-*` pathname, while these folded outputs use a bracketed
DSO basename. A corrected comparison normalized only
`perf-vdso.so-[A-Za-z0-9]+`; no other normalization was applied. It found exact
ordered equality for both record-only replay outputs and between combined immediate
processing and process-only replay:

| Same-raw comparison | Physical `perf.script` | Inline `perf.inline.script` | Folded stacks | `quality.txt` |
|---|---:|---:|---:|---:|
| record-only replay 1 vs replay 2 | 1,442,660 lines, 0 differences | 3,910,212 lines, 0 differences | 2,251 lines, 0 differences after VDSO normalization | 4 lines, exact |
| combined immediate vs replay | 1,456,346 lines, 0 differences | 3,946,352 lines, 0 differences | 2,138 lines, 0 differences after VDSO normalization | 4 lines, exact |

The corrected comparison and exit status are in `comparison-normalized.txt` and
`comparison-normalized.exit`; the original one-line VDSO discrepancy remains visible
in `run.log` and `comparison.exit`. The separate recordings have different sample
counts and small differences in the profiler's own embedded Criterion means (238.54
ms versus 241.52 ms). Those were profiled runs, not serial unprofiled timing evidence,
and are not used as a performance comparison. The first embedded Criterion summary
printed a regression message and the second said within noise; neither is a valid
Protocol M timing result.

The old smoke manifest is preserved at
`target/perf-traces/28b/split-smoke-retry-20261121/combined/recording.json`. It is
`dotnet-rs-perf-recording-v1`; the final verifier returns `unsupported recording
manifest` with exit 1. It was not rewritten or converted. Its successful earlier
immediate/deferred comparison remains historical evidence under its old contract.

This qualifies the small arithmetic record-only, integrity-check and replay path on
the final code, including same-raw deterministic output and unchanged quality. It
does **not** qualify offline batching. Replay jobs ran one at a time, while each
postprocess invocation still runs its physical and inline perf-script passes
concurrently (the default inline expansion was unsliced, one job). No sequential-pass
control, multi-trace batch, dispatch/CWT/generics final-schema replay, 2/4-slice
comparison, failure/low-memory injection on real traces, peak aggregate worker-tree
RSS, scratch high-water mark, or replay cgroup limit was measured. The manifest's
cgroup path is a nested user-session scope but its `cgroup_limits` map is empty, so
the current run cannot establish remaining cgroup allowance. End-state artifact
sizes were 113 MiB for record-only capture, 571 MiB for each replay, 689 MiB for the
combined capture, and 575 MiB for combined replay; these are output sizes, not peak
scratch growth. Free disk changed from 98 GiB before to 96 GiB after the run.

Until the plan's final-schema replay matrix records peak aggregate worker-tree memory
and temporary-disk growth for dispatch, CWT and generics at each tested worker count,
with the 25% headroom check against both `MemAvailable` and the actual process cgroup,
keep replay jobs serial and do not admit offline batches. Complete ordered-sample and
full-stack comparisons for sequential passes, concurrent passes and 2/4 slices; test
interruption/retry, missing symbols, bad merge fallback and low-memory behavior; and
include compression, verification and fallback in makespan. The live path check does
not amend Protocol M, add scheduler admission or change checklist step 2.1.

### Final-schema dispatch, CWT and generics replay qualification (2026-11-21)

The retained dispatch, conditional-weak-table and generics recordings under
row1-before and descriptor/before are historical artifacts. They contain raw
perf.data and earlier processed streams, but no final v2 recording manifest. None
can be passed to the final verifier with a raw checksum, executable identity, and
content-addressed matching symbols. The final arithmetic recordings are v2, while
the older split-smoke manifest remains v1; a fresh verifier invocation returned
unsupported recording manifest with exit 1. That v1 manifest and every retained
legacy artifact were left unchanged. The exact inventory is in the new ignored
replay-qualification directory inventory.txt.

To advance the matrix without reconstructing provenance, three new record-only
captures were made serially at commit 5dae6c6d4c81729240941dd614d30c3c7e62430d
with an empty source status and the empty-patch SHA-256. Each final v2 manifest
records the raw and executable hashes and three symbol identities with retained
copies; all three passed perf_recording.py verify offline. They used the profiling
profile, default MT end_to_end exact selectors, four Rayon threads, 3997 Hz cycles,
frame pointers, 30 samples, 3 s warmup and a disk-backed TMPDIR. DEBUGINFOD_URLS
was empty. No timing or counter measurements ran during any recording or replay.

| Case | Requested measurement time | Raw samples | Raw bytes | Result |
|---|---:|---:|---:|---|
| dispatch | 15 s accepted retry | 122,736 | 24,989,636 | v2 verified |
| conditional_weak_table_ops | 160 s | 1,147,749 | 248,699,508 | v2 verified |
| generics | 300 s | 2,308,753 | 515,663,436 | v2 verified |

The initial dispatch N=10 s attempt recorded 74,886 samples, but Criterion warned
that it could not complete 30 samples in the requested time. It is preserved under
dispatch/ and excluded; the clean N=15 s retry is under dispatch-retry15/. CWT's
Criterion estimate stretched collection to about 300 s; generics collection took
about 584 s. The requested values and exact perf argv are retained in each
command.txt and recording.json. Host pre-capture snapshots, wrapper logs and replay
commands are indexed at
target/perf-traces/28b/replay-qualification-20261121T082406Z/commands.txt.

Each accepted raw input was processed serially once with unsliced inline expansion
(one inline worker), then once with the existing four-slice mode. The physical and
inline perf-script passes still run concurrently inside each process invocation.
Every processed manifest points to the same raw-manifest digest for its two modes.
Both modes passed the resolver quality gate:

| Case | Samples | Empty stacks | Single-frame samples | Period-weighted unresolved / foreign / single-frame | Quality |
|---|---:|---:|---:|---:|---|
| dispatch | 122,736 | 0 | 18 | 5.7% / 0.0% / 0.0% | OK |
| conditional_weak_table_ops | 1,147,749 | 2 | 22 | 15.0% / 0.0% / 0.0% | OK |
| generics | 2,308,753 | 2 | 28 | 10.8% / 0.0% / 0.0% | OK |

For physical streams, inline streams and quality reports, the streaming comparison
found exact ordered equality after normalizing only documented random
perf-vdso.so-[A-Za-z0-9]+ suffixes. For dispatch, CWT and generics respectively,
physical outputs had 2,505,093 / 25,343,072 / 52,907,530
lines; inline outputs had 6,806,517 / 73,172,122 / 146,305,750 lines. Within each
mode, physical and inline sample identities were ordered identically at 122,736 /
1,147,749 / 2,308,753 samples. Same-raw unsliced and four-slice physical streams,
inline streams, and quality reports matched with zero line differences.

Folded output had 2,898 / 7,073 / 6,928 unique stacks. CWT and generics folded
files also matched line-for-line. Dispatch folded lines had a different output
order (1,714 differing line positions), so the comparison preserved that raw
ordering result and separately compared normalized stack-to-weight aggregates:
all 2,898 weights matched exactly. This is ordering variance in the collapsed
file; no sample, stack, weight or quality difference was found. The comparison
script, the original ordered-line result, and the final aggregate-aware result are
retained beside the processed outputs.

The current tool supports only unsliced and four-slice modes; no two-slice mode or
separate sequential physical/inline control exists. No multi-trace replay batch
was run. The tested job count stayed one; four-slice mode only increases inline
workers within that job.

The memory/scratch admission gate remains unmet. The actual worker scope recorded
in each manifest is
user.slice/user-1000.slice/user@1000.service/app.slice/app-gnome-Alacritty-9949.scope;
its memory.high and memory.max are both max, and the manifest cgroup_limits map is
empty. MemAvailable was about 25.97 GB before captures. The existing tools provide
no aggregate worker-tree peak sampler, and this work did not add monitoring or
scheduler admission. No per-replay RSS peak was observed, so the 25% memory
headroom calculation cannot be made. The configured TMPDIR was empty after the replay matrix, but its high-water mark
was not sampled. Retained end-state output
directories occupied about 1.0 GB per dispatch replay, 11 GB per CWT replay and
22 GB per generics replay; free workspace disk moved from 96 GB before the work to
30.1 GB after it. These are retained output sizes and final free space, not
temporary scratch peaks. Keep replay serial and do not admit offline batches.

Focused recovery coverage passed: scripts/tests/test_profile_perf.py passed 13
tests, including changed raw checksum, missing or changed symbols, interrupted
processing with retry, slice sample mismatch with sequential fallback, and inline
failure fallback. scripts/tests/test_resolve_perf_syms.py passed 3 tests. These
use fake tools; no low-memory recovery was injected against a real trace. The
unbounded worker cgroup and absent peak/scratch observability did not offer a
controlled low-memory limit, so that part remains unqualified.

All new raw files, manifests, symbols, processed outputs, logs and comparisons are
ignored under
target/perf-traces/28b/replay-qualification-20261121T082406Z/. No runtime change,
Protocol M amendment, concurrent recording, optimization, or checklist step 2.1
work was done. Before admitting batches, establish aggregate peak memory and
scratch bounds against both available memory and the actual worker cgroup for each
worker count; if the existing environment cannot supply those observations, retain
serial replay.

### Offline replay memory/scratch bounds probe (2026-11-21)

Goal: check whether existing tools can establish the attributable worker-tree peak
and scratch high-water that the 25% batching gate needs. No monitoring or scheduler
was added. Artifacts: ignored target/perf-traces/28b/replay-bounds-20261121T193044Z/ (scoped.sh, per-run
*-scope.log, two new replay outputs, empty tmp/). Inputs were the retained v2
dispatch-retry15 recording; the earlier replay outputs and all legacy artifacts
were not touched. Host was idle (no cargo/rustc/perf/profile_perf), disk 29 GB free
before, 27 GB after. TMPDIR was a disk-backed directory inside the artifact tree;
DEBUGINFOD_URLS empty. Runs were serial; nothing else ran.

**Finding on tooling.** The current user scope has memory.max/high = max and its
memory.peak is shared with the interactive session, so it is not attributable. A
transient `systemd-run --user --scope` gets its own cgroup with the memory
controller delegated, a fresh memory.peak (about 2 MB at start), and covers the
whole process tree (profile_perf.sh, both perf script passes, resolvers, slice
workers). Reading its memory.peak, memory.events and memory.swap.peak at the end of
the same command therefore gives an attributable aggregate peak with existing
tools only. Caveats: memory.peak includes page cache (memory.stat file was about
1.07 GB at the end, roughly the output size; anon at the end is not the peak), so it
is an upper bound on resident working set, not an RSS peak; the scope has no limit,
so it neither bounds nor injects low memory.

| Dispatch replay (122,736 samples), one job | memory.peak | swap.peak | events (high/max/oom/oom_kill) |
|---|---:|---:|---|
| unsliced inline (1 worker) | 1,676,918,784 B (1.56 GiB) | 0 | 0/0/0/0 |
| four-slice inline (4 workers) | 2,274,033,664 B (2.12 GiB) | 57,344 B | 0/0/0/0 |

Both outputs passed quality (OK; 5.7% weighted unresolved, 0.0% foreign, 0 empty
stacks) and, after only random perf-vdso.so suffix normalization, physical, inline
and both quality files hash-match the earlier same-raw outputs for both modes. This
is a bound for one small trace at one and four inline workers only. Replay wall time
was about 1.5 min each (bc is missing so the script's wall_s field is empty; times
come from file mtimes).

**Scratch.** Only four-slice mode uses TMPDIR (mktemp perf-inline.*, removed on
exit). tmp/ was empty after each run; no existing tool gives its high-water, and
sampling it would be new monitoring, so scratch remains unmeasured. By construction
the four slice files together equal the unresolved inline perf-script text, which
can exceed the resolved output; this is reasoning, not a measurement.

**Not run.** CWT and generics were not replayed under a scope. Their retained
replays are 11 GB and 22 GB; with 27 GB free, another generics replay plus slice
scratch and fallback does not keep safe room, and deleting retained evidence to
make room is not in scope. No compression was evaluated, so no compression,
verification or fallback makespan was measured. The tool still has no two-slice
mode; that gap is recorded, not worked around. No real-trace low-memory injection
was run (an unbounded scope cannot do it and a MemoryMax run would be new setup on
an unmeasured peak).

**Gate status: still unmet.** Dispatch has an upper-bound peak (about 2.1 GiB with
four workers) against MemAvailable of about 24 GB, but there is no peak for CWT or
generics, no scratch high-water, and the worker cgroup has no finite limit. Keep
replay serial; no batch admission. A future run on a larger-free-space volume can
reuse the scoped.sh pattern for CWT/generics. Protocol M, concurrent recording,
runtime code and checklist step 2.1 were not touched.

**Focused tests.** scripts.tests.test_profile_perf plus test_resolve_perf_syms (16 tests) passed on 7 of 8 runs (the last 7 consecutive). The first run, immediately after the replays (11 s instead of about 1.3 s), reported one error whose traceback was not captured (only the tail was printed) and has not reproduced. Cause unknown; possibly a timing-sensitive test under residual I/O load. bash -n and git diff --check passed.

### Evidence compression and two-job replay probe (2026-11-21)

**Compression.** Separate artifacts only: ignored target/perf-traces/28b/compress-eval-20261121T193731Z/archive/ (archive-manifest.json, compress.log, compress_verify.py, per-file .zst). Nothing indexed by any processed.json was modified, moved or deleted. Codec trial on dispatch perf.inline.script (714 MB): zstd -3 4.19 MB (0.1 s), zstd -9 2.48 MB (0.1 s), zstd -19 2.03 MB (3.6 s), xz -6 2.21 MB (4.7 s), gzip -6 18.5 MB (1.6 s). zstd -9 -T4 was chosen. All four large outputs (physical and inline script, folded stacks, flamegraph) of all six replay output directories were compressed: 70,770,248,484 B to 304,128,409 B (233x). Compression took 47.6 s total and verification (decompress, SHA-256 compared to the original file's SHA-256) 36.8 s, plus a second pass to hash the originals; all 24 files verified, SHA-256 of both original and .zst recorded in the manifest. Raw perf.data, quality/log/processed.json files were not archived. Fallback is the untouched original; if the archive is trusted, regeneration from raw is a 1.5–2 min dispatch replay (CWT/generics longer). Compression adds about 1.5 min to a six-output batch and removes the disk pressure that blocked CWT/generics replays. Originals were not deleted: that needs an explicit decision.

**Two concurrent offline replays.** Two unsliced dispatch replays ran at once from the same raw manifest inside one transient scope, separate output dirs and TMPDIRs, nothing else running (artifacts: replay-bounds-20261121T193044Z/dispatch-pair-*, pair.sh, dispatch-pair-scope.log). Both exited 0, both passed quality, and physical, inline and both quality files match the serial output after only VDSO-suffix normalization. Makespan 122.7 s versus about 240 s serial (single unsliced replay about 120 s by file times; four-slice about 92 s), about 1.96x. Scope memory.peak 3,458,846,720 B (3.22 GiB) versus 2 x 1,676,918,784 = 3.35 GB for the singles, so peak was roughly additive; swap 0; no high/max/oom events. Still dispatch only, upper bound includes page cache, no finite cgroup limit, scratch high-water unmeasured, CWT/generics unmeasured, no failure injection. The 25% headroom gate is therefore still not established for batching; two-dispatch-job headroom against about 24 GB MemAvailable is large, but that does not transfer to CWT/generics. No recording was overlapped.

### Originals deleted, CWT/generics replay bounds, before-set inventory (2026-11-21)

**Archive and deletion.** After re-verifying all 24 archive entries (zstd -t, SHA-256 equal to manifest, original size equal), the 24 archived files (perf.script, perf.inline.script, stacks.folded, flamegraph.svg in the six replay-qualification-20261121T082406Z output dirs) were deleted and an ARCHIVED.txt pointer left in each dir. processed.json, quality, log and raw perf.data files were not changed; processed.json still names the deleted files. Free space rose from 24 GB to 90 GB. Archive: ignored target/perf-traces/28b/compress-eval-20261121T193731Z/archive/ (+ archive2/ for the new replays below).

**Scoped replay bounds, serial, one job each** (replay-bounds-20261121T193044Z/, scoped.sh; recordings v2 from 5dae6c6d):

| Trace | mode | wall | memory.peak (upper bound, incl. page cache) | swap/oom |
|---|---|---:|---:|---|
| dispatch | unsliced | ~120 s | 1.56 GiB | 0/0 |
| dispatch | four-slice | ~92 s | 2.12 GiB | 0/0 |
| dispatch | 2 concurrent unsliced | 122.7 s | 3.22 GiB | 0/0 |
| CWT | unsliced | 416 s | 8.03 GiB | 0/0 |
| CWT | four-slice | 372 s | 3.19 GiB | 0/0 |
| generics | unsliced | 629 s | 7.80 GiB | 0/0 |
| generics | four-slice | 627 s | 3.30 GiB | 0/0 |

Every output matched the earlier same-raw output (physical, inline and both quality files, random perf-vdso.so suffix normalized only; compared against the decompressed archive). The unsliced peaks are larger than four-slice because memory.peak counts reclaimable page cache of the large output files, so it is a noisy upper bound, not an RSS peak; the anon part is small (memory.stat anon about 0.5 MB at exit). Slicing gives no meaningful speedup on CWT/generics (11% / 0.3%): the resolver stage is the bottleneck. No oom, high or max events anywhere. **Scratch:** free space fell from 48 GB to 16 GB during generics four-slice with 17 GB of output written, so slice scratch plus outputs reach tens of GB on large traces; this is an indirect observation, not a high-water measurement. Replay must keep at least about 40 GB free for a generics trace. Disk, not memory, is the batching constraint. New outputs were compressed (archive2/, SHA-256 verified) and removed.

**Before-set inventory** (scripts: replay-bounds-20261121T193044Z/inventory.py, output replay-bounds-20261121T193044Z/inventory.txt). All 7 target cases have MT and ST profile captures with quality OK, timing estimates, five-run instruction counts and a fixed-work RSS file: generics (mt, mt-verified, st), cwt (mt, mt-reprocessed, st), dispatch (mt, mt-rechecked, st), linq, ef (mt-retry, st), resource-warm, resource-cold; four cold lanes (arithmetic and json, lazy and eager) with rss-series; regression timing present for all 18 other end_to_end cases in both lanes (every non-target case in --list). Caveats found: cwt-st quality.txt has no verdict, the OK verdict is in quality-retry.txt (14.0% unresolved, 1,093,329 samples; the primary processing was retried); dispatch-mt/rss.log is the failed /usr/bin/time attempt, superseded by dispatch-mt-rechecked (288,396 KiB); ef-mt first attempt has no quality and is superseded by ef-mt-retry; idle logs are before-time/before-stat only, and only the -hooked and some rechecked/verified directories carry an after-prewarm check. These need a decision, not reconstruction: either accept with that disclosure or recapture those entries.

**Timing outlook.** Replay (serial) is 2 / 7 / 10.5 min for dispatch / CWT / generics, recording about 0.25 / 5 / 10 min; recordings and timing/stat/RSS runs must stay serial, replay may only overlap builds. Disk (about 40 GB for a generics replay), not memory, limits replay concurrency.

### F-OPT-001 candidate: borrowed-key VMT lookup (2026-11-21, working tree, uncommitted)

**Candidate.** `VmResolverCaches::get_vmt_cached` (`crates/dotnet-vm/src/resolver/mod.rs`) cloned base method, this type and generics into an owned tuple on every probe (about ten Arc clones plus drops; counters: 600,018 logical key-component clones per dispatch body, 7,560,006 per generics body). It now probes both tiers with a borrowed `dyn VmtKeyView`; `Hash`/`Eq` on the view hash the three parts in tuple order, so they agree with the owned tuple key, and `Borrow<dyn VmtKeyView>` is implemented for the owned key. `Cache::try_get_with_front_by`, `get_by`, `CacheStore::get_cloned_by` and `FrontCache::get_by` carry the generic borrowed lookup; the old signatures delegate to them (hierarchy cache unchanged). The owned key is built, and the three clones counted, only when an L2 hit is promoted into the front cache. Insertions, the non-virtual-branch insert, eviction and the shard/lock semantics are unchanged; no map guard is held across a build.

**Tests.** New `vmt_borrowed_key_tests` (non-Miri): borrowed and owned hash and equality agree and differ per component; borrowed and owned lookups return identical results for miss, insert, front hit, L2 hit via `get`/`get_by`, and a distinct `this_type`; the returned descriptor outlives all key inputs. `cargo test -p dotnet-vm --lib`: 421 passed (MT) / 264 passed (ST); `cargo clippy -p dotnet-vm --all-targets -- -D warnings` clean in both feature modes. Still to run: the end-to-end dispatch-boundary equivalence (`call_ops_impl.rs:868–915`, `static_constrained_dispatch_caches_only_exact_metadata`), full workspace matrix, and Miri.

**Feasibility screen (not Protocol M evidence).** Same source tree minus the change, same flags: retained before binary `target/28b-row1/.../end_to_end-42e14205a8f4f8c8` against the after build `target/28b-row1-after/.../end_to_end-42e14205a8f4f8c8` (different SHA-256; hashes, build JSON, source.patch and head.txt in `target/perf-traces/28b/row1-after/`). No `crates/` diff exists between baseline 5e7a2819 and HEAD. Idle-hook before each run, interleaved before/after twice, default MT dispatch, S=30, N=15 s, 3 s warmup: before 387.08 ms (386.65–387.53) and 387.44 ms (386.84–388.07); after 377.85 ms (377.03–378.66) and 377.86 ms (377.36–378.45), roughly 2.5% faster with non-overlapping CIs in both rounds. This matches the earlier pre-change 387.9 ms. It does not replace the matched after set (profile, timing, instructions, RSS, ST, cold, all other end_to_end cases) that the step still requires; the checklist stays unchecked.

**Remaining cost estimate for the matched after set.** Using the before-set durations (MT/ST profile + timing + five stat runs + RSS per case; generics N=300 s, CWT N=160 s, dispatch N=15 s; 36 regression timings; 4 cold lanes) the exclusive-host serial work is about 4–6 hours; deferred replay adds about 1 hour that can run after recording.

### Shared-workstation dispatch comparison (2026-11-21)

**Result.** The pinned MT timings support the earlier ~2.5% screen improvement during ordinary desktop use, although these two pairs showed smaller effects (2.05% and 1.34%). This is benchmark elapsed time observed under normal workstation use, not a measurement of perceived responsiveness. Both ST pairs also favored the candidate. No additional reverse block was needed because both adjacent pairs lead to the same conclusion. Step 2.1 remains unchecked: this dispatch batch is not the complete matched after set.

Artifacts and SHA-256 index: `target/perf-traces/28b/shared-dispatch-pinned-20261121/` (`artifact-index.json`, scripts, build record, selection/prewarm logs, separate Criterion homes, raw stat CSVs and exits). An initial attempt in `target/perf-traces/28b/shared-dispatch-20261121/` was stopped during its first timing: systemd accepted `AllowedCPUs` but the process had affinity 0–23. It is indexed and excluded from the comparison. The fresh runs used explicit `taskset` inside the scope; scope logs confirm CPUs 2–5 for MT and CPU 2 for ST, memory.high 8589934592 and memory.max 10737418240 bytes, nice +10, idle I/O priority and ext4 TMPDIR. Four Rayon workers were configured; no idle check or synthetic load was used.

The two retained MT executables match `row1-after/screen/exe-hashes.txt` (before `0bbc7e5245d9218afa8e10ec3a75434a0ab9fb45ad7b5f5f73a21a73f8e0670b`, after `9ac10115d59f035c8429621dc3a947deae279893e22811b455c00cf8a13f0671`); their Cargo records identify matching profiling builds with MT. The retained runtime patch equals the `903de8e1..6aaba05d` runtime diff; HEAD has no runtime diff from `6aaba05d`. The ST before hash matches `row1-before/hash-st.txt` (`4cb1e91527614918b42de679d7bd622efe045c7b3c209fc43e17315709afe043`); the candidate was built with the same profiling/frame-pointer flags and no default features, SHA-256 `d8909493d8ebcb8c07e130335761cb12ae7cc746d292a72d1f04d0c448ad66c5`. Both sides listed exactly `dispatch: benchmark` and passed prewarm. Direct timings used `--bench dispatch --exact --sample-size 30 --warm-up-time 3 --measurement-time 15`, each with its own fresh CRITERION_HOME, in before/after/after/before order. Values below are Criterion **mean**, 95% interval, milliseconds; differences are after minus adjacent before.

| Lane | before 1 | after 1 | after 2 | before 2 | adjacent differences |
|---|---:|---:|---:|---:|---|
| MT | 391.261 (390.482–392.073) | 383.253 (382.309–384.354) | 384.272 (383.236–385.340) | 389.477 (388.706–390.230) | −8.008 ms (−2.05%); −5.205 ms (−1.34%) |
| ST | 370.645 (369.850–371.775) | 362.180 (360.996–363.547) | 361.222 (360.330–362.178) | 370.152 (369.459–370.972) | −8.465 ms (−2.28%); −8.931 ms (−2.41%) |

Five separate `perf stat -e instructions:u,cycles:u` observations per side alternated before/after using `--bench dispatch --exact --test`. All timing, build and stat invocations exited 0, all one-body tests reported success, and each counter had 100.00% reported coverage. Counts include process setup and teardown; spread below is min–max across five processes.

| Lane / side | instructions:u mean (min–max) | cycles:u mean (min–max) |
|---|---:|---:|
| MT before | 15,658,195,442 (15,656,670,940–15,660,720,277) | 8,154,637,676 (8,013,678,619–8,504,086,047) |
| MT after | 15,631,991,680 (15,629,072,867–15,634,636,206) | 7,997,654,999 (7,899,830,198–8,160,362,667) |
| ST before | 15,412,264,512 (15,410,390,648–15,413,221,699) | 7,716,784,947 (7,685,486,611–7,762,718,679) |
| ST after | 15,382,817,804 (15,381,526,604–15,383,786,334) | 7,671,282,195 (7,639,856,531–7,726,845,885) |

Instructions were sensitive enough to detect a consistent reduction (MT ~0.167%, ST ~0.191%; non-overlapping observed ranges), supporting less work, but their process-wide change is too small to establish the magnitude or cause of the elapsed-time improvement alone. Cycle spreads overlap. The next exact comparison warranted is matched MT `generics` before/after on CPUs 2–5 using the retained binaries, Protocol M, separate Criterion homes and the row's 300 s measurement setting, plus alternating five one-body instruction/cycle observations; it exercises the other heavily affected VMT lookup path. The remaining matched profile, regression, memory, cold and correctness work is still required by 2.1.

### Shared-workstation MT generics comparison (2026-11-21)

The pinned `generics` timings also favor the borrowed-key candidate in both adjacent pairs: 3.02% and 1.66% lower mean time. This is consistent with the dispatch direction, with varying effect size. No extra reverse block was needed for direction. Raw logs, Criterion samples, commands, counter CSVs, exits and SHA-256 index are in `target/perf-traces/28b/shared-generics-20261121/`.

The retained MT binaries again matched `row1-after/screen/exe-hashes.txt`; both listed exactly `generics: benchmark` and passed one-body prewarm. The after prewarm built its fixture successfully (zero warnings/errors), before timing. The systemd scope confirmed affinity 2–5 (explicit `taskset`), four Rayon workers, memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and disk-backed ext4 TMPDIR. No host-idle wait or synthetic load was used. Scope peak was 404,172,800 bytes with zero high/max/OOM events. All invocations exited 0. Timings directly used `--bench generics --exact --sample-size 30 --warm-up-time 3 --measurement-time 300`, separate fresh CRITERION_HOME per run, in before/after/after/before order; Criterion collected 60 iterations per run, taking approximately 9.5 minutes each.

| Order | Criterion mean, seconds (95% interval) | Adjacent after minus before |
|---|---:|---:|
| before 1 | 9.562945 (9.529385–9.596320) | |
| after 1 | 9.274516 (9.256970–9.290781) | −0.288428 s (−3.02%) |
| after 2 | 9.266592 (9.245941–9.286056) | −0.156326 s (−1.66%) |
| before 2 | 9.422918 (9.398657–9.447035) | |

Five per-side `perf stat -e instructions:u,cycles:u` one-body `--bench generics --exact --test` processes alternated before/after. All tests succeeded and both counters reported 100.00% coverage in all runs. Counts include setup and teardown; ranges are min–max across five processes.

| Side | instructions:u mean (min–max) | cycles:u mean (min–max) |
|---|---:|---:|
| before | 144,783,762,102 (142,137,123,699–145,685,279,322) | 57,619,404,582 (56,181,348,456–58,363,006,606) |
| after | 144,379,201,115 (142,330,522,859–145,105,139,698) | 56,329,398,701 (55,470,722,253–56,760,864,573) |

The instruction mean fell 0.28%, but its process-to-process ranges overlap substantially, so these counts are not sensitive enough to independently establish a reduction for this workload. Cycle ranges overlap as well. The timing comparison supports an improvement, not a causal decomposition. The matched ST generics lane and the remaining step 2.1 profile, regression, memory, cold and correctness work remain outstanding; the checklist stays unchecked.

### Shared-workstation ST generics comparison (2026-11-21)

The pinned ST `generics` timings favor the candidate in both adjacent pairs, by 2.23% and 2.34%; this agrees with the MT direction. Raw logs, Criterion samples, commands, counter CSVs, exits and SHA-256 index are in `target/perf-traces/28b/shared-generics-st-20261121/`.

The retained ST binaries matched `shared-dispatch-pinned-20261121/st/hashes.txt`; both listed exactly `generics: benchmark` and passed one-body prewarm. The systemd scope confirmed affinity CPU 2 (explicit `taskset`), memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and disk-backed ext4 TMPDIR. No idle wait or synthetic load was used. Scope peak was 338,120,704 bytes with zero high/max/OOM events. All invocations exited 0. Timings directly used `--bench generics --exact --sample-size 30 --warm-up-time 3 --measurement-time 300`, separate fresh CRITERION_HOME per run, in before/after/after/before order; Criterion collected 60 iterations per run.

| Order | Criterion mean, seconds (95% interval) | Adjacent after minus before |
|---|---:|---:|
| before 1 | 8.790839 (8.762876–8.818652) | |
| after 1 | 8.594700 (8.573867–8.614778) | −0.196139 s (−2.23%) |
| after 2 | 8.595217 (8.571981–8.618186) | −0.205703 s (−2.34%) |
| before 2 | 8.800920 (8.781919–8.819354) | |

Five per-side `perf stat -e instructions:u,cycles:u` one-body `--bench generics --exact --test` processes alternated before/after. All tests succeeded and both counters reported 100.00% coverage in all runs. Counts include setup and teardown; ranges are min–max across five processes.

| Side | instructions:u mean (min–max) | cycles:u mean (min–max) |
|---|---:|---:|
| before | 139,476,028,667 (139,130,987,436–139,787,856,136) | 54,117,583,876 (53,698,652,599–54,440,569,227) |
| after | 139,123,081,488 (138,990,565,724–139,385,814,063) | 53,009,295,939 (52,591,590,875–53,374,921,367) |

The instruction mean fell 0.25%, but observed ranges overlap, so these process-wide counts do not independently establish the reduction. Cycle ranges did not overlap. The remaining step 2.1 profile, regression, memory, cold and correctness work is still required; the checklist stays unchecked.

### Shared-workstation MT conditional weak table comparison (2026-11-21)

The matched MT timing intervals overlap; this comparison does not establish a change for `conditional_weak_table_ops`. Raw logs, Criterion samples, commands, counter CSVs and exits are in `target/perf-traces/28b/shared-cwt-20261121/mt/`. The retained binaries matched `row1-after/screen/exe-hashes.txt`, listed the exact case and passed prewarm. The scope used CPUs 2–5, four Rayon workers, memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 397,144,064 bytes with zero high/max/OOM events. Direct timings used 30 samples, 3 s warmup and 160 s requested measurement, with separate Criterion homes and before/after/after/before ordering. Criterion collected 60 iterations per run.

| Order | Mean seconds (95% interval) |
|---|---:|
| before 1 | 4.690676 (4.657520–4.727047) |
| after 1 | 4.665577 (4.635349–4.697587) |
| after 2 | 4.657956 (4.624318–4.704735) |
| before 2 | 4.660767 (4.632633–4.690948) |

Five per-side alternating one-body `perf stat` processes succeeded with instructions and cycles; these include process setup and teardown. Instruction means and ranges were 69,490,994,466 (68,683,103,947–70,041,776,477) before and 70,198,873,670 (68,523,558,720–72,155,911,632) after. Cycle means and ranges were 31,131,973,308 (31,012,377,109–31,318,467,549) before and 31,256,887,568 (30,565,418,350–32,104,369,156) after. Both ranges overlap. This is one target comparison, not a disposition of step 2.1.

### Shared-workstation ST conditional weak table comparison (2026-11-21)

The adjacent ST timing intervals overlap; this comparison does not establish a change for `conditional_weak_table_ops`. Raw logs, Criterion samples, commands, counter CSVs and exits are in `target/perf-traces/28b/shared-cwt-20261121/st/`. The retained binaries matched `shared-dispatch-pinned-20261121/st/hashes.txt`, listed the exact case and passed prewarm. The scope used CPU 2, memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 327,688,192 bytes with zero high/max/OOM events. Direct timings used 30 samples, 3 s warmup and 160 s requested measurement, with separate Criterion homes and before/after/after/before ordering. Criterion collected 60 iterations per run.

| Order | Mean seconds (95% interval) |
|---|---:|
| before 1 | 4.350573 (4.325031–4.377534) |
| after 1 | 4.359507 (4.334474–4.386531) |
| after 2 | 4.393103 (4.364595–4.423480) |
| before 2 | 4.407962 (4.384228–4.432732) |

Five per-side alternating one-body `perf stat` processes succeeded with instructions and cycles; these include process setup and teardown. Instruction means and ranges were 66,344,946,671 (65,918,968,796–67,043,604,489) before and 67,004,637,724 (66,716,891,068–67,271,687,027) after. Cycle means and ranges were 29,021,672,600 (28,819,129,463–29,268,252,543) before and 29,278,492,431 (29,163,541,130–29,372,232,362) after. Both ranges overlap. Step 2.1 remains open pending other measurements, correctness coverage and disposition.

### Shared-workstation LINQ comparison (2026-11-21)

Both adjacent timing pairs favor the candidate in each lane, with effects below 1%; the first MT pair has overlapping intervals. Raw logs, Criterion samples, commands, counter CSVs and exits are in `target/perf-traces/28b/shared-linq-20261121/`. Both retained binaries in each lane matched the same hash lists used by the CWT comparison, listed the exact case and passed prewarm. The MT scope used CPUs 2–5 and four Rayon workers; ST used CPU 2. Both used memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 403,951,616 bytes MT and 337,833,984 bytes ST, with zero high/max/OOM events. Direct timings used 30 samples, 3 s warmup and 20 s requested measurement, separate Criterion homes and before/after/after/before ordering.

| Lane | before 1 | after 1 | after 2 | before 2 |
|---|---:|---:|---:|---:|
| MT mean ms (95% interval) | 518.920 (517.939–519.932) | 517.032 (515.459–518.625) | 515.472 (514.721–516.225) | 518.606 (517.685–519.574) |
| ST mean ms (95% interval) | 493.611 (491.552–495.973) | 488.758 (487.883–489.679) | 487.601 (487.104–488.121) | 489.317 (488.784–489.865) |

Five per-side alternating one-body `perf stat` processes succeeded; counts include setup and teardown. Instruction means and ranges: MT before 16,402,030,550 (16,398,091,588–16,405,714,308), after 16,394,982,819 (16,387,650,201–16,402,125,279); ST before 16,209,174,315 (16,201,404,596–16,215,718,116), after 16,203,805,329 (16,196,048,446–16,211,047,636). Cycle means and ranges: MT before 8,887,432,768 (8,676,920,210–9,009,665,040), after 8,753,362,231 (8,644,937,588–8,949,083,385); ST before 8,350,119,890 (8,340,675,558–8,374,599,902), after 8,316,227,372 (8,307,354,613–8,325,760,758). Instruction ranges overlap in both lanes, as do MT cycle ranges. Step 2.1 remains open.

### Shared-workstation EF InMemory comparison (2026-11-21)

The MT pairs favor the candidate, though the baseline drifted between pairs. ST pairs point in opposite directions and the reverse pair's intervals overlap; ST is inconclusive. Raw logs, samples, scripts, counters and exits are in `target/perf-traces/28b/shared-ef-20261121/mt-retry2/` and `st/`. Initial `mt/` failed candidate prewarm due to generated sources in the fixture's source `obj`; that directory is preserved under `preserved/source-obj`. The first retry was interrupted after finding different before/after fixture DLL hashes. The candidate's differing built output is preserved under `preserved/after-fixture`; the successful comparisons used a copy of the before fixture for both sides. Its DLL SHA-256 was `9ff5ae141f2dfb20f2f9ca9870c48cfe77ac905e0729babfd19044becf5acc3e` on both sides before and after the successful batches. Both binaries in each lane matched the retained hash lists, listed the exact case and passed prewarm.

The MT scope used CPUs 2–5 and four Rayon workers; ST used CPU 2. Both used memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 475,615,232 bytes MT and 487,370,752 bytes ST; no high/max/OOM events. Timings used 30 samples, 3 s warmup and 60 s requested measurement, separate Criterion homes and before/after/after/before ordering; 60 iterations per run.

| Lane | before 1 | after 1 | after 2 | before 2 |
|---|---:|---:|---:|---:|
| MT mean s (95% interval) | 1.879238 (1.873365–1.885289) | 1.828052 (1.825426–1.830791) | 1.823953 (1.821141–1.826719) | 1.836435 (1.832679–1.840134) |
| ST mean s (95% interval) | 1.660414 (1.657353–1.663544) | 1.654337 (1.651478–1.657043) | 1.658588 (1.656104–1.661052) | 1.657383 (1.654818–1.659829) |

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): MT before 31,500,943,818 (31,486,580,642–31,524,344,326), after 31,477,586,429 (31,459,906,629–31,501,678,258); ST before 29,939,518,214 (29,929,954,532–29,947,600,617), after 29,925,781,681 (29,912,240,332–29,936,314,141). Cycles: MT before 16,337,125,015 (16,259,669,790–16,392,055,337), after 16,264,329,909 (16,195,405,890–16,336,390,541); ST before 15,237,398,742 (15,185,898,422–15,292,902,710), after 15,172,851,783 (15,131,648,776–15,214,675,691). All observed ranges overlap. Step 2.1 remains open.

### Fixture identity qualification (2026-11-21)

A subsequent audit found different before/after `SingleFile.dll` hashes in the retained executable-specific fixture directories for dispatch, generics, `conditional_weak_table_ops` and `linq_pipeline`. These DLLs were not independently hashed at capture time, so their exact historical identities cannot be established from the timing records alone. The preceding comparisons for these workloads are provisional and do not by themselves establish matched-fixture acceptance; rebuild differences may be benign, but have not been shown to be. Repeat with a verified identical fixture on both sides or establish equivalence with retained capture-time evidence. The successful EF comparison above used a verified identical fixture. Resource warm initially showed the same mismatch and its first run was interrupted before a comparison; its differing candidate fixture was preserved and the retry uses a byte-identical copy of the retained baseline fixture.

### Shared-workstation resource warm lookup comparison (2026-11-21)

Both MT adjacent means favor the candidate by less than 1%; the first pair's intervals overlap. The ST first pair is noisy and overlaps, while the reverse pair favors the candidate slightly. Raw logs, samples, scripts, counters and exits are in `target/perf-traces/28b/shared-resource-warm-20261121/mt-retry/` and `st/`. The first MT attempt was interrupted after finding unequal fixture hashes; its logs and candidate fixture are preserved. Both successful batches used byte-identical retained fixture DLLs, SHA-256 `f971d06a6bd5f048efa86ba15837dc83c1528f54b5839d2f944f3abc4c95ef15` on both sides before and after; the executables matched the retained hash lists, listed the exact case and passed prewarm.

The MT scope used CPUs 2–5 and four Rayon workers; ST used CPU 2. Both used memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 196,198,400 bytes MT and 235,061,248 bytes ST; no high/max/OOM events. Timings used 30 samples, 3 s warmup and 20 s requested measurement, separate Criterion homes and before/after/after/before ordering.

| Lane | before 1 | after 1 | after 2 | before 2 |
|---|---:|---:|---:|---:|
| MT mean ms (95% interval) | 28.4932 (28.4445–28.5396) | 28.4233 (28.3925–28.4549) | 28.3781 (28.3297–28.4237) | 28.6110 (28.5778–28.6428) |
| ST mean ms (95% interval) | 27.2804 (27.2627–27.2980) | 27.3628 (27.2273–27.5429) | 27.2433 (27.2262–27.2604) | 27.2990 (27.2780–27.3200) |

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): MT before 10,930,721,993 (10,928,549,490–10,932,752,075), after 10,930,881,447 (10,929,143,200–10,933,484,295); ST before 10,888,708,669 (10,886,835,518–10,892,580,495), after 10,886,457,609 (10,883,254,406–10,889,077,601). Cycles: MT before 6,026,917,440 (5,996,613,080–6,063,484,370), after 6,031,423,511 (6,022,395,839–6,041,425,351); ST before 5,902,960,578 (5,888,921,884–5,931,175,535), after 5,889,908,568 (5,871,958,014–5,909,991,594). All observed ranges overlap. Step 2.1 remains open.

### Shared-workstation resource cold load comparison (2026-11-21)

MT timing intervals overlap; ST's first pair favors the candidate but its reverse pair overlaps. Raw logs, samples, scripts, counters and exits are in `target/perf-traces/28b/shared-resource-cold-20261121/`. Both successful batches used byte-identical retained fixture DLLs, SHA-256 `fb93f301a4a068edd8b4c36ee8100c7823726318170427f4f0912833ec80bfed` on both sides before and after; the executables matched the retained hash lists, listed the exact case and passed prewarm. These are the `resource_cold_load` benchmark timings; separate cold-start first-use measurements are still required.

The MT scope used CPUs 2–5 and four Rayon workers; ST used CPU 2. Both used memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 398,856,192 bytes MT and 480,698,368 bytes ST; no high/max/OOM events. Timings used 30 samples, 3 s warmup and 20 s requested measurement, separate Criterion homes and before/after/after/before ordering.

| Lane | before 1 | after 1 | after 2 | before 2 |
|---|---:|---:|---:|---:|
| MT mean ms (95% interval) | 7.2595 (7.2440–7.2751) | 7.2425 (7.2285–7.2562) | 7.2549 (7.2358–7.2733) | 7.2686 (7.2575–7.2798) |
| ST mean ms (95% interval) | 5.6034 (5.5951–5.6124) | 5.5778 (5.5699–5.5856) | 5.5720 (5.5658–5.5782) | 5.5743 (5.5645–5.5853) |

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): MT before 10,240,626,350 (10,237,579,434–10,241,564,251), after 10,240,493,700 (10,237,740,999–10,243,481,575); ST before 10,215,045,448 (10,213,925,619–10,215,949,960), after 10,215,303,778 (10,214,780,482–10,216,039,306). Cycles: MT before 5,714,171,606 (5,677,663,066–5,743,644,601), after 5,715,737,664 (5,688,387,763–5,741,231,903); ST before 5,590,827,691 (5,583,676,462–5,602,339,909), after 5,559,204,734 (5,507,085,098–5,585,110,251). All observed ranges overlap. Step 2.1 remains open.

### Matched-fixture shared-workstation dispatch repeat (2026-11-21)

Both timing pairs favor the candidate in MT and ST. This repeat addresses the fixture identity qualification above: both sides used the same retained DLL, SHA-256 `37c3dbc677af7db1bff1cb183cf6c5d08e5ef0c46942b505ce1ce3f3fe1cdb6f` before and after both batches. The prior candidate fixture is preserved in `target/perf-traces/28b/shared-dispatch-matched-20261121/preserved/after-fixture/`. Raw logs, samples, scripts, counters and exits are in the adjacent `mt/` and `st/` directories. Both executables in each lane matched retained hash lists, listed the exact case and passed prewarm.

The MT scope used CPUs 2–5 and four Rayon workers; ST used CPU 2. Both used memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 306,798,592 bytes MT and 327,671,808 bytes ST; no high/max/OOM events. Timings used 30 samples, 3 s warmup and 15 s requested measurement, separate Criterion homes and before/after/after/before ordering.

| Lane | before 1 | after 1 | after 2 | before 2 |
|---|---:|---:|---:|---:|
| MT mean ms (95% interval) | 387.878 (387.170–388.563) | 382.859 (381.879–383.844) | 377.999 (377.367–378.899) | 393.439 (392.337–394.583) |
| ST mean ms (95% interval) | 365.795 (365.017–366.701) | 357.107 (356.723–357.518) | 355.681 (354.941–356.581) | 365.638 (365.251–366.124) |

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): MT before 15,658,319,526 (15,656,637,965–15,660,379,478), after 15,632,384,227 (15,628,883,200–15,635,962,034); ST before 15,412,808,540 (15,409,234,402–15,414,667,471), after 15,384,184,213 (15,381,260,411–15,387,677,896). The observed instruction ranges do not overlap. Cycles: MT before 7,887,376,701 (7,841,295,440–7,926,434,582), after 7,848,133,929 (7,810,480,185–7,881,743,518); ST before 7,688,034,795 (7,638,887,268–7,734,848,471), after 7,634,984,279 (7,596,540,464–7,657,521,630). Cycle ranges overlap. Remaining workloads, profiles, memory and correctness acceptance are still required.

### Matched-fixture shared-workstation LINQ repeat (2026-11-21)

Both MT timing pairs favor the candidate by under 1%. ST's first pair favors the candidate, while the reverse pair overlaps. This repeat addresses the fixture identity qualification above: both sides used the same retained DLL, SHA-256 `49168f02212246eea8ba30b0753cef8234a80db7d096f48a85d74466b2d82ef2` before and after both batches. The prior candidate fixture is preserved in `target/perf-traces/28b/shared-linq-matched-20261121/preserved/after-fixture/`. Raw logs, samples, scripts, counters and exits are in the adjacent `mt/` and `st/` directories. Both executables in each lane matched retained hash lists, listed the exact case and passed prewarm.

The MT scope used CPUs 2–5 and four Rayon workers; ST used CPU 2. Both used memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Peak scope memory was 306,642,944 bytes MT and 333,594,624 bytes ST; no high/max/OOM events. Timings used 30 samples, 3 s warmup and 20 s requested measurement, separate Criterion homes and before/after/after/before ordering.

| Lane | before 1 | after 1 | after 2 | before 2 |
|---|---:|---:|---:|---:|
| MT mean ms (95% interval) | 514.444 (513.813–515.058) | 510.239 (509.443–511.035) | 509.789 (509.199–510.417) | 514.300 (513.484–515.100) |
| ST mean ms (95% interval) | 484.942 (484.676–485.212) | 483.228 (482.978–483.471) | 483.745 (483.575–483.912) | 483.652 (483.408–483.916) |

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): MT before 16,405,255,909 (16,401,416,761–16,407,714,998), after 16,400,431,786 (16,396,689,904–16,405,698,409); ST before 16,208,061,485 (16,204,755,049–16,215,449,770), after 16,205,455,428 (16,201,468,883–16,208,735,070). Cycles: MT before 8,580,030,302 (8,523,679,200–8,624,499,762), after 8,545,812,672 (8,526,242,694–8,567,458,062); ST before 8,317,536,374 (8,297,229,910–8,336,709,853), after 8,291,955,912 (8,256,257,116–8,319,694,777). All ranges overlap. Step 2.1 remains open.

### Matched-fixture shared-workstation MT generics pair (2026-11-21)

The candidate mean was 2.52% lower in the matched pair: before 9.490636 s (95% interval 9.475896–9.505314), after 9.251348 s (9.220644–9.282157). Both sides used the same retained fixture DLL, SHA-256 `d0a791b9e5c3e5ee190dc7b0053e8b397b26697fd0ad11072b60f95e7d535be1` before and after. The previous candidate fixture is preserved in `target/perf-traces/28b/shared-generics-matched-20261121/preserved/after-fixture/`. Raw timing logs and samples are in `mt/`; counters and their separate scope logs are in `mt-stat/`. Binaries matched the retained hash list, listed the exact case and passed prewarm. Both scopes used CPUs 2–5, four Rayon workers, memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch. Timings used 30 samples, 3 s warmup and 300 s requested measurement with separate Criterion homes; 60 iterations each. After the first pair established a clear direction, the extra `after-2` was interrupted and is excluded; the timing scope did not write its end-of-scope memory record. The counter scope peaked at 300,761,088 bytes with no high/max/OOM events.

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): before 144,480,198,033 (142,363,829,281–145,562,418,254), after 144,350,310,133 (141,918,120,491–145,221,680,287). Cycles: before 57,530,053,225 (56,428,754,686–58,197,303,865), after 56,343,086,891 (55,470,405,477–56,750,640,482). Both observed ranges overlap. This repeat addresses fixture identity for this pair only; step 2.1 remains open.

### Matched-fixture shared-workstation MT CWT pair (2026-11-21)

The timing intervals overlap: before 4.652571 s (95% interval 4.619506–4.692966), after 4.629173 s (4.591816–4.668921). This pair does not establish a change. Both sides used the same retained fixture DLL, SHA-256 `e1d76d0e95d1c48c9d1293dbef598c0f420f93bdf7e468d7641b3bc57aabd227` checked after prewarm and after measurement. The previous candidate fixture is preserved in `target/perf-traces/28b/shared-cwt-matched-20261121/preserved/after-fixture/`; raw logs, samples, script and counters are in the adjacent `mt/` directory. Binaries matched retained hash lists, listed the exact case and passed prewarm. The scope used CPUs 2–5, four Rayon workers, memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch; peak 303,493,120 bytes with no high/max/OOM events. Timings used 30 samples, 3 s warmup and 160 s requested measurement with separate Criterion homes; 60 iterations each.

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): before 69,852,154,216 (68,682,046,091–71,830,649,052), after 70,001,009,093 (69,161,881,682–70,749,679,492). Cycles: before 31,134,215,501 (30,727,381,788–31,888,423,412), after 31,044,530,929 (30,659,930,044–31,480,423,497). Both ranges overlap. Step 2.1 remains open.

### Matched-fixture shared-workstation ST CWT pair (2026-11-21)

The timing intervals overlap: before 4.289610 s (95% interval 4.271861–4.308510), after 4.312111 s (4.286512–4.340334). This pair does not establish a change. Both sides used the same retained fixture DLL, SHA-256 `e1d76d0e95d1c48c9d1293dbef598c0f420f93bdf7e468d7641b3bc57aabd227` checked after prewarm and after measurement. The previous candidate fixture is preserved in `target/perf-traces/28b/shared-cwt-matched-20261121/preserved/after-fixture/`; raw logs, samples, script and counters are in the adjacent `st/` directory. Binaries matched retained hash lists, listed the exact case and passed prewarm. The scope used CPU 2, memory.high 8 GiB, memory.max 10 GiB, nice +10, idle I/O and ext4 scratch; peak 337,821,696 bytes with no high/max/OOM events. Timings used 30 samples, 3 s warmup and 160 s requested measurement with separate Criterion homes; 60 iterations each.

Five per-side alternating one-body `perf stat` processes succeeded, including setup and teardown. Instructions mean (min–max): before 67,282,851,743 (66,717,700,265–68,139,038,626), after 66,785,992,039 (65,971,175,628–68,292,100,753). Cycles: before 29,508,245,607 (29,293,799,337–29,822,962,660), after 29,180,628,501 (28,913,217,904–29,795,481,922). Both ranges overlap. Step 2.1 remains open.

### Matched-fixture MT dispatch profile (2026-11-21)

A fresh isolated pair was built from source snapshots `903de8e1` and `6aaba05d` with the same profiling/frame-pointer settings. Recordings used the current wrapper, 3997 Hz user cycles and frame-pointer callchains, 30 samples, 3 s warmup and 15 s requested measurement; recording and replay were serial in scopes bounded to CPUs 2–5, 8 GiB memory.high and 10 GiB memory.max, nice +10 and idle I/O. Build JSON, executable paths, scripts, record manifests, logs, raw traces, processed stacks and quality reports are in `target/perf-traces/28b/matched-profile-20261121/`. Both sides used the retained dispatch fixture SHA-256 `37c3dbc677af7db1bff1cb183cf6c5d08e5ef0c46942b505ce1ce3f3fe1cdb6f` after prewarm and after capture. An initial prewarm rebuilt the predecessor fixture because the archived source timestamp was newer; its output and log were preserved, and the matching fixture was restored with a fresh timestamp before the successful pair.

Both replays report quality OK: predecessor 122,122 samples, 0 empty, 2 single-frame, 5.7% period-weighted unresolved leaf and 0% foreign; candidate 119,024 samples, 0 empty, 2 single-frame, 6.0% unresolved and 0% foreign. In the physical folded stacks, the period-weighted inclusive share of lines containing `get_vmt_cached` was 2.730% before and 1.357% after; `resolve_virtual_method` was 4.873% and 2.576%. These are inclusive symbol-name aggregates, subject to sampling and inlining, not timing estimates or a causal decomposition. More target profiles and row acceptance remain outstanding.

### Matched process RSS observations (2026-11-21)

One fixed-work `--test` process per side was measured with `getrusage(RUSAGE_CHILDREN).ru_maxrss` from a fresh Python parent, including setup and teardown. MT was pinned to CPUs 2–5 with four Rayon workers and ST to CPU 2, in a scope with 8 GiB memory.high, 10 GiB memory.max, nice +10 and idle I/O. Fixture DLLs were checked byte-identical before the batch. Raw logs, scripts and fixture hashes are in `target/perf-traces/28b/matched-rss-20261121/`; KiB below is Linux peak RSS for the child, separate from cgroup peak and cache-specific memory.

| Workload | MT before / after KiB | ST before / after KiB |
|---|---:|---:|
| dispatch | 300,324 / 287,968 | 305,372 / 298,476 |
| generics | 296,952 / 288,360 | 310,852 / 318,760 |
| conditional_weak_table_ops | 294,756 / 295,288 | 313,768 / 305,300 |
| linq_pipeline | 290,864 / 293,828 | 306,148 / 317,368 |
| ef_inmemory | 439,088 / 445,620 | 451,564 / 459,992 |
| resource_warm_lookup | 188,940 / 187,900 | 220,352 / 204,008 |
| resource_cold_load | 287,940 / 282,104 | 284,288 / 303,356 |

The apparent increases were followed by five alternating before/after repetitions in `repeats/`, reported as mean (min–max), KiB: MT EF before 439,038 (434,840–443,708), after 444,463 (437,964–447,252); ST generics before 301,861 (291,396–308,232), after 306,360 (294,452–317,096); ST LINQ before 314,966 (300,676–325,392), after 315,722 (302,608–326,952); ST EF before 454,278 (445,824–468,116), after 449,417 (440,076–456,820); ST resource cold before 302,078 (294,056–320,516), after 294,653 (289,088–298,720). All repeat ranges overlap, so these observations do not establish an increase. Cache footprint and cold-start memory remain to be measured.

### Instrumented dispatch cache footprint (2026-11-21)

Using `bench-instrumentation` profiling builds from the isolated `903de8e1` and `6aaba05d` snapshots, one exact `dispatch --test` run per side used the same fixture SHA-256 `37c3dbc677af7db1bff1cb183cf6c5d08e5ef0c46942b505ce1ce3f3fe1cdb6f` and a bounded CPUs 2–5 scope. Build JSON, executable paths, logs and full metric snapshots are in `target/perf-traces/28b/matched-cache-20261121/`. Each side recorded 199,997 VMT hits, 3 misses, 3 entries, estimated VMT cache memory 816 bytes and estimated total cache memory 3,019 bytes. Instrumented logical VMT key-component clones fell from 600,018 to 18. These are cache estimates and instrumented counts, not allocator-resident bytes or timing results; other workload cache snapshots and acceptance remain outstanding.

### Other instrumented cache footprints (2026-11-21)

The same instrumented MT builds and bounded scope were used for one exact fixed-work run per side on each supported case below. Fixture hashes were checked against the retained baseline before and after each run. Full metric snapshots, executable/build records and logs are in `target/perf-traces/28b/matched-cache-20261121/`. Values are VMT entry count / estimated VMT bytes / estimated total cache bytes / logical VMT key-component clones; they are estimates and counters, not allocator-resident bytes or timing evidence.

| Case | Before | After |
|---|---:|---:|
| generics | 2 / 544 / 4,270 / 7,560,006 | 2 / 544 / 4,270 / 6 |
| conditional_weak_table_ops | 7 / 1,904 / 6,807 / 480,390 | 7 / 1,904 / 6,807 / 480,390 |
| linq_pipeline | 55 / 14,960 / 48,488 / 289,242 | 55 / 14,960 / 48,488 / 147,492 |
| ef_inmemory | 5,620 / 1,528,640 / 4,621,426 / 801,585 | 5,625 / 1,530,000 / 4,626,528 / 275,172 |
| resource_cold_load | 74 / 20,128 / 91,120 / 2,667 | 74 / 20,128 / 91,120 / 1,947 |

Five further alternating EF runs produced each of the two footprint values on both sides: before 5,625 entries twice and 5,620 three times, after 5,625 once and 5,620 four times. Thus the initial small difference is within observed run-to-run variation. The instrumented CWT clone count did not change in this run; no explanation is inferred from that counter alone. `resource_warm_lookup` does not publish this snapshot through its distinct runner. ST cache snapshots and cold-start memory were subsequently captured below.

### Short matched end-to-end regression screens (2026-11-21)

All 18 other end-to-end cases were run MT and ST in a bounded scope, with identical fixtures checked before and after each pair. MT used CPUs 2–5 and four Rayon workers; ST used CPU 2. Each version used a separate Criterion home, 10 samples, 1 s warmup and 5 s requested measurement, before then after. Raw samples, executable and fixture hashes, selection/prewarm logs and commands are in `target/perf-traces/28b/matched-regressions-20261121/`. Ten timing runs warned the requested duration was too short, but collected their samples; the results are screening evidence only. Positive non-overlapping cases are being extended; none is accepted as a regression from this screen alone.

| Lane | Case | After minus before mean | 95% intervals |
|---|---|---:|---|
| MT | alloc_throughput | -0.30% | overlap |
| MT | arithmetic | +1.75% | do not overlap |
| MT | async_await | -1.27% | do not overlap |
| MT | exception_messages | -0.28% | overlap |
| MT | gc | +0.43% | overlap |
| MT | gc_cross_arena | -0.03% | overlap |
| MT | gc_handle_ops | -0.50% | overlap |
| MT | heap_access | +0.48% | do not overlap |
| MT | json | -0.85% | do not overlap |
| MT | json_dom | -0.52% | overlap |
| MT | memory | -0.60% | do not overlap |
| MT | reflection | -1.91% | do not overlap |
| MT | span | +0.37% | overlap |
| MT | span_equality | +0.04% | overlap |
| MT | stack | -0.09% | overlap |
| MT | string | +6.04% | do not overlap |
| MT | unsafe_buffer | +2.80% | do not overlap |
| MT | weak_reference_get | -0.88% | do not overlap |
| ST | alloc_throughput | +0.93% | overlap |
| ST | arithmetic | +0.88% | do not overlap |
| ST | async_await | -0.64% | do not overlap |
| ST | exception_messages | +1.46% | do not overlap |
| ST | gc | -0.62% | do not overlap |
| ST | gc_cross_arena | +0.42% | overlap |
| ST | gc_handle_ops | -1.62% | do not overlap |
| ST | heap_access | -0.15% | overlap |
| ST | json | +0.20% | overlap |
| ST | json_dom | -1.13% | do not overlap |
| ST | memory | +0.72% | overlap |
| ST | reflection | -2.36% | do not overlap |
| ST | span | +0.75% | do not overlap |
| ST | span_equality | +0.21% | overlap |
| ST | stack | +1.33% | do not overlap |
| ST | string | -1.84% | do not overlap |
| ST | unsafe_buffer | -0.82% | overlap |
| ST | weak_reference_get | -1.39% | do not overlap |

### Extended flagged regression comparisons (2026-11-21)

Each screen with a positive mean and non-overlapping intervals was repeated using 30 samples, 3 s warmup and 20 s requested measurement, in before/after/after/before order with separate Criterion homes. MT used CPUs 2–5 and ST CPU 2 inside the same 8 GiB high / 10 GiB max, nice +10, idle I/O scope. Matched fixture hashes, logs and samples are in `target/perf-traces/28b/matched-regressions-20261121/extended/`. Values are mean milliseconds (95% intervals); these comparisons do not alone identify cause. The material MT string and smaller arithmetic increases remain under investigation.

| Lane / case | Before 1 | After 1 | After 2 | Before 2 |
|---|---:|---:|---:|---:|
| MT arithmetic | 235.760 (234.702–236.774) | 238.248 (237.435–239.031) | 244.737 (243.438–245.951) | 234.451 (233.243–235.684) |
| MT heap_access | 443.879 (443.098–444.699) | 440.629 (439.855–441.448) | 440.332 (439.549–441.173) | 438.698 (438.120–439.316) |
| MT string | 341.093 (339.114–343.305) | 360.257 (359.093–361.223) | 362.427 (361.098–363.951) | 339.914 (338.078–341.817) |
| MT unsafe_buffer | 293.051 (291.903–294.243) | 296.631 (295.990–297.286) | 293.933 (293.394–294.435) | 293.718 (293.000–294.451) |
| ST arithmetic | 227.965 (227.674–228.291) | 229.322 (229.020–229.612) | 229.653 (228.947–230.349) | 227.457 (227.073–227.901) |
| ST exception_messages | 32.994 (32.922–33.071) | 33.102 (32.987–33.222) | 32.949 (32.885–33.013) | 33.623 (33.487–33.761) |
| ST span | 154.024 (153.699–154.400) | 154.247 (154.013–154.506) | 153.982 (153.738–154.240) | 153.346 (153.101–153.602) |
| ST stack | 474.968 (474.302–475.616) | 478.957 (477.790–480.180) | 477.181 (476.389–477.971) | 474.198 (473.187–475.225) |

### Independent-build investigation of arithmetic and string (2026-11-21)

To investigate the retained-build screen, fresh profiling builds from snapshots `903de8e1` and `6aaba05d` were run MT with matching fixtures in a bounded CPUs 2–5 scope. Each case used 30 samples, 3 s warmup and 20 s requested measurement, before/after/after/before with separate Criterion homes, then five alternating one-body instruction and cycle counts. Fixture hashes, executable hashes, build records, logs and samples are in `target/perf-traces/28b/independent-regression-20261121/` and `matched-profile-20261121/`.

| Case | Before 1 | After 1 | After 2 | Before 2 |
|---|---:|---:|---:|---:|
| arithmetic mean ms (95% interval) | 240.218 (239.000–241.403) | 234.694 (233.786–235.614) | 236.679 (235.627–237.768) | 240.028 (238.767–241.330) |
| string mean ms (95% interval) | 338.614 (336.828–340.328) | 360.636 (359.984–361.174) | 360.267 (359.598–361.005) | 341.643 (340.258–343.131) |

Arithmetic reversed direction relative to the retained executables, so that timing result depends on the build or run conditions. String remained 5.4–6.5% slower in both independent pairs, corroborating the approximately 6% retained-build regression. String instructions mean (min–max) were 19,626,822,378 (19,624,725,443–19,628,544,548) before and 19,625,924,770 (19,623,209,960–19,628,502,109) after; cycles were 7,810,562,385 (7,766,654,954–7,850,125,360) before and 7,917,882,208 (7,863,555,453–7,956,820,221) after. Instruction ranges overlap; cycle ranges do not. No cause has been established. This material regression is not accepted, so the borrowed-key candidate does not meet row 1's keep criterion despite its dispatch/generics gains.

### Matched cold-start comparison (2026-11-21)

Fresh isolated `cold_start` profiling binaries from `903de8e1` and `6aaba05d` used matching arithmetic and JSON fixture DLLs. Each measured iteration started a fresh worker, including process startup, loader creation, execution and teardown. The default MT scope used CPUs 2–5, four Rayon workers, 8 GiB memory.high, 10 GiB memory.max, nice +10 and idle I/O. Each pair used 20 Criterion samples, 3 s warmup and 20 s requested measurement, followed by five alternating one-body instruction observations and a separate Linux child peak-RSS observation. Build JSON, exact selection, fixture/executable hashes, samples, counters, RSS logs and scripts are in `target/perf-traces/28b/matched-cold-20261121/`. Child RSS is the maximum observed child/descendant peak, not total scope memory.

| Case | Before mean ms (95% interval) | After mean ms (95% interval) | Instructions before / after mean | RSS before / after KiB |
|---|---:|---:|---:|---:|
| arithmetic lazy | 281.607 (281.016–282.169) | 280.467 (279.942–281.008) | 6,337,914,024 / 6,338,111,143 | 156,728 / 162,292 |
| arithmetic eager | 305.364 (304.617–306.151) | 306.837 (306.035–307.653) | 6,735,456,646 / 6,735,766,679 | 202,824 / 202,744 |
| JSON lazy | 220.543 (220.094–221.015) | 221.189 (220.854–221.510) | 3,847,081,686 / 3,847,952,217 | 159,572 / 157,268 |
| JSON eager | 245.502 (245.225–245.767) | 246.895 (246.402–247.408) | 4,243,766,084 / 4,242,092,836 | 202,708 / 202,608 |

The slightly higher eager results were repeated in before/after/after/before order with the same settings and fixtures, under `repeat/`. Arithmetic means and intervals were 311.065 (308.667–313.822), 309.418 (307.859–311.133), 310.037 (308.577–311.541), 308.183 (307.051–309.496) ms; JSON were 246.489 (245.992–247.009), 246.700 (246.073–247.318), 247.206 (246.816–247.591), 246.333 (245.975–246.676) ms. These show mixed or small effects, not a clear large cold-start regression. Cache-specific first-use footprint was not separately captured.

### Single-threaded instrumented cache footprints (2026-11-21)

The isolated predecessor and candidate were built with `--no-default-features --features bench-instrumentation` and run on CPU 2 in a bounded scope. Matching fixtures were checked before and after each exact one-body run. Build JSON, executable identities, snapshots and logs are in `target/perf-traces/28b/matched-cache-20261121/st/` (build JSON in its parent). Values are VMT entries / estimated VMT bytes / estimated total cache bytes / logical VMT key-component clones.

| Case | Before | After |
|---|---:|---:|
| dispatch | 3 / 816 / 3,019 / 600,018 | 3 / 816 / 3,019 / 18 |
| generics | 2 / 544 / 3,966 / 7,560,006 | 2 / 544 / 3,966 / 6 |
| conditional_weak_table_ops | 7 / 1,904 / 6,807 / 480,390 | 7 / 1,904 / 6,807 / 480,390 |
| linq_pipeline | 55 / 14,960 / 47,048 / 289,239 | 55 / 14,960 / 47,048 / 147,489 |
| ef_inmemory | 5,856 / 1,592,832 / 4,156,128 / 793,449 | 5,856 / 1,592,832 / 4,156,128 / 279,039 |
| resource_cold_load | 74 / 20,128 / 89,480 / 2,664 | 74 / 20,128 / 89,480 / 1,944 |

These values are estimates and logical counters rather than allocator-resident bytes. The distinct warm-resource runner does not publish this snapshot. The candidate has been reverted due to the separate reproduced string regression.

### Revert and dispatch correctness coverage (2026-11-21)

The borrowed VMT-key implementation was reverted to the `903de8e1` runtime path because the matched string regression was not accepted. Exact key-component miss/hit and post-loader/cache descriptor-lifetime tests remain. A validation-only, explicitly enabled (`DOTNET_VMT_DISPATCH_SHADOW=1` with `validation-all`) shadow check bypasses VMT cache reads and writes for a second resolution, then compares both the resolved method and the final lookup after receiver merging and rebinding. It counts completed cache-hit comparisons so the repeated-call fixture can assert the path ran. The fixture covers generic method arguments, interface variance, constrained value/reference calls, default interfaces and closed/multicast delegates; existing open-delegate, constrained-tail, interface and static-constrained fixtures were also run. A dedicated facade fixture verifies that its `IEnumerable<T>` reference names `System.Runtime`, that the facade forwards that type to CoreLib, and that a cached dispatch comparison runs. The shadow does not disable unrelated resolver caches.

The focused key tests passed default, ST and validation-all. The shadow fixture passed with `validation-all` in default and ST; the separate static-constrained cache test passed. VM unit suites passed default, ST and validation-all, and resolver/type suites passed. Affected default validation-all clippy, formatting and diff checks passed. This evidence does not claim every fixture independently produced a VMT shadow hit: the dedicated repeated-call and facade fixtures each assert at least one completed hit comparison.

### Instrumented cold first-use cache footprints (2026-11-21)

For diagnostic cache measurement only, the same small patch was applied to both isolated source snapshots to emit `get_runtime_metrics_snapshot()` after a fresh `cold_run`; the patch, original source, build JSON, executable paths, exact worker commands, fixture hashes and JSON snapshots are in `target/perf-traces/28b/matched-cold-cache-20261121/`. The builds used `bench-instrumentation`, identical frame-pointer settings and a bounded CPUs 2–5 scope. Each side ran a fresh worker using `/usr/share/dotnet/shared/Microsoft.NETCore.App/10.0.14`, a byte-identical fixture and the stated read mode; this diagnostic is not timing evidence.

| Case | Before VMT entries / VMT bytes / total cache bytes | After VMT entries / VMT bytes / total cache bytes |
|---|---:|---:|
| arithmetic lazy | 0 / 0 / 152 | 0 / 0 / 152 |
| arithmetic eager | 0 / 0 / 152 | 0 / 0 / 152 |
| JSON lazy | 2 / 544 / 1,201 | 2 / 544 / 1,201 |
| JSON eager | 2 / 544 / 1,201 | 2 / 544 / 1,201 |

These are cache-size estimates at execution completion and do not measure allocator-resident memory or transient cache high-water. JSON recorded 359,100 logical VMT key-component clones on each side; no inference about its path is made from that counter alone.

### Row 1 disposition (2026-11-21)

The borrowed-key candidate is refuted and reverted: matched dispatch and generics timings improved, but MT string was about 6% slower in retained and independent build pairs, with no accepted regression. Exact-key and arena-lifetime coverage and validation-only real-boundary cache equivalence remain. Warm-resource cache snapshots are unavailable from its distinct runner; cold cache bytes are completion estimates, not transient allocator peaks. The candidate string slowdown remains unexplained and is not attributed to a specific mechanism. The final runtime uses the predecessor VMT lookup; the validation-only shadow is enabled explicitly and does not alter normal builds.

## Evaluation-stack baseline investigation

Fresh, not-yet-paired captures are retained under
[`target/perf-traces/28b/row2-before/`](../../../target/perf-traces/28b/row2-before/).
They are not a disposition or evidence of improvement. The Cargo JSON-selected default and ST
binaries, hashes, full/exact lists, fixture identities, trace/quality logs, unprofiled Criterion
estimates, instructions and fixed-work RSS are retained there. Runs used four Rayon workers,
frame pointers, disk-backed scratch, an 8/10 GiB high/max scoped lane configured for CPUs 2–5 (ST explicitly pinned to 2),
idle I/O and nice +10, with host-idle checks after prewarm. A primitive smoke passed quality
with 100,320 samples and 0.1% unresolved-leaf cycles, and unprofiled mean **17.249 ns** (95% CI
**17.102–17.393 ns**); five setup-inclusive fixed-work processes averaged **7,300,506** user
instructions (±0.17%), with **13,724 KiB** fixed-work child peak RSS. The `--test` count is
not an isolated warm loop. A warning-bearing ST memory N=10 attempt is retained but excluded;
its N=13 retry must be matched on the candidate. The four named end-to-end before triplets
also passed quality and warning checks. Unprofiled Criterion **means**, with 95% CIs in ms:

| Case | Default MT | ST |
|---|---:|---:|
| arithmetic | 234.686 (233.136–236.323) | 227.605 (226.942–228.441) |
| stack | 479.614 (478.331–481.006) | 473.390 (472.527–474.288) |
| span | 165.758 (165.456–166.050) | 155.776 (155.155–156.580) |
| memory | 352.423 (351.633–353.202) | 338.800 (338.238–339.378) |

All six fresh-process cold before triplets completed, as did the 21 other end-to-end before
timings in each feature mode. The baseline audit verified the selected executable hashes, exact
selectors, profile quality and retained fixture identities. Separate one-body instrumented cache estimates were 152, 456, 1,020 and 1,222 bytes for
arithmetic, stack, span and memory respectively in both modes. These are snapshot key/value
pointer-storage estimates, not RSS or deep cache allocations. The first
load-dominated lazy attempt at N=10 warned about sample duration; the N=15 attempt had 47.4%
unresolved leaf cycles because its system debug symbols were not resolved and was stopped during
postprocessing. Both attempts are retained and excluded. The recording helper forces an empty
`DEBUGINFOD_URLS` for offline verification, but this host's `debuginfod-find` fails even for an
existing local entry with an empty URL list. A further interrupted attempt established that a
writable cache alone did not fix this. A new run uses a local offline cache-lookup wrapper and a
copy of the existing cache; its quality and matched duration still need verification. The wrapper
returns only an existing build-ID-keyed debug file; the recording helper still verifies build IDs
and hashes and retains symbol copies. `readelf` and SHA-256 independently checked the libc and
loader cache entries, and a nonexistent-ID lookup failed. The wrapper and cache are indexed with
the raw captures; they do not alter quality thresholds or benchmark execution. The first four cold profiles passed the original quality
check but had 9.9–18.9% unresolved leaves; retained recaptures with matching symbols achieved
0.0% unresolved leaves in all six cases. Cold unprofiled means (95% CI, ms) were arithmetic
lazy 283.347 (282.491–284.168), eager 308.686 (307.828–309.492); JSON lazy 224.638
(223.841–225.507), eager 250.276 (249.512–251.113); load-dominated lazy 48.729
(48.546–48.924), eager 65.124 (64.620–65.703). Each iteration includes a fresh worker process;
OS file caches were warmed, so these do not measure cold disk I/O. Requested S=30, effective
S=20; N=10 seconds except load-dominated N=15. Separate monitored repeated runs sampled peak combined benchmark-process RSS of
265.6–363.5 MiB across the six cold cases and 281.2–299.8 MiB for MT/ST arithmetic and stack;
these are sampled, include parent/child processes where applicable, and do not prove a growth
bound. The logs also retain cgroup observations, including file cache.

The fresh primitive executable's generated code branches on the tracer sender before loading
frame depth on both push and pop. Thus source-level lazy indentation is not itself evidence of a
disabled-tracing saving in this binary. The frame-height underflow check and the physical-vector
check protect different invariants; neither may be removed. The investigation continued with a candidate on the shared physical-pop path.

The candidate maps the checked physical `Vec::pop` directly to the context's error instead of
constructing and immediately unpacking an intermediate `Result`. Fresh MT profiling-build
assembly retained in the before/after directories shows the generated primitive's successful
physical-pop path no longer has the prior `Result`-tag comparison at `e9cc1`; the vector-length
branch remains. The out-of-line interpreter `pop_safe` similarly retains the frame and vector
checks while the prior `3c4493` tag comparison is absent. These are observations for these exact
binaries, not a speedup claim. The following measurements evaluate that candidate with the direct underflow and malformed-IL regressions.

### Candidate validation and paired recaptures

The before and candidate executable hashes were reverified and their fixture DLL digests
matched by relative path. The baseline fixture source hashes also passed. The paired timing
queue uses the same bounded CPU and memory lane and runs without an idle-host gate under
the current Protocol M. Raw Criterion samples, timers, commands, exact case selectors,
prewarm results and executable hashes are retained in the candidate evidence directory.

The candidate passed 287 ST, 444 default MT and 444 MT `validation-all` VM and VM-data
library tests. The CLI `validation-all` selection passed 71 tests per mode, including the
generated malformed-IL assembly and the enabled/disabled trace-order test. Clippy passed
for VM and VM-data in ST and MT `validation-all`. Focused Miri passed the frame allocation,
frame-home and stack owner-retention selections in both modes, plus the value owner-retention,
heap and strict-core selections. The MT value owner-retention lane reports one existing
ignored control. All four reviewed pointer-control batches passed in each mode.

Pinned paired Criterion means and 95% confidence intervals are in milliseconds for the
end-to-end cases and nanoseconds for the primitive. MT used CPUs 2–5 and ST used CPU 2.

| Case | Before | Candidate | Change |
|---|---:|---:|---:|
| MT arithmetic | 236.782 (235.720–237.844) | 208.719 (207.876–209.549) | -11.85% |
| ST arithmetic | 230.231 (229.919–230.568) | 190.930 (190.531–191.380) | -17.07% |
| MT stack | 481.433 (480.665–482.272) | 451.593 (449.840–453.435) | -6.20% |
| ST stack | 479.405 (476.031–484.370) | 438.331 (437.097–439.604) | -8.57% |
| MT span | 168.304 (168.009–168.662) | 150.220 (149.884–150.551) | -10.74% |
| ST span | 155.292 (154.936–155.690) | 136.861 (136.449–137.336) | -11.87% |
| MT memory | 356.538 (355.681–357.547) | 320.103 (319.359–320.866) | -10.22% |
| ST memory | 338.296 (337.159–339.431) | 294.358 (293.715–295.052) | -12.99% |
| MT push/pop primitive | 16.675 (16.632–16.728) | 15.149 (15.040–15.261) | -9.15% |

All nine warm pairs have non-overlapping intervals favoring the candidate.

Pinned paired cold Criterion means and 95% confidence intervals are in milliseconds.
Each iteration starts a fresh worker with warmed OS file caches.

| Case | Before | Candidate | Change |
|---|---:|---:|---:|
| arithmetic lazy | 284.147 (282.778–285.627) | 254.443 (252.209–257.026) | -10.45% |
| arithmetic eager | 311.570 (310.165–312.895) | 286.212 (282.625–290.322) | -8.14% |
| json lazy | 227.043 (225.691–228.435) | 219.331 (218.489–220.237) | -3.40% |
| json eager | 252.091 (251.185–252.928) | 244.528 (242.916–246.268) | -3.00% |
| load_dominated lazy | 49.899 (49.471–50.278) | 48.510 (47.988–49.203) | -2.78% |
| load_dominated eager | 64.916 (64.263–65.623) | 66.281 (65.923–66.642) | +2.10% |

Arithmetic and JSON favor the candidate in both modes. The load-dominated lazy case
also favors the candidate. The load-dominated eager pair measured a 2.10% slowdown,
with a longer reverse-order repeat reported below. The original N=15 eager attempts were
excluded after a terminal interruption and a duration warning. The valid pinned eager
pair uses N=20 on both sides. A bounded user service resumed the work after the disconnect.

The resumed service exposed a placement issue. The manager reported `AllowedCPUs=2-5`,
but live MT processes reported `Cpus_allowed_list: 0-23`, and the service cgroup lacked
`cpuset.cpus.effective`. The affected MT timing and partial regression artifacts were
retained separately. The fresh run adds systemd `CPUAffinity=2-5` and verifies the process
affinity before invoking the benchmarks. The ST warm timings remain in the paired set
because their processes inherited explicit `taskset -c 2`. The earlier MT profile and
counter captures have no process-level affinity witness and are contextual.

The 42 additional end-to-end comparisons used short, pinned A/B screens with 10 samples
per side and matching fixtures. The MT screen had 18 faster, two overlapping and one
slower pair by 95% interval separation. The ST screen had 17 faster, three overlapping
and one slower pair. Warning-bearing durations were excluded and retried on both sides.
The raw samples and all means are under `row2-after/pairs-regressions/` and
`row2-after/paired-means.txt`. The slower screen pairs were MT string at 338.246
(336.189–339.618) → 346.463 (345.263–347.721) ms and ST async/await at 34.953
(34.913–34.997) → 35.563 (35.305–35.833) ms. Both were repeated with a longer measurement window and candidate-first order.

| Repeat | Before mean and 95% CI, ms | Candidate mean and 95% CI, ms | Change |
|---|---:|---:|---:|
| MT eager load-dominated startup | 66.679 (66.237–67.183) | 66.467 (66.069–66.771) | −0.32% |
| MT string | 343.571 (341.754–345.674) | 351.230 (350.000–352.614) | +2.23% |
| ST async/await | 35.370 (35.251–35.504) | 35.230 (35.195–35.266) | −0.40% |

Only the MT string slowdown reproduced with disjoint intervals, in the opposite
run order. Its cause is unresolved. The candidate fails the regression gate despite
the warm wins. The cold and ST async/await repeat intervals overlapped. The two live consumers are the focus of the follow-up
attribution captures for the rejected change.

The 15 paired resource captures are indexed in
`row2-after/pinned-resource-summary.txt`. Five setup-inclusive fixed-work runs per
side reduced user instructions by 0.88–1.69% across the eight warm end-to-end cases.
MT arithmetic went from 14,921,045,499 to 14,697,244,780. The primitive went from
7,186,812 to 7,202,613 (+0.22%) in the process-wide `--test` counter, which includes
setup and only one benchmark body. That count cannot explain the warm-loop speedup.

One-body child peak RSS moved in both directions. The largest observed rise was ST
stack at 292,064 → 311,152 KiB, and ST span rose from 292,572 to 309,280 KiB. ST
arithmetic fell from 320,888 to 306,372 KiB. Cold one-body RSS moved by at most
1,320 KiB in either direction. These one-body high-water observations measure process RSS separately from cgroup memory.

The instrumented cache snapshots matched by cache and total in both modes. Arithmetic,
stack, span and memory measured 152, 456, 1,020 and 1,222 bytes respectively. These are
key/value pointer-storage estimates. Candidate attribution captures for the shared
interpreter and primitive paths passed physical and inline quality checks at 3,997 Hz.
MT arithmetic had 66,716 samples and the default push/pop primitive had 97,359. Both
reported 0.0% period-weighted unresolved leaves and foreign-process cycles.
The exact VM frame/physical-underflow regression passed under Miri in both modes.

### Row 2 disposition

The physical-pop candidate is refuted by the reproducible MT string regression.
It improved all eight named warm end-to-end cases by 6.20–17.07% and the default
primitive by 9.15%. MT string slowed 2.43% in the screen and 2.23% in the
candidate-first repeat, with separated 95% intervals in both runs. The runtime
change was reverted. The VM underflow and frame-accounting test, malformed-IL
CLI test, and enabled/disabled tracing fixture remain.

The raw before and candidate executables and fixture identities passed a final hash
audit. The correctness evidence includes the candidate native suites, CLI
`validation-all` selections, owner-retention and frame Miri, and all 45 reviewed
pointer controls in each mode.
After the revert, 287 ST, 444 default MT and 444 MT `validation-all` VM/VM-data
library tests passed. The three targeted CLI regression selections passed in MT and
ST under `validation-all`. Clippy, formatting, doc-drift and diff checks passed.
The completed checklist records the rejection of this specific optimization.
## Row 3 kickoff

The fresh baseline starts from `89526a47449d9517111827d87dcd68c116f28c9b`, after the row 1 and row 2 reverts. The bounded build and first dispatch measurements were launched from `target/perf-traces/28b/row3-before/start.sh`. That directory holds the launch log and will hold Cargo JSON, executable hashes, exact selectors, fixture hashes, Criterion data, five fixed-work instruction repeats and child peak RSS. The launch verified affinity to CPUs 2–5, with ST dispatch pinned to CPU 2. The remaining baseline matrix and allocation attribution are pending.

The first construction to investigate is the empty method-argument slice created by `GenericLookup::from_type_arc`. The resolver calls `ConcreteType::make_lookup` when resolving a generic method reference's declaring type and when visiting interface candidates. On the generic-type TLS cache hit path, the cache returns the existing type-argument slice. The constructor still allocates an empty method-argument Arc and computes the lookup hash. The generic method reference path then extracts only the type arguments. This is a source-level trace. Live attribution and a matched comparison are still required before deciding whether to retain a change.

Initial dispatch measurements completed on both lanes. The MT mean was 390.387 ms (95% CI 389.673–391.080 ms), with 15,660,521,361 fixed-work instructions (five runs, ±0.01%) and 296,648 KiB child peak RSS. The ST mean was 366.605 ms (95% CI 365.835–367.477 ms), with 15,413,945,597 instructions (five runs, ±0.00%) and 318,264 KiB child peak RSS. The remaining warm, cold, metadata, and regression timings are running under `row3-before/remaining.sh`. The fresh profile under `profile-generics.sh` waits for the timing batch's exit marker.

The retained historical MT generics trace (`row1-before/generics-mt-hooked/stacks.folded`) attributes 0.68% of the recorded period to allocator frames on the chain from the interpreter's virtual-call handler through `find_generic_method`, `make_lookup`, and `from_type_arc` to `Arc::new`. This is historical evidence for selecting the candidate. The queued `row3-after/run.sh` checks for the construction in the current profile before applying `row3-before/candidate.patch`. The candidate passes the cached type-argument slice to the resolver directly, preserving the existing bounded cache and the structural key and hash for the actual callee lookup. The runner records test progress, fixture hash equivalence, alternating matched measurements, and its exit status without desktop notifications. A performance disposition remains pending.

### Row 3 disposition

The temporary lookup candidate is refuted and reverted. The fresh MT generics
profile traced the empty method-argument Arc allocation to
`find_generic_method → ConcreteType::make_lookup → GenericLookup::from_type_arc → Arc::new`.
The candidate passed the cached type-argument Arc directly to the resolver and
still built the callee's structural lookup. It reused the existing bounded TLS
cache. The baseline includes the row 1 and row 2 reverts, so the differences below
are from this candidate alone.

In matched 3,997 Hz MT generics captures, the temporary construction's inclusive
period share under `find_generic_method` fell from 0.792% to zero. Resolver leaf shares
for allocator, hashing and ownership moved from 0.091% to 0.097%, 0.892% to
0.750% and 5.052% to 5.235% respectively. Across the whole trace those leaf shares
moved from 0.258% to 0.279%, 3.032% to 2.921% and 34.936% to 35.554%.
These are symbol-matched sample shares. The before and candidate traces passed
physical and inline quality checks, with 11.8% and 10.5% unresolved leaves by
period and 0.0% foreign-process period on both sides. MT generics fixed-work
user instructions fell from 145,373,217,324 to 143,464,376,736 across five runs
per side, and one-body child peak RSS went from 297,520 to 294,832 KiB.

The matched matrix includes all 25 end-to-end cases in each lane, six default MT
cold-start cases and four default MT metadata-loading cases. MT ran on CPUs 2–5
and ST on CPU 2. Fixture DLL hashes matched. Times are Criterion means in ms
with 95% confidence intervals.

| Case | Before | Candidate | Change |
|---|---:|---:|---:|
| MT generics | 9393.412 (9371.057–9413.937) | 9315.737 (9295.126–9336.289) | −0.83% |
| ST generics | 8650.854 (8624.884–8675.142) | 8610.488 (8583.837–8635.660) | −0.47% |
| MT conditional weak tables | 4600.441 (4563.861–4649.130) | 4601.448 (4576.175–4629.850) | +0.02% |
| ST conditional weak tables | 4341.873 (4320.917–4362.480) | 3982.611 (3831.658–4124.370) | −8.27% |
| MT dispatch | 388.524 (387.792–389.269) | 394.208 (393.409–395.111) | +1.46% |
| ST dispatch | 368.795 (368.019–369.728) | 363.002 (362.244–363.942) | −1.57% |
| MT LINQ | 509.296 (508.751–509.863) | 508.295 (507.867–508.738) | −0.20% |
| ST LINQ | 486.637 (486.297–486.972) | 483.768 (483.526–484.008) | −0.59% |
| MT EF in-memory | 1801.830 (1798.368–1805.278) | 1805.933 (1802.640–1809.146) | +0.23% |
| ST EF in-memory | 1636.182 (1633.650–1638.691) | 1625.986 (1622.904–1629.066) | −0.62% |
| Cold arithmetic lazy | 278.898 (277.830–279.986) | 277.664 (276.687–278.664) | −0.44% |
| Cold arithmetic eager | 303.419 (302.553–304.400) | 302.204 (301.288–303.200) | −0.40% |
| Cold JSON lazy | 219.461 (218.994–219.938) | 215.315 (214.994–215.663) | −1.89% |
| Cold JSON eager | 245.030 (244.631–245.445) | 240.281 (239.915–240.654) | −1.94% |
| Metadata load_corlib lazy | 19.558 (19.519–19.596) | 19.811 (19.764–19.862) | +1.29% |
| Metadata load_corlib eager | 48.262 (48.164–48.364) | 48.650 (48.587–48.713) | +0.80% |

The longer reverse-order repeats left five slower cases with separated intervals,
including MT dispatch. The `load_corlib` repeats overlapped for lazy and eager
(+0.09% and +0.15%). Metadata timing uses already-loaded bytes and its benchmark
lazy settings. Cold load-dominated timing intervals overlapped in both modes.

| Repeat | Before | Candidate | Change |
|---|---:|---:|---:|
| MT dispatch | 389.489 (388.509–390.492) | 391.728 (391.185–392.311) | +0.57% |
| MT resource warm lookup | 28.467 (28.436–28.501) | 28.580 (28.543–28.618) | +0.40% |
| MT weak reference get | 83.139 (82.928–83.339) | 83.776 (83.593–83.961) | +0.77% |
| ST cross-arena GC | 84.701 (84.629–84.774) | 85.830 (85.715–85.952) | +1.33% |
| ST memory | 329.622 (329.186–330.062) | 332.513 (331.988–333.033) | +0.88% |

The cause of these slowdowns remains unresolved.

Monitored child peak RSS for the memory workload moved from 297,080 to
299,636 KiB in MT and 328,236 to 310,904 KiB in ST. Peak sampled cgroup usage
above the start moved from 282.1 to 285.8 MiB in MT and 313.0 to 288.5 MiB
in ST. Across the six cold starts, child peak RSS changes ranged from
−5,460 to +388 KiB and sampled cgroup peak growth changed by −3.4 to +12.5 MiB.
The TLS cache retains the same key and Arc slice representation and capacity.
A separate instrumented cache-byte snapshot was unavailable for this row.

Candidate library suites passed 353 ST, 510 MT, 359 ST with `validation-all`
and 516 MT with `validation-all`. The cached-versus-uncached final dispatch
fixture passed with shadow checking in both validation lanes. The candidate's
structural-key checks also covered TLS reuse and eviction. The collision-safe
equality regression applies to the existing runtime and remains after the revert.
After the revert, both default and no-default-features `dotnet-types` runs passed
all 32 tests. Formatting, diff checks, and all 59 doc-drift checks passed.
The final hash audit verified all eight timing executables and the candidate patch.
The before and candidate fixture hash manifests matched.

Raw traces, exact commands, executable and fixture hashes, full timing intervals,
repeats, and resource logs are indexed under
`target/perf-traces/28b/row3-before/` and `target/perf-traces/28b/row3-after/`.

### Row 4 baseline launch

Started the baseline at `c7c200b0f5b061269b42ef7c36db097684259148`. The runner
and logs are under ignored `target/perf-traces/28b/row4-before/`. The first
scope launch failed the affinity assertion before building. The retry explicitly
pins CPUs 2–5, uses four Rayon workers and pins ST measurements to CPU 2.
The retry scope reports 8 GiB memory.high and 10 GiB memory.max. The profiling
build started successfully. The runner includes the named cases and both
load-dominated cold controls since the registry path is shared.

The candidate is the checked removal in `ObjectRegistry::remove_entry`.
The VM calls it from finalization through `HeapManager::finish_finalization`
and `ObjectRegistry::prune_dead`. The pinned Slab's `remove` calls
`try_remove`, which checks occupancy again after the caller's `contains`
check. Calling `try_remove` directly preserves the absent-ID return and lets
the existing cleanup use the removed entry. Pointer guard scope and cache
ownership are outside this candidate. Fresh sampled reach, matched
measurements and correctness validation are pending.

### Row 4 registry disposition

Refuted and reverted the checked-removal candidate. The fresh physical and
inline substring trace passed stack quality (42,072 samples, 8.3% weighted
unresolved leaves) and recorded `ObjectRegistry::remove_entry`. Criterion
extended collection from 12 s to 13.169 s for 30 samples in that trace.
The profile establishes reach. Decisions use the separate unprofiled
measurements, which completed without timing warnings.

| Case | Initial before → after | Reverse-order before → after |
| --- | --- | --- |
| MT substring large | 27.939 → 28.433 ms (+1.77%) | 28.042 → 28.375 ms (+1.19%) |
| MT substring empty small | 111.835 → 112.627 ms (+0.71%) | 123.065 → 121.424 ms (−1.33%) |
| MT heap access | 440.347 → 443.286 ms (+0.67%) | 439.759 → 441.841 ms (+0.47%) |
| ST heap access | 418.634 → 417.283 ms (−0.32%) | 419.557 → 418.305 ms (−0.30%) |
| MT memory | 353.135 → 352.591 ms (−0.15%) | |
| ST memory | 337.902 → 335.761 ms (−0.63%) | 334.790 → 334.642 ms (−0.04%) |

The repeat substring-large intervals were 27.946–28.144 ms before and
28.219–28.560 ms after. The initial fixed-work counts were 1,045,146,783
before and 1,044,350,755 after, including process setup and teardown.
The pointer executable was byte-identical on both sides. Its −4.00%, −0.21%
and +4.31% timing differences on heap read, hit and miss therefore cannot
be attributed to the source change.

Cold arithmetic lazy/eager changed +0.46%/+0.99%, JSON lazy/eager
−0.90%/−0.34%, and load-dominated lazy/eager +1.19%/+2.83%. Reverse-order
eager arithmetic, lazy JSON and eager load-dominated changed +0.55%,
+2.26% and −0.65%. Initial fixed-work child peak RSS for substring-large
was 159,024 → 156,036 KiB, MT memory was 284,808 → 298,372 KiB and ST
memory was 301,692 → 313,908 KiB. The matched and repeat batch cgroup
peaks were 4,690,059,264 and 457,048,064 bytes, respectively. Both scopes
had zero memory-limit events. The cgroup peaks include the entire batch,
with builds in the initial batch.

Raw estimates, five-repeat instruction logs, child RSS and executable
identities are retained under `target/perf-traces/28b/row4-after/` and
`row4-repeat/`. The candidate is absent from the runtime after reversal.
The remaining checks were run against the archived candidate patch and
same benchmark binaries. The new registry regression covers replacement
at the same start address, interior addresses across a bucket boundary,
removal of an already removed ID, an out-of-range ID, and retention of a
neighbor sharing a bucket. The candidate passed 364 ST and 547 MT native
tests across value, runtime-memory and VM. The native runs reported four
ST and five MT existing skipped tests. Focused Miri passed the registry,
heap decode cache, owner-retention and VM collection selections in both
modes, with one existing ignored MT owner-retention control. The isolated
strict transport and live-offset cores passed. Loom passed eight STW,
ten worker and two shared-table tests. The pointer-control batches and
other-case regression screen are tracked separately in
`target/perf-traces/28b/row4-validation/`.

All four reviewed pointer-control batches passed in each mode. The
retained registry regression also passed on the reverted implementation
in both modes. The matched end-to-end screen uses the retained binaries
against the same fixture root, with affinity held constant within each
pair. Its output and any longer follow-up pairs are in
`target/perf-traces/28b/row4-validation/`.

The regression screen completed with all 46 other case/lane pairs
(23 each in MT and ST). Both binaries passed exact selection and one-body
prewarm for every case. The initial 10-sample screen used 5–100 s
measurement requests and alternated pair order across cases. Six flagged
pairs ran in reverse order for longer. The final warning-free MT
`span_equality` repeat used 15 s per side and measured 200.645 ms
(95% CI 199.876–201.291) before and 198.151 ms (197.916–198.415) after,
reversing the initial +2.23% result. The other five extended pairs
had overlapping intervals and no timing warnings. The initial screen
and extensions both exited 0, and all 23 entries in the correctness
ledger exited 0. Raw samples, estimates, logs and the two screen TSVs
are retained under `target/perf-traces/28b/row4-validation/`.

### Step 3.1 closure launch

The combined comparison uses the 28b kickoff source (`857e9d1c`) and the
retained runtime and benchmark changes at `44b2efcb`. The baseline source was
extracted from the recorded commit without changing the workspace checkout.
The run directory is
`crates/dotnet-benchmarks/target/28b-retained/closure-20261123T034541Z/`.
It contains the source IDs, sweep script, scope settings, command log and
separate Criterion roots for each revision and feature lane.

The sweep started with the MT baseline profiling build. Its scope verified
CPUs 2–5, an 8 GiB memory.high and a 10 GiB memory.max. The sweep uses four
Rayon workers and pins ST measurements to CPU 2. It alternates pair order
across the 25 MT and 25 ST end-to-end IDs and six MT cold-start IDs. Initial
timings use 30 samples, a three-second warm-up, and a 10-second measurement
window, extended to 20 seconds for generics, conditional weak tables, EF
InMemory and cold start. Examine the resulting intervals and repeat longer
pairs where needed before accepting the comparison or the saved baselines.
The sweep is in progress, with no timing disposition yet.

Before starting the sweep, a hard-link mirror outside the workspace
`target/` verified 36,648 existing trace entries by device, inode and size.
Keep those originals read-only in practice and write all new captures and
replays to fresh paths. The separately copied original Criterion directory
passed a recursive comparison. The inode index covers the trace tree.
Check external symbol references before any workspace clean. Doc-drift
passed all 59 checks. Changed-profile recaptures, combined validation and
final reconciliation remain open.

The sweep exited 0 and saved all 56 matched pairs. The run directory's
`sweep-summary.tsv` records means and 95% intervals in nanoseconds. Nine
end-to-end final intervals sit fully above their baseline intervals in the
initial screen (mean increases of 0.34% to 2.76%). No cold-start pair met that
screening condition. Two longer 30-second pairs per flagged case are running
in the same bounded lane, with alternated order and fresh Criterion roots
under `repeats/`. The initial intervals flag cases for investigation and do
not establish causation or acceptance. Disk showed 50 GiB free after the
sweep. Defer compression until the active timings finish.

The longer rechecks exited 0 with all 18 pairs. No flagged case had a
final interval wholly above its baseline in both repeats. MT async/await
did in one repeat (+0.83%), as did ST GC (+0.75%) and ST weak-reference
lookup (+2.69%). ST async/await was lower in one repeat (−1.58%). The
other repeat intervals overlapped, including both ST allocation-throughput
repeats despite increases in their point estimates (+2.77%, +1.61%).
These remain screening results. Use the changed-profile recaptures and
fixed-work evidence before closing the performance dispositions.

The timing archive `closure-timing.tar.zst` covers the broad sweep, repeat
runs, full-symbol timing binaries, original Criterion copy and commands.
It passed zstd integrity testing, comparison against the loose files, and
the saved SHA-256 check. Loose files remain available for recapture and
fixed-work checks.

Started final cold-start recaptures for all six modes in
`profile-recaptures/`, followed by MT async/await, ST GC and ST
weak-reference lookup. The latter three include matched five-run
instruction counts. The record phase runs serially on the shared lane.
Replay in fresh directories after recording and check quality before using
any profile. The cold sweep compares different harness and eager-option
semantics. Retain those numbers for provenance and use the individual row
comparisons for attribution.

The record batch exited 0 and emitted nine manifests. Matched fixed-work
instruction means (five processes per side, including setup and teardown)
were 10,566,303,112 → 10,641,965,592 for MT async/await (+0.716%),
13,382,053,019 → 13,382,393,847 for ST GC (+0.003%), and
11,334,693,488 → 11,332,350,883 for ST weak-reference lookup (−0.021%).
Each stat reported ±0.01% spread. The async/await increase needs attribution.
The weak-reference profile run extended its estimated collection window to
38.3 seconds for 30 samples. Check the actual sampled work in replay and
re-record with a longer explicit window if necessary. Serial replay started
in fresh output directories with 48 GiB free and a per-trace expansion check.

All nine profiles replayed. Eight received quality OK. The lazy
load-dominated cold profile had 47.6% unresolved leaf weight and requires
a fresh capture. A recovery batch started in the bounded lane with that
retry and a 50-second ST weak-reference capture to avoid the short-window
warning. MT async/await attribution remains open.

The instrumented guard passed. The separate instrumented Criterion root
has final wall baselines for GC and cross-arena GC and a positive GC pause
estimate in microseconds. Cross-arena custom reported no estimate with
zero observations. Combined validation passed formatting, doc-drift,
release Clippy, all three explicit VM unit lanes, both application
comparisons in both configurations, rustdoc, Loom and the selected pointer
and Miri checks. The full run stopped on its first matrix leg because
fixture discovery in the extracted source walked up to the main Git root.
The recovery batch queues a full retry in the isolated source after
initializing a local Git root there. The original logs remain indexed
under `validation/`, and the retry status will be in `full-retry.exit`.

The follow-up queue waits for the recovery scope before using the shared
lane. It verifies zstd archives against their source contents and records
SHA-256 hashes under `followup/`. It will retire only the archived loose
profile replay streams, keeping the async/await streams available for
attribution. The first historical archive batches cover static fields and
metadata load; their original links stay in place pending a symbol and
reference audit. The same queue runs a kickoff-source MT async/await
profile and the native-substring pointer control and VM-data frame and
stack Miri selectors in both feature lanes. Outputs and per-job status
are indexed in `followup/results.tsv`.

The isolated full retry passed the build-script probes, all ten feature
combinations, and the benchmark-instrumentation guard (1,540 tests). Its
heap-diagnostics run stopped on a trace-audit assertion after
`event_basic_42` reported dropped events. The dedicated no-fail-fast retry
passed all 1,533 tests (six skipped), including the failing assertion.
The VM deadlock-diagnostics guard passed 422 tests (four skipped).
The full invocation's failed first diagnostic attempt remains in
`validation/full-retry.log`; the independent successful guard logs are
`heap-diagnostics-retry.log` and `deadlock-diagnostics.log`.

The follow-up profile and validation queue exited 0, including both
native-substring pointer controls and the six VM-data Miri selections.
The kickoff async/await profile was quality OK with 12.6% unresolved leaf
weight. Compare it with the final profile before attributing the instruction
increase. The longer ST weak-reference recapture started separately after
the diagnostic reruns. The lazy cold profile still needs a quality
disposition. The historical compression pilot verified 13 replay streams
(5.21 GiB loose) before retiring both hard links; its mapping and hashes
are in `historical-stream-compression/verified.tsv`. Raw data and symbol
files were retained.

### Final trace retries and async/await attribution

The longer ST weak-reference recapture passed with 324,230 samples and
6.3% unresolved leaf weight. The lazy load-dominated recapture used the
verified offline build-ID lookup for libc debuginfo and passed with 113,910
samples and 0.0% unresolved leaf weight. Both completed without a Criterion
duration warning. The previous lazy runs remain as failed capture evidence.

Two alternating MT comparisons isolated the async/await fixed-work
increase to the benchmark lifetime repair (`f26dd807` → `02626281`).
The process instruction means rose from 10.567 to 10.642 billion in the
first pair and from 10.566 to 10.640 billion in the second (+0.71% and
+0.70%). The direct timed comparisons moved from 39.387 to 37.486 ms and
from 38.612 to 37.372 ms, with non-overlapping intervals in both pairs.
This repair makes full-process instruction counts include explicit worker
shutdown and delays arena destruction until workers stop. The counts
include fixture setup and teardown. The subsequent loader-options change
added only 0.007–0.017% in the two matched instruction repeats and the
timing intervals overlapped. The original kickoff-to-final timing signal
also failed to reproduce in both longer repeats. Commands and full
intervals are under `async-shutdown-isolation/` and
`async-loader-isolation/`. Profile shares alone do not identify which
instructions account for the delta.

The second historical compression pass replaced 27 loose replay streams
(10.56 GiB) with byte-verified compressed copies. The verified 31 MiB
runtime-primitives archive and per-stream path and checksum mappings are
under `historical-stream-compression-2/`.

### Closure artifact index

The retained root is
`crates/dotnet-benchmarks/target/28b-retained/closure-20261123T034541Z/`.
Its contents sit outside the workspace target cleaned by the build-script
probes. The final runtime and benchmarks at `44b2efcb` are unchanged in
the subsequent closure documentation commits.

| Evidence | Paths under the retained root |
|---|---|
| Matched Criterion timing, commands, source identities and original histories | `closure-timing.tar.zst` and its SHA-256 file, `sweep-summary.tsv`, `commands.log`, `repeats/`, and the loose `criterion-original/` |
| Final Criterion wall-time baselines | `final/mt/criterion/` (31 IDs) and `final/st/criterion/` (25 IDs), each with named `28b-final` estimates and samples |
| Instrumented wall and pause baselines | `instrumented/criterion/` and `followup/instrumented.tar.zst`. Three `28b-final` estimates. Cross-arena GC had zero custom observations. |
| Standard bench-fat baseline | `bench-fat/criterion/` (25 IDs), `closure-bench-fat.tar.zst`, and its SHA-256 file |
| Final profiles and fixed-work checks | `profile-recaptures/`, `followup/finished-profiles.tar.zst`, `async-shutdown-isolation/`, and `async-loader-isolation/`. Use the quality-passing weak and lazy retries. Their replay streams are in the verified `closure-profile-retries.tar.zst`. |
| Combined correctness | `validation/commands.tsv`, `validation/results.tsv`, `validation/full-retry.log`, `validation/heap-diagnostics-retry.log`, `validation/deadlock-diagnostics.log`, and `followup/results.tsv` |
| Indexed historical recordings, replay streams and symbols | `perf-traces/`, `trace-inode-index.tsv`, both `historical-stream-compression*/verified.tsv` mappings, and `retained-target-symbols.tsv` |

The final retention audit verified 36,608 original mirror entries by
device, inode and size and 40 compressed replacements by their indexed
SHA-256. It resolved 40 target-local executable or symbol references
from recording and command metadata and recorded their retained paths
and hashes in `retained-target-symbols.tsv`. A reused substring build
path resolves to the original recording's content-addressed symbol
copy. Restore dependencies from this mapping or use the recording-local
symbol store for replay after a workspace clean. The workspace was
left intact.

The full validation command did not exit cleanly. Its isolated retry
passed the probes, the ten feature combinations and the instrumentation
guard, then stopped at the dropped-event trace-audit assertion in the
heap guard. The complete standalone heap and deadlock guard runs passed.
The validation logs preserve the failed attempts and the successful
component results.

The standard `bench-fat` run used 30 samples and four Rayon workers,
explicitly pinned to CPUs 2–5 within the 8 GiB memory.high and 10 GiB
memory.max scope. It exited 0. Criterion extended collection for 19
cases whose samples exceeded the default five-second target. All 25
named baselines have estimates and raw samples. The archive includes
the run command, scope, log and executable identity. The finalizer
tested both new zstd archives, compared them to the originals and
verified SHA-256 before retiring six loose retry replay streams.
The cold-lifetime fixture directory referenced by the historical
symlink is preserved and indexed by `retained-fixtures.tsv` and
`retained-fixtures.sha256`.
