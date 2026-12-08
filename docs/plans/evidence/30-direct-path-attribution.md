# Plan 30 direct-path attribution and resolution

**Date:** 2026-12-07 UTC. Host: AMD Ryzen 9 9900X (timed processes pinned to CPU 8), Rust/Cargo 1.95.0, .NET SDK 10.0.114, `RAYON_NUM_THREADS=4`, custom Rust flags unset.

The earlier revalidation left a repeatable +1.2–1.3% fixed-work instruction increase in `substring_empty_small` without a cause ([30-final-revalidation.md](30-final-revalidation.md)). The retained fixed-work measurements show that the increase reached +4.4% with the bounded-driver change and was absent from the measured final build. This record reports the profiling attribution and the separate wall-time regression that was not visible in instruction counts. The raw Callgrind captures are no longer available to verify the exact per-function breakdown; the retained A/B measurements and sampled disassembly corroborate the driver diagnosis.

## Reproducing

Sources are exported with `git archive`: baseline `edb7e906`, step 10 `077875c4`, step 11 `34429fb2`, step 12 `987ce28c`, step 13 `a1de13eb`, step 14 (HEAD before this change) `85224816`, and the working tree for the fixed runtime. Each variant is built in its own `CARGO_TARGET_DIR`:

```sh
cargo bench --profile profiling -p dotnet-benchmarks --no-default-features \
  --features multithreading --bench substring --no-run        # attribution (symbols + DWARF)
cargo bench --profile bench-fat -p dotnet-benchmarks --no-default-features \
  [--features multithreading] --bench end_to_end --bench substring --no-run   # timing
```

Fixed work (MT `substring_empty_small`, five repeats, one CPU):

```sh
taskset -c 8 perf stat -r 5 -e instructions:u -- <bin> --bench substring_empty_small --exact --test
valgrind --tool=callgrind --callgrind-out-file=<out> <bin> --bench substring_empty_small --exact --test
```

Callgrind output was reduced to exact per-function self and inclusive instruction counts, compared by function name between variants. Disassembly (`objdump -C -d`) of the hot loop and per-instruction callgrind counts (`--dump-instr=yes`) gave per-iteration instruction costs. Wall-time causality used `perf stat -e cycles:u,instructions:u,ls_bad_status2.stli_other:u` and `perf record -e cycles:u` plus `perf annotate` on `end_to_end/dispatch`.

## Attribution of the added instructions

Fixed-work `instructions:u`, profiling build, MT `substring_empty_small`:

| Variant | Instructions | Δ vs baseline |
|---|---:|---:|
| Baseline `edb7e906` | 2,097.9 M | — |
| Step 10 | 2,102.8 M | +0.23% |
| Step 11 (queued redirects, destination at dispatch) | 2,124.4 M | +1.26% |
| Step 14 / HEAD (bounded driver) | 2,189.7 M | +4.37% |
| Fixed runtime | 2,098.1 M | +0.01% |

Callgrind at HEAD against baseline (+92.3 M self instructions over 640,023 IL instructions and 80,000 calls: two `Substring` and two `Length` per iteration):

| Cause | Function(s) | Added |
|---|---|---:|
| Driver loop overhead per IL instruction | `run_inner` (loop with abort, GC, budget and action selection) +46.5 M; `complete_driver_instruction` out of line +25.0 M; a second `VesContext` built and dropped just to select the action +11.5 M; `dispatch_monomorphic` outlined +13.5 M | ≈ +96 M gross, ≈ +68 M net of removed work (`StepResult::eq` −18.2 M, `step_normal` −13.1 M) |
| Destination-window work per call | `dispatch_method` +8.6 M, `dispatch_resolved_method` +9.2 M, two extra `MethodDescription::signature` lookups in `invocation_destination` per call (`method_signature`, `signature`, `index`, `index_for`: +14.5 M), `method_initialization_target` +2.6 M | ≈ +35 M gross, ≈ +22 M net of the removed `dispatch_method_with_mode`/`inline` wrappers (−12.5 M) |

Step 11 alone contributes +21 M in the loop and the call-path items above; steps 13 and 14 contribute the rest of the loop growth. Cause and effect were confirmed by removing each item and re-measuring (below), not only by correlation.

## Resolution

