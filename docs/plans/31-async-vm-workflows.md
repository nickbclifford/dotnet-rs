# Move suspending VM workflows into async operations

**Status:** Complete — [exact-tree exit evidence](evidence/31-exit.md) (slice evidence: [construction](evidence/31-construction.md), [canonical](evidence/31-canonical.md), [synchronized](evidence/31-synchronized.md), [reflection](evidence/31-reflection.md)); the MT `string` +5–7% is a documented code-placement effect in an unchanged loop.

**Outcome:** Construction, synchronized entry, canonical lookup and reflection invocation
complete through the common operation/invocation protocol, with no replay
of committed work and no change in observable guest behavior.

**Dependencies:** plans 29 (whole-operation static fields and scoped access) and 30 (invocation,
return destinations and a nonrecursive trampoline). This plan uses those interfaces, rather
than introducing an additional invocation API or effect driver. Plans 32–33 own scheduling
outcomes and wait notification; plan 34 owns optional optimizations.

## Problem and scope

The async runtime review (`docs/async-runtime-review.html`, deleted after plans 29–35 completed; last present at commit `5ff1f750`) identifies a gap between async intrinsic
bodies and the VM workflows that surround them. A future sometimes waits for just one service,
then the native driver's completion switch performs the rest of the instruction or redispatches
it. `VesContext::initialize_type_then` and `await_canonical_then_retry` in
`stack/native_effects.rs` do this today. `NativeActivation` carries a separate
`NativeCompletion`, in addition to the native return destination and constructor-result
metadata. Its initializer dispatch completion can enter dispatch again; staged parents have
their own redirection handling. Plan 30 replaces the invocation machinery; this plan makes
the callers express their complete workflow through it.

