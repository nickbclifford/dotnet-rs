# Direct park-ticket handoff

## Source and ownership

The predecessor is `f5d3ad567b0f6b730ec0cb0f0f42fe78776762d3`. The candidate runtime and
focused-test patch is retained at `target/perf-traces/35/park/build/candidate.patch`, SHA-256
`ca0a47b48c7344328a2f859bfda56dd54c750bf4e056026632933ef5f9aafafb`. The native driver now
returns the ticket on its own transition; ordinary instruction handlers retain `StepResult`.
The executor holds either a before-sleep ticket and its sampled sequence or a post-sleep
registration identity, and the sleep action consumes the ticket. The engine still owns the
registration, and reentry validates identity before advancing the authoritative condition probe.
The endpoint, subscriptions, sequence sampling, deadlines, and service boundaries are unchanged.
The stale-ticket regression exercises an actual consumed sleep plan after a notified sequence.

## Correctness validation

- The exact `executor::native_substring_tests::condition_wait_tests::` selectors
  `parked_tickets_reject_suspended_retired_and_reused_depth_registrations` and
  `park_abort_at_pre_sleep_boundary_preserves_deadline_and_drains_registration` each passed in ST
  and MT; `condition_wait_spurious_and_duplicate_wakes_only_trigger_rechecks` passed in its
  supported MT lane. Commands used `cargo test -p dotnet-vm --lib --no-default-features`,
  `--features multithreading` for MT, `-- --exact --test-threads=1`, and an outer 180-second real
  timeout for every invocation. `condition_wait_executor_runs_pending_finalizer_before_resuming`
  also passed exactly in both lanes.
- Pinned `nightly-2026-05-27` Tree Borrows, with `RAYON_NUM_THREADS=1` and
  `MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks'`, passed the exact
  CI cross-arena `condition_wait_tests::` selectors `monitor_heap_byref_survives_stop_before_dispatch`
  and `condition_wait_executor_runs_pending_finalizer_before_resuming` in both lanes. MT also passed
  `monitor_wait_parks_outside_mutation_during_collection`,
  `event_wait_notification_to_authoritative_reprobe_latency_samples`,
  `finalizer_wait_rechecks_after_another_owner_finishes`,
  `condition_wait_deadline_survives_real_collection`, and
  `condition_wait_foreign_monitor_owner_survives_collection`. Each used the full prefix above,
  `cargo miri test -p dotnet-vm --lib --no-default-features`, `--exact --test-threads=1`, a real
  1800-second timeout, and exactly one pass with no failures or ignored tests.
- The CI Loom commands in `docs/CI.md` passed: `loom_stw` 12/12, `loom_workers` 12/12, and
  `loom_shared_tables` 2/2, plus the MT all-targets Loom check. The runtime does not change
  synchronization primitives or wake arbitration.
- `./check.sh --fast` passed: ST 1252/1252 (66 skipped), MT 1623/1623 (6 skipped), and MT
  `validation-all` 1639/1639 (5 skipped). Two predecessor clippy errors described in the previous
  handoff evidence were corrected so the combined check could run.

## Matched performance

After the maintainer confirmed the host was available, uninstrumented `bench-fat` ST and MT
binaries were compared with the enabled effect-handoff predecessor and the post-33 reference.
All executables contained the retained support assembly (SHA-256
`d12de4a6a4c5a5e949a4e8de6dd125cc859cde0c434f7b4c9f850ada90c11cc5`). Rust/Cargo 1.95.0,
.NET SDK 10.0.114, the Ryzen 9 9900X host, CPU 8, `RAYON_NUM_THREADS=4` and the retained fixture
manifest matched the preceding captures. All exact IDs were prewarmed on each side; fixture hashes
were checked before and after prewarm and timing. An initial prewarm rebuilt two DLLs because the
detached candidate source had newer timestamps; that attempt was rejected, the DLLs were restored
from the verified post-33 fixture archive, and detached fixture source timestamps were made older
before the successful prewarm. No build or test ran during the selected timing captures.

The 30 warning-free captures, exact commands, binary hashes, estimates and 95% confidence intervals,
raw logs, fixture verification and sampled host utilization are retained in
`target/perf-traces/35/park/`. Each side used a fresh Criterion home, an exact selector and a
2-second warmup; handoff, join and contention used 10 samples and 24-second targets, and
uncontended used 20 samples and 20-second targets. The first order was post-33, candidate,
predecessor; the second was reversed. Maximum five-second whole-host busy was 16.56%. Deltas are
candidate mean versus the indicated matched side, not pooled:

| ID | Lane | vs predecessor r1 / r2 | vs post-33 r1 / r2 |
|---|---|---:|---:|
| `event_handoff` | MT | -0.36% / -0.17% | -0.25% / +0.08% |
| `worker_join` | MT | -0.05% / +0.18% | -0.27% / +0.40% |
| `synchronized_uncontended` | ST | -1.32% / -1.96% | -0.58% / -0.34% |
| `synchronized_uncontended` | MT | +0.17% / +0.40% | -3.28% / -1.55% |
| `synchronized_contended_native_effect` | MT | +0.09% / -0.29% | -1.05% / -0.77% |

No repeatable regression appears in these comparisons. Wake mechanics did not change, so the
additional four-physical-core comparison for wake changes was not applicable.
