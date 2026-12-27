# Unify invocation, return destinations and the call trampoline

**Status:** Complete — [matched performance and safety evidence](evidence/30-step20-final-performance.md) includes residual wall-time and code-placement limits; the final [MakeGenericType safepoint fix](evidence/30-make-generic-type-followup.md) passed focused revalidation.
**Evidence:** [MakeGenericType follow-up](evidence/30-make-generic-type-followup.md); [Final measured-tree matrix and attribution](evidence/30-step20-final-performance.md); [Final review](evidence/30-final-review.md); [Direct-path attribution and final matched matrix](evidence/30-direct-path-attribution.md); [Final runtime revalidation](evidence/30-final-revalidation.md);
[verification and implementation evidence](evidence/30-invocation-completion.md);
[step 11 redirects](evidence/30-enqueued-redirect-completion.md).
**Outcome:** Every supported IL, intrinsic and VM-operation call uses one argument-transfer and
completion protocol, with its destination installed before dispatch; nested calls run without
recursive Rust dispatch/polling, while ordinary managed calls remain allocation-free with respect
to operation futures and root sets.

## Problem and dependency

After plan 29 establishes the VM-operation activation and scoped-access contract, use it for the
invocation boundary proposed in the async runtime review (`docs/async-runtime-review.html`, deleted after plans 29–35 completed; last present at commit `5ff1f750`).
The existing "unified" dispatch in `stack/call_ops_impl.rs` unifies method resolution, not call
ownership. `dispatch_pending_native_call` in `stack/native_effects.rs` fetches rooted arguments,
pushes them on the interrupted evaluation stack, sets `pending.staged`, substitutes
`original_ip`/`original_stack_height`, calls IL dispatch, then infers which target ran and whether
the result belongs to the pending call. In some cases it truncates the stack and stages arguments
again. A managed child receives its `native_return` only after dispatch returns.
`start_native_inner` discovers its parent by inspecting caller depth and staged pending state;
it polls recursively up to `native_entry_depth`. `return_frame` and `handle_return` infer
completion from native-return, redirected-target and auto-invoked-method flags. These are
multiple conventions for the same call.

`NativeDispatchMode::Other` selects a fallback or rejects an async intrinsic regardless of the
target's actual suspension requirements. Delegate helpers have separate inline and non-inline
dispatch methods; `PreparedCall::push_arguments` in vm-ops assembles a stack window for them.
`prepare_method_initialization` and `initialize_type_then` suspend with
`NativeCompletion::Dispatch` or `ReturnToParent`; the parent can be rewritten to a redirected
target. Plans [08](08-async-effects.md), [13](13-async-intrinsic-api.md),
[16](16-retire-legacy-continuations.md), [19](19-reflection-invoke-clr-parity.md) and
[26](26-thread-lifecycle-and-multicast-fallback.md) define the existing behavior that must survive.

This plan owns call preparation, dispatch and completion, including initializer preflight for
**method calls**. Plan 31 owns whole construction, synchronized-entry, canonical and reflection
workflows built on that protocol; it may still use existing object-construction and instruction
completion mechanisms at this plan's exit, but their child method calls must use this protocol.
Plan 32 owns the outer engine/executor scheduling contract. Do not introduce a new scheduler,
change managed-thread identity, move managed frames into futures, or broaden unsupported
P/Invoke/byref/vararg/invalid-IL behavior here.

## Design

### One request, destination and point of commitment

Use the existing `CallTarget` (method plus rebound generic lookup) as the starting point for a
prepared invocation. The representation below describes roles; choose compact concrete Rust
types based on existing frame/evaluation-stack layouts.

| Part | Required contract |
|---|---|
| Target | Resolved target, receiver adaptation and final lookup; retain original call-site signature/result contract through redirects. |
| Arguments | Single-owner source: a checked window in the executing frame, owned prepared values in the current mutation, or the waiting operation's rooted descriptors. A `jmp` reads authoritative argument homes. |
| Kind | Ordinary call, constructor (including string/object intrinsic allocation and value receiver), or replacement of a frame for supported tail/`jmp` transfers. Kind describes semantics, not whether suspension is allowed. |
| Destination | Managed caller (stable frame identity, call site, expected post-call stack base, next IP), operation (activation ID and request generation), or segment entry/exit. |
| Exception policy | Transparent or capture at the requesting boundary, determined by the caller, not the target implementation. |

