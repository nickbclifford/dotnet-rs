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
