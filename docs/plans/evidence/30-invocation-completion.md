# Plan 30 invocation candidate evidence

**Scope:** This document retains earlier candidate measurements and investigations. Subsequent changes corrected transition debiting and per-activation access grants, moved native exception matching to frame identities, and completed queued redirects and destination-driven return handling. The matched performance results below predate that final redirect/completion change and are not used as its performance evidence; see [step 11 implementation evidence](30-enqueued-redirect-completion.md) and [final runtime revalidation](30-final-revalidation.md).

### Invocation code gates

- Native operation calls retain the committed target, rooted operands, and destination in the traced pending invocation. Commitment is a separate driver transition; GC/abort readiness is checked before dispatch materializes the final callee window. Prepared calls likewise retain operands in the activation through initializer preflight and collection, and neither path restores a parent operand window to retry dispatch. The `GetGenericArguments` test collects after commitment but before synchronous child completion; the post-reply collection remains separate reply-rooting coverage.
- Delegate, span slow-path, and abstract-virtual redirects are now queued as traced invocations carrying the original return destination. The bounded driver checks abort/GC stop precedence and debits the redirect handoff from the same 32-transition quantum.
- Managed returns consume installed caller/native/segment-root destinations; initializer/finalizer flags no longer determine caller IP advancement. Entrypoint, worker, and finalizer roots use the common frame-preparation path. Production native activation polling is owned by `ExecutionEngine::run`.

Review also reproduced a lost synchronous value on an IL call after initializer preflight. A regression now calls `Math.Min` through actual IL and checks the initialized state and the result at the recorded next instruction. Terminal cleanup also now checks frame identity before truncating the caller window, with a regression that preserves an operand belonging to a same-depth replacement. The measured binaries below predate both fixes.

## Recorded correctness and safety checks

### Commit-once native and prepared-call resumption

Native call arguments are copied once from the incoming request into the committed continuation's traced roots. The request is consumed before target dispatch; collection pressure between commitment and dispatch leaves the caller stack at its baseline height. Target arguments are materialized only for the final callee handoff. Prepared-call operands follow the same off-stack rule while initializer preflight is pending. A synchronous target safepoint yield restores only the transient callee operand window and retains the committed target continuation for a later driver turn; it does not rerun the source instruction.

The new `committed_call_gc_stop_precedes_sync_child_completion` selector forces a full collection immediately after transfer and before child entry, then asserts the call remains pending across that collection, one transfer, one reply/handler side effect, and one caller-IP advance. `committed_sync_child_reply_rooting_survives_gc` retains the distinct post-reply rooting check. `committed_redirect_initializer_resumes_without_replay` verifies the retained target request and object operand survive target initialization without replaying the call. `prepared_sync_intrinsic_returns_value_to_il_after_initializer` forces collection after initializer preflight and verifies the scalar result reaches the caller. All four selectors passed in ST and MT. The complete `dotnet-vm --lib` suites also passed in both configurations: ST 279 passed and MT 437 passed, with four ignored in each.

```sh
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::committed_call_gc_stop_precedes_sync_child_completion -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::committed_call_gc_stop_precedes_sync_child_completion -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::committed_sync_child_reply_rooting_survives_gc -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::committed_sync_child_reply_rooting_survives_gc -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::committed_redirect_initializer_resumes_without_replay -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::committed_redirect_initializer_resumes_without_replay -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::prepared_sync_intrinsic_returns_value_to_il_after_initializer -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::prepared_sync_intrinsic_returns_value_to_il_after_initializer -- --exact --test-threads=1
```

### Queued preflight and synchronous target continuation

Queued redirects now retain their transformed arguments in the traced `PendingInvocation` while target initializer readiness runs. The target operand window is materialized only after readiness; successful initialization marks the retained packet runnable. A queued redirect or committed native/prepared target that yields synchronously at a safepoint restores the caller's baseline stack and remains queued with its target and destination intact. The caller instruction is not restored or redispatched. Prepared-call activations retain their `PreparedCallReady` state and operands across the same retry boundary.

