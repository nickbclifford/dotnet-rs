# Runtime-async: what was observed before plan 40

Collected 2026-12-27 on `main` at `ae6a8054`, SDK 11.0.101, shared frameworks 10.0.16 and 11.0.1.
The scratch projects were not kept; the programs are reproduced below so the runs can be repeated.

## Build switch

One project, three builds (`EnablePreviewFeatures=true` in all):

| Build | `IAsyncStateMachine` references in the app | `AsyncHelpers::` references | Methods with impl flag 0x2000 |
|---|---|---|---|
| `net10.0` | 35 | 0 | none |
| `net11.0` | 35 | 1 | none |
| `net11.0` with `<Features>$(Features);runtime-async=on</Features>` | 0 | 15 | every `async` method |

Targeting net11.0 alone keeps compiler state machines. User code is runtime-async only when the
feature is switched on. Framework code is runtime-async on 11 regardless of how the app was built.

## Program A

```csharp
using System;
using System.IO;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

sealed class SlowStream : MemoryStream
{
    public SlowStream(byte[] b) : base(b) { }
    public override async ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken ct = default)
    {
        await Task.Yield();
        return Read(buffer.Span);
    }
}

static class P
{
    static readonly AsyncLocal<int> Local = new AsyncLocal<int>();

    static async Task<int> Add(int a, int b) { await Task.Yield(); return a + b; }
    static async Task<int> Sync(int a) { return a * 2; }
    static async Task Throws(bool late)
    {
        if (late) await Task.Yield();
        throw new InvalidOperationException("boom " + late);
    }
    static async Task<int> TryAwait()
    {
        try { await Throws(true); return 0; }
        catch (InvalidOperationException e) { Console.WriteLine("caught " + e.Message); }
        finally { Console.WriteLine("finally"); }
        return await Add(20, 1);
    }
    static async Task SetsLocal() { Local.Value = 7; await Task.Yield(); }

    static async Task<int> Main()
    {
        Console.WriteLine(await Sync(4));
        Console.WriteLine(await Add(1, 2));
        Task t = Throws(false);
        Console.WriteLine("early faulted: " + t.IsFaulted);
        Console.WriteLine(await TryAwait());
        Local.Value = 1;
        await SetsLocal();
        Console.WriteLine("local " + Local.Value);
        var reader = new StreamReader(new SlowStream(Encoding.UTF8.GetBytes("line one\nline two\n")));
        Console.WriteLine(await reader.ReadLineAsync());
        Console.WriteLine((await reader.ReadToEndAsync()).Trim());
        using var sem = new SemaphoreSlim(0, 1);
        Task<bool> w = sem.WaitAsync(2000);
        sem.Release();
        Console.WriteLine("sem " + await w);
        var ms = new MemoryStream();
        await new SlowStream(new byte[100]).CopyToAsync(ms);
        Console.WriteLine("copied " + ms.Length);
        Console.WriteLine(typeof(P).GetMethod("Add",
            System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Static).MethodImplementationFlags);
        return 42;
    }
}
```

`dotnet` prints the same twelve lines for all three builds and exits 42, except the last line,
which is `IL` for the state-machine builds and `Async` for the runtime-async build:

```
8
3
early faulted: True
caught boom True
finally
21
local 1
line one
line two
sem True
copied 100
IL            (Async with runtime-async=on)
```

`dotnet-rs -a <shared framework dir> app.dll` (`bench-fat` build of `ae6a8054`):

| App build | Framework | Result |
|---|---|---|
| `net10.0` | 10.0.16 | identical to `dotnet`, exit 42 |
| `net10.0` | 11.0.1 | correct through `local 1`, then `Internal VM error: Method execution failed: Not implemented: Missing intrinsic implementation for method: static void System.Runtime.CompilerServices.AsyncHelpers::TailAwait()` (first framework method that has to suspend, `StreamReader.ReadLineAsync` over `SlowStream`) |
| `net11.0` | 11.0.1 | same as the row above |
| `net11.0`, runtime-async on | 11.0.1 | no output; `Internal VM error: Method execution failed: Type mismatch: expected ObjectRef or ManagedPtr, got Int32(8)` (the raw `int` that `Sync(4)` leaves is handed to `AsyncHelpers.Await<int>(Task<int>)` as the task) |

