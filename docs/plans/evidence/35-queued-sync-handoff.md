# Queued synchronous redirect handoff

## Scope and ownership

The predecessor is `aa49eb1092dd216a78eadb916fad0a4c9f5ce98c`; its executable
sources are identical to the post-33 baseline at `3641de81` (the intervening changes are
documentation). The candidate runtime and test patch against that predecessor has SHA-256
`81712ea6efc6dab5b5b6e8bb3ff5d84f63919a92a6f1fae6a90ad6db8c679099`;
the patch and build inputs are retained under `target/perf-traces/35/inputs/` on this host.

An abstract-slot redirect now carries the original call's result shape along with its
resolved target, transformed operands, and return destination. When the selected target
is the synchronous `GetGenericArguments` handler, dispatch moves that packet directly
into the selected continuation. Its backend descriptor is not cloneable. On a pre-work
safepoint yield the operands and selection are retained together in traced storage, and
resume calls the already selected backend without reclassifying the method or installing a
destination scratch field. Caller frame identity and the original destination are checked
separately. The MT route requires the generic argument wrappers to be published first:
otherwise the handler can start a canonicalization operation, so it stays on the existing
native-aware path. The real IL fixture uses implicit virtual signature resolution; its
minimal CoreLib omits unrelated explicit MethodImpl declarations, so the test supplies an
empty override map, not a target or return destination.

Direct IL dispatch, native child dispatch, constructors, `tail.`, `jmp`, other synchronous
handlers, other redirects, and MT canonicalization misses retain the existing installation
and selection machinery. In particular, return shape is not yet supplied by all redirect
sources and the four destination slots, constructor slot, and legacy synchronous candidate
remain necessary for those paths. They are not evidence of a completed dispatch migration.

## Validation

The committed harness runs exact ST (`--no-default-features`) and MT
(`--no-default-features --features multithreading`) selectors natively and under pinned
`nightly-2026-05-27` Miri with Tree Borrows, isolation disabled and leaks ignored:

- `queued_redirect_keeps_changed_operand_rooted_through_initializer`
- `queued_redirect_resumes_real_sync_target_after_safepoint_yield`
- `queued_sync_redirect_abort_consumes_without_reply`
- `committed_call_gc_stop_precedes_sync_child_completion`
- `committed_sync_invocation_selects_and_completes_once`
- `direct_sync_invocation_resumes_selected_backend`
- `direct_make_generic_type_resumes_across_gc`
- `committed_sync_target_abort_does_not_retry_or_reply`
- `committed_redirect_initializer_resumes_without_replay`

The real-IL cases count one abstract redirect, one selected backend and one move into
retention, force a collection, and check one result/IP advance or terminal abort without
result/advance. The MT-only
`queued_sync_redirect_with_uncanonical_arguments_uses_legacy_dispatch` also passed native
and pinned Tree Borrows with the same flags. CI cross-arena selectors
`ordinary_managed_invocations_do_not_allocate_native_state` and
`native_activation_nested_return_is_copied` passed in both ST and MT under Tree Borrows;
the former is the separate Plan 30 native-future/root-set allocation control, not an
allocator trace of the timing binaries.

In both lanes the native exact selectors `ordinary_managed_invocations_do_not_allocate_native_state`,
`native_child_tail_decline_returns_to_live_operation`, `native_child_jmp_returns_to_native`,
`native_initializer_child_cleanup_precedes_outer_filter`,
`native_error_retires_initializer_frame_before_future_drop`,
`native_future_owner_revokes_control_before_drop`,
`native_newobj_completes_string_and_value_receiver_after_gc`,
`managed_newobj_retains_receiver_until_publication`, `managed_newobj_abort_after_receiver_mutation`,
`managed_newobj_throw_after_receiver_mutation`, `string_newobj_selects_sync_or_retained_result`,
and `deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum` passed.
Both VM library clippy feature lanes passed with `-D warnings`. Loom wake/STW/shared-table
models were not rerun: this change neither alters their synchronization nor transfers
ownership across arenas. Existing cross-arena root transfer controls above and the
committed harness cover the affected retained operands.

## Call-boundary timing

The matched predecessor and candidate were uninstrumented `bench-fat` builds with
Rust/Cargo 1.95.0 and .NET 10.0.114/10.0.14, on the Ryzen 9 9900X host, CPU 8,
`RAYON_NUM_THREADS=4`, and the `powersave` governor. `DOTNET_SKIP_BUILD=1` reused the
same verified Plan 34 `support.dll` in all four builds (SHA-256
`d12de4a6a4c5a5e949a4e8de6dd125cc859cde0c434f7b4c9f850ada90c11cc5`);
the exact bytes were checked in each executable. All binaries used the same actual fixture
output directory, verified by SHA-256 before and after prewarming and timing. Each exact
`end_to_end` ID was prewarmed with `--test`, and each timing run used its own fresh Criterion
home and `--bench <ID> --exact --sample-size 10 --warm-up-time 2 --noplot`. The measurement
target was 24 seconds, or 36 seconds for `stack`. Predecessor/candidate order and ST/MT
lane order were reversed on repeat. Five-second aggregate host CPU busy samples were below
35% throughout. The first 24-second ST `stack` predecessor attempt warned that ten samples
needed longer; it is retained but excluded, and all `stack` runs were recaptured at 36 seconds.
The 32 accepted runs had no Criterion duration warnings. The timings, raw samples, exact
commands, busy samples, executable/fixture hashes, build logs and rejected attempt are in
host-local `target/perf-traces/35/`.

