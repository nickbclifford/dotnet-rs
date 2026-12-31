# Separate engine execution from scheduling

**Status:** Complete. See [the scheduling exit report](evidence/32-scheduling-exit.md) for exact-tree validation and accepted performance evidence.
**Outcome:** One execution engine consumes instruction, invocation and exception transitions,
and reports only genuine scheduling boundaries or segment terminals; an executor can park and
resume the correct segment without inspecting an activation stack or holding an arena mutation.

## Problem and dependencies

The async runtime review (`docs/async-runtime-review.html`, deleted after plans 29–35 completed; last present at commit `5ff1f750`)
identifies a mixed boundary. `StepResult` (vm-data) describes both individual instruction
results and reasons to return from the engine. `dispatch::ExecutionEngine`'s stepping and
running paths select native work, branch/return processing and EH separately; notably
`native_runnable` is checked before the loop in `run_inner`, while that loop can perform further
exception transitions. `StepResult::Yield` does not say whether there is runnable work, a
condition to wait on, a collection request or an abort. `Executor::run_inner` examines
`execution.call_state.native.last()`, asks its `PendingWait` for a `NativeWaitSleep`, runs
finalizer admission, sleeps and then calls the engine regardless. This makes scheduling depend
on the layout of execution state, not the actual eligibility of the waiting activation.

Plans 29–31 establish scoped VM operations, explicit invocation destinations and the
non-recursive call trampoline, and migrate suspending orchestration. This plan uses those
transitions and segment identities rather than introducing another invocation protocol.
Preserve the rooting and cleanup contract of [08](08-async-effects.md), exception isolation
and process-failure semantics of [11](11-exception-control-flow.md), retained arena ownership of
[09](09-retired-arena-lifetime.md), and finalizer/thread identity and lifecycle contracts of
[20](20-gc-handles-and-finalizer-thread.md) and [26](26-thread-lifecycle-and-multicast-fallback.md).

Scope: engine control, the owned park boundary and executor turn policy. Retain the existing
condition-specific readiness, synchronization, wake epochs, registration/cancellation and
bounded sleeps. Plan 33 owns generalized notifications and wait-source consolidation;
plan 34 owns conditional optimization. No host async executor, OS-thread migration, new guest
thread model or changes to GC algorithms, exit semantics, supported CIL or existing known
compatibility limits.

## Design

### Internal transitions and public outcomes

Retain a compact internal instruction result for handler dispatch; a branch, fall-through,
call installation, return or managed exception search/unwind is not a scheduler outcome.
The trampoline consumes these, including completion of a child to a waiting operation, and
publishes an engine outcome at an arena-mutation boundary. Suggested shape (names/layout
are illustrative):

| Outcome | Meaning and executor action |
|---|---|
| `Runnable` | A bounded quantum ended or an explicit voluntary yield occurred. Service scheduler policy, then continue without a condition sleep. |
| `SafepointRequested` | A collection/stop must be serviced before proceeding, with the rooted segment retained. |
| `Parked(ParkTicket)` | The next eligible activation registered a condition and made no further runnable transition available in its current context. Service scheduling policy, then perform the ticket's bounded wait outside the mutation. |
| `Completed(ExitValue)` | The designated entry segment completed; validate/consume its terminal value exactly once and translate to the existing exit semantics. |
| `UnhandledManagedException` | Search/unwind reached the segment boundary. Publish the existing owned exception report, not a branded reference or a host error. |
| `HostFailure(VmError)` | An execution error or abort/budget exhaustion under the existing policy; preserve diagnostics and cleanup. |

An abort observed inside the batch returns a host failure (or an explicit stop reason translated
to that failure before any more guest work). Collection requests are never mistaken for
condition waits. Preserve the dedicated managed exception bridges, e.g. the synchronized
value-type error mapping and initializer failure handling; do not turn host failures or invariant
panics into ordinary catchable guest throws. Terminals of a child invocation are internal;
normal completion of an interrupting finalizer restores its caller rather than terminating
the entrypoint. Use the destination protocol of plan 30 and preserve the existing
`ExecutorResult` contract. Extract/validate exit values within the appropriate mutation
(`complete_entrypoint_return` today), without disclosing live stack values to the scheduler.

### Eligibility and bounded dispatch

Use one activation eligibility decision inside the engine for single-step, bounded runs,
resumption after transitions, EH and finalizer execution. Select the live segment, applicable
EH search/unwind versus filter/handler execution, innermost eligible operation (ready reply,
registered effect/wait to advance, or pollable), or managed frame in that context.
A child still executing makes its parent ineligible; a suspended filter context cannot receive
a poll or result merely because its frame depth matches the active one. Reuse plan 30's
frame/operation/segment identity and generation checks. Only the matching context may
advance its effect or publish a park. Eligibility is re-evaluated after each transition that
can change it; no speculative poll during exception search or cleanup. Retain transparent
boundary search before cleanup and capture-boundary unwind before delivery
(ECMA-335 §§I.12.4.2, II.19).

