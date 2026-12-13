# Plan 33 scheduling exit evidence

**Status: performance gate closed by maintainer acceptance of the measured tradeoff.** The latest clean MT `synchronized_contended_native_effect` recheck is **5.67% slower by paired median** on one CPU (range **+5.10% to +5.74%**) against the Plan 32 archive; it is **12.13% faster** on four physical cores. The corrected earlier capture was **+6.26%** (range **+6.15% to +6.40%**) and the pre-fix capture was **+5.97%** (range **+5.86% to +6.03%**). The one-core cause remains unresolved; acceptance does not turn it into a demonstrated improvement.

A single-publication model of the production endpoint and source exposed a lost wake: the old
zero-subscriber acquire load could miss subscription while the waiter missed an atomic predicate
publication. The source now uses a releasing zero-to-zero RMW paired with an acquiring subscriber
RMW. Retired owners also used to wake themselves when an exclusion probe took the lock but found no
work; they now subscribe and recheck only on contention. GC stop detaches per-wait host subscriptions
while leaving the guest wait state and roots intact, and the former initializer condvar and monitor
release epoch are gone. Canonical startup waiting now enters a GC safe point when requested, even
before the service is ready. The sections below preserve the order of the captures and decisions. The [maintainer disposition](#maintainer-disposition) supersedes the interim gate decisions. The raw logs, manifests and binaries referenced under `/tmp` are host-local and not checked in; the tables and summaries here are the portable evidence.

The Plan 32 comparison baseline is archived revision `4d631885` at `/tmp/plan33-baseline`, extracted without switching branches. The capture worktree was based on `022abd7526a42609a803ef78a694cf90b1e9686c` and was dirty at capture time. Benchmark harness and missing fixture sources were overlaid identically onto the archive. Their common SHA-256 values are recorded below.

## Park-reason audit

All executor native-effect waits now retain semantic registrations, roots, readiness and cleanup in the pending wait. A `ParkTicket` carries only owned wake/recheck metadata. The executor samples its sequenced endpoint before probing source predicates and carries that exact sequence through ticket publication, validation and the host handoff. Producers publish source state before notification; a notification never grants work or completes a semantic wait. The arena mutation and service/source locks are released before blocking. Original absolute deadlines are retained.

The audited native-effect reasons are monitor entry and `Monitor.Wait`/reacquisition, events, `Thread.Sleep`, static initialization, `Thread.Join`, canonical completion and finalizer completion. Idle finalizer/pool services, foreground teardown and retired-owner work use the same endpoint protocol. GC-stop, external abort and service publications request an executor turn by notification; each resumed reason is completed only by its authoritative VM probe. There is no migrated polling fallback, interval clipping, `NativeWaitSleep`/`ParkAction` adapter, or residual native sleep on these paths.

The prior audit missed a production 1 ms `shutdown_backoff` in `WorkerRegistry::shutdown`. That loop was also migrated: shutdown installs a removable subscription before rechecking active worker quiescence, carries a wake sequence through the condition probe, and waits indefinitely for registry publication. The second shutdown phase rechecks handle ownership and `joins_in_progress`; both shutdown joins and `reap_released` publish join-count decrements before notifying. It avoids constructing a shutdown endpoint when the registry is already quiescent and no other join is outstanding. `threading::workers::tests::shutdown_waits_for_worker_quiescence_notification` gates the owner until the shutdown notification arrives; the existing late-worker shutdown test still passes. The production 1 ms sleep and its Loom-only `yield_now` adapter were removed.

The only retained bounded timed recheck in the MT park audit is `ThreadManager::request_stop_the_world` waiting for `all_threads_stopped` in `threading/basic.rs`:

| Fallback | Producer and scope | Idle overhead | Worst-case bound |
|---|---|---|---|
| 10 ms `all_threads_stopped.wait_for` | Only while an MT collector is waiting for STW participants. `safe_point` increments `threads_at_safepoint` and notifies; `unregister_thread` removes a registry entry and notifies. Those predicates are updated outside `gc_coordination`, so a notification can race ahead of the condvar handoff. | Zero calls when there is no active STW request: the wait site is not entered. The quiet-window host captures did not activate an STW request; no active-wait CPU cost is claimed. | At most 10 ms to detect a lost notification, plus host scheduling delay. This is not a native-effect or executor park fallback. |

Other timed waits are distinct from this fallback: synchronous `SyncBlock` entry uses its own condition variable and the original deadline; the feature-gated `deadlock-diagnostics` reporter periodically samples deadlock state at `DOTNET_DEADLOCK_DIAGNOSTICS_INTERVAL_MS` (default 10 s), is not a readiness/liveness mechanism, and is stopped by setting its shutdown flag and unparking it. GC coordinator sleeps of 10 ms and 50 µs are test-only helpers. Remaining sleeps found by source search are test coordination/watchdogs; registration and coordinator-lock contention paths yield rather than polling.

## Corrected candidate verification and focused recapture

`./check.sh --fast` passed: no features **1,249**, MT **1,617**, and MT `validation-all` **1,633**;
existing skips were 66, 6 and 5, respectively (`/tmp/plan33-review-fast-final.log`). Both production
Loom endpoint/worker suites passed **12/12** each, shared tables passed **2/2**, and the Loom MT
all-target check passed. The tightened single-publication Loom case deadlocked against the old
subscriber fast path and passes with the new handoff. The pinned Tree Borrows MT
`monitor_wait_parks_outside_mutation_during_collection` selector passed 1/1 with the subscription
cleanup change (`/tmp/plan33-review-miri-root.log`); the full and pointer/control runs below remain
pre-fix coverage. Formatting, documentation drift and the CI cross-arena manifest checks passed.

Only the MT contended synchronized throughput selector was recaptured after the correctness
changes. The fresh `bench-fat` binary (`36b81ea0f5f04b305a97b5477ff432488ff5d56237f9ea2d66709e0a964445e0`)
and the same archive binary were prewarmed, then run on CPU 8 with `RAYON_NUM_THREADS=4`, sample
size 30, 3 s warmup, 15 s measurement target and alternating `B/F`, `F/B`, `B/F` order. No builds or
validation ran during timing. The six warning-free rows, their estimates and intervals are in
`/tmp/plan33-perf/protocol-m-contended-corrected/manifest.csv`. The means were **15.173 ms** archive
and **16.124 ms** corrected; the paired deltas were **+6.26%, +6.15%, +6.40%**. Fixed-work
`perf stat -r5 -e instructions:u` on the same binaries measured **912,164,494** vs **912,882,109**
(+0.079%). This does not isolate the cost of the source or endpoint locks.

The instrumented idle and event runs were also recaptured (12 exact runs,
`/tmp/plan33-perf/idle-corrected/manifest.csv`). The final event hook is armed only after canonical
startup settles; this avoids counting a startup park as an event handoff. The paired quiet windows
confirmed **24 poll returns plus one deadline return → one deadline return** for 250 ms finite
waits, and **25 poll returns → one notified return** for infinite waits. Corrected finite waits
elapsed 250.052–250.083 ms and infinite waits elapsed 250.145–250.262 ms. Process task-clock across
the two windows was 1.71–6.17 ms archive and 1.49–1.79 ms corrected; the 6.17 ms archive run was an
outlier. The six event runs each had 64 notified returns and no timeout or spurious returns. Archive
p50 was 2.31–2.95 µs and corrected p50 was 2.36–4.48 µs; p99 ranges overlapped (6.89–59.01 µs
archive, 6.30–19.87 µs corrected). The three pairs are instrumented and do not establish a stable
production latency or explain the throughput regression.

## Pre-fix validation

The pre-fix candidate passed `./check.sh --full`. Its full log is `/tmp/plan33-full-check-shutdown-final3.log`; all 13 test summaries passed with the suite's existing feature-disabled/skip counts, and no test was newly ignored. The final suite totals were:

| Tests passed | Skipped | Tests passed | Skipped |
|---:|---:|---:|---:|
| 1,249 | 66 | 1,616 | 6 |
| 1,249 | 66 | 1,616 | 6 |
| 1,256 | 65 | 1,254 | 66 |
| 1,249 | 66 | 1,624 | 6 |
| 1,632 | 5 | 951 | 185 |
| 1,622 | 6 | 1,615 | 6 |
| 489 | 4 |  |  |

A prior parallel full-check attempt timed out in the test-only event-latency handshake. That hook was corrected so it no longer waits for publication while holding the endpoint mutex; the final full run above passes, and the exact test passes independently. No tests were ignored to bypass the failure.

The final production Loom suites passed with no skips: `loom_stw` **12/12**, `loom_workers` **12/12**, and `loom_shared_tables` **2/2**. The separate all-target compile also passed:

```bash
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' \
  cargo check -p dotnet-vm --features multithreading --all-targets
```

The final pinned Tree Borrows Miri rooted-wait run used `nightly-2026-05-27` and the `docs/CI.md` flags `-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks`, with `RAYON_NUM_THREADS=1` and `DOTNET_SKIP_BUILD=1`. Each exact selector passed 1/1, with 0 ignored:

- No features: `executor::native_substring_tests::condition_wait_tests::condition_wait_executor_runs_pending_finalizer_before_resuming`
- MT: `executor::native_substring_tests::condition_wait_tests::monitor_wait_parks_outside_mutation_during_collection`
- MT: `executor::native_substring_tests::condition_wait_tests::event_wait_notification_to_authoritative_reprobe_latency_samples`
- MT: `executor::native_substring_tests::condition_wait_tests::condition_wait_foreign_monitor_owner_survives_collection`
- MT: `executor::native_substring_tests::condition_wait_tests::monitor_static_timed_wait_survives_collection_and_writes_result`
- MT: `executor::native_substring_tests::condition_wait_tests::event_wait_deadline_survives_collection`

The complete command/output log is `/tmp/plan33-validation/miri-rooted-final.log`. The existing pointer/control CI registrations were also run under the same pinned flags: `verify-controls` discovered **45 exact non-ignored controls** in each of no-features and MT, and all four registered batches in each configuration passed with `1 passed, 0 failed, 0 ignored` and emitted their `batch-control ok` records. Logs are under `/tmp/plan33-validation/miri-pointer-final/`. The later shutdown change and test-hook change do not modify unsafe pointer premises; the pointer/control inventory was not rerun after those non-unsafe edits.

The exact named CLR differential and VM-specific debug lane passed **30/30** selectors, **1 passed / 0 failed / 0 ignored** each: 25 CLR differential selectors (10 ST and 15 MT) and 5 VM-only debug fixtures (1 ST and 4 MT). All four async VM workflow lanes (`construction`, `canonical`, `synchronized`, `reflection`) passed with 0 ignored exact tests. Logs are `/tmp/plan33-validation/clr-differential-debug-shutdown-final.log` and `/tmp/plan33-validation/async-shutdown-final.log`.

After the evidence edits, `cargo fmt --all --check` and `git diff --check` passed, `bash scripts/check_doc_drift.sh` passed 62/62 checks, and `python3 scripts/tests/test_ci_cross_arena_manifest.py` passed 4/4 tests.

## Matched Protocol M throughput

The complete full-matrix capture has **126 selected Criterion rows**: 21 feature-lane/selector combinations, each with three baseline/final pairs. Its manifest, per-row estimates/95% CIs and raw output are in `/tmp/plan33-perf/protocol-m-full/`. ST was built with `--no-default-features`; MT with `--features multithreading`. The profile is `bench-fat`; benchmark binaries and fixtures were built and exact selectors prewarmed before timing. Each selected command used CPU affinity 8, `RAYON_NUM_THREADS=4`, warmup 3 s, sample size 30 and alternating `B/F`, `F/B`, `B/F` order. The default target was 15 s; `async_await` and `substring_empty_small` used 20 s, and `synchronized_uncontended` used sample size 20 / 20 s after the sample-size-30 attempts warned. The selected rows are warning-free; warning-bearing attempts are retained but excluded from the selected manifest. No validation build ran during any timing window.

The first 126-row matrix used the post-SmallVec candidate before removing the 1 ms worker shutdown retry. The only workloads that exercise managed worker lifecycle/shutdown are `event_handoff`, `worker_join` and `synchronized_contended_native_effect`; those three were rerun against the same archive after the shutdown migration, using fresh no-build-during-timing final binaries. Their 18 supplemental rows (three pairs each) are in `/tmp/plan33-perf/protocol-m-worker-paths-shutdown/manifest.csv`; all exact selectors were prewarmed. The remaining workloads have no worker lifecycle to shut down, so the earlier rows do not enter the modified path. The table below uses the supplemental values for those three affected selectors and the full-matrix values for the remaining controls. Values are mean Criterion estimates across the three selected repeats; paired deltas are median and range. Lower time is better.

| Lane | Exact workload | Baseline mean (ms) | Final mean (ms) | Paired median Δ | Paired range |
|---|---|---:|---:|---:|---:|
| ST | `dispatch` | 367.343 | 360.731 | -1.76% | -2.44% to -1.20% |
| ST | `async_await` | 35.472 | 35.818 | +1.01% | +0.50% to +1.41% |
| ST | `alloc_throughput` | 352.075 | 351.180 | -0.25% | -2.03% to +0.96% |
| ST | `event_ready` | 12.609 | 12.785 | +0.48% | +0.40% to +3.32% |
| ST | `canonical_objects` | 1.318 | 1.321 | +0.27% | -0.35% to +0.69% |
| ST | `substring_empty_small` | 114.702 | 113.787 | -0.76% | -0.89% to -0.75% |
| ST | `substring_large` | 14.422 | 14.713 | +1.72% | +1.66% to +2.68% |
| ST | `static_fields` | 77.309 | 77.401 | +0.24% | -0.58% to +0.70% |
| ST | `synchronized_uncontended` | 63.543 | 63.238 | -0.45% | -0.74% to -0.24% |
| MT | `dispatch` | 392.078 | 384.125 | -2.00% | -2.61% to -1.47% |
| MT | `async_await` | 38.250 | 38.127 | -0.18% | -0.81% to +0.03% |
| MT | `alloc_throughput` | 368.274 | 361.082 | -2.13% | -2.18% to -1.55% |
| MT | `event_ready` | 13.972 | 13.929 | -0.38% | -0.47% to -0.06% |
| MT | `canonical_objects` | 2.568 | 2.560 | -0.28% | -0.51% to -0.12% |
| MT | `event_handoff` | 7.008 | 6.185 | -11.65% | -12.25% to -11.33% |
| MT | `worker_join` | 10.030 | 9.137 | -8.94% | -8.98% to -8.80% |
| MT | `substring_empty_small` | 114.950 | 113.858 | -1.04% | -1.15% to -0.67% |
| MT | `substring_large` | 26.856 | 13.664 | -49.12% | -49.15% to -49.08% |
| MT | `static_fields` | 83.052 | 82.576 | -0.57% | -1.22% to +0.61% |
| MT | `synchronized_uncontended` | 67.613 | 66.753 | -1.27% | -1.81% to -0.23% |
| MT | `synchronized_contended_native_effect` | 15.176 | 16.079 | +5.97% | +5.86% to +6.03% |

The host was an AMD Ryzen 9 9900X (24 logical CPUs), Linux `7.3.8-arch1-1`, Rust/Cargo 1.95.0, .NET SDK 10.0.114 and `perf` 7.3.8-1. The governor was `powersave`; observed host load was about 2–4 CPUs/24. Exact executable SHA-256 values, Criterion homes, JSON estimates, 95% intervals and raw commands are in each selected manifest. The later MT end-to-end worker binary is `b1aba93b607f03c357245d90eb30631626de88a39dce806e5cae52e36815c720`; the later MT synchronized binary is `afeb5f47be4ef23b069279772dc83e17c7fd7fc2e16cbe345be1ecd41f24284c`. The paired archive binaries are recorded in the same manifest. Common overlaid benchmark source hashes are `end_to_end.rs` `22d837d409a4f1a216515f7a1299d16de1c946cc31bde44eb7cde5c9fd041dcb` and harness `src/lib.rs` `5c92312bb8362a327e7de7bbfd1fb9de82d5c9c6040e2676a55fe02c932c8958`. The identical ST/MT fixture sources are `EventReady_0.cs` `b2b1a097e4321b3aa2f6ad61f82c64889fc9213a2aac0264f3f33d955d431022`, `EventHandoff_0.cs` `c14ac2292aaf473bbc5c6a08ffae4632ec72630a062e93c9c81f060ba12c0a06`, `CanonicalObjects_0.cs` `f1f4bcaf7832b262f54f4e22a5e1efd434ec58646aeeb1e831d2650584d7c3db` and `WorkerJoin_0.cs` `1b786df0247f93848e7c27fc5e9a65473f36112854fc60c8a536288e8cd05576`. Final source hashes for the later synchronization/test edits are `threading/workers.rs` `31f33742028415e487816f712cd7e662e9848002525a37674d2f9126a00c49b4` and `condition_wait_tests.rs` `1d838900ccc221f86619bef82171213e87fdf45b4ccd82cfc7d5665358d017f4`.

At the time of the original full-matrix capture, the MT `substring_large` result was an unexplained apparent 49% speedup, not evidence that the candidate did less work. The clean archive replay below now explains the discrepancy as GC stop-the-world/finalizer wake latency, with equal selector, copy, chunk, allocation and GC-cycle counts; the original DHAT and fixed-work records remain historical inputs, not the causal attribution.

## Fixed-work instructions, allocations and fanout

The original exact fixed-work matrix completed **42/42** commands: all 21 workloads, each side, CPU 8, Rayon cap 4, exact `--test` bodies and five `perf stat -r5 -e instructions:u` repetitions. Source records are in `/tmp/plan33-perf/fixed-work-final/`. After shutdown migration, 18 additional commands reran the three worker-using selectors in alternating pairs; `/tmp/plan33-perf/fixed-work-worker-join-shutdown/` and `/tmp/plan33-perf/fixed-work-worker-paths-shutdown/` contain all 18 results. Updated final/baseline instruction deltas are: `event_handoff` **-0.004%**, `worker_join` **+0.004%**, and `synchronized_contended_native_effect` **+0.122%**. The latter indicates that the observed slowdown is not explained by materially more guest work/instructions.

For reference, the unchanged full-matrix instruction deltas (candidate vs archive) are:

- ST: dispatch +0.071%, async +0.021%, allocation throughput +0.004%, event ready +0.007%, canonical objects -0.004%, small substring -0.051%, large substring -0.233%, static fields -0.615%, uncontended sync +0.110%.
- MT: dispatch +0.048%, async +0.002%, allocation throughput +0.022%, event ready +0.017%, canonical objects -0.001%, small substring -0.003%, large substring +0.140%, static fields +0.138%, uncontended sync +0.065%. The three worker-path figures above supersede the earlier event handoff, worker Join and contended-sync instruction samples.

The source-lock notification snapshot previously allocated one `Vec` per notification; DHAT attributed **23,872 B / 998 blocks** to that allocation in the four-worker synchronized contention fixture. Notification snapshots now use `SmallVec<[Arc<WakeEndpoint>; 4]>` and callback snapshots use inline capacity four, eliminating that allocation at the observed fanout (four workers means at most three monitor waiters). Post-SmallVec DHAT totals were:

| MT workload | Archive bytes / blocks | Candidate bytes / blocks |
|---|---:|---:|
| Synchronized contention | 198,629,110 / 591,170 | 198,608,910 / 591,077 |
| Event handoff | 191,634,064 / 495,864 | 191,629,398 / 495,906 |
| Worker Join | 189,988,584 / 484,034 | 189,973,624 / 484,104 |
| Canonical objects | 190,126,295 / 494,689 | 190,105,955 / 494,670 |

These DHAT captures predate the later shutdown-only cleanup; the final worker-path captures show no measurable instruction increase for the relevant fixed work. The hot contended monitor notification path still snapshots the source under its registry mutex, then acquires an endpoint state mutex for each subscribed endpoint after dropping the source lock. The fixture stays within the inline buffer, so the persistent +5.97% time regression is not an inline-buffer spill allocation. Lock acquisition/wakeup cost remains the leading mechanism to investigate; lock operations were not independently instrumented, so it is not asserted as a proven root cause.

## Instrumented host idle and notification latency

Paired instrumented runs are in `/tmp/plan33-perf/idle-final3/manifest.csv` and its raw `.test.log`/`.perf.log` files. They used taskset CPU 8, `RAYON_NUM_THREADS=4`, three paired runs in `B/F`, `F/B`, `B/F` order, and no build during timing. The baseline adapter was overlaid onto the same archived Plan 32 tree; the final tests use the sequenced wake endpoint. The endpoint wait instrumentation counts actual condvar returns by notified/deadline/closed/spurious cause.

| Quiet window (250 ms target) | Archive polling adapter | Final wake endpoint |
|---|---|---|
| Finite wait | 250.054–250.067 ms; 24 poll rechecks + 1 deadline; deadline overshoot 54.3–67.5 µs | 250.065–250.067 ms; exactly 1 deadline return, 0 notified/closed/spurious |
| Infinite wait, notifier after quiet period | 251.412–251.626 ms; 25 poll returns; publication-to-reprobe 1.265–1.357 ms | 250.147–250.180 ms; exactly 1 notified return, 0 deadline/closed/spurious |

`perf stat` task-clock covers the test process across both quiet windows (about 500 ms wall time), including the harness and notifier: archive **1.78–6.20 ms**, final **1.73–1.88 ms**. The archive's first repeat is a noisy 6.20 ms outlier; this is process-level host CPU, not per-wait production CPU. No active STW wait was run in these quiet windows, so they do not measure the retained STW recheck's active CPU cost.

The event probe records commit of `Event::Set` through the authoritative readiness reprobe, 64 samples per run. All six runs had exactly 64 notified host returns and zero deadline/close/spurious returns. Its test-only hooks use channels and a mutex-protected sample vector; the commit wait occurs after the authoritative probe, not while holding the wake endpoint mutex. Values in µs (`p50 / p95 / p99 / max`) were:

| Repeat | Archive polling adapter | Final wake endpoint |
|---:|---:|---:|
| 1 | 3.006 / 4.779 / 98.608 / 109.898 | 2.374 / 3.407 / 26.951 / 112.223 |
| 2 | 2.054 / 2.355 / 6.463 / 9.118 | 4.479 / 4.940 / 7.264 / 77.356 |
| 3 | 2.454 / 3.567 / 8.637 / 25.438 | 2.365 / 3.567 / 24.997 / 115.991 |

These are instrumented end-to-end publication-to-authoritative-probe times, not production-uninstrumented latency. The per-run spread and long tails overlap substantially; this capture does not demonstrate a stable latency change. Channel, timestamp, synchronization and sample-storage overhead is included and was not independently subtracted. The hooks use bounded channel waits and preallocated sample storage, but no standalone allocation/lock-cost calibration was performed. Raw sample vectors and per-process task-clock/context-switch/migration output are in the manifest-linked files; perf's host event permissions and the one CPU-time outlier limit stronger conclusions.

## Clean detached archive replay and attribution

This replay supersedes the uncertainty in the historical 126-row matrix above. Plan 32 (`4d631885`) and Plan 33 (`3641de81`) were exported with `git archive` and built from `/tmp/plan33-gate-repro/src/r32` and `src/r33`; the main worktree was not switched or used as a build source. The archive SHA-256 values are `f3e0e9266e66cae42156c80a36bf42139739f14a994879a800905f0152607d59` (Plan 32) and `3cf90e96d0075d4c6090374554e1fd5fe56ef7014ef5f313b5b61f3b3142202e` (Plan 33). The archives retained their own locked dependency graphs: `Cargo.lock` SHA-256 `cc89f4696e9a25d0206b710f051da06fd01694f69b1e4a18bdb43c25bbad5de2` and `2e617b744f270314ef9aa38f923b21c742509d312ef867d18bf93194284b218d`, respectively. No lockfile was overlaid.

The only matched benchmark-harness API overlay required on the Plan 32 archive was `crates/dotnet-benchmarks/src/lib.rs` (`5c92312bb8362a327e7de7bbfd1fb9de82d5c9c6040e2676a55fe02c932c8958`), copied identically to both sides. It adds the four Plan 33 registry entries, but does not change the directly-called `prepare_case`, `run_prepared`, `prepare_repeated`, or `RepeatedBenchmark::run` sections: their extracted SHA-256 values match across pristine Plan 32, the overlay, and Plan 33 in `/tmp/plan33-gate-repro/artifacts/overlay-provenance.tsv`. Separately, the retained-loader body analysis adds `gate_repeat.rs` and a matching `[[bench]]` target registration to both temporary package manifests; that target-only overlay is hashed in `source-input-hashes.tsv` and does not modify the selected benchmark loops. The forced-Flat comparison uses a distinct name-only Criterion group overlay (`substring_flat.rs`), also hashed there. The selected benchmark sources also match: `substring.rs` `33a9a454347da5fa679316662bc65c76ca3fb7f4c154fe29da653bf3e6a56e18`, `synchronized.rs` `9c647f9f744406475fb63ef8cef2075a315d1bf6d8179f15c590a7ad7007bbfc`. The four fixture source hashes and all remaining source/overlay hashes are in `source-input-hashes.tsv`.

The selected inputs were hashed, not assumed from matching names. Both archives produce identical fixture method-body IL: large substring `9cd579900073e0d4950c33a4272b1cbdea25f85b61cefdfb455c41de62e3fa75` (2 methods / 93 IL bytes), small substring `f5ade9596a765336c6de117eb92885ff1824f6c66dd98e4abced6c075036f828` (2 / 96), contended synchronization `fdbe05f63073638ac0a4f02908a95e260f56feb531ee800532bc3559074199a4` (5 / 298), and uncontended synchronization `a872f2982922d78e91eb4013cedf7e0caba0458c4ff0488ad06bc2948df854c4` (4 / 112). The generated fixture DLL hashes differ due build output metadata; the method-token/CIL hashes above match. The selected runtime `System.Private.CoreLib.dll` is `/usr/share/dotnet/shared/Microsoft.NETCore.App/10.0.14/System.Private.CoreLib.dll`, SHA-256 `2c4be610943dd0bf7c161e2b91cf07313a9633e7b208262a2de8210c7f991527`; the 167-file .NET 10 reference-pack hash manifest is `eb61b7b077f3a4fa655f56ed27005b801448f25e24f225cdbf30a3223f4855b6`. The 22 support `.cs` inputs and `support.csproj` match on both sides; generated `support.dll` whole-file hashes are `84aaeccdb5ecf1178eab1b83dc37029b199ff310c4c729ae054a30ffca0dca8a` and `a6e4840be5a312214b9e82aa104437dbaf5060c94b633f53a77f239a9cccd61b`, while their method-body IL hash is identical (`e1048cc4db1e4c5aed9a2b3694ef3f50cb220f5a06c522b75a235a2505b94771`, 434 methods / 20,179 IL bytes). These details and the clean standard/fresh-link executable SHA-256 values are recorded in `source-input-hashes.tsv`, `fixture-il.tsv`, and `bench-binaries.tsv`; `reproduction-artifacts.sha256` indexes the evidence manifests, profiles, and disassembly outputs. The bundle-index SHA-256 is `2ce3eacfa3c623589be22914723a25d1efed280979cf55dc7c6f6a7bf1194d3e`; the recursively hashed raw-capture index is `888bb188a0c7083f54945c0a505e809c999aa676bb41383d5f63b8c67ff2f718`.

The standard comparison binaries use `bench-fat`, `cargo bench --locked --no-run`, the Plan 32 and Plan 33 locked source trees, `--no-default-features` for ST, and `--features multithreading` for MT. Rust/Cargo are 1.95.0; .NET SDK/runtime are 10.0.114 / 10.0.14; `perf` is 7.3.8-1. The host is an AMD Ryzen 9 9900X (12 physical / 24 logical CPUs), Linux `7.3.8-arch1-1`, governor `powersave`, `perf_event_paranoid=2`. Normal timing used `taskset -c 8`, `RAYON_NUM_THREADS=4`, telemetry/no-logo disabled, and no build or validation during a timing window. CPU 8 and CPU 10 are individual physical cores; CPUs 8–11 are four distinct physical cores. The standard benchmark command shape was `<executable> --bench <exact-selector> --exact --sample-size N --warm-up-time W --measurement-time T --noplot`. The selected selector was always printed and checked; every selected row passed with no compiler/benchmark warning. Exact commands, UTC start times, Criterion homes, per-row executable hashes, sample JSON and raw logs are linked from the manifests under `/tmp/plan33-gate-repro/artifacts/`.

| Standard executable | Plan 32 SHA-256 | Plan 33 SHA-256 |
|---|---|---|
| `substring` ST | `a8975b614e5c3f54987b5208fd96ac29fa1609ae143b3588f71f673a2d477208` | `3bcbabc4dc36684fd4b3e5df3174da2c4a2dcc8ac47338657592624c7d455938` |
| `substring` MT | `db7cfacdb1237043c0e73dd59213c512f5789113f0c059ccd1fff61a5de97afb` | `25cd460db0b97502504c15c2d0c29fc33e62c5150aedfea9b96724e6f7754077` |
| `synchronized` ST | `e96aafd62b83703f99687850d653c187e77fb6006dc2d7ec01abdd920d052ddc` | `329a0e78b3c806cd837b875137d049f465d81cc19139d6a67cb1566d3fd70723` |
| `synchronized` MT | `4d4b40b40f5261ab1433455a470eae89d6df3c19992e6937321391eb9cc5db3d` | `e85e39deecb64a9466e47e612bdc4983631d060071ba7141e7e1b0333547c8a9` |

### Reproduced throughput, samples, and controls

The clean CPU-8 timing matrix has 42 selected warning-free rows: three alternating pairs `B/F`, `F/B`, `B/F` for the following exact selectors. Normal Criterion sampling was `Linear`; substring-small used a 20 s target, synchronized-uncontended used sample-size 20 / 20 s, and other rows used sample-size 30 / 15 s (all with 3 s warmup).

| Lane | Exact selector | Plan 32 median point (ms) | Plan 33 median point (ms) | Paired median delta (range) |
|---|---|---:|---:|---:|
| MT | `synchronized_contended_native_effect` | 15.197 | 16.134 | +5.83% (+5.79% to +6.36%) |
| ST | `substring_large` | 15.191 | 15.526 | +1.04% (+0.81% to +2.21%) |
| MT | `substring_large` | 26.910 | 13.603 | -49.45% (-49.53% to -49.26%) |
| ST | `substring_empty_small` | 112.520 | 113.820 | +1.26% (+0.63% to +1.33%) |
| MT | `substring_empty_small` | 115.030 | 113.170 | -1.65% (-1.68% to -1.03%) |
| ST | `synchronized_uncontended` | 63.764 | 62.989 | -1.18% (-2.02% to -1.10%) |
| MT | `synchronized_uncontended` | 68.528 | 65.290 | -4.79% (-4.86% to -4.49%) |

A forced-`Flat` sampling overlay ran the same MT large-substring fixture/work under the Criterion group name `flat/substring_large` (six warning-free rows, 30 samples, 3 s warmup, 15 s target). Its paired median was -49.09% (range -49.13% to -48.88%), 26.879 ms versus 13.684 ms. In `Linear` mode, baseline sample iteration counts were 2..60 and candidate 3..90; in `Flat`, they were 19 and 38 iterations/sample. The raw `sample.json` audit divides each sample's `time` by its actual `iters`: early-six / late-six per-body medians remain about 26.6–27.0 ms baseline versus 13.5–13.8 ms candidate in `Linear`, and about 26.7–27.1 versus 13.6–13.8 ms in `Flat`. Thus neither Criterion's estimated iteration divisor nor an early/late drift explains the split. Old Plan 33 samples, the corrected old contention samples, new `Linear` samples, and new `Flat` samples are normalized together in `sample-audit-complete.txt`.

A separate matched runner retains one prepared fixture/loader and creates a fresh VM for every timed `run_prepared` call. With 100 untimed body warmups, three alternating pairs measured 1, 10, and 50 checked bodies/sample. The MT large-substring per-body ranges were 26.36–26.63 ms baseline versus 13.49–13.86 ms candidate (1 body), 26.74–26.77 versus 13.81–13.87 ms (10 bodies), and 26.97–27.04 versus 13.80–13.89 ms (50 bodies). Every body checked exit code 0. The `repeated/manifest.csv` and body logs preserve the counts and exact executables. This excludes cold loader setup, a one-body-only artifact, or fresh-VM count as explanations: Criterion itself retains the loader but creates a fresh VM per iteration.

A second clean `bench-fat` target directory rebuilt both source archives, producing new executable SHA-256 values recorded as `rebuild-r32`/`rebuild-r33` in `bench-binaries.tsv`. Its twelve alternating rows still show MT large substring -49.32% (three-pair deltas -49.32%, -49.28%, -49.50%) and contention +6.22% (range +5.54% to +6.27%). The effect therefore follows the revision pair across different executable hashes, not one stale binary or one link layout.

Matched placement controls (20 samples, 2 s warmup, 8 s measurement, three alternating pairs) also show the contention result is affinity-dependent. On CPU 10 alone the large-substring delta is -48.99% and contention +5.80%; on four physical cores (CPU 8–11) the large-substring delta is -50.47% and contention reverses to -12.22% (10.233 ms baseline versus 8.979 ms candidate). Large substring remains faster at both placements. The one-core contention regression reproduces on a second single core, but it is not a general four-core monitor-contention regression; pinning four managed workers to one CPU includes scheduler/wakeup/fanout interactions. Raw paired rows and CPU affinity are in `placement/manifest.csv`.

### Fixed work, GC, and the substring mechanism

The fixture code is exactly 80 valid `Substring(i, 150000)` calls on a 200,000-UTF-16-unit string, expecting 12,000,000 copied units. The selector's 64 KiB threshold chooses async for all 80 calls; a diagnostic counter at the real chunk loop observes exactly 240 chunk copies on both revisions (three chunks per call), 80 buffers, zero reallocations, and a 300,000-byte maximum buffer. Across 60 loader-retained instrumented timed bodies per side, all counts stayed exact: 80 async selections, zero sync-fallback selections, 240 chunks, 12,000,000 units, 20 GC pauses and 40 fixed-point cycles. `scheduler_turns` is 181 and native `ParkTicket` wait/reprobe requests are zero on both. The small control instead records 20,000 short-copy chunks and one GC pause; the uncontended control records 20,000 successful monitor entries/exits and no GC pause. These selectors do not perform the large fixture's 20-GC workload.

The difference is the timed runtime service/wait path around that unchanged fixture. `run_prepared` constructs and tears down a new executor inside each measured body, then `BenchmarkExecutor::drop` shuts down its workers. In the Plan 32 finalizer/canonical service loop, the idle canonical-work wait is `wait_for_work(Duration::from_millis(1))`; Plan 33 replaces that bounded poll with the executor's sequenced wake ticket. Plan 33 also publishes GC-stop state through `ThreadManager::wake_source`, to which the service executor subscribes; Plan 32 only signals the retired-owner condition and its service loop discovers a GC stop on its timed retry. This wait is outside the native-effect `ParkTicket` counter, explaining why the substring body reports zero park requests while still paying for GC rendezvous polling. Plan 32's worker shutdown has a separate 1 ms quiescence/join retry; Plan 33 uses a subscription/recheck endpoint there too.

The separate, scoped repeated-diagnostic lane runs the same retained-loader/fresh-VM body after 100 warmups and captures 60 timed bodies/side for substring. Per-body medians (ranges) were:

| Diagnostic metric | Plan 32 | Plan 33 |
|---|---:|---:|
| Body elapsed time | 26.62 ms (25.38–27.81) | 13.98 ms (13.11–15.51) |
| Canonical-service idle wait calls | 20 (18–21) | 39 (37–39) |
| Time in those idle waits | 21.03 ms (18.94–22.09) | 8.37 ms (7.81–9.94) |
| Stop-the-world requests / completed | 20 / 20 | 20 / 20 |
| STW outstanding-thread probes | 19 (17–20) | 1 (1–2) |
| STW elapsed total | 11.62 ms (10.75–12.54) | 0.111 ms (0.102–0.122) |
| GC pause time / fixed-point cycles | 16.22 ms / 40 | 4.64 ms / 40 |
| Worker-shutdown timed sleeps | 1 × 1.052 ms | 0 (rare endpoint waits ≤6.3 µs) |

Plan 33 can record more short idle-wait/recheck calls because each wake returns control promptly; the reduction is in elapsed waiting, not in call count. The service idle-wait, STW and GC-pause times overlap; do not add their reductions as independent savings. The equal 20 requests, 40 fixed-point cycles, ~19 safepoint arrivals and exact string/chunk work, with STW duration dropping by about 11.5 ms/body, identify prompt GC-stop wake/reprobe as the primary mechanism for the ≈12.6 ms steady-body gap. The separately measured ~1.05 ms baseline shutdown retry is a smaller additional contribution, not a sufficient explanation by itself. These diagnostic times include scoped counters/timestamps; the uninstrumented Criterion and repeated-body timings are the performance result. Per-body raw counters and provenance are in `repeated-diagnostic/manifest.tsv`, its logs, and `repeated-diagnostic-summary.tsv`.

Flat user-instruction profiles of 600 MT substring bodies (100 warmups + 500 sampled bodies) have zero lost samples and near-identical event totals: 128.865 billion baseline versus 129.427 billion candidate. The largest flat symbol shares are object registration (31.00% vs 31.38%), object-registry removal (30.64% vs 30.84%), and `DefaultHasher::write` (29.31% vs 27.99%). This is consistent with the exact managed/allocation work being unchanged, not a missing substring. Sampling callchains were denied under `perf_event_paranoid=2`; flat reports are retained at `profiles/*-flat-report.txt`. Fresh-link disassembly/symbol sizes show `substring_async`'s closure is 0x10d3 bytes on both sides, while `Executor::run_inner` is 0x258a baseline and 0x1e62 candidate and the new candidate wake helpers are present (`WakeEndpoint::wait` 0x3b9, `WakeSource::notify` 0x5db). The changed executor code is real, but exact work and STW instrumentation locate the observed substring benefit in wakeable GC/service waits rather than fewer copies or fewer GC cycles. Disassembly and symbol-table outputs are hash-indexed in `disassembly-hashes.tsv` and `symbol-sizes.tsv`.

### Fixed-work and contention attribution

The fixed-work matrix has 14 exact `--bench <selector> --exact --test` rows (five one-body processes/side/workload), with instructions and task-clock from `perf stat`, and matching process-level context-switch counts from `getrusage` in `fixed-work-context/manifest.csv`. It covers MT contention, ST/MT large substring, ST/MT small substring, and ST/MT uncontended sync. This fixed process path includes fixture-loader setup before its single body; it is a fixed-work counter lane, not the Criterion timer. Candidate/Plan 32 instruction counts differ by at most 0.26% in this matrix. Selected examples: MT contention 912,249,624 vs 913,745,905 instructions (+0.16%) and 5,235 vs 7,181 voluntary+involuntary process context switches/body; MT large substring 1,025,190,054 vs 1,024,594,008 instructions (-0.06%) and 849 vs 720 context switches/body. The corresponding fixed process task-clock is 132.06 vs 131.00 ms for contention and 124.78 vs 124.61 ms for MT substring; loader/startup is included. The first perf command's `context-switches:u` and `cpu-migrations:u` values were zero because it constrained every event to user mode; those were not treated as host context-switch measurements. The context-switch values above are from process `getrusage`, with CPU 8 affinity (so migrations are excluded by construction).

An independent 100-warmup / 250-measured-body hardware-counter lane confirms the difference between work and scheduler cost. Per process (median of three pairs), MT substring retires 75.72b vs 75.99b instructions, 24.89b vs 24.65b cycles, and 5.029 vs 4.992 s user task-clock; its measured body medians remain about 27.14 vs 14.12 ms. Contention retires 38.39b vs 38.68b instructions but uses 19.26b vs 21.51b cycles and 5.967 vs 7.129 s user task-clock, with measured body medians 18.08 vs 20.28 ms in that warmed runner. Thus contention is not slower because the guest fixture does materially more work; on the one-core placement it uses more host cycles/scheduling work. The exact event counts and 3 paired captures are in `cycles/manifest.csv` and its logs.

The final repeated-diagnostic contention lane (30 timed bodies/side after 100 warmups) separates waits and lock/fanout activity. Baseline medians were 2,875 poll actions/reprobes, 2,870 physical monitor-condvar returns, 6,739 `SyncBlockOps::try_enter` calls (1,000 acquired / 5,739 contended), and 1,000 exits. Candidate medians were 2,993 `ParkTicket` waits/reprobes, 3,010 endpoint-condvar returns (all notified), 6,975 try-enter calls (1,000 acquired / 5,975 contended), and 1,000 exits. The outer Plan 32 poll-action return count is kept separate from the physical condvar-return count (five additional initializer returns per body); it is not doubled.

The candidate's source notification accounting is a separate counter family, not the VM monitor-attempt count: 1,046 source CAS attempts/body; 5–11 were successful no-subscriber `compare_exchange(0, 0)` results and 1,035–1,041 observed subscribers and proceeded to snapshot/fanout. This ordering RMW is required by the subscribe/recheck handshake, not a monitor-lock CAS. The same run records about 1,037 source snapshots, 3,024 endpoint fanouts, 100.5 callback fanouts, 3,124 source-lock attempts, and 13,169 endpoint-lock attempts. The scoped acquisition-time totals are about 68 µs source-lock and 286 µs endpoint-lock/body; they include diagnostic timestamp/atomic overhead and are not production lock-hold times. Candidate retired-owner service medians are five serve calls, 16 loop turns and 11 host waits versus five / five / five on Plan 32. GC detach counters are zero on both; this fixture does not trigger GC. The full source/endpoint/retired counters and ranges are in `repeated-diagnostic-summary.tsv`; these counts do not isolate one single contention cost.

### Interim gate decision after the clean replay

The apparent MT `substring_large` discrepancy is reproduced across clean archives, sampling modes, independent rebuilds, placements, one-body and repeated-body samples, and is now explained by reduced GC-stop rendezvous latency with identical fixture work. The one-core synchronized contention slowdown also reproduces (+5.83% on CPU 8, +5.80% on CPU 10; the independent rebuild is +6.22%), and the placement control reverses it on four physical cores (-12.22%). Diagnostics show modestly more endpoint waits/try-enter failures, higher user cycles/task-clock and more process context switches on one core, but do not yet isolate source/endpoint fanout, retired-owner servicing, or single-core scheduling cost as the unique cause. The clean replay made no runtime change and left the gate open at that point. The [later maintainer disposition](#maintainer-disposition) closed it by acceptance.

## Evidence status at the recheck

The clean replay explains the large-substring speedup as reduced GC rendezvous latency after Plan 33 made the idle finalizer service wakeable by GC-stop notifications; measured fixture, chunk and GC work is unchanged. The MT synchronized contention slowdown remained repeatable on a one-core affinity and its source/endpoint fanout cost was not isolated, although it reversed on four physical cores. The recheck did not demonstrate a fix for the slowdown. The recheck below did not identify a safe, isolated candidate; no runtime change or performance tradeoff was accepted at that time, pending maintainer review.

## Frozen-source contention recheck

### Source and archive freeze

At recheck entry the worktree was clean at `f6bf67ec67f6ca967ef4d30440c7b3109924b933`, whose parent is the frozen Plan 33 implementation `3641de81b8434789b691206a5ee66133564e2e39`. The live tree is documentation-only relative to that runtime source. The Plan 33 root tree hash is `8762a2b4087610677fff55451a7cf9c8afd5611a`; `crates/dotnet-vm/src` is `28b7e04f85c150ed966e9a064734f0cff2bcaee9`, and `crates/dotnet-vm-ops/src` is `e9439e0d70d7423cae3da0d9adec5c0b8ceb29c1`. The runtime diff hash from Plan 33 to the live entry tree is the empty-patch SHA-256 `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`. No runtime code was changed in this step; the validated source remains exactly the frozen Plan 33 revision, not an uncommitted candidate.

Fresh `git archive` exports again match the recorded archive hashes: Plan 32 `4d631885` is `f3e0e9266e66cae42156c80a36bf42139739f14a994879a800905f0152607d59`, and frozen Plan 33 `3641de81` is `3cf90e96d0075d4c6090374554e1fd5fe56ef7014ef5f313b5b61f3b3142202e`. Their original lockfiles were retained unchanged (SHA-256 `cc89f4696e9a25d0206b710f051da06fd01694f69b1e4a18bdb43c25bbad5de2` / `2e617b744f270314ef9aa38f923b21c742509d312ef867d18bf93194284b218d`). The selected benchmark library, runner, fixture registry and managed sources were hashed and overlaid identically onto both detached archive trees; the Plan 32 tree was not checked out in the main worktree. The common benchmark hashes and every ST/MT executable hash are in `/tmp/plan33-recheck/evidence/recheck-manifest.txt` (manifest SHA-256 `fb03d985eb4e6b12a6afc2aa68be0208dd1b6a97b7f3dfb1fe3ea3b5cfcd69d9`). The existing fixture-method IL, support assembly, .NET CoreLib and input provenance in the earlier archive replay remains applicable.

### Alternating benchmark results

Both sides were built from their locked source archives with `bench-fat`, Rust/Cargo 1.95.0, .NET SDK/runtime 10.0.114/10.0.14. Exact fixture selectors were prewarmed before timing; no compile or validation ran during a sample. Each standard row used 20 Criterion samples, 2 s warmup, 5 s target, CPU 8, `RAYON_NUM_THREADS=4`, exact selection, and three alternating pairs in `B/F`, `F/B`, `B/F` order. The MT large-substring row was rerun as all three pairs with 20 samples, 3 s warmup and 12 s target after its initial 5 s baseline samples warned that they could not complete 20 samples; only the warning-free longer capture is reported. Each selector reported its exact ID and every measured body returned the checked exit code. Values are the mean of three per-run Criterion point estimates; the paired delta is the median and range of each ordered pair. Lower time is better.

| Lane / placement | Exact selector | Plan 32 mean (ms) | Frozen 33 mean (ms) | Paired median Δ (range) |
|---|---|---:|---:|---:|
| MT / CPU 8 | `synchronized_contended_native_effect` | 15.230 | 16.069 | **+5.67%** (+5.10% to +5.74%) |
| MT / CPU 8 | `synchronized_uncontended` | 67.860 | 65.433 | -3.76% (-3.89% to -3.08%) |
| MT / CPU 8 | `event_ready` | 13.838 | 12.845 | -7.30% (-7.36% to -6.88%) |
| MT / CPU 8 | `event_handoff` | 7.013 | 6.215 | -11.43% (-11.46% to -11.24%) |
| MT / CPU 8 | `worker_join` | 10.024 | 9.131 | -8.94% (-8.99% to -8.79%) |
| MT / CPU 8 | `substring_large` | 26.885 | 13.644 | -49.26% (-49.30% to -49.18%) |
| MT / CPU 8 | `substring_empty_small` | 115.093 | 113.827 | -1.04% (-1.51% to -0.75%) |
| MT / CPUs 8–11 | `synchronized_contended_native_effect` | 10.252 | 8.982 | -12.13% (-13.09% to -11.92%) |
| ST / CPU 8 | `synchronized_uncontended` | 63.404 | 62.968 | -0.69% (-1.80% to +0.45%) |
| ST / CPU 8 | `event_ready` | 12.532 | 12.644 | +0.78% (+0.71% to +1.21%) |
| ST / CPU 8 | `substring_large` | 14.154 | 14.179 | -0.22% (-0.84% to +1.60%) |
| ST / CPU 8 | `substring_empty_small` | 112.513 | 112.423 | -0.22% (-0.78% to +0.77%) |

The contended fixture requires managed `Thread` and is correctly unsupported in the no-features ST configuration; its failed ST prewarm was excluded rather than treated as a timing result. The four-core run used four distinct physical cores (CPU 8–11). The sign reversal establishes placement sensitivity for this fixture, not which part of scheduling or fanout accounts for it. The ST controls were broadly flat, and MT ready event, event handoff and Join improved in these runs. None isolates the contention cost.

A fixed-work five-process `perf stat -r 5 -e instructions:u` lane on the exact MT contention selector measured **912,198,973** Plan 32 instructions and **913,556,988** Plan 33 instructions (**+0.149%**, counter variation ±0.03%). The test body verifies the same 1,000 successful entries and no overlap. This small change in retired instructions is not evidence of more guest work commensurate with the roughly 0.84 ms gap between the Criterion means. Process elapsed time here includes setup/teardown and is not substituted for Criterion timing. The full paired text logs, per-side Criterion homes (including sample and estimate JSON), fixed-work outputs, source input hashes and executable hashes are under `/tmp/plan33-recheck/evidence/` and `/tmp/plan33-recheck/criterion*`.

### Idle, deadline, GC-stop, and mechanism controls

The prior archived idle comparison remains the Plan 32 polling adapter against frozen Plan 33: finite 250 ms waits made 24 polling returns plus one deadline return versus exactly one deadline return; infinite waits made 25 poll returns versus exactly one notified return. The current exact `wake::tests::wake_endpoint_quiet_wait_windows` control passed 1/1 with zero ignored in both ST and MT. With output enabled it recorded ST finite 250.071 ms / one deadline return and infinite 250.145 ms / one notified return; MT finite 250.066 ms / one deadline return and infinite 250.130 ms / one notified return. No close or spurious return occurred. Original absolute deadlines remain the condition; a wake only requests another authoritative probe.

The warning-free paired MT large-substring capture reproduces the approximately 49% result with identical fixture and selection. The existing fixed-work and repeated-diagnostic audit attributes that delta to the GC/service rendezvous, not missing string work: both sides select async for all 80 copies, execute 240 chunks / 12,000,000 units, and complete the same 20 stop requests and 40 fixed-point cycles. In the instrumented 60-body diagnostic, STW elapsed falls from 11.62 ms to 0.111 ms and measured GC pause time from 16.22 ms to 4.64 ms; these elapsed values overlap and are not added as separate savings. The wakeable service/GC-stop handoff is the supported explanation; no copy, allocation, selector, or collection-count reduction is claimed.

The contention diagnostics still do not isolate a removable production cost. The earlier repeated-diagnostic lane found roughly 2,875 poll actions versus 2,993 park/reprobes, 6,739 versus 6,975 `SyncBlockOps::try_enter` attempts, and 3,024 endpoint fanouts/body; scoped source/endpoint lock times include diagnostic timestamp/atomic overhead. SmallVec already removed the observed inline notification-snapshot allocation. The remaining source snapshot, endpoint lock/fanout and single-CPU scheduling costs are coupled in this fixture, and the four-core reversal confirms placement sensitivity. No isolated candidate was justified or measured. Replacing the required zero-to-zero release RMW with a load can recreate the lost-wake race; skipping notification to subscribed endpoints or restoring periodic polling would weaken progress or deadline behavior, not constitute a valid ablation. The recheck left the runtime unchanged and referred the tradeoff to the maintainer rather than claiming a fix.

### Correctness and feature validation

- `bash scripts/check_async_vm_workflows.sh synchronized` passed its exact ST/MT native selectors and synchronized CLR fixtures; every guarded invocation was `1 passed, 0 failed, 0 ignored`.
- `./check.sh --fast` passed no-features **1,249/1,249** (66 existing skips), MT **1,617/1,617** (6 skips), and MT `validation-all` **1,633/1,633** (5 skips). This includes the affected event, Join, synchronized, GC/finalizer and CLR differential fixture matrix; no new test was ignored.
- CI Loom STW passed **12/12**, worker registry **12/12**, and shared tables **2/2**, all with zero skips; Loom MT all-target `cargo check` passed.
- The pinned `nightly-2026-05-27` Tree Borrows rooted-wait selectors each passed **1/1, 0 failed, 0 ignored** under `-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks`: ST `condition_wait_executor_runs_pending_finalizer_before_resuming`; MT `monitor_wait_parks_outside_mutation_during_collection`, `event_wait_notification_to_authoritative_reprobe_latency_samples`, `condition_wait_foreign_monitor_owner_survives_collection`, `monitor_static_timed_wait_survives_collection_and_writes_result`, and `event_wait_deadline_survives_collection`. Miri reports its existing upstream bitvec/crossbeam integer-to-pointer warnings; these are not test failures and no repository test was ignored.

The raw build, timing, counter, idle/deadline, Loom, Miri and feature logs are indexed in `/tmp/plan33-recheck/evidence/recheck-manifest.txt`; its SHA-256 is recorded above. At this recheck Plan 33 was implementation-complete. The performance gate was still pending the [maintainer disposition](#maintainer-disposition) below.

## Maintainer disposition

On 2026-12-13 the maintainer explicitly accepted the unresolved one-core contention tradeoff (+5.67% on CPU 8 against Plan 32, versus -12.13% on four physical cores) and authorized closing the performance gate and proceeding with the frozen Plan 33 source. The mechanism is still not uniquely attributed; the decision is an acceptance of the observed regression, not a claim that it was repaired. The wake ordering, authoritative probes, original deadlines and GC/service progress remain required. No runtime change accompanies the decision.
