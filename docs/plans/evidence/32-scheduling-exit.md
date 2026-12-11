# Plan 32 scheduling exit evidence

**Validation date:** 2026-12-11. Runtime candidate: `669b10b849e8f46709cb5560318fbded037eb64f`. The source-level validation patch is the four-file diff to `diff_harness.rs`, `pointer_provenance_tests.rs`, `ARCHITECTURE.md`, and `async_dispatch_probe.rs`, SHA-256 `6459344098df0dda2acfefaa8f2d667b2bf57af395e0c3c1c097ad02e1658d3a`. The candidate runtime source is unchanged from that commit; those exit-gate edits add differential registrations, update transition-observing tests/probes, and document the implemented boundary.

Immediate Plan 32 slice trees were `416e7def8f526024ceab0d2c2044d68530e2e5e2` (merged Plan 31), `04a905911e92839caca72a862870426455d9f3df`, `7919469f422973f60cac903f08e60e8acd7a2941`, and `669b10b849e8f46709cb5560318fbded037eb64f`; Plan 28 is `44b2efcb73b7fea7e2a4a36214f0b5bde0306e3b`.

The initial results below apply to that archived candidate. The [merge-tree checks](#merge-tree-checks) cover the subsequent runtime corrections; the archived timings are not presented as measurements of the merge tree.

## Correctness and CI gates

| Gate | Result |
|---|---|
| `./check.sh --fast` | Pass: ST 1,241/1,241, MT 1,597/1,597, MT `validation-all` 1,613/1,613 (66, 6, and 5 skipped respectively). |
| `./check.sh --full` | Pass in 849.7 s, including four build-script regression probes and the complete feature matrix. Counts: no features 1,241; MT 1,597; SIMD 1,241; MT+SIMD 1,597; generic-constraint-validation 1,248; memory-validation 1,246; metadata-validation 1,241; MT+memory-validation 1,605; MT+validation-all 1,613; fuzzing 943. Optional guards passed: `bench-instrumentation` 1,603, `heap-diagnostics` 1,596, and `deadlock-diagnostics` 470 tests. |
| Formatting/build-script probe | All four probes passed; `cargo fmt --check` and `git diff --check` are recorded with the final documentation validation below. |

Exact CLR differential selections were listed before execution and had nonzero counts. ST passed 10/10 and MT passed 15/15. ST ran `nested_filter_42`, `nested_filter_byref`, `nested_filter_rethrow`, `exceptions_filter_throws_keeps_original`, `finalizer_collect`, `finalizer_after_entrypoint`, `finalizer_thread_static_identity`, `finalizer_monitor_wrong_owner`, `finalizer_lock_deferral`, and `finalizer_cctor_deferral` against the CLR. MT passed those same 10 plus `threading_sleep_gc_42`, `threading_monitor_wait_threads`, `threading_event_workers`, `canonical_join_race_mt_42`, and `finalizer_wait_producer`. ST deadlock scenarios were not treated as CLR success fixtures.

## Miri, Loom, diagnostics, and replay

Pinned `nightly-2026-05-27` Tree Borrows runs used `-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks`. The Miri test-binary listing was checked in both feature configurations before the nonempty exact selections were rerun.

- ST passed all six applicable exact selections: `parked_tickets_reject_suspended_retired_and_reused_depth_registrations`, `park_abort_at_pre_sleep_boundary_preserves_deadline_and_drains_registration`, `parked_finalizer_interrupts_caller_after_its_wake_is_delivered`, `condition_wait_executor_runs_pending_finalizer_before_resuming`, `native_capture_filters_and_child_cleanup_precede_outer_search`, and `finalizer_preserves_filter_and_suspended_native_context`.
- MT passed those applicable cases plus `monitor_wait_parks_outside_mutation_during_collection`, `finalizer_wait_rechecks_after_another_owner_finishes`, `dedicated_finalizer_thread_claims_runs_and_completes_collected_finalizer`, and `finalizer_segment_resolves_parked_homes_and_preserves_serials`. Active-lease teardown also passed the exact `executor_normal_teardown_active_lease`, `executor_extracted_teardown_active_lease`, and `executor_unwind_teardown_active_lease` selections.
- `canonical_homing_finalizer_wait_and_join_race` was attempted under Miri but is not Miri-compatible: its test invokes `dotnet build`, which reaches unsupported `posix_spawnattr_init`. It passes natively and in the bounded MT race runs below. Miri emitted upstream integer-to-pointer warnings in bitvec/crossbeam; the selected tests passed.
- The synchronization premise was unchanged; the three production Loom gates were run anyway with `DOTNET_SKIP_BUILD=1 RUSTFLAGS="--cfg loom"`: `loom_stw` 8/8, `loom_workers` 10/10, and `loom_shared_tables` 2/2. Loom MT `cargo check -p dotnet-vm --features multithreading --all-targets` passed.
- Full-check diagnostic/fuzz-feature selections passed. The CI corpus verifier passed with tracked/nonempty corpora and matching libFuzzer counts: `fuzz_managed_ptr_roundtrip` 129 seeds / 182 executions; `fuzz_managed_ptr_offset` 171 / 172; `fuzz_raw_memory_access` 18 / 19; `fuzz_executor` 263 / 527. Toolchain was cargo-fuzz 0.13.1 and `ASAN_OPTIONS=detect_leaks=0`.

Eight exact MT race/wait selections were verified nonempty and passed three consecutive bounded runs (24/24): `park_abort_at_pre_sleep_boundary_preserves_deadline_and_drains_registration`, `parked_tickets_reject_suspended_retired_and_reused_depth_registrations`, `parked_finalizer_interrupts_caller_after_its_wake_is_delivered`, `retired_owner_remains_registered_while_other_arena_has_queued_finalizer`, `finalizer_wait_rechecks_after_another_owner_finishes`, `pool_worker_parks_participates_in_gc_reuses_executor_and_shuts_down`, `canonical_homing_finalizer_wait_and_join_race`, and `release_drain_allows_collection_and_races_shutdown_reaper`. Each nextest invocation had a 300 s external timeout. The first two ticket tests preserve the deadline and cancel/drain the registration at the pre-sleep abort boundary; monitor collection and finalizer-interruption tests verify that collection and finalizer service proceed while a caller is parked. The separate 100 ms caller / 250 ms finalizer wake-order regression passed in ST and MT.

## Matched dispatch across Plan 32 slices

Rust/Cargo 1.95.0, .NET 10.0.114, stock `bench-fat`, AMD Ryzen 9 9900X, CPU 8 affinity, `RAYON_NUM_THREADS=4`, sequential captures, exact prewarm assertions, 30 samples, 3 s warmup, 15 s measurement target. Timings are Criterion mean [95% CI] in ms; fixed work is five-run mean `perf stat -r 5 -e instructions:u` for `--bench dispatch --exact --test`. Slice 1 compares `416` → `04`; slice 2 `04` → `791`; slice 3 `791` → `669`. Slice 4 changes no runtime source from slice 3, so it reuses the exact `669` binary result rather than manufacturing a different measurement.

| Slice | Lane | Immediate predecessor mean [95% CI] | Candidate mean [95% CI] | Plan 28 mean [95% CI] | Instructions predecessor / candidate / P28 | Δ candidate vs predecessor / P28 |
|---|---|---:|---:|---:|---:|---:|
| 1 | ST | 351.82 [351.34–352.35] | 353.40 [353.08–353.73] | 387.70 [386.75–388.75] | 14,866,369,467 / 14,901,590,208 / 15,032,232,600 | +0.45% / −8.85% |
| 1 | MT | 382.52 [379.93–385.96] | 381.65 [380.17–383.27] | 420.09 [418.21–421.94] | 15,077,031,527 / 15,108,427,429 / 15,250,451,555 | −0.23% / −9.15% |
| 2 | ST | 353.40 [353.08–353.73] | 355.97 [355.50–356.49] | 387.70 [386.75–388.75] | 14,901,590,208 / 14,891,833,580 / 15,032,232,600 | +0.73% / −8.18% |
| 2 | MT | 381.65 [380.17–383.27] | 388.85 [386.66–391.03] | 420.09 [418.21–421.94] | 15,108,427,429 / 15,100,655,339 / 15,250,451,555 | +1.89% / −7.44% |
| 3 | ST | 355.97 [355.50–356.49] | 355.93 [354.57–357.63] | 387.70 [386.75–388.75] | 14,891,833,580 / 14,896,293,295 / 15,032,232,600 | −0.01% / −8.19% |
| 3 | MT | 388.85 [386.66–391.03] | 390.77 [389.29–392.25] | 420.09 [418.21–421.94] | 15,100,655,339 / 15,111,882,489 / 15,250,451,555 | +0.49% / −6.98% |
| 4 (same runtime tree) | ST | 355.93 [354.57–357.63] | 355.93 [354.57–357.63] | 387.70 [386.75–388.75] | 14,896,293,295 / 14,896,293,295 / 15,032,232,600 | +0.00% / −8.19% |
| 4 (same runtime tree) | MT | 390.77 [389.29–392.25] | 390.77 [389.29–392.25] | 420.09 [418.21–421.94] | 15,111,882,489 / 15,111,882,489 / 15,250,451,555 | +0.00% / −6.98% |

## Final candidate workload matrix

The following are exact-selector unprofiled timings and five-run fixed-work instruction counts for `791` (immediate predecessor), `669` (candidate), and Plan 28. The selected `end_to_end`, substring, static-field, and synchronization benchmark sources match byte-for-byte across trees. Plan 28 predates the synchronization target, so only its unchanged synchronized benchmark source and two fixture sources were overlaid to run the same controls. The `end_to_end` benchmark source SHA-256 is `3c414b8e3346f9b1b14bab3533bc84a8e94effa5dc8a0de1fbf309b8e07030f5`; representative selected fixture hashes (identical in all three trees) are dispatch `f290790dae2192ca5b8de182f681cbc59bb645db6e3cebbf21c714723286b7ff`, reflection `34113da55b12d399fbba8f7d848d201beaeae78b57cc9a4872cee06b4b9eaabe`, stack `a0a23647b19b6420174785cdda64e7a70673b09538b78bf348a81b1c2c26c9f2`, GC `9e02a10d7e4a0461686d12ce131885423de37aa37c7e73c067f44d9fd206623c`, allocation `0578fc245b883991154835dfeeac043b62377594f981f59cc5f111ba27c0910b`, string `195430417ed6f10957fc91beee28dd93c8d5c8dcf5e6c91cecf283c40fda6a3a`, async `a9df69735aa08c741d50ff2a438f5650b36c5cde787c8d1275f7deec71e6094f`, and synchronized native-effect `21206dffbcb661abf5cf0395707a242630d2fc4dc88179e44024e5e2bed8523b`.

| Lane | Workload | Predecessor mean [95% CI] ms | Candidate mean [95% CI] ms | Plan 28 mean [95% CI] ms | Instructions predecessor / candidate / P28 | Δ vs predecessor / P28 |
|---|---|---:|---:|---:|---:|---:|
| ST | dispatch | 357.760 [356.840–358.790] | 355.360 [354.590–356.380] | 388.920 [388.260–389.710] | 14,896,206,137 / 14,898,729,762 / 15,036,414,357 | −0.67% / −8.63% |
| ST | reflection | 252.800 [252.180–253.430] | 251.050 [250.640–251.480] | 254.950 [254.550–255.320] | 12,970,697,907 / 12,974,087,502 / 13,000,620,209 | −0.69% / −1.53% |
| ST | stack | 461.710 [460.140–463.510] | 462.600 [461.380–463.820] | 515.050 [513.030–517.440] | 17,755,336,205 / 17,792,912,766 / 18,036,653,333 | +0.19% / −10.18% |
| ST | string | 325.330 [324.830–325.850] | 343.380 [340.060–346.640] | 368.840 [368.230–369.300] | 19,158,346,390 / 19,166,681,162 / 19,261,736,967 | +5.55% / −6.90% |
| ST | gc | 250.880 [250.460–251.300] | 248.080 [247.730–248.440] | 255.600 [255.330–255.860] | 13,055,660,839 / 13,058,809,704 / 13,106,742,317 | −1.12% / −2.94% |
| ST | alloc_throughput | 346.850 [346.390–347.350] | 342.710 [342.280–343.150] | 353.420 [352.920–353.920] | 14,117,520,735 / 14,116,439,941 / 14,156,932,302 | −1.19% / −3.03% |
| ST | async_await | 38.867 [37.317–40.650] | 35.369 [35.309–35.440] | 35.522 [35.435–35.610] | 10,425,366,854 / 10,425,851,208 / 10,428,892,753 | −9.00% / −0.43% |
| ST | synchronized_uncontended | 63.171 [63.071–63.275] | 63.278 [63.207–63.350] | 69.557 [69.500–69.615] | 1,489,138,406 / 1,490,645,653 / 1,595,952,560 | +0.17% / −9.03% |
| ST | substring_empty_small | 112.170 [111.960–112.380] | 112.270 [111.910–112.660] | 112.700 [112.490–112.940] | 2,086,706,346 / 2,084,591,258 / 2,086,862,684 | +0.09% / −0.38% |
| ST | substring_large | 14.985 [14.416–15.459] | 15.203 [14.714–15.573] | 15.215 [14.596–15.706] | 1,020,903,783 / 1,022,644,974 / 1,023,554,421 | +1.45% / −0.08% |
| ST | static_fields | 76.749 [76.638–76.878] | 76.707 [76.655–76.760] | 79.151 [79.082–79.225] | 1,321,541,058 / 1,319,023,185 / 1,351,310,874 | −0.05% / −3.09% |
| MT | dispatch | 388.790 [387.390–390.290] | 392.770 [391.380–394.210] | 424.310 [422.210–426.400] | 15,102,539,975 / 15,111,633,505 / 15,250,393,049 | +1.02% / −7.43% |
| MT | reflection | 287.820 [287.360–288.240] | 291.430 [289.890–293.800] | 289.640 [289.380–289.930] | 13,353,674,513 / 13,353,313,398 / 13,370,798,093 | +1.25% / +0.62% |
| MT | stack | 477.470 [476.100–478.840] | 484.060 [482.570–485.760] | 525.400 [523.450–527.450] | 17,927,121,214 / 17,933,371,318 / 18,153,730,740 | +1.38% / −7.87% |
| MT | string | 331.100 [330.390–331.830] | 334.710 [333.410–336.650] | 361.220 [358.790–363.670] | 19,252,474,412 / 19,259,329,458 / 19,337,440,923 | +1.09% / −7.34% |
| MT | gc | 266.670 [265.990–267.440] | 270.790 [270.160–271.400] | 278.000 [277.070–278.940] | 13,175,102,049 / 13,180,604,997 / 13,231,032,685 | +1.54% / −2.59% |
| MT | alloc_throughput | 366.400 [365.490–367.260] | 370.940 [370.000–371.930] | 376.890 [376.530–377.320] | 14,246,959,876 / 14,249,552,963 / 14,306,744,548 | +1.24% / −1.58% |
| MT | async_await | 38.052 [37.987–38.109] | 38.314 [38.226–38.413] | 38.693 [38.638–38.770] | 10,431,895,976 / 10,432,835,522 / 10,440,680,025 | +0.69% / −0.98% |
| MT | synchronized_uncontended | 69.515 [69.476–69.546] | 67.479 [66.896–68.632] | 74.719 [74.648–74.803] | 1,510,474,423 / 1,510,614,256 / 1,621,315,250 | −2.93% / −9.69% |
| MT | substring_empty_small | 118.050 [117.880–118.240] | 114.630 [114.460–114.800] | 116.590 [116.470–116.740] | 2,100,311,157 / 2,101,774,572 / 2,101,699,983 | −2.90% / −1.68% |
| MT | substring_large | 26.948 [26.918–26.975] | 26.901 [26.872–26.923] | 27.099 [27.047–27.139] | 1,022,752,863 / 1,022,545,633 / 1,026,462,560 | −0.17% / −0.73% |
| MT | static_fields | 83.276 [82.413–84.178] | 83.215 [82.473–83.986] | 84.673 [83.937–85.449] | 1,335,250,999 / 1,336,724,824 / 1,341,049,974 | −0.07% / −1.72% |
| MT | synchronized_contended_native_effect | 15.215 [15.188–15.241] | 15.201 [15.186–15.217] | 15.865 [15.812–15.929] | 911,563,817 / 912,573,135 / 929,256,948 | −0.09% / −4.19% |

## Repeatable performance finding and scheduling counts

Only the ST `string` case is above +5% versus its immediate predecessor in the matched table. Its fixed-work instruction count changes by +0.04%, and the string fixture/benchmark sources are byte-identical. Two additional alternating predecessor/candidate pairs with 30 s measurement targets produced predecessor/candidate means of 328.00/351.01 ms (+7.02%) and 325.20/349.72 ms (+7.54%). Thus this is repeatable; it is still 5–7% faster than Plan 28 in these captures. No string or intrinsic source was changed and no tuning was applied.

The original fixed-work executable selector picked the newest executable by modification time, which selected MT binaries for some ST rows and for the original ST Callgrind comparison. The affected matrix counts above were rerun five times using the executable printed by Cargo for the corresponding ST prewarm. The wall-time runs already used Cargo's executable and are unchanged. Corrected counts are under `/tmp/plan32-final-review-counters/`.

A repeat Callgrind diagnostic on the actual ST `string` binaries (`--cache-sim=yes --branch-sim=yes`) found 19,864,970,432 candidate vs 19,862,406,997 predecessor instruction references (+0.013%); simulated L1 instruction-cache misses rose from 12,169,516 to 15,991,743 (+31.4%). Simulated L1 data-read misses were 93,833,099 vs 93,826,896 (predecessor then candidate), data-write misses 69,733,415 vs 69,703,220, and conditional branch mispredicts 47,706,708 vs 47,472,589. This supports locality sensitivity as a plausible explanation, not a demonstrated hardware-cycle cause. Hardware cycle sampling was unavailable (`perf record` could not open `cycles:u` or `cpu-clock`); `perf stat` instruction counting worked. Corrected profiles are under `/tmp/plan32-final-review-callgrind/`.

A temporary counter around the existing `deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum` test was applied only to archived trees under `/tmp`; repository sources were not changed for this count. In every Plan 32 slice tree and both ST/MT modes, the mixed redirect case reported 1,148 driver calls, 1,147 quantum yields, 36,711 transitions, and 1,148 corresponding `arena.mutate_root` calls. Its abstract redirect case reported 201 calls, 200 full-quantum yields, 6,413 transitions, and 201 corresponding mutation calls. Plan 28 has no comparable shared driver-turn counter/test, so that metric is not applicable there. Separately, each `run_outcome` call remains rooted in its arena mutation and the sleep path runs after that mutation has ended; the collection-while-parked tests exercise this invariant.

The common MT `condition_wait_executor_parks_outside_mutation_and_wakes_on_release` test was verified in all five trees. A temporary print measured `executor.run()` from entry through the pre-sleep monitor release; 10-run medians/ranges were: merged Plan 31 205.5 µs (179–262), slice 1 206.5 µs (180–270), slice 2 247.5 µs (173–290), final candidate 197 µs (158–267), and Plan 28 186 µs (159–254). The distributions overlap; this immediate pre-sleep handoff test is not a general timeout-latency benchmark. The native 100/250 ms finalizer wake-order test and pre-sleep abort/deadline tests provide the separate readiness and cancellation checks.

Unprofiled timing logs, fixed-work logs, binary paths, and fixture-source hash manifest are under `/tmp/plan32-performance/`; wait timing logs are under `/tmp/plan32-wait-responsiveness/`; Miri and replay manifests/logs are under `/tmp/plan32-miri-*` and `/tmp/plan32-fuzz-replay/`.

## Merge-tree checks

Finalizer admission and driver execution now share one rooted mutation on ordinary turns. The test-only VES driver asserts `DriverOutcome` directly. A finalizer host failure restores the caller without draining its interrupted native activation, and a finalizers-only turn rejects an unexpected guest completion instead of polling it again.

- `./check.sh --fast`: ST 1,243/1,243, MT 1,599/1,599, MT `validation-all` 1,615/1,615 (66, 6, and 5 skipped respectively). `cargo fmt --all --check` and `git diff --check` passed.
- Pinned Tree Borrows Miri: ST `finalizer_host_failure_does_not_drain_the_interrupted_native_activation` and MT `monitor_wait_parks_outside_mutation_during_collection` passed (one test each). The ST `fuzzing` check `exhausted_budget_clears_parked_activation` also passed.

Short `bench-fat` spot checks compared the merge tree with archived `669b10b8` on CPU 8 (`RAYON_NUM_THREADS=4`, exact workload selectors, 10 Criterion samples, 2 s warm-up and 5 s requested measurement time). Each fixed-work run validated five successful fixture outcomes. The first merge-tree ST `string` count included fixture compilation; the table uses its five-run warmed repeat on CPU 10 instead. These spot checks are not a rerun of the full matrix.

| Lane | Workload | Archived / merge mean (ms) | Timing delta | Archived / merge instructions |
|---|---|---:|---:|---:|
| ST | dispatch | 359.74 / 365.27 | +1.54% | 14,899,867,560 / 14,900,838,933 |
| ST | string | 353.84 / 356.01 | +0.61% | 19,163,548,993 / 19,165,000,625 |
| MT | dispatch | 388.96 / 389.17 | +0.05% | 15,116,289,772 / 15,110,117,956 |
| MT | string | 337.47 / 330.60 | −2.04% | 19,260,175,885 / 19,256,046,513 |

Spot-check logs are under `/tmp/plan32-final-review-bench/`.

## Exit status

The original workload matrix and targeted merge-tree checks are recorded separately. The maintainer's acceptance of the repeatable ST `string` wall-time cost stands; no string-specific tuning was applied.
