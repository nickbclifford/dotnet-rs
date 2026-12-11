#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# != 1 || ( $1 != construction && $1 != canonical && $1 != synchronized && $1 != reflection ) ]]; then
    echo "Usage: $0 {construction|canonical|synchronized|reflection}" >&2
    exit 2
fi
logs=$(mktemp -d)
trap 'rm -rf "$logs"' EXIT
checked() {
    local log=$1 expected=$2
    shift 2
    if ! timeout 900 "$@" >"$log" 2>&1 ||
        ! grep -Fq "test result: ok. $expected passed; 0 failed; 0 ignored;" "$log"; then
        cat "$log" >&2
        return 1
    fi
    grep -F 'test result:' "$log"
}
export MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks'
export RAYON_NUM_THREADS=1
check_lane() {
    local lane=$1
    local name pid failed
    local -a features selectors fixtures pids args
    features=(--no-default-features)
    selectors=(
        managed_newobj_retains_receiver_until_publication
        managed_newobj_abort_after_receiver_mutation
        managed_newobj_throw_after_receiver_mutation
        string_newobj_selects_sync_or_retained_result
        native_newobj_completes_string_and_value_receiver_after_gc
        native_initializer_claim_executes_and_publishes_success
        native_initializer_preserves_registered_cctor_intercept
        native_initializer_failure_is_published_with_original_inner
        native_initializer_abandoned_claim_fails_on_cleanup
        native_initializer_recursion_does_not_wait_for_same_thread
        native_initializer_abort_publishes_failure
        native_initializer_host_error_publishes_failure
        native_initializer_child_cleanup_precedes_outer_filter
    )
    fixtures=(cctor_filter_newobj cctor_success_triggers cctor_recursive_triggers strings_ctor_char_array_range strings_substring_chunks strings_substring_fallback string_char_repeat)
    if [[ $lane == mt ]]; then
        features+=(--features multithreading)
        selectors+=(native_initializer_wait_rechecks_cycle_after_real_collection native_initializer_wait_replies_before_collection_when_owner_is_busy native_initializer_wait_observes_published_success native_initializer_wait_abort_removes_graph_edge native_initializer_executor_wait_wakes_after_registration native_initializer_failure_survives_owner_retirement_and_collection)
        fixtures+=(cctor_wait_success cctor_wait_failure cctor_wait_triggers_success cctor_wait_triggers_failure)
    fi
    pids=()
    for name in "${selectors[@]}"; do
        (
            args=(-p dotnet-vm --lib "${features[@]}" "executor::native_substring_tests::$name" -- --exact --test-threads=1)
            checked "$logs/$lane-$name.native" 1 cargo test "${args[@]}"
            checked "$logs/$lane-$name.miri" 1 cargo +nightly-2026-05-27 miri test "${args[@]}"
        ) &
        pids+=("$!")
        if (( ${#pids[@]} == 8 )); then
            failed=0
            for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
            (( failed == 0 )) || exit 1
            pids=()
        fi
    done
    failed=0
    for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
    (( failed == 0 )) || exit 1
    for name in "${fixtures[@]}"; do
        checked "$logs/$lane-$name.fixture" 2 cargo test -p dotnet-cli --test integration_tests "${features[@]}" "$name" -- --test-threads=1
    done
}

check_canonical() {
    local lane=$1 name
    local -a features=(--no-default-features) selectors=(executor::executor_collection_tests::arena_lifetime_vm_collection) fixtures=(string_interning_matches_dotnet) args
    if [[ $lane == mt ]]; then
        features+=(--features multithreading)
        selectors+=(
            executor::canonical_homing_tests::canonical_homing_owner_arena
            executor::canonical_homing_tests::canonical_homing_assembly_owner_and_race
            executor::canonical_homing_tests::canonical_homing_assembly_failure
            executor::canonical_homing_tests::canonical_homing_shutdown_closes_admission
            executor::canonical_homing_tests::canonical_homing_token_objects_owner_and_race
            executor::canonical_homing_tests::canonical_homing_token_materialization_failure
            executor::canonical_homing_tests::canonical_homing_array_collection
            executor::canonical_homing_tests::canonical_homing_token_shutdown
            executor::canonical_homing_tests::canonical_homing_runtime_type_failure
            executor::canonical_homing_tests::canonical_homing_runtime_type_missing_ancestor
            executor::canonical_homing_tests::canonical_homing_field_type_accessor_owner
            executor::canonical_homing_tests::canonical_homing_reflection_owner_and_reverse_caches
            executor::canonical_homing_tests::canonical_homing_finalizer_wait_and_join_race
            executor::canonical_homing_tests::canonical_homing_nested_failure
            threading::canonical::tests::canonical_homing_cancel_before_service
            threading::canonical::tests::canonical_homing_cancel_after_publication
            threading::canonical::tests::canonical_homing_simultaneous_requests_share_one_materialization
            threading::canonical::tests::canonical_homing_shutdown
            threading::canonical::tests::canonical_homing_failure_is_terminal_for_the_key
            threading::canonical::tests::canonical_homing_owner_never_queues
        )
        fixtures+=(canonical_{assembly_mt,field_access_mt,join_race_mt,member_objects,reflection_mt,strings_mt,token_mt,type_objects}_42_matches_dotnet string_interning_mt_42_matches_dotnet)
    fi
    for name in "${selectors[@]}"; do
        args=(-p dotnet-vm --lib "${features[@]}" "$name" -- --exact --test-threads=1)
        checked "$logs/$lane-$name.native" 1 cargo test "${args[@]}"
        case $name in
            *arena_lifetime_vm_collection|*canonical_homing_array_collection|*canonical_homing_token_materialization_failure|*canonical_homing_token_shutdown)
            checked "$logs/$lane-$name.miri" 1 cargo +nightly-2026-05-27 miri test "${args[@]}"
                ;;
        esac
    done
    for name in "${fixtures[@]}"; do
        checked "$logs/$lane-$name.fixture" 1 cargo test -p dotnet-cli --test integration_tests "${features[@]}" "$name" -- --test-threads=1
    done
}

check_synchronized() {
    local lane=$1 name
    local -a features=(--no-default-features) selectors=(
        executor::synchronized_tests::synchronized_entry_ownership_publication_survives_gc_and_abandonment
        executor::synchronized_tests::synchronized_entry_executor_drop_releases_only_its_frame_level
        executor::synchronized_tests::synchronized_entry_failure_skips_body_handlers
        executor::native_substring_tests::condition_wait_tests::condition_wait_ready_monitor_and_finalizers_use_driver
        tail_calls_tests::tail_call_chain_keeps_frame_depth_bounded
        jmp_tests::tests::test_jmp_instruction
    ) fixtures=(
        threading_synchronized_entry_single_42_matches_dotnet
        threading_monitor_wait_single_matches_dotnet
        finalizer_lock_deferral_matches_dotnet
        finalizer_monitor_wrong_owner_matches_dotnet
    ) args
    if [[ $lane == mt ]]; then
        features+=(--features multithreading)
        selectors+=(
            executor::synchronized_tests::synchronized_entry_contended_acquisition_publishes_after_gc
            executor::synchronized_tests::synchronized_entry_pending_cancellation_owns_no_monitor_level
            executor::native_substring_tests::condition_wait_tests::condition_wait_executor_parks_outside_mutation_and_wakes_on_release
        )
        fixtures+=(
            threading_synchronized_method_42_matches_dotnet
            threading_monitor_wait_threads_matches_dotnet
            threading_monitor_contended_lock_42_matches_dotnet
        )
    else
        selectors+=(executor::native_substring_tests::pending_finalizer_retries_after_monitor_is_released)
    fi
    for name in "${selectors[@]}"; do
        args=(-p dotnet-vm --lib "${features[@]}" "$name" -- --exact --test-threads=1)
        checked "$logs/$lane-$name.native" 1 cargo test "${args[@]}"
        if [[ $lane == st && ( $name == *ownership_publication_survives_gc_and_abandonment || $name == *executor_drop_releases_only_its_frame_level ) ]]; then
            checked "$logs/$lane-$name.miri" 1 cargo +nightly-2026-05-27 miri test "${args[@]}"
        fi
    done
    for name in "${fixtures[@]}"; do
        checked "$logs/$lane-$name.fixture" 1 cargo test -p dotnet-cli --test integration_tests "${features[@]}" "$name" -- --test-threads=1
    done
}

check_reflection() {
    local lane=$1 name
    local -a features=(--no-default-features) selectors=(
        executor::native_substring_tests::retained_sync_invocation_returns_value_after_initializer_gc
        executor::native_substring_tests::queued_redirect_keeps_changed_operand_rooted_through_initializer
        executor::native_substring_tests::committed_redirect_initializer_resumes_without_replay
        executor::native_substring_tests::native_initializer_failure_is_published_with_original_inner
        executor::native_substring_tests::native_initializer_host_error_publishes_failure
        executor::native_substring_tests::native_initializer_child_cleanup_precedes_outer_filter
        executor::native_substring_tests::native_capture_filters_and_child_cleanup_precede_outer_search
    ) miri_selectors=(
        executor::native_substring_tests::native_initializer_host_error_publishes_failure
        pointer_provenance_tests::addressed_byref_local_preserves_origin_through_indirect_access
    ) fixtures=(
        statics_cctor_filter_reflection_matches_dotnet
        reflection_invoke_values_42_matches_dotnet
        reflection_invoke_byref_gc_42_matches_dotnet
        reflection_invoke_byref_exception_matches_dotnet
        reflection_invoke_target_validation_42_matches_dotnet
        reflection_invoke_argument_types_42_matches_dotnet
        reflection_invoke_constructors_42_matches_dotnet
        reflection_invoke_wrapping_42_matches_dotnet
        activator_create_instance_args_matches_dotnet
        delegates_dynamic_invoke_42_matches_dotnet
    ) args
    if [[ $lane == mt ]]; then
        features+=(--features multithreading)
        fixtures+=(
            reflection_invoke_byref_foreign_42_matches_dotnet
            canonical_reflection_mt_42_matches_dotnet
        )
    fi
    for name in "${selectors[@]}"; do
        args=(-p dotnet-vm --lib "${features[@]}" "$name" -- --exact --test-threads=1)
        checked "$logs/$lane-$name.native" 1 cargo test "${args[@]}"
    done
    if [[ $lane == st ]]; then
        for name in "${miri_selectors[@]}"; do
            args=(-p dotnet-vm --lib --no-default-features "$name" -- --exact --test-threads=1)
            checked "$logs/$lane-$name.miri" 1 cargo +nightly-2026-05-27 miri test "${args[@]}"
        done
    fi
    for name in "${fixtures[@]}"; do
        checked "$logs/$lane-$name.fixture" 1 cargo test -p dotnet-cli --test integration_tests "${features[@]}" "$name" -- --test-threads=1
    done
}

run_lane=check_lane
if [[ $1 == canonical ]]; then run_lane=check_canonical; fi
if [[ $1 == synchronized ]]; then run_lane=check_synchronized; fi
if [[ $1 == reflection ]]; then run_lane=check_reflection; fi

$run_lane st &
st=$!
$run_lane mt &
mt=$!
failed=0
wait "$st" || failed=1
wait "$mt" || failed=1
exit "$failed"
