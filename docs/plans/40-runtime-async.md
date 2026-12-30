# Execute runtime-async methods

**Status:** Complete; direct async-to-async calls are [plan 42](42-direct-async-calls.md), which also measures deferred activation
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
// One per started async method; AsyncActivation is the same over AsyncTaskMethodBuilder and RunVoid.
sealed class AsyncActivation<T>(object frames) : IAsyncStateMachine
{
    public AsyncTaskMethodBuilder<T> Builder = AsyncTaskMethodBuilder<T>.Create();
    // The invocation to run next: unstarted, or suspended. VM-owned, opaque to managed code.
    object _frames = frames;

    public void MoveNext()
    {
        T result;
        try
        {
            var suspended = RuntimeAsync.Run(_frames, out result);
            if (suspended != null)
            {
                _frames = suspended;
                var awaiter = new AwaitingAwaiter(RuntimeAsync.AwaitingOf(suspended));
                var self = this;
                Builder.AwaitUnsafeOnCompleted(ref awaiter, ref self);
                return;
            }
        }
        catch (Exception e) { Builder.SetException(e); return; }
        Builder.SetResult(result);
    }
}

static object? Run<T>(object frames, out T result) { result = Resume<T>(frames); return null; }
```

`Resume<T>` is the InternalCall that runs the invocation. `Run` returns `null` when the body returned
and, when the body suspended, the object that now holds it: the VM makes `Run` itself return that
object, so "returned" and "suspended" are told apart without a result the body could forge. What the
body waits for is an `Awaiting`, an abstract class with one method, `OnCompleted(Action)`.
`NotifyAwaiting<TAwaiter>` calls the awaiter's `OnCompleted` and `CriticalAwaiting<TAwaiter>` its
`UnsafeOnCompleted`. `AwaitingAwaiter` wraps an `Awaiting` as an `ICriticalNotifyCompletion`, so the
builder's `AwaitUnsafeOnCompleted` registers the activation and flows the execution context as it
does for a compiler state machine.

`RuntimeAsync.StartTaskOf<T>(object frames)`, `StartTask`, `StartValueTaskOf<T>` and `StartValueTask`
create the activation, call `Builder.Start(ref activation)` (which saves and restores the execution and
synchronization contexts around the first `MoveNext`, as CoreCLR's entry thunk does) and return
`Builder.Task`. The two `ValueTask` shapes wrapped that task until
[plan 42](42-direct-async-calls.md) gave them activations over the `ValueTask` builders. The four have
distinct names so the VM finds each by name; it caches them once per VM (`SharedGlobalState::async_start_methods`).
[Plan 43](43-deferred-activation.md) removed them: the body now runs first, and an activation is created only when it
suspends.

`DotnetRs.AsyncHelpers` is written against public API only:

```csharp
public static T Await<T>(Task<T> task)
{
    var awaiter = task.GetAwaiter();
    if (!awaiter.IsCompleted) RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
    return awaiter.GetResult();
}
public static void UnsafeAwaitAwaiter<TAwaiter>(TAwaiter awaiter) where TAwaiter : ICriticalNotifyCompletion
    => RuntimeAsync.Suspend(Awaiting.Critical(awaiter));