A prepared call may be inspected before commitment: resolve target, check arity, construct the
constrained receiver adaptation and validate admitted operand/return shape. Selectors still see
the same logical operand order and run before transfer to the selected handler; selector inputs
such as a deadline are captured once at the same relative point as today. Build a checked
argument-view abstraction that works for both stack windows and operation-rooted calls.
Resolve and rebind actual targets without repeating side effects; virtual dispatch cache and
`validation-all` shadow comparisons in `unified_dispatch_common` remain enabled. Preserve
null checks, interface invalid-cast paths and constrained boxing/byref semantics from
`instructions/calls.rs`, including static-interface constrained calls.

Install a call-site destination and exception boundary before any handler, managed frame or
operation can execute guest code or throw. Metadata-only preflight may fail before commitment
without consuming arguments. Errors/managed throws after commitment consume the call; there is
no retry from the original IL instruction or restoration of already-consumed arguments. Before
a stage that can suspend, transfer the request once into traced operation state (or an owned
pending invocation) with its exact target, arguments and destination; resume the next stage,
never re-run the dispatch instruction. Keep that state private to the segment driver.
The transfer from caller storage into invocation storage or final callee storage is the commit
point; moving the same owned packet forward is not a second commitment. An argument transform
may replace the owned receiver or change its arity, not reacquire arguments from an unrelated
frame. Avoid cloning the whole vector merely to satisfy Rust's borrow checker.

For an initialized, ordinary managed-method call, the evaluation-stack window already is the
final argument storage: validate, install the frame with destination and transfer ownership of
the window in place. Reuse frame/home installation in `call_frame` and `entrypoint_frame`; keep
stack-height, reserve and rollback contracts. No futures, dynamic root sets or extra heap-backed
argument vectors for this path. Stack slots used by a synchronous intrinsic or P/Invoke are a
legitimate final callee operand area, not a parent's evaluation stack temporarily impersonating
an IL call site. Adapt the existing synchronous stack facade to an invocation-local operand and
result area (a caller window may serve for an immediate IL call); expose redirected calls as a
transfer/dispatch request, not recursive calls to the driver. Handlers which can park before
doing any work must retain this owned invocation and continue at their explicit readiness gate.
Do not turn ordinary arithmetic or heap-access helpers asynchronous.

Keep all completion directions explicit: immediate value/void, managed frame installed,
operation installed, managed exception raised, host failure, or registered suspension. Use
internal transitions consumed by the driver; translate to the existing `StepResult` boundary
until plan 32. The destination is passed by ownership through resolver redirects, intrinsic
entry, initializer preflight, frame installation and replacements. No late inference from
frame depth, target equality, the fact a frame is a .cctor, or stack-height deltas as a means of
finding the destination. Stack-height checks remain invariant checks.

### Return and exception protocol

All successful terminals validate the expected zero/one result, transfer it to the destination
once, and consume the completion obligation. An IL caller's IP stays at its call site until
successful completion; advance to the recorded next IP once. For an operation, deliver a
generation-matched reply without modifying the interrupted managed caller's IP or operand
window. Validate the original caller and segment identity (depth alone is insufficient across
filter suspension/frame recycling). Generalize the frame return field in vm-data so the
identity travels with suspended filter segments and is cleared on frame recycling; use existing
serial/identity machinery if suitable, otherwise add a checked non-reused identity for the
necessary lifetime. Do not store borrowed frame pointers as destinations. A tail-frame
replacement inherits the old destination and retires the old frame only after its arguments
and destination are safe; preserve the current restrictions on synchronized methods, native
boundary/constructor cases and byrefs into eliminated frames. Preserve the ordinary-call fallback
where tail optimization is declined. `jmp` preserves its validated signature, empty-stack,
argument-home and protected-region requirements (ECMA-335 §§III.2.4, III.3.37).

Managed exceptions remain the explicit search/unwind state machine in dotnet-exceptions and
vm-data. Generalize the boundary lookup (`native_capture_at` in `context_ops.rs`, search in
dotnet-exceptions) to work for immediate intrinsic throws and all installed child kinds:

- Transparent call: search crosses the boundary to outer filters before unwinding the child;
  retain operation roots/futures until unwind reaches them, then retire them without resuming
  Rust. Preserve stack-trace and call-site attribution.
