# Owned invocation at callee installation

## Source and ownership

The predecessor source revision was `27c703d0f35a86321e82907db6ab7dab72489b2a`; the final source/test patch for this slice has SHA-256 `4dfc695329ddde510d9dce8f3c5549dfdedc71c480f8b5d011f764e74e39bf50`.

Direct IL dispatch, native-child dispatch, `tail.`, `jmp`, and `newobj` now pass an owned `CallInvocation` to callee installation rather than writing destination scratch state. Ordinary managed calls retain the checked caller stack window. `jmp` derives its destination from authoritative argument homes. Constructor completion carries its explicit receiver home, and a value receiver or string result is published only after successful completion. Native-parent destination selection is limited to redirect and intrinsic-constructor fallback paths; ordinary managed dispatch uses only the checked caller/root destination. The five obsolete `CallState` fields and all cleanup/restore writes are removed.

The final hot-path refinement makes `CallInvocation` destination-only. The optional result-shape contract remains in the traced queued packet and is validated at dequeue, before initialization or callee installation; this preserves retained string-constructor contracts without a retained-only branch in shared direct dispatch. The selected-sync retry descriptor and traced pending invocation remain owned by their existing resume stages; native effect taking and park-ticket ownership are later Plan 35 slices. No synchronization protocol or cross-arena root transfer was changed. Accordingly Loom/STW, worker, and shared-table models were not rerun; the directly affected root-transfer Miri rows below were rerun.

## Correctness validation

Both feature lanes compiled the VM library test binary with `--no-run`:

- ST: `cargo test -p dotnet-vm --lib --no-default-features --no-run`
- MT: `cargo test -p dotnet-vm --lib --no-default-features --features multithreading --no-run`

The ten exact native regressions below passed in both ST (`--no-default-features`) and MT (`--no-default-features --features multithreading`), with `-- --exact --test-threads=1`:

- `ordinary_managed_invocations_do_not_allocate_native_state`
- `native_newobj_completes_string_and_value_receiver_after_gc`
- `managed_newobj_retains_receiver_until_publication`
- `managed_newobj_abort_after_receiver_mutation`
- `managed_newobj_throw_after_receiver_mutation`
- `string_newobj_selects_sync_or_retained_result`
- `substring_dispatch_and_tail_calls_use_common_driver`
- `native_child_tail_decline_returns_to_live_operation`
- `native_child_jmp_returns_to_native`
- `deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum`

`bash scripts/check_committed_invocations.sh` passed all nine committed selectors in both lanes, natively and under pinned `nightly-2026-05-27` Miri Tree Borrows (`-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks`, `RAYON_NUM_THREADS=1`):

- `queued_redirect_keeps_changed_operand_rooted_through_initializer`
- `queued_redirect_resumes_real_sync_target_after_safepoint_yield`
- `queued_sync_redirect_abort_consumes_without_reply`
- `committed_call_gc_stop_precedes_sync_child_completion`
- `committed_sync_invocation_selects_and_completes_once`
- `direct_sync_invocation_resumes_selected_backend`
- `direct_make_generic_type_resumes_across_gc`
- `committed_sync_target_abort_does_not_retry_or_reply`
- `committed_redirect_initializer_resumes_without_replay`

The Plan 30 allocation control `ordinary_managed_invocations_do_not_allocate_native_state` also passed in ST and MT under Tree Borrows. Its native positive control observes exactly one future and one `DynamicRootSet`; a real managed IL caller-to-callee call and both returns add neither. The affected root-transfer rows passed under Tree Borrows: `native_activation_nested_return_is_copied` and `native_activation_managed_calls_through_frames` in ST and MT, and `native_activation_foreign_child_return_survives_collection` in MT.

## Matched end-to-end timing

The final source candidate was built uninstrumented with Rust/Cargo 1.95.0, `bench-fat`, and .NET SDK 10.0.114. The host was the Ryzen 9 9900X, CPU 8, powersave governor, and `RAYON_NUM_THREADS=4`. All exact `end_to_end` IDs (`dispatch`, `stack`, `reflection`, `string`) were prewarmed and timed on the same fixture directory; each measurement used a fresh Criterion home and `--bench <ID> --exact --sample-size 10 --warm-up-time 2 --noplot`, with 24-second measurement targets except 36 seconds for `stack`. Lane and side order were reversed on the second round. All 48 measurements completed without warnings; maximum sampled whole-host busy was 28.4%.

The three compared executables were: post-33 baseline (`prev`, source `3641de81`, executable source identical to the Plan 35 step-1 predecessor at `aa49eb1092dd216a78eadb916fad0a4c9f5ce98c`); slice-1 predecessor (`candidate`, source revision `27c703d0`); and this final slice-2 candidate (`step2`). Their SHA-256 hashes are:

| Lane | Post-33 | Slice-1 predecessor | Slice 2 |
|---|---|---|---|
| ST | `e4d65665c8ab6aae44c5aa98d88cc59da0bca2dc14658007adcfc5564fece24c` | `026b392456ab9367583b34fdb4bbea1fee7277270e20b123300cd921c5d8d453` | `2870c33b42b7ec32b70f8d4c53d9718ea6386bf33467cae988cdecc4584aa0f1` |
| MT | `1f89710ae7b75176f8d9893af181b43c5312c2e70a5f5d89d362ade0d0391077` | `1b4a52dff808884381c4a4d9e5428f3f4d61a1fb77e656cc119788c9bcbd14a8` | `687bbbc2079c9b6803fd353d7b7667408ab66d48fa995690a5e131cef06c9582` |

