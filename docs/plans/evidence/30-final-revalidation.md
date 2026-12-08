# Plan 30 final runtime revalidation

**Date:** 2026-12-06 UTC

**Runtime source:** step-11 tree at `34429fb29c434c3071df99fa8e6c0472d90e1dc4`, including the behavior-preserving Clippy let-chain in `call_ops_impl.rs`.

**Superseded measurement:** the retained `substring_empty_small` instruction increase described below was later attributed, removed and re-measured on the final tree; see [30-direct-path-attribution.md](30-direct-path-attribution.md) for the authoritative matched matrix.

**Outcome:** The final shared matrix, pinned safety selectors, CLR differential comparisons, VM-operation diagnostics, allocation controls, Loom checks, and refreshed matched ST/MT performance captures passed. A repeatable fixed-work instruction increase in `substring_empty_small` is retained below; the experiment brackets its appearance to step 11, but does not establish a specific code-level cause or stable wall-time effect.

This report is the final evidence for [Plan 30](../30-unified-invocation.md). It supersedes the pending-final-validation statements in [the earlier corrected-runtime revalidation](30-revalidation.md); the fresh pre-implementation baseline and intermediate measurements remain documented in [the baseline](30-invocation-baseline.md) and [the matched completion analysis](30-invocation-completion.md). Raw current-run data is retained on this host under `/tmp/plan30-final-evidence/final-20261206/`; baseline binaries and source provenance are under `/tmp/plan30-final-evidence/completion/baseline/`. These paths are not a portable repository artifact bundle.

## Full shared matrix and repository checks

Ran the exact requested command on the final runtime tree:

```sh
./check.sh --full
```

It exited 0 at 2026-12-06 05:53:08 UTC (started 05:38:16; 891.1 seconds). All feature combinations, Clippy checks, build-script regression probes, support-slot checks, generated fixture build, and optional diagnostics completed, ending in `All checks passed!`. The final deadlock-diagnostics suite ran 440 tests: 440 passed, 4 skipped. Full output and timing metadata are in `verification/full-check-final.log` and `.meta` beneath the host-local evidence directory.

After correcting two stale CI Miri selectors, these focused repository checks also passed:

```sh
python3 scripts/tests/test_ci_cross_arena_manifest.py  # 4/4
python3 scripts/tests/test_ci_select.py                # 35/35
cargo fmt --all -- --check
git diff --check
bash scripts/check_doc_drift.sh
```

The Miri workflow retains the process-free `native_activation_managed_calls_through_frames` selector for its redirect row; the deep mixed redirect test invokes `dotnet build` and cannot run under Miri's process isolation. The interruption row now names the actual committed-call GC-stop test.

## Pinned Tree Borrows safety

Used the pinned `nightly-2026-05-27` Miri with Tree Borrows, disabled isolation, ignored leaks, one Rayon/test thread, and both no-features (ST) and `multithreading` (MT) configurations. Fifteen exact selectors passed 1/1 in both lanes (30/30 executions):

- `ordinary_managed_invocations_do_not_allocate_native_state`
- `committed_redirect_initializer_resumes_without_replay`
- `committed_call_gc_stop_precedes_sync_child_completion`
- `committed_sync_child_reply_rooting_survives_gc`
- `native_capture_destination_does_not_match_a_stale_same_depth_frame`
- `native_capture_child_handler_returns_normally`
- `native_boundary_filter_search_precedes_cleanup`
- `native_activations_follow_nested_filter_segments`
- `native_child_tail_decline_returns_to_live_operation`
- `native_child_jmp_returns_to_native`
- `native_activation_managed_calls_through_frames`
- `redirect_packet_survives_collection_and_gc_stop_precedes_dispatch`
- `redirect_packet_is_not_dispatched_after_abort`
- `finalizer_exception_cannot_reach_interrupted_handler`
- `finalizer_exception_cannot_enter_interrupted_filter`

