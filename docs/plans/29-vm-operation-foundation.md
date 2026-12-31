# VM operation capability and lifecycle: static field proof

**Status:** Complete

**Evidence:** The static-field operation and costs are summarized in the [performance record](evidence/29-performance-completion.md), with the descriptor-corrected final-build gate in the [final cost evidence](evidence/29-final-build-cost.md).

**Outcome:** The existing effect driver executes whole VM-internal static field operations
(load, store and address), with no `NativeCompletion::StaticField` or replacement
field-specific continuation, while initialized accesses still complete without an activation.

## Problem and scope

The async runtime review (`docs/async-runtime-review.html`, deleted after plans 29–35 completed; last present at commit `5ff1f750`) identifies overlapping continuation
systems and the cost of adding async-specific backend methods. Plans
[08](08-async-effects.md), [10](10-async-effects-hardening.md),
[13](13-async-intrinsic-api.md) and [16](16-retire-legacy-continuations.md)
already establish the effect/control protocols and the body-only intrinsic API. Extend those
mechanisms, not replace them. This is the first plan of the migration. Plan 30 will consume this
capability for invocation, and later plans
address the other workflows, scheduling, waits and measured costs.

Before Plan 29, `ldsfld`, `stsfld` and `ldsflda` resolved a field to an owned
`StaticFieldAction`. The slow path created a future that only ran
`ensure_initialized`; `InstructionCompletion` retained the field-specific action
and store operand, and the driver staged the operand back onto the caller stack to
finish the access. Plan 29 moves that second half into the operation future; the
current ownership and performance evidence is in the [completion record](evidence/29-performance-completion.md).