Unify the production execution path, not necessarily every function: the existing hot
`step_normal` handler and `DISPATCH_BATCH_SIZE` loop may remain out-of-line and specialized.
Permit continued batched straight-line dispatch only where the consumed transition proves
eligibility is unchanged; break the batch before handing off to a different activation or
EH context. A single-step adapter uses the same selection and transition consumer with a
bounded step budget, for tests, fuzzing and diagnostics; it may expose observations of
internal transitions without implementing their effects a second time. Audit all production
and test callers of `step`, `step_normal`, `run`, and direct instruction dispatch; replace
semantic assertions on old mixed results with the corresponding observed state/outcome.
Keep direct handler tests for local instruction contracts.

Bound both instruction batches and chains of no-IL transitions, including immediate returns,
redirects, exception processing and ready replies. Carry plan 30's shared transition budget
across nested calls. Preserve the existing access-grant quantum and GC/abort observation frequency
(or stronger). The current driver polls before every non-instruction action and every burst of at
most eight ordinary instructions. This fixed bound supersedes `DOTNET_SAFE_POINT_POLL_INTERVAL`:
it polls more often than any of the former settings (32, 64 or 128 instructions). Do not introduce
an unbounded loop between safepoints. Preserve fuzz exhaustion guarantees and instruction-IP capture,
trace indentation, opcode/native-effect metrics, ring buffer snapshots before stop/error/timeout, and periodic
diagnostic publication; define accounting in terms of executed instructions and engine turns,
not incidental new enum matches. Do not add a mutex/snapshot or heap allocation per opcode.
Do not remove `original_ip`/stack-height bookkeeping on the assumption that it is write-only.
Measure the impact of enum size, layout, branching and inlining rather than assuming
unifying the boundary improves throughput; the existing `step_normal` comment documents a
store/load-forwarding hazard.

### Park ownership

Adapt the existing `PendingWait` / `NativeWaitSleep` in `stack/native_effects.rs` into an
explicit park publication:

- The authoritative registration, any granted-but-unconsumed resource, deadline and rooted
  operation progress remain owned by the traced execution segment and its activation.
  Each live park is identified by segment/context identity, activation identity and request
  generation (use plan 30's identities); a filter suspension or interrupted finalizer caller
  carries that state with it. A parked parent does not park an active child or sibling.
- `ParkTicket` is an owned, unbranded sleep/recheck descriptor for that exact registration:
  reuse the existing monitor/event handle plus epoch/deadline, initializer sleeper,
  sleep deadline, or finalizers wait action. Move or clone only the existing owned sleep
  handle, not registration ownership. No arena lease, brand, frame pointer, scoped bridge
  or service lock leaves the engine. A ticket can be discarded if scheduling selects
  other work; dropping it cannot cancel or grant the registration.
- Publish the ticket only after advancing the eligible condition inside the mutation;
  when the condition is ready, continue via the operation's normal reply path with no
  sleep. Retain the existing readiness and epoch recheck semantics (including signal before
  registration, changed epochs between registration and sleep, deadline expiry and spurious
  wakes). A sleep returning is permission to re-enter the engine for a recheck, never success
  in itself; a stale ticket cannot authorize a poll of a retired/restored unrelated context.
  Keep the current clipped 1–10 ms wait interval and deadline handling in this plan where
  applicable. Cooperative readiness/yield effects without an owned wait still mean Runnable.
- The scheduler must discard any ticket superseded by finalizer admission, completion,
  context switching, GC-related cancellation or abort; obtain a fresh engine outcome before
  another sleep. Restoration retains the original registration and deadline, not a new
  registration. Rechecking after each service turn still uses the exact identity and
  generation. The authoritative state decides readiness, not the scheduler's cached ticket.
- Unwind, abandonment, failed setup, abort and teardown cancel actual registrations once,
  including grant handoff/release and initializer wait-edge cleanup. Reuse the operation
  cleanup from plans 29–31; no guest work runs in Rust Drop. Trace suspended context roots,
  pending exception data, frame homes and all outstanding operation state; retire identities
  monotonically as required by existing pointer and completion invariants.

### Executor policy and finalizers

Move the current scheduling decision in `Executor::run_inner` to an explicit turn:
check abort/limits, perform local debt/full collection and MT stop acknowledgement (including
`release_initializer_waits` before `safe_point`), service canonical requests and worker reaping,
admit eligible finalizers, and drive the engine or wait on its current ticket outside the
mutation. Keep the existing ordering and service opportunities; in particular a parked
canonical owner must keep servicing requests, including while executing or waiting inside a
finalizer. If finalizer admission changes the selected segment, discard the old ticket
and run the admitted segment. Before sleeping, check for outstanding collection/stop/abort
and other prioritized work; retain the bounded service interval when a stop races the sleep.
After waking, return through the scheduler checks before re-entering the engine. No
`native.last()` or arbitrary stack/exception inspection by scheduler policy.
Admission may query explicit engine/heap readiness summaries and install work via a narrow
engine action, rather than walking stack frames. Avoid an unconditional extra arena
mutation on ordinary no-finalizer/no-wait turns.

`process_pending_finalizers`, `process_pending_finalizers_with_force`,
`finish_finalizer_segment` and `retire_finalizer_segment` in dispatch currently mix
admission and segment transitions with instruction results. Keep eligibility decisions
(ST forced or deferred, dedicated owner admission) distinct from engine-internal
segment install/restore. In ST, `parked_finalizer_caller` (traced in `stack/mod.rs`)
retains the complete interrupted ThreadContext, including filter/handler and park state.
Preserve logical finalizer Thread, ThreadStatic, monitor and initializer owner identities;
do not substitute arena ID for logical owner. Automatic admission remains deferred while
the caller owns a monitor or initializer; an explicit WaitForPendingFinalizers forces
admission with existing self-wait/deadlock behavior. Finalizer exceptions cannot enter the
interrupted handler/filter. Restore serial high-water marks as in
`retire_finalizer_segment`; finalizer completion may make the interrupted wait ready but
does not complete it by fiat.

MT keeps dedicated finalizer ownership and shared active-entry rooting through
`run_finalizer_thread`; `finalizers_only` driven execution returns after its assigned
work, preserving complete/publication ordering and current fatal worker exception rules.
`run_pool_worker`, `run_installed_thread_start` and `serve_retired` use the same engine
turn protocol for installed guest work; idle pool, retired-owner and finalizer service loops
still own their distinct admission/shutdown policies. Preserve worker affinity, TLS arena
ownership, STW registration, foreground completion and ThreadStatic cleanup-before-Join.
Do not unregister a parked arena or change retention/release/leak safety
(`WorkerRegistry`, `RetainedArena::drain`, `Executor::clear_retired_roots`).
Normal entrypoint exit still observes the existing non-wait-for-pending-finalizers behavior
and the foreground/fatal worker precedence; the retired-owner finalizing exit limitation
in plan 11 remains.

## Enabled slices

1. **Common transition consumption and outcome boundary.** Migrate engine step/run and
   all executor guest-work clients to the same eligibility logic and internal transition
   consumer. Preserve current wait behavior via a temporary scheduler adapter and emit
   explicit runnable/safepoint/terminal outcomes; do not run two driver paths.
   Test batch vs step equivalence for call/return, branch, nested exception filter/handler,
   immediate operation completion and host failure; include a proposed regression in which
   exception processing makes an operation ready before the next IL instruction.
   Use existing `native_activation_managed_throw_reaches_exception_search`,
   `native_capture_filters_and_child_cleanup_precede_outer_search`,
   `native_call_in_filter_does_not_reply_to_suspended_call`,
   `native_call_in_handler_preserves_ambient_unwind` and
   `native_activations_follow_nested_filter_segments` in `native_tests/exception_boundaries.rs`.
   Exercise fuzz budgets and timeout ring snapshots; benchmark dispatch before proceeding.
2. **Owned park tickets.** Switch every existing PendingWait variant to explicit engine
   publication. Replace executor's top-activation inspection and sleep selection; use
   bounded sleeps and recheck through the normal engine after service checks. Enable the
   existing condition wait tests: `sleep_park_participates_in_gc_and_abort`,
   `sleep_deadline_survives_collection_and_expires`,
   `monitor_wait_parks_outside_mutation_during_collection`,
   `monitor_pulse_schedules_preserve_wake_and_recursion`,
   `event_wait_parked_spurious_wakes_recheck_without_grant`,
   `event_wait_cancelled_grant_hands_off_or_is_retained`,
   `event_wait_timeout_and_set_both_orders`, `join_timeout_survives_collection`,
   and `native_initializer_wait_rechecks_cycle_after_real_collection`.
   Keep the wait-test hooks around registration and actual sleep. Proposed tests hold a
   ticket across a service turn, retire or suspend its context, and verify that a later
   activation at the same depth does not receive its wake; force a GC stop and abort
   just before sleep, checking that leases/registrations drain and the deadline is unchanged.
   Test a runnable voluntary yield with no wait as a control.
3. **Segment admission/restoration and lifecycle service.** Make finalizer and worker
   scheduling clients consume explicit engine outcomes and admission facts, with ticket
   invalidation as above. Exercise `finalizer_preserves_filter_and_suspended_native_context`,
   `finalizer_exception_cannot_reach_interrupted_handler`,
   `finalizer_exception_cannot_enter_interrupted_filter`,
   `entrypoint_return_exits_while_finalizers_pending`,
   `dedicated_finalizer_thread_claims_runs_and_completes_collected_finalizer`,
   `finalizer_wait_rechecks_after_another_owner_finishes`,
   `canonical_homing_finalizer_wait_and_join_race` and
   `pool_worker_parks_participates_in_gc_reuses_executor_and_shuts_down`.
   Proposed tests interrupt a parked caller with a finalizer that also parks, deliver
   the caller wake while the finalizer is active, then verify only the finalizer receives
   its own wake and the caller resumes with its exact original exception/wait state.
   Include completion, failure and abort paths, ST ownership/deadlock tests and a MT
   canonical owner with queued requests while parked. Exercise
   `retired_owner_remains_registered_while_other_arena_has_queued_finalizer`,
   `empty_retired_arena_releases_before_shutdown`,
   `worker_driver_failure_releases_and_joins` and
   `release_drain_allows_collection_and_races_shutdown_reaper`.
   Remove unused mixed-result adapters and sleep-selection logic once the enabled path
   serves each client; no scheduler wait registration redesign ahead of plan 33.

## Validation and exit conditions

- Each slice keeps the VM using its new path, with focused ST and MT test selections,
  `validation-all` and diagnostic/fuzz combinations per [CI](../CI.md). Run differential
  fixtures for `nested_filter_42.cs`, `nested_filter_byref_42.cs`,
  `nested_filter_rethrow_42.cs`, `filter_throws_keeps_original_42.cs`,
  `thread_sleep_gc_42.cs`, `monitor_wait_threads_42.cs`, `event_workers_42.cs`,
  `canonical_join_race_mt_42.cs`, `finalizer_collect_42.cs`,
  `finalizer_wait_producer_42.cs`, `finalizer_after_entrypoint_0.cs`,
  `finalizer_thread_static_identity_42.cs`, `finalizer_monitor_wrong_owner_42.cs`
  and `finalizer_{lock,cctor}_deferral_42.cs` in applicable configurations.
  Retain ST-specific deadlock checks (e.g. `monitor_wait_infinite_in_single_thread_reports_deadlock`)
  separately from CLR differential success cases. Use bounded external timeouts for
  contention/retirement races; timeout, failed setup and zero-match selection are failures,
  not evidence of parity.
- Run pinned Miri selections from CI for native/filter contexts, active-lease teardown,
  owner-affine finalization, real collection during park and canonical service; include
  `monitor_wait_parks_outside_mutation_during_collection`,
  `dedicated_finalizer_thread_claims_runs_and_completes_collected_finalizer` and new
  ownership regressions under the documented Tree Borrows configuration where applicable.
  If a synchronization premise changes run the production STW/worker and shared-table
  Loom selections (`loom_stw`, `loom_workers`, `loom_shared_tables`); preserve
  registration/drain/retirement checks, root tracing and invariant registry citations.
  No weakened safety proof or claim that these lanes cover unrelated open provenance gaps.
- Compare each enabled slice with its immediate predecessor and plan-28 baselines using
  [benchmark workflow](../BENCHMARK_WORKFLOW.md), in both ST and MT. Protect the
  `end_to_end` dispatch, calls/stack, string, native-effect, allocation/GC and threading
  workloads, plus representative reflection and static-field controls; compare equivalent
  fixture outcomes, unprofiled timings and fixed-work instruction counts and use profiling
  to investigate repeatable regressions (including >5% changes). Track mutation/turn
  counts, ready-only dispatch and wait/GC/abort responsiveness; no busy spin or extra
  per-instruction allocation, ticket construction, locking, or tracing. Code-placement
  changes are not evidence of a mechanism. Record measured costs and their rationale;
  defer speculative layout/dispatch optimizations to plan 34.
- The scheduler receives only explicit outcomes, can service priority work while parked,
  never looks into activation stacks to infer waiting, and cannot accidentally resume a
  suspended context. Step and run consume the same internal state transitions; regular
  managed IL stays batched. All lifetimes, safety and process-failure contracts above
  remain in effect. Update subsystem docs to the implemented boundary and run
  `./check.sh --fast` and applicable CI lanes.

Ask the maintainer only if preserving these contracts requires a change to guest behavior,
threading/ownership architecture, safety requirements, the agreed scope, or acceptance
of a demonstrated material performance regression. Revise the plan rather than accumulating
unused adapters or parallel runtime paths.