The committed-call tests cover collection after commitment and after reply, exactly-once continuation and result delivery, and initializer target resumption. Destination, replacement, filter, finalizer, and abort/stop cases exercise the changed root/bridge paths. Per-selector logs and result manifests are under `verification/miri/` and `verification/miri-final-redirects/`.

Two additional Miri attempts are not counted as passing. Miri rejects the deep mixed redirect test's `posix_spawnattr_init` when its test runs `dotnet build`; that behavior test passes in the native ST/MT full matrix. The 65,536-frame deep-depth Miri attempt was stopped before completion to avoid exceeding the per-selector CI timeout; the deep bounded-depth/safepoint regression passes in native ST and MT. Neither limitation weakens the passing selectors above.

## CLR, concurrency, and VM-operation diagnostics

The final lane-specific CLR differential selection passed 28/28 tests (14 ST and 14 MT), with one exact, nonzero selection per recorded log. Coverage includes initializer fields, filters and waits; multicast delegates; reflection and byrefs; `calli`; constrained tail dispatch; and exception-filter replacement. Raw command/output pairs are in `verification/clr-differential/{st,mt}/`.

The requested Loom checks passed: STW 8/8, MT workers 10/10, MT shared tables 2/2, and the MT all-target check. `cargo test --doc -p dotnet-vm-ops` passed 13 doctests in each ST and MT configuration. `python3 scripts/check_vm_effects_compile_fail.py` validated all 13 expected compile-fail diagnostics and its positive facade-types control. Logs are under `verification/loom/` and `verification/vm-ops/`.

The allocation control `ordinary_managed_invocations_do_not_allocate_native_state` passed 1/1 in ST and 1/1 in MT. Its positive native-call control observes one future and one `DynamicRootSet`; the real IL managed caller-to-callee `Call` then returns its value without increasing either count. It also passes under the pinned Miri runs and the shared matrix. The claim is limited to these operation-future/root-set counters and the exercised ordinary call path; it is not a claim that existing frames/homes or all Rust allocations are absent. Stock benchmark binaries were uninstrumented.

## Matched ST/MT benchmark and fixed-work refresh

### Procedure and identities

Rebuilt isolated optimized `bench-fat` ST/MT `end_to_end` and `substring` binaries for the final tree, prewarmed all nine exact selectors in each lane, then ran 30-sample Criterion and five-repeat `perf stat -e instructions:u` fixed-work captures. Each Criterion run used a 3-second warm-up, 60-second requested measurement except `reflection` and `gc` at 240 seconds, and CPU 8 affinity. Builds were complete before timing; `RAYON_NUM_THREADS=4`, custom Rust flags unset, and fixture hash `6174412876418838435`. The host was an AMD Ryzen 9 9900X; Rust/Cargo 1.95.0 and .NET SDK 10.0.114 were used. The final matrix completed 18/18 Criterion runs and 18/18 five-repeat fixed-work commands (90 successful test bodies). The separately corrected ST capture has its own Criterion output directory so ST and MT estimates cannot overwrite each other.

Current executable SHA-256 identities:

| Lane | Target | SHA-256 | ELF build ID |
|---|---|---|---|
| ST | `end_to_end` | `aab6fbbf26db5ee77a3319e3712cbf51779198acc6c6a6cb5a180101732a37f0` | `2fa5459fdb09f64504135bd0101edf1ebce21400` |
| ST | `substring` | `5203357927f619599662b5f49facf3e9f402c286f8136a1742ca5bdf4610a83d` | `db9f3d6b444aab584bc707cd2ea261c6dcbf0a48` |
| MT | `end_to_end` | `2b75d998cfc2c940f42af4107a68b6c53a073b37bb20609310057753d6badcaa` | `7bc9edbf18dc87885b4a928052bcdbb4dc320e07` |
| MT | `substring` | `756b18c4a41585aef0c2553b3a7638a1e3f89f36e74f9e46c8a47847cc84e099` | `8bc5318f07ad0934d76908beb4fe6d564729585b` |