- Capture: search stops at the installed boundary, executes child finally/fault and handler
  semantics, then sends a rooted exception reply; outer filters cannot observe an unwrapped
  reflection or initializer target exception. The capturing operation may later raise a wrapper
  or the original exception. Capture never converts a host `VmError` into a managed throw
  (preserve the dedicated initializer failure policy).
- Active filter/handler and isolated finalizer segments keep their own ambient exception state
  and pending destinations. Restore the interrupted exception only at its matching normal/captured
  completion; never deliver to a suspended sibling context.

Preserve `F6.NativeRootTransfer` and `F6.NativePointerDescriptor` (or their successors from
plan 29): keep source traced until copy to destination in the same mutation, never forward a
`DynamicRoot` between sets, transport managed pointers as descriptors with owner checks,
including nested aggregate fields and typed-reference arguments, no cached static address or
escaped brand. Keep raw byref conversion and transient rejection before consumption where
required; typed-reference returns remain invalid. Cleanup retires descendants, cancels pending
delivery/waits, releases frame homes and synchronized obligations, disables scoped access and
drops futures before roots. A fault/cancellation cannot perform a second completion or run
managed code from Rust `Drop`. Use the existing host-failure policy for genuine metadata/runtime
errors and explicit invariant failures for impossible protocol states; classify stale/duplicate
deliveries with the existing control-state invariants, not guest catchable errors.

### Invocation slow path and initializer transition

Move `prepare_method_initialization` into the prepared invocation path: check the actual
declaring type and generic arity per ECMA-335 §II.10.5.3.3, retaining the acquire-observed
initialized/same-owner fast path. For the slow path, own the committed request and run the
existing `ensure_initialized` service; on success forward the request to the resolved callee
with its original destination and policy. The initializer's own managed call has a separate
capturing destination; preserve the owned-managed-.cctor/interceptor distinction
(`is_owned_managed_initializer`, `may_intercept_cctor`), including recursion, cycle and failure
publication. In particular, a failing initializer must not execute the requested method body
or expose the underlying exception to an outer filter.

An invocation operation can either await its resolved child and forward its answer, or
explicitly hand off the packet and retire itself if no further workflow owns state. Use one
approach across preflight; keep transparent child's EH behavior and root ownership in either
case. Remove method-call `NativeCompletion::Dispatch` and `ReturnToParent`, pending redirects,
and initializer-specific restaging within this plan. The `newobj` pre-allocation retry in
`initialize_type_then` can remain as an instruction readiness gate until plan 31, but it must use
the same initializer service and common invocation path to run the .cctor. Do not introduce
another initializer implementation or change publication ordering just to accommodate calls.

Constructor methods already invoked by IL or reflection use the same destination; respect
existing constructor-result storage/receiver publication (`dispatch_intrinsic_constructor`,
`constructor_result`, `complete_constructor_receiver`), string allocation without a normal
receiver, and no publication on failure. Adapt that existing contract rather than migrating
the entire `newobj` allocation workflow here. The synchronized synthetic prologue likewise
remains until plan 31; frame return/unwind still own release.

### Non-recursive trampoline

Make entry helpers install a frame/operation and return an internal transition to the driver.
The driver loop owns selecting the next runnable item; each turn may perform immediate
transitions without returning to the outer executor. Neither an access callback, intrinsic
selector, dispatch helper, completion routine nor operation poll can enter the driver
recursively. A redirect (including delegate forwarding, abstract-virtual fallback and span
managed slow path) changes a prepared target in the loop; child calls install a separate
destination. Poll returns and clears the scoped bridge before the child is dispatched.
Returning a child value makes the waiting operation runnable rather than polling it on the
return stack. Replace recursive fall-through returns in `handle_return` with driver transitions.

Retain existing GC/abort checks, explicit-yield behavior and access-grant quantum
(`VM_ACCESS_QUANTUM` or its plan-29 successor). Bound immediate transitions per engine turn,
including chains of redirects, immediate synchronous results, operation installation, returns
and ready replies; the budget must be shared across nested calls, not reset at each activation.
When exhausted leave a traced, non-replayed runnable transition and return using existing
scheduler semantics. A collection or stop observed by the driver takes precedence over more
ordinary work; keep queues/segments rooted across the boundary. Remove `native_entry_depth`;
deep valid guest recursion remains bounded by existing VM limits, not Rust stack exhaustion.
Do not relax the requirement of a registered effect on `Pending` or invent general host futures.