`queued_redirect_keeps_changed_operand_rooted_through_initializer` places different source and redirected strings on the stack, forces target `.cctor` preflight, collects while the target packet is off-stack, and checks the redirected value, one target side effect/result, and one caller-IP advance. `queued_redirect_resumes_real_sync_target_after_safepoint_yield` injects a stop at the real `System.Type.GetGenericArguments` safepoint after queued target handoff, then verifies the receiver survives collection and one array result advances the caller once. The committed native selector exercises the same real target yield with one transfer, reply, handler side effect, and caller-IP advance; `committed_sync_target_abort_does_not_retry_or_reply` aborts at the parked continuation and verifies no retry or reply occurs.

All five selectors passed with ST and MT features, and the full VM unit suites passed (ST 285 passed / 4 ignored; MT 443 passed / 4 ignored). The new selectors also passed under pinned Tree Borrows (`nightly-2026-05-27`, `-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks`) in both configurations. `python3 scripts/tests/test_ci_cross_arena_manifest.py`, formatting, and diff checks passed; CI registers the new selectors in both pinned configurations.

```sh
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::queued_redirect_keeps_changed_operand_rooted_through_initializer -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::queued_redirect_keeps_changed_operand_rooted_through_initializer -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::queued_redirect_resumes_real_sync_target_after_safepoint_yield -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::queued_redirect_resumes_real_sync_target_after_safepoint_yield -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::committed_call_gc_stop_precedes_sync_child_completion -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::committed_call_gc_stop_precedes_sync_child_completion -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::committed_sync_target_abort_does_not_retry_or_reply -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::committed_sync_target_abort_does_not_retry_or_reply -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::committed_redirect_initializer_resumes_without_replay -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::committed_redirect_initializer_resumes_without_replay -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features 'executor::native_substring_tests::queued_redirect_' -- --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features --features multithreading 'executor::native_substring_tests::queued_redirect_' -- --test-threads=1
```

### Shared build and test matrix

Ran the required full matrix on the final retained source:

```sh
./check.sh --full
```

It exited successfully after 883.8 seconds; the final check reported all checks passed (including the last 432/432 test suite). The retained full output is `/tmp/plan30-final-evidence/full-check-final-callpath-control.log`. This run used the exact final tree, after restoring the original return implementation and strengthening the ordinary-managed test control. The intermediate full-matrix log for the rejected matcher experiment is not used as evidence for the retained code.

### Loom

The CI Loom selectors passed with the CI configurations:

```sh
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo nextest run -p dotnet-vm --test loom_stw --no-default-features
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo nextest run -p dotnet-vm --test loom_workers --features multithreading
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo check -p dotnet-vm --features multithreading --all-targets
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo nextest run -p dotnet-vm --test loom_shared_tables --features multithreading
```

Results: ST STW 8/8, MT workers 10/10, MT all-targets check passed, and shared tables 2/2. Logs are in `/tmp/plan30-final-evidence/verification/loom/`.

### CLR differential and VM behavior comparisons

The retained selector runs are under `/tmp/plan30-final-evidence/verification/clr-differential/{st,mt}/`. Every selected test that exists in a lane passed. The comparisons cover `.cctor` initialization/filter/delegate/reflection behavior and waits, reflection byref with collection and foreign owners, multicast delegate return/byref/filter/GC paths, dynamic `calli`, constrained tail calls, exception-filter replacement, and reflection collection. The exact harness forms were `cargo test -p dotnet-cli --test integration_tests --no-default-features integration_tests_impl::diff_harness::<selector> -- --exact` and the same command with `--features multithreading`; selector-specific output is retained per lane. There were 25 executed lane-specific comparisons; the MT-only `.cctor` wait success/failure and foreign-byref selectors correctly ran only in MT. Their ST-filtered invocations selected zero tests and are not counted as passes. ST alternatives for `.cctor` execution/fields and reference-byref behavior passed. The final full matrix also reran the broader integration/differential suites.

### Pinned Tree Borrows and CI selectors

Ran the changed VM/native, bridge, descriptor, return, and cross-arena selectors with the pinned toolchain and the same Tree Borrows flags used by CI:

