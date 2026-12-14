# Native effect request handoff

## Source and ownership

The immediate predecessor is `8b02870a36554d43b50c2d82aa33c65bb68b4ac7`. The runtime and
test diff for the four affected Rust files has SHA-256
`8de779631c0963e2c6541247cb742472341ec6d831997beb74e6e4da2d9e2b1a`. The timed candidate's
patch is archived under `target/perf-traces/35/handoff/build/candidate.patch`, SHA-256
`0aa91fa41e8ecd43cbdbdc4696d38b837b087d193d996fff11e8dd7abf925c68`; the subsequent
differences are an invariant comment and test-only changes, not production behavior.

After a poll returns, the adapter is removed and access/scope discipline is validated. A single
`AfterPoll(true)` transition moves the request and generation out of control while entering the
matching awaiting-reply state. The poll returns the typed request to the driver; yield instead
returns control to idle without a reply. The driver no longer announces a kind and separately
takes a payload. Reply kind/generation validation, live native activation/segment validation,
finite grants, and root-set ownership remain unchanged. Park tickets and wait registration
ownership remain for the next slice.

## Correctness validation

- `cargo test -p dotnet-vm-ops --no-default-features` passed 29 unit tests and 13 compile-fail
  doctests; the MT equivalent with `--features multithreading` passed 30 unit tests and 13
  doctests. The subsequently added `monitor_requests_transfer_payload_and_preserve_reply_identity`
  passed in each lane. `cargo test -p dotnet-intrinsics-string --no-default-features` passed all
  11 tests. The string crate does not expose its own `multithreading` feature.
- `python3 scripts/check_vm_effects_compile_fail.py` and the same command with `multithreading`
  each checked the positive control and all 13 diagnostics. The exhaustive control table covers
  all seven requests, every state/event pair, stale/wrong/duplicate replies, generation exhaustion
  and state preservation; direct polls cover payload transfer, unregistered `Pending`, yields,
  grant exhaustion and terminal ownership cleanup.
- `bash scripts/check_committed_invocations.sh` passed its nine exact selectors in both ST and MT,
  native and Tree Borrows, including forced GC, one-time completion and abort without reply.
- The complete `executor::native_substring_tests::condition_wait_tests::` native filter passed
  36 ST and 78 MT tests, including real-deadline and wake cases. The exact selectors
  `native_operation_destination_is_segment_bound_and_single_use`,
  `native_capture_destination_does_not_match_a_stale_same_depth_frame`,
  `native_activation_rejects_reply_from_wrong_root_set`,
  `native_error_retires_initializer_frame_before_future_drop`, and
  `native_future_owner_revokes_control_before_drop` passed in both lanes.
- With `nightly-2026-05-27`, `RAYON_NUM_THREADS=1`, and
  `MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks'`, exact
  `executor::native_substring_tests::` rows passed in both lanes:
  `native_activation_nested_return_is_copied`, `native_activation_managed_calls_through_frames`,
  `native_activation_rejects_reply_from_wrong_root_set`,
  `native_initializer_child_cleanup_precedes_outer_filter`, and
  `native_future_owner_revokes_control_before_drop`. Under the same prefix,
  `condition_wait_tests::monitor_heap_byref_survives_stop_before_dispatch` and
  `condition_wait_tests::condition_wait_executor_runs_pending_finalizer_before_resuming` passed
  in both lanes. MT additionally passed `native_activation_foreign_child_return_survives_collection`,
  `native_initializer_wait_rechecks_cycle_after_real_collection`, and the condition-wait rows
  `monitor_wait_parks_outside_mutation_during_collection`,
  `event_wait_notification_to_authoritative_reprobe_latency_samples`,
  `condition_wait_deadline_survives_real_collection`, and
  `condition_wait_foreign_monitor_owner_survives_collection`. The MT cross-arena byref rows
  `native_foreign_byref_owner_survives_collection_and_child_call` and
  `native_cross_arena_byref_owner_survives_collection_and_child_call` also passed. Every row was
  checked for exactly one pass, zero failures and zero ignored tests.
- The Plan 30 `executor::native_substring_tests::ordinary_managed_invocations_do_not_allocate_native_state`
  control passed as an exact native and Tree Borrows singleton in ST and MT. Its native positive
  control creates a future and root set; the ordinary managed call adds neither.
- `cargo clippy -p dotnet-vm-ops -p dotnet-intrinsics-string --all-targets --no-default-features
  -- -D warnings` passed. Adding `dotnet-vm` reports two pre-existing lints in
  `intrinsics/mod.rs::publish_constructor_home` and `selected_sync_backend`; neither is part of
  this handoff. No Loom rows were rerun: no shared synchronization, wake arbitration, or park
  ownership changed.

