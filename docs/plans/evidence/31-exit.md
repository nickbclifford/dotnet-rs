# Plan 31 exit evidence: exact final tree

2026-12-11. Implementation exit tree (before the review follow-up below): `143ecbe2b1a158451bf414fe2ad305b79913e170` plus the uncommitted exit patch (code/scripts/check.sh diff SHA-256 `f7c337ecfaa28f3d5a51444aa7c9ed6f538608505b18770bf2ab5728b1808768`). Pre-Plan-31 baseline `b20c0e16df341999b672bc44d4a99da3f9d7b0de` (the synchronized benchmark source and fixtures were overlaid unchanged); Plan 28 baseline `44b2efcb73b7fea7e2a4a36214f0b5bde0306e3b` (same overlay).

## Defects found by the exit gates and fixed

- **ST livelock on method-generic calls to non-`beforefieldinit` types.** `method_initialization_target` looked the init state up under the untrimmed call-site generics, while `initialize_type_then` initializes and records it under the declaring-type key, so a queued invocation was re-enqueued forever (`linq_order_group_set_ops_laziness`, `linq_orderby_thenby_repro`, `memory_span_static_storage_bulk`, `reflection_tail_dispatch_matches_dotnet` hung; the first `./check.sh --fast` failed on them). The ready check now shares `initializer_key`. New fixture `statics/cctor_generic_method_call_42.cs` (plus its CLR differential) hangs without the fix and exits 42 with it.
- Clippy/lint debt from earlier slices (`derivable_impls`, `large_enum_variant`, identical `if` arms, `arc_with_non_send_sync` in tests), a SAFETY comment without registry citation, and stale comments describing retry behavior that no longer exists.

## Audit of obsolete machinery

`NativeCompletion`, `NativeEntry::Canonical`, `await_canonical_then_retry`, `reflection_await_canonical`, `await_canonical_object`, `await_reflection_object`, `PreparedCall*` and `InitializerResume` have no remaining definitions or uses (`rg` over `crates/`). Remaining retry-like behavior is pre-commit only: (1) `StepResult::Yield` from `check_gc_safe_point` before an intrinsic reads, allocates or mutates (e.g. `handle_make_generic_type`), operand window unchanged; (2) MT canonical preflight (`await_runtime_method_object`, `preflight_type_member_objects`, `push_canonical_*`) peeks operands while still on the stack and, on a miss, replaces the call with one operation that consumes the operands, awaits each key keeping rooted results, and pushes the single result; (3) the pending-invocation GC-pressure yield, which parks the unconsumed retained invocation. `initialize_type_then` remains as the retained-invocation initializer entry, not a retry.

## Correctness gates (all on the final tree)

| Gate | Result |
|---|---|
| `./check.sh --fast` | pass (3 combinations, 1232 / 1587 / 1603 tests) |
| `./check.sh --full` | pass in 14m39s: all feature combinations, optional bench-instrumentation / heap-diagnostics / deadlock-diagnostics runs, build-script probes |
| Release clippy, ST and MT; `cargo fmt --check`; `scripts/check_doc_drift.sh` | pass (61/61) |
| Native-ops/FieldType compile-fail: `check_vm_effects_compile_fail.py` default, `field-types`, `multithreading`, both; doctests for dotnet-vm-ops (13) and dotnet-value (2), both lanes | pass |
| CI `miri-cross-arena` rows under pinned nightly-2026-05-27 Tree Borrows, both lanes: native-bridge (20), vm-native (111), vm-teardown (22), vm-collection singletons (5) | 158/158 pass, each `1 passed; 0 failed; 0 ignored` |
| `check_async_vm_workflows.sh` construction / canonical / synchronized / reflection | exit 0 (633 s / 278 s / 55 s / 110 s) |
| `check_committed_invocations.sh` | exit 0 (267 s) |
| Loom: `loom_stw` (8), `loom_workers` (10), `cargo check --all-targets` under `--cfg loom`, `loom_shared_tables` (2) | pass |
| Differential: nextest `diff_harness` against the CLR in ST and MT lanes (includes the named cctor, construction, canonical, synchronized, reflection fixtures and the new one) | pass |
| `scripts/diff_run.sh` (Cargo fallback binary, ST) Newtonsoft round trip and EF InMemory | both `PASS: exit code and stdout match` |

Notes: the in-tree `newtonsoft_roundtrip/obj` directory breaks `diff_run.sh` with duplicate-attribute errors, so the project was copied without `obj`/`bin`. The MT differential comes from the CLR harness in the nextest MT lanes, not from `diff_run.sh`.

