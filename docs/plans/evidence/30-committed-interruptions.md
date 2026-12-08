# Plan 30 committed interruptions and native delivery

## Outcome

The committed-invocation safety script passed all 24 executions: six selectors in each ST/MT configuration, natively and under pinned Tree Borrows. The new committed synchronous late-yield regression is included in the script and is registered as an exact VM-native Miri selector in both configurations. The exact native-destination selector is also present in both configurations and is enforced by the CI matrix manifest test.

The real-IL invocation allocation control passed natively and under Miri in both ST and MT. Its native-call positive control observed one invocation future and one `DynamicRootSet`; the real IL managed caller-to-callee `Call` returned `7` without increasing either count. This remains a targeted future/root-set allocation invariant, not a claim about all Rust allocation or existing frame/home allocation.

## Commands and results

- `python3 scripts/tests/test_ci_cross_arena_manifest.py` — 4 manifest tests passed. The manifest checks exact selector-set equality for both Miri configurations.
- `bash scripts/check_committed_invocations.sh` — exit 0 in 741.8 seconds; 24/24 exact tests passed.
- `cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::ordinary_managed_invocations_do_not_allocate_native_state -- --exact --test-threads=1` — 1/1 passed.
- `cargo test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::ordinary_managed_invocations_do_not_allocate_native_state -- --exact --test-threads=1` — 1/1 passed.
- Each selector below passed 1/1 under `cargo +nightly-2026-05-27 miri test` with `MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks'` and `RAYON_NUM_THREADS=1`, once with `--no-default-features` and once with `--no-default-features --features multithreading`:
  - `executor::native_substring_tests::committed_sync_invocation_selects_and_completes_once`
  - `executor::native_substring_tests::native_operation_destination_is_segment_bound_and_single_use`
  - `executor::native_substring_tests::ordinary_managed_invocations_do_not_allocate_native_state`
- `cargo fmt --all -- --check`, `bash -n scripts/check_committed_invocations.sh`, and `git diff --check` passed.

The six script selectors are `queued_redirect_keeps_changed_operand_rooted_through_initializer`, `queued_redirect_resumes_real_sync_target_after_safepoint_yield`, `committed_call_gc_stop_precedes_sync_child_completion`, `committed_sync_invocation_selects_and_completes_once`, `committed_sync_target_abort_does_not_retry_or_reply`, and `committed_redirect_initializer_resumes_without_replay`. The raw script, native-control logs, and lane-by-lane focused Miri summary are retained host-locally under `/tmp/plan30-step19/`.