The last row is the silent-shape case the [CoreLib diff](corelib-10-vs-11.md) inferred in F1: `return_frame`
accepts one value for a `Task<T>` signature and returns the `T`. It surfaced loudly here only because the
consumer dereferenced it at once.

## Program B: what Roslyn emits for a runtime-async body

```csharp
struct S
{
    public int X;
    public async Task<int> M(int[] a, Memory<int> m)
    {
        X++;
        Span<int> s = a;
        s[0] = 1;
        await Task.Yield();
        s = m.Span;
        return X + a[0] + s.Length + await Other();
    }
    static async ValueTask<int> Other() { await Task.Delay(1).ConfigureAwait(false); return 1; }
}
```

IL of `S::M` (`cil managed flags(2000)`, signature returns `Task<int>`, body returns `int32`), abridged:

```
.locals init ([0] valuetype S, [1] Span<int32>, [2] YieldAwaitable/YieldAwaiter, [3] YieldAwaitable, [4] int32)
ldarg.0; ldobj S; stloc.0                 // a struct's `this` is copied to a local on entry
...
ldloca.s 2; call YieldAwaiter::get_IsCompleted(); brtrue.s IL_0044
ldloc.2;   call void AsyncHelpers::UnsafeAwaitAwaiter<YieldAwaiter>(!!0)
IL_0044: ldloca.s 2; call YieldAwaiter::GetResult()
ldarga.s m; call Memory<int32>::get_Span(); stloc.1      // the Span local is reassigned after the await
ldloc.0; ldfld S::X; ldarg.1; ldc.i4.0; ldelem.i4; add; ldloca.s 1; call Span<int32>::get_Length(); add
call ValueTask<int32> S::Other()
call !!0 AsyncHelpers::Await<int32>(ValueTask<!!0>)       // an int32 is on the evaluation stack under the call
stloc.s 4; ldloc.s 4; add; ret
```

Facts the design relies on:

- A custom awaiter is awaited as `IsCompleted` check, `UnsafeAwaitAwaiter<T>(awaiter)` by value, `GetResult()`.
  The helper only has to suspend until the awaiter completes.
- A call to another async method is `call M` (signature return type) followed by `call AsyncHelpers::Await`.
- The evaluation stack is not empty at an await. The draft specification does not say whether it survives;
  Roslyn depends on it surviving.
- A struct method copies `*this` to a local first, so the byref argument is dead after the first await.
- The async entry point is `<Main>`: `call Main(); call AsyncHelpers::HandleAsyncEntryPoint(Task<int>)`.

`dotnet` prints `5` then `0` for a caller that awaits `s.M(new int[1], new int[2])` and then prints `s.X`.

## `AsyncHelpers` in CoreLib 11.0.1

Public members, identical in 10.0.16 apart from the two entry-point helpers, which are new in 11:
`Await(Task)`, `Await<T>(Task<T>)`, `Await(ValueTask)`, `Await<T>(ValueTask<T>)`,
`Await(ConfiguredTaskAwaitable)`, `Await<T>(ConfiguredTaskAwaitable<T>)`,
`Await(ConfiguredValueTaskAwaitable)`, `Await<T>(ConfiguredValueTaskAwaitable<T>)`,
`AwaitAwaiter<TAwaiter>(TAwaiter)`, `UnsafeAwaitAwaiter<TAwaiter>(TAwaiter)`,
`HandleAsyncEntryPoint(Task)`, `HandleAsyncEntryPoint(Task<int>)`.

References to `AsyncHelpers` members from CoreLib code outside the type (IL disassembly, `ilspycmd -il`):
127 calls to `Await` overloads and one call to `ReturnTaskContinuation` from
`RuntimeAsyncTaskContinuation`, a type only `AsyncHelpers.Suspend` instantiates. Everything else on the
type is private machinery for CoreCLR's continuation protocol: `AsyncSuspend`, `AsyncCallContinuation`
and `TailAwait` are JIT intrinsics whose IL throws `UnreachableException`; `Continuation` objects are
allocated from a `MethodTable*` with JIT-chosen field offsets and resumed through a `ResumeInfo*`
function pointer; `RuntimeAsyncTask<T>` reaches into `Task` private state; and
`AddContinuationToExInternal` is a QCall. `RuntimeMethodHandle.IsAsyncMethod` (QCall) is called only by
CoreCLR's `RuntimeMethodInfo.get_IsDisallowedAsyncHelper`.

