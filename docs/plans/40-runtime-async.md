# Execute runtime-async methods

**Status:** In progress; slices 1 and 2 done
**Outcome:** A method with `MethodImplAttributes.Async` (0x2000) runs correctly however it is reached, by
suspending and resuming its interpreter frames; framework async methods on .NET 11 and user code built
with `runtime-async=on` match `dotnet` in differential fixtures; and no CoreCLR continuation internals
(`Continuation`, `AsyncSuspend`, `TailAwait`, `RuntimeAsyncTask`) are executed or emulated.

**Dependencies:** plan 30 (invocation and return destinations), plan 02 (frame homes), plan 15 (CoreLib's
`Task` and thread pool run as IL). dotnetdll 0.5.2, the workspace dependency, decodes the flag as
`Method::runtime_async`.

## Problem

.NET 11 compiles framework `async` methods without state machines. The method keeps its `Task`-shaped
signature, carries impl flag 0x2000, and its IL returns nothing or the bare `T`; awaits are calls to
`System.Runtime.CompilerServices.AsyncHelpers`. 901 framework methods carry the flag in 11.0.1 against 10
in 10.0.16 ([CoreLib diff, F1](evidence/corelib-10-vs-11.md)).

The VM ignores the flag; dotnetdll exposes it as `Method::runtime_async` and nothing reads it. Observed
on `ae6a8054`
([evidence](evidence/40-runtime-async.md)):

- An app built for net10.0, run on the 11.0.1 framework, fails at the first framework method that has to
  suspend: `Missing intrinsic implementation for method: static void
  System.Runtime.CompilerServices.AsyncHelpers::TailAwait()`.
- An app built for net11.0 with `runtime-async=on` fails on its first async call: the callee's raw `int`
  is returned as the `Task<int>`. Nothing checks this; a consumer that stored the value instead of
  dereferencing it would carry a wrong value.
- `MethodInfo.MethodImplementationFlags` cannot report `Async`.

The 2026-12-15 fixture sweep on 11.0.0 passed because no fixture calls a framework method that became
runtime-async (the CoreLib diff grepped the fixtures for them and found none).

## Where the boundary sits

CoreCLR implements the feature in the JIT: every async method gets a second entry point that takes and
returns a `Continuation`, and CoreLib's `AsyncHelpers` holds the private half of that protocol
(continuations allocated from a `MethodTable*` at JIT-chosen offsets, resumed through `ResumeInfo*`
function pointers, three intrinsics whose IL throws, one QCall). Emulating any of it would bind the VM to
CoreLib private layout that already changed between 10 and 11.

The public contract is small and stable across both majors: the 0x2000 flag, and twelve public
`AsyncHelpers` members. Outside the type, CoreLib 11 calls only the `Await` overloads (127 call sites).
The VM takes over at exactly those two points and owns everything between them:

1. **The flag.** Invoking a 0x2000 method produces the `Task`/`ValueTask` its signature promises.
2. **The type.** `DotnetRs.AsyncHelpers` replaces `System.Runtime.CompilerServices.AsyncHelpers` whole
   (`[Stub(InPlaceOf = ...)]`), with ordinary managed bodies for the twelve public members. None of
   CoreLib's private members remain reachable.

An interpreter does not need the continuation transform. Its frames are already heap data; suspending an
async method is detaching its frames from the stack, and resuming is putting them back. The task, the
scheduling of the continuation, execution-context flow, synchronization-context capture and the
exception-to-task mapping are delegated to `AsyncTaskMethodBuilder` and `AsyncTaskMethodBuilder<T>`,
the public types compiler state machines use, which already run correctly here as IL.

## Design

### Managed side (support assembly)

```csharp
// One per started async method; AsyncActivation is the same over AsyncTaskMethodBuilder and ResumeVoid.
sealed class AsyncActivation<T>(object frames) : IAsyncStateMachine
{
    public AsyncTaskMethodBuilder<T> Builder = AsyncTaskMethodBuilder<T>.Create();
    // `frames` holds the detached frames while suspended; VM-owned, opaque to managed code.

    public void MoveNext()
    {
        T result;
        try { result = RuntimeAsync.Resume<T>(frames); }             // InternalCall
        catch (Exception e) { Builder.SetException(e); return; }
        Builder.SetResult(result);
    }
}
```

Slice 3 adds the suspended outcome: what the body is waiting for (an `Awaiting` object that knows its
awaiter type and calls `Await[Unsafe]OnCompleted`), and a way for `MoveNext` to tell "returned" from
"suspended".