Treat synchronous state manipulation, async orchestration and scheduler progression as separate
responsibilities. Keep initialized/recursive-owner and cache-hit fast paths synchronous, as well
as bounded leaf operations that do not suspend. An operation admitted to the slow path owns its
progress until completion, including any rooted operands, intermediate objects and result
policy. No arbitrary heap access, borrow, lock or lease survives an await. See
[Native effects](../ARCHITECTURE.md#native-effects), [plan 08](08-async-effects.md) and
[plan 13](13-async-intrinsic-api.md) for the existing guarantees; retain their compile-fail
coverage. Apply the storage/pointer premises established by plan 29, not fresh equivalents in
each workflow.

No new guest API coverage, changes to type-init triggering policy, reflection binding rules,
monitor semantics, canonical object ownership or finalizer/thread architecture. No external
async runtime or conversion of the interpreter to an async instruction loop. ST keeps its
logical finalizer thread and its restrictions on running finalizers while owning monitors or init
claims ([plan 26](26-thread-lifecycle-and-multicast-fallback.md)); MT keeps the cross-arena
protocol. The work does not solve the existing shared raw-memory and static-storage key-aliasing
backlog. Do not take an unrelated synchronous leaf operation async to reduce a count of handlers.

## Design and implementation slices

Each slice enables the new production path and its regressions, not an unused facade. Preserve
pre-commit validation and post-commit exactly-once result delivery, exception or host failure,
including caller IP, stack baseline, frame identity and suspended filter/finalizer segments.

### Initialization integration contract (all slices)

Plan 30 owns method-call initialization preflight and removes its `Dispatch` /
`ReturnToParent` completions. Confirm that protocol for remaining VM workflow callers;
do not reimplement method dispatch here. Reuse the shared initialization service for
construction's pre-allocation gate (slice 1), reflection (slice 4) and the VM-internal
callers that remain. Preserve declaring-type instantiation keys (trim type generics
to arity), `beforefieldinit` (ECMA-335 §I.8.9.5), logical-owner recursion, and registered
.cctor interception. Initialized/owner-recursive paths continue without allocating an
operation. A slow committed workflow retains its arguments and progress, awaits
`ensure_initialized`, and proceeds once without replaying argument transforms.
Keep the claim/wait/cycle/publication machinery in `statics.rs`,
`probe_initializer` and `advance_initializer`. Initialization is a capturing boundary;
publish failure and wrap as `TypeInitializationException` before outer filters see it.
Distinguish original managed exceptions from host failures under CONTRIBUTING's policy, and
preserve the existing initializer-specific bridge. Abandonment, abort and unwind must remove
wait edges or publish failed claims, releasing waiters. Preserve the wrapper's type name,
inner exception identity and failure caching after owner retirement. `RunClassConstructor`
continues to use the shared service. Static field operations from plan 29 use the same service
without revisiting their field-proof implementation.

Existing regressions: `native_initializer_preserves_registered_cctor_intercept`,
`native_activation_retries_target_after_initializer`,
`native_initializer_child_cleanup_precedes_outer_filter`,
`native_initializer_wait_rechecks_cycle_after_real_collection`,
`native_initializer_failure_survives_owner_retirement_and_collection` and
`trigger_initializer_host_error_releases_waiter` in `native_tests/initialization.rs`
(rename a test if its asserted behavior survives but its implementation-specific name does not).
Run statics' `cctor_filter_{call,delegate,delegate_multicast,reflection,run_class_constructor}_42.cs`,
`cctor_success_triggers_42.cs`, `cctor_recursive_triggers_42.cs`,
`cctor_type_initialization_exception_typename_42.cs` and MT
`cctor_wait_triggers_{success,failure}_42.cs` and `circular_init_mt_42.cs`.
Proposed regression: committed redirected invocation with a reference argument, initialized
during a GC stop; demonstrate the same receiver, one target entry, and one result, or no entry
and the correct outer-filter exception on failure.

### 1. One construction workflow

Migrate `newobj` (`instructions/objects/mod.rs`) and its constructors through plan 30's
invocation protocol. Preserve ECMA-335 §III.4.21 semantics and current special cases: the
`IntPtr` scalar path, delegate constructor resolution, current intrinsic/managed initialization
trigger ordering, and intrinsic constructors that return an allocated reference (not a void
result). Use scoped helpers for allocation and result extraction. A slow workflow resolves
and validates the constructor/shape, ensures initialization where required, retains/allocates
the correctly typed receiver, invokes, then publishes exactly one result on success. Do not
allocate a receiver just to discard it when a string intrinsic manufactures its own object;
do not publish an object merely because the constructor frame has been entered. Explicit
guest escapes from constructors remain possible, as today.

Use the semantics of `prepare_constructor_receiver`, `complete_constructor_receiver`,
`constructor_frame`, `defer_native_constructor_receiver` and
`defer_constructor_receiver` in `stack/call_ops_impl.rs`, but replace their divergent
continuation paths with the shared destination and operation progression where possible.
Retain the real value-type receiver home until the callee (including an async intrinsic) is
finished, preserving mutation, boxing/unboxing and value extraction semantics. Keep receiver
and arguments traced across GC and foreign-arena access; never retain a naked home address
across an await. A reference constructor publishes the allocated object, a value constructor
publishes the completed value, and a string/object-producing intrinsic uses its declared
`NativeConstructorKind` convention. Void, reference/value and intrinsic results must not
be conflated with one another. On a throw or abort, retire the home/root after cleanup and
without a result. No replay of constructor allocation or argument consumption.

Existing regressions: `native_newobj_completes_string_and_value_receiver_after_gc`,
`cctor_filter_newobj_42.cs`, `ctor` cases exercised by the reflection invocation fixtures
(`invoke_constructors_42.cs`, `invoke_intrinsic_value_42.cs`),
and `string_char_repeat_42.cs`. Proposed tests force suspension/GC between allocation,
constructor execution and publication for managed reference, value and string-producing intrinsic
constructors, and constructor throw/abort after a receiver mutation; check that the caller
sees exactly one successful publication or no publication, not an additional allocation or
second invocation. Exercise the ordinary initialized managed and intrinsic fast paths as
controls.

### 2. Canonical materialization as a service

Use an owned key (the existing `CanonicalKey` variants) and a rooted result to express
"resolve canonical object", with a synchronous ready probe and bounded scoped access to the
published object. For a miss, allow the future to request/wait and then recheck/fetch the
published object; a wake is not proof of success. Reuse `canonical_probe`,
`service_canonical_batch` and the owner-side service in `threading/canonical.rs`;
keep the long-lived allocation arena, deduplication, failure propagation, admission/shutdown
rules, stable reference identity and reverse reflection caches. `String.Empty` stays ready
at admission; explicit `String.Intern` retains the existing winner identity policy. ST resolves
locally, without an MT service or a wait on itself. Avoid awaiting a queued request while holding
a service lock or ownership lease. See
[canonical allocation service](../THREADING_AND_SYNCHRONIZATION.md#canonical-allocation-service).

Enable the service first for a real reflection lookup, then reuse it for synchronized
type-object selection in slice 3; migrate other suspending users of `reflection_await_canonical` (including
`await_canonical_object` in reflection's `common.rs`), token and literal lookup paths as
needed to remove their retry wrappers. For nested/multiple lookups retain the completed
progress and rooted intermediate objects; neither replay committed work nor allocate a second
canonical instance. A pre-work retry with unchanged IP/operands remains valid until a path
actually owns the entire operation; do not simply delete a retry signal used by such a path.
Where a synchronous leaf has no suspension, keep it synchronous.

Existing tests: `canonical_homing_owner_arena`,
`canonical_homing_assembly_owner_and_race`, `canonical_homing_runtime_type_failure`,
`canonical_homing_reflection_owner_and_reverse_caches`,
`canonical_homing_shutdown_closes_admission`, `canonical_homing_nested_failure` and
`canonical_homing_finalizer_wait_and_join_race` in `canonical_homing_tests.rs`;
threading's `canonical_{assembly_mt,field_access_mt,join_race_mt,member_objects,reflection_mt,strings_mt,token_mt,type_objects}_42.cs`.
Proposed tests suspend between two canonical lookups with GC and a concurrent publisher,
and inject a service failure/shutdown after the first lookup; check identity, error
delivery, no repeated operand transfer and cleanup. MT admission and service-progress tests
must use bounded external timeouts and fail on deadlock rather than accept it.

### 3. Synchronized entry as an operation, with explicit frame ownership

`stack/synchronized.rs` currently routes a reserved `break` at IP 0 through
`enter_synchronized_method`. It determines the instance receiver or closed declaring type,
stores `sync_lock` before acquiring ownership, pushes the monitor and dispatches
`Monitor.Enter(object)`; `held_monitor` derives ownership from IP > 0. This is not an ordinary
debugger `break`. Replace the orchestration with an entry operation that resolves its lock
object (using slice 2, if needed), acquires the monitor through the shared monitor service,
and publishes the acquired state on the intended frame. Use an explicit frame-entry phase so the method body cannot execute until the operation
succeeds; retire the synthetic `break` instruction and the IP-as-ownership convention.

The registration of frame monitor ownership and successful acquisition must be one non-suspending
VM transition: either the frame owns precisely one level that normal/unwind cleanup releases,
or the operation releases any acquired level before relinquishing control. An acquisition
effect that succeeds and returns to the scheduler before the frame records ownership is not
sufficient without traced/cleanup-owned interim ownership. Validate frame/segment identity;
do not touch another frame after a nested call or finalizer run. On cancellation of pending
entry, release no level belonging to an outer recursive call. On cancellation after acquisition,
release exactly the recorded level once.

Keep `release_synchronized_lock` on normal return and unwind (after the method's handlers)
and the existing rejection of synchronized value-type methods. Preserve original call-site IP,
managed stack traces/IL offsets, handler ranges and filter boundaries; an entry failure must
not begin the method body or move the effective try-region boundary. Preserve null/invalid
receiver handling, recursion counts and the static monitor object's identity for each
instantiation. ECMA-335 §II.23.1.11 and §I.12.4.1.5 govern synchronized methods;
`call_ops_impl.rs` already ignores `tail.` when exiting one. Keep this rule in the common
call path and ensure `jmp`/unwind/frame retirement cannot lose the recorded ownership.
Ordinary `break` remains a no-op debugger hook. Do not depend on IP as the acquired-ownership
flag after introducing explicit frame state.

Existing regressions: `unfinished_acquisition_holds_nothing` and
`completed_acquisition_holds_the_monitor` in `synchronized.rs` (adapt their checks to the
new explicit ownership state); `synchronized_method_42.cs`, `synchronized_value_type_42.cs`,
`finalizer_monitor_wrong_owner_42.cs`, `finalizer_lock_deferral_42.cs`; existing
`tail_calls_tests.rs` and `jmp_tests.rs` suites. Proposed tests force collection between
canonical resolution and contended acquisition, abandon both pending and successfully acquired
entry, nest recursive acquisitions then unwind one frame, and verify entry failure/trace offsets,
protected-region behavior and a tail-prefixed call from the body. Check acquisition counts and
that the monitor is subsequently available to a different owner. Cover ST logical finalizer
identity and MT contention separately.

### 4. Reflection calls and cleanup of superseded machinery

Continue using `invoke_async`, `run_reflection_call` in reflection's `methods.rs` and
`activator_async` in `types/type_construction.rs`; these already describe substantial
workflows. Reuse plan 30's invocation and slice 1's construction service for the prepared
call rather than separately adapting managed, intrinsic and constructor dispatch. Reuse slice
2 for canonical lookups that can suspend. Keep the synchronous preparation/finish helpers
for bounded VM state operations; retain separately the binding and result-publication semantics
of reflection, not those of IL calls.

Under [plan 19](19-reflection-invoke-clr-parity.md), validate arguments/receivers and
byref-like restrictions before the target executes. Root prepared argument and scratch arrays,
receiver and constructor result; perform `reflection_copyback` only after target success,
retaining the original array entries on failure, with the existing boxing/nullable/byref
result rules and result-conversion ordering. A byref result must be read under the correct
pointee proof before boxing; no raw cached address may survive a suspension. Preserve
`BindingFlags.DoNotWrapExceptions` (transparent calls) versus default capture and
`wrap_reflection_failure` (`TargetInvocationException` and original inner exception).
Outer filters must see the appropriate exception and timing; a host failure is not a managed
target exception. Do not replace correct capture with transparent invocation merely to unify
dispatch. A returned object must already be rooted when the source activation retires, in
accordance with `F6.NativeRootTransfer`. Keep constructor-on-existing-receiver semantics
distinct from creation that returns a new object.

Existing regressions in reflection's fixtures: `invoke_wrapping_42.cs`,
`invoke_byref_return_42.cs`, `invoke_byref_exception_42.cs`,
`invoke_byref_like_42.cs`, `invoke_byref_gc_42.cs`, `invoke_byref_foreign_42.cs`,
`invoke_byref_writethrough_42.cs`, `invoke_nullable_42.cs`,
`invoke_argument_race_42.cs`, `invoke_array_binding_42.cs`,
`invoke_constructors_42.cs`, `activator_create_instance_args_42.cs` and
`reflection_invoke_42.cs`; also `delegates/delegate_dynamic_invoke_42.cs`.
Proposed regressions combine a deferred initializer, canonical lookup/GC, suspended target
and byref arguments; compare success copy-back versus a managed throw (wrapped/unwrapped)
and host failure. Observe filter timing separately from final exception type, where the guest
boundary permits this distinction; existing reflection .cctor filter fixture only checks the
final type (plan 16).

Plan 30 removes `NativeCompletion::Dispatch` and `ReturnToParent`; plan 29 removes
`StaticField`. Delete the remaining workflow-specific uses of `Retry` only after their
instruction destinations and callers use the new workflow; do not add variants
for these workflows or retain unused static-init redispatch and value-constructor deferral
branches. The historical `InitializerResume` enum named by plans 16 and 26 corresponds to
behavior now expressed via `NativeCompletion`; audit current code, rather than deleting
symbols by historical name. Record any surviving safe pre-work retry and the reason for its
retention (e.g. a harmless pre-operation safepoint); no retry may represent post-commit
progress. Do not conflate the eventual explicit scheduler outcomes (plan 32) with this
cleanup or change the condition-wait protocol (plan 33).

## Validation and exit conditions

- Run focused tests for each enabled slice in ST and MT (and `validation-all` combinations per
  [CI](../CI.md) and [validation features](../VALIDATION_FEATURES.md)); use the differential
  harness / `scripts/diff_run.sh` with the named fixtures and new cases, and the existing
  Newtonsoft and EF InMemory rungs. Keep known ST deadlock/finalizer restrictions distinct
  from CLR-equivalent behavior. A zero-match filter or unexpected ignore is not coverage.
- Maintain the pinned Miri bridge and root-transfer selections in CI, especially real-context
  collection, stale caller, abort, panic/reset and foreign-source copy. Add exact Miri tests
  for any changed receiver-home, static descriptor, ownership-publication or root-transfer
  premise; run them under the documented pinned Tree Borrows setup (ST and MT where applicable).
  Exercise cancellation of waits/claims and teardown with the existing worker and condition
  tests; use the documented STW/worker Loom lanes for any changes to their synchronization.
  Miri does not prove the known open provenance cases. Add registry predicates/citations
  when a new unsafe or maintained invariant is introduced, with no weakened checks.
- Compare each migration against its predecessor and the plan-28 baseline under
  [benchmark workflow](../BENCHMARK_WORKFLOW.md), using paired equivalent builds/fixtures
  in both configurations. Measure `end_to_end` dispatch, stack, reflection, string,
  allocation/GC and native-effect workloads, plus `substring` and `static_fields` controls
  where relevant. Verify unchanged workload results, unprofiled timings/CI and fixed-work
  instructions; diagnose repeatable regressions (including >5% changes) rather than treating
  code-placement shifts as proven operation costs. Keep fast-path setup/allocation savings
  visible for ready objects, initialized calls, uncontended entry and small constructors.
  Record any measured accepted cost with its correctness rationale; no speculative scheduling
  or layout tweak here.
- All the enabled production paths have exactly-once commitment and completion, preserve
  managed exception/host error distinctions and frame monitor ownership, and use the common
  access/invocation mechanisms. Obsolete completion cases are gone; any remaining retries
  are demonstrated pre-commit only. Update the architecture, dispatch, exception, threading
  and invariant docs to the implemented behavior and run `./check.sh --fast` plus applicable
  deeper gates in CI. Preserve separate guest regressions even when internal helpers converge.

Ask the maintainer only if the migration requires a guest-behavior change, relaxing a safety
premise, changing the approved ST/MT architecture, or accepting a demonstrated material
regression or larger scope than this plan. Revise the plan rather than adding dormant
infrastructure to preserve an implementation shape.