The matched baseline binaries were rebuilt from the accepted pre-implementation source and have the same SHA-256 identities as the accepted comparison in [30-revalidation.md](30-revalidation.md): ST `end_to_end` `ea186c045e2718197f5b7339a7d0a3de5bb675f81d12e53442d0000e60155746`, ST `substring` `8404be8b8ccd265c68dcce40e0ee2a0250e7b48ce1022a23e76f6c525fc33117`, MT `end_to_end` `8bf644ec28967d46194edd650ae76acde908ccdabfc8140d1dec6bb5c2018e97`, and MT `substring` `85241424cca3b140df9e0bd905425cdf1bda25730391ca52b12601146283b7c3`. Full identity, build, environment, command, Criterion estimate/sample, fixed-work, host snapshot, and `vmstat` artifacts are under `perf/` in the host evidence directory.

### Matched results

Times are Criterion mean milliseconds; the 95% confidence intervals are retained in `perf/matched-summary.csv`. Fixed-work counts are process-wide `instructions:u` means across five successful test bodies and include startup, harness, loading, and teardown; they are not isolated interpreter-loop counts. Negative wall deltas mean lower measured time for current.

| Lane | Selector | Baseline ms | Final ms | Wall delta | Fixed instructions baseline → final | Instruction delta |
|---|---|---:|---:|---:|---:|---:|
| ST | `dispatch` | 376.817 | 353.687 | −6.14% | 14,997,495,415 → 15,043,138,797 | +0.30% |
| ST | `stack` | 497.944 | 452.586 | −9.11% | 17,903,586,934 → 18,027,456,750 | +0.69% |
| ST | `reflection` | 252.938 | 250.325 | −1.03% | 12,999,148,827 → 13,032,291,006 | +0.25% |
| ST | `string` | 359.175 | 339.092 | −5.59% | 19,214,670,791 → 19,221,108,381 | +0.03% |
| ST | `alloc_throughput` | 348.628 | 343.481 | −1.48% | 14,141,320,406 → 14,157,440,592 | +0.11% |
| ST | `gc` | 252.555 | 245.308 | −2.87% | 13,087,787,862 → 13,100,098,223 | +0.09% |
| ST | `gc_cross_arena` | 88.479 | 85.232 | −3.67% | 11,291,679,085 → 11,294,443,719 | +0.02% |
| ST | `substring_empty_small` | 113.172 | 112.205 | −0.85% | 2,090,932,399 → 2,115,202,754 | +1.16% |
| ST | `substring_large` | 16.061 | 15.842 | −1.36% | 1,025,306,942 → 1,025,706,330 | +0.04% |
| MT | `dispatch` | 412.912 | 387.544 | −6.14% | 15,211,786,515 → 15,278,380,040 | +0.44% |
| MT | `stack` | 507.327 | 466.262 | −8.09% | 18,048,379,376 → 18,199,374,658 | +0.84% |
| MT | `reflection` | 287.979 | 281.689 | −2.18% | 13,372,457,641 → 13,417,630,328 | +0.34% |
| MT | `string` | 340.399 | 360.226 | +5.82% | 19,293,746,307 → 19,332,676,106 | +0.20% |
| MT | `alloc_throughput` | 367.019 | 357.536 | −2.58% | 14,293,034,665 → 14,302,988,799 | +0.07% |
| MT | `gc` | 271.801 | 263.734 | −2.97% | 13,218,233,189 → 13,225,158,906 | +0.05% |
| MT | `gc_cross_arena` | 98.015 | 94.386 | −3.70% | 11,357,583,623 → 11,365,805,514 | +0.07% |
| MT | `substring_empty_small` | 113.168 | 114.655 | +1.31% | 2,103,662,976 → 2,130,678,482 | +1.28% |
| MT | `substring_large` | 27.196 | 26.874 | −1.19% | 1,025,154,306 → 1,028,510,348 | +0.33% |