The runtime keeps the same destination protocol, quantum accounting and safety checks; the changes remove work around them:

- `DriverAction::select` reads the passive call, frame and exception state directly, with a three-test ordinary-instruction fast path, instead of building a `VesContext` per action. The redundant budget-exhaustion test before the debit is gone (`debit_driver_transition` already refuses at zero), in the engine and `VesOps::run`.
- `dispatch_monomorphic` is `#[inline(always)]` again, so each driver loop inlines the table instead of paying a call and result spill per instruction.
- Runs of ordinary instructions execute in bursts of at most 8: the loop polls abort and GC stop once per burst, re-selects the action before every instruction, stops on any non-`Continue` result, and debits each instruction from the 32-action quantum. Every non-instruction action still polls individually. This is stronger than the former 32-instruction polling interval.
- `unified_dispatch_common` passes the operand count it already read to `dispatch_method_with_arguments`, so the direct call computes its caller window with no further signature lookup. A `debug_assert!` checks the count against the final method's signature.
- `step_normal` builds `Continue`, `Yield` and `Exception` results as fresh values again instead of moving the 80-byte `StepResult` through a by-value helper.

### Wall-time regression and its cause

Instruction counts alone were not enough: after the instruction fixes `end_to_end/dispatch` (ST) still ran at 7.78 G cycles against 7.57 G for baseline, with fewer instructions than baseline. Cycles on `dispatch` (ST, `bench-fat`):

| Variant | cycles:u | instructions:u |
|---|---:|---:|
| Baseline | 7.57 G | 15.00 G |
| Step 10 / 11 / 12 / 13 | 7.47 / 7.48 / 7.47 / 7.47 G | 14.98 / 15.04 / 15.04 / 15.06 G |
| Step 14 / HEAD | 7.89 G | 15.71 G |
| Instruction fixes, `step_normal` still using `complete_driver_instruction(res)` | 7.78 G | 14.93 G |
| Final runtime | 7.48 G | 14.86 G |

`perf annotate` of `step_normal` showed 99% of its samples on two 16-byte `movups` loads that copy `res` out of its stack slot straight after the 8-byte stores that wrote it (the hazard documented on `step_normal`). That copy came from `complete_driver_instruction(res)` taking and returning the `StepResult` by value. Restoring the per-variant `match` removed it. Burst length was not the cause: disabling bursts left cycles at 7.84 G.

## Matched ST/MT Criterion and fixed-work matrix (final tree)

Baseline and final `bench-fat` executables were built separately (`CARGO_TARGET_DIR` per variant and lane), prewarmed with `--test`, then measured back to back with alternating baseline/current order per selector (so drift does not favour one side):

```sh
taskset -c 8 <bin> --bench <selector> --exact --sample-size 30 --warm-up-time 3 \
  --measurement-time <60|240> --noplot --save-baseline plan30-step15
taskset -c 8 perf stat -r 5 -e instructions:u -- <bin> --bench <selector> --exact --test
```

240 seconds for `reflection` and `gc`, 60 for the rest; fixture hash and selectors as in [30-invocation-baseline.md](30-invocation-baseline.md). All 36 Criterion runs and 36 five-repeat fixed-work commands exited successfully. Times are Criterion mean milliseconds; instruction counts are `perf stat` means (process-wide, including setup).