### Crate boundaries

vm-data owns passive destination/frame identity and transitions needed for exception metadata;
vm-ops owns the narrow request/argument facade, `CallTarget`, intrinsic registration and rooting
interfaces. VM owns concrete traced storage, context borrows, method resolution and the
driver. Intrinsic crates continue using their existing generic facades, now handing off a
resolved invocation instead of choosing inline/non-inline dispatch
(`delegate_dispatch_method_inline` / `delegate_dispatch_method`, `span_dispatch_method`).
Keep dependencies in their present direction (vm-data must not depend on vm-ops or vm).
Do not expose general interpreter mutation to intrinsic authors.

## Enabled slices

1. **Destination and frame completion.** Use explicit destinations for direct managed calls,
   entrypoint/worker/finalizer segment roots, frame returns and tail/`jmp` replacement; adapt
   operation callers to supply their known destination before managed-frame installation.
   If root setup uses a synthetic frame, make it a segment-owned invocation client rather than a
   second dispatch path. Keep real frame-entry and finalizer segment semantics
   (`Executor::entrypoint`, worker setup, `dispatch::prepare_pending_finalizer`,
   `complete_entrypoint_return`). Compatibility adapters at unmigrated sites must forward to the
   common destination installer, not infer parent after the fact.
2. **Owned argument and synchronous dispatch protocol.** Migrate call/calli/callvirt,
   constrained variants and abstract redirects, single-cast delegates and synchronous
   intrinsic/PInvoke/managed slow-path forwarding. Use the shared view and commit rule in
   generated native entry, preserve constructor call/result contracts. Route operation requests
   directly into owned prepared arguments/final callee storage instead of staging on the managed
   caller. Establish boundary handling for synchronous throws/results as well as managed frames.
   For method preflight requiring suspension use the next slice together with this one if needed:
   never merge a path that can restage a committed request.
3. **Preflight service and nested operation calls.** Enable the invocation slow path for
   initializer-needed methods (including actual redirected targets); run .cctor through the
   common captured invocation. Wire native operation requests and async intrinsic selection to
   the explicit destination and run multicast through it. Remove the method-specific redispatch
   completion, `pending.staged`, `pending.redirected`, `redirected_native_return` and the
   `dispatch_pending_native_call` staging/undo/IP snapshot machinery. Keep only the pre-allocation
   readiness gate for construction that 31 removes; no separate method dispatch behind it.
4. **Trampoline and final consolidation.** Dispatch/poll/return/redirect transitions through
   one bounded loop for first entry and resumption; remove `native_entry_depth` and the
   recursive-entry/return paths. Remove `NativeDispatchMode::InlineCall` vs `Other` and the
   corresponding resolved-method dispatch-mode distinction; retain constructor kind and any
   narrowly justified semantic discriminator. Update macro-generated entries, mocks and guards,
   remove wrappers without callers and fallbacks solely for former non-inline dispatch where
   their admitted shape is now supported. Legitimate selector shape exclusions or measured
   immediate fast paths remain as in plan 13. Do not remove general interpreter original-state
   stores by assumption: measure and prove their remaining exception/filter consumers in
   plan 34 before any such change.

Every slice lands with its new path enabled and the cases it changes running; compatibility
adapters are mechanical forwarding only and deleted at the last dependent slice. Merge slices
whose prerequisites cannot be kept enabled independently.

## Validation and exit gates

Use the existing [CI](../CI.md) feature matrix and [contributing rules](../../CONTRIBUTING.md).
Run focused production-path tests after each slice and the full shared feature matrix at exit,
including ST (no features), MT (`multithreading`), and both with the applicable validation
features. Relevant existing coverage:

- `native_activation_managed_calls_through_frames`, `native_activation_nested_return_is_copied`,
  `native_activation_calls_suspending_intrinsic`, `native_activation_inline_call_budget`,
  `native_activation_rejects_call_with_unconsumed_operands`,
  `native_activation_rejects_each_changed_caller_component` and
  `native_activation_nested_abort_retires_managed_children` in `native_substring_tests.rs`.
  Replace `native_activation_defers_nested_entry_at_limit`'s implementation-specific recursion
  threshold with an actual bounded-work/safepoint contract.
- `native_activation_retries_target_after_initializer` (assert one committed invocation, not
  redispatch), `native_initializer_preserves_registered_cctor_intercept`,
  `native_initializer_child_cleanup_precedes_outer_filter`,
  `native_initializer_host_error_publishes_failure`,
  `trigger_initializer_host_error_releases_waiter`, and the waiting/recursion tests.
