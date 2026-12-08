#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

log=$(mktemp)
trap 'rm -f "$log"' EXIT

for mode in st mt; do
    features=(--no-default-features)
    if [[ $mode == mt ]]; then
        features+=(--features multithreading)
    fi
    for name in \
        queued_redirect_keeps_changed_operand_rooted_through_initializer \
        queued_redirect_resumes_real_sync_target_after_safepoint_yield \
        committed_call_gc_stop_precedes_sync_child_completion \
        committed_sync_invocation_selects_and_completes_once \
        direct_sync_invocation_resumes_selected_backend \
        direct_make_generic_type_resumes_across_gc \
        committed_sync_target_abort_does_not_retry_or_reply \
        committed_redirect_initializer_resumes_without_replay; do
        args=(-p dotnet-vm --lib "${features[@]}" "executor::native_substring_tests::$name" -- --exact --test-threads=1)
        echo "Checking $name ($mode, native)"
        cargo test "${args[@]}" 2>&1 | tee "$log"
        grep -Fq 'test result: ok. 1 passed; 0 failed; 0 ignored;' "$log"

        echo "Checking $name ($mode, Tree Borrows)"
        MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' \
            RAYON_NUM_THREADS=1 cargo +nightly-2026-05-27 miri test "${args[@]}" 2>&1 | tee "$log"
        grep -Fq 'test result: ok. 1 passed; 0 failed; 0 ignored;' "$log"
    done
done
