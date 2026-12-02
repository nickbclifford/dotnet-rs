# Plan 29 typed poll bridge redesign

## Scope

Starting point: `87e68c87` (shared static-field leaves) on
`supervised/vm-async-ops`. The initial step-2 assessment rejected a narrow
lifetime family: the real adapter's two borrow lifetimes and its GC brand are
distinct, and a higher-ranked closure over the associated backend did not
compile even after introducing a three-lifetime GAT. That assessment applied
to the attempted projection design, not to every projection from the current
exclusive backend borrow. The implemented redesign below resolved that blocker.

The implementation uses a three-lifetime GAT and a generic operation method with
the explicit outlives constraints `'gc: 'b, 'b: 'a`. The concrete family
implementation in dotnet-vm is the same Adapter for every lifetime
instantiation. The marker is registered by the safe exact-associated-type
constructor; the only projection is a reborrow of the current trait-object
data pointer, under the existing entered guard after a marker check. The
method output is independent of the callback's borrow and all three
lifetimes. The root view uses the original mutation and root set.
See `F6.NativeBackendFamily` and `F6.NativePollAdapter` in the registry.

The driver now receives a generic operation body, operand count and output
contract. The static-field future owns initialization and executes the shared
leaf afterward; the store value is rooted before initialization, and invalid
root conversions are classified after initialization in the leaf. Managed
leaf failures are allocated and rooted without changing ambient SEH.
`InstructionCompletion` and `NativeCompletion::StaticField` are removed.
No changes to the intrinsic API, VM context layout, or initialized/current
owner no-activation path were required.

## Verification

Ordinary tests from the bridge capture, each with and without `multithreading`:

| Selector / suite | ST | MT |
|---|---:|---:|
| dotnet-vm-ops library | 28 passed | 29 passed |
| dotnet-vm native_substring_tests | 126 passed, 2 ignored | 178 passed, 2 ignored |
| static_store_operand_ | 2 passed | 2 passed |
| cold_static_ | 2 passed | 2 passed |
| static_fields_complete_without_activation | 2 passed | 2 passed |
| NativeFamilyOperation compile-fail doctests | 2 passed | 2 passed |
| exact CLR statics_cctor_field_operations_matches_dotnet | 1 passed | 1 passed |

The two ignores in each broad native suite are pre-existing manual timing
tests. The store tests assert actual field publication by identity, a weak
witness surviving initialization/collection, and zero field bytes and released
ownership on abandonment. The cold byte-storage tests exercise load, store,
address output contracts and a host failure after successful initialization.

Commands (loop with `features=''` and `features=multithreading`):

```sh
cargo test -p dotnet-vm-ops --lib --no-default-features --features "$features"
cargo test -p dotnet-vm --lib --no-default-features --features "$features" native_substring_tests -- --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features --features "$features" static_store_operand_ -- --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features --features "$features" cold_static_ -- --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features --features "$features" static_fields_complete_without_activation -- --test-threads=1
cargo test -p dotnet-vm-ops --doc --no-default-features --features "$features" NativeFamilyOperation
DOTNET_USE_PREBUILT_FIXTURES=1 cargo test -p dotnet-cli --test integration_tests --no-default-features --features "$features" integration_tests_impl::diff_harness::statics_cctor_field_operations_matches_dotnet -- --exact --test-threads=1
python3 -m unittest discover -s scripts/tests -p test_ci_cross_arena_manifest.py
cargo fmt --all -- --check
git diff --check
scripts/check_doc_drift.sh
```

The matrix manifest guard passed 4/4 tests. The new typed registration,
typed panic and cold byte-field success selectors are registered separately
in each CI Tree Borrows lane.

## Static-storage alignment follow-up

Static storage requests an allocation whose logical payload starts at an
address aligned to `max(layout.alignment, size_of::<u64>())`. Shared and
thread-static storage both use it. The original alignment-only capture inferred
the prefix from the backing vector length and address. That inference could
mistake an ordinary Vec for a padded allocation and shift its access and tracing
ranges. The implementation now distinguishes the two representations explicitly.
A boxed descriptor records the aligned allocation and prefix, leaving the outer
`FieldStorage` footprint unchanged (checked at compile time on 64-bit targets).
The ordinary constructor retains the input Vec and its complete payload, even
when the length happens to match the former padding formula. Only the logical
payload is exposed to field access and GC tracing. The existing atomic alignment
assertions remain in place.