| Lane | Selector | Baseline ms | Final ms | Wall Δ | Fixed instructions | Instr. Δ |
|---|---|---:|---:|---:|---|---:|
| ST | `dispatch` | 376.155 | 354.065 | −5.87% | 14,996,959,317 → 14,856,627,313 | −0.94% |
| ST | `stack` | 493.448 | 460.595 | −6.66% | 17,962,476,705 → 17,674,909,441 | −1.60% |
| ST | `reflection` | 254.986 | 252.009 | −1.17% | 13,000,193,008 → 12,965,607,532 | −0.27% |
| ST | `string` | 357.409 | 341.232 | −4.53% | 19,215,171,431 → 19,110,974,663 | −0.54% |
| ST | `alloc_throughput` | 347.786 | 344.527 | −0.94% | 14,142,220,145 → 14,092,256,199 | −0.35% |
| ST | `gc` | 253.286 | 244.624 | −3.42% | 13,089,114,558 → 13,041,846,116 | −0.36% |
| ST | `gc_cross_arena` | 88.813 | 85.445 | −3.79% | 11,296,639,718 → 11,263,380,677 | −0.29% |
| ST | `substring_empty_small` | 113.590 | 113.458 | −0.12% | 2,089,741,521 → 2,081,685,722 | −0.39% |
| ST | `substring_large` | 15.741 | 15.755 | +0.09% | 1,022,450,426 → 1,025,939,749 | +0.34% |
| MT | `dispatch` | 410.169 | 393.353 | −4.10% | 15,210,215,471 → 15,073,192,040 | −0.90% |
| MT | `stack` | 503.732 | 469.724 | −6.75% | 18,036,533,076 → 17,828,208,361 | −1.16% |
| MT | `reflection` | 288.673 | 282.813 | −2.03% | 13,371,854,480 → 13,344,618,348 | −0.20% |
| MT | `string` | 340.035 | 332.681 | −2.16% | 19,294,051,325 → 19,206,764,608 | −0.45% |
| MT | `alloc_throughput` | 367.016 | 365.859 | −0.32% | 14,292,841,982 → 14,232,054,135 | −0.43% |
| MT | `gc` | 270.748 | 264.956 | −2.14% | 13,215,164,098 → 13,163,602,615 | −0.39% |
| MT | `gc_cross_arena` | 98.638 | 95.946 | −2.73% | 11,355,604,445 → 11,334,087,184 | −0.19% |
| MT | `substring_empty_small` | 114.881 | 112.485 | −2.09% | 2,103,651,495 → 2,099,620,423 | −0.19% |
| MT | `substring_large` | 27.089 | 26.878 | −0.78% | 1,026,975,451 → 1,026,825,203 | −0.01% |

No row is slower beyond Criterion noise. ST `substring_large` (+0.09% wall, +3.5 M of ~1.02 G, mostly setup) is the only non-negative row; it exercises the chunked asynchronous path, not the direct path. The earlier MT `substring_empty_small` instruction increase (+1.28%) is gone (−0.19%).

Executables (SHA-256 / ELF build ID, final tree): ST `end_to_end` `6e0ef3ab…2f57` / `1d6539ef00760eaa588650e694c09f9832cd7da5`, ST `substring` `6e4edf61…fd76` / `aa0dd5802b53a0cba97a674c3b0f310cd726930e`, MT `end_to_end` `779f4c77…5ed2` / `6293e3dc685b7ffcfe780d19523f5df43cdcfbf4`, MT `substring` `a6fa11ec…3025` / `cf27ec261477db475025419dc14c1dcbaf04c57a`. Baseline: ST `end_to_end` `8ee44058…48ea` / `1d3e18022b8dd4cf5849971b3a6ecbea443fad88`, ST `substring` `ae35ccdf…6ffe` / `4be5d25aa6b4ee1d743d9bea8b4b5e9a488f8b3e`, MT `end_to_end` `e2b7099c…d240` / `ace0b4651d59ab19f46696091a89d13b45cdd3ca`, MT `substring` `2fceaff6…0949` / `c11875436ff7f47cce27ace76c6f9acb733da9ee`.

## Correctness and safety on the exact tree

- `./check.sh --full && bash scripts/check_committed_invocations.sh` passed (full shared feature matrix, build-script regression probes, pinned Tree Borrows diagnostic guards). Back to back the two commands take about 24 minutes wall clock on this 24-thread host: roughly 12.5 to 14.5 minutes for the full matrix and about 9 minutes for the committed-invocation script, which runs its twenty `cargo` invocations one at a time.
- New regression `engine_run_bursts_of_instructions_respect_the_32_action_quantum` (`ExecutionEngine::run`, ST and MT): a 42-instruction body yields at exactly 32 debited transitions and ip 32, then returns with the remaining 10; existing quantum, abort/GC-precedence and depth tests still pass.
- The full check exposed two failures that were already present at the previous commit and are fixed here: the async-dispatch probe (`scripts/tests/async_dispatch_probe.rs`) still expected the pre-driver `Yield` from the step that starts a native activation (now `NativeSuspended`, with the abstract-virtual route yielding in the same step), and the fuzzing mock `.ctor` returned with a value on the stack, which the exact return-shape check rejects.

## Limits