**ST limitations (not CLR equivalence):** ST has no real finalizer thread and reports a host deadlock for an infinite wait on queued work (`finalizer_thread_blocking` differential is MT-only); the `*_mt_42` threading fixtures are MT-only; ST finalizers do not run while monitors or init claims are held (plan 26). These are recorded as ST restrictions, not certified equivalent.

## Matched performance

Rust 1.95.0, .NET 10.0.114, stock `bench-fat`, ST (`--no-default-features`) and MT, CPU 8, `RAYON_NUM_THREADS=4`, separate target trees, exact selectors prewarmed with `--test` (69 prewarms succeeded; ST `synchronized_contended_native_effect` is MT-only), 30 samples, 3 s warmup, 15 s target, alternating order; `perf stat -r 5 -e instructions:u` afterwards with five `Success` assertions each. Fixture sources for all measured workloads and the benchmark sources match across the three trees (the Plan 28 tree lacks only the cold static-field fixtures). Times are ms, mean [95% CI]; Δ is candidate wall-time change.

| Lane | Workload | Pre mean [95% CI] | Candidate mean [95% CI] | Plan 28 mean [95% CI] | Instructions Pre / Cand / P28 | Wall Δ vs Pre / vs P28 |
|---|---|---:|---:|---:|---:|---:|
| ST | reflection | 250.820 [250.510–251.120] | 249.520 [249.100–249.920] | 257.270 [256.880–257.690] | 12,950,097,088 / 12,962,990,256 / 12,999,069,324 | -0.52% / -3.01% |
| ST | dispatch | 363.390 [362.020–365.020] | 351.890 [351.210–352.670] | 390.630 [390.070–391.220] | 14,822,730,272 / 14,865,203,069 / 15,033,913,305 | -3.16% / -9.92% |
| ST | stack | 467.020 [462.860–472.020] | 462.120 [460.850–463.670] | 522.200 [520.720–523.870] | 17,662,827,185 / 17,724,092,470 / 18,017,959,508 | -1.05% / -11.51% |
| ST | gc | 245.280 [244.410–246.260] | 248.090 [247.520–248.720] | 254.050 [253.750–254.350] | 13,038,092,591 / 13,045,399,363 / 13,107,504,789 | +1.15% / -2.35% |
| ST | string | 326.290 [325.740–326.880] | 323.960 [323.430–324.450] | 367.010 [365.450–368.430] | 19,117,856,127 / 19,145,642,236 / 19,258,200,959 | -0.71% / -11.73% |
| ST | alloc_throughput | 338.480 [337.960–339.020] | 344.110 [343.570–344.660] | 350.820 [350.270–351.420] | 14,090,139,325 / 14,100,954,173 / 14,159,666,225 | +1.66% / -1.91% |
| ST | async_await | 34.871 [34.811–34.954] | 34.955 [34.921–35.004] | 35.527 [35.468–35.613] | 10,423,476,451 / 10,422,923,696 / 10,429,903,671 | +0.24% / -1.61% |
| ST | synchronized_uncontended | 68.321 [68.246–68.406] | 63.376 [63.273–63.473] | 70.024 [69.871–70.256] | 1,599,369,204 / 1,486,464,110 / 1,595,850,338 | -7.24% / -9.49% |
| ST | substring_empty_small | 112.630 [112.370–112.910] | 111.300 [111.110–111.490] | 113.000 [112.750–113.300] | 2,078,842,095 / 2,085,680,664 / 2,088,438,586 | -1.18% / -1.50% |
| ST | substring_large | 15.425 [14.688–16.007] | 15.712 [15.079–16.221] | 15.237 [14.507–15.860] | 1,027,330,760 / 1,024,020,882 / 1,022,565,853 | +1.86% / +3.12% |
| ST | static_fields | 78.413 [78.149–78.659] | 76.492 [76.426–76.569] | 79.607 [79.461–79.848] | 1,309,212,444 / 1,314,630,303 / 1,324,558,438 | -2.45% / -3.91% |
| MT | reflection | 288.940 [287.660–290.530] | 284.730 [283.430–286.580] | 291.260 [290.640–291.940] | 13,331,635,741 / 13,349,748,667 / 13,372,483,783 | -1.46% / -2.24% |
| MT | dispatch | 384.260 [381.950–386.780] | 386.540 [385.010–388.080] | 425.420 [424.090–426.820] | 15,037,805,650 / 15,076,884,788 / 15,253,113,744 | +0.59% / -9.14% |
| MT | stack | 471.090 [467.170–475.120] | 471.000 [468.930–473.430] | 522.120 [519.800–524.510] | 17,805,436,201 / 17,868,595,816 / 18,122,460,984 | -0.02% / -9.79% |
| MT | gc | 264.940 [264.470–265.580] | 268.030 [267.120–268.950] | 279.900 [279.560–280.310] | 13,161,913,726 / 13,166,695,640 / 13,232,074,234 | +1.17% / -4.24% |
| MT | string | 343.410 [340.440–346.370] | 367.910 [366.930–368.890] | 353.510 [353.100–353.950] | 19,214,469,531 / 19,240,287,737 / 19,337,540,598 | +7.13% / +4.07% |
| MT | alloc_throughput | 361.450 [360.500–362.470] | 367.950 [367.670–368.250] | 377.200 [376.880–377.570] | 14,227,869,380 / 14,239,113,565 / 14,308,068,039 | +1.80% / -2.45% |
| MT | async_await | 38.396 [38.245–38.536] | 38.110 [38.014–38.227] | 38.532 [38.502–38.569] | 10,432,558,488 / 10,431,860,327 / 10,440,361,082 | -0.74% / -1.10% |
| MT | synchronized_uncontended | 73.583 [73.119–74.169] | 67.634 [67.245–68.129] | 75.960 [75.768–76.175] | 1,622,139,995 / 1,507,111,866 / 1,621,491,513 | -8.08% / -10.96% |
| MT | synchronized_contended_native_effect | 15.640 [15.588–15.694] | 15.183 [15.141–15.216] | 16.339 [16.253–16.448] | 928,745,977 / 909,524,088 / 929,483,975 | -2.92% / -7.08% |
| MT | substring_empty_small | 115.020 [114.870–115.250] | 116.550 [116.440–116.680] | 117.660 [117.270–118.170] | 2,092,870,921 / 2,098,529,035 / 2,102,440,946 | +1.33% / -0.94% |
| MT | substring_large | 27.044 [26.986–27.119] | 27.025 [26.986–27.065] | 27.134 [27.061–27.193] | 1,028,695,550 / 1,024,395,119 / 1,023,852,221 | -0.07% / -0.40% |
| MT | static_fields | 82.082 [81.671–82.508] | 83.539 [82.451–85.154] | 84.821 [84.425–85.239] | 1,327,867,628 / 1,340,831,774 / 1,350,574,142 | +1.78% / -1.51% |