The focused test `storage::alignment_tests::aligned_storage_preserves_allocation_alignment_and_layout_offsets`
checks the payload base, unchanged byte/word positions, atomic access, clone
alignment, and ordinary-constructor allocation identity. The reference-store /
abandonment fixture places a `UInt8` static before its `Object` static and
asserts that the reference field stays at layout offset 8 with an aligned
storage base. Ordinary success compares object identity after collection;
abandonment still asserts that every field byte is zero and the weak witness is
released.

Each ordinary exact VM selector passed 1/1 in both ST and MT:

- `executor::native_substring_tests::static_store_operand_survives_initializer_and_collection`
- `executor::native_substring_tests::static_store_operand_released_after_abandonment`
- `executor::native_substring_tests::cold_static_field_operations_complete_on_typed_backend`

The five `storage::alignment_tests::` tests, including the retained expected-panic
misalignment assertions, passed 5/5 in each configuration. Commands were run
without `--features` for ST and with `--features multithreading` for MT; for
example:

```sh
cargo test -p dotnet-value --lib --no-default-features storage::alignment_tests:: -- --test-threads=1
cargo test -p dotnet-value --lib --no-default-features --features multithreading storage::alignment_tests:: -- --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::static_store_operand_released_after_abandonment -- --exact --test-threads=1
cargo test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::static_store_operand_released_after_abandonment -- --exact --test-threads=1
```

The guarded CI library manifest includes the aligned-allocation test once per
ST/MT configuration; `python3 -m unittest discover -s scripts/tests -p
test_ci_cross_arena_manifest.py` passed 4/4.

## Tree Borrows: alignment-only capture

Pinned commands use the CI Tree Borrows flags and one Rayon worker. Fresh
allocation/static-storage logs are retained under ignored
`target/perf-traces/plan29/alignment/`; the existing typed-family logs remain
under `target/perf-traces/plan29/bridge/`. The loop omits `--features` for ST
and selects `multithreading` for MT:

```bash
mkdir -p target/perf-traces/plan29/alignment
for mode in st mt; do
  feature_args=()
  if [ "$mode" = mt ]; then feature_args=(--features multithreading); fi
  for selector in \
    effects::tests::typed_family_requires_exact_registration \
    effects::tests::typed_family_panic_revokes_access; do
    MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' RAYON_NUM_THREADS=1 \
      cargo +nightly-2026-05-27 miri test -p dotnet-vm-ops --lib --no-default-features \
        "${feature_args[@]}" "$selector" -- --exact --test-threads=1 || exit
  done
  MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' RAYON_NUM_THREADS=1 \
    cargo +nightly-2026-05-27 miri test -p dotnet-value --lib --no-default-features \
      "${feature_args[@]}" \
      storage::alignment_tests::aligned_storage_preserves_allocation_alignment_and_layout_offsets \
      -- --exact --test-threads=1 || exit
  for selector in \
    executor::native_substring_tests::static_store_operand_released_after_abandonment \
    executor::native_substring_tests::cold_static_field_operations_complete_on_typed_backend; do
    MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' RAYON_NUM_THREADS=1 \
      cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features \
        "${feature_args[@]}" "$selector" -- --exact --test-threads=1 || exit
  done
  # The initial reference-bearing success was a separate recorded failure.
  MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' RAYON_NUM_THREADS=1 \
    cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features \
      "${feature_args[@]}" \
      executor::native_substring_tests::static_store_operand_survives_initializer_and_collection \
      -- --exact --test-threads=1 >"target/perf-traces/plan29/alignment/$mode-reference-store.log" 2>&1
  echo "$mode reference-store exit=$? (expected provenance diagnostic)"
done
```

Results for exact selectors (one discovered test each):

