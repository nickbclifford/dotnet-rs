# Garbage Collection and Memory Safety

This document describes the garbage collection subsystem, memory safety invariants, and the cross-arena reference tracking system.

## Overview

`dotnet-rs` uses `gc-arena` as its underlying GC, extended with a custom **Stop-The-World (STW) coordinator** for multi-arena (multi-threaded) collection. The GC subsystem spans multiple crates:

- **`dotnet-vm/src/gc/`**: Coordinator and arena management
- **`dotnet-runtime-memory/src/`**: Heap manager, raw memory access, and memory ops
- **`dotnet-value/src/object/`**: Heap object representation (`mod.rs`, `heap_storage.rs`, `types.rs`)
- **`dotnet-value/src/storage.rs`**: Field storage with atomic capabilities
- **`dotnet-utils/src/lib.rs`**: `GcScopeGuard<'ctx>` and `BorrowScopeOps`
- **`dotnet-utils/src/gc/`**: GC utility types (`mod.rs`), `GCCommand`, `ThreadSafeLock` (`thread_safe_lock.rs`), arena helpers (`arena.rs`), and cross-arena refs (`cross_arena.rs`)

## Invariants

The `// SAFETY:` predicates this subsystem relies on are stated in the
[invariant registry](INVARIANT_REGISTRY.md): `F1.StwParked`, `F1.LentArenaExclusive`, `F1.ArenaGenerationMatch`,
`F1.ExecutorArenaRetained`, `F1.RetiredCollectionExclusion`, `F1.FinalizerPublication`,
`F1.GcHandleRooted`, `F2.HandleValueOverride`, `F5.TracesEveryGcRef`,
`F6.NoEscapeAcrossArena`, `F6.InitializerFailureRoot`, `F6.ThreadStaticRoot`,
`F9.MetadataArenaOutlivesDescriptors`, `F10.FrameHomeChecked`, `F10.RawMemoryAccessValid` and
`F11.NativeWritesNoReferences`.

## Managed pointer displacement and access

`ManagedPtr` stores managed displacements as signed 32-bit two's-complement byte offsets
from their origin, with a maximum positive displacement of `i32::MAX`. Unmanaged addresses
retain native width. The three-word serialization keeps its existing tags, origin handles,
serials, registration tokens, mirrors and checksum; the offset bits contain the two's-complement
displacement. Address observation uses wrapping arithmetic and retains no access permission.
A negative displacement may be formed and carried while a byref is transiently below its origin.
`ManagedPtr::checked_byte_offset` rejects it when an operation needs an unsigned access index.
VM origin-aware managed accesses check the complete range against the live owner, so forming a
byref does not authorize an out-of-range dereference; frame-home access uses
`frame_home_window`. Native descriptors reconstruct only an observed address and revalidate the
owner and range on access. Unchecked non-heap helpers retain their documented caller-supplied
range and lifetime contract.

The byref encoding is three words wide (`ManagedPtr::SIZE`, 24 bytes). An unmanaged pointer slot
(`T*`) holds one native word: `CliToCts::pointer_slot_address`
(`crates/dotnet-value/src/cts_cli_conversion.rs`) converts the stack value to an address before the
store (test `pointer_stobj_writes_native_word`).

## Managed pointer placement

ECMA-335 §II.14.4.2 and §III.1.1.5.2 separate where a managed pointer (byref) may *point* from
where a byref value may be *stored*.

**Targets.** A byref may point into any of the storage kinds named by `PointerOrigin`
(`crates/dotnet-value/src/pointer/origin.rs`):