Raw logs, builds, fixture-hash and binary-hash manifests are under `/tmp/p31-exit/` (`measurements/`, `builds/`). Binary SHA-256 (`bench-fat`):

| Tree | Lane | Bench | SHA-256 |
|---|---|---|---|
| pre | MT | end_to_end | `3271d6cc51a883c7c5676a086799f6e7f9b2f9e7a5ea60a07144a20441eed8e1` |
| pre | MT | static_fields | `82579a1002747e4e3ba85cb82078411a26cd96de2674c045682eb9e5b6e9a539` |
| pre | MT | substring | `a74e176fa9506e0cf4ea53a73448e69162cdfda615f54332647db5e2eac15def` |
| pre | MT | synchronized | `e58d6da7a7005c50088866d34f54c01b61e274f1d7db2d011adb7568b93bf7fd` |
| pre | ST | end_to_end | `09bdd5813a5a47b95982367b5f5976f7bad919b8b1895618949e8b08980825a6` |
| pre | ST | static_fields | `63af7320d5439e881145004cc4378c7919aa4e16045a4c6f16738ae7db4cf8a2` |
| pre | ST | substring | `9b490bc2721f02ab090ace8700c23c2f92862ca2d8e65b85805dd3f3fc7ac0af` |
| pre | ST | synchronized | `37351cd23e00058cc6c58045c88d06d778eab3d00215c09bbe45c2feef32b697` |
| candidate | MT | end_to_end | `16c1c1b8bee64283d1e1ac4b499598e74c9131e7ac7ac1d5e1e2124fdb3d1525` |
| candidate | MT | static_fields | `92c2fd34c19bf0789828182ef69d9b423461d747a2f26881fc0ed42b71508f6c` |
| candidate | MT | substring | `941429b744307a296dfcb2801302fbf3d7dd9900b6e3d539dad15a2004bf1503` |
| candidate | MT | synchronized | `d910a2ed4ae824cc4aa0f2f1ffa919dcf2cbbd768431e3fc6f232a4588ff0ac6` |
| candidate | ST | end_to_end | `5a98dcbe55f13e51b38a565be82682f27f9eb7f3576a50d1530853d4497949fd` |
| candidate | ST | static_fields | `705ba0d2d28427a7759f008f13bfe1254048daab6e274b8fdcb8d753cdb298d5` |
| candidate | ST | substring | `3f37b6249f62e634d79db4505cc9b4f99c1d4ef096635ffa1222d76750d389b6` |
| candidate | ST | synchronized | `4656a4ffd0ce8aa7bd57a19b61f33209c108889fccabbb13df751a66222d0e26` |
| plan28 | MT | end_to_end | `c66d17681d73a6c2638190717fd2a4fca6a1e8049c6adac3e75e8cbc8b804325` |
| plan28 | MT | static_fields | `76b1166d8e41e89b63782af05cdd5977aac9b3e79f902528dd35c0f55dfcf9c7` |
| plan28 | MT | substring | `c188f92b6cc0e4a0d4bbb30f573b01a3d26cacc613b0c994a7a41c662b8fb45c` |
| plan28 | MT | synchronized | `9c2aaeae93fa1ff4dbecfc8dffe5d4251a1315258af02fb718a4979b05819a94` |
| plan28 | ST | end_to_end | `77b45ae275ab5b12c9a52080bdde65c3c1f001f5577b87eb88d01ecade64b8df` |
| plan28 | ST | static_fields | `e6c7d13457250d796fe7612b43da0e4b4fce89db36faf6987c52de5c1531b037` |
| plan28 | ST | substring | `08afd92196ff9dbdba2fdbe14266233c7caf33ce2e9d5ee2a279a233fbe898a6` |
| plan28 | ST | synchronized | `eb3cd6dc2e4c8db401aa067997695bc7e855749316675f44498687500b7de757` |