`AsyncHelpers.TaskFromException` completes the task with `TrySetCanceled(oce.CancellationToken, oce)` for an
`OperationCanceledException` and `TrySetException` otherwise, which is what
`AsyncTaskMethodBuilder<T>.SetException` does.

## Draft specification

`docs/design/specs/runtime-async.md` in dotnet/runtime (`main`, read 2026-12-27) drafts ECMA-335 I.8.4.5 and
II.23.1.11. What it fixes: the flag is `MethodImplAttributes` 0x2000 and has effect only on CIL method
definitions returning `Task`, `Task<T>`, `ValueTask` or `ValueTask<T>`, judged before generic substitution;
it is invalid with `Synchronized`, with byref or byref-like returns and on vararg methods; at `ret` the
stack is empty or holds the `T`; byref locals, byref-like locals and pinned locals do not keep their values
across a suspension point; `localloc` and the `tail.` prefix are forbidden; suspension points may not
appear in `catch`, `filter`, `finally` or `fault` handlers and may appear in `try` blocks; the helpers are
"only legal to call inside async methods"; the `call` + `Await` pair is the preferred encoding for
performance. It says nothing about the evaluation stack at a suspension, byref arguments, execution or
synchronization context, overriding, delegates, reflection, or what calling a helper from a non-async
method does.

## Slice 2

Program: async methods that complete without suspending, built `net11.0` with
`runtime-async=on` (SDK 11.0.101) and run on 11.0.1. `dotnet` and `dotnet-rs` (default and
`--no-default-features` builds) print the same 23 lines and exit 42. Cases: `Task<int>`, `Task`,
`ValueTask<int>` and `ValueTask` bodies; awaits of completed tasks and value tasks; a throw before the
first await (`Faulted InvalidOperationException: boom`, the call itself does not throw);
`OperationCanceledException` with and without a token (`Canceled`); awaiting a faulted and a canceled
task; `try`/`finally` around an await; a value-type `this`; `MethodInfo.Invoke` on a boxed struct; a
generic type and a generic method; a byref local; recursion 200 deep; a delegate; and
`MethodImplementationFlags` printing `Async`. The same source built without the feature (compiler
state machines) also matches, differing only in that last line (`IL`), as it does under `dotnet`.

Found on the way, unrelated to async: `Interlocked.Exchange<T>` on an enum `T` took the object-reference
path ("expected ObjectRef or NativeInt, got Int32"), which made `CancellationTokenSource.Cancel()` fail
on 10.0.16 and 11.0.1, and the 8- and 16-bit paths took their signedness from the enum type and so
zero-extended a negative `sbyte`/`short` enum. Fixed with `threading/interlocked_enum_42.cs`.

## Slice 3

All programs built `net11.0` with `runtime-async=on` (SDK 11.0.101), run on 11.0.1 and compared
with `dotnet` line for line.

| Program | Multithreaded build | Single-threaded build |
|---|---|---|
| A and B (above) | match, exit 42 | fails: no thread pool |
| Struct `this` across an await | match, exit 42 | fails: no thread pool |
| Slice 2 program | match, exit 42 | match |
| Cancellation | match, exit 0 | match |
| 15 suspension cases | match, exit 42 | fails: no thread pool |
| `stackalloc` before and after an await | match (`stackalloc 11`) | fails: no thread pool |
| Awaits completed by the main thread | match, exit 42 | match |

The 15 cases: operands on the evaluation stack across an await; locals passed by `ref` before and
after; a loop of awaits; recursion 40 deep with an await at each level; an await in `try` with
`catch`, `finally` and a filter clause; a throw after a suspension; a hop to the pool with
`ConfigureAwait(false)`; `ValueTask<T>`; a struct `this`; a custom `INotifyCompletion` awaiter;
`AsyncLocal` flow in and not out; a generic method and type; `Task.WhenAll` over 50 methods; and
`Wait()` on a faulted task.

"No thread pool" is the single-threaded build's existing limit, not an async one: the first await of
`Task.Yield()` or `Task.Delay` ends in `Internal VM error: ... event wait would deadlock in
single-threaded mode`, and the same sources built as compiler state machines fail the same way. The
last row drives every await from `Main` with `TaskCompletionSource<int>.SetResult` and a hand-written
awaiter, and covers homed locals, `stackalloc`, operands, `try`/`catch`/`finally` across awaits in
two nested methods, `ValueTask<int>` with `ConfigureAwait(false)` and 20 methods resumed in reverse
order.