| Variant | Target |
|---|---|
| `Heap(ObjectRef)` | a field or element of a GC heap object (object, array, box, string) in this arena |
| `CrossArenaObjectRef(CrossArenaOrigin)` | the same, for an object owned by another thread's arena (`multithreading` only) |
| `Static(Arc<StaticMetadata>)` | static field storage |
| `FrameHome(FrameHomeSerial)` | a local or argument in the [home block](#frame-owned-homes) of the live frame with that serial, on the current thread |
| `Transient(Arc<Object>)` | a value-type value that has no slot of its own, such as the result of `ldflda` on a value type on the evaluation stack |
| `Unmanaged` | unmanaged memory, including `localloc` blocks and addresses reconstructed from native integers |

**Storage.** A byref value may be stored only in:

- evaluation-stack slots, locals and arguments (`StackValue` slots of the evaluation stack, and
  [frame homes](#frame-owned-homes));
- fields of byref-like (`ref struct`) value types, which are themselves stored only in those
  slots. The layout factory gives a `by_ref` field the `Scalar::ManagedPtr` layout
  (`LayoutFactory::collect_fields` in `crates/dotnet-runtime-resolver/src/layout.rs`), as it does
  the `ByReference<T>` family.

A byref is never stored in a heap object, an array element, a static or a box. Consequently the
GC, the write barrier for heap stores and finalization never handle a byref stored in the heap,
and heap, array, static and box storage need no byref support.

**What the VM rejects.** The VM does not check heap stores for byrefs at run time; storing a
byref or byref-like value into a heap field, array element, static or box is invalid IL, and the
VM relies on the input being valid. The checks that exist are:

- A `by_ref` field is laid out only when its declaring type is byref-like (marked with
  `IsByRefLikeAttribute`, `ResolverService::is_byref_like`); otherwise the layout factory returns
  `TypeResolutionError::InvalidLayout`.
- `box` of a byref-like value throws `System.InvalidProgramException`.
- `System.TypedReference` cannot be laid out as a field or element or read from managed
  storage (`TypeResolutionError::InvalidLayout` from the layout factory and from
  `read_cts_value`).
- P/Invoke rejects signatures whose by-value arguments or return type are byref-like
  aggregates containing managed pointer fields (`preflight_byref_like_native_aggregates` in
  `crates/dotnet-pinvoke/src/call.rs`).

## Frame-Owned `localloc` Allocations

`localloc` storage is host allocation owned by the active method frame, not storage managed by the
`HeapManager`. `MethodState::allocations` (a `FrameAllocations`) retains one zero-initialized,
non-resizing `RawBlock` per request, so a later request cannot move or invalidate an earlier
block. Each block has at least 16-byte alignment, a retained allocation base and `Layout`, and a
separate payload extent; zero-byte requests still own a real one-byte block. Pointers are derived
from the retained base without forming an intermediate payload reference. `localloc` pushes the
block address as an unmanaged pointer.

The default limits are 128 MiB per request and per frame, and 512 MiB per thread. Checked accounting
charges at least 64 bytes for each block. A negative signed request maps to `System.OverflowException`;
request, frame, or thread budget exhaustion and other allocation failures map to
`System.OutOfMemoryException`.

Allocation lifetime follows frame ownership rather than the lifetime of a caller's local pointer:

- A caller's blocks stay live while nested callee frames execute. Suspending and restoring frames
  moves the owning frames and does not release their blocks.
- Normal return and exception unwind pop the frame and drop it, which releases its blocks.
  Tail-call and `jmp` replacement drop the replaced frame the same way, so its blocks end with
  it. Frames are not pooled: each call constructs a new `StackFrame`.
- Clearing the frame stack or destroying its arena releases blocks still owned by active
  or suspended frames through normal Rust destruction. MT teardown can instead retain
  the arena and its frames when draining is incomplete.

Limits of this contract:

- The budget is a thread-local limit for frame allocations only. It is not connected to
  `HeapManager` allocation pressure or GC triggering.
- Guest use of a pointer after its frame's allocation lifetime ends is not detected.
- `localloc` inside an exception block is not rejected.

Nested filter suspension preserves suspended frames' blocks (plan [07](plans/07-nested-filter-suspension.md)).

## Frame-Owned Homes

A local or argument whose address is taken lives in a non-moving block owned by its frame, so a
byref or native-int address taken from it stays valid while the evaluation stack grows and while
the variable is reassigned.

- **Selection.** `build_frame_homes` (`crates/dotnet-vm/src/frame_homes.rs`) scans the method
  body once per method instantiation and homes every local named by an `ldloca` and every
  argument named by an `ldarga`, including byref-typed variables and value-type `this`.
  `TypedReference` variables retain specialized stack slots; taking their address raises
  `InvalidProgramException` under the selected strict ECMA boundary (I.8.6.1.3 and II.7.1 prohibit
  typedref-byref signatures); CoreCLR-compatible unsafe typedref address-taking is not supported.
  Methods without supported address-taken variables get no home block.
  Evaluation-stack growth and suspension/restoration require no pointer fixup.
- **Layout.** The homes are fields of one block layout built by
  `LayoutFactory::create_field_layout`. Each home has its type's layout; a value-type variable
  uses its instance field layout, so a load rebuilds the value that was stored. The block is
  aligned to the larger of 16 and its largest home alignment (`FrameHomeLayout` in
  `crates/dotnet-vm-data/src/frame_homes.rs`).
- **Lifetime.** The frame owns a zeroed `RawBlock` (`FrameHomes`), allocated before the frame is
  pushed and released when the frame is dropped, like its `localloc` blocks. Zero bytes are the default value of every local; each homed
  argument is copied from its evaluation-stack slot when the frame is entered. `jmp` forwards
  the current home value before releasing the source frame.
- **Constructor receivers.** Ordinary, intrinsic and reflection value-type construction
  allocates a layout-described temporary home in the caller. Each block gets its own serial
  and shares the caller's localloc allocation limits. It stays live until construction completes;
  its serial then stops resolving and the block is no longer traced. The caller frees it at its
  next value-type construction, or when its frame is dropped.
  Constructor completion copies its current contents into the reserved result slot before
  reflection return processing. `jmp` transfers completion to its target; exceptional completion
  discards the pending result. Temporary blocks are traced alongside variable homes.
- **Access.** Every access goes through a raw pointer derived from the block base. The collector
  borrows only the bytes of each reference slot. Span intrinsics copy the bytes out through
  `RawMemoryOps::read_bytes`; `ManagedPtr::try_with_data` lends nothing for a frame-home,
  static or unmanaged pointer. Loads and stores encode values as
  value-type fields do: scalars in their CTS width, object references and managed pointers in
  their serialized forms. Native-int indirect reads and writes targeting a byref variable select
  the full managed-pointer layout before `frame_home_window` validates the access, preserving
  its origin. A store applies the ECMA-335 §III.1.6 conversions to native-int and small-integer
  variables.
- **Byrefs.** `ldloca` and `ldarga` on a homed variable push a `PointerOrigin::FrameHome` byref
  naming the home block's serial and the home's offset in the block. `FrameStack::issue_home_serial`
  gives every block a serial that is never reused on its thread, so a byref cannot resolve into a
  later frame at the same depth. Every access resolves the byref through `frame_home_window`
  (`crates/dotnet-value/src/pointer/mod.rs`): `FrameStack::home_block` searches the live frames
  from the current one down, then filter-suspended frames, for that serial. `VesContext` also
  searches the caller parked during finalizer execution. The accessed range must lie inside the
  block. Suspended homes stay allocated and traced across collection and
  restoration. Return, unwind, tail-call replacement, `jmp`, suspension discard and teardown
  release homes.
  A byref whose frame has returned fails with `MemoryAccessError::InvalidOrigin`, which the
  instruction handlers report as a host error; an out-of-range access fails with
  `MemoryAccessError::BoundsCheck` and raises `System.AccessViolationException` like other
  failed accesses. The unchecked `ManagedPtr::with_data` family rejects a frame-home byref
  instead of using its cached address. The byref keeps its origin when it is copied to the
  evaluation stack, a homed variable or a `ref` field of a byref-like value; its serialized form
  is a tag-7 encoding described at `ManagedPtr::SIZE`.
- **Native addresses.** A byref's cached address is exposed when it is converted to a native
  integer (`conv.u`, `Unsafe.AsPointer`) or passed to native code, so that integer can be
  dereferenced as an `Unmanaged` address.
- **Tracing.** `StackFrame`'s `Collect` implementation traces the object references and
  managed-pointer origins serialized in the block through its field layout.

Limits of this contract:

- Like `localloc` blocks, a native-int address into a home is trusted after its frame returns;
  using it then is not detected.

## Pointer Ownership and Access

- **Transient ownership.** `PointerOrigin::Transient` holds a shared `Arc<Object>`: clones
  retain the same storage, and `normalize` and `ManagedPtr::from_info_full` preserve that owner.
  A Transient value is a snapshot of the value it was taken from; writes through it do not reach
  any local, argument or heap location. Fallible memory stores, native-integer conversions,
  `Unsafe.AsPointer` and CLI-to-CTS numeric narrowing reject a Transient byref instead of
  exposing its address; infallible raw codecs do not perform this check.
- **`RetainedPtr`.** Access-performing stack pops (`pop_retained_ptr`) return a `RetainedPtr`
  that owns the popped `StackValue` for the synchronous operation; with `multithreading`, a
  cross-arena operand also holds an arena lease. It does not hold a heap borrow, and must be
  dropped before the thread parks at a safepoint. `RetainedPtr::checked_range`
  (`crates/dotnet-value/src/pointer/retained.rs`) resolves and bounds-checks every owned origin
  before a block operation: heap and cross-arena objects against their payload, static storage
  (`ManagedPtrResolver::static_storage_block`) and frame homes through the resolver, and transient
  owners against their data. `ManagedPtr::heap_payload_len` supplies the heap extent for both
  span and retained-pointer checks. These checks read storage metadata without borrowing the
  payload. Native integers, unmanaged pointers and the `Unmanaged` origin stay the guest's
  `F10.RawMemoryAccessValid` obligation.
- **Thread-static descriptors.** A static descriptor records the logical owner, not an allocation
  root. Resolution retains the block through the current mutation, but fails once that owner has
  completed. STW waits for active mutations before tracing. An unmanaged address from `conv.u` is
  subject to the caller's lifetime obligation and dangles after completion (`F6.ThreadStaticRoot`,
  `F10.RawMemoryAccessValid`). Ordinary static storage remains rooted by shared state.
- **Observation.** `pop_address` returns an address with no owner. `resolve_address` borrows
  the origin; its result and `ManagedPtr::observe_address` are address observations, not access
  permission, a lasting lease, a storage guard or a range proof.
- **Inline storage extent.** `VesContext` uses `checked_window` for inline typed accesses,
  byte copies and pointer-sized atomic slots. It accepts an empty window at the end and returns
  the original offset, size and storage length on overflow or an out-of-range request. This
  extent check does not prove initialization, alignment, ownership or synchronization.
- **Caller obligations.** Every access through any of these still needs provenance, extent,
  initialization, alignment, aliasing, rooting and synchronization established by the caller
  (`F10.RawMemoryAccessValid`).

Cross-arena checked accesses take a lease per closure or operation; observation and resolution
take only a temporary lease. The lease protocol is described under
[arena liveness and leases](#arena-liveness-and-leases).

## Arena Architecture

### Per-Thread Arenas
`Executor::new` creates a boxed `GCArena`; `Executor::with_arena` gives controlled mutable
access. Without `multithreading` the Box is stored directly in the Executor, with no TLS
extraction backend or cross-arena drain. With `multithreading` a private TLS
`RefCell<Option<Slot>>` holds an initializing or exact-identity owner reservation and an optional
Box. The reservation is independent of the Box: reentrant construction is rejected until the
owner drops, and construction rollback releases the reservation.

MT `extract_arena` transfers the Box and exact registration to an `ArenaGuard` at most once;
subsequent extraction returns `None` and arena operations are unavailable. The reservation stays
with the Executor even if the guard drops first. The guard may outlive the Executor on the same
thread; it never touches TLS, so it cannot take a successor's arena. `Executor` is `!Send` and
`!Sync` in both modes; the MT guard is also `!Send` and `!Sync`. The TLS slot is private:
construct and use each Executor on its owning thread.

On MT Drop, retention is armed before fallible cleanup. The owner removes its coordinator and
thread bookkeeping and, if it still owns the Box, drains the captured exact registration; the
guard drains that registration if extracted. Removal makes the entry unavailable to new leases
before the drain completes. Only `Drained` permits destruction; a self-held lease, missing
registration, or interrupted drain/cleanup deliberately leaks storage. So does a thread of the same VM that
was abandoned in native code, for every arena that is torn down after it. Drain waits outside registry
and coordinator locks and TLS borrows. TLS destruction also leaks a residual Box (e.g. a forgotten
Executor), not a substitute for drain. Drop may panic and incomplete cleanup can leave bookkeeping;
retention is not a promise of non-panicking Drop or recovery. No final full GC is performed by
Executor Drop.

#### Arenas of threads in native code

In `multithreading`, a thread that calls native code moves its Box from the TLS slot to its entry in the
thread registry, and back when the call returns. A collector takes the Box from there for the length of
a stop and executes the thread's commands itself. `execute_gc_command` therefore receives the arena and its
owner's `ArenaId`. The shared handle table and the finalizer queue also take the owner as an
argument and not from the current thread. The states are described under
[Native calls](THREADING_AND_SYNCHRONIZATION.md#native-calls).

If the VM ends during the call, the thread is abandoned and its Box stays in the registry entry for good. The entry
thread is abandoned only if the host has an [exit hook](THREADING_AND_SYNCHRONIZATION.md#exit-hook).
Collections that still happen trace and sweep it. No other arena is freed either
(`ThreadManager::has_abandoned_thread`): `fixed` or a pinned handle can give native code the address of an object that
another thread allocated, and nothing records which arenas a native call uses.

#### Retired worker arenas

In `multithreading`, a completed managed worker keeps its executor: its arena stays registered with
the GC coordinator and the exact-identity lease registry, and the owner thread services mark,
finalize and sweep commands from `Executor::serve_retired` until the arena is released (if empty)
or shut down. The full lifecycle, release conditions and shutdown order are in the
[worker lifecycle contract](THREADING_AND_SYNCHRONIZATION.md#managed-worker-lifecycle-and-process-exit).
For collection, the relevant rules are:

- A retired owner counts as stopped for stop-the-world and never resumes ordinary managed code.
- Releasing or freeing a retired arena first excludes collections and unregisters it, then drains
  outstanding leases outside the collection lock. Storage is freed only after the exact drain
  completes and no thread was abandoned in native code, and leaked otherwise (`F1.RetiredCollectionExclusion`; design in
  [plan 09](plans/09-retired-arena-lifetime.md#design)).
- Shared statics, GC handles, canonical tables and finalization queues stay authoritative roots
  after retirement; the owner discards only its finished execution state and caches.

The following is an MT schematic: coordinator handles are not themselves TLS arena storage.

```mermaid
graph TD
    subgraph Global
        C[GCCoordinator]
        T1[Thread 1]
        T2[Thread 2]
    end
    
    subgraph "Thread 1"
        A1[Coordinator handle]
        GCA1[Private TLS arena slot]
    end
    
    subgraph "Thread 2"
        A2[Coordinator handle]
        GCA2[Private TLS arena slot]
    end
    
    T1 --> A1
    T2 --> A2
    A1 --> GCA1
    A2 --> GCA2
    A1 <-->|Registers/Signals| C
    A2 <-->|Registers/Signals| C
```

### `GCCoordinator` (`gc/coordinator.rs`)

Two implementations are selected via the `multithreading` feature flag:

**Multi-threaded (`cfg(feature = "multithreading")`)**:
- Tracks all arena handles via `register_arena`/`unregister_arena`.
- Monitors allocation pressure via `ArenaHandleInner::record_allocation`. If `allocation_counter + size > ALLOCATION_THRESHOLD`, sets a `needs_collection` flag. Each executor checks its own arena's flag, and `HeapManager::needs_full_collect` (set by `GC.Collect`), in `Executor::collection_check`, and calls `perform_full_gc` when either is set.
- `VesContext::account_value_type_write` charges each value-type stack-slot write once, including
  its `ValueTypeWrite` instrumentation when enabled. Frame-home writes use the existing block and
  do not incur this stack-slot charge.
- Uses a lock-backed RAII session model:
  - `begin_collection()` `try_lock`s the coordinator lock and returns `Option<CollectionSession>`. `None` means another thread is already collecting, so the caller bails out (no blocking acquire).
  - While `CollectionSession` is alive, collecting-only operations (command dispatch / wait / fixed-point marking) flow through the session.
  - `finish()` ends the session; dropping a still-live `CollectionSession` also restores Idle state (`stw_in_progress=false`, lock released).
- Orchestrates STW collection via `collect_all_arenas` using a phase-based approach. In `Executor::perform_full_gc` the `CollectionSession` and the `StopTheWorldGuard` are bound together into a `GcCycleGuard` (which enforces drop order: session cleanup before thread resume), and `collect_all_arenas` is invoked through that guard:
  Below, "owner" means the owner's thread, or the initiator for an arena that it holds.
  1. **MarkAll and fixed point:** Trace local roots, propagate cross-arena edges, and repeatedly
     activate live dependent keys and trace their values in the owning arenas.
  2. **ClearWeak:** Each owner clears dead short weak targets and dependent pairs before any
     finalizable object is promoted.
  3. **Finalize:** Each owner selects unreachable finalizable objects, promotes them to
     f-reachable roots and publishes them for execution.
  4. **Mark and ClearLongWeak:** Resume marking and repeat the cross-arena and dependent fixed
     point, then each owner clears dead long weak targets after all promotions have propagated.
  5. **Sweep:** Reclaim unmarked objects in every arena.

**Single-threaded (`cfg(not(feature = "multithreading"))`)**:
- Stub implementation — an empty `GCCoordinator` with no collection state. The executor collects locally through `GCArena::collect_single_threaded`: allocation debt incrementally, and a full cycle when `GC.Collect` requests one.
- Every cycle stops when fully marked so `finalize_check` runs before sweeping, following the same weak-clearing, promotion and sweep order (one arena, so the weak-handle clearing inside `finalize_check` already precedes resurrection). The finalization queue holds finalizable objects weakly, so a cycle that swept first would free objects the queue still points to. gc-arena's `collect_debt` passes through the fully marked phase without stopping, so the executor never calls it.
- No cross-arena tracking needed.

### `GCCommand` enum
Defined in `dotnet_utils::gc::GCCommand`, split into two phase-typed inner enums:
- `Mark(MarkPhaseCommand)`:
  - `MarkPhaseCommand::All` — start marking phase, trace all local roots in the arena.
  - `MarkPhaseCommand::Objects(MarkObjectPointers)` — trace specific typed cross-arena object pointers.
  - `MarkPhaseCommand::Dependents` / `TraceDependents` — activate live dependent keys and trace their values.
- `Sweep(SweepPhaseCommand)`:
  - `SweepPhaseCommand::ClearWeak` — zero short weak handles whose targets are unreachable, before any arena resurrects a finalizable object.
  - `SweepPhaseCommand::Finalize` — promote and queue unreachable finalizable objects.
  - `SweepPhaseCommand::ClearLongWeak` — clear long weak targets after promoted roots are traced.
  - `SweepPhaseCommand::Sweep` — reclaim unreachable objects.

### Global finalizer completion

In MT, owners publish unreachable objects to a shared queue before the stop ends. Each owner traces
its queued and active objects; the active entry remains rooted until the dedicated worker completes
the call. Suppression and re-registration are weak owner-directed requests applied before the
owner's next sweep. In ST, the arena retains and executes its own queue. In MT,
`GC.WaitForPendingFinalizers` snapshots the enqueue generation and waits outside the
arena mutation until the FIFO worker completes that prefix, while servicing GC stops. Later
enqueues do not extend the wait. A call from a finalizer returns immediately. ST drains its local
work in a separate segment on the interrupted arena. Its rooted finalizer `Thread` and logical
owner key are distinct from the parked caller's; both managed Thread roots are traced, and the
allocation arena identity is unchanged. Automatic processing leaves the queue untouched while the
caller owns a monitor or initializer claim. An explicit finalizer wait forces processing, and
contention with the parked caller reports a single-threaded deadlock.

```mermaid
sequenceDiagram
    participant T as Mutator Thread
    participant C as GCCoordinator
    participant W as Worker Thread Arena

    T->>C: trigger GC (needs_collection or needs_full_collect)
    C->>C: Lock collection_lock
    C->>W: Send GCCommand::Mark(MarkPhaseCommand::All)
    W-->>C: Finished MarkAll
    
    loop Fixed Point Iteration
        C->>W: Send GCCommand::Mark(MarkPhaseCommand::Objects(ptrs))
        W-->>C: Found new cross_refs?
    end
    
    C->>W: Send GCCommand::Sweep(SweepPhaseCommand::ClearWeak)
    W-->>C: Finished ClearWeak

    C->>W: Send GCCommand::Sweep(SweepPhaseCommand::Finalize)
    W-->>C: Finished Finalize
    
    C->>W: Trace promoted roots and dependent fixed point
    W-->>C: Finished marking
    C->>W: Send GCCommand::Sweep(SweepPhaseCommand::ClearLongWeak)
    W-->>C: Finished ClearLongWeak

    C->>W: Send GCCommand::Sweep(SweepPhaseCommand::Sweep)
    W-->>C: Finished Sweep
    
    C->>C: Unlock collection_lock
    C-->>T: Resume execution
```

## Lock Order

GC and threading locks are acquired in the order declared by `define_lock_order_dag!` in
[`crates/dotnet-utils/src/sync/lock_order.rs`](../crates/dotnet-utils/src/sync/lock_order.rs),
with negative `AcquireAfter` assertions rejecting known inversions. The chains, forbidden
inversions and sequencing rules are tabulated once, in
[Threading and Synchronization](THREADING_AND_SYNCHRONIZATION.md#canonical-lock-order-multithreading).

## Cross-Arena Reference Tracking

When an object in arena A stores a reference to an object in arena B, this must be tracked so arena B's collector doesn't reclaim the referenced object prematurely.

### Arena Liveness and Leases

Cross-arena registration (`dotnet-utils/src/gc/cross_arena.rs`) is backed by `ArenaState` entries in a global registry:

- `ArenaState` contains `stw_in_progress`, `active_leases`, `is_alive`, and a monotonically increasing `generation`.
- `try_acquire_lease(arena_id)` returns an `ArenaLease` guard that increments `active_leases`.
- `unregister_arena` removes the entry, flips `is_alive`, then waits until `active_leases == 0` before returning. A fresh acquisition fails once the entry is removed; a pre-existing lease can complete. With `memory-validation`, the holder thread's tracked lease permits its in-flight validation after removal, without authorizing a fresh lease.

**A lease is not a root.** A lease prevents teardown of the arena for the duration of the covered
access. It does not keep any object reachable, check ranges, order shared-memory accesses, or
protect a later use of an address observed under it. Reachability needs a rooted handle or the
cross-arena root protocol below (`F1.GcHandleRooted`). Leases must be dropped before a thread
parks at a safepoint.

`CrossArenaRef` retains the allocation-derived raw pointer and `ArenaIdentity` (ID and generation) through the write barrier, found buffer, coordinator and commands; numeric addresses are keys for equality/deduplication, not pointer reconstruction. Harvest reacquires an exact-identity lease; installation additionally compares the owner arena’s original identity before conversion. STW records a real generation, not a wildcard. Ordinary `CrossArenaOrigin` also carries identity and a non-reused registration token; its managed-pointer codec resolves the token on decode, rejecting old registrations after ID reuse. The retained pointer does not root the object either.

Registration rejects duplicate live IDs; checked generation and token allocation fail on exhaustion rather than wrap. VM managed IDs are monotonic, 1..=65535, and exhaustion fails before registration. The 64-bit compact `ObjectRef` codec supports registered IDs 0..=65535 and nonzero aligned addresses below 2^48, with release-enforced checks and unsigned ID decoding. Its one-word representation stores no generation: unsafe decode requires the original allocation to remain live, rooted and provenance-valid for the required lifetime, even if an ID has been reused.

### How References Are Recorded

A heap write can add a child to an object the collector already visited.
`RawMemoryAccess` uses `Gc::write` to revisit a local parent. Only the owning
arena can do this. The write barrier recorder compares the child's arena with
the destination's and buffers foreign references. Flushing validates the
registration. `record_cross_arena_ref` only appends to the collector's list
during tracing, so a flush outside tracing cannot by itself keep an object alive.

`cpblk`, `Unsafe.CopyBlock` and both paths through `Memmove` use
`copy_retained_block`. For a managed destination, the layout identifies every
reference the copy will touch. Each such slot must fit entirely in the write,
and a managed source must have the same slot kind at the corresponding offset.
The VM checks this before changing any byte. A copy into these slots completes
in one poll, including the heap barrier and scan. A collection can therefore
be delayed by a large copy, but cannot see half a reference between chunks.
Other large `Memmove` calls keep their progress across polls and copy backward
when the destination overlaps the source at a higher address.

Raw addresses without owners still require the caller to preserve reference
encodings and supply any required barrier. The copy requires synchronized
access through publication. `initblk` and byte fills do not use this copy path.

### Weak References
The VM supports `GCHandleType::Weak` and `WeakTrackResurrection` (§I.8.2.4) through
VM-wide slots accessible across threads. Opaque GCHandle IDs reserve two low bits for CoreLib
handle tags. The target's owner clears short weak slots before promotion and long weak slots
after f-reachable roots and their cross-arena edges have been traced. Dependent handles use a
separate key/value fixed point; see [Shared GC handle roots](#shared-gc-handle-roots).

## GcScopeGuard and Deadlock Prevention

### The Problem
`gc-arena` requires exclusive access to an arena for collection. If a thread holds a borrow on a heap object (via `Gc::borrow`) when STW is requested, it cannot release the arena, leading to a deadlock. Furthermore, traversing the heap during a STW pause while mutator threads hold locks can also cause deadlocks.

### The Solution: `GcScopeGuard<'ctx>` (`dotnet-utils/src/lib.rs`)
- `BorrowScopeOps` trait (GC scope API): `enter_gc_scope()` / `exit_gc_scope()` / `active_gc_scope_depth()`.
- `GcScopeGuard<'ctx>` is an owner-carrying RAII guard. The lifetime parameter `'ctx` ties the guard to the lifetime of the `BorrowScopeOps` context, preventing use-after-free at compile time.
- Construct via `GcScopeGuard::enter(ctx, token)` — increments the `active_borrows` scope counter; when `counter > 0`, `VesContext`'s `RawMemoryOps::check_gc_safe_point` immediately returns `false` without blocking or polling the thread manager. (The plain `CallStack::check_gc_safe_point` does not consult this counter — it only loads `is_gc_stop_requested()`.)
- RAII — `Drop` decrements the counter.
- **`ThreadSafeLock` tracing**: Mutable guards increment a thread-local safepoint-exclusion counter. A thread holding such a guard remains running until it releases the guard, and an initiating thread is rejected if it attempts to begin STW in that state. The `Collect for ThreadSafeLock<T>` implementation uses `try_read()` and fails fast if this protocol was violated; that implementation never forms a shared reference by bypassing the lock. Other STW-only raw-storage reads remain separately documented at their call sites and rely on all mutators having stopped.

### Rules (enforced by convention, not compiler)
1. Never call `check_gc_safe_point()` while holding a heap borrow.
2. Never allocate while holding a heap borrow (allocation may trigger GC).
3. Always use `GcScopeGuard::enter(ctx, token)` when holding heap borrows in instruction handlers/intrinsics.
4. Chunk large operations — e.g., in string/span/unsafe intrinsic handlers (`dotnet-intrinsics-string`, `dotnet-intrinsics-span`, `dotnet-intrinsics-unsafe`) — and check `ctx.check_gc_safe_point()` periodically, dropping and re-acquiring `GcScopeGuard` between chunks.

## Cross-GC-Safe-Point Continuations

The interpreter reaches GC safe points between `arena.mutate_root(|gc, engine| engine.run(gc))`
calls. Any VM state that must survive that return must live in `Collect`-traced storage reachable
from the root (`ExecutionEngine<'gc>` → `CallStack<'gc>` → `ThreadContext<'gc>`), or in traced
per-frame state (`StackFrame<'gc>`).

### Static initializer failures

An initializer that throws a managed exception retains its `TypeInitializationException` in a
traced `FieldStorage` reference slot owned by its `StaticStorage`. The wrapper retains the
original inner exception; publication precedes the failed-state release and waiter notification.
The `ensure_initialized` claim publishes to this storage. An abandoned
claim publishes failure without an exception object. Reads decode retained references only within
a live arena mutation. Retired worker owners remain available for collection and foreign-reference
decoding until shutdown, as described in [managed worker lifecycle](THREADING_AND_SYNCHRONIZATION.md#managed-worker-lifecycle-and-process-exit).
See [field access](#field-access) for the storage and decoding rules.

### Resume families

1. **Re-run/resume interpreter control flow in-place**
   - Uses `ThreadContext::handler_unwinds`.
   - Covers preserving nested handler-unwind queues; instruction retry is a `Yield` with the
     instruction's operands intact.
2. **Retain native progress and call managed code**
   - Uses the `CallState` activation stack, separate from handler-unwind state.
   - Retains traced operands and root sets across executor turns; a managed child carries its
     native return destination on its frame. Synchronous delegate, span slow-path and
     abstract-virtual redirects use a traced pending invocation with the destination captured
     before target dispatch; the bounded engine validates its exact caller window before handoff.
     The root-transfer and destination-identity contracts are in the
     [invariant registry](INVARIANT_REGISTRY.md).
   - A condition wait is retained by its activation and replies are checked against the effect
     kind and generation. Monitor release epochs only make waiters eligible to probe again;
     acquisition occurs inside a fresh mutation. Finalizer waits release the mutation and arena lease
     and park on their wake subscriptions (finalizer work and completion), so GC stops are
     serviced without a polling interval. MT waits use the captured
     enqueue generation; calls made while `processing_finalizer` is set return immediately.
     `Monitor` calls use the same condition driver.
3. **Return-value post-processing after a managed call returns**
   - Reflection calls transform their own results in their native activation.

### `ThreadContext::handler_unwinds`

`handler_unwinds: Vec<SavedHandlerUnwind<'gc>>` is the `Collect`-traced interpreter state that
survives safe points: the saved unwind states for nested `leave`/`finally` transitions, including
those inside the context restore of a directly called runtime-async method, innermost last. It is empty during normal execution.
While a filter runs, the unwinds that it interrupted are held, and traced, in its `SuspendedFilter`.

### `VesContext` continuation API

`VesContext` exposes explicit helpers for continuation state transitions:

- `push_handler_unwind(state)`, `resume_handler_unwind(..)` and
  `discard_handler_unwinds_from(frame_index)` (`stack/context_ops.rs`) — mutate
  `handler_unwinds` as unwind work is suspended, resumed or abandoned.

### Finite native copies

Inline `call` and `callvirt` instructions, including tail, constrained and single-cast delegate
targets, retain large `Substring` copies in a native effects activation in both configurations. The source is held in the
activation's `DynamicRootSet`; the destination buffer contains UTF-16 code units and no
GC references. Arguments are consumed once before copying. Each executor turn copies at
most 64K code units, then yields if incomplete. Heap borrows end before yielding. The
executor services collection requests and abort/budget checks between turns.

The caller remains at the call instruction until completion publishes one result and
advances its IP once. Resumption checks caller depth, IP and operand-stack height.
Queued finalizers run in a separate managed segment while the copy remains rooted and parked.
Terminal executor results clear retained native work. Non-inline reflection uses the synchronous
intrinsic path; indirect `calli` is unsupported. Eligible calls issued by native effects can also
enter the async copy.

### GC handles and Rust futures

`gc-arena` brands `Gc<'gc, T>` handles with an invariant lifetime scoped to mutation
closures. Native futures retain references through activation-owned roots, not branded
handles, and access the heap through bounded poll-scoped effects. Multicast byrefs retain a
traced heap origin or a frame-home serial and offset; each fetch reconstructs the pointer after
checking its owner. Static, unmanaged and cross-arena origins are also accepted; a `Transient`
byref is rejected (see [Multicast invocation](DELEGATES_AND_DISPATCH.md#multicast-invocation)).
Static-field instructions retain a store operand in traced activation storage while initialization
runs; their completion action performs the field operation and advances the caller only after
initialization succeeds. The static-address result retains its static origin.

## Panic-Safety Guarantees During STW

`ThreadManager::request_stop_the_world` uses a `ResumeOnPanic` guard (`crates/dotnet-vm/src/threading/basic.rs`) that calls `resume_threads()` if any panic occurs before ownership is handed to `StopTheWorldGuard`. This prevents mutator threads from being left permanently paused.

`CommandCompletionGuard` in `crates/dotnet-vm/src/gc/coordinator.rs` is typestated (`Armed`/`Disarmed`):
- In `Armed` state, `Drop` calls `command_finished`.
- `disarm(self)` consumes the guard and returns `Disarmed`, whose `Drop` is a no-op.
- This guarantees exactly one completion signal on panic paths and avoids duplicate completion on normal paths.

Write-barrier TLS buffers are drained on panic unwind by `WriteBarrierPanicFlushGuard` (`crates/dotnet-runtime-memory/src/write_barrier.rs`), a zero-sized RAII guard placed at write sites. Its `Drop` impl flushes `WB_LOCAL_BUF` only when unwinding, while normal execution continues to batch until threshold/safepoint flush.

## HeapManager (`dotnet-runtime-memory/src/heap.rs` & `dotnet-runtime-memory/src/ops.rs`)

The `HeapManager` tracks object lifetimes, registration, and finalization:
- **Finalization**: Scans registered objects during `finalize_check` and queues unreachable ones with finalizers. In MT the shared queue is `Finalizers` (`crates/dotnet-vm/src/finalizers.rs`); see [Global finalizer completion](#global-finalizer-completion).
- **GC handles**: VM-wide handle slots are `SharedGcHandles` (`dotnet-runtime-memory/src/handles.rs`); see [Shared GC handle roots](#shared-gc-handle-roots).
- Coordinates with `dotnet-runtime-memory/src/ops.rs`, whose `HeapOps` trait extends `dotnet-vm-ops`' `MemoryOps` with `heap()`, `gc_handles()`, `has_global_pending_finalizers()` and `set_finalizer_registered(..)`. The concrete allocation paths (`new_object`, `new_vector`, `box_value`) live on the `MemoryOps` trait in `dotnet-vm-ops/src/ops.rs`.

## RawMemoryAccess (`dotnet-runtime-memory/src/access.rs`)

`RawMemoryAccess` checks owned ranges before calling the layout-specific transfer code.
Callers of unmanaged operations must supply a live, synchronized memory range.

- `check_bounds` checks the offset and width against the owner's allocation. Struct stores
  also check the length of the source value before copying from it.
- `check_read_safety` checks each reference the result will decode against the source layout
  when one is available. For typed writes, `validate_ref_integrity` requires every affected
  reference to be replaced in full with the same kind. These typed checks require aligned
  slot offsets. [Block copies](#how-references-are-recorded) can move unaligned slots.
  Validation and the write barrier use `LayoutRef::try_for_each_reference`, which includes
  a slot that begins before the range and ends inside it.
- **Interlocked alignment guards**: `compare_exchange_atomic`, `exchange_atomic`, and
  `exchange_add_atomic` check owned and unmanaged addresses before invoking atomic APIs.
  Misaligned Interlocked operations surface to managed code as `DataMisalignedException`.
  `load_atomic` and `store_atomic` instead retain the lock-guarded memcpy fallback required for
  valid misaligned volatile locations.
- **`MemoryOwner`** (defined in `dotnet-runtime-memory/src/write_barrier.rs`): `Local(ObjectRef<'gc>)` or, with multithreading, `CrossArena(CrossArenaOrigin, GcLifetime<'gc>)`. The origin retains pointer, identity and token; the lifetime token comes from a real GC context, not a foreign brand or object root. Access still requires the matching lease, object liveness and appropriate storage guard.

## FieldStorage (`dotnet-value/src/storage.rs`)

A `RwLock<FieldBytes>` protects the buffer descriptor. With `multithreading` this is a
`parking_lot::RwLock`. Otherwise the compatibility lock uses `RefCell`. Instance storage
uses an ordinary `Vec<u8>`. Statics use `FieldStorage::new_aligned`, which overallocates
and chooses an offset that satisfies the layout's alignment.

### Field access

- Typed, local and atomic field access borrows only the requested bytes. Named access uses
  the [declared field width](TYPE_RESOLUTION_AND_CACHING.md#resolution--layout--gc).
  `with_data` and `with_data_mut` borrow the whole payload, so callers must synchronize
  access to every byte. A mutable byte slice also lets its holder overwrite reference
  encodings without a layout check.
- `FieldRef::read` and `write` accept primitive values only. Construction rejects a primitive
  range that intersects an object reference or managed pointer. For `read_reference` and
  `write_reference`, the caller must establish the GC lifetime, valid encoding and any
  write barrier required by the owner. A field offset alone cannot establish these.
- `get_field_atomic` and `set_field_atomic` use `PointerAtomicOp` for an object reference
  or a one-word structure containing one. Converting the word to an integer loses the
  provenance the collector needs. Larger structures use a lock-protected byte copy.
  `set_field_atomic` rejects a width mismatch before writing. Its unsafe caller must
  provide valid reference encodings and perform any barrier required by the owner.

Static field instructions and reflection use the same storage path. The VM's
[`static_field_leaf`](../crates/dotnet-vm/src/instructions/objects/fields.rs) loads field
bytes into a temporary vector and decodes references with the CTS codec. An unmanaged
pointer field travels as a native word. The field lock cannot order access through
[raw aliases](THREADING_AND_SYNCHRONIZATION.md#cross-arena-leases-and-shared-access).

`raw_data_ptr` exposes an address. See [pointer ownership and access](#pointer-ownership-and-access)
for the caller's obligations.

## Object Representation (`dotnet-value/src/object/`)

Heap objects are represented via several layers of abstraction, split across `mod.rs`, `heap_storage.rs`, and `types.rs`:
- **`HeapStorage`**: Enum holding distinct memory models: `Vec(Box<Vector>)`, `Obj(Box<Object>)`, `Str(CLRString)`, `Boxed(Box<Object>)`, `Opaque(Option<Box<OpaqueState>>)` (the non-string variants are boxed). `Opaque` is VM-owned state with no managed type of its own: a traced `Vec<StackValue>` plus a `'static` record the VM interprets, taken back once with `ObjectRef::take_opaque`; until then the thread that allocated the object can replace a value with `ObjectRef::set_opaque_value`. Runtime-async uses it to hold the invocation of one method ([plan 40](plans/40-runtime-async.md)). Methods that await each other directly and suspend together get one object each, and each object refers to that of the method awaiting it, so whatever keeps the innermost alive keeps the chain alive ([plan 42](plans/42-direct-async-calls.md#suspension)). A frame that resumes a method with such a caller traces the caller's object through `StackFrame::async_entry`. The body of a method whose caller awaits it, or needs a task, keeps the contexts of the call there.
- **`ObjectInner`**: Wraps `HeapStorage` and unconditionally carries `owner_id: ArenaId` in all build configurations. Under `cfg(any(feature = "memory-validation", debug_assertions))` (i.e. also in all debug builds) it embeds a `magic` number (`0x5AFE_0B1E_C700_0000`).
- **`ObjectPtr`**: A transparent, Send/Sync wrapper over a raw pointer to a `ThreadSafeLock<ObjectInner>`. Used primarily for cross-arena references.
- **`ObjectRef`**: A GC-managed handle wrapping the `ThreadSafeLock`. Implements `PointerLike` and `Collect`.
- There is no .NET-style object header. `ObjectInner` holds the monitor's `sync_block_index` as an ordinary field (`0` means no sync block yet), and each `Object` carries its `TypeDescription`.

## GC Collect Trait Implementations

All types stored in the GC heap or referenced by the VES stack must implement `gc_arena::Collect`:
- **`#[derive(Collect)]`**: Used for types where automatic tracing of all fields is sufficient (e.g., `ObjectInner`). The `#[collect(no_drop)]` attribute is often used to ensure safety.
- **`static_collect!`**: Used for leaf types that contain no further GC references (e.g. primitive wrappers, basic configs).
- **Manual Implementations**: Complex types with specialized tracing logic (like cross-arena reference tracking in `ObjectRef`) or those requiring custom validation manually implement the `trace<Tr: Trace<'gc>>(&self, cc: &mut Tr)` method. The `Collect` implementations iterate through all child elements, calling `.trace(cc)` recursively to maintain the GC reachability graph.

### Tracing reference slots

`FieldStorage`, `Vector` and `FrameHomes` pass a stable base address and length to
[`TracedBlock`](../crates/dotnet-value/src/layout.rs). Only `slot` creates a Rust reference
to payload bytes. Even a temporary shared slice over a whole allocation can race with a
native write to an unrelated field.

For a field layout, `GcDesc` locates aligned and unaligned object references. The layout
also visits managed pointers and traces each origin from its metadata without resolving
the target address. Arrays repeat the element layout at each stride. A vector with no
references skips the traversal.

The owner must keep the allocation live and stable. Native code may update adjacent
scalar bytes during collection and must leave every byte of each reference slot intact
([`F11.NativeWritesNoReferences`](INVARIANT_REGISTRY.md)). See the
[concurrent write tests](plans/evidence/45-collector-raw-tracing.md#concurrent-writes).

## Upstream Crate Contributor Notes

### `gc-arena`: Mutation Token and `'gc` Branding Guarantees

**Source reference:** `gc-arena`, `Arena::mutate` and `Arena::mutate_root`.

`gc-arena` enforces memory safety through two complementary mechanisms that every contributor working near the GC boundary must understand:

#### Mutation Token (`&Mutation<'gc>`)
All GC-managed allocation and reference writes require a `&Mutation<'gc>` token, which is only issued inside an `Arena::mutate(|mutation, root| { ... })` closure. This token proves that the arena is not currently being collected and that it is valid to allocate into or update `Gc<'gc, T>` handles.

Rules:
- **Never store the `&Mutation<'gc>` token or any value derived from it outside the `mutate` closure.** The `'gc` lifetime is invariant and is scoped to the closure; Rust enforces this for safe code. Unsafe cross-arena paths must compensate manually.
- **`ThreadSafeLock<T>` and the mutation token**: In single-threaded mode, `ThreadSafeLock<T>` wraps `gc_arena::RefLock<T>` — `borrow_mut` requires a `&Mutation<'gc>` witness. In multi-threaded mode it wraps `parking_lot::RwLock<T>` and tracks mutable guards as safepoint-excluding scopes. The mutation token remains the witness that the caller is in an arena mutation context. The two code paths are gated by `#[cfg(feature = "multithreading")]` in `crates/dotnet-utils/src/gc/thread_safe_lock.rs`.
- **`ThreadSafeLock<T>` tracing** acquires a read guard with `try_read()` before tracing `T`. Managed threads cannot park while holding a mutable guard, and STW initiation while holding one is rejected. Failure to acquire the read guard is therefore a detected safepoint-protocol violation rather than an unchecked alias. This guarantee is specific to the lock wrapper's `Collect` implementation; raw-storage tracing in `FieldStorage`, static storage, and cross-arena owner-ID reads has its own STW proof.

#### `'gc` Lifetime Branding
Every `Gc<'gc, T>` handle is branded with the invariant `'gc` lifetime of the arena that owns it. This prevents handles from outliving their arena or being compared across different arenas at compile time.

Rules:
- **Cross-arena transport is not a foreign `Gc<'gc, T>`.** `MemoryOwner::CrossArena` carries a `CrossArenaOrigin` (retained pointer, identity and token) and a local `GcLifetime<'gc>` token. This token is not a foreign arena brand.
- **`GcLifetime<'gc>` forgery is prohibited.** The token has a private constructor and is only issued by `GCHandle::lifetime()` (`crates/dotnet-utils/src/gc/mod.rs`). Any code that needs to construct a `MemoryOwner::CrossArena` must obtain a real `GCHandle<'gc>` first.
- **Heap-storage access preserves the arena brand.** `ObjectPtr::as_heap_storage` and `MemoryOwner::as_heap_storage` require a `for<'a> FnOnce(&HeapStorage<'a>) -> T` closure. Because the closure must accept every arena brand, its return type cannot depend on the hidden brand or carry a storage-derived GC handle out as `'static`. The `ObjectRef::as_heap_storage` and `ObjectRef::try_as_heap_storage` siblings expose only their existing `'gc` brand.
- **Unsafe cross-arena access** requires the original live object and an exact-identity lease before dereference. `validate_magic()` and `validate_arena_id()` are diagnostic and cannot establish that a stale pointer is safe to read; it is not a substitute for the lifetime, root or generation contract.

## Accepted-Risk Boundaries

The following boundaries cannot be expressed safely through `gc-arena`'s API. They
are accepted operational risks rather than type-level guarantees.

### Cross-arena root tracing (`HeapManager::trace`)

**Source:** `HeapManager::trace` in `crates/dotnet-runtime-memory/src/heap.rs`.

- **Mechanism:** The `MarkPhaseCommand::Objects` handler (`execute_gc_command`) verifies the executing owner identity and a matching live lease, then inserts the retained pointer into that owner's `cross_arena_roots` under `mutate_root`. The root barrier makes publication visible to incremental marking; `MarkAll` clears the set through the same barrier. `HeapManager::trace` temporarily converts each pointer with `Gc::from_ptr` to trace it; it does not let that handle escape.
- **Invariant relied upon:** The producer must supply a live original object; STW prevents sweep during the fixed-point handoff, and the published root supplies reachability thereafter. The owner arena performs the installation and tracing, and a temporary conversion is an unsafe boundary, not a general foreign-brand API.
- **Limitations:** This contract relies on the coordinated protocol and caller lifetime obligations, not type-level detection. The real-VM cross-arena collection tests obtain foreign references through production field-storage encoding and decoding, covering survival, a sweep control, fixed-point payload access and bounded reclamation. This does not establish all concurrent schedules or remove the codec’s live-original-allocation contract ([evidence](pointer-provenance/INVENTORY.md#finding-to-work-map)).
- **Scope:** Multithreading only; the single-threaded configuration has no `cross_arena_roots`.

### Shared GC handle roots

`SharedGcHandles` retains provenance-preserving object pointers in VM-wide slots. During a
collection, each owner traces its own normal and pinned targets; its short weak targets are
cleared after marking and before any arena finalizes. Long weak targets are cleared by their
owner after all promoted roots have been traced. For dependent slots, key owners activate live keys in a
shared fixed point, value owners trace activated values, and key owners clear dead pairs before
finalization. Null keys are cleared in the same phase.
The MarkAll root barrier runs after mutators park, so publications made during an earlier
incremental mark are retraced, as with the shared reflection registry. In single-threaded builds,
handle operations run inside the executor's `mutate_root` calls, whose root barrier likewise
forces the shared table to be retraced before marking completes. Retired owners continue
to participate in collections. A mutator retrieving a slot must root its result before its
next safepoint; the slot lock alone is not an arena lease or a lasting root after removal.

### Shared reflection roots

Under `multithreading`, `SharedReflectionRegistry` publishes canonical type, method, field,
property and assembly objects for their existing reflection cache keys. Shared reflection objects
and canonical strings (literals, `String.Empty` and interned strings, plan
[22](plans/22-string-interning.md)) are homed in the arena of the canonical service thread, which
lives until shutdown. A non-owner activation requests a missing object from the
[canonical allocation service](THREADING_AND_SYNCHRONIZATION.md#canonical-allocation-service) with
a plain-data key, suspends, and retries the rooted table lookup when the service completes. Every `CallStack` traces the shared tables alongside `StaticStorageManager`.
Its retained object pointers are converted to temporary handles for `ObjectRef::trace`, which
marks owner-local objects and records foreign objects for the cross-arena fixed point. Local
reflection caches also trace their handles, including foreign ones. Publication happens between
safepoints. An arena owning a published canonical object stays nonempty and registered through
shutdown; empty retired arenas follow the [release protocol](THREADING_AND_SYNCHRONIZATION.md#managed-worker-lifecycle-and-process-exit). The explicit
`String.Intern(existingObject)` winner is the approved exception: the table retains that exact
input, so its original live-object arena also remains retained through shutdown. No general string
allocator migration or copying at retirement is used.
The table and its pointers must not outlive that arena-retention contract.

The support `RuntimeType`, method, constructor and field wrappers hold native-sized registry
indices, written before publication. Property wrappers hold managed references to their name,
accessors and types, initialized in the owning arena before publication; those references are
traced normally, including across arenas. Runtime assemblies are allocated without running a
constructor and their resolution is kept in a shared reverse map, published before the object
becomes visible. These VM-initialized fields contain no per-arena GC handles. Assigning a
foreign object's sync-block index uses the object lock without a foreign-arena write barrier:
that assignment changes only a scalar and adds no GC references. Ordinary reference stores use
the memory-access write barrier.

### Cross-arena owner-ID read (`ObjectRef::trace`)

**Source:** the `Collect` implementation for `ObjectRef` (`ObjectRef::trace`) in `crates/dotnet-value/src/object/mod.rs`.

- **Mechanism:** When `get_currently_tracing()` identifies the tracing arena, `Gc::as_ptr(h)`
  yields a raw pointer to the referenced arena's `ThreadSafeLock<ObjectInner>`. During `trace`,
  the pointer is dereferenced without acquiring the lock to read the immutable `owner_id` field
  and determine whether to record a cross-arena reference.
- **Invariant relied upon:** Stop-the-world (STW) has stopped every mutator before `trace` runs,
  so the owning arena is stopped and cannot be freed during this read. `ObjectInner::new` writes
  `owner_id` once at construction; the field is immutable thereafter.
- **Unowned-write sentinel:** `MemoryOwner::owner_id` (`dotnet-runtime-memory/src/write_barrier.rs`)
  and `RawMemoryAccess::write_value_internal` (`dotnet-runtime-memory/src/access.rs`) use
  `ArenaId::INVALID` for a write with no GC-managed owner;
  `WriteBarrierRecorder` skips object-reference and managed-pointer tracking for an `INVALID`
  recorder. The sentinel is recorder-local and is never stored in an object's `owner_id`, so the
  construction and immutability invariant above remains accurate.
- **Violation detection:** The `// DANGER:` comment at the dereference identifies the dangling
  pointer window. There is no runtime assertion or lock acquisition that detects a violation; if
  tracing ran while the owning arena exited, the read would be a use-after-free.
- **Scope:** This path is compiled only with `cfg(feature = "multithreading")`; the
  single-threaded configuration has no cross-arena tracing.

<a id="runtime-handle-value-layout-override"></a>
### Runtime-handle `_value` layout override

**Source:** `crates/dotnet-runtime-resolver/src/layout.rs` (`LayoutFactory::collect_fields`) and
`crates/dotnet-assemblies/src/support_contract.rs` (`AssemblyLoader::support_slot_id_for_field`).

- **Mechanism:** The support assembly declares `_value` as ECMA-335 `nint` on
  `RuntimeTypeHandle`, `RuntimeFieldHandle`, and `RuntimeMethodHandle`, preserving their public
  `IntPtr Value` API. The VM actually serializes an `ObjectRef` into each of those fields. After
  load-time validation of their generated semantic IDs (`RuntimeTypeHandleValue`,
  `RuntimeFieldHandleValue`, and `RuntimeMethodHandleValue`), the layout factory deliberately
  classifies only those IDs as `Scalar::ObjectRef`. The ID lookup is bound to the loader's exact
  support `TypeDescription`, rather than a type name, so a same-named user type cannot select the
  override. The normal layout GC descriptor consequently visits the embedded reference.
  `RuntimeTypeHandle.ToIntPtr` returns zero for null or the runtime type index plus one.
  The constructor resolves that token back to a runtime type before storing its reference.
- **Why this is an accepted boundary:** The managed signature and Rust representation intentionally
  differ, a fact the type system cannot express. Changing the C# field to `object` would break the
  BCL-compatible `IntPtr` surface; a separate GC handle table or explicit per-object rooting would
  be a substantially larger and more fragile subsystem.
- **Invariant relied upon:** The validated support-slot registry limits the override to the three
  generated IDs above. Every write through a handle slot must serialize an `ObjectRef`.
  The generated accessors expose that type alone. `Delegate._method` has its own
  native-integer slot, `DelegateMethodIndex`, which stores a method index.
- **Violation detection:** The `runtime_handle_value_slots_use_object_ref_layout` unit test checks
  all three support descriptors for both `Scalar::ObjectRef` field layout and a matching GC
  descriptor entry. The support-contract test round-trips a non-null reference and checks
  that the storage refuses a `usize` field at the same offset. The `F2.HandleValueOverride`
  invariant, generated contract validation and descriptor lookup prevent the override
  from applying to a same-named type outside the support assembly.
- **Scope:** This is deliberately limited to the support assembly's three runtime-handle value
  types. BCL and user-assembly `nint` fields retain their ECMA-335-derived layouts.