| Selector | ST | MT |
|---|---:|---:|
| `typed_family_requires_exact_registration` | 1 passed | 1 passed |
| `typed_family_panic_revokes_access` | 1 passed | 1 passed |
| aligned-storage allocation/layout regression | 1 passed | 1 passed |
| `static_store_operand_released_after_abandonment` | 1 passed | 1 passed |
| `cold_static_field_operations_complete_on_typed_backend` | 1 passed | 1 passed |
| `static_store_operand_survives_initializer_and_collection` | 1 failed (0 passed) | 1 failed (0 passed) |

For the reference-bearing success selector, the retained alignment assertion
no longer fires. The test reaches GC tracing and Tree Borrows reports UB at
`ObjectRef::try_from_storage_ptr` (`crates/dotnet-value/src/object/mod.rs:667`):
`ThreadSafeLock<ObjectInner>` is decoded from an address with no provenance
(`noalloc`). The backtrace passes through `ObjectRef::read_unchecked`,
`GcDesc::trace`, `FieldStorage::trace`, and `StaticStorage::trace`. Thus the
alignment prerequisite is corrected, but the required reference-bearing Miri
success is **not** demonstrated. This is separate from the typed backend
projection and requires investigation of pointer-preserving reference-field
atomic transport; no raw-address provenance workaround was made. At the time of
this alignment-only capture, the reference success selector was not in the
passing CI singleton manifest and must not be counted as a passed Miri gate.

The cited pre-fix evidence records an ST alignment assertion. A fresh run on
this checkout before changing storage happened to receive an aligned `Vec<u8>`
address, so it advanced past the assertion and reached the same no-provenance
trace error. No allocator forcing was used. The fix makes the guarantee
explicit rather than relying on this allocator outcome.

At the time of this alignment-only capture, follow-up options were: (1)
separately authorize a narrow ObjectRef-specific pointer-atomic path, reusing
the existing pointer-atomic primitive and proving Release/Acquire/SeqCst
behavior plus static load/store tracing; or (2) keep the alignment prerequisite
closed while leaving the successful reference Miri gate blocked until that wider
provenance work is reviewed. The recommendation to defer (1) applied only to
the allocation-only increment and is superseded by the pointer-preserving
follow-up below.

No strict-provenance claim is made. This remains bridge-slice evidence, not
completion of the remaining ownership, differential and performance exit gates
of Plan 29.

## Pointer-preserving reference-slot follow-up

Static IL loads/stores and reflection reads/writes now recognize only an exact
`Scalar::ObjectRef` field and use `PointerAtomicOp` on its pointer slot. Stores
convert the typed CTS value to its existing ObjectRef storage pointer; loads
decode the pointer returned by the atomic operation. The pointer is never
reconstructed from integer bytes. `Acquire`/`Release` and volatile `SeqCst`
orderings are unchanged. Numeric and unmanaged-pointer transport is unchanged;
aggregate/value-type references and instance fields remain on their previous
paths and are not covered by this change.

Static storage is retained by `StaticStorageManager`, whose tracing visits each
storage layout during stop-the-world collection. The field-storage lock excludes
conflicting non-atomic access while pointer atomics run; concurrent readers also
use pointer atomics. The static root is visible to the collector without an
instance-heap write barrier. The focused test stores
and reloads an object by identity across collection, verifies its weak witness,
then uses reflection SetValue/GetValue against the same slot and confirms opcode
loads see that value after another collection.

Under pinned `nightly-2026-05-27` Tree Borrows Miri, each exact selector passed
1/1 in both configurations (8 successful invocations total):

| Exact selector | ST | MT |
|---|---:|---:|
| `executor::native_substring_tests::static_store_operand_survives_initializer_and_collection` | 1 passed | 1 passed |
| `executor::native_substring_tests::static_store_operand_released_after_abandonment` | 1 passed | 1 passed |
| `executor::native_substring_tests::cold_static_field_operations_complete_on_typed_backend` | 1 passed | 1 passed |
| `executor::native_substring_tests::static_reference_field_round_trip_and_trace` | 1 passed | 1 passed |

Exact commands (full logs for the final run are retained under ignored
`target/miri-static-reference-results/final-{st,mt}-<selector>.log`):

