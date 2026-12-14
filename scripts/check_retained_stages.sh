#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT

checked() {
    local log=$1
    shift
    if ! timeout 900 "$@" >"$log" 2>&1 ||
        ! grep -Fq 'test result: ok. 1 passed; 0 failed; 0 ignored;' "$log"; then
        cat "$log" >&2
        return 1
    fi
    grep -F 'test result:' "$log"
}

for mode in st mt; do
    features=(--no-default-features)
    [[ $mode == st ]] || features+=(--features multithreading)
    for name in native_initializer_child_cleanup_precedes_outer_filter native_error_retires_initializer_frame_before_future_drop native_future_owner_revokes_control_before_drop; do
        echo "Checking $name ($mode, native)"
        checked "$logs/$mode-$name" cargo test -p dotnet-vm --lib "${features[@]}" "executor::native_substring_tests::$name" -- --exact --test-threads=1
    done
done

for name in native_call_enters_target_after_initializer_cycle_break queued_call_enters_target_after_initializer_cycle_break; do
    args=(-p dotnet-vm --lib --no-default-features --features multithreading "executor::native_substring_tests::$name" -- --exact --test-threads=1)
    echo "Checking $name (mt, native)"
    checked "$logs/$name.native" cargo test "${args[@]}"
    echo "Checking $name (mt, Tree Borrows)"
    checked "$logs/$name.miri" env RAYON_NUM_THREADS=1 MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test "${args[@]}"
done

bash scripts/check_committed_invocations.sh
