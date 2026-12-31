# Trace storage through its reference slots only

**Status:** In progress. Slices 1 and 2 implemented. [Measurements and Miri results](evidence/45-collector-raw-tracing.md).
**Outcome:** A collection reads the reference slots of objects, arrays, statics and frame homes, and forms no Rust
reference to any other byte of them. The Miri tests in [slice 2](#slices), in which another thread writes to a field beside a
reference during a trace, report a data race before the change and pass after it.

**Dependencies:** none. [Plan 44](44-native-call-threads.md) left this open in its slice 2.

## Problem before slice 2

Since plan 44 a thread in native code counts as stopped, and a collector traces its arena while the call runs. Native code
can write to a block at the same moment as the collector traces it. The collector uses only the reference slots of the block, but it reaches them
through a `&[u8]` over all of it. In Rust's memory model that is a read of the whole block, and a data race with the write.

These places form such a reference, from reading the code:

| Storage | Where | Extent of the reference |
|---|---|---|
| Fields of objects, boxed values and value types on the evaluation stack | `FieldStorage::trace` (`crates/dotnet-value/src/storage.rs`), through `raw_data_unsynchronized` | The whole payload, also if the layout has no references |
| Statics, thread statics and the pool placeholder | The same function, from `StaticStorageManager::trace` (`crates/dotnet-vm/src/statics.rs`) | All statics of one type |
| Arrays | `Vector::trace` (`crates/dotnet-value/src/object/types.rs`) | From each element to the end of the array. An array without references returns before it reads |
| Frame homes of locals and arguments | `FrameHomes::trace` (`crates/dotnet-vm-data/src/frame_homes.rs`) | The whole block, if it has a reference |

`GcDesc::trace`, `FieldLayoutManager::trace` and `LayoutManager::trace` (`crates/dotnet-value/src/layout.rs`) take the slice and cut it
into smaller ones, each reaching to the end of the block.

**How native code gets such an address.** `marshal_argument` (`crates/dotnet-pinvoke/src/call.rs`) passes the payload address of
an object argument and the target address of a `ref` argument. The target can be a field, an array element, a static or a frame home.
`ref_out_arguments_42` does this for `ref box.Whole` and `ref whole`. A `fixed` pointer arrives as a plain address, and
its object can belong to another thread.

**A native call does not have to be in progress.** A native library can keep the address of a pinned buffer and write to it from a
thread of its own after the call has returned. The VM does not know that thread, so no stop covers it. This also applies without
`multithreading`, where the collector runs between turns of the executor. It follows from the code; no program was tried.

**Reproduced under Miri.** With and without `multithreading`, a test placed an object reference at offset zero and
an `int` at offset eight. One thread wrote a byte of the integer while the other called `FieldStorage::trace`.
Miri reported a data race at offset eight between the trace's retag read and the non-atomic write.

The Miri test of plan 44,
`a_lent_arena_is_swept_while_native_code_writes_to_its_buffer` (`crates/dotnet-vm/src/lent_arena_tests.rs`), misses the race because its buffer
is a `byte[]`. `Vector::trace` returns at `is_or_contains_refs` for that element type and never touches the storage. An object
with one `int` field would have been enough, since `FieldStorage::trace` forms the slice before it looks at the layout.

### What was checked and is not affected

- **Strings.** `HeapStorage::trace` skips `Str`.
- **`localloc` blocks.** `FrameAllocations` is untyped memory and is not traced.
- **Buffers of the call.** The executor owns `NativeCall` while the function runs. `CopiedRef::copy` is a `Vec<u8>`, which has
  `NEEDS_TRACE = false` in `gc-arena` 0.7, so the elements are not visited.
- **Finalization, weak handles and dependent handles.** `finalize_check`, `take_registrations`, `clear_dead` and
  `activate_dependents` read colours, owner IDs and `finalizer_suppressed`. These are in `ObjectInner` and `Object`, which are
  allocated apart from the payload. `finalize_arena` borrows them mutably and does not touch the payload.
- **Cross-arena roots.** `HeapManager::trace` and `ObjectRef::trace` pass handles on. The payload is read later by the
  functions in the table, on the owner's arena.
- **Sweeping.** It frees payloads of unreachable objects without reading them. The arguments of a call are pinned.

### Locks and cells between the collector and the bytes

`ThreadSafeLock` (a `parking_lot::RwLock`, or `gc_arena::lock::RefLock` without `multithreading`) guards `ObjectInner`. Its
`trace` takes a read lock. `FieldStorage` has a second lock around the descriptor of its buffer, which
`raw_data_unsynchronized` skips. The payload is a separate `Vec<u8>` or `RawBlock` allocation. The `UnsafeCell` in either lock covers the
descriptor and does not extend to the payload, so `&[u8]` promises that the bytes do not change.

Before plan 44 a native call held a read lock on each object argument and ran inside the arena mutation, so no
collection could overlap it. Now the locks are free, and native code never took them anyway. A lock cannot solve this.

### Who can write to a reference slot

- **Managed code, including `Unsafe`:** nobody during a trace. `request_stop_the_world` waits until each registered thread is parked, retired
  or has lent its arena. Threads park only at safe points, and `cpblk` and `initblk` have none. A thread whose native call returns waits in
  `OwnThread::leave` until the collector is done.
- **Native code, by the marshaller's rules:** possible. `marshal_argument` has no check that a type is blittable. A `StringBuilder`, an
  `object[]` or a class with reference fields is passed as the address of its payload, and `ref string` as the address of the
  reference. `dotnet` converts or refuses these. A by-value structure is copied, so its slots are out of reach.
- **Native code, by layout:** a valid layout has no byte that is both. The layout factory refuses an explicit layout in which a
  reference overlaps another field, apart from `MethodTable` types in `System.Runtime.CompilerServices`, where it logs a warning.

The comment in `FieldStorage::trace` says that native code does not write to references. That is an assumption that nothing enforces. If it
is broken, the slot holds a forged pointer, and the next trace fails whether the write overlapped it or not
([decision 1](#decisions-for-the-maintainer)).

## Scope

In: the four functions in the table and the layout functions they call, in both feature configurations, with their tests, the trace
benchmarks, and the removal of an uncalled second traversal ([slice 1](#slices)).

Out:

- **[Shared raw-memory access](README.md#memory-safety-and-soundness) (R09/R12).** It is about competing accesses to the same
  bytes. The collector shares no byte with a writer once it reads only slots, so it needs no protocol, no atomics and no lock.
- **Managed accesses that race with native code.** `FieldStorage::with_data`, `with_data_mut` and `get_field_local` also form a reference to
  the whole payload, so a managed thread that reads one field races with native code that writes another. The collector is
  not involved, and the fix belongs with the access protocol above ([decision 2](#decisions-for-the-maintainer)).
- **Safe byte writes into reference slots.** `Vector::get_mut` and `with_data_mut` let safe Rust code forge a reference. The trace relies on valid
  slots before and after this plan.
- **The atomic path that drops provenance.** `set_field_atomic` stores a reference as an integer, and a trace of that slot is undefined
  behaviour with any reader. `stsfld` of a reference goes through `store_static_object_ref_pointer`, which keeps it.
- **Bulk-operation barriers and count width (R10/R11).** They concern which references the collector learns of, and not how it
  reads a slot.
- **Native code that writes to reference slots**, and conversion of arguments that are not blittable. This is "Native call boundary"
  in the [README](README.md#native-calls).

## Design

### One type for a traced block

`dotnet-value` gets a type for "the bytes a layout describes", which the layout functions take in place of `&[u8]`:

```rust
/// A block that a layout describes, for tracing. Native code may be writing to it, so this is no
/// reference to its bytes. Only `slot` makes one, and only to a reference slot.
#[derive(Clone, Copy)]
pub struct TracedBlock<'a> {
    base: *const u8,
    len: usize,
    _owner: PhantomData<&'a ()>,
}

impl<'a> TracedBlock<'a> {
    /// # Safety
    /// `base` is valid for `len` initialized bytes during `'a`. No one writes to the reference
    /// slots of the block's layout during `'a`.
    pub unsafe fn new(base: *const u8, len: usize) -> Self;
    /// The block from `offset` on, for an element or a nested value.
    fn at_offset(self, offset: usize) -> Self;
    /// # Safety
    /// The block's layout has a reference of `N` bytes at `offset`.
    unsafe fn slot<const N: usize>(self, offset: usize) -> Option<&'a [u8; N]>;
}
```

`N` is `ObjectRef::SIZE` (8) or `ManagedPtr::SIZE` (24). `slot` checks the range and forms a reference to exactly those bytes. The existing decoders,
`ObjectRef::read_unchecked` and `ManagedPtr::read_metadata_unchecked`, take that slice unchanged, so there is no second decoder.
All three words of a managed pointer belong to the slot.

The callers:

- `FieldStorage::trace` gets base and length from `FieldBytes::block`, which reads the descriptor only. `raw_data_unsynchronized`
  has no other caller left after slice 1 and is removed.
- `Vector::trace` uses `self.storage.as_ptr()` and `len()`. The branch for `object[]` and the one for composite elements stay.
- `FrameHomes::trace` uses `RawBlock::base` and `payload_len`. `needs_trace` stays.
- The diagnostic output of `DOTNET_TRACE_GC_PTR_READ` prints the word from the slot.

How slots are found does not change: the `GcDesc` bitmap and `unaligned_offsets` for object references, `visit_managed_ptrs`
for managed pointers, and the element layout for arrays. Today `GcDesc::trace` and `FieldLayoutManager::trace` skip a slot past the end of the block, and the
array paths panic. Both keep doing that.

### Provenance

The repository cannot use strict provenance; Miri runs Tree Borrows ([R13](../pointer-provenance/INVENTORY.md#finding-to-work-map)).
The design converts no pointer to an integer:

- The base comes from the `Vec` or `RawBlock` that owns the allocation. `slot` derives its address with `wrapping_add` after checking the range. Native code gets an address
  derived from the same base (`raw_data_ptr`, `observe_data_base_for_pointer`, `RawBlock::ptr_at`).
- `try_read_unchecked` loads the slot as a `*mut u8`, so the stored reference keeps its provenance. `map_addr` removes the owner tag as today.
- The load is a plain one. No one writes to the slot, and an atomic load would not help against native code that does, because its write is plain.

### Soundness argument

`F1.StwParked` excludes managed writers. The new part is about native code, and it gets a row of its own in
`docs/INVARIANT_REGISTRY.md`, `F11.NativeWritesNoReferences`: native code does not write to a reference slot of a block that the
collector traces. Its enforcement column says "nothing — assumed" and names the arguments listed above. The `SAFETY` comments of the
three `TracedBlock::new` calls cite it. The sentence about the known gap leaves `F1.StwParked`.

### Cost

Tracing is hot. Per slot, the design replaces a slice operation with its length check by an addition with a length check, and the
decoder checks the length of an array whose size is a constant. An object without references no longer forms a slice. I expect no
measurable change. This is an inference from the code.

`runtime_primitives/vector_trace_i32` cannot show a change, because it traces an array without references. Slice 1 adds benchmarks that can.
The gate is wall time of interleaved builds. Instruction counts may explain a difference and do not decide.

### Alternatives

- **`UnsafeCell<u8>` as the element type of all storage.** A shared reference to such bytes makes no promise about them. It changes every accessor of
  `FieldStorage` and `Vector`, and the slots would still need the same reads. It may suit the access protocol of the next entry.
- **Copy the block and trace the copy.** The copy is the same racy read.
- **Hold the object locks during a native call again.** That restores the hangs plan 44 removed, and covers neither statics, frame homes nor
  native threads.
- **Skip objects that a native call uses.** Their references would be lost, and nothing records which objects a `fixed` pointer leads to.

## Slices

Each slice runs clippy with `-D warnings` and nextest in both configurations, `scripts/check_doc_drift.sh` and
`scripts/check_provenance_lints.sh`.

1. **Remove the second traversal, and add the benchmarks.** `resurrect` on `FieldStorage`, `Vector`, `Object`, `ValueType`, `HeapStorage`,
   `ObjectRef`, `ManagedPtr`, `PointerOrigin`, `StackValue` and the layout types walks the same storage through the same slices. Only these
   methods call each other: `finalize_check` uses `Gc::resurrect`, and `gc-arena` traces the object. They go, with
   `validate_resurrection_invariants`. `runtime_primitives` gets three benchmarks, so that slice 2 has a baseline: an `object[]`,
   an array of structures with a reference and an `int`, and an object with both. No test can fail before this slice, because it removes uncalled code.
   The existing finalizer and weak-handle fixtures cover the path in use.
2. **Trace through `TracedBlock`.** All of the design, for the three callers at once, because they share `FieldLayoutManager::trace`.
   These tests fail under Miri before the change. Run each against the old code first and record the report:
   - In `dotnet-value`, for `FieldStorage` with a reference beside an `int`, with an unaligned reference, with a managed pointer beside an `int`,
     and with no reference, and for a `Vector` of structures. A second thread writes to the `int` through the raw address while the first traces, with no
     synchronization between them. Each test counts the traced references, so a skipped slot fails too. The `miri-value` job runs them with default features. A new step with a
     `--require` count runs them without `multithreading`.
   - In `dotnet-vm-data`, the same for `FrameHomes::trace`. The step "Miri temporary homes" in `ci.yml` then requires 3 passed tests, up from 2.
   - In `dotnet-vm`, `a_lent_arena_is_swept_while_native_code_writes_to_its_buffer` also writes to an `int` beside a reference, in an
     object and in an array element, and checks that both targets survive. It is already the `lent-arena` row of
     `miri-cross-arena`, so the manifest does not change.

   Statics have no test of their own, because they are `FieldStorage`. No fixture is added: what a program sees does not change, so it would pass before the slice.

   The same commit updates `docs/INVARIANT_REGISTRY.md`, the paragraph on the gap in `docs/THREADING_AND_SYNCHRONIZATION.md` ("Collections"), and "Access" under
   frame-owned homes in `docs/GC_AND_MEMORY_SAFETY.md`, which mentions the shared view. It adds a pointer to this plan at the limit in plan 44.
3. **Measure and close.** Compare the end of slice 2 with the end of slice 1 and record the tables in `evidence/45-collector-raw-tracing.md`:
   - the four `runtime_primitives/*_trace_*` benchmarks in both configurations, `bench-fat`, builds alternating;
   - whole processes in at least 20 interleaved pairs with a second copy of the old build as control, as in
     [plan 44](evidence/44-native-call-threads.md#wall-time): `AllocationPressure`, `AllocationThroughput`, `CrossArenaGcPressure`,
     `ConditionalWeakTableOps`, `LinqPipelineBenchmark` and `EfInMemory`.

   Then remove the entry from the README. The benchmarks also run before slice 2 is committed; this slice adds the whole programs.

2 needs 1. 3 needs 2.

## Done when

- `FieldStorage::trace`, `Vector::trace`, `FrameHomes::trace` and the layout functions form references only in `TracedBlock::slot`.
- The Miri tests of slice 2 pass in CI, and the evidence file has the race that each reported on the old code.
- No program of slice 3 is slower than the old build by more than the two copies of the old build differ, or the cause is known and accepted.
- No document calls this a known gap. The registry names the assumption about native writes.

## Ask the maintainer only if

- a trace benchmark is more than 5% slower with disjoint confidence intervals, and the cause is not a mistake in the change;
- a test of slice 2 passes under Miri on the old code, because the analysis above is then wrong;
- the trace needs a byte outside the reference slots for a layout that is not covered here.

## Decisions for the maintainer

1. **What to do about native code that writes to a reference slot.**
   - *Record the assumption* in the registry and leave the marshaller alone. An invalid write still corrupts the heap, as today.
   - *Refuse such arguments* before the call: an object or array with references, and a `ref` to a type with references. This closes the
     cases that a signature shows. It cannot see `fixed` pointers, and a program that passes a `StringBuilder` or `ref string` gets an exception
     where native code now gets an unusable address. The right behaviour on `dotnet` is often a conversion, so the check would later be replaced.

   What could change the choice: a real program that corrupts its heap this way would justify the check now. Recommended: record the
   assumption, and handle the arguments with "Native call boundary".

   **Decided 2026-12-31:** record the assumption.
2. **Whether to narrow the managed accessors in the same plan.** `with_data` and `get_field_local` have the same defect against native code.
   - *Leave them* to "Shared raw-memory access". The data race between managed and native code stays in Rust's model until then.
   - *Narrow the field accessors here.* It removes the race for accesses to different fields. Accesses to the same field still need the protocol, which
     would touch the same functions again, on the hot path of every field access.

   What could change the choice: if the protocol is not going to be planned soon, narrowing is a cheap partial fix. Recommended: leave them.

   **Decided 2026-12-31:** leave them to "Shared raw-memory access".

## Not determined

- Whether the compiler makes any use of the promise today, so whether the race can have an effect.
- Whether a library in use writes to a pinned buffer from its own thread while the VM collects.