The proof is deliberately limited to static field IL instructions. Keep the resolve/initialization
rules (ECMA-335 §II.10.5.3.3, §III.4 static field instructions), existing intrinsic-field
bypass, generic and thread-static storage keys, volatile ordering, storage codecs, pointer
validation and failure behavior. Existing static-storage provenance/alignment limitations
listed in the [queue](README.md#not-yet-planned) remain separate work beyond the alignment
fix and exact ObjectRef pointer-atomic transport needed by this proof. The existing
reflection intrinsic still owns its own initializer and boxing workflow, but its static
reads and writes use the same synchronous storage leaf as IL, not separate field I/O.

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

The trusted internal access respects the `dotnet-vm-data` ← `dotnet-vm-ops` ←
`dotnet-vm` dependency direction:

- The only live adapter installation remains in `poll_native_impl`, with the existing
  `NativeControl::enter` access/entered gates. `dotnet-vm` implements a static
  `AdapterFamily` whose lifetime-indexed backend is `Adapter<'a, 'b, 'gc>` with
  `'gc: 'b, 'b: 'a`. Its trusted family implementation certifies one concrete
  representation across lifetime instantiations; the family is not a type-erased guest
  payload.
- `NativeRegion::new_family` registers the marker against the exact associated backend
  that supplies the existing trait object. Under the entered guard, `with_family` checks
  the private marker and projects the *current exclusive trait-object reborrow*. It keeps
  no second backend pointer and caches no concrete adapter in the future. Ordinary mock
  regions without a family remain on the narrow path; a family mismatch is an internal
  error. The reviewed type/lifetime premise is recorded by `F6.NativeBackendFamily`.
- `NativeFamilyOperation::run` is explicitly generic over the family's backing-borrow
  lifetimes and arena brand, with their original outlives bounds. Its associated output
  cannot depend on those lifetimes. `VmAccess::with_family` exposes the backend and the
  disjoint root view only during the entered access; roots use the same activation root set
  and mutation, without downcasting or fabricating branded values. Intrinsic authors never
  receive a VM context, adapter token, frame-stack access, or arbitrary dispatch/SEH methods.
- The shared bridge API belongs in `dotnet-vm-ops`, which imports no `VesContext` or VM
  service from `dotnet-vm`. The typed adapter and leaf services belong in `dotnet-vm`; no
  per-workflow `NativeBackend` method or erased request type is added. Unrelated public
  backend methods remain for their unmigrated consumers.

**Step 2 resolution.** The initial two-lifetime family and ordinary
higher-ranked closure did not express the production adapter's independent
backing-context borrow, adapter borrow, and arena brand. The implemented bridge
uses the three-lifetime `NativeBackendFamily::Backend<'a, 'b, 'gc>` with
`'gc: 'b, 'b: 'a`, and the explicitly generic `NativeFamilyOperation::run`
method. Its output is independent of these lifetimes. A safe constructor
registers the marker only against its exact associated backend; the trusted
family implementation certifies that the representation varies only in
lifetimes. Entered access checks the marker and projects the current trait-object
reborrow without fabricating a `VesContext` with shortened backing references.
The disjoint root view shares the installed region's mutation and root set. This
resolved the lifetime-expression blocker without changing the VM context layout
or adding another poll slot. See `F6.NativeBackendFamily` in the invariant registry and the
[bridge-slice evidence](evidence/29-static-field-bridge.md) for validation and the
subsequent static-storage alignment and ObjectRef transport fixes.

This is a scoped reborrow refinement of the approved poll bridge, not a general async backend,
an independent second poll adapter, or a request/response hop for every synchronous heap
access. The final Tree Borrows matrix covers scoped projection, panic/reset, and poll lifecycle
selectors; it is bounded evidence, not a general soundness or strict-provenance proof. No
lifetime transmute of a branded value constructs a static future.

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
  `static_store_operand_released_after_abandonment` in `native_tests/initialization.rs`;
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

Implemented and validated: the shared leaf serves both the synchronous wrapper and
whole-operation slow path. The driver contains no field-specific terminal action, the
initialized and recursive paths complete without an activation, and intrinsic authors
retain their API. The [final real-context Tree Borrows matrix](evidence/29-static-field-bridge.md#final-real-context-tree-borrows-matrix)
records the operation-produced thread-static byref through MT owner retirement and lease
cleanup, the real typed-callback grant/leak/revoke lifecycle, and exact static success,
abandonment and leaf-failure selectors in each applicable lane. In the
[rebuilt merge-candidate recheck](evidence/29-final-build-cost.md#merge-candidate-fixed-work-recheck),
setup-inclusive `instructions:u` means changed +0.80% ST and +0.84% MT for the repeated
static-field process, and GC/cold counts differed by at most 0.10%. The descriptor-corrected
Criterion window was contaminated by unrelated CPU-bound host work and is excluded from
wall-time inference. Earlier paired timings on the descriptor-corrected binaries had
overlapping warm static-field CIs and no reproducible cold
first-use regression. This evidence establishes neither zero overhead nor a blanket
no-material-regression bound.

## Completion evidence

- [Typed bridge and static-storage alignment](evidence/29-static-field-bridge.md)
  records the generic-family reborrow proof, lifecycle, Tree Borrows matrix and
  documented provenance boundary.
- [Initializer differential evidence](evidence/29-initializer-differential.md)
  records the CLR field, cctor failure and circular-initialization comparisons.
- [Performance and continuation verification](evidence/29-performance-completion.md)
  records the ST/MT baseline comparison, fresh-state cold workload, and absence of the
  field-specific continuation in the runtime.
- [Final-build cost gate](evidence/29-final-build-cost.md) records descriptor-corrected
  executable identities and matched ST/MT measurements, including the contaminated final
  Criterion window and the qualified cost disposition; it does not claim zero overhead or
  a blanket no-material-regression guarantee.

The focused cases exercise actual suspension, leaf execution and cleanup.

### Closure validation

On 2026-12-02, `bash scripts/check_doc_drift.sh` passed 60/60 checks,
`python3 scripts/tests/test_ci_cross_arena_manifest.py` passed 4/4 tests, and
`git diff --check` passed. These documentation, manifest and whitespace checks add no
runtime guarantee beyond the bounded test and measurement evidence linked above.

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
