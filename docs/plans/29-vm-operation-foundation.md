# VM operation capability and lifecycle: static field proof

**Status:** Not started
**Outcome:** The existing effect driver executes whole VM-internal static field operations
(load, store and address), with no `NativeCompletion::StaticField` or replacement
field-specific continuation, while initialized accesses still complete without an activation.

## Problem and scope

The [async runtime review](../async-runtime-review.html) identifies overlapping continuation
systems and the cost of adding async-specific backend methods. Plans
[08](08-async-effects.md), [10](10-async-effects-hardening.md),
[13](13-async-intrinsic-api.md) and [16](16-retire-legacy-continuations.md)
already establish the effect/control protocols and the body-only intrinsic API. Extend those
mechanisms, not replace them. This is the first plan of the migration; there is no outstanding
implementation prerequisite. Plan 30 consumes this capability for invocation, and later plans
address the other workflows, scheduling, waits and measured costs.

In `instructions/objects/fields.rs`, `ldsfld`, `stsfld` and `ldsflda` resolve a
field to an owned `StaticFieldAction`. In `stack/native_effects.rs`,
`VesContext::start_static_field_effect` checks initialization. On the slow path
`start_native_inner` creates a future that only runs `ensure_initialized`;
`InstructionCompletion` in `stack/context.rs` retains the field-specific action and store
operand. The driver subsequently pushes the operand back onto the caller stack and runs
`complete_static_field`. The next step belongs to the future, not the driver.

