# Retained stages and initializer resume ownership

## Source and ownership

The predecessor is source revision `a37cf015bea452374d65effe6de361b0faecdee6` (the accepted
callee-installation slice). The runtime and test diff (`git diff -- crates/dotnet-vm/src`) has
SHA-256 `cb0222ff3d7cdc2cd948dd55e4a8466625ebbe76d238f93f2928c6a4789721f8`. The earlier
candidate measured below had diff SHA-256
`350743f5b600afd58f38112981c60d16016c23ac7e62ad25d63c0d6a9ea67163`; its measurements do not
represent the subsequent initializer-cycle correction.

`PendingCall` now owns one `PendingCallStage`: `Request` owns the incoming `NativeCall`,
`Initializing` owns that request while its target initializer runs, `Permitted` owns it after
initializer preflight has allowed entry, `Ready` owns the resolved target and rooted operands,
and `AwaitingChild` retains only the method/argument result contract needed to validate the reply.
The initialization-complete flag and overlapping optional request/continuation payloads are gone.
Once a child owns its inputs, the committed operand roots are dropped. A selected synchronous
continuation takes its own operands and the native parent retains only the reply contract.

An initializer has one `InitializerResumeTarget`, either the queued invocation to publish after
success or the native parent to make runnable after success. Successful queued invocations move
into the queue before dispatch resumes. A failed initializer drops its queued invocation target
before exception search reaches outer filters. The native return destination is the sole
native-call generation snapshot; `AwaitingChild` keeps only reply routing and validation data.

An initializer may permit entry to break a cross-thread initialization cycle while its type is
still owned by another thread. The native `Permitted` stage and the queued invocation's
`InvocationInitialization::Permitted` state preserve that decision across dispatch and GC yields;
they do not repeat the probe and create another initializer continuation. Both routes have an MT
regression with a live reverse wait-graph edge; reverting these transitions makes both tests fail.

The existing RAII and VM-retirement sequence remains intact: owned initializer wait registrations
and static wait-graph claims retire through their `Drop` implementations; `NativeActivation::cleanup`
releases its wait registration before dropping the activation; `NativeFutureOwner::drop` revokes
`NativeControl` before destroying the future; the activation root set is retired after the future.
VM frame retirement, stack restoration, and synchronized-monitor release remain explicit and
precede owner destruction. This keeps the sequence for success, managed/host error, abort, and
panic rather than moving VM cleanup into Rust destructors.

## Final review follow-up

Synchronous dispatch now retains the selected backend and checked operands together, without a
candidate slot in `CallState`. Upon queueing a redirect, the native parent releases its committed
operand roots and keeps only the reply contract. A failed initializer drops either the queued
invocation or the native parent's unentered request before exception search. In the latter case,
`InitializerFailed` preserves only exception routing; that stage cannot dispatch the target or
accept a normal return. The outer-filter regression covers the native-parent case as well as the
standalone initializer. These changes postdate the measurements below.

The final tree passed `./check.sh --fast` (1,252 ST, 1,623 MT, and 1,639 MT `validation-all`
tests). During review, `bash scripts/check_retained_stages.sh` passed all 46 exact test runs,
including the committed-invocation harness. The expanded outer-filter regression passed natively
and under pinned Tree Borrows in both lanes. Exact native park identity and abort tests and the
Plan 30 allocation control passed in both lanes; the spurious/duplicate wake test passed in MT.
The native-effect compile-fail checker validated all 13 diagnostics in each lane.

## Correctness validation

The following exact native selectors passed in both ST (`--no-default-features`) and MT
(`--no-default-features --features multithreading`), each with `-- --exact --test-threads=1`:

- `native_initializer_child_cleanup_precedes_outer_filter`
- `native_error_retires_initializer_frame_before_future_drop`
- `native_future_owner_revokes_control_before_drop`
- `native_initializer_failure_is_published_with_original_inner`
- `native_activation_nested_return_is_copied`
- `native_activation_managed_calls_through_frames`
- `ordinary_managed_invocations_do_not_allocate_native_state`
- `static_store_operand_released_after_abandonment`
- `static_store_operand_survives_initializer_and_collection`
- `native_activation_poll_panic_unwinds_and_releases_roots`

The MT-only `native_activation_foreign_child_return_survives_collection`,
`native_foreign_byref_owner_survives_collection_and_child_call`, and
`native_cross_arena_byref_owner_survives_collection_and_child_call` also passed natively.

`bash scripts/check_retained_stages.sh` passed on the corrected diff. It runs the first three
cleanup selectors above in both native lanes, the MT-only
`native_call_enters_target_after_initializer_cycle_break` and
`queued_call_enters_target_after_initializer_cycle_break` in native and Tree Borrows, and
`bash scripts/check_committed_invocations.sh`. The latter passed all nine committed invocation
selectors in both native lanes and both pinned Tree Borrows lanes (`nightly-2026-05-27`,
`-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks`, `RAYON_NUM_THREADS=1`).
This includes the forced-GC retained redirect, synchronous safepoint yield, terminal abort,
committed child reply, and initializer resume-without-replay paths.