What CoreCLR 11.0.1 does where the draft specification forbids or says nothing:

- `stackalloc` in a runtime-async method, before and after an await: runs and prints the expected
  value. The VM allows it and releases the memory at the suspension.
- `AsyncHelpers.Await(pending)` called directly inside a `catch` block of a runtime-async method:
  the process dies with SIGSEGV. The VM faults the task with `InvalidProgramException`, in a
  `finally` block too. In a filter clause the VM's exception is swallowed by the filter, as any
  exception in a filter is, and the original exception propagates.
- `AsyncHelpers.Await(pending)` from a method that is not runtime-async: `NullReferenceException`
  when no async method is on the stack; when one is, the call returns an integer that differs on
  each run (213955881 on one). The VM throws `InvalidOperationException`.

## Slice 4

The 18 fixtures under `crates/dotnet-cli/tests/fixtures_net11/`, built with SDK 11.0.101 and run on
11.0.1, print the same lines and exit 42 under `dotnet` and under the multithreaded `dotnet-rs`
build. The single-threaded build matches on the 14 in `async/`; the 4 in `pool/` fail there with
"event wait would deadlock in single-threaded mode" or `PlatformNotSupportedException` from
`new Thread`, and their tests are ignored in that build.

Task behaviour that decided which fixtures can run without a thread pool. It comes from CoreLib's
`Task`, and `dotnet` and `dotnet-rs` agree on it:

- When several methods await one task, completing it runs one continuation inline on the completing
  thread and queues the rest to the pool. A fixture in `async/` therefore gives every awaiting
  method its own `TaskCompletionSource`.
- `CancellationTokenSource.Cancel()` does not complete a method awaiting
  `Task.Delay(Timeout.Infinite, token)` before it returns: the method's task is still
  `WaitingForActivation` on the next line under both runtimes. That case is in `pool/`; `async/`
  covers cancellation through `ThrowIfCancellationRequested` after a suspension.
- `SemaphoreSlim.Release()` completes asynchronous waiters on the pool.
- A continuation that captured a `SynchronizationContext` runs inline, without `Post`, when the
  completing thread has the same context current. `configure_await_42.cs` clears the context before
  completing its gates so the `Post` count is the same on every run.

`RuntimeAsyncMethodGenerationAttribute` is internal to CoreLib 11 and missing from the reference
pack. `mixed_dispatch_42.cs` declares its own copy in `System.Runtime.CompilerServices`; Roslyn
honours it and emits a state machine for the method that carries `[RuntimeAsyncMethodGeneration(false)]`
(the fixture prints the `Async` implementation flag of each method: `True False False`).

Found on the way, unrelated to async:

- A call to any `System.Array` member that the support library's `Array`
  (`crates/dotnet-assemblies/src/support/Array.cs`) does not declare failed with "Method not found:
  ... in type DotnetRs.Array". That was 65 public methods, among them every `Sort` and
  `BinarySearch` overload, `Find`, `ConvertAll` and `ConstrainedCopy`. A lookup that misses on a
  support type is meant to continue on the CoreLib type it replaces, but
  `try_resolve_method_via_corelib_fallback` looked the CoreLib type up by the support type's own
  name, which only finds it when the two names are equal (`System.MemoryExtensions`). It now asks
  `stubbed_corelib_type`. The generic members then run CoreLib's IL. The non-generic `Sort`,
  `BinarySearch` and `Reverse` overloads and `ConstrainedCopy` read the array's `MethodTable` in
  CoreLib, so the support type declares them; `Array.MaxLength` now has CoreLib's value. On 10.0.16
  `Array.Sort<TKey, TValue>` picks its sort helper through the three-argument
  `RuntimeTypeHandle.CreateInstanceForAnotherGenericParameter`, which now has a handler beside the
  two-argument one. Covered by
  `arrays/array_static_members_42.cs`. Still failing: multi-dimensional arrays beyond construction
  and `Length` (see "Not yet planned" in the [plans queue](../README.md)).
- `DateTime.ToString()` with no format printed `01/01/0001 00:00:00` where `dotnet` printed
  `1/1/0001 12:00:00 AM`. The VM always runs in invariant globalization mode
  (`System.Globalization.Invariant` in `SharedGlobalState::new`), and `dotnet` with
  `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1` prints the VM's line. The differential tests now start
  `dotnet` in that mode (`clr_command` in `diff_harness.rs`).