```sh
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::static_store_operand_survives_initializer_and_collection -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::static_store_operand_released_after_abandonment -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::cold_static_field_operations_complete_on_typed_backend -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features executor::native_substring_tests::static_reference_field_round_trip_and_trace -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::static_store_operand_survives_initializer_and_collection -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::static_store_operand_released_after_abandonment -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::cold_static_field_operations_complete_on_typed_backend -- --exact --test-threads=1
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib --no-default-features --features multithreading executor::native_substring_tests::static_reference_field_round_trip_and_trace -- --exact --test-threads=1
```

The focused selector emits existing Miri warnings for integer-to-pointer casts
inside third-party `bitvec` and `crossbeam-epoch`; these were not changed here.
The commands do not enable `-Zmiri-strict-provenance`, and this result is not a
strict-provenance proof. The newly passing reference selector is registered as
`static-reference` in both `miri-cross-arena` configurations, and the manifest
guard includes it in the exact native selector set. The earlier failure table
above records the pre-fix run; it is superseded for this selector by the 1/1
successes recorded here. No aggregate or instance-storage expansion was made.

## Ownership and scoped-access matrix

The blocking `miri-cross-arena` manifest now selects one exact test for each
configuration across the operation ownership boundaries below. Every selected
filter ran exactly one test (1 passed, 0 failed, 0 ignored) in ST and MT. The
static-store success, abandonment, cold leaf and reference-slot rows are the
pinned Tree Borrows results above; the activation collection, panic and both
synchronous fast-path selectors were also run on
`nightly-2026-05-27` with `-Zmiri-tree-borrows -Zmiri-disable-isolation
-Zmiri-ignore-leaks`. Full logs from the latter run are retained under
`target/miri-plan29-ownership/`; third-party `bitvec` and `crossbeam-epoch`
integer-to-pointer warnings remain visible and are not attributed to this code.

| Ownership boundary | Exact selector | ST | MT |
|---|---|---:|---:|
| Future/driver activation owns a live operation across a real collection | `executor::native_substring_tests::native_activation_real_context_and_collection` | 1 passed | 1 passed |
| Store operand is rooted in activation ownership before initializer suspension, survives collection, and is published once on success | `executor::native_substring_tests::static_store_operand_survives_initializer_and_collection` | 1 passed | 1 passed |
| Abandonment drops the rooted operand and claim without publishing any static bytes | `executor::native_substring_tests::static_store_operand_released_after_abandonment` | 1 passed | 1 passed |
| Poll panic revokes the adapter, unwinds activation cleanup, and releases roots | `executor::native_substring_tests::native_activation_poll_panic_unwinds_and_releases_roots` | 1 passed | 1 passed |
| Initialized load/store/address, volatile and nonvolatile, stay synchronous with no activation | `executor::native_substring_tests::initialized_static_fields_complete_without_activation` | 1 passed | 1 passed |
| Current-owner recursive initialization load/store/address, volatile and nonvolatile, stays synchronous with no activation | `executor::native_substring_tests::recursive_static_fields_complete_without_activation` | 1 passed | 1 passed |

The CI `include` matrix and `scripts/tests/test_ci_cross_arena_manifest.py`
manifest guard require these exact native selectors in both configurations;
the guard passed 4/4. The pre-existing native bridge rows for exact family
registration, panic revocation, recursion rejection, poll reset, and the static
reference round-trip remain present. `F6.NativePollAdapter` now records that the
future stays with `NativeFutureOwner`, while the driver takes it only for the
poll and scopes a temporary typed adapter/region around that call. The poll
reset guard clears the erased slot on return or unwind; `NativeControl::enter`
uses the exclusive higher-ranked reborrow; the typed family cast is separately
restricted to the current exclusive backend borrow by `F6.NativeBackendFamily`.
The driver returns the future to its activation before handling completion, and
activation cleanup disables access before dropping it and retiring the rooted
state.

These are bounded Tree Borrows checks, not a soundness proof or strict-provenance
evidence. The pointer-preserving atomic path covers only exact `Scalar::ObjectRef`
static slots in IL and reflection access. Numeric slots retain their prior
transport; aggregate/value-type references and instance fields are outside this
repair. The third-party integer-to-pointer warnings and guest unmanaged-memory
obligations (`F10.RawMemoryAccessValid`) remain. No claim is made that all static
or VM pointer transport is strict-provenance clean.

