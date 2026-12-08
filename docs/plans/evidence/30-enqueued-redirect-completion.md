# Plan 30 step 11: enqueued redirects and destination-driven completion

Redirected targets are now traced driver transitions. Delegate, span slow-path, and abstract-virtual dispatch enqueue transformed operands together with the return destination captured for the original invocation; the bounded driver validates the source frame and exact destination before dispatch. A redirect can itself redirect or suspend for initializer preflight without recursing through Rust or redispatching the source instruction.

Managed frame installation now has one preparation routine for ordinary calls and implicit entry/worker/finalizer roots. Every installed frame carries its caller, native-operation, replacement, or segment-root destination. Return handling consumes that descriptor to resume the exact caller, deliver a native reply, or finish a segment root; `.cctor`/finalizer identity is no longer used to decide whether to advance a caller IP. Finalizer flags remain for processing-state teardown, and exact-frame exception/unwind handling is unchanged.

Production native activation work is entered only by `ExecutionEngine::run` with the shared 32-transition budget. The public single-step compatibility path does not poll native activations in production. The standalone native access-quantum loop remains compiled only for direct low-level unit-test helpers; it is not present in the production executor path.

## New regressions

`deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum` loads a real generated managed fixture. It runs 600 recursive delegate redirects interleaved with ordinary managed calls, forces the span equality slow path, and throws from a delegate called inside an exception filter. It then patches the fixture's abstract-slot call from `callvirt` to `call` and runs a 400-deep abstract-virtual redirect chain. Test-only dispatch counters assert the delegate, span, and abstract redirect paths all queued transitions; repeated full quanta consume exactly 32 transitions, the guest frame depth exceeds 1,000, and the Rust driver depth remains one. The filter exception is treated as false so the original exception reaches its handler, and both implicit roots return their expected values.

`redirect_packet_survives_collection_and_gc_stop_precedes_dispatch` retains an object operand in the pending packet across a full collection. In MT it also holds a stop-the-world guard while calling `run`, asserting zero transitions are consumed and the packet remains queued; ST verifies collection retention and then completes the same destination. `redirect_packet_is_not_dispatched_after_abort` confirms abort yields before budget debit and leaves the packet intact for teardown.

## Verification

The new production-path regressions passed individually in both configurations:

```sh
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum -- --exact
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum -- --exact
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::redirect_packet_survives_collection_and_gc_stop_precedes_dispatch -- --exact
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::redirect_packet_survives_collection_and_gc_stop_precedes_dispatch -- --exact
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::redirect_packet_is_not_dispatched_after_abort -- --exact
cargo test -p dotnet-vm --lib --features multithreading executor::native_substring_tests::redirect_packet_is_not_dispatched_after_abort -- --exact
```

All six selectors passed (one test per configuration/selector).

The complete VM library suites passed on the corrected source:

```sh
cargo test -p dotnet-vm --lib --no-default-features --quiet
# ST: 282 passed, 0 failed, 4 ignored
cargo test -p dotnet-vm --lib --features multithreading --quiet
# MT: 440 passed, 0 failed, 4 ignored

cargo test -p dotnet-vm-data --lib --quiet
# 23 passed
cargo test -p dotnet-vm-ops --lib --quiet
# 29 passed
```

The exact native child `jmp`, declined-tail, filter/finalizer, and exceptional-finalizer destination selectors were rerun together through `cargo nextest run` and all eight passed in each ST/MT configuration:

```sh
FILTER='test(deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum) | test(redirect_packet_survives_collection_and_gc_stop_precedes_dispatch) | test(redirect_packet_is_not_dispatched_after_abort) | test(native_child_tail_decline_returns_to_live_operation) | test(native_child_jmp_returns_to_native) | test(finalizer_preserves_filter_and_suspended_native_context) | test(finalizer_exception_cannot_reach_interrupted_handler) | test(finalizer_exception_cannot_enter_interrupted_filter)'
cargo nextest run -p dotnet-vm --lib --no-default-features -E "$FILTER" --status-level fail --final-status-level fail
cargo nextest run -p dotnet-vm --lib --features multithreading -E "$FILTER" --status-level fail --final-status-level fail
```

This includes normal and exceptional finalizer completion across interrupted handlers and filters; the deep managed fixture exercises normal implicit entry/segment-root completion and exceptional filter completion. The corresponding selectors are registered in the CI `vm-native` matrices for both configurations. The two finalizer-wait selectors initially failed when root preparation attempted value-type receiver canonicalization; limiting that transform to ordinary call-frame preparation restored the original implicit-root behavior, and both selectors passed individually and in the subsequent complete MT run.

`cargo check --workspace --all-targets --no-default-features`, `bash scripts/check_doc_drift.sh` (61 checks), `cargo fmt --all -- --check`, and `git diff --check` passed. The final shared-matrix and matched-performance revalidation is recorded in [30-final-revalidation.md](30-final-revalidation.md).