## Slice 5

One program, [`40-async-cost.cs`](40-async-cost.cs), built twice for net11.0 in Release: with the
properties `SingleFileNet11.csproj` sets (`EnablePreviewFeatures`, `runtime-async=on`; no `d__`
state-machine type in the assembly) and without them (28 such types). The environment variable
`CASE` selects a loop and `N` its iteration count, and `Main` pumps a static `Action` that a
hand-written awaiter (`IsCompleted => false`, `INotifyCompletion`) stores, so no case uses the
thread pool. Both builds print the same results under `dotnet` 11.0.1 and under the VM.

Measured with `perf stat -e instructions:u` on `target/release/dotnet-rs` at `cbf9516e`, framework
11.0.1. Instructions per iteration are (count at `N=20000` − count at `N=0`) / 20,000; an empty
run is about 458 million. For `plain`, `sync` and `suspend` the per-iteration figure at `N` of
2,000, 8,000 and 32,000 stayed within 1%. One run per figure; repeat runs of other programs on this
binary differ by under 0.1%.

| Case | What an iteration does | State machines | Runtime-async | Change |
|---|---|---:|---:|---:|
| `plain` | calls a non-async method | 9,507 | 9,524 | 0% |
| `completed` | awaits one already-completed `Task` | 122,323 | 107,613 | −12% |
| `taskleaf` | awaits a non-async callee returning `Task.FromResult` | 227,279 | 215,815 | −5% |
| `vtleaf` | awaits a non-async callee returning `new ValueTask<int>` | 137,875 | 126,748 | −8% |
| `sync` | awaits an async `Task<int>` callee with no await in it | 369,006 | 395,626 | +7% |
| `syncvt` | the same with `ValueTask<int>` | 304,353 | 473,575 | +56% |
| `syncdeep` | three nested async callees, none suspends | 1,066,000 | 1,176,980 | +10% |
| `suspend` | awaits the pending awaiter in the loop | 546,092 | 777,667 | +42% |
| `suspendcall` | awaits an async callee that awaits the pending awaiter | 1,882,611 | 2,442,639 | +30% |
| `suspenddeep` | the pending await is under three nested async callees | 4,438,219 | 5,764,364 | +30% |

What the numbers bound:

- **Deferred activation.** A callee that completes without suspending could cost at best what a
  non-async callee returning a finished task costs: `sync` 395,626 → about 215,815 (−45%), `syncvt`
  473,575 → about 126,748 (−73%). The caller still awaits a task.
- **Direct async-to-async calls.** With the callee run as a plain callee of an awaiting caller, the
  no-suspension cost approaches `plain`, 9,524. For suspension, `suspenddeep` − `suspendcall`
  over two frames gives 1.66 million instructions for each additional suspended callee (1.28
  million with state machines); a shared capture would replace that with the cost of saving and
  rebuilding one more frame, which was not measured.
- **`ValueTask<T>` results.** `RuntimeAsync.StartValueTaskOf<T>` wraps the `Task<T>` from
  `StartTaskOf<T>`, so a runtime-async `ValueTask<int>` method that completes synchronously
  allocates a task through `Task.FromResult` (16% of samples in the `syncvt` profile), where
  `AsyncValueTaskMethodBuilder<T>` stores the result in the `ValueTask<T>`. This is why `syncvt` is
  slower than `sync` under runtime-async and faster under state machines.

VM profiler captures (`--features profiler`, 1 kHz, 460 to 710 samples each, so shares are
coarse) of the runtime-async builds:

- `sync`: `AsyncMethodBuilderCore.Start<AsyncActivation<int>>` 10.8% self,
  `RuntimeAsync.StartTaskOf` 7.2% self, the `AsyncActivation` constructor 7.2%,
  `AsyncTaskMethodBuilder<int>.SetResult` into `Task.FromResult` about 20% inclusive,
  `AsyncHelpers.Await` 22% inclusive.
- `suspend`: `AsyncTaskMethodBuilder<int>.AwaitUnsafeOnCompleted` 30.5% inclusive and 19.5% self,
  `ExecutionContext.RunInternal` 64% inclusive, `AsyncInstrumentation.get_IsActive` about 10%.

Not measured: wall time, allocation counts, the thread-pool path (`Task.Yield`, `Task.Delay`),
and any framework method.