The proof is deliberately limited to static field IL instructions. Keep the resolve/initialization
rules (ECMA-335 §II.10.5.3.3, §III.4 static field instructions), existing intrinsic-field
bypass, generic and thread-static storage keys, volatile ordering, storage codecs, pointer
validation and failure behavior. Existing static-storage provenance/alignment limitations
listed in the [queue](README.md#not-yet-planned) are separate work; do not expand supported
unsafe memory behavior.

## Design

### One activation, two access surfaces

Generalize the responsibility of `NativeActivation` (and its owner/entry helpers) to a VM
operation. The activation remains the traced owner of operands, outputs, root set, caller identity,
stack base, exception state, pending call/wait, and a pinned local future. A VM-internal
operation owns the whole workflow after commitment, including any synchronous action following a
suspension. It is not a managed frame. Rename private types where that clarifies ownership,
but defer broad public ID/ABI terminology changes to the plan that needs them.

Keep `VmEffects`, `VmAccess`, `NativeFuture`, the macro and selector/fallback authoring
contract source-compatible for intrinsic crates. In `dotnet-vm`, introduce a private
operation capability wrapping the existing `VmEffects` and a closure-oriented, bounded
internal access function. It uses the same effect requests, root handles and grant discipline;
there must not be two controls, two activation stacks, or two root sets for the same body.
Add `VmEffects::with_vm` as a convenience over `vm().await?` and `VmAccess::with` if
used by the proof; consuming one access grant and dropping access before returning must be
equivalent to that spelling. Preserve the narrow public facade.

A concrete way to implement the trusted internal access, respecting the
`dotnet-vm-data` ← `dotnet-vm-ops` ← `dotnet-vm` dependency direction:

- Keep the only live adapter installation in `poll_native_impl`, and the existing
  `NativeControl::enter` access/entered gates. `dotnet-vm` provides a concrete typed adapter
  family for the existing `Adapter<'a, 'b, 'gc>` (split borrows of `VesContext`, operands,
  outputs and entry metadata). A family is a static marker with a lifetime-indexed associated
  backend type, not a type-erased payload for the guest.
- Extend the host-side `NativeRegion` construction/access boundary once with typed family
  registration and a higher-ranked reborrow callback. At construction tie the family marker
  (e.g. `TypeId` of the marker, never of a branded value) to the actual associated backend
  type used to make the existing trait-object reference. At reborrow validate the marker,
  under the existing entered guard, before recovering that concrete backend from the *current
  exclusive trait-object borrow*. Keep the conversion at this boundary with a reviewed exact
  family/type/lifetime proof. Do not retain a second independently accessible raw pointer to
  the VM context or cache a concrete adapter in the future. Ordinary mock regions without a
  typed family remain on the narrow path; a mismatch is an internal error, not a cast.
  A more strongly typed implementation of the same single-slot bridge is preferable if it
  avoids a cast. Any host-only unsafe trait or API introduced must document the exact
  lifetime/type-family premise, with corresponding invariant registry entries and Miri.
- The private VM wrapper invokes the typed callback only through a live `VmAccess` grant;
  borrow the typed backend for that callback, with fresh lifetimes, and expose a private scoped
  region providing root/fetch and synchronous leaf operations. Root access uses the same
  activation's `DynamicRootSet` and mutation as `NativeRegion`, not a downcast or fabrication
  of branded values. The callback's return type is independent of the fresh lifetimes.
  Public intrinsic authors never get a VM context, adapter token, frame-stack access, or
  methods for arbitrary dispatch or SEH mutation.
- The shared bridge API belongs in `dotnet-vm-ops`, which must not import
  `VesContext` or any VM service from `dotnet-vm`. The typed adapter and all new leaf
  service methods belong in `dotnet-vm`. Do not add a `NativeBackend` method or
  an erased request type for each internal workflow. Leave unrelated public backend methods
  alone until their real consumers migrate.

This is a scoped reborrow refinement of the approved poll bridge, not a general async backend,
an independent second poll adapter, or a request/response hop for every synchronous heap
access. Validate that exclusivity remains true under Tree Borrows, including panic/reset and
the lifetime of the trait-object projection. Do not use a lifetime transmute of a branded
value to construct a static future.

### Operation entry, ownership and transitions

Retain `CallState`'s native and suspended-native segments, `NativeControl::transition` and
its generation-matching single outstanding effect, the common poll/cleanup path, and
`F6.NativePollAdapter`, `F6.NativeRootTransfer` and `F6.NativePointerDescriptor`
([registry](../INVARIANT_REGISTRY.md)). Preserve the lifecycle:

| Transition | Owner and contract |
|---|---|
| Resolve/preflight → fast completion or entry | Resolve metadata and operand/output contract without consuming operands. The caller owns its stack until commitment; errors leave it in the established error state. Fast initialized/recursive access creates no future, root set or operation. |
| Entry → committed operation | Unique activation ID, caller depth/IP/stack base and result contract fixed. Move the exact operand window once into traced activation storage. The caller IP remains at the initiating instruction. No replay after transfer. |
| Poll / access | Split-borrow live context and activation, install/reset the bridge for one poll. `!Send` capability/future, exclusive scoped access, no live guard/lease or branded result across suspension. Count internal grants in the same fairness and collection/stop checks; recheck after yielding. |
| Suspend → resume | Exactly one registered effect with matching reply generation or one explicit yield. All escaping values are owned metadata, inline scalars or activation roots; cross-arena and byref roots use the existing descriptors and fetch rules. Child and filter segments keep caller/destination ownership, never a Rust stack reference. |
| Success | All operands consumed; validate outputs and caller identity; move outputs to their declared destination and advance IP once through ordinary completion. No static-field postprocessing. |
| Managed throw / host error / abandonment | Managed exceptions enter SEH at the original instruction with roots live; host errors stay host errors. Retire child frames, cancel waits, release initializer claims, disable access and drop the future before releasing root storage via the existing cleanup paths (also on abort, filter discard and panic). Destructors run no managed code. |

The existing transparent `call` and capturing `try_call` boundaries remain distinct
([exception handling](../EXCEPTION_HANDLING.md)). In particular, initializer execution still
uses capturing calls so child cleanup precedes wrapping and the outer filter sees the wrapper.
No Rust drop-based simulation of guest unwind. Retain the current parent/child return routing,
finalizer isolation and ST/MT behavior. This plan neither introduces a new return destination
nor resolves redispatch/recursive entry.

### Whole static field workflow

Keep `start_static_field_effect`'s acquire check for `Initialized` or current-owner
`Initializing`. Split `complete_load`, `complete_store`, `complete_address` from
evaluation-stack transport: reuse their synchronous implementation with explicit branded
inputs/outputs (no suspension). The fast instruction wrapper uses the normal eval stack;
the operation wrapper uses its activation's private inputs/outputs. Do not stage operands
back onto the caller stack to call an IL handler. Both use the same storage/layout resolution,
CTS conversion, unmanaged-pointer slot and atomic access code.

For recoverable leaf errors return the existing host error or a scoped managed exception
request/object (as appropriate, reuse the `NativePrepareError` pattern). Fast wrappers
initiate the usual instruction exception flow; internal wrappers construct/root the exception
within the access and return `NativeFailure::Managed`, leaving the driver to set SEH state.
Do not call a throwing instruction helper inside a poll that mutates ambient handler state.
Resolve and classify field failures at the same semantic point as today (including failures
that occur only after successful initialization).

The slow body, conceptually:

1. For a store, take/root its sole operand under scoped access *before* calling
   `ensure_initialized` (which requires empty activation operands for a child call/wait).
   The traced operand window owns the value until root transfer, even if the first access
   grant must yield to GC. Keep reference-containing aggregates and pointer values subject
   to the existing transport rules; never retain a branded value or cached storage address.
2. Await the existing `VmEffects::ensure_initialized` with the resolved field's declaring
   type and canonical static generics; no duplicate probe, wait graph or initializer claim
   machinery. Honor recursion/cycle rules, failure wrapping/publication, finalizer isolation
   and GC-stop rechecks in `StaticStorageManager` and `InitializerClaim`.
3. Obtain bounded internal access. Fetch the store root if any and perform the synchronous
   shared field leaf. A load appends its branded result to traced outputs; a store produces
   no output; address appends a static-origin managed byref whose descriptor includes
   owner/type/generics/thread identity/offset and is re-resolved when required. Never capture
   a raw address in the future; output must be traced before ending the access.
4. Return the ordinary operation result. Set an explicit entry output contract for load
   (one legal stack value of the resolved field's representation), store (void), and address
   (one static byref), independent of the enclosing method's signature.
   Reuse/generalize `NativeOutput` validation without narrowing the formerly supported
   field representations. If validating the concrete result requires field resolution that
   could fail before the initializer used to run, defer that part of validation to the field
   leaf and retain an exact one-result transport contract at entry.
   On error, discard uncommitted outputs and roots without doing the field action again.
   An initializer failure prevents any field access; a field-leaf failure after initialization
   must not retroactively fail the type.

Remove `NativeCompletion::StaticField`, `InstructionCompletion`, the post-ready
field-specific match arm, and any retained field operand outside the ordinary activation
ownership. Generic instruction entry metadata may select a body and its result contract;
it must not tell the driver how to perform the second half of the instruction. Other
`NativeCompletion` variants serve unmigrated workflows and remain until their consumers
move in plans 30–31.

## Enabled slices

1. **Shared leaf and transport.** Extract the explicit static-field input/result leaves and
   use them on the existing fast and slow completion paths, with the same failure
   classification. Keep the existing initialization sequencing in this increment.
   Run differential static-field tests and initialized/recursive fast-path controls.
2. **Internal operation in production.** Introduce the minimum shared capability/typed
   access bridge and explicit instruction-entry result contract needed by the static-field
   body. Route all three slow field forms through that body in the same increment; delete
   the field completion variant and operand staging immediately. Use the existing driver
   for both internal operations and async intrinsics. Exercise the rooted store, load/address
   outputs and host/managed errors in ST and MT. Do not build a speculative service catalog.

## Validation and exit gates

Use [CI](../CI.md) for feature configurations, the pinned Miri toolchain, flags and named
selectors. Run focused cases in both applicable configurations and the full shared checks
for runtime changes; register new safety tests in the appropriate exact Miri selections.
No zero-match filters or unexamined ignores. Preserve the corresponding live docs and
invariant citations on implementation.

- **Real initialization and collection:** adapt
  `static_store_operand_survives_initializer_and_collection` and
  `static_store_operand_released_after_abandonment` in `native_substring_tests.rs`;
  replace the obsolete variant assertion with the ownership contract (a weak witness,
  collection with the operand only in activation ownership, same value published once on
  success, weak witness cleared after abandonment). Exercise actual initialized storage
  reads, not an initializer or test helper that performs the missing write.
  Add named cases for first access blocked by GC, a reference-bearing load surviving
  a collection and a static byref produced by the operation and used afterwards, including
  generic and thread-static keys and MT owner retirement/lease behavior where applicable.
  Use supported static pointer access, not the unresolved raw-address provenance probe.
  Demonstrate zero output/no store on managed initializer failure, host error, abandonment,
  and a recoverable leaf failure after successful initialization. Check caller IP/height,
  root release and initializer state separately. Adapt existing controls
  `native_initializer_abandoned_claim_fails_on_cleanup`,
  `native_initializer_host_error_publishes_failure`,
  `native_initializer_failure_is_published_with_original_inner`,
  `native_initializer_failure_survives_owner_retirement_and_collection`,
  `native_initializer_wait_rechecks_cycle_after_real_collection`,
  `native_initializer_wait_abort_removes_graph_edge` and
  `finalizer_cannot_reenter_parked_initializer_fast_paths`.
- **CLR comparisons:** run `statics/cctor_field_operations_42.cs`,
  `cctor_filter_42.cs`, `cctor_failure_42.cs`, `cctor_recursive_triggers_42.cs`,
  `cctor_generic_handle_42.cs`, `circular_init_42.cs` and, in MT,
  `cctor_wait_success_42.cs`, `cctor_wait_failure_42.cs`, `circular_init_mt_42.cs`
  via the existing differential harness. Add focused load/store/address variants for any
  missing cold-path failure and successful volatile/generic/thread-static cases. Verify
  filter/inner-exception ordering, one initializer execution and no store on failure, not
  just final numeric results. Reuse existing other initializer-trigger suites as controls.
- **Scoped-access safety:** run the existing `control_transition_table`,
  `native_activation_real_context_and_collection`,
  `native_activation_forgotten_access_is_terminal`,
  `native_activation_unregistered_pending_is_terminal`,
  `native_activation_rejects_each_changed_caller_component`,
  `native_activation_poll_panic_unwinds_and_releases_roots` and
  `native_activation_rejects_reply_from_wrong_root_set`. Add real-context internal
  callback tests covering successful reborrow, wrong family/absent adapter, nested entry,
  leaked access, stop and grant quantum, panic/reset and revoke-before-drop. Exercise the
  typed bridge and success/abandon/failure static-field cases under pinned Tree Borrows
  Miri, preserving existing cross-arena tests and manifest coverage. Do not claim strict
  provenance from that lane.
- **Compile-fail:** extend `scripts/check_vm_effects_compile_fail.py` or its focused
  equivalent for both configurations to prove that the new internal region, references,
  branded values, views/guards, or futures capturing them cannot escape or survive an
  await; internal capability/future remain `!Send`/`!Sync`. Include compiling
  positive controls and rejection diagnostics, including private VM tests as needed.
  Keep existing public facade compile-fail and macro signature tests.
- **Cost:** `initialized_static_fields_complete_without_activation` and
  `recursive_static_fields_complete_without_activation` must still cover all three
  operations. Compare the `static_fields` benchmark and representative cold/slow
  field accesses against the pre-change baseline. Use unaffected `dispatch`, `stack`,
  `reflection`, `string`, `substring`, and allocation/GC workloads as controls in ST/MT
  per the [benchmark workflow](../BENCHMARK_WORKFLOW.md). Measure fixed-work instructions
  as well as elapsed time, accounting for binary placement and cold setup. Investigate
  reproducible regressions rather than attributing them to layout without evidence.
  Preserve the accepted initialized/recursive no-activation fast path from
  [08 slice 4](08-async-effects/slice-4-static-initialization.md).

Done when the shared leaves serve both paths, the driver contains no field-specific
terminal action, capability ownership/cleanup and static load/store/address tests pass
the gates above, intrinsic authors still use their existing API, and there is no
unresolved regression in initialized field access. Report measured costs and limits;
do not predeclare an improvement. Proceed to the common invocation plan only after
this proof has exercised actual suspension, execution and cleanup.

## Non-goals and decisions needing evidence

No managed-method-as-future conversion, external async runtime, general host-future
support, invocation/return-destination redesign, scheduler or wait unification,
constructor/synchronized/reflection migration, root-storage redesign, or speculative
fast-path changes. No relaxing scoped access, unsafe rules, or supported shapes merely
to make the generic bridge compile. Keep internal operations bounded and explicit.

Ask the maintainer with a recommendation if the typed access refinement cannot be made
sound under the existing bridge premises, a formerly supported field/exception shape would
need a behavior change, or a repeatable performance regression calls for changing the
agreed fast-path contract. If the static proof requires several preparatory modules or new
unsafe storage behavior, revise this plan instead of building them in advance.