Each cell is the unprofiled Criterion mean and 95% CI in milliseconds; repeats are not
pooled. The percentage is candidate versus the paired predecessor mean.

| ID | Lane | Predecessor r1 | Candidate r1 | Predecessor r2 | Candidate r2 | Deltas |
|---|---|---:|---:|---:|---:|---:|
| dispatch | ST | 364.01 [362.48, 365.84] | 357.19 [356.72, 357.68] | 363.78 [363.41, 364.18] | 359.76 [359.20, 360.60] | -1.88%, -1.11% |
| dispatch | MT | 374.80 [372.07, 377.79] | 381.77 [378.64, 384.38] | 381.51 [378.81, 383.76] | 388.31 [385.86, 390.72] | +1.86%, +1.78% |
| stack | ST | 466.98 [465.45, 468.79] | 466.56 [465.43, 468.04] | 468.50 [468.02, 469.02] | 470.36 [469.38, 471.50] | -0.09%, +0.40% |
| stack | MT | 471.63 [469.89, 473.22] | 473.42 [472.40, 474.49] | 478.83 [477.15, 480.85] | 470.27 [468.95, 471.79] | +0.38%, -1.79% |
| reflection | ST | 256.03 [253.32, 260.20] | 252.85 [252.31, 253.38] | 252.39 [251.71, 253.15] | 252.70 [251.95, 253.36] | -1.24%, +0.12% |
| reflection | MT | 277.28 [276.93, 277.63] | 278.80 [278.06, 279.66] | 279.34 [278.65, 280.05] | 279.64 [279.10, 280.14] | +0.55%, +0.11% |
| string | ST | 326.96 [325.22, 328.24] | 346.60 [341.84, 350.54] | 328.01 [327.73, 328.29] | 347.08 [341.82, 351.75] | +6.01%, +5.81% |
| string | MT | 337.16 [335.45, 338.71] | 344.30 [341.83, 346.68] | 342.61 [340.03, 345.37] | 343.59 [340.29, 347.59] | +2.12%, +0.29% |

The ST `string` wall-time increase repeats with reverse order. Six separately interleaved
fixed-work process runs (`perf stat`, one exact `--test` body, including startup and
teardown) averaged 19,974,211,599 versus 19,973,379,510 user instructions (-0.004%) and
7,764,628,476 versus 7,904,060,774 user cycles (+1.80%). For MT `dispatch` the same
control averaged 16,719,445,699 versus 16,721,289,628 instructions (+0.011%) and
8,540,956,819 versus 8,528,111,082 cycles (-0.15%); this is not a warm Criterion cycle
measurement and does not explain the timing delta.

Separate 999 Hz user-cycle profiles of the uninstrumented ST string binaries produced
12,952 and 13,116 samples, respectively, with zero reported lost samples. The unchanged
`intrinsic_string_is_null_or_white_space` accounts for 49.06% versus 51.83% of recorded
cycle periods. Its hot Unicode loop has the same instructions and relative control flow,
but its function address shifts from `0x446500` to `0x446510`; the sampled `xor` in that
loop rises from 20.95% to 36.02% of this function's sampled periods. These observations
are consistent with the previously documented placement-sensitive string workload in
[Plan 30](30-step20-final-performance.md#mt-string-workload) and
[Plan 32](32-scheduling-exit.md#repeatable-performance-finding-and-scheduling-counts), not
proof of a specific microarchitectural cause. Historical acceptance is not a substitute for
accepting this new predecessor/candidate difference.

Two separate, uncommitted cold-path outlining variants were screened against the same ST
predecessor, with the same support bytes and fixture. Fixed-work instruction counts remained
essentially unchanged, but their mean cycle counts were 7.888 billion and 7.915 billion
versus their respective 7.733 billion and 7.743 billion predecessor controls. Neither
removed the observed cost; neither variant is in the candidate. No padding, alignment flag,
or unrelated string change was added to conceal it.

The maintainer accepted the measured ST `string` wall-time regression for this slice after
reviewing the paired timings and placement-sensitive diagnosis. This accepts the observed
tradeoff; it does not establish the underlying microarchitectural cause or eliminate the
cost for later slices.

A further two alternating MT `dispatch` pairs used fresh homes and a 36-second target,
with the same toolchain, affinity and verified fixtures. Predecessor/candidate means and
95% CIs were 374.97 [373.54, 376.41] / 375.91 [373.85, 378.07] ms (+0.25%), then
384.92 [381.61, 387.81] / 384.65 [382.84, 386.53] ms (-0.07%). The intervals overlap;
the original +1.8% signal did not repeat in this longer recheck. The four logs, raw samples,
CPU busy readings and post-recheck fixture verification are retained in `dispatch-recheck.json`
and the associated `criterion/`, `logs/` and `inputs/` directories.

The host-local artifact index `target/perf-traces/35/artifact-index.sha256` has SHA-256
`460446d25d6e899207c80f77a937b5efb5210ab71c0ee599e1715577f6fa716d`. The index and raw
artifacts are ignored local files; this document retains the portable results and limits.