```sh
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' \
python3 scripts/ci_diagnostics.py run --dir /tmp/plan30-final-evidence/verification-final-test2 \
  --phase execute --case invocation-allocations-st --features no-features \
  --toolchain nightly-2026-05-27 --timeout 1800 \
  --require 'test result: ok. 1 passed; 0 failed; 0 ignored;' -- \
cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features \
  executor::native_substring_tests::ordinary_managed_invocations_do_not_allocate_native_state \
  -- --exact --test-threads=1

MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' \
python3 scripts/ci_diagnostics.py run --dir /tmp/plan30-final-evidence/verification-final-test2 \
  --phase execute --case invocation-allocations-mt --features multithreading \
  --toolchain nightly-2026-05-27 --timeout 1800 \
  --require 'test result: ok. 1 passed; 0 failed; 0 ignored;' -- \
cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --features multithreading \
  executor::native_substring_tests::ordinary_managed_invocations_do_not_allocate_native_state \
  -- --exact --test-threads=1
```

The diagnostic wrapper built fixtures and checked each selected test result; `DOTNET_SKIP_BUILD` was not set. The run covered the CI VM-native sets (10 ST selectors and 16 MT selectors), including collection, finalizer/home, filters and captured exceptions, initializer replies/failure, nested native returns and suspension, transformed-call interruption, ordinary-managed allocation control, changed-caller rejection, and MT foreign/cross-arena byrefs and child returns. It also covered the bridge descriptor/access/reply/turn-budget selectors (10 selectors in each of ST and MT) and segment identity. All selected tests passed under `nightly-2026-05-27` Tree Borrows. After the ordinary-managed control was strengthened to execute a real IL call, that exact selector was rerun in ST and MT with `--require 'test result: ok. 1 passed; 0 failed; 0 ignored;'`; both passed. The detailed command/status logs are retained under `/tmp/plan30-final-evidence/verification/miri/` and `/tmp/plan30-final-evidence/verification-final-test2/`; the CI selector manifest validation is `/tmp/plan30-final-evidence/verification/miri-manifest-after.log`.

The new interruption case, `native_activation_interruption_preserves_transformed_call_once`, performs collection during `.cctor` execution after the prepared call's argument transform. It asserts the transformed object remains valid, the caller instruction advances once, and the target side effect occurs once. It is registered as the `vm-native/interruption` selector in both CI configurations. The ordinary-call control, `ordinary_managed_invocations_do_not_allocate_native_state`, is registered as `vm-native/invocation-allocations` in both configurations; a native call is the positive control for future/root-set creation. The typed-reference descriptor selector is registered under `native-bridge/typed-reference` for both configurations. `python3 scripts/tests/test_ci_cross_arena_manifest.py` passed all four manifest tests.

### VM-ops compile-fail and positive controls

Ran the VM-ops documentation tests separately in each configuration:

```sh
cargo test --doc -p dotnet-vm-ops --no-default-features
cargo test --doc -p dotnet-vm-ops --no-default-features --features multithreading
python3 scripts/check_vm_effects_compile_fail.py
```

Both doc-test runs passed all 13 compile-fail examples. The compile-fail checker passed 13 checked diagnostics in ST and 13 in MT, and its positive facade-types control compiled in both configurations. The retained logs are `/tmp/plan30-final-evidence/verification/doctests/{vm-ops-st,vm-ops-mt,compile-fail-st,compile-fail-mt}.log`. No separate invocation-specific compile-fail doctest was added; the invocation representation and destination types are internal.

### Invariant and source documentation

`F6.InvocationDestinationIdentity` is present in `docs/INVARIANT_REGISTRY.md` and cited at identity issuance, segment-local frame issuance, and managed return validation. The row describes the non-reuse and exact-live-destination predicates and names stale/recycled frame, segment-isolation, duplicate-delivery, and interrupted-call falsifiers. No invariant predicate was weakened. The new tests remain attached to their real CI families; the sync facade was not changed.

Validation passed:

```sh
bash scripts/check_doc_drift.sh       # 61 passed
python3 scripts/tests/test_ci_cross_arena_manifest.py  # 4 passed
cargo fmt --all -- --check
git diff --check
```

## Matched performance comparison

### Inputs and conditions

The fresh baseline is documented in [30-invocation-baseline.md](30-invocation-baseline.md). It was independently rebuilt from clean commit `edb7e906b5a44063f976f8970f8ece72782bcca2`, with the recorded Cargo.lock and SDK-generated fixture provenance. For this completion comparison, both baseline and retained-current sources were rebuilt into isolated ST and MT `bench-fat` targets; the fixture tree had 8,340 files and hash `6174412876418838435`. The binaries, build output, and identities are retained under `/tmp/plan30-final-evidence/completion/{baseline,current}/`.

