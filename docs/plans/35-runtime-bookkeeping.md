# Reduce runtime bookkeeping through ownership

**Status:** Implemented. The [matched initializer-cycle correction rerun](evidence/35-retained-stages.md#recorded-matched-stmt-call-boundary-measurements) is deferred at the maintainer's request. The [ST](evidence/35-queued-sync-handoff.md) and [MT](evidence/35-callee-installation-handoff.md) string regressions were accepted.

**Outcome:** Each retained invocation transfers its operands and completion obligation by
ownership, and the driver hands off each effect request and park ticket in one transition.

Evidence: [retained stages](evidence/35-retained-stages.md), [native request handoff](evidence/35-effect-request-handoff.md), and [park handoff](evidence/35-park-handoff.md).

## Problem and scope

Plans [29](29-vm-operation-foundation.md) through [33](33-async-wait-notification.md) gave
compound operations Rust futures, calls a shared return destination, and the executor a
sequenced wake endpoint. At `b3891846`, the remaining coordination is concentrated at the
handoffs. `CallState` has four temporary destination slots. Queued calls, native child calls,
and selected synchronous calls reconstruct parts of the same caller contract during
resumption. `PendingCall` has two optional operand payloads and an initialization flag.
The effect driver takes a request's kind and generation, then takes its payload separately.
A native wait publishes a park ticket in `CallState` and returns `Yield` to make the driver
retrieve it. See [`CallState`](../../crates/dotnet-vm/src/stack/context.rs),
[`native_effects.rs`](../../crates/dotnet-vm/src/stack/native_effects.rs), and
[`NativeControl`](../../crates/dotnet-vm-ops/src/effects.rs).

Use Rust moves to transfer obligations, enums to give each stage its own data, and `Drop`
for resources that an owner can release locally. Keep `Future`, `Poll`, and `poll_fn` for
native workflow execution. The VM still owns traced roots and managed byref descriptors,
frame and segment identity, guest exception search and unwind, and the authoritative
readiness of each managed condition. These contracts set the lower bound on runtime state.
Keep the synchronous batched interpreter, thread-affine executors, and existing GC and guest
semantics. The work covers invocation, effect delivery and parking. A general host executor,
root storage redesign, and changes to wake arbitration or the threading model are outside
the scope because they address different contracts.

## 1. Pass invocation ownership through dispatch

Start with a queued redirect into a real synchronous intrinsic that reaches a pre-work GC
safepoint. `queued_redirect_resumes_real_sync_target_after_safepoint_yield` covers this path.
Pass the resolved target, operand source, and existing `FrameReturnDestination` into
dispatch. Move that invocation into its selected callee or retained state. Let redirects
forward the result contract and destination of the original call site while changing the
target or adapting the receiver. The destination address can be copied for identity checks.
The obligation to deliver to it has one owner.

Use the same handoff for direct IL dispatch, queued redirects, native child calls, and
supported `tail.` and `jmp` replacements. The direct initialized managed call still installs
its frame from the checked evaluation-stack window with no additional argument vector,
root set, or boxed future. A retained call owns traced operands before any GC safepoint.
Only the selected callee sees its operand window. A synchronous pre-work yield retains
the backend selection and the operands for that selection. A resumed call must preserve
receiver adaptation, generic bindings, deadline inputs, and caller IP. Validate result
shape against the call contract already carried by the invocation. Preserve value-type
constructor homes, `System.String` intrinsic results, and `newobj` publication after success.
Pass the constructor home explicitly through that handoff so a frame or native callee
receives it at installation.

Finish this slice by deleting `dispatch_destination`, `replacement_destination`,
`installing_native_destination`, `installing_native_child_destination`, and
`installing_constructor` from `CallState`. Keep the real-IL redirect case enabled while
moving each additional caller. Use the existing invocation evidence and tests for direct,
redirected, native, constructor, and replacement paths. See [Plan 30's commitment
contract](30-unified-invocation.md#one-request-destination-and-point-of-commitment).

## 2. Represent retained invocation stages and cleanup explicitly

Replace `PendingCall`'s independent request, continuation, and initialization flag with
variants that own the data for each live stage. Distinguish a request awaiting initialization,
a call ready to enter its selected target, and a call awaiting a child reply wherever those
stages need different payloads. Carry a resolved target, checked caller contract, and rooted
operands forward by move wherever ownership permits. Keep the existing copy into the
destination root set when a value crosses activation root sets. Refer to the live frame or
activation for any fact already available there, while retaining snapshots needed to reject
stale frame, call-site, or stack-window identity.

Give the initializer entry one resume target. Success forwards a queued invocation or
makes the matching native parent runnable. Failure abandons the intended call before the
wrapper reaches outer filters. Preserve declaring-type generic keys, logical-owner recursion,
initializer claims and cycle detection. Keep transparent calls distinct from capturing
calls so child handlers and outer filters observe the same exception ordering. Apply this
locally to the retained call lifecycle. Filters, finalizer segments, and nested calls can
hold independent work at the same time.

Let owned registrations and host claims release their resources through `Drop`. Keep the
explicit VM sequence for retiring child frames and restoring the caller stack. Revoke
`NativeControl` before the future's destructor runs, then retire the root set after the
future. Remove redundant cleanup only after the production success, error, abort, and
panic paths preserve that ordering. Use the existing frame-retirement and control-revocation
tests as gates. See [native effect and root invariants](../INVARIANT_REGISTRY.md).

## 3. Take each effect request once

After a validated poll returns `Pending`, move the request payload and its generation from
`NativeControl` into a single internal driver result. Enter the matching awaiting-reply
state in the same transition. Explicit yield retains its no-reply behavior. Remove the
`announced` flag and the production `take_effect` plus `take_*` protocol. The awaiting and
reply-ready states still check effect kind and generation, and a native return also checks
the live activation and segment. Keep the protocol thread-affine and preserve one outstanding
request, the access-grant budget, scoped VM access, and failure on unregistered `Pending`.
A stale, wrong-kind, or duplicate reply must leave the valid outstanding request intact.

Drive calls and condition waits through the single handoff. Update the `dotnet-vm-ops`
transition-table tests and direct poll tests to assert one consumption, invalid reply
rejection, and terminal cleanup. Preserve the compile-fail checks for references and VM
access tokens escaping a poll. See [the poll adapter contract](../INVARIANT_REGISTRY.md).

## 4. Return park ownership directly to the executor

Carry the park ticket on the internal result of advancing a blocked native wait. Map it
directly to `DriverOutcome::Parked` and remove `CallState::park_ticket`. Keep the instruction
handler's `StepResult` compact. In `Executor::run_inner`, replace the park tuple and the
ticket's independently optional sleep plan with explicit before-sleep and recheck states.
The before-sleep state owns the one-use sleep plan and observed wake sequence. Reentry needs
the registration identity and the authoritative probe. Discarding a ticket leaves the
underlying registration under engine ownership.

Keep the pre-probe sequence sample, subscribe-then-recheck ordering, original absolute
deadline, and stale-ticket validation on both sides of sleep. Service abort, GC, canonical
work, and finalizer admission at the established boundaries. The existing `Mutex`, `Condvar`,
and `Instant` endpoint supplies the host wait. Consider `std::task::Wake` only if it can replace
both notification adapters with less code while preserving weak endpoint ownership, removable
subscriptions, and Loom visibility. Park completion still requires the condition's own probe.
See [Plan 33's notification protocol](33-async-wait-notification.md#design).

## Done when

- Each slice enables its production path and removes the corresponding handoff fields or
  extra transition. Confirm one backend selection, one argument commitment, and one result
  or exception after forced GC, with terminal abort consuming the call without a reply.
  Run `bash scripts/check_committed_invocations.sh` for its exact ST and MT native and Tree
  Borrows Miri tests. Cover constructor ownership, `tail.`, `jmp`, and mixed redirects with
  their existing regressions. Check `native_initializer_child_cleanup_precedes_outer_filter`,
  `native_error_retires_initializer_frame_before_future_drop`, and
  `native_future_owner_revokes_control_before_drop` for the cleanup sequence.
- Run the native control tests and `scripts/check_vm_effects_compile_fail.py` in the feature
  lanes documented in [CI](../CI.md). Run the affected [Miri](../CI.md#miri) and
  [Loom](../CI.md#loom) lanes for root transfer and park ownership or wake changes.
  Reuse the stale park ticket test
  `parked_tickets_reject_suspended_retired_and_reused_depth_registrations`, the pre-sleep
  abort test `park_abort_at_pre_sleep_boundary_preserves_deadline_and_drains_registration`,
  and `condition_wait_spurious_and_duplicate_wakes_only_trigger_rechecks`. Use real timeouts
  for wait tests. Run `./check.sh --fast` on the combined tree.
- Compare matched ST and MT builds against the enabled predecessor and the
  [post-33 baseline](evidence/34-vm-operation-performance.md), using the
  [benchmark workflow](../BENCHMARK_WORKFLOW.md). Check `end_to_end` `dispatch`, `stack`,
  `reflection`, and `string` for call-boundary changes. Check `event_handoff`, `worker_join`,
  and the `synchronized` suite in supported lanes for park changes. For changed wake mechanics,
  check MT contention on one and four physical cores. Use the [Plan 30 allocation
  control](evidence/30-invocation-completion.md#allocation-and-root-activity) to verify the
  ordinary managed path still creates no native activation, root set, or boxed future.
  Record the source revision, exact test selections, and any remaining path with its reason.

## Ask the maintainer only if

- The proposed simplification requires changing guest semantics, weakening a GC or wake
  invariant, or paying a reproducible regression on a supported fast path to remove the old
  handoff. Identify the path and the measured cost or specific contract at issue.