## Review verification

The ordinary storage alignment suite passed 5/5 in each lane with the explicit
storage descriptor. The broadened store selectors demonstrate that a real GC
stop defers the first access grant: the operand resides in the traced activation
window during the first collection and is transferred to a dynamic root before
the initializer suspends for the second collection. The cold-address test uses
the byref through VM memory access and verifies the target byte. Cold leaf failure
checks cover a host error and a managed `AccessViolationException` after a
successful initializer; neither publishes the store. The ordinary cold, store
ownership and initialized/recursive controls passed in both lanes.

The diagnostic compile-fail guard passed 12/12 in both lanes and includes a
positive typed-callback control. The negative typed examples reject a branded
result, an escaping exclusive backend loan, a future containing scoped roots,
and a callback that equates the two backing lifetimes. The doc-drift and CI
manifest guards passed 60/60 and 4/4 respectively. The archived pinned matrix
above predates the explicit storage descriptor; it is not a final-build run.

## Final real-context Tree Borrows matrix

The final focused run used `nightly-2026-05-27` with
`-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks`. Every listed
exact filter discovered one test and passed it (1 passed, 0 failed, 0 ignored),
for 26 exact invocations in ST and 27 in MT. Full output for 17 ST and 18 MT
VM selectors is retained under ignored
`target/miri-plan29-final/{ST,MT}/`; the 9 native-bridge selectors in both lanes
are retained under `target/miri-plan29-final/native-bridge/all/`. Existing
`bitvec` and `crossbeam-epoch` integer-to-pointer warnings are visible
in the logs; they are third-party code and are not evidence for strict
provenance.

| Ownership or scoped-access row | Exact selector | ST | MT |
|---|---|---:|---:|
| Real activation across collection | `executor::native_substring_tests::native_activation_real_context_and_collection` | 1 passed | 1 passed |
| Static-store success through initialization and collection | `executor::native_substring_tests::static_store_operand_survives_initializer_and_collection` | 1 passed | 1 passed |
| Abandoned store releases its operand and publishes nothing | `executor::native_substring_tests::static_store_operand_released_after_abandonment` | 1 passed | 1 passed |
| Cold typed load/store/address success | `executor::native_substring_tests::cold_static_field_operations_complete_on_typed_backend` | 1 passed | 1 passed |
| Host leaf failure after initialization | `executor::native_substring_tests::cold_static_store_unrootable_operand_fails_after_initializer` | 1 passed | 1 passed |
| Managed access-violation leaf failure after initialization | `executor::native_substring_tests::cold_static_store_raises_access_violation_after_initializer` | 1 passed | 1 passed |
| Bounded exact-ObjectRef static slot round-trip and tracing | `executor::native_substring_tests::static_reference_field_round_trip_and_trace` | 1 passed | 1 passed |
| Initialized static fast paths | `executor::native_substring_tests::initialized_static_fields_complete_without_activation` | 1 passed | 1 passed |
| Current-owner recursive static fast paths | `executor::native_substring_tests::recursive_static_fields_complete_without_activation` | 1 passed | 1 passed |
| Forgotten access is terminal | `executor::native_substring_tests::native_activation_forgotten_access_is_terminal` | 1 passed | 1 passed |
| Unregistered pending is terminal | `executor::native_substring_tests::native_activation_unregistered_pending_is_terminal` | 1 passed | 1 passed |
| Changed caller components are rejected | `executor::native_substring_tests::native_activation_rejects_each_changed_caller_component` | 1 passed | 1 passed |
| Poll panic unwinds and releases roots | `executor::native_substring_tests::native_activation_poll_panic_unwinds_and_releases_roots` | 1 passed | 1 passed |
| Wrong-root-set reply is rejected | `executor::native_substring_tests::native_activation_rejects_reply_from_wrong_root_set` | 1 passed | 1 passed |
| Real typed callback resumes after grant quantum | `executor::native_substring_tests::real_typed_callbacks_resume_after_the_access_grant_quantum` | 1 passed | 1 passed |
| Real typed callback with leaked scope is rejected | `executor::native_substring_tests::real_typed_callback_leaked_scope_is_rejected_at_poll_boundary` | 1 passed | 1 passed |
| Real typed callback observes revoke-before-drop on abandonment | `executor::native_substring_tests::real_typed_callback_control_is_revoked_before_abandoned_future_drop` | 1 passed | 1 passed |
| Operation-produced thread-static byref through retirement and lease cleanup | `executor::native_substring_tests::operation_thread_static_byref_rejects_retired_owner_and_lease` | — | 1 passed |
| Exact registered family callback | `effects::tests::typed_family_requires_exact_registration` | 1 passed | 1 passed |
| Typed-family panic revokes access | `effects::tests::typed_family_panic_revokes_access` | 1 passed | 1 passed |
| Nested adapter entry is rejected | `effects::tests::nested_entry_rejected` | 1 passed | 1 passed |
| Panic resets entry and installation | `effects::tests::panic_resets_entry_and_installation` | 1 passed | 1 passed |
| Condition replies match effect and generation | `effects::tests::condition_replies_require_matching_effect_and_generation` | 1 passed | 1 passed |
| Initializer replies match effect and generation | `effects::tests::initializer_replies_require_matching_effect_and_generation` | 1 passed | 1 passed |
| Continuation polls share a turn grant budget | `effects::tests::continuation_polls_share_one_turn_grant_budget` | 1 passed | 1 passed |
| Frame-home descriptor preserves aliases and rejects retired home | `effects::tests::rooted_frame_home_descriptor_preserves_aliases_and_rejects_retired_home` | 1 passed | 1 passed |
| Heap-pointer descriptor retains its owner | `effects::tests::rooted_heap_pointer_descriptor_keeps_owner_alive` | 1 passed | 1 passed |