## Matched performance

Uninstrumented `bench-fat` binaries were built from the immediate predecessor and candidate in
both `--no-default-features` (ST) and `--no-default-features --features multithreading` (MT).
The separately retained post-33 executable is the Plan 34 reference. Builds used Rust/Cargo
1.95.0, .NET SDK 10.0.114, and the same verified support assembly (SHA-256
`d12de4a6a4c5a5e949a4e8de6dd125cc859cde0c434f7b4c9f850ada90c11cc5`); every newly built
executable contains those exact bytes. All selected fixture DLL, dependency and runtimeconfig
hashes match the retained Plan 34 manifest before prewarming, after prewarming, and after timing.
All exact IDs were prewarmed on every compared side. The Ryzen 9 9900X host used CPU 8,
`RAYON_NUM_THREADS=4`, and the `powersave` governor. There were no validation builds or tests
during timing. The maximum five-second whole-host busy sample was 24.48%, in the first MT
`dispatch` candidate capture; all other records also passed the 35% host-quality threshold.

The 76 fresh Criterion records, their binary hashes, mean estimates/95% confidence intervals,
commands, per-capture utilization, and raw logs are in `target/perf-traces/35/handoff/`. Each
capture was warning-free and used an exact selector with `--warm-up-time 2 --noplot`. The four
`end_to_end` call-boundary cases used sample size 10 and 24-second targets (36 for `stack`).
For each case/lane, the first capture order was post-33, candidate, predecessor and the second
was reversed. Deltas below are candidate mean versus the indicated matched side, not pooled:

| ID | Lane | vs predecessor r1 / r2 | vs post-33 r1 / r2 |
|---|---|---:|---:|
| `dispatch` | ST | -0.66% / -0.38% | -1.66% / -0.92% |
| `stack` | ST | -1.08% / -1.19% | -1.60% / -0.87% |
| `reflection` | ST | +0.04% / +0.49% | -0.39% / -0.85% |
| `string` | ST | -7.18% / -7.42% | -0.39% / +0.14% |
| `dispatch` | MT | +0.09% / +1.87% | -0.07% / +1.42% |
| `stack` | MT | +0.50% / -0.60% | +0.30% / -0.70% |
| `reflection` | MT | +1.14% / +0.12% | +0.89% / -0.06% |
| `string` | MT | +0.77% / -0.15% | -0.02% / +0.53% |

The previously accepted ST string cost is not present in these candidate captures relative to
post-33. The isolated +1.87% MT dispatch repeat does not repeat in the other matched pair.

The migrated wait branches were checked against the immediate predecessor with reversed
predecessor/candidate order, the same setup, and fresh homes. `event_ready`, `event_handoff`,
`worker_join`, and `synchronized_contended_native_effect` used sample size 10 and 24-second
targets; `synchronized_uncontended` used sample size 20 and 20 seconds. Handoff, join and
contended synchronized are MT-only. No wake mechanics changed, so the four-core contention
comparison for wake changes was not applicable.

| ID | Lane | vs predecessor r1 / r2 |
|---|---|---:|
| `event_ready` | ST | +0.04% / -0.64% |
| `event_ready` | MT | +0.36% / +0.89% |
| `event_handoff` | MT | -2.79% / -0.03% |
| `worker_join` | MT | -0.12% / +0.04% |
| `synchronized_uncontended` | ST | -2.80% / -1.39% |
| `synchronized_uncontended` | MT | -2.79% / -0.67% |
| `synchronized_contended_native_effect` | MT | -0.69% / -1.04% |

The pending park-ticket and sleep-plan handoffs are unchanged. Full shared-feature CI and
`./check.sh --fast` remain combined-tree gates; this slice ran the targeted controls above.

The same interleaved run also measured the cycle-corrected predecessor against post-33. It did not
compare it against the retained-stage slice's immediate predecessor (`a37cf015`). The corrected
predecessor versus post-33 means were, in r1 / r2, ST `dispatch` -1.01% / -0.55%,
`stack` -0.52% / +0.32%, `reflection` -0.43% / -1.33%, `string` +7.32% / +8.17%; MT
`dispatch` -0.16% / -0.44%, `stack` -0.19% / -0.10%, `reflection` -0.25% / -0.18%, and
`string` -0.79% / +0.68%. The ST string cost belongs to the previously accepted retained-stage
tradeoff; the current candidate's matched results above do not repeat it.
