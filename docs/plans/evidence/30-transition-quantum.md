# Plan 30 step 7: bounded transitions and access grants

The `ExecutionEngine::run` driver now consumes one budget unit before each instruction, return, exception, native poll, or queued forwarding action. Abort and GC safepoint checks remain ahead of the budget debit. Native child calls and prepared-call continuations are queued for a later driver iteration instead of being forwarded inline, and native access renewal is keyed to each activation's actual poll turn. The regression coverage checks an exact 32-transition quantum, a managed chain past the former 65,536-frame limit with a full collection halfway through, a native child's first-poll grant, and grants after a fairness wait.

## ST and MT VM checks

Exact targeted selectors:

```sh
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::bounded_driver_yields_with_a_traced_native_continuation -- --exact
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::bounded_driver_handles_managed_depth_past_legacy_limit_and_gc_safepoint -- --exact
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::native_activation_calls_suspending_intrinsic -- --exact
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::real_typed_callbacks_resume_after_the_access_grant_quantum -- --exact

cargo test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::bounded_driver_yields_with_a_traced_native_continuation -- --exact
cargo test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::bounded_driver_handles_managed_depth_past_legacy_limit_and_gc_safepoint -- --exact
cargo test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::native_activation_calls_suspending_intrinsic -- --exact
cargo test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::real_typed_callbacks_resume_after_the_access_grant_quantum -- --exact
```

All eight selectors passed (one test each).

Full VM library suites:

```sh
cargo test -p dotnet-vm --lib --no-default-features --quiet
cargo test -p dotnet-vm --lib --no-default-features --features multithreading --quiet
```

ST: 276 passed, 0 failed, 4 ignored. MT: 434 passed, 0 failed, 4 ignored.

## Access-grant and stop-precedence controls

```sh
cargo test -p dotnet-vm-ops --lib --no-default-features effects::tests::continuation_polls_share_one_turn_grant_budget
cargo test -p dotnet-vm-ops --lib --no-default-features effects::tests::stop_and_explicit_yield_return_to_executor
cargo test -p dotnet-vm-ops --lib --no-default-features effects::tests::grant_budget_yields_before_grant_33

cargo test -p dotnet-vm-ops --lib --no-default-features --features multithreading effects::tests::continuation_polls_share_one_turn_grant_budget
cargo test -p dotnet-vm-ops --lib --no-default-features --features multithreading effects::tests::stop_and_explicit_yield_return_to_executor
cargo test -p dotnet-vm-ops --lib --no-default-features --features multithreading effects::tests::grant_budget_yields_before_grant_33
```

All six controls passed (one test each). Formatting and whitespace checks passed with `cargo fmt --check && git diff --check`.