```

The configured overloads go through `configuredAwaitable.GetAwaiter()`, which carries the
`ConfigureAwait` options. `AwaitAwaiter` uses `Awaiting.Notify(awaiter)`, which registers through
`INotifyCompletion.OnCompleted`. `HandleAsyncEntryPoint` is `task.GetAwaiter().GetResult()`, as in
CoreLib. The helper frames are marked `[StackTraceHidden]`.

### VM side

Three operations, all total: they complete or throw a managed exception, and none falls back to IL.

**Invoke.** `MethodInfo` gains `async_return: Option<AsyncReturn>` (`Task`, `TaskOf`, `ValueTask`,
`ValueTaskOf`), computed once from the flag and the signature under the specification's validity rules.
A flagged method that is invalid (also `Synchronized`, vararg, byref return, wrong return type) keeps
`None` when the specification says the flag has no effect and throws `InvalidProgramException` when it
says the combination is invalid. `install_invocation_frame` takes a `FrameEntry` (`Call`, `EntryPoint`,
`Resumed`). For `Call` and `EntryPoint` on a method with `Some(kind)` it does not build the body's
frame: `start_async_invocation` (`crates/dotnet-vm/src/stack/runtime_async.rs`) moves the arguments off
the evaluation stack into a new holder object, leaves the holder in their place and installs the
matching `RuntimeAsync.Start*` frame with the original return destination. Both
`call_frame_with_invocation` and `entrypoint_frame` go through `install_invocation_frame`, so `call`,
`callvirt`, delegates, reflection `Invoke`, VM-initiated calls and segment entry points (an `async
Main`, a thread start, a finalizer) all behave the same. A method that has not started is a suspended
activation with no frame yet: the holder's record is `AsyncRecord::Start { method, generics }` and its
values are the arguments. Capturing before the frame exists avoids building a frame only to tear it
down. Since [plan 43](43-deferred-activation.md#frame-state) such a call installs the body's frame at once, and there is
no `Start` record.

**Resume** (`T RuntimeAsync.Resume<T>(object frames)`, `void ResumeVoid(object frames)`). Takes the
state out of the holder, pushes the arguments back and installs the body's frame with
`FrameEntry::Resumed`, whose return destination is the `Resume` call site. The body's `ret` therefore
delivers its value as `Resume`'s own return value, through the ordinary `return_frame` path; the one
difference from a sync method is that the body's return shape comes from
`MethodInfo::body_returns_value()` (`T` or nothing) and not from the declared task type. An exception
that leaves the body unwinds into `MoveNext`'s `catch` by the ordinary rules; no async-specific
unwinding exists. Resuming a holder whose state was already taken is an internal error. For a
suspended invocation (`AsyncRecord::Suspended { frames }`) `reinstall_frames` rebuilds each saved
frame, lowest first, as a call from the frame below it: arguments, then the frame, then its locals
through `set_local` (which allocates a home where the method needs one), its operands and its
instruction index.

**Suspend** (`RuntimeAsync.Suspend(awaiting)`). Detaches exactly two frames: the `AsyncHelpers` member
that called `Suspend` and the runtime-async body that called that member (`suspension_base` checks the
shape). Each frame is read out as values (arguments and locals through their homes, then the
operands) and popped, which releases its homes and its `localloc` memory. The values, `awaiting` and
an `AsyncRecord::Suspended` naming each frame's method, generic context, instruction index and counts
go into a new holder object in the current arena. The frame below, which is the `Run` that called
`Resume`, has its operands replaced by the holder and returns it; the `Resume` call never returns.
When the frames are later resumed, `Suspend` returns to the stub, which calls `GetResult()` and
returns into the body.

Frames are saved as values and not moved as `StackFrame`s because a frame's homes and evaluation-stack
range belong to the thread that ran it, and the resuming thread is often another one. A new holder is
allocated at each suspension for the same reason: the one `Resume` emptied may live in another arena.

Detaching before registering is what makes the multithreaded case safe: the continuation can run on
another thread as soon as `MoveNext` registers it, and by then the frames are already in the holder
and `MoveNext` has stored the holder in the activation.

[Plan 42](42-direct-async-calls.md#suspension) extended this. `Suspend` now also detaches the callers
that awaited the body directly, each into an object of its own, and `AsyncRecord::Suspended` became
`Awaiting` for the innermost method and `AwaitingCallee` for each caller.

### Activation state

The detached state lives in a heap object of its own, `HeapStorage::Opaque(Option<Box<OpaqueState>>)`
in `dotnet-value`:

```rust
pub struct OpaqueState<'gc> { pub values: Vec<StackValue<'gc>>, pub record: Arc<dyn Any + Send + Sync> }
```

`values` is traced like any other object payload; `record` is VM-defined, holds no GC references and
says how to read the values (`AsyncRecord`). `dotnet-value` cannot name `StackFrame`, which is why
the record is erased. The `Option` is the lifecycle: `Some` while suspended, `None` once
`ObjectRef::take_opaque` has handed the state to a `Resume`. Running and finished are not told apart
because nothing asks. Type queries on a holder answer `System.Object`, it has no fields or bytes, and
managed code only ever passes it back to `Resume`.

The state is reachable only through the activation object, so an await that never completes is
collected with its task. A VM-side table rooted by the arena would keep every abandoned activation
alive (frame → task → activation → table). Frames are resumed on whichever thread the builder
schedules, so the holder is valid across arenas the way any shared object is; values taken out on
another thread are used inside that thread's own mutation, and `take_opaque` writes without the
owner's barrier because it only removes children (`F1.GcHandleRooted`, `F11.OpaqueStateThreadSafe`).

### What survives a suspension

- Arguments, locals and the evaluation stack of every detached frame, with their values. Roslyn leaves
  operands on the stack across `call AsyncHelpers::Await` (evidence, program B), so the stack is kept
  even though the draft specification is silent about it.
- Byref values, byref-like values and pinned locals are zeroed in every detached frame, wherever they
  sit (locals per the specification; arguments and stack slots by the same rule, since they would point
  into a stack range that no longer exists). `value_across_suspension` maps a managed pointer to null,
  a typed reference to its uninitialized value and a value type whose layout has byref fields to
  zeroed bytes. A later read faults with `NullReferenceException`. A local whose address was taken
  lives in a frame home; its value is read out through the home, the home is released with the frame
  and a new one is allocated on resume.
- `localloc` memory is released with the frame and a span over it is zeroed by the rule above. The
  specification forbids `localloc` in an async method, but CoreCLR 11.0.1 runs `stackalloc` before
  and after an await ([evidence](evidence/40-runtime-async.md#slice-3)), so `Suspend` does not reject
  it.
- A suspension inside a `catch`, `filter`, `finally` or `fault` handler throws
  `InvalidProgramException` from `Suspend`; the specification forbids it, and CoreCLR 11.0.1 crashes
  with SIGSEGV on the `catch` case. A suspension inside a `try` block needs nothing special:
  protection is a function of the instruction index. `suspension_base` also refuses a frame that is
  a constructor run by `newobj`, a finalizer or holds a `Synchronized` monitor; no valid
  runtime-async method or `AsyncHelpers` member is any of those, so these are unreachable today.
- `Suspend` throws `InvalidOperationException` ("An await can suspend only a runtime-async method
  that calls AsyncHelpers directly.") when the frame below its caller is not a runtime-async body run
  by `Resume`, or when native work started by one of the two frames is still pending. This is the
  "helper called outside an async method" case. CoreCLR's behaviour there is undefined: on 11.0.1
  `AsyncHelpers.Await` of a pending task throws `NullReferenceException` from a sync `Main` and
  returns a different garbage integer on each run from a sync method called by an async one.

### Not in this design

- **Direct async-to-async calls.** CoreCLR recognises `call M; call Await` and calls M's continuation
  entry without allocating a task. Here M always produces a task, as compiler state machines do on .NET
  10. Because `Suspend` already detaches a range of frames, the fused form can be added later (the body
  of M runs as a plain callee and is captured with its caller) without changing the model. It is a
  performance item; slice 5 measured what it could save.
- **Deferred activation.** Every invocation of an async method allocates the activation and the frame
  payload, including methods that never suspend; a compiler state machine allocates nothing on that
  path. Running the body in place and materialising the activation at the first `Suspend` removes the
  cost; slice 5 measured what it could save.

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
3. **Suspend.** Done: `RuntimeAsync.Suspend`, `AsyncRecord::Suspended`, the CoreLib-internal
   `AsyncHelpers` redirect (`locate_method` sends a MethodDef call to an IL member of
   `System.Runtime.CompilerServices.AsyncHelpers` to the stub; without it CoreLib 11's own async
   methods reach the unimplemented `AsyncHelpers.TailAwait()`), zeroing and the rejections, as
   described under Design. Programs A and B and five more programs match `dotnet` on 11.0.1 in the
   multithreaded build ([evidence](evidence/40-runtime-async.md#slice-3)).

   The exit criterion is met in part for the single-threaded build. That build has no thread pool,
   so any await of `Task.Yield()` or `Task.Delay` ends in "event wait would deadlock in
   single-threaded mode"; programs A and B fail that way there, and so do the same programs built
   as compiler state machines. A program whose awaits are completed by the main thread
   (`TaskCompletionSource`, a custom awaiter) suspends, resumes and matches `dotnet` in both builds.

   Differences from the design this plan first described: frames are saved as values and rebuilt,
   not moved; each suspension allocates a new holder, returned through `Run`, where the plan had
   `Resume` complete with `false`; `Suspend` detaches exactly two frames and does not search for
   the innermost `Resume`; `localloc` is allowed; `FrameEntry::AsyncBody` is now `Resumed`.

   Tests: `runtime_async_tests.rs` builds a second in-memory program whose methods call
   `AsyncHelpers.Await` directly and runs it on the installed 10.x framework: a suspension with a
   homed local and a non-empty evaluation stack, a byref local that is null afterwards, the `catch`
   and `finally` rejections, the outside-an-async-method rejection and, in multithreaded builds,
   a resume on a pool thread in another arena. Not covered by a test: a suspension inside a filter
   (the exception is swallowed by the filter rules, observed by hand) and fixtures compiled by
   Roslyn with `runtime-async=on`, which wait for slice 4's lane.
4. **Fixture lane.** Done. `crates/dotnet-cli/tests/fixtures_net11/` holds 18 fixtures that
   `SingleFileNet11.csproj` compiles for net11.0 with `runtime-async=on`. `dotnet-cli/build.rs` and
   `xtask fixtures build` (so `scripts/build_fixtures.sh`) build them into `<fixture base>/net11/`
   when `dotnet --list-sdks` reports an 11.x SDK, and `build.rs` writes one `net11_*` test per
   fixture. Each test runs the assembly under `dotnet` and under the `dotnet-rs` binary, both taking
   the 11.x framework from the fixture's runtimeconfig, and compares exit code and stdout. A fixture
   whose assembly was not built gets an ignored test, so the other CI jobs and a machine with only
   the 10.x SDK are unaffected; the `test-net11` CI job installs both SDKs, sets
   `DOTNET_REQUIRE_NET11_FIXTURES=1` and runs the tests in the multithreading and no-features builds.

   `async/` (14 fixtures, both builds) completes every await from `Main` through
   `TaskCompletionSource` or a hand-written awaiter: sync completion; operands on the evaluation
   stack across a suspension; await in `try` with `catch`, `finally` and a filter; exceptions before
   and after the first suspension; cancellation observed after a suspension and before the first
   await; `AsyncLocal` flow in and not out; `ConfigureAwait(false)` against a recording
   `SynchronizationContext`; `INotifyCompletion`, `ICriticalNotifyCompletion` and struct awaiters;
   a struct instance method; a generic method and a generic type; virtual and interface dispatch
   over a runtime-async, a state-machine and a non-async implementation; delegates and
   `MethodInfo.Invoke`; an abandoned await collected by the GC; and `StreamReader.ReadLineAsync`,
   `ReadToEndAsync` and `Stream.CopyToAsync` over a stream whose reads stay pending. `pool/`
   (4 fixtures, ignored without the multithreading feature) needs the thread pool or a timer:
   `Task.Yield`, `Task.Delay`, `Task.Run`, `WhenAll`, `WhenAny`; cancellation of a pending
   `Task.Delay`; `SemaphoreSlim.WaitAsync`; and `File.ReadAllTextAsync` with the other `File` and
   `FileStream` async reads. What decides the split is recorded in the
   [evidence](evidence/40-runtime-async.md#slice-4).
5. **Measure.** Done. One net11.0 program built with and without `runtime-async=on` and run on the
   release VM, in user-mode instructions per loop iteration (method and all ten cases in the
   [evidence](evidence/40-runtime-async.md#slice-5)):

   | Case | State machines | Runtime-async | Change |
   |---|---:|---:|---:|
   | Await a task that is already complete | 122,323 | 107,613 | −12% |
   | Async callee returning `Task<int>`, no suspension | 369,006 | 395,626 | +7% |
   | Async callee returning `ValueTask<int>`, no suspension | 304,353 | 473,575 | +56% |
   | Three nested async callees, no suspension | 1,066,000 | 1,176,980 | +10% |
   | Suspend on a custom awaiter | 546,092 | 777,667 | +42% |
   | Suspend inside one async callee | 1,882,611 | 2,442,639 | +30% |
   | Suspend inside three nested async callees | 4,438,219 | 5,764,364 | +30% |

   Runtime-async costs the VM more than the compiler's state machine wherever an async method is
   called, and less only where an existing task is awaited. [Plan 42](42-direct-async-calls.md) takes up direct calls, and deferred activation is under
   "Not yet planned" in the [plans queue](README.md) until that plan has measured what is left for
   it. Direct async-to-async calls have the larger bound: a callee that is called and awaited in
   one step would cost about what a plain call does (9,500 instructions here) when it does not
   suspend, and one frame in a shared capture when it does, where each suspended callee now adds
   about 1.66 million instructions. Deferred activation alone is bounded by the non-async callee
   that returns a finished task (215,815 for `Task<int>`, 126,748 for `ValueTask<int>`).

Each slice runs the five clippy lanes, the three nextest lanes, `scripts/check_doc_drift.sh` and
`scripts/check_provenance_lints.sh`. Slice 3 added no `unsafe`; saving and rebuilding frames goes
through `get_local`/`set_local` and the frame-home code that the `frame_homes::` Miri tests cover.

## Verification

- Differential fixtures from slice 4 match `dotnet` on 11.x; the existing net10.0 fixtures are unchanged
  on 10.x.
- `reachable_natives_are_known` (`crates/dotnet-vm/src/intrinsics/metadata/tests/native_reachability.rs`)
  has no entry for an `AsyncHelpers`, `Continuation` or `RuntimeAsyncTask` native, so it fails if one
  becomes reachable on the .NET 11 metadata.
- `async_helpers_members_the_frameworks_call_are_replaced` (`tests/async_helpers.rs`, same directory)
  reads every assembly of each major's shared framework and asserts that each `AsyncHelpers` member
  called from outside CoreCLR's continuation types resolves to the replacement, so a later CoreLib
  that calls a new member fails in CI instead of at run time. On 11.0.1 that is `UnsafeAwaitAwaiter`
  and seven `Await` overloads; 10.0.16 calls none.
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