Current Criterion reported 13 outliers across the 18 runs (all 30-sample runs completed): ST `stack` 2; MT `gc` 1, `gc_cross_arena` 3, `reflection` 6, and `string` 1. The other 13 runs reported no outliers. The 20%-outlier MT reflection result and other captured classifications remain visible in raw Criterion logs; no rows were discarded. Host snapshots showed no noisy capture, and the interleaved `vmstat` samples averaged roughly 95–96% system CPU idle. These wall-time means vary across selectors and are not presented as causal speedups or a broad performance conclusion.

### Interleaved MT `substring_empty_small`

To recheck the main repeatable instruction change and the noisy wall-time signal, ran eight fresh MT Criterion/fixed-work sessions in `B C C B C B B C` order (ABBA then BAAB), with a full Criterion run and five successful fixed-work bodies per session:

| Run | Binary | Criterion mean ms | `instructions:u` |
|---|---|---:|---:|
| 1 | baseline | 115.09 | 2,104,689,842 |
| 2 | current | 117.23 | 2,130,401,600 |
| 3 | current | 115.02 | 2,130,807,238 |
| 4 | baseline | 115.34 | 2,104,963,804 |
| 5 | current | 117.36 | 2,130,877,584 |
| 6 | baseline | 115.15 | 2,104,437,124 |
| 7 | baseline | 115.19 | 2,104,582,399 |
| 8 | current | 114.80 | 2,130,505,114 |
| Mean | baseline | 115.19 | 2,104,668,292 |
| Mean | current | 116.10 | 2,130,647,884 |

The interleaved wall mean is +0.79% current, but current run means span 114.80–117.36 ms (2.56 ms); adjacent baseline/current pairs show both about +1.9% and about −0.3% differences. The fixed-work means are stable between binaries and +1.23% current. Together with the full-matrix means/95% CIs (baseline 113.125–113.209 ms; current 114.632–114.678 ms), this is repeatable evidence of additional instructions, but not a stable interleaved wall-time effect. Raw per-run Criterion, `perf`, load and `vmstat` files are in `perf/interleaved/mt/substring_empty_small/`.

### Fixed-work change isolation and disposition

Additional warmed fixed-work binaries and five-repeat `instructions:u` captures bracket when the instruction increase appeared:

| Source binary | Mean instructions | Delta vs baseline |
|---|---:|---:|
| Pre-implementation baseline | 2,103,662,976 | — |
| Step 10 | 2,108,930,558 | +0.25% |
| Step 11 | 2,130,410,527 | +1.27% |
| Final tree | 2,131,296,712 | +1.31% |

This comparison places most of the rise in the step-10-to-step-11 change set; the final let-chain accounts for only a small difference from the step-11 binary. It does not isolate a particular operation or establish whether dispatch, code layout, or another part of that change set is responsible. The benchmark executes 20,000 loop iterations with both empty and non-empty substring calls; its fixed-work count also includes setup and teardown. No specific causal explanation is claimed. The current evidence therefore retains a narrow, reproducible +1.2–1.3% fixed-work instruction risk in `substring_empty_small` in both ST and MT, while the exact source-level cause and resulting wall-time impact remain uncertain. No benchmark predicate or safety guarantee was weakened to obtain the measurements.

## Artifact index

- Final shared-matrix output and timing: `verification/full-check-final.{log,meta}`.
- Pinned Miri logs and result manifests: `verification/miri/`, `verification/miri-final-redirects/`.
- CLR, Loom, vm-ops, and allocation controls: `verification/clr-differential/`, `verification/loom/`, `verification/vm-ops/`, `verification/allocation-controls/`.
- Current benchmark binaries, identities, build records, environment, Criterion/fixed-work outputs, interleaved runs, and step attribution: `perf/`.
- All raw evidence is host-local under `/tmp/plan30-final-evidence/final-20261206/`; the matched pre-implementation baseline is under `/tmp/plan30-final-evidence/completion/baseline/`.
