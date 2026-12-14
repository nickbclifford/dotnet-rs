#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
export MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks'
export RAYON_NUM_THREADS=1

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

check_one() {
    local mode=$1 name=$2
    local -a features=(--no-default-features) args
    if [[ $mode == mt ]]; then
        features+=(--features multithreading)
    fi
    args=(-p dotnet-vm --lib "${features[@]}" "executor::native_substring_tests::$name" -- --exact --test-threads=1)
    echo "Checking $name ($mode, native)"
    checked "$logs/$mode-$name.native" cargo test "${args[@]}"
    echo "Checking $name ($mode, Tree Borrows)"
    checked "$logs/$mode-$name.miri" cargo +nightly-2026-05-27 miri test "${args[@]}"
}

# Each exact selector runs in its own process. Bounded concurrency amortizes the
# expensive Miri fixture setup without weakening the singleton assertions or
# exceeding the workflow supervisor's whole-step check deadline.
pids=()
wait_batch() {
    local pid failed=0
    for pid in "${pids[@]}"; do
        wait "$pid" || failed=1
    done
    pids=()
    return "$failed"
}
for name in \
    queued_redirect_keeps_changed_operand_rooted_through_initializer \
    queued_redirect_resumes_real_sync_target_after_safepoint_yield \
    queued_sync_redirect_abort_consumes_without_reply \
    committed_call_gc_stop_precedes_sync_child_completion \
    committed_sync_invocation_selects_and_completes_once \
    direct_sync_invocation_resumes_selected_backend \
    direct_make_generic_type_resumes_across_gc \
    committed_sync_target_abort_does_not_retry_or_reply \
    committed_redirect_initializer_resumes_without_replay; do
    for mode in st mt; do
        check_one "$mode" "$name" &
        pids+=("$!")
    done
    if (( ${#pids[@]} >= 4 )); then
        wait_batch
    fi
done
wait_batch