`RuntimeAsync.StartTaskOf<T>(object frames)`, `StartTask`, `StartValueTaskOf<T>` and `StartValueTask`
create the activation, call `Builder.Start(ref activation)` (which saves and restores the execution and
synchronization contexts around the first `MoveNext`, as CoreCLR's entry thunk does) and return
`Builder.Task`, wrapped in a `ValueTask` for the two `ValueTask` shapes. The four have distinct names so
the VM finds each by name; it caches them once per VM (`SharedGlobalState::async_start_methods`).

`DotnetRs.AsyncHelpers` is written against public API only:

```csharp
public static T Await<T>(Task<T> task)
{
    var awaiter = task.GetAwaiter();
    if (!awaiter.IsCompleted) RuntimeAsync.Suspend(new Awaiting<TaskAwaiter<T>>(awaiter));   // slice 3
    return awaiter.GetResult();
}
public static void UnsafeAwaitAwaiter<TAwaiter>(TAwaiter awaiter) where TAwaiter : ICriticalNotifyCompletion
    => RuntimeAsync.Suspend(new Awaiting<TAwaiter>(awaiter));
```

The configured overloads go through `configuredAwaitable.GetAwaiter()`, which carries the
`ConfigureAwait` options. `AwaitAwaiter` uses an `INotifyCompletion` variant of `Awaiting` that
registers with `AwaitOnCompleted`. `HandleAsyncEntryPoint` is `task.GetAwaiter().GetResult()`, as in
CoreLib. The helper frames are marked `[StackTraceHidden]`.

### VM side

Three operations, all total: they complete or throw a managed exception, and none falls back to IL.

**Invoke.** `MethodInfo` gains `async_return: Option<AsyncReturn>` (`Task`, `TaskOf`, `ValueTask`,
`ValueTaskOf`), computed once from the flag and the signature under the specification's validity rules.
A flagged method that is invalid (also `Synchronized`, vararg, byref return, wrong return type) keeps
`None` when the specification says the flag has no effect and throws `InvalidProgramException` when it
says the combination is invalid. `install_invocation_frame` takes a `FrameEntry` (`Call`, `EntryPoint`,
`AsyncBody`). For `Call` and `EntryPoint` on a method with `Some(kind)` it does not build the body's
frame: `start_async_invocation` (`crates/dotnet-vm/src/stack/runtime_async.rs`) moves the arguments off
the evaluation stack into a new holder object, leaves the holder in their place and installs the
matching `RuntimeAsync.Start*` frame with the original return destination. Both
`call_frame_with_invocation` and `entrypoint_frame` go through `install_invocation_frame`, so `call`,
`callvirt`, delegates, reflection `Invoke`, VM-initiated calls and segment entry points (an `async
Main`, a thread start, a finalizer) all behave the same. A method that has not started is a suspended
activation with no frame yet: the holder's record is `AsyncStart { method, generics }` and its values
are the arguments. Capturing before the frame exists avoids building a frame only to tear it down;
slice 3 adds the mid-body record beside it.

**Resume** (`T RuntimeAsync.Resume<T>(object frames)`, `void ResumeVoid(object frames)`). Takes the
state out of the holder, pushes the arguments back and installs the body's frame with
`FrameEntry::AsyncBody`, whose return destination is the `Resume` call site. The body's `ret` therefore
delivers its value as `Resume`'s own return value, through the ordinary `return_frame` path; the one
difference from a sync method is that the body's return shape comes from
`MethodInfo::body_returns_value()` (`T` or nothing) and not from the declared task type. An exception
that leaves the body unwinds into `MoveNext`'s `catch` by the ordinary rules; no async-specific
unwinding exists. Resuming a holder whose state was already taken is an internal error.

**Suspend** (`RuntimeAsync.Suspend(awaiting)`). Finds the innermost `Resume` in the current execution
segment, detaches every frame between it and the `Suspend` call (the body and the `AsyncHelpers` stub that
called `Suspend`), stores the frames and `awaiting` in the activation, and completes that `Resume` with
`false`. When the frames are later resumed, `Suspend` returns to the stub, which calls `GetResult()` and
returns into the body.

Detaching before registering is what makes the multithreaded case safe: the continuation can run on
another thread as soon as `Register` is called, and by then the frames are already in the activation.

### Activation state

The detached state lives in a heap object of its own, `HeapStorage::Opaque(Option<Box<OpaqueState>>)`
in `dotnet-value`:

```rust
pub struct OpaqueState<'gc> { pub values: Vec<StackValue<'gc>>, pub record: Arc<dyn Any + Send + Sync> }
```

`values` is traced like any other object payload; `record` is VM-defined, holds no GC references and
says how to read the values (`AsyncStart` today). `dotnet-value` cannot name `StackFrame`, which is why
the record is erased. The `Option` is the lifecycle: `Some` while suspended, `None` once
`ObjectRef::take_opaque` has handed the state to a `Resume`. Running and finished are not told apart
because nothing asks. Type queries on a holder answer `System.Object`, it has no fields or bytes, and
managed code only ever passes it back to `Resume`.

The state is reachable only through the activation object, so an await that never completes is
collected with its task. A VM-side table rooted by the arena would keep every abandoned activation
alive (frame → task → activation → table). Frames are resumed on whichever thread the builder
schedules, so the holder is valid across arenas the way any shared object is; values taken out on
another thread are re-branded with `StackValue::resurrect`, and `take_opaque` writes without the
owner's barrier because it only removes children (`F1.GcHandleRooted`, `F11.OpaqueStateThreadSafe`).

### What survives a suspension

- Arguments, locals and the evaluation stack of every detached frame, with their values. Roslyn leaves
  operands on the stack across `call AsyncHelpers::Await` (evidence, program B), so the stack is kept
  even though the draft specification is silent about it.
- Byref values, byref-like values and pinned locals are zeroed in every detached frame, wherever they
  sit (locals per the specification; arguments and stack slots by the same rule, since they would point
  into a stack range that no longer exists). A later read faults with `NullReferenceException`. Locals
  whose address was taken live in frame homes, which move with the frame.
- A frame with `localloc` blocks, or one suspended inside a `catch`, `filter`, `finally` or `fault`
  handler, throws `InvalidProgramException` from `Suspend`; the specification forbids both. A suspension
  inside a `try` block needs nothing special: protection is a function of the instruction index.
- `Suspend` with no enclosing `Resume`, or with a native activation between the two, throws
  `InvalidOperationException`. This is the "helper called outside an async method" case; what CoreCLR
  does there is unspecified and is checked in slice 3 before the exception type is fixed.

### Not in this design

- **Direct async-to-async calls.** CoreCLR recognises `call M; call Await` and calls M's continuation
  entry without allocating a task. Here M always produces a task, as compiler state machines do on .NET
  10. Because `Suspend` already detaches a range of frames, the fused form can be added later (the body
  of M runs as a plain callee and is captured with its caller) without changing the model. It is a
  performance item and waits for a measurement.
- **Deferred activation.** Every invocation of an async method allocates the activation and the frame
  payload, including methods that never suspend; a compiler state machine allocates nothing on that
  path. Running the body in place and materialising the activation at the first `Suspend` removes the
  cost and is likewise deferred to a measurement (slice 5).

## Scope

In: the flag in dotnetdll and `MethodInfo`; the invocation, resume and suspend operations; the
`AsyncHelpers` replacement and `RuntimeAsync` support types; `MethodImplementationFlags` reporting
0x2000; a fixture lane that builds for net11.0 with `runtime-async=on` and runs on the .NET 11 shared
framework.

Out: debugger and profiler notifications (`AsyncDebugger`, `AsyncProfiler`, `AsyncInstrumentation`);
async frames in `Exception.StackTrace` (`AddContinuationToExInternal`); `PoolingAsyncValueTaskMethodBuilder`
semantics; making the .NET 11 framework the default (README ".NET 11 class library" keeps owning that).

## Slices

1. **Flag and failure mode.** Done. dotnetdll 0.5.2 decodes the flag as `Method::runtime_async`.
   `build_method_info` classifies a method once into `MethodInfo::async_return:
   Option<AsyncReturn>` (`Task`, `TaskOf`, `ValueTask`, `ValueTaskOf`): `Some` for a flagged CIL
   body whose declared return type, before substitution, is one of CoreLib's four task types;
   `TypeResolutionError::InvalidAsyncMethod` (`InvalidProgramException`) for the flag combined with
   `Synchronized` or a vararg signature; `None` otherwise. `MethodImplementationFlags` reports 0x2000 (checked against `dotnet`
   on a `runtime-async=on` build).

   Two findings for later slices:
   - An `InPlaceOf` stub does not redirect references made from inside CoreLib. `locate_type` leaves a
     TypeDef token on CoreLib's own definition, and `locate_method` redirects a MethodDef call to the
     stub for `System.Array.Copy` and `System.RuntimeType` only
     (`crates/dotnet-assemblies/src/resolution.rs`). CoreLib 11's 127 `Await` call sites are MethodDef
     calls, so slice 3 has to add `System.Runtime.CompilerServices.AsyncHelpers` to that redirect;
     TypeRef calls from other assemblies and from user code already reach the stub.
   - CoreCLR is stricter than the draft spec about a flagged method that does not return a task type:
     outside CoreLib it fails the type load (`IDS_CLASSLOAD_BADFORMAT`, `methodtablebuilder.cpp`),
     where the spec says the flag has no effect. The VM follows the spec and runs the method as
     sync. The C# compiler cannot produce such a method (CS9330).
2. **Start and resume one frame.** Done: the `Opaque` heap variant, `Invoke` and `Resume` as
   described under Design, and `DotnetRs.AsyncHelpers` with its twelve public members. An await of
   something already complete returns `GetResult()`; an await of anything else calls
   `RuntimeAsync.Suspend()`, which until slice 3 throws `PlatformNotSupportedException` ("A
   runtime-async method awaited an operation that had not completed."), so the task faults instead
   of the VM failing. The stub was pulled forward from slice 3 because CoreLib's own `Await`
   throws through continuation machinery that cannot run here. Async methods that never await
   anything incomplete match `dotnet` 11.0.1 ([evidence](evidence/40-runtime-async.md#slice-2)),
   including a throw before the first await (faulted task, the call does not throw) and
   `OperationCanceledException` (canceled task).

   Differences from the design this plan first described: `Resume` returns the body's value
   directly and there are two activation classes, where the plan had one generic class and
   `Resume(activation, ref result) -> bool`; the unstarted method is captured as its arguments, not
   as a frame at instruction 0; and the lifecycle is the holder's `Option`, not a three-state enum
   on the activation.

   Tests: `runtime_async_tests.rs` runs a `Task<int>` body and a throwing `Task` body from
   in-memory metadata against the installed framework; `object_tests::opaque_state_is_taken_once`
   in `dotnet-value` covers the heap variant and runs under the `miri-value` job. Slice 3 owes the
   Miri coverage for frames detached mid-body with homes.
3. **Suspend.** `RuntimeAsync.Suspend`, the mid-body frame record, the CoreLib-internal `AsyncHelpers`
   redirect, zeroing and the
   `InvalidProgramException` cases. Exit: programs A and B from the evidence match `dotnet` on 11.0.1
   in single-threaded and multithreaded builds.
4. **Fixture lane.** `scripts/build_fixtures.sh` and the test harness gain a net11.0 `runtime-async=on`
   project and run its fixtures with the 11.x shared framework when one is installed; CI runs them.
   Fixtures: sync completion; suspension with a non-empty evaluation stack; await in `try` with `catch`
   and `finally`; exception before and after the first suspension; cancellation; `AsyncLocal` flow in
   and not out; `ConfigureAwait(false)`; custom awaiter through `AwaitAwaiter` and `UnsafeAwaitAwaiter`;
   struct instance method; generic method and generic type; virtual and interface dispatch where one
   implementation is runtime-async and another is a state machine; delegate and `MethodInfo.Invoke`;
   an abandoned await collected by the GC; resumption on a pool thread; and the framework paths
   `StreamReader.ReadLineAsync`/`ReadToEndAsync`, `Stream.CopyToAsync`, `SemaphoreSlim.WaitAsync` and
   `File.ReadAllTextAsync`.
5. **Measure.** Compare an await-heavy fixture built both ways on the same framework (state machines
   against runtime-async), split by completes-synchronously and suspends. Decide from the numbers
   whether deferred activation or direct async-to-async calls are worth a follow-up plan.

Each slice runs the five clippy lanes, the three nextest lanes, `scripts/check_doc_drift.sh` and
`scripts/check_provenance_lints.sh`. Slices 2 and 3 add Miri coverage for detaching and reinstalling
frames with homes.

## Verification

- Differential fixtures from slice 4 match `dotnet` on 11.x; the existing net10.0 fixtures are unchanged
  on 10.x.
- `native_reachability` (`crates/dotnet-vm/src/intrinsics/metadata/tests/`) shows no `AsyncHelpers`,
  `Continuation` or `RuntimeAsyncTask` native as reachable on the .NET 11 metadata.
- A metadata test lists every `AsyncHelpers` member referenced from the framework assemblies of both
  majors and asserts the replacement defines it, so a later CoreLib that calls a new member fails in CI
  instead of at run time.
- Unit tests for `Resume` on each `ActivationState` and for each `Suspend` rejection.

## Decisions for the maintainer

1. **Per-call task now, fusion later.** The design allocates a task per async call, matching .NET 10
   state-machine behaviour and differing from CoreCLR 11 in allocation count and in the stack trace of an
   exception that crosses an await. Recommended, because every other choice needs the call-site pattern
   recognised before anything works.
2. **Zeroing on suspension only.** The draft says byrefs are cleared after a suspension point "even if
   the method continued executing synchronously". The design zeroes only when frames are detached.
   Roslyn never reads such a local after an await, so no compiled program can tell; hand-written IL could.
   Recommended, with a README "Not yet planned" entry, unless a CoreCLR 11 experiment shows it clears on
   the synchronous path too.
3. **Fixture lane on .NET 11.** Slice 4 adds the first fixtures that execute on a second major. The
   alternative, hand-assembled IL fixtures that run on 10, cannot cover the framework methods, which are
   the reason for the plan.