On the corrected diff, the affected CI cross-arena selectors
`native_activation_nested_return_is_copied`, `native_activation_managed_calls_through_frames`, and
`ordinary_managed_invocations_do_not_allocate_native_state` passed under Tree Borrows in ST and MT;
`native_activation_foreign_child_return_survives_collection`,
`native_foreign_byref_owner_survives_collection_and_child_call`, and
`native_cross_arena_byref_owner_survives_collection_and_child_call` passed in MT. Each was an exact
singleton with the flags above. On the earlier measured candidate, the three cleanup selectors and
`native_activation_poll_panic_unwinds_and_releases_roots` also passed under Tree Borrows in ST and
MT.

The Plan 30 allocation control confirms its native positive control creates one future and one
`DynamicRootSet`, while a real managed IL call through its callee and both returns creates no
additional native future or root set. This is the direct allocation/root gate for the ordinary
managed fast path; it is not a claim about total Rust allocator traffic. No Loom rows were rerun:
this slice changes no shared synchronization or wake protocol, and the affected cross-arena root
transfers were exercised under Tree Borrows.

## Recorded matched ST/MT call-boundary measurements

These measurements apply to the earlier candidate identified above, before the cycle correction,
not the final diff. The matched rerun was initially paused while other CPU loads were active;
the later [effect handoff capture](35-effect-request-handoff.md#matched-performance) measures the
corrected predecessor against post-33 in the same interleaved runs.

The optimized candidate was built uninstrumented with Rust/Cargo 1.95.0 and `bench-fat`; the
.NET SDK was 10.0.114. The host was the Ryzen 9 9900X, pinned to CPU 8, `RAYON_NUM_THREADS=4`,
with the `powersave` governor. `DOTNET_SKIP_BUILD=1` reused the verified Plan 34 support assembly
(SHA-256 `d12de4a6a4c5a5e949a4e8de6dd125cc859cde0c434f7b4c9f850ada90c11cc5`). The same fixture
DLL/dependency manifest was checked before and after all timing captures. Each exact
`end_to_end` ID (`dispatch`, `stack`, `reflection`, `string`) was prewarmed on both sides in both
lanes. Captures used fresh Criterion homes, `--exact --sample-size 10 --warm-up-time 2 --noplot`,
24-second measurement targets (36 seconds for `stack`), and interleaved/reversed predecessor and
candidate order. The final executable hashes were checked against both sets of captures below.
All 64 final timing records were warning-free; maximum five-second whole-host busy was 14.9%.

The immediate predecessor is the retained step-2 binary; the post-33 reference is the retained
Plan 34 binary. Means and 95% CIs are in the ignored local logs and Criterion homes under
`target/perf-traces/35/step3-final-recheck/` and `target/perf-traces/35/step3-final-post33/`. Each
delta is candidate versus that comparison's mean; repeats are not pooled.

| ID | Lane | vs step 2 r1 / r2 | vs post-33 r1 / r2 |
|---|---|---:|---:|
| `dispatch` | ST | -2.54% / -0.46% | +0.57% / +0.10% |
| `dispatch` | MT | -1.44% / +1.86% | +1.63% / +1.48% |
| `stack` | ST | -1.60% / -0.19% | +0.83% / +0.89% |
| `stack` | MT | +0.02% / -0.09% | +1.28% / -0.48% |
| `reflection` | ST | -0.71% / -0.17% | +0.00% / +0.45% |
| `reflection` | MT | -1.44% / +0.05% | +1.43% / +1.02% |
| `string` | ST | +4.29% / +7.23% | +7.52% / +7.09% |
| `string` | MT | -7.32% / -6.60% | -3.66% / -2.96% |

One optimization pass combined request/ready target extraction into one stage match. It removed
the repeated MT `stack`/`reflection` increase seen in the first candidate. The remaining ST
`string` timing delta repeated against both references; five-run fixed-work `perf stat` counts
showed +0.0045% instructions versus step 2 for ST `string` (19,960,874,359 versus
19,959,966,780). The other fixed-work counts were also effectively unchanged. The maintainer
accepted this measured, layout-sensitive ST `string` tradeoff after the optimization recheck; it
is recorded as a cost, not represented as performance neutrality. The final candidate executable
hashes are `d4b0335e5f8b814b75da5b40e1f39ae7f0fd1a46f5612ccc2d0ecdad631c0593` (ST) and
`dff05dcaea834c515a72e62d123f196c5bf7567cea5e8943fa8b8930d85a7986` (MT). The direct predecessor
hashes are `2870c33b42b7ec32b70f8d4c53d9718ea6386bf33467cae988cdecc4584aa0f1` (ST) and
`687bbbc2079c9b6803fd353d7b7667408ab66d48fa995690a5e131cef06c9582` (MT).

## Remaining scope

Effect request take/payload handoff and park-ticket ownership are unchanged and remain for the next
Plan 35 slices. The existing host registration/claim destructors and explicit VM retirement
boundary remain in place; this slice only makes retained call and initializer continuation stages
explicit. `./check.sh --fast` and the full shared feature matrix were not rerun for this slice; the
exact changed-path native, Tree Borrows, allocation-control, committed-invocation, and benchmark
gates are listed above. The retained timing measurements predate the cycle correction. The later
[effect-handoff measurements](35-effect-request-handoff.md#matched-performance) include the corrected
predecessor against post-33, but not against this slice's immediate predecessor (`a37cf015`). That
matched retained-stage rerun is still deferred, and the final review changes were not timed.