The same 18 exact Criterion selectors and five-body fixed-work selectors were used in both lanes: `end_to_end/{dispatch,stack,reflection,string,alloc_throughput,gc,gc_cross_arena}` and `substring/{substring_empty_small,substring_large}`. Builds were completed before timing. Timed processes were pinned to CPU 8 on the Ryzen 9 9900X host, with `RAYON_NUM_THREADS=4`, custom Rust flags unset, and a disk-backed temporary directory. The isolated stock build commands were:

```sh
CARGO_TARGET_DIR="$target_st" cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --bench end_to_end --bench substring --no-run
CARGO_TARGET_DIR="$target_mt" cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --features multithreading \
  --bench end_to_end --bench substring --no-run
```

For each `<selector>`, the exact test-mode prewarm was `taskset -c 8 "$bin" --bench "$selector" --exact --test`. Criterion used 30 samples, 3 seconds warm-up, 60 seconds measurement (240 seconds for reflection and GC), and `--noplot`; the baseline and current binaries used `--save-baseline plan30-before` and `--save-baseline plan30-after`, respectively:

```sh
taskset -c 8 "$bin" --bench "$selector" --exact --sample-size 30 \
  --warm-up-time 3 --measurement-time "$seconds" --noplot --save-baseline "$comparison"
taskset -c 8 perf stat -r 5 -e instructions:u -- \
  "$bin" --bench "$selector" --exact --test
```

All 36 Criterion runs and all 36 five-body fixed-work runs succeeded. Raw stdout, Criterion estimates/sample data, perf output, prewarms, and host/vmstat observations are retained with the binaries. These instruction counts include process startup, harness, loader, and teardown, not only the interpreter loop.

The table compares Criterion mean milliseconds and fixed-work instruction-count deltas. Per-side 95% confidence intervals and exact instruction means/spreads are in the raw estimate and perf files; the ST reflection time intervals overlap. A negative delta is lower for current; it is not a claim of statistical significance by itself.

| Lane | Selector | Baseline mean ms | Current mean ms | Wall delta | Fixed instructions delta |
|---|---|---:|---:|---:|---:|
| ST | `dispatch` | 376.817 | 371.464 | -1.42% | -0.69% |
| ST | `stack` | 497.944 | 485.167 | -2.57% | -1.24% |
| ST | `reflection` | 252.938 | 254.011 | +0.42% | -0.05% |
| ST | `string` | 359.175 | 330.115 | -8.09% | -0.46% |
| ST | `alloc_throughput` | 348.628 | 345.458 | -0.91% | ~0.00% |
| ST | `gc` | 252.555 | 249.815 | -1.08% | -0.13% |
| ST | `gc_cross_arena` | 88.479 | 87.562 | -1.04% | -0.17% |
| ST | `substring_empty_small` | 113.172 | 112.970 | -0.18% | -0.56% |
| ST | `substring_large` | 16.061 | 15.953 | -0.67% | -0.01% |
| MT | `dispatch` | 412.912 | 403.662 | -2.24% | -0.87% |
| MT | `stack` | 507.327 | 496.742 | -2.09% | -1.34% |
| MT | `reflection` | 287.979 | 282.340 | -1.96% | -0.26% |
| MT | `string` | 340.399 | 338.045 | -0.69% | -0.50% |
| MT | `alloc_throughput` | 367.019 | 365.718 | -0.35% | -0.36% |
| MT | `gc` | 271.801 | 266.658 | -1.89% | -0.34% |
| MT | `gc_cross_arena` | 98.015 | 97.826 | -0.19% | -0.24% |
| MT | `substring_empty_small` | 113.168 | 115.378 | +1.95% | -0.50% |
| MT | `substring_large` | 27.196 | 26.926 | -1.00% | +0.11% |

### Allocation and root activity