The exact Plan 34 `support.dll` SHA-256 `d12de4a6a4c5a5e949a4e8de6dd125cc859cde0c434f7b4c9f850ada90c11cc5` was verified embedded in all six binaries. The 143 benchmark fixture DLL path/hash pairs matched the prewarm manifest after timing.

Each cell is Criterion's mean and 95% confidence interval in milliseconds. `Δ pred` and `Δ post33` compare slice 2 with the slice-1 predecessor and post-33 baseline, respectively; the two percentages are round 1 / round 2.

| ID | Lane | Post-33 r1 / r2 | Slice-1 predecessor r1 / r2 | Slice 2 r1 / r2 | Δ pred | Δ post33 |
|---|---|---|---|---|---:|---:|
| dispatch | ST | 363.31 [362.95, 363.72] / 360.12 [359.80, 360.54] | 360.67 [360.05, 361.25] / 367.79 [367.43, 368.15] | 358.11 [357.70, 358.74] / 357.53 [357.24, 358.24] | -0.71%, -2.79% | -1.43%, -0.72% |
| dispatch | MT | 385.57 [382.01, 387.84] / 393.48 [391.77, 394.31] | 393.22 [390.95, 394.70] / 392.53 [389.01, 395.82] | 384.94 [382.45, 386.76] / 382.44 [379.96, 383.71] | -2.11%, -2.57% | -0.16%, -2.81% |
| stack | ST | 467.00 [466.01, 467.96] / 471.73 [471.18, 472.98] | 474.62 [473.76, 475.71] / 468.70 [466.67, 472.02] | 470.22 [469.18, 471.36] / 465.45 [465.01, 466.14] | -0.93%, -0.69% | +0.69%, -1.33% |
| stack | MT | 474.53 [473.71, 475.86] / 470.78 [470.25, 471.75] | 476.47 [475.78, 477.40] / 476.96 [475.66, 478.62] | 480.52 [479.65, 481.09] / 465.82 [464.33, 467.18] | +0.85%, -2.34% | +1.26%, -1.05% |
| reflection | ST | 254.30 [253.89, 254.85] / 252.42 [252.08, 252.80] | 254.14 [253.78, 254.75] / 251.99 [251.49, 252.53] | 252.21 [251.70, 252.80] / 252.76 [252.44, 253.23] | -0.76%, +0.31% | -0.82%, +0.13% |
| reflection | MT | 285.19 [283.18, 286.15] / 283.87 [283.62, 284.42] | 283.00 [282.55, 283.54] / 284.08 [282.33, 285.01] | 283.33 [282.31, 284.19] / 282.69 [282.41, 282.91] | +0.12%, -0.49% | -0.65%, -0.42% |
| string | ST | 329.11 [327.33, 330.78] / 327.92 [326.79, 328.83] | 354.70 [353.74, 355.81] / 352.52 [351.88, 353.35] | 326.83 [325.91, 327.91] / 327.63 [327.09, 328.10] | -7.86%, -7.06% | -0.69%, -0.09% |
| string | MT | 344.45 [343.39, 346.12] / 347.59 [343.34, 353.23] | 357.05 [348.00, 370.05] / 340.37 [339.28, 341.33] | 364.49 [362.66, 365.99] / 365.14 [364.63, 366.03] | +2.08%, +7.28% | +5.82%, +5.05% |

The extra source optimization removed retained-only result-contract metadata from the shared direct-dispatch path. MT dispatch moved from its earlier repeatable regression to -2.11% / -2.57% versus slice 1; MT reflection is within +0.12% / -0.49%. MT stack varied between +0.85% and -2.34% versus slice 1. MT string remains slower in both rounds: +5.82% / +5.05% versus post-33 and +2.08% / +7.28% versus slice 1. The ST string delta accepted for slice 1 is absent: slice 2 is within -0.69% / -0.09% of post-33.

Six interleaved `perf stat -r 5` fixed-work runs for each MT dispatch and string case used `--bench <ID> --exact --test` across all three binaries. For dispatch, mean user instructions were 16,721,069,287 (post-33), 16,720,067,228 (slice 1), and 16,727,067,874 (slice 2), or +0.042% for slice 2 versus slice 1; mean user cycles were 8,540,332,908, 8,537,202,790, and 8,536,931,342 (-0.003%). For string, mean instructions were 20,866,996,490, 20,867,226,260, and 20,868,473,615 (+0.006%); mean cycles were 8,360,754,798, 8,366,883,204, and 8,431,415,620 (+0.77%). These fixed-work process measurements include startup/teardown and do not explain the warm Criterion delta or establish its microarchitectural cause.

The maintainer directed one further source-level optimization pass and authorized accepting the remaining measured regression afterward. The matched timing gate has been run on the final source; the residual MT string tradeoff is accepted for this slice, not presented as a no-regression result. No alignment, padding, or unrelated workload changes were added. Raw round manifests/logs, fresh Criterion homes, binary hashes, fixed-work counters, and fixture checks are retained locally under `target/perf-traces/35/step2-optimized/` (ignored local artifacts).