- Raw callgrind, `perf` and Criterion artifacts are host-local under `~/.cache/plan30-step15/` (`runs/`, `crit/`, `exp/`). The first callgrind captures for HEAD and baseline were deleted by a later `./check.sh --full` (its build-script probes clean `target/`); the tables above are the recorded outputs, and the profiles are reproducible from the listed commits and commands.
- Fixed-work counts include startup, loading and teardown; attribution used function-level counts inside the executor loop and call path. Wall-time deltas below about 1% are within Criterion noise on this host.

## Verification of the measured tree (2026-12-07)

The runtime base is `8522481665a2fcfaff66d4b8391a19235870cbd6`. The SHA-256 of `git diff HEAD --binary` restricted to `crates/dotnet-vm/build_support/codegen.rs`, `crates/dotnet-vm/src/{dispatch/mod.rs,fuzzing.rs,native_substring_tests.rs,stack/call_ops_impl.rs,stack/context.rs,stack/context_ops.rs}`, and `scripts/tests/async_dispatch_probe.rs` is `a4058d3dd741189a8ab0174a7570fe489999f65718830f5d175f727d7a5e360a`. No runtime source changed between those captures and the checks below; these results predate the final review fixes. The measured ST/MT benchmark executable identities and build IDs are listed above.

- `./check.sh --full` completed all ten feature combinations, build-script regression probes, fixture generation, support-slot checks, and optional diagnostic guards. It printed `All checks passed!` at 16:13:43 UTC after 905 seconds; the final optional suite reported 449 passed and 4 skipped. The invocation was given a 1,800-second command timeout, and no feature, selector, or assertion was weakened. The full output is host-local at `~/.cache/plan30-step15/full-check-verified-20261207T155838Z.log` (SHA-256 `ea466ab8e3a49852236d9d465e539339ddfa51e438ed7538ddfd14ae04d21a1e`).
- After the matrix, `bash scripts/check_committed_invocations.sh` passed independently in 586 seconds: all five committed-call selectors passed natively and under pinned Tree Borrows in both ST and MT (20/20 executions). Its output is `~/.cache/plan30-step15/committed-safety-verified-20261207T161357Z.log` (SHA-256 `1ebc56bf990359f98c2e5792f4a32f8284767ec51a2b0fb89914f7758aaab1f4`).
- Re-read all 18 final matrix rows against the raw Criterion `estimates.json` files and 36 fixed-work logs: all 36 displayed Criterion means match at three-decimal precision, every fixed-work mean matches exactly, and all 36 commands report five successful bodies and exit 0. Current executable SHA-256 values rechecked against the retained binaries: ST `end_to_end` `6e0ef3ab94fbd694efb4a3528a74e3ca1ed79c7c3662324823d3063dff962f57`; ST `substring` `6e4edf6100ee31efd5a6f267267ed73ea4165386c3cf00b69bd8b50f2455fd76`; MT `end_to_end` `779f4c77f9ed00ffae7c4eb9b65fcae4b60ba55146c4a481440e7e2423255ed2`; MT `substring` `a6fa11ec0a60bf638fe5ed1b39fd4296a436a8cd1243824c5be4352286533025`.
- Rechecked the driver A/B against the retained sampled disassembly: the two post-store `StepResult` loads account for 54.99% + 44.72% = 99.71% of `step_normal` samples in `perf-head.data`, and 65.90% + 33.41% = 99.31% in the helper-path `perf-current.data`. The final benchmark binary's `step_normal` disassembly has no `complete_driver_instruction` call, consistent with rebuilding the common outcomes directly. Reviewed annotations and the final disassembly are retained under `~/.cache/plan30-step15/review/`.
- The direct destination-window change passes the resolved signature's already-computed operand count into the common dispatch, with a debug assertion that the final target has the same argument count. The recorded Callgrind attribution assigns the redundant signature reads and driver-loop costs by function; its original raw Callgrind captures were deleted by `check.sh`'s `target/` clean, as noted above, so those counts remain the recorded output rather than a newly reprocessed raw profile. The retained counters, A/B notes, source diff, and sampled assembly agree with the documented interpretation; no remaining fixed-work cost is suppressed (the ST/MT `substring_empty_small` rows are −0.39%/−0.19% instructions versus baseline).