Separate ST/MT `bench-instrumentation` runs exercised the seven `end_to_end` selectors in exact test mode. MT allocation-pressure charges/bytes were identical baseline-to-current: dispatch 6/936 B; stack 0/0; reflection 72,000/8,288,000 B; string 9/1,180,440 B; alloc-throughput 50,000/9,200,000 B; GC 45,000/7,560,000 B; cross-arena GC 2,401/413,448 B. The measured frame-pool hits/misses/recycles, opcode counts, cache clone/memory counts, GC pause counts, and GC trace-root counts also matched per selector. ST's pressure counters are MT-gated and unavailable; their zero output is not evidence of zero ST allocation. These metrics track selected allocation pressure and runtime counters, not all Rust allocator calls or global root-set construction.

The direct production-path invariant has its own positive/negative test: `ordinary_managed_invocations_do_not_allocate_native_state` first confirms a native call creates exactly one future and one `DynamicRootSet`, then executes a real IL `Call` from a managed caller into a managed callee and through both returns. The future/root-set counters remain unchanged while the caller receives the callee's result. This selector passed `cargo nextest run -p dotnet-vm --lib --no-default-features ordinary_managed_invocations_do_not_allocate_native_state` and the corresponding command with `--features multithreading` (1/1 each), then pinned Miri ST/MT and the full matrix. This is test-only TLS instrumentation, excluded from stock benchmark builds. It demonstrates no new operation future/root-set allocation on the exercised ordinary managed dispatch path; it does not claim that all existing frame/home allocation or all Rust allocation is absent.

### Regression investigation and disposition

MT `substring_empty_small` was initially +1.95% wall time with non-overlapping sample intervals, despite about 0.50% fewer fixed-work instructions. Because that could be a real direct-path regression, it was rerun as retained interleaved ABBA baseline/current captures. Repeats showed substantial within-selector timing drift: one comparison averaged about +0.9%, a later pre-match ABBA averaged about +0.3%, while fixed-work instructions remained about 0.5% lower. Host/governor/load snapshots and per-run traces are archived under `completion/interleaved*/`; the observed spread does not support a stable added-work conclusion, but the original +1.95% result is retained as a limitation rather than erased.

The initial high-frequency MT substring profile lost 145 samples. A matched diagnostic capture was repeated at 99 Hz with a 128-page perf buffer: both baseline and retained-current profiles lost zero samples (478 and 510 samples respectively). The output is in `completion/traces-prematch-final-buffer128/mt/substring_empty_small/`. These low-count profiles show similar dominant resolver, method-description-drop, stack, and dispatch work; they are qualitative callgraph evidence, not reliable timing comparisons. Attempts at 199/499 Hz lost chunks, and a 512/2,048-page buffer exceeded the host's perf mlock limit. Lossy profiles are retained but not used to claim precise attribution. The lossless ST `string` profiles are also retained.

A temporary merged return-destination match reduced an inlined `handle_return` body by 18 bytes in one generated build, but interleaved MT `string` runs showed repeatable roughly 0.5–1.6% regression with unchanged fixed-work instructions and increased L1I misses. A `#[inline(never)]` trial reduced reported `handle_return` stack allocation from 1,528 B to 184 B but did not improve the relevant measured metrics. Caller-first reordering produced identical `.text`. These experiments were reverted: none is present in the accepted source. The retained return implementation therefore favors the validated bounded protocol over a layout edit that traded one small noisy case for a regression elsewhere. No direct-path architectural allocation was deferred.

### Evidence retention and limitations

The earlier full-check, differential, Loom, Miri, doctest, allocation, benchmark, interleaving, and profile artifacts are retained on this host under `/tmp/plan30-final-evidence/`; the exact baseline source checkout is `/tmp/plan30-baseline-source`. These paths are not a portable or committed artifact bundle. `completion/current/` is the accepted pre-match runtime build; its semantics match the corrected source. The Dec 5 corrected-candidate checks are recorded in [30-revalidation.md](30-revalidation.md) and `/tmp/plan30-final-evidence/revalidation/`; the final redirect/completion runtime checks and refreshed measurements are recorded in [30-final-revalidation.md](30-final-revalidation.md) and `/tmp/plan30-final-evidence/final-20261206/`. The test-only allocation control executes a real IL `Call` and passed ST/MT, pinned Tree Borrows ST/MT, and the shared matrix. Stock timings were not collected from instrumented binaries. ST allocation-pressure counters remain unavailable; low-sample profiles cannot identify small timing causes; and MT `substring_empty_small` remains sensitive to run/layout conditions. This historical evidence supports its recorded test and allocation/root-control results, not a claim of performance neutrality.
