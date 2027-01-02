# Shared raw-memory access

**Status:** In progress. Slice 1 is implemented with the gaps listed under
[Slices](#slices). The [lock policy](#choose-the-lock-policy)
is B, chosen by measurement; slices 2 to 5 are not started. The design was revised after two reviews.

**Outcome:** Within one VM, two guest threads that access the same field, array element,
static or address-taken local, one through a managed byref and one through its address
from `conv.u`, pass under Miri with Tree Borrows for each storage kind. The three
library [reproductions](evidence/46-shared-memory-access.md) report two data races
before slice 1 and none after it.

**Dependencies:** none. [Plan 45](45-collector-raw-tracing.md), whose field accessors
slice 1 edits, is complete.

## Problem

There are two independent requirements. Borrow only the bytes the operation needs.
Synchronize conflicting accesses even when the two callers know different things about
the storage.

Three Tree Borrows tests against
[`RawMemoryAccess`](../../crates/dotnet-runtime-memory/src/access.rs) show both. An
object holds eight aligned, zeroed bytes. A second thread writes through the allocation
pointer obtained before it started. The test thread reads through the object unless
otherwise indicated. The tests, command and Miri output are in the
[evidence file](evidence/46-shared-memory-access.md); they ran on `e95c5e66`.

| Test | Reader | Writer | Observation |
|---|---|---|---|
| `plan46_read_bytes_during_adjacent_native_write` | `read_bytes` on bytes 0 through 3 | Plain write to byte 4 | Data race between the write and a retag read of the whole payload (`FieldBytes::payload` under `FieldStorage::with_data`), with and without `multithreading`. |
| `plan46_owner_atomic_load_during_atomic_store` | `load_atomic` with acquire on the first four bytes | Atomic four-byte store with release to the same word | Data race between the atomic store and the same retag read. Ran with `multithreading`. |
| `plan46_ptr_atomic_load_during_atomic_store` | The same load through `load_atomic_ptr` | The same store | Passed. Ran with `multithreading`. |

These are library observations. They isolate the borrow made by the owner path. The VM
still needs an end-to-end test through `conv.u`. After conversion, the address can name
the same word without carrying its owner's lock. Owner paths order themselves today:
loads take the descriptor read guard and stores take the write guard
(`load_atomic` and `store_atomic` in `access.rs`). The raw address takes neither.

Defects in the same code, found by reading. All are fixed in slice 1 and none needs a
lock:

- **`Interlocked.Add` panicked on overflow (fixed).**
  [`interlocked.rs`](../../crates/dotnet-intrinsics-threading/src/interlocked.rs)
  computed `prev + value` for both widths, and the release profile sets
  `overflow-checks = true`. A guest add that wraps, which is defined behavior, stopped
  the VM with "attempt to add with overflow".
- **Seven unchecked ranges.** In
  [the VM implementation](../../crates/dotnet-vm/src/stack/raw_memory_ops_impl/mod.rs),
  the `Static` arms of `load_atomic` and `store_atomic` and the `Transient` arms of
  `compare_exchange_atomic`, `exchange_atomic`, `exchange_add_atomic`, `load_atomic` and
  `store_atomic` add the byref's offset to the storage base with `ptr::add` and never
  compare offset and width with the storage length.
- **Writes through a shared slice.** The `Transient` arms of the three exchange
  operations take `with_data`, then write through `data.as_ptr().cast_mut()` under the
  descriptor read guard. Tree Borrows rejects that whatever the range, and two holders
  of the read guard do not exclude each other.
- **`volatile.` is dropped by eight instructions.** `ldfld` and `stfld`
  ([`fields.rs`](../../crates/dotnet-vm/src/instructions/objects/fields.rs)) bind the
  prefix, compute an ordering and discard it. `ldind`, `stind`, `ldobj`, `stobj`,
  `cpblk` and `initblk` do not bind it. The static handlers pass sequential consistency,
  while `Volatile.Read` and `Volatile.Write` use acquire and release.

## Scope

Cover VM accesses to published storage: object and boxed fields, arrays, statics and
frame homes, including foreign arenas, reflection, spans, block operations and live
unmanaged aliases. Include the VM's own reads and copy-backs at the native boundary.
Apply the range rules in both builds. A local arena ID or a thread-static origin alone
cannot establish that storage is private.

**Published and private storage are different things.** Storage is published once it
is reachable from a `Gc`, a static or a frame home. A struct value on the evaluation
stack, a value under construction and a snapshot copied out of published storage are
private: `StackValue::ValueType(Box<Object>)` shares the `FieldStorage` representation
with heap objects, but no address for it exists. `conv` rejects `Transient` pointers,
and `local_address` and `argument_address` fail without a home. Private values keep
today's API, including `Clone` and `PartialEq`, and take no lock.

**Frame homes and `localloc` are in scope.** `conv.u` and `Unsafe.AsPointer` turn a
[frame-home byref](../GC_AND_MEMORY_SAFETY.md#frame-owned-homes) into an address another
guest thread can use. That includes the constructor receiver homes in
[`call_ops_impl.rs`](../../crates/dotnet-vm/src/stack/call_ops_impl.rs), since a
constructor can take the address of `this`. A `localloc` block is only ever reached
through an `Unmanaged` address and is covered by that path.

Not covered, with the reason:

- **The [native boundary](README.md#native-calls) and
  [collector contract](../GC_AND_MEMORY_SAFETY.md#tracing-reference-slots).** Native
  code cannot take a VM lock. A native thread that uses an atomic operation of the same
  width on an aligned word is ordered with the VM in the `multithreading` build, because
  the VM uses one too. Any other concurrent native access to bytes the VM is accessing
  remains the native caller's obligation, as does every concurrent access in the
  single-threaded build, where the VM's scalar accesses are plain. The collector keeps
  its stop-the-world rules and takes no transfer lock.
- **Byte writes into reference slots.** `Vector::get_mut`, `with_data_mut`, `initblk`
  with a nonzero byte and the P/Invoke copy-back can write arbitrary bytes over a
  traced slot. That is a type-safety defect that no lock repairs, and it has its own
  [README entry](README.md#memory-safety-and-soundness). This plan keeps the validation
  `cpblk` has today and adds none.
- **String payloads.** `CLRString` lends `&[u16]` through `Deref`. CoreLib fills a new
  string through a `char*` before another thread can reach it. A guest that mutates a
  shared string through a pointer while another thread reads it is a host data race
  after this plan too.
- **What an address does not carry.** An address supplies neither a GC root nor a
  layout. Its caller still owes lifetime, bounds, valid encodings and any owner barrier
  (F10.RawMemoryAccessValid).
- **The [bulk follow-ups](README.md#memory-safety-and-soundness)** for count conversion
  and foreign-arena collection (R10/R11), and the rest of R12 (sync-block race,
  `refanytype` lifetime).

## Design

### Published storage is copied, never lent

Every operation on published storage is a copy between the storage and private memory,
or one atomic instruction. It takes a checked range and returns a value, fills a
caller-owned buffer, or returns the result of the atomic operation. It takes no closure
and returns no reference. Inside, it derives a raw pointer from the allocation pointer
and never forms `&[u8]` or `&mut [u8]` over published payload. This removes the retag
in the reproductions, the question of how long a lent slice outlives its guard, and
the case of one guard authorizing a shared and a mutable view of the same bytes.

| Responsibility | Where it belongs | What crosses the boundary |
|---|---|---|
| Retain and resolve | Existing `PointerOrigin`, `RetainedPtr` and `VesContext` | Owner or address, offset and requested width. Re-resolve on each poll. |
| Check storage | `MemoryOwner`, `FieldStorage` and `HeapStorage` | An opaque checked range, valid only while its storage is stable. Only transfer operations accept it. |
| Transfer bytes | `RawMemoryAccess` and the published views below | A value, a caller-owned copy, or the result of an atomic operation. |

**Published views.** The closure accessors on `ObjectRef` and `ObjectPtr` (`as_object`,
`as_vector`, `as_object_mut`, `as_vector_mut`, `with_data`, `with_data_mut`) and the
static and frame-home accessors hand out `&Object`, `&mut Vector` or a byte slice over
published storage today. Replace what they hand out with a view that gives metadata
(type, layout, length) freely and payload only through copy operations that take the
[guard](#the-guard). `&mut` gives no exemption: `as_object_mut` and `as_vector_mut`
take only the object lock, which a `conv.u` alias ignores. To work on a whole value,
call `snapshot`, which copies it out under the guard and returns a private `Object`.
Construction keeps the private API until the value is placed in a `Gc`.

**Decode on private bytes.** Encoding and decoding run on live bytes today, and some of
that work takes locks or resolves types. Each of these copies first, then decodes
outside the guard:

- `ManagedPtr::write` and the matching read, which insert into and look up the
  process-wide `static_registry()`
  ([`serde.rs`](../../crates/dotnet-value/src/pointer/serde.rs)). A 24-byte private
  buffer holds a managed pointer.
- `read_cts_value` inside payload borrows: `boxing.rs`,
  `dotnet-intrinsics-reflection` (`fields.rs`, `methods.rs`) and
  `dotnet-pinvoke/src/native_call.rs`.
- `write_heap_value_with_barrier`, which records and may flush inside the write
  closure, and `publish_bulk_copy`, which re-reads the destination after the copy.
  Both use the values captured during the transfer.
- Span helpers and string constructors that run caller closures over payload
  (`dotnet-intrinsics-span/src/helpers.rs`, `dotnet-intrinsics-string/src/constructors.rs`),
  and `Object`'s `Debug`.

**Ranges.** Use the existing origin enum once per operation. Factor the repeated static,
transient and heap range checks out of the VM implementation into one function and use
it in the seven unchecked arms. Compute the end with checked addition against the
logical length. Preserve the original offset, width and length for errors. Keep the
frame-home serial check and the special byref width. Change `copy_retained_block` to
take the retained operands and progress alone; it currently also accepts two
independently supplied addresses. Use the same convention for fills.

**Address-returning functions are outside the compiler's proof.** `retained_range`,
`raw_data_ptr`, `observe_data_base_for_pointer`, `observe_data_block_for_pointer`,
`frame_home_window`, `ManagedPtr::observe_address` and `try_observe_address` return an
address without lending bytes, so no signature change reports their callers. These
sites transfer through such an address today and are the checklist for slices 2 and 3:

| Site | Operation | Slice |
|---|---|---|
| `dotnet-vm/src/stack/stack_ops_impl.rs` `load_home`, `store_home` | Scalar and struct home access | 2 |
| `dotnet-vm/src/stack/call_ops_impl.rs` constructor receiver | Copy into and out of the receiver home | 2 |
| `ManagedPtr::with_data` family (`dotnet-value/src/pointer/mod.rs`) | Slices built from cached addresses | 2 |
| `dotnet-vm/src/instructions/memory.rs` `initblk` | `retained_range`, then `ptr::write_bytes` | 3 |
| `dotnet-vm/src/stack/native_effects.rs` `bulk_fill_chunk` | `dotnet_simd::fill_raw` | 3 |
| `dotnet-intrinsics-unsafe` `fill_one_chunk` and its callers | Chunked fill | 3 |
| `dotnet-pinvoke/src/call_types.rs` `CopiedRef::write_back` | One write per run of changed bytes | 3 |

Make `retained_range` return the opaque checked range so that a new caller cannot
write through it directly.

### The guard

A `TransferGuard<'_>` stands for "this thread may transfer bytes of published storage
now", as `GcReadyToken` and `GcScopeGuard` stand for their conditions. Define it and
`TransferLock` in `dotnet_utils::sync`, the lowest crate that `dotnet-value` and
`dotnet-runtime-memory` share. Every transfer operation takes `&TransferGuard`. The
guard is neither `Send` nor `Clone`. In the single-threaded build it is zero-sized.

As built in slice 2, `VesContext` does not construct the guard. It hands a
`TransferPermit`, a `Copy` reference to the VM's lock, to `RawMemoryAccess` and the
field accessors, and the function that moves the bytes acquires the guard as a
temporary of that one statement (`permit.acquire(exposure)`). The first design had the
context acquire the guard and pass it down, which held the mutex across the bounds
checks and the decode; the [measurement](#choose-the-lock-policy) showed that costs
+97% with four workers. `StackValue::load` and `store` take the acquisition as a
closure for the same reason. `TransferGuard::private()` is the guard for storage no
other thread can reach: an evaluation-stack value, a value under construction, a copy.

The type proves that some guard was taken, not that it belongs to this VM or covers
this storage; that stays the caller's obligation. A process has one VM and one lock, so
slice 2 adds no check of the lock's identity.

What acquiring the guard does is the [lock policy](#choose-the-lock-policy). Under
either policy:

- **Order.** Acquire object and descriptor guards first, then the transfer guard. For
  two operands, detect a common owner and take its guard once; otherwise take the two
  owners' guards in address order. Add a `MemoryTransfer` level to
  `define_lock_order_dag!` and a row in the
  [canonical lock order](../THREADING_AND_SYNCHRONIZATION.md#canonical-lock-order-multithreading).
  The level is documentation: omitting its outgoing edges does not stop an unqualified
  `.lock()` on another level, and `ThreadSafeLock` and the descriptor lock are not DAG
  levels. Enforce the leaf property with a debug-build thread-local flag, set while a
  transfer guard is held and asserted clear in `OrderedMutex::lock`, `OrderedRwLock`,
  `ThreadSafeLock::borrow` and `borrow_mut`, lease acquisition and
  `check_gc_safe_point`. The same flag reports a second acquisition. It found one
  ordering bug during slice 2: a scalar store decoded its operand after taking the
  guard, and the error for a mismatched operand formats the value, which reads the
  object it points to.
- **Nothing else runs under it.** Transfer operations take no closure and call nothing
  outside `dotnet-utils`, so no lookup, lease, VM callback, tracing, allocation,
  safepoint or native call can occur while the guard is held.

Each operation has three steps:

1. Retain roots and leases, resolve metadata, validate layouts and prepare private
   input and result buffers. Enter the existing GC exclusion scope. Acquire owner
   guards.
2. Acquire the transfer guard once. Transfer, and capture any reference slots the
   transfer changed.
3. Release it. Decode results. Run the owner barrier and cross-arena recording with
   the captured values, inside the GC exclusion scope, which keeps
   `check_gc_safe_point` false so that no collection starts between the write and the
   record. A failed compare-exchange publishes nothing.

Keep [copy direction and progress](../GC_AND_MEMORY_SAFETY.md#how-references-are-recorded).
A move into traced slots finishes in one poll under one acquisition, as today. A copy
or fill of reference-free bytes acquires once per chunk, so other threads' transfers
interleave with it; block operations have no whole-block atomicity to preserve. `cpblk`
currently passes an unlimited chunk and never polls
([`memory.rs`](../../crates/dotnet-vm/src/instructions/memory.rs)); give it the chunk
size the other bulk paths use. A P/Invoke copy-back holds one guard across all its runs,
so another thread cannot observe a word of which only some bytes were written back.

### Choose the lock policy

Two policies fit behind the guard. Both give every pair of conflicting transfers a
common lock.

- **A. Always.** One mutex in `SharedGlobalState`. Every transfer on published storage
  takes it. Simple to state and to check. Every field, element, static and homed-local
  access pays one more uncontended lock and unlock, and unrelated transfers on
  different threads contend. Today a heap `ldfld` takes three uncontended read locks,
  and a homed local takes none.
- **B. Exposed storage only.** The same mutex, plus a sticky `exposed` flag on each
  object, static block and home block. The flag is set, under the owner's write guard,
  when the VM issues an address for that storage. An owner-path access to unexposed
  storage relies on the owner's guards, which already order owner paths, and acquires a
  guard that takes no mutex. An access to exposed storage, and every access through an
  `Unmanaged` address, takes the mutex. Unexposed storage pays one flag read. The cost
  is an audit: every way an address leaves must set the flag (`observe_address` and
  `try_observe_address`, `raw_data_ptr`, pinned handles, marshalled arguments, spans
  over pointers), and `observe_address` is also used for comparisons that expose
  nothing. CoreLib's `fixed` blocks will expose many arrays and strings. A frame home's
  flag needs no synchronization: only the owning thread can hold the byref that
  `conv.u` consumes.

Decide by measurement before slice 2, with throwaway code that is not committed.
Insert the mutex in `read_unaligned`, `write_unaligned`, `load_home`, `store_home` and
the static leaf for A; add the flag check for B with a flag set only by `conv.u`.
Compare both with the unmodified build and a repeat baseline, using the
[benchmark workflow](../BENCHMARK_WORKFLOW.md) and interleaved wall time, on
`heap_access`, `static_fields`, `memory`, `unsafe_buffer`, `linq_pipeline` and
`ef_inmemory`, a loop over an address-taken local, and one, two and four workers
writing independent arrays. `threading`'s event handoff sleeps between handoffs and
cannot show contention. Record the numbers in the evidence file.

The budget is a 20% slowdown in interleaved wall time on each of those workloads in the
`multithreading` build (maintainer, 2026-12-31). If A is within it, take A. If only B
is, take B and add its escape audit to slice 2. If neither is,
[ask](#ask-the-maintainer-only-if).

**Measured 2027-01-01: policy B**
([numbers](evidence/46-shared-memory-access.md#lock-policy-measurement)). B is within
2.2% on every listed workload. A is within 5.4% on one thread and +19.3% to +20.3% with
four workers on independent arrays when the mutex is held around the byte transfer
only, and +97% when it is also held across the bounds checks and the decode. Two
consequences for slice 2:

- Hold the mutex for the byte transfer and nothing else. Check bounds before taking it
  and decode after releasing it.
- Four threads writing storage that has been exposed pay A's cost under B, about 21%
  with the narrow hold. The flag is sticky, so the escape audit should separate
  addresses that leave the VM's control from `fixed` blocks in CoreLib whose pointer
  provably does not outlive the block.

**Escape rule, as audited in slice 2.** An address is issued when the VM turns a
managed pointer into an integer or hands it to native code. `RawMemoryOps::expose_origin`
sets the flag of the pointer's storage, and these sites call it:

- `conv.*` on a managed pointer, and `Unsafe.AsPointer` and the other intrinsics that
  return a pointer as an integer (`issue_address`);
- a store of a managed pointer into an integer or pointer-typed location: a static
  `T*`, a homed local, a field or element;
- `box` of a managed pointer as a native integer, and the other conversions to a CTS
  value (`new_cts_value`, `new_value_type` and `box_value` in `context_ops.rs`);
- `sub` and `Unsafe.ByteOffset` on pointers into different storage, whose result is a
  difference of two addresses. Two pointers into one block subtract offsets and expose
  nothing;
- P/Invoke arguments passed as a managed pointer or an object reference. No
  `AddrOfPinnedObject` intrinsic exists; CoreLib's pinning paths reach the address
  through `conv` on a byref.

A comparison reads an address and issues none, so it does not expose: a program that
guesses an integer and casts it has no address the VM issued. Arithmetic on an object
reference is left as it is. A frame home's flag is set and read only by the thread that
owns the frame, because no other thread can resolve its serial.

Three sites the first audit left open were read on 2027-01-01:

- **The byref to `RawArrayData.Length`** has the array as its `Heap` origin and an offset
  relative to the payload. The length lies outside the payload, so every transfer through
  the byref fails the bounds check, and `conv` sets the array's flag before it forms the
  address. In practice the byref is not created: the offset did not fit the 32-bit
  displacement in any of three runs, and `ManagedPtr::new` panicked. That is a functional
  gap, not an ordering one, and is not fixed here. `ldfld` of `RawArrayData.Data` read the
  first byte of the array without the guard; it now goes through `read_bytes_as`.
- **`offset_ptr`** returned the address inside a typed reference without setting the flag.
  It now accepts only a native integer or an unmanaged pointer besides a managed pointer,
  and so does `Unsafe.As<TFrom, TTo>`, which had the same arm. Invalid IL is needed to
  reach either with a typed reference.
- **`Unmanaged` origins.** Every `Unmanaged` arm of `RawMemoryOps` and every unowned
  branch of `RawMemoryAccess` acquires the guard as exposed, which is the default of
  `RawMemoryAccess::with_kind`. `StackValue::load` and `store` leave the guard to the
  caller and have no caller outside tests. The places that build an `Unmanaged` pointer
  were read: each takes a value that is already an integer or unmanaged pointer, a null,
  an address native code returned, or assembly data. `box` and `new_value_type` turned a
  managed pointer into an integer without setting the flag; both now set it.

This was a reading of the source, found by searching for the constructors and for address
conversions. Nothing in the type system stops a new one from omitting the flag.

### Preserve guest semantics

- ECMA-335 I.12.6.6 requires atomic access to properly aligned locations up to a
  native word when writes have the same width. In the `multithreading` build every
  aligned transfer of 1, 2, 4 or 8 bytes is one atomic instruction of that width:
  relaxed for a plain access, acquire or release for a volatile one, and
  pointer-typed for references. That applies to `ldobj`, `stobj` and frame homes as
  well as fields. Keep `PointerAtomicOp`, the existing Interlocked ordering and
  alignment errors, and the fallback copy for unaligned accesses.
- Carry `volatile.` from dispatch to the transfer for all eight instructions
  (III.2.6). Pass it as a named two-valued access kind, not as an `Ordering` each
  handler picks. One function maps it: a volatile read acquires, a volatile write
  releases, `cpblk` does both and `initblk` releases (I.12.6.7). This replaces the
  sequential consistency the static handlers pass and matches `Volatile.Read` and
  `Volatile.Write`. I.12.6.7 does not require a total order of volatile writes. Under
  policy A guest programs cannot observe the change. Under policy B, or any later lock
  keyed by address, two threads that each write one volatile location and read the
  other can both read the old value, as the specification allows.
- `unaligned.` (III.2.5) needs no dispatch. The transfer checks the alignment of the
  actual address and takes the fallback, with or without the prefix.

## Slices

1. **Fix what needs no lock.** Each item is its own commit.
   - Done: `wrapping_add` for the `Interlocked.Add` result at both widths, with the
     fixture `threading/interlocked_add_wraps_42.cs`.
   - Done: the reproductions are regressions, four with `multithreading` and two
     without, and the blocking `miri-runtime-memory` job runs them in both
     configurations. The tests build their object with `FieldStorage::new_aligned`,
     because [instance storage is not aligned](README.md#memory-safety-and-soundness)
     and an atomic test on it fails or takes the fallback under Miri.
   - Done: the owned operations of `RawMemoryAccess` and the indirect static and
     transient operations pass the allocation pointer and length to the transfer
     (`with_data_block`) and form no slice over the payload. Miri covers adjacent
     native writes for a field and an array. Open: no Miri test drives the static
     arm from two threads, and none forms the address through
     `MemoryMarshal.GetArrayDataReference`.
   - Done: the static and transient arms go through `checked_slot`, with regressions
     for an offset past the storage for the five atomic operations on both origins.
     Those tests pass under Miri but no CI job runs them there.
   - Done: `ldfld`, `stfld`, `ldind`, `stind`, `ldobj` and `stobj` bind `volatile.`
     and pass `AccessKind` to the transfer; the static pair maps it through the same
     two functions. Aligned 1, 2, 4 and 8 byte transfers are atomic instructions in
     the `multithreading` build, pointer-typed at reference slots and for
     pointer-sized byte ranges. `volatile_dispatch_tests` asserts the kind that
     reaches the transfer for the eight instructions, with and without the prefix.
     `cpblk` and `initblk` still ignore the prefix; bind them with the block
     transfers in slice 3. Open: a pointer-sized `ldobj` or `stobj` of a struct with
     two 4-byte fields is one 8-byte atomic access, which can overlap a 4-byte atomic
     `stfld` from another thread through an unowned pointer. Rust leaves racing
     atomic accesses of different sizes undefined. Closed by slice 2: an unowned
     pointer exists only for exposed storage, whose transfers all take the mutex, and
     the `wider_alias` tests run a 4-byte store against an 8-byte one.
   - The Miri from nightly-2026-05-27 panics on stores of different widths to the
     same bytes once both are atomic
     ([evidence](evidence/46-shared-memory-access.md#miri-stops-on-mixed-width-atomic-stores)),
     so the pinned nightly moved to nightly-2026-12-29 with this slice.
     [Cost](evidence/46-shared-memory-access.md#slice-1-cost): within 1.1% on eight
     programs.
2. **Order scalar access.** Done, policy B.
   - `TransferLock`, `TransferPermit` and `TransferGuard` are in
     `dotnet_utils::sync::transfer`, with the `MemoryTransfer` level and the debug leaf
     check. Objects, static blocks and frame home blocks carry the `exposed` flag, set
     at the sites of the [escape rule](#choose-the-lock-policy).
   - Plain, volatile and Interlocked scalar operations on heap, static, frame-home and
     unmanaged storage, direct static access, `load_home` and `store_home`, and the
     constructor's copy into its receiver home acquire the guard for the byte transfer.
     `write_heap_value_with_barrier` and the managed-pointer encoding work from
     captured values: the operand is decoded and encoded before the guard, and the
     barrier records what was written after it.
   - `ManagedPtr::with_data`, `with_data_up_to` and `try_with_data` no longer build a
     slice from a cached address. For a frame-home, static or unmanaged pointer
     `try_with_data` returns `None` and the caller copies through
     `RawMemoryOps::read_bytes`.
   - `shared_transfer_tests` in `dotnet-vm` runs two threads on each storage kind
     (instance field, array element, static, homed local, `localloc` block), one through
     a byref and one through the `conv.u` address, with an alias of the same width, a
     wider one and a misaligned one, and once with the byref in another arena. The
     `vm-transfer` rows of `miri-cross-arena` run the sixteen tests. Miri's detection
     depends on the schedule: with the mutex disabled it reported a race in four of
     seven runs. Each test therefore also asserts, from a debug-build count, that every
     access in both loops acquired a guard for exposed storage, and the `exposure`
     tests assert that owner access takes no lock until an address is issued and takes
     it after each kind of escape.
   - `plan46_reference_exchange_during_addressed_load` covers successful and failed
     reference exchange against a load through the address.
     `volatile_sharing_42` covers instance fields and `Volatile.Write` through a byref
     to a field and to an array element.
   - `address_exposure_tests` covers the CTS conversions and the `RawArrayData.Data` load.
   - Not done: the strings, block operations and span helpers of slices 3 and 4 still
     lend bytes. So do `ldfld` of `String._firstChar`, which reads the string directly,
     `String(char*)`, which reads unmanaged memory without the guard, and the typed field
     views, such as `read_enum_bits` in `object_ops.rs`. `clone_object` in
     `context_ops.rs` copies a whole payload without the guard and is not yet assigned
     to a slice. The exposure tests cover
     `conv.u`, `conv.i`, a store to a static, a cross-object `sub`, `Unsafe.ByteOffset`
     in both operand positions, `Unsafe.AsPointer`, `box` of a managed pointer as a
     native integer, and P/Invoke arguments passed as a `ref` to each storage kind or as
     a boxed object or array reference. They also check that `sub` and
     `Unsafe.ByteOffset` within one block expose nothing. No test passes a typed
     reference to native code or drives the `Unsafe.As` rejection.
   - Cost: within the budget on all twelve programs of the
     [rerun](evidence/46-shared-memory-access.md#slice-2-cost). The largest is four
     threads on exposed arrays, +11.6% wall and +12.0% CPU; the other eleven are
     within 4.9%.
3. **Order block operations.** Move `cpblk`, `initblk`, `Buffer` and span copies and
   fills and the P/Invoke copy-back onto guarded operations, change
   `copy_retained_block` as described, and bind `volatile.` in `cpblk` and `initblk`.
   Exercise competing scalar and block operations, opposite-direction copies,
   self-copy, overlapping moves across polls, and collection after publication.
   Measure stop latency and another thread's scalar throughput during a large move.
4. **Close the remaining paths.** Two parts, each crate by crate in dependency order:
   `dotnet-value`, `dotnet-vm-data`, `dotnet-runtime-memory`, `dotnet-runtime-resolver`,
   `dotnet-vm-ops`, `dotnet-intrinsics-*`, `dotnet-exceptions`, `dotnet-assemblies`,
   `dotnet-pinvoke`, `dotnet-vm`, then `dotnet-benchmarks` and the fuzz targets.
   - **4a. Copy, then decode.** Convert the remaining sites listed under
     [decode on private bytes](#published-storage-is-copied-never-lent). These change
     control flow, not only signatures.
   - **4b. Remove the lending accessors.** Add each published-view operation beside
     the accessor it replaces so every commit builds, convert callers, and delete the
     accessor when its last caller is gone. At `e95c5e66` the tree has 136 textual
     `.with_data(` and 44 `.with_data_mut(` calls, tests included; a reviewer's rough
     count adds about 95 uses of `get_field_*`, `set_field_atomic`, the element
     iterators and `read_reference`/`write_reference`. Many are on private values and
     do not change. Count the published ones before starting 4b and revise this slice
     if the number calls for a different split. Check direct readers such as
     `RawArrayData.Data` and the native staging copies.
5. **Record.** Rerun the policy measurement on the finished build. Update
   [GC and memory safety](../GC_AND_MEMORY_SAFETY.md) and
   [threading](../THREADING_AND_SYNCHRONIZATION.md#cross-arena-leases-and-shared-access),
   which today describes the dropped prefix and sequential consistency for statics.
   Close R09 and the covered parts of R12 in the
   [inventory](../pointer-provenance/INVENTORY.md).

## Done when

- The reproductions and the per-storage-kind VM tests pass under Tree Borrows in
  blocking [CI](../CI.md) jobs, in both configurations where the test applies.
- No function reachable from `ObjectRef`, `ObjectPtr`, `MemoryOwner`, static storage or
  a frame home returns or lends payload bytes, through `&self` or `&mut self`. Each
  payload operation on them takes a `TransferGuard`.
- Every caller of the address-returning functions listed above either passes the
  address to a guarded transfer or states in its SAFETY comment why the storage is
  private.
- The measured costs, the lock order, the remaining unsafe caller obligations and the
  string and native limits are in the owning guides.

## Decisions for the maintainer

Slice 1 depends on none of these.

1. **Decided: the cost budget is 20%**, as stated under
   [the lock policy](#choose-the-lock-policy). If neither policy fits, the remaining
   option is to stop after slice 1 and document guest races through raw addresses as a
   host data race.
2. **Decided: policy B**, from the numbers and the budget.
3. **Large copies.** Reference-free block operations release the lock between chunks.
   A traced move holds it for the whole move, as it must finish in one poll, and other
   threads' transfers wait for it.
4. **Strings stay outside**, as described under Scope.
5. **`volatile.` on statics moves from sequential consistency to acquire and release.**
6. **Workspace `pub` signatures change** in `dotnet-value` and `dotnet-runtime-memory`.
   This plan treats the workspace crates' APIs as internal.

## Ask the maintainer only if

- Neither policy meets the budget, or slice 2's rerun on committed code misses it.
- Policy B's escape audit finds a way for an address to leave that cannot set the
  flag.
- Preserving guest behavior would require a change to the native or unmanaged caller
  contract beyond the one stated under Scope.