- `native_capture_filters_and_child_cleanup_precede_outer_search`,
  `native_capture_intrinsic_throw_precedes_outer_filter`,
  `native_boundary_filter_search_precedes_cleanup`,
  `native_call_in_filter_does_not_reply_to_suspended_call`,
  `native_activations_follow_nested_filter_segments`,
  `native_child_tail_call_returns_to_native`,
  `finalizer_preserves_filter_and_suspended_native_context`.
- `native_return_tests.rs` (scalar/enum/string/byref shapes, unsupported and transient returns),
  `native_newobj_completes_string_and_value_receiver_after_gc`, `tail_calls_tests.rs`,
  `jmp_tests.rs`, `intrinsics_codegen_guard_tests.rs`, entrypoint/worker/finalizer teardown.
- Differential fixtures from plans 16, 19 and 26: cctor success/recursive/failure/wait/filter
  triggers, multicast (including nested, byref, typedref, ref struct, filters, GC and contention),
  reflection wrapping/DoNotWrap/copy-back/byref-return, open/closed/virtual/null-target delegates,
  nested exceptions and filters. Keep supported constrained, calli and jmp fixtures through the
  normal harness; compare valid guest cases against CLR rather than using a VM-generated result
  as their expectation.

Add tests for destinations known before dispatch (immediate native return and throw, IL child
and async child from both IL and operation callers); invalid/stale or duplicate completion
where appropriate; precommit rejection vs postcommit managed/host failure; redirects with
changed receiver/arity and constructed generic lookup that initialize exactly once; GC during
transformed argument retention and byref-result transfer; nested captured vs transparent calls
inside a filter with a parked sibling segment; `jmp`/honored or declined tail transfers back to
an operation and segment exit. Force a real interruption between commitment and completion and
check consuming side effects and final stack/IP, not internal vector sizes alone. Deep chains
of immediate/redirected/nested async calls and returns exceeding both the old depth limit and
a driver quantum must make forward progress, take a requested safepoint, and keep Rust call
depth bounded; cancellation after commitment tests root, wait, monitor and future teardown.
Register each new behavior with its test family and distinguish unsupported IL errors from setup
failure. Run pinned Tree Borrows Miri for changed root/bridge/descriptor/return paths and
cross-arena transfers (including a new interruption case), using the CI selectors, and run
vm-ops and any new invocation compile-fail doctests separately with positive controls and
expected diagnostics (branded arguments, access and views cannot escape or cross await;
no unrooted prepared packet across a suspension). Do not claim ordinary benchmark coverage as
a safety proof.

Record before/after evidence using the repaired benchmark procedures (plans 28a/28b): dispatch,
stack, reflection, string, allocation and relevant native-effect workloads in ST and MT.
Track wall time, instruction counts, allocation/root activity where measured, and fixed-work
counts; immediate direct managed and synchronous paths must not allocate a new future/root
set or argument packet per call. Investigate repeatable regressions against the baseline and
separate code-placement changes from actual work, following the trace findings; do not defer
an architectural fast-path regression to plan 34. No performance conclusion is assumed.

Done when:

- Every supported target/caller kind uses the common invocation, root-transfer and return
  protocol, including implicit runtime entry; no staged parent-stack redispatch, late
  destination attachment, target-identity or depth-inferred completion remains.
- Method initializer preflight uses the shared service and one committed continuation, not
  method-specific completion/redispatch. Whole-workflow gates explicitly left to plan 31 still
  use this same child invocation.
- A bounded driver handles nested entry/return without recursion; there is one runtime path,
  no former mode-only async rejection or duplicated fallback dispatcher. Managed frames stay
  explicit and fast-path performance/safety gates pass.
- Exception/filter/abort behavior matches the existing contracts, differential and internal
  regressions pass, and relevant invariant registry/source docs reflect the implementation.
  Plan 31 can consume this call protocol without implementing dispatch or destination inference;
  plan 32 can change scheduling outcomes without changing invocation semantics.

Ask the maintainer only if a valid guest call shape would lose support or change exception,
construction, tail/jmp, or public intrinsic/API compatibility; a safety premise needs weakening;
or an unavoidable measured direct-path cost or scope expansion requires revising the plan.
