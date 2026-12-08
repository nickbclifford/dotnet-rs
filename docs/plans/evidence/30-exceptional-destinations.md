# Plan 30 exact exceptional destinations

## Runtime change

Native activations now retain the exact `FrameAddress` that owns their call site. Exceptional search selects capture boundaries by that address, native unwind targets carry it through cleanup, and native stack-trace boundaries are associated with the same identity. A recycled or replacement frame at the same depth cannot be selected as the old caller. Native continuation validation now checks the installed caller identity as well as segment, depth, IP, and stack window. Runnable scheduling still sends a stale same-depth activation to that validator for fail-fast rejection, while constructor deferral and auto-invoked return association require exact frame identity. Managed/native return-token and duplicate-reply checks remain unchanged.

The regressions cover capturing and transparent calls with child EH, cleanup/filter ordering, nested filter segments with parked native siblings, a fresh same-depth frame identity, and `jmp` plus declined-tail replacement to a live native operation. The capture-path test confirms a child catch returns normally; the transparent-path test confirms child cleanup and caller filter search run before native cleanup. The live-operation tests validate the inherited native destination on the replacement frame (or on the caller retained by tail decline), including the exact generation current at dispatch.

## Targeted ST and MT regressions

Commands:

```sh
cargo test -p dotnet-vm --lib --no-default-features native_ -- --test-threads=1
cargo test -p dotnet-vm --lib --features multithreading native_ -- --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features tail_calls_tests::declined_tail_call_keeps_an_ordinary_caller_destination -- --exact
cargo test -p dotnet-vm --lib --features multithreading tail_calls_tests::declined_tail_call_keeps_an_ordinary_caller_destination -- --exact
cargo test -p dotnet-vm-data
cargo test -p dotnet-vm-ops --no-default-features
cargo fmt --all -- --check
git diff --check
```

Results:

- ST native-prefixed VM selection: 139 passed, 0 failed, 2 ignored.
- MT native-prefixed VM selection: 193 passed, 0 failed, 2 ignored.
- The ordinary managed declined-tail destination control passed 1/1 in ST and 1/1 in MT.
- VM data: 23 passed. VM-ops: 28 unit tests and 13 doctests passed.
- Formatting and whitespace checks passed.

Both native-prefixed selections retain the functional wait and fallback assertions, including `condition_wait_tests::selector_fallback_without_handler_preserves_operands`, monitor/event/sleep wait behavior, and the MT initializer executor wait/wakeup/reply cases. Existing reply-generation/single-use tests also remain selected and passing.

Raw test output is retained on this host as `/tmp/step8-st-native.log` and `/tmp/step8-mt-native.log`.

## Pinned Tree Borrows Miri regressions

All commands used `nightly-2026-05-27`, Tree Borrows, disabled isolation, ignored leaks, and one Rayon/test thread. The exact ST command loop was:

```sh
set -euo pipefail
export MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks'
export RAYON_NUM_THREADS=1
mkdir -p /tmp/step8-miri-st
while IFS= read -r selector; do
  test -n "$selector" || continue
  log="/tmp/step8-miri-st/${selector##*::}.log"
  cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features "$selector" -- --exact --test-threads=1 >"$log" 2>&1 || { tail -n 80 "$log"; exit 1; }
  grep 'test result:' "$log" | tail -1
done <<'EOF'
executor::native_substring_tests::native_capture_destination_does_not_match_a_stale_same_depth_frame
executor::native_substring_tests::native_capture_child_handler_returns_normally
executor::native_substring_tests::native_boundary_filter_search_precedes_cleanup
executor::native_substring_tests::native_activations_follow_nested_filter_segments
executor::native_substring_tests::native_child_tail_decline_returns_to_live_operation
executor::native_substring_tests::native_child_jmp_returns_to_native
EOF
```

The exact MT loop was:

```sh
set -euo pipefail
export MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks'
export RAYON_NUM_THREADS=1
mkdir -p /tmp/step8-miri-mt
while IFS= read -r selector; do
  test -n "$selector" || continue
  log="/tmp/step8-miri-mt/${selector##*::}.log"
  cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features --features multithreading "$selector" -- --exact --test-threads=1 >"$log" 2>&1 || { tail -n 80 "$log"; exit 1; }
  grep 'test result:' "$log" | tail -1
done <<'EOF'
executor::native_substring_tests::native_capture_destination_does_not_match_a_stale_same_depth_frame
executor::native_substring_tests::native_capture_child_handler_returns_normally
executor::native_substring_tests::native_boundary_filter_search_precedes_cleanup
executor::native_substring_tests::native_activations_follow_nested_filter_segments
executor::native_substring_tests::native_child_tail_decline_returns_to_live_operation
executor::native_substring_tests::native_child_jmp_returns_to_native
EOF
```

Each of the six selected tests passed in each lane (12/12 test executions). This covers stale same-depth capture identity, capture with child catch, transparent child EH/filter cleanup, parked filter siblings, and both replacement paths. Per-test output is retained under `/tmp/step8-miri-st/` and `/tmp/step8-miri-mt/`.

The tests do not enable strict provenance; this is a focused Tree Borrows regression matrix, not a strict-provenance claim.