The new real typed callback tests use the production `AdapterFamily` and
`OperationEffects::access`: one crosses the real per-turn grant boundary, one
leaves `active_borrows` nonzero so the poll rejects the result, and one suspends
then proves activation cleanup disables the control before dropping the future.
The MT byref case obtains its `ManagedPtr` from the static-address operation,
checks its thread owner metadata, acquires a lease while that owner is live,
then observes static lookup/decode rejection after the owner closes and lease
rejection after the retired arena is collected and released. It never dereferences
the retired address.

The ObjectRef row is deliberately separate: it demonstrates pointer-preserving
transport only for exact `Scalar::ObjectRef` static slots, with tracing and
round-trip behavior. It does not expand strict-provenance support to other
pointer forms. In particular, the thread-static byte byref retirement test is an
owner/lease rejection check, not ObjectRef provenance evidence; the earlier
alignment-only no-provenance trace failure remains recorded as historical,
pre-pointer-atomic evidence.

The exact selectors above are the CI selectors registered in both applicable
configurations (the thread-static byref selector is MT-only) and required by
`scripts/tests/test_ci_cross_arena_manifest.py`. The manifest guard passed 4/4.
The pinned run did not use `-Zmiri-strict-provenance`; no strict-provenance
claim is made.

## Merge-candidate review

The matrix above is the retained descriptor-corrected run, not a new run of
all 53 invocations after the final source review. The review verified that all
39 ST and 58 MT CI entries in the native-bridge, vm-native, and static-alignment
shards resolve to tests listed by their respective binaries. The diagnostic
compile-fail guard passed all 13 negatives plus the positive control in each
lane; the added negative rejects equating the context borrow with the arena
brand, in addition to the existing backing-borrow equality check.

The focused Tree Borrows recheck of exact `ObjectRef` round-trip/tracing passed
in both lanes with reflection routed through the shared leaf. The subsequent
writable-base change did not alter that reference-slot path. Its separately
rerun aligned-storage selector passed in both lanes: it writes through the
snapshot in exclusively owned test storage, demonstrating that the snapshot
retains writable allocation provenance without relying on an unsynchronized
loan of the allocation descriptor. The selector does not authorize access to
an unmanaged address after the owner or synchronization is lost. Focused logs
are under ignored `target/miri-plan29-review/`.
