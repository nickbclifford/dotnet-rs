# dotnet-rs Architecture

`dotnet-rs` is a Rust-based implementation of the .NET Common Language Infrastructure (CLI), specifically the Virtual Execution System (VES), as defined in ECMA-335.

## Panic-vs-Result contribution policy

For contributor rules on when to use `panic!`/`unreachable!`/`debug_assert!`/`expect()` versus returning `VmError` (`Result` / `StepResult::Error`), see [`CONTRIBUTING.md` — Panic-vs-Result policy](../CONTRIBUTING.md#panic-vs-result-policy).

That section also documents the host-error (`VmError`) vs managed-exception (`ManagedException` / `ExceptionState`) boundary.

## Invariants

The `// SAFETY:` predicates for layout, evaluation-stack, raw-memory and P/Invoke code are stated
in the [invariant registry](INVARIANT_REGISTRY.md): `F2.DescriptorMatchesEcmaLayout`,
`F3.StableFrameHomes`, `F10.RawMemoryAccessValid`,
`F10.RawAllocationOwnership`, `F10.BorrowedStorageStable`, `F10.ArchIntrinsicPrecondition`,
`F11.CliLoadKindMatchesStorage`, `F11.PInvokeAbiAgreement`, `F11.NativeCallOperandsRetained` and
`F11.NativeLibraryLoadTrusted`.

## Crate Responsibilities

The project is divided into several crates, each with a focused responsibility:

- **dotnet-cli**: The entry point. It provides the command-line interface, test harness, and integration tests.
- **dotnet-vm**: The core VM crate. It owns the execution engine, instruction handlers/dispatch generation, GC coordinator, threading/sync runtime, and VM-local intrinsic infrastructure.
- **dotnet-vm-ops**: Foundational VES operation traits (`EvalStackOps`, `TypedStackOps`, `ExceptionOps`, `RawMemoryOps`, etc.). Runtime data types used by those traits are imported directly from `dotnet-vm-data`.
- **dotnet-vm-data**: Shared runtime data model (`StepResult`, `MethodInfo`, method/frame state, stack and exception data structures).
- **dotnet-exceptions**: Exception handling logic extracted from `dotnet-vm`. Contains the `ExceptionHandlingSystem` with the two-pass search/unwind state machine. Depends on `dotnet-vm-ops` for base traits and on `dotnet-vm-data` for runtime data types.
- **dotnet-pinvoke**: P/Invoke marshalling extracted from `dotnet-vm`. Uses `libffi` and `libloading` for native interop. Depends on `dotnet-vm-ops` for base traits and on `dotnet-vm-data` for runtime data types.
- **dotnet-runtime-resolver**: Type/method/field resolution services and layout factory implementation, consumed from `dotnet-vm` via adapters.
- **dotnet-runtime-memory**: Runtime memory access/heap services and validation helpers, consumed from `dotnet-vm` via adapters.
- **dotnet-intrinsics-core**: Core intrinsic handlers (`math`, `array_ops`) and conservative `System.Runtime.Intrinsics` capability probes.
- **dotnet-intrinsics-delegates**: Delegate intrinsic handlers and delegate invoke host seams.
- **dotnet-intrinsics-span**: Span/ReadOnlySpan intrinsic handlers and span host seams.
- **dotnet-intrinsics-string**: String intrinsic handlers and string-span host seams.
- **dotnet-intrinsics-threading**: Monitor/interlocked/threading intrinsic handlers and host seams.
- **dotnet-intrinsics-reflection**: Reflection intrinsic handlers and reflection host seams.
- **dotnet-intrinsics-unsafe**: Unsafe/marshalling intrinsic handlers and host seams.
- **dotnet-simd**: Shared SIMD byte-operation helpers with scalar fallback, used by intrinsic crates.
- **dotnet-metrics**: Standalone crate for `RuntimeMetrics` with per-cache hit/miss tracking (`CacheKind`, `CacheEvent`, `CacheStats`, `CacheStat`), serializable via `serde`.
- **dotnet-tracer**: Standalone crate for the `Tracer` subsystem. Provides guarded emit/span helpers, structured logging via the `tracing` crate with configurable output (`DOTNET_RS_TRACE`) and levels (`RUST_LOG` or `DOTNET_RS_TRACE_LEVEL`), optional JSON output (`DOTNET_RS_TRACE_FORMAT=json`), and an async flusher thread via `crossbeam-channel`.
- **dotnet-profiler**: The VM-semantic sampling profiler: per-thread guest shadow stacks, a `SIGPROF` sampler, activity scopes, events and allocation sampling. Without the `profiler` feature every entry point is an empty inline function.
- **dotnet-profiler-cli**: The `dnprof` binary, which symbolizes `dotnet-profiler` captures and exports Firefox Profiler and text views.
- **dotnet-assemblies**: Handles loading and resolving .NET assemblies. It also includes a support library of C# stubs for core types.
- **dotnet-value**: Defines the representation of all .NET values at runtime, including stack values, managed/unmanaged pointers, heap objects, and field storage layouts.
- **dotnet-types**: Implements the .NET type system, including type descriptors, method/field info, generics, and type comparison logic.
- **dotnet-utils**: Contains shared utilities like synchronization primitives, atomic access, GC-related helper types, and strongly-typed newtypes.
- **dotnet-build-tools**: Shared helpers for crate build scripts (`build.rs`) and `xtask`: deterministic input scanning and fixture hashing, and the parser for `support_slots.def`.
- **dotnet-benchmarks**: Criterion benchmark harness and fixture pipeline for end-to-end runtime performance measurement.
- **dotnet-macros** & **dotnet-macros-core**: Procedural macros used to define instructions and intrinsics concisely.

### Crate Dependency Hierarchy

Direct workspace dependencies of the main crates (`cargo metadata` is authoritative):

```
dotnet-cli         → dotnet-vm, dotnet-assemblies, dotnet-types, dotnet-profiler (+ dotnet-build-tools at build time)
dotnet-benchmarks  → dotnet-vm, dotnet-assemblies, dotnet-types, dotnet-profiler (+ dotnet-utils, dotnet-value for benches)
dotnet-vm          → every crate below except dotnet-profiler-cli, plus dotnet-build-tools and dotnet-macros-core as build dependencies
dotnet-exceptions  → dotnet-vm-ops, dotnet-vm-data, dotnet-value, dotnet-types, dotnet-profiler, dotnet-utils
dotnet-pinvoke     → dotnet-vm-ops, dotnet-vm-data, dotnet-value, dotnet-types, dotnet-tracer, dotnet-utils
dotnet-runtime-memory   → dotnet-vm-ops, dotnet-value, dotnet-types, dotnet-metrics, dotnet-utils
dotnet-runtime-resolver → dotnet-assemblies, dotnet-value, dotnet-types, dotnet-profiler, dotnet-utils
dotnet-intrinsics-*     → dotnet-vm-ops, dotnet-vm-data, dotnet-macros, dotnet-value, dotnet-types
                          (all but delegates also use dotnet-utils; reflection also uses
                           dotnet-assemblies, dotnet-intrinsics-delegates and dotnet-profiler;
                           span, string and unsafe use dotnet-simd)
dotnet-vm-ops      → dotnet-vm-data, dotnet-assemblies, dotnet-macros, dotnet-tracer, dotnet-value, dotnet-types, dotnet-utils
dotnet-vm-data     → dotnet-value, dotnet-types, dotnet-metrics, dotnet-profiler, dotnet-utils
dotnet-assemblies  → dotnet-value, dotnet-types, dotnet-profiler, dotnet-utils (+ dotnet-build-tools at build time)
dotnet-value       → dotnet-types, dotnet-metrics, dotnet-profiler, dotnet-utils
dotnet-tracer      → dotnet-utils
dotnet-metrics     → dotnet-profiler, dotnet-utils
dotnet-types       → dotnet-utils
dotnet-macros      → dotnet-macros-core
dotnet-profiler-cli → dotnet-profiler
```

## Data Flow

1. **Initialization**: `dotnet-cli` initializes the runtime, creating a `SharedGlobalState` which holds caches, the assembly loader, and the intrinsic registry.
2. **Assembly Loading**: The `AssemblyLoader` (in `dotnet-assemblies`) parses DLL files into a structured metadata format (using the `dotnetdll` crate).
3. **Execution Entry**: The `Executor` starts execution at the entry point of the main assembly.
4. **Execution and scheduling boundary**: `ExecutionEngine` uses one bounded transition driver for
   `step` and `run`. It selects eligible invocation, return, native,
   exception, or instruction work and consumes internal `StepResult` transitions until a bounded
   instruction or scheduling boundary. It polls abort and GC stop before each non-instruction action
   and every burst of at most 8 ordinary instructions, debiting each from a 32-transition quantum.
   The public driver outcomes distinguish runnable work, a requested safepoint, an identity-checked
   park ticket, a pending native call, segment completion, an unhandled managed exception, and a host failure.
5. **Instruction Set and Dispatch**: CIL instructions are categorized (arithmetic, flow, objects, etc.) and handled in `crates/dotnet-vm/src/instructions/`. `dispatch/registry.rs` only `include!`s the dispatch table that `build_support/codegen.rs::generate_instruction_table` writes to `$OUT_DIR` (see [Build-Time Code Generation](BUILD_TIME_CODE_GENERATION.md)); `dispatch/ring_buffer.rs` holds the instruction trace buffer.
6. **Method Calls and Intrinsics**:
    - Static calls resolve the target method and push a new `StackFrame`.
    - Virtual calls resolve the target with `resolve_virtual_method`, which searches the receiver's type and its ancestors and caches the result in the virtual dispatch cache (see [Type Resolution and Caching](TYPE_RESOLUTION_AND_CACHING.md)).
    - Tail calls (`tail.`) are supported in a guarded manner: when the prefix is present and the call is in a valid tail position (immediately followed by `ret`, eval stack otherwise empty, not inside an exception region, etc.), the VM replaces the current frame before dispatching the callee; otherwise it falls back to a normal call.
    - Intrinsic calls are intercepted and handled by native Rust code split across `dotnet-intrinsics-*` crates and VM-local handler modules, with registry/metadata code in `crates/dotnet-vm/src/intrinsics/`. Similar to instructions, intrinsics use a monomorphic ID-based dispatch system.
    
    (See [Delegates and Dispatch](DELEGATES_AND_DISPATCH.md) for more details on invocation paths).

### Native effects

Intrinsics that must call managed code, wait, or run a type initializer are written as `'static`
Rust futures over `VmEffects` (`crates/dotnet-vm-ops/src/effects.rs`). A future requests a managed
child with `try_call(NativeCall)` or `ensure_initialized`; the VM side
(`crates/dotnet-vm/src/stack/native_effects.rs`) keeps the activation and its progress in the traced
execution segment, runs a requested child as an ordinary frame, and resumes the future through
`advance_native_effect`. Futures hold no `Gc` handles across a suspension; see
[Cross-GC-Safe-Point Continuations](GC_AND_MEMORY_SAFETY.md#cross-gc-safe-point-continuations) and
plans [08](plans/08-async-effects.md) and [13](plans/13-async-intrinsic-api.md).

Plan 31 moved suspending VM workflows onto this protocol, so each owns its progress to exactly-once
completion: managed `newobj` retains operands and the receiver home until the constructor succeeds
and publishes one result; canonical lookups return rooted objects to literal, token, reflection and
synchronized-entry callers; synchronized entry publishes frame ownership on acquisition; and
reflection/Activator calls retain their resolved invocation through initializer waits. The shared
engine driver consumes handler transitions such as `Continue`, branch, frame installation, child
suspension and exception search internally. At a segment boundary it reports a `DriverOutcome`:
`Runnable`, `SafepointRequested`, `Parked(ParkTicket)`, `NativeCall`, `Completed`,
`UnhandledManagedException`, or `HostFailure`. Return-value validation and consumption happen while
the engine's arena mutation and roots are live; a managed exception is kept distinct from a host
error. Single-step and batched execution use the same transition consumer, and ordinary instructions
remain batched.

A `ParkTicket` is an owned, unbranded wake/recheck descriptor tied to the current segment,
activation and wait generation. The authoritative wait registration, grant, deadline, roots and
cleanup stay in the execution context; a ticket neither owns nor grants them. Each executor also owns
a sequenced host wake endpoint. The sequence is sampled before service and wait-condition probes,
then carried through ticket validation and the host wait; publication between any of those points
therefore causes another authoritative probe rather than a lost wake. The executor drops its arena
mutation before waiting, using the original absolute deadline or an indefinite wait. Abort, GC stop,
canonical and finalizer publication, pool requests, worker lifecycle changes and collection-exclusion
release notify subscribed endpoints only after publishing their state. Service startup, the idle
finalizer and canonical service threads, pool claim/idle, foreground teardown and retired-owner settlement use the same wake ticket boundary;
retired release continues to require the existing collection exclusion and drains leases only after
unlocking it. Native-effect waits and idle services do not clip deadlines or use a polling sleep; only
the separate MT stop-the-world participant-count condition retains its documented 10 ms lost-notify
recheck. A stale ticket cannot resume a suspended or replacement context, and a wake never grants
work or completes a semantic wait. The sequence/publication/handoff contract is registered as
`F6.ExecutorWakeProtocol` in the [invariant registry](INVARIANT_REGISTRY.md); the bounded-fallback
audit is in [Threading and Synchronization](THREADING_AND_SYNCHRONIZATION.md#executor-wake-protocol-and-bounded-fallback-audit).

### Dynamic code

`System.Reflection.Emit.DynamicMethod` is supported (plans [24](plans/24-reflection-emit-investigation.md)
and [25](plans/25-dynamicmethod-implementation.md)). The support assembly's `DotnetRs.DynamicMethod`
(`crates/dotnet-assemblies/src/support/DynamicMethod.cs`) records the emitted IL, and
`crates/dotnet-intrinsics-reflection/src/dynamic_method.rs` builds a one-method in-memory assembly
for it. `RuntimeFeature.IsDynamicCodeSupported` is true and `IsDynamicCodeCompiled` is false, so
LINQ expression trees run through their interpreter and System.Text.Json uses reflection accessors;
the substitutions live in `crates/dotnet-vm/src/intrinsics/linq_expressions.rs`,
`crates/dotnet-vm/src/intrinsics/app_context.rs` and the support assembly's `ObjectArrayDelegates.cs`.

## Memory and Garbage Collection

`dotnet-rs` uses a Stop-The-World (STW) garbage collector based on the `gc-arena` crate. (See [GC and Memory Safety](GC_AND_MEMORY_SAFETY.md) for an in-depth look).

- **Heap Management**: `HeapManager` handles the allocation of objects. Each executor thread has its own arena. Canonical reflection objects and interned strings are homed in the arena of the canonical service thread through the canonical allocation service (`threading/canonical.rs`, plan [14](plans/14-canonical-reflection-objects.md)); finished worker arenas are retired and reclaimed as described in [Per-Thread Arenas](GC_AND_MEMORY_SAFETY.md#per-thread-arenas).
- **GC Roots**: The evaluation stack, local variables, and static fields serve as the primary roots for GC.
- **STW Coordination**: When a GC is triggered, all threads are brought to a safe point (see [Safe Points](THREADING_AND_SYNCHRONIZATION.md#safe-points) for where they are polled). Once all threads are paused, the collector traces all reachable objects across all arenas. The GC is non-moving.
- **GcScopeGuard**: To prevent deadlocks during STW, `GcScopeGuard` must be used when holding a reference to heap-allocated data. It informs the GC that the thread is currently "busy" and cannot safely pause until the guard is dropped.
- **Collect Trait**: Every type stored on the heap or containing GC references must implement the `Collect` trait to allow the tracer to find nested references.

### Evaluation stack, locals and managed pointers

Each thread's `EvaluationStack` (`crates/dotnet-vm-data/src/stack.rs`) keeps one
`Vec<StackValue>` in its `stack` field. A frame's arguments, locals and evaluation-stack
temporaries are consecutive slots in that `Vec`; the frame's `BasePointer` records the absolute
slot index where each region starts. While an exception filter runs, the frames above the
filter's frame, their slots and all saved handler unwinds are held in one `SuspendedFilter`
record on the `FrameStack`:
`FrameStack::suspend_for_filter` moves them out and `resume_from_filter` puts them back.

A managed pointer is a `ManagedPtr` (`crates/dotnet-value/src/pointer/mod.rs`) with these fields:
a cached raw address (`_value`), the `PointerOrigin` that owns the target, the target
`inner_type`, a compact byte `offset` from the origin's base, `flags` (pinned) and a validation
`magic`. Its serialized form is `ManagedPtr::SIZE` (24) bytes. The `PointerOrigin` variants
(`Heap`, `Static`, `Unmanaged`, `FrameHome`, `Transient`, and `CrossArenaObjectRef` under
`multithreading`) and where a managed pointer may be stored are described in
[Managed pointer placement](GC_AND_MEMORY_SAFETY.md#managed-pointer-placement).

A local named by any `ldloca`, or an argument named by any `ldarga`, in its method body has a
home instead of a slot value (see [Frame-owned homes](GC_AND_MEMORY_SAFETY.md#frame-owned-homes)).
`build_method_info` selects these variables once per method instantiation and lays out their
home block (`MethodInfo::homes`); each frame owns one block (`StackFrame::homes`) under a serial
that is unique on its thread. `ldloc`, `stloc` and `ldloca` on a homed local, and `ldarg`,
`starg` and `ldarga` on a homed argument, read, write and address the home bytes. A homed
local's evaluation-stack slot holds a null placeholder that nothing reads; a homed argument's
slot keeps the original value passed in; `jmp` forwards the current home value. `ldloca` and `ldarga` on a homed
variable push a `PointerOrigin::FrameHome` byref naming the frame's serial and the home's offset.
`frame_home_window` finds the live frame with that serial and checks the range against its block before
using the address, so the block never needs rebasing and a byref to a returned frame is rejected.

`ldloca` and `ldarga` on a `TypedReference` variable are rejected with
`InvalidProgramException` under the runtime's strict ECMA policy. Ordinary typed-reference
values retain their specialized stack representation and descriptor ownership.

Every supported frame-variable address uses a stable home (`F3.StableFrameHomes`); value-type
constructor receivers use additional caller-owned homes. See
[Frame-owned homes](GC_AND_MEMORY_SAFETY.md#frame-owned-homes) for the full contract.

### Frame-local `localloc` storage

Each active method's `MethodState` owns the `localloc` blocks it requested; they do not move and
are released with the frame. The allocation, limit and lifetime contract is in
[GC and Memory Safety](GC_AND_MEMORY_SAFETY.md#frame-owned-localloc-allocations).

## Threading Model

The VM supports multi-threading (feature-gated via `multithreading`). For detailed mechanics, see [Threading and Synchronization](THREADING_AND_SYNCHRONIZATION.md):

- **Thread Manager**: Manages the lifecycle of managed threads and coordinates STW pauses.
- **Workers and events**: `threading/pool.rs` and `threading/workers.rs` run managed `Thread` and ThreadPool work on executor workers; `threading/wait_objects.rs` implements wait handles (events, mutexes and semaphores); `threading/canonical.rs` is the canonical allocation service.
- **Safe Points**: Execution polls for a pending GC between instruction batches and inside long-running intrinsics; see [Safe Points](THREADING_AND_SYNCHRONIZATION.md#safe-points).
- **Synchronization**: .NET `Monitor` (lock/unlock) is implemented using `SyncBlockManager`, providing thread-safe access to objects with monitor-style semantics. `sync/threaded.rs` and `sync/single_threaded.rs` hold the two implementations.

Each executor's `CallStack` owns `ArenaLocalState` for arena/thread-private heap, reflection, and cached P/Invoke last-error state; cross-thread services remain in `SharedGlobalState`.

## Exception Handling

`dotnet-rs` implements the ECMA-335 structured exception handling (SEH) model using a two-pass approach.
- **State Machine**: Exception processing is modeled as a state machine (`None` → `Throwing` → `Searching` → (`Filtering` →) `Unwinding` → `ExecutingHandler` → `None`); see [Exception Handling](EXCEPTION_HANDLING.md#state-machine).
- **Filter Clauses**: Support for dynamic `filter` blocks that run user CIL code during the search phase.
- **Unwinding**: The `leave` instruction and exception unwinding properly execute `finally` and `fault` blocks.
- **Extracted Crate**: The exception handling system (`ExceptionHandlingSystem`) lives in `dotnet-exceptions`, while the exception/stack data model lives in `dotnet-vm-data` and is imported from there directly.

See [Exception Handling](EXCEPTION_HANDLING.md) for full details on the state machine and unwinding process.

## Type System and Layout

For more details on caching and resolution pipelines, see [Type Resolution and Caching](TYPE_RESOLUTION_AND_CACHING.md).

- **Type Resolution**: Types are resolved lazily. `ResolutionContext` manages the scope of resolution, including generic parameters.
- **Layout Calculation**: The resolver-owned `LayoutFactory` computes the physical memory layout of objects and value types, including field offsets and GC descriptors (which fields are references).
- **VM Ownership Boundary**: `dotnet-vm` uses `VmResolverService` as its VM-owned resolution facade; the free functions in `dotnet-vm/src/layout.rs` delegate layout requests to the resolver-owned layout engine.
- **Generics**: Generic types and methods are instantiated on-demand, with metadata specialized for the specific type arguments.

### Support-assembly slot annotation policy

The embedded C# support assembly has three intentionally separate field/metadata concepts:

1. **Ordinary managed fields** implement normal C# state (including async/task state). They may
   carry `[UsedImplicitly]`, but Rust neither assigns them a storage-ABI ID nor accesses them
   through the support-slot registry.
2. **Stub attribute schema** is metadata used to map a support type to its BCL name. Its
   `[Stub(InPlaceOf = "...")]` named argument is validated as the exact `StubAttribute` schema
   and is not a storage slot.
3. **Runtime storage slots** are the fixed set of fields Rust reads or writes, one per row of
   [`support_slots.def`](../crates/dotnet-assemblies/support_slots.def). Each has both
   `[RuntimeSlot(RuntimeSlotId.<SemanticId>)]` and `[UsedImplicitly]` annotations. The implication
   is one-way: every runtime slot must be marked `UsedImplicitly`, while an ordinary managed field
   need not be a runtime slot.

`crates/dotnet-assemblies/support_slots.def` is the single declarative storage-ABI contract. It
assigns stable, dense semantic `RuntimeSlotId` values (existing IDs must never be renumbered),
declaring `WellKnown` owners, field names/staticness, exact ECMA-335 signatures, storage shapes,
and the allowed typed or layout-only views. The loader validates the generated-ID constructor,
each ID's unique presence, placement, staticness, and exact signature before registering a slot.
It then binds every ID to its exact resolved `TypeDescription`; downstream access is by ID and
descriptor identity, not a type/field-name lookup. A same-named user type therefore cannot obtain
support-assembly behavior.

`SupportSlotOps`, generated from that contract, is the only Rust accessor surface for these
fields. The three runtime-handle `_value` IDs have their documented `ObjectRef`/`usize` views;
the Span and ReadOnlySpan fields expose separate generated IDs and layout-only accessors, with
bounded convenience helpers only where code accepts either span representation. Reflection wrapper
index reads and writes select the same validated typed slot by canonical wrapper name, without
caching the storage-bound field reference. This contract does not apply to metadata-driven BCL or user-assembly layout probes. `[UsedImplicitly]` methods
remain runtime entry points rather than storage slots.

### Descriptor Ownership Model

Metadata descriptors are index-based and do not own their metadata:

- `ResolutionS` is a `Copy` pair of raw pointers, to the `Resolution` and to the `MetadataArena` that owns it. It takes no reference count.
- `TypeDescription` stores `(ResolutionS, TypeIndex)` and is `Copy`.
- `MethodDescription` stores `(parent, parent_generics, MethodMemberIndex)` so accessors/events are represented without raw pointer identity tricks. It is not `Copy` because `GenericLookup` holds an `Arc`.
- `FieldDescription` stores `(parent, index)` and is `Copy`.

A member's resolution is its declaring type's: `MethodDescription::resolution()` and
`FieldDescription::resolution()` return `parent.resolution`.

The `AssemblyLoader` owns every arena (its own and one per registered `DynamicMethod`) and must
outlive every dereference of a descriptor (`F9.MetadataArenaOutlivesDescriptors`); using a
descriptor after its loader is dropped is unsupported. Builds with the `memory-validation` or
`metadata-validation` feature (through `dotnet-types/handle-validation`) and Miri builds check the
rule: each arena has a leaked liveness slot that its drop clears and every dereference asserts.
Release builds without those features do no per-dereference work. Thread-local descriptor caches
outlive any one loader, so they compare a `MetadataEpoch` (a process-wide count of dropped arenas)
on each access and empty themselves when it has moved.

## Trait Architecture

The core VES trait tower is split between `dotnet-vm-ops` and `dotnet-vm` to
avoid circular dependencies. Intrinsic crates extend the lower layer with
crate-local composite host traits: they depend on `dotnet-vm-ops`, never on
`dotnet-vm`.

### Base Traits (`dotnet-vm-ops/src/ops.rs`)
Foundational traits that instruction handlers and intrinsics can target without depending on `dotnet-vm`:
- `EvalStackOps`, `TypedStackOps`, `LocalOps`, `ArgumentOps`, `VariableOps`
- `ExceptionOps`, `RawMemoryOps`, `ThreadOps`, `LoaderOps`
- `MemoryOps`, `ResolutionOps`, `ReflectionOps`, `TypeLayoutOps`
- `VesBaseOps`, `VesInternals`, `ExceptionContext`, `PInvokeContext`
- `SpanBaseOps`, `ThreadingBaseOps`, `ReflectionBaseOps`, `UnsafeBaseOps` (base capability aliases extended by their corresponding intrinsic crates)

### Extended Traits (`dotnet-vm/src/stack/ops.rs`)
VM-specific extensions (all `Vm`-prefixed) that add resolver, shared state, and reflection capabilities on top of the base traits:
- `VmStackOps` (extends `StackOps` with frame access and slot operations)
- `VmRawMemoryOps` (extends `RawMemoryOps` with address resolution and `localloc`)
- `VmResolutionOps` (extends `ResolutionOps` with `ResolutionContext`)
- `VmReflectionOps` (extends `ReflectionOps` + `IntrinsicDispatchOps` + `ReflectionLookupOps`)
- `VmLoaderOps` (extends `LoaderOps` with `VmResolverService` and `SharedGlobalState`)
- `VmStaticsOps` (`StaticStorageManager` access)
- `VmCallOps` (VM-local frame construction and method dispatch)
- `RuntimeAsyncOps` (suspending and resuming the frames of runtime-async methods)
- `VesOps`: The unified trait combining `PInvokeContext + VmStackOps + VmRawMemoryOps + VmResolutionOps + VmReflectionOps + EnumInfoCacheOps + VmLoaderOps + VmStaticsOps + ThreadOps + VmCallOps + RuntimeAsyncOps` plus `NativeIntrinsicHost` (the native-effect entry from `dotnet-vm-ops`), `VmManagedPtrDecodeCacheOps`, `VmSimdIntrinsicHost` and the composite host traits defined by the `dotnet-intrinsics-*` crates. These crate-level composites (`IntrinsicStringHost`, `DelegateInvokeHost`, `ReflectionIntrinsicHost`, `SpanIntrinsicHost`, `ThreadingIntrinsicHost` and `UnsafeIntrinsicHost`) are the names bound directly in `VesOps`; the corresponding `*BaseOps` aliases remain in `dotnet-vm-ops`. `VesOps` is the primary generic bound for instruction handlers.

Intrinsic handlers read a callee's generic slots through `MethodDescription::own_method_arg`
and `MethodDescription::own_type_arg`, which check the declaring metadata arity before consulting
the call lookup.

### Usage Pattern
```rust
pub fn handle_instruction<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    instr: &Instruction,
) -> StepResult {
    let value = ctx.pop_i32();
    ctx.push_i32(value * 2);
    StepResult::Continue
}
```

## Assembly Isolation and Load Contexts

`dotnet-rs` uses a single global **Assembly Load Context** (represented by the `AssemblyLoader` in `SharedGlobalState`).

- **Single Namespace**: All assemblies are loaded into a single global namespace. Loading multiple versions of the same assembly name is not supported and will result in a version mismatch error (if strict versioning is enabled) or a warning.
- **Global Statics**: A single `StaticStorageManager` in `SharedGlobalState` holds static fields, so they are shared across all threads and assemblies; `[ThreadStatic]` fields get separate storage per thread.
- **Application Domain**: The current architecture effectively implements a single, process-wide Application Domain (the "Default Domain").

### Future Considerations

If isolation between multiple applications or plugins is required:
1. **Multiple Loaders**: The `AssemblyLoader` can be instantiated multiple times to create distinct load contexts.
2. **Context Association**: The VM would need to be updated to associate each `StackFrame` or `Thread` with a specific load context to correctly resolve cross-assembly references.
3. **Static Isolation**: To support full ECMA-335 AppDomains, `StaticStorageManager` would need to be moved from `SharedGlobalState` to a per-domain structure.