All fixed-work instruction counts are within about +0.3% of the pre-Plan-31 baseline except the synchronized rows, which drop 7% (the synchronized entry no longer runs an injected `Monitor.Enter` call). Wall times are within ±3.2% except:

- **MT `string` +5.5–7.1% vs pre-Plan-31 (+4.1% vs Plan 28).** Repeated four more alternating rounds: candidate 365–373 ms, pre 344–349 ms, Plan 28 354 ms, so the difference is repeatable. Instructions differ by +0.13%, and cycle sampling puts 49.9% (pre) vs 52.0% (candidate) of cycles in the unchanged `intrinsic_string_is_null_or_white_space` bulk loop. This is the code-placement-sensitive hotspot already diagnosed and accepted in Plan 30 (`30-step20-final-performance.md`: +6.6% with identical self instructions). The b20c0e16 tree measured 363.8 ms on 2026-12-08 in `31-construction.md` against 368.7 ms for its candidate; the faster 345 ms pre binary here comes from the rebuilt layout, so the delta is not a Plan 31 operation cost. No scheduling or layout tweak was made. ST `string` is −0.7%.
- ST `synchronized_uncontended` −7.2% and MT −8.1% are improvements (uncontended entry fast path); no row regresses by more than the string case.

## Review follow-up

- `GetGenericArguments` checks GC pressure before consuming the receiver or materializing any
  wrapper. The old inner-loop check could restart the synchronous handler after a local
  canonical lookup had published a wrapper, even though the result array was still private.
- Synchronized ownership is released when native cleanup discards a child or suspended frame,
  and when an executor or finalizer segment is abandoned. Cancelling a pending entry releases
  nothing; cancelling an activation while its acquired frame survives leaves ownership with
  that frame. The teardown regression checks that dropping an executor after acquisition
  releases the frame's level and does not release an independent recursive level.
- The owned `.cctor` probe now uses `initializer_key` too. Static field paths already pass a
  declaring-type-only lookup. The remaining synchronous reflection marshalling record is
  named `NativeReflectionArguments`; it carries no continuation and does not cross an await.
- Forced collection between ordered canonical results is scoped to one VM, keeping both
  collection regressions independent under parallel `cargo test`.

The matched timings above describe the implementation exit binaries, not a rerun on the
review patch. Code placement is the best-supported explanation for the observed MT `string`
delta, not a controlled proof of causation; the wall-time regression remains visible in the table.

Verification of the review follow-up: `./check.sh --full` passed in 14m43s, including the
build-script probes, all ten feature combinations (1,233 ST, 1,588 MT, and 1,604 MT with
`validation-all`), and the three optional feature guards. Pinned Tree Borrows runs passed for
executor-drop monitor ownership in ST and MT, collection between canonical results in MT, and
native worker teardown in MT (one exact test passed in each run). The obsolete-name `rg` audit
returned no matches under `crates/`.
