# Plan 33 scheduling exit evidence

**Status: exit not demonstrated.** The corrected MT `synchronized_contended_native_effect`
candidate is **6.26% slower by paired median** (range **+6.15% to +6.40%**) against the Plan 32
archive. The pre-fix capture was **+5.97%** (range **+5.86% to +6.03%**). No performance tradeoff
is accepted.

A single-publication model of the production endpoint and source exposed a lost wake: the old
zero-subscriber acquire load could miss subscription while the waiter missed an atomic predicate
publication. The source now uses a releasing zero-to-zero RMW paired with an acquiring subscriber
RMW. Retired owners also used to wake themselves when an exclusion probe took the lock but found no
work; they now subscribe and recheck only on contention. GC stop detaches per-wait host subscriptions
while leaving the guest wait state and roots intact, and the former initializer condvar and monitor
release epoch are gone. Canonical startup waiting now enters a GC safe point when requested, even
before the service is ready. The historical capture and validation logs below are preserved as such.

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

The complete full-matrix capture has **126 selected Criterion rows**: 21 exact workloads, each with three baseline/final pairs, ST and MT where applicable. Its manifest, per-row estimates/95% CIs and raw output are in `/tmp/plan33-perf/protocol-m-full/`. ST was built with `--no-default-features`; MT with `--features multithreading`. The profile is `bench-fat`; benchmark binaries and fixtures were built and exact selectors prewarmed before timing. Each selected command used CPU affinity 8, `RAYON_NUM_THREADS=4`, warmup 3 s, sample size 30 and alternating `B/F`, `F/B`, `B/F` order. The default target was 15 s; `async_await` and `substring_empty_small` used 20 s, and `synchronized_uncontended` used sample size 20 / 20 s after the sample-size-30 attempts warned. The selected rows are warning-free; warning-bearing attempts are retained but excluded from the selected manifest. No validation build ran during any timing window.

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

The MT `substring_large` Criterion result is an unexplained apparent 49% speedup, not evidence that the candidate does less work. IL and fixture source were byte-identical. Fixed-work instructions differ by only +0.140%, DHAT reports 459,475,935 B / 969,052 blocks baseline vs 459,477,868 B / 969,077 blocks candidate, and a separate fixed-work `perf stat -r5` elapsed sample was about 7.3% lower, not 49%. Do not attribute the Criterion magnitude to polling removal without further explanation.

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

## Evidence status

The corrected capture confirms a repeatable **+6.26%** MT synchronized contention slowdown despite
near-identical fixed-work instruction counts. Its source/endpoint fanout lock cost is not resolved,
and the earlier MT large-substring speedup remains unexplained and is not credited. **Exit remains
not demonstrated** and no tradeoff is accepted. Investigate the synchronized contention regression
and explain the large-substring result before changing this status.
