# Plan 43 evidence: deferred activation

Collected on 2026-12-29 for [plan 43](../43-deferred-activation.md), with the VM at `77b50e4b`, SDK 11.0.101 and
framework 11.0.1. Programs were built for net11.0 in Release with `runtime-async=on`. VM runs were limited by
`ulimit -v 4000000` and `timeout`. Wall time was not measured, because CI jobs were using the machine.

## Prototype

A prototype of the design (258 added lines in nine files) was built to find out what it costs and where it
breaks. It defers every method whose IL has no `jmp`, for returns, exceptions and suspensions together. It is not
in the repository. The patch against `77b50e4b` is kept on the development machine at
`~/.cache/dnrs-research/plan43/deferred-activation-prototype.patch`.

With the prototype applied, `cargo nextest run -p dotnet-cli -p dotnet-vm` ran 1,458 tests with default features.
All passed, including the net11 fixtures. The `--no-default-features` lane, clippy and Miri were not run.

What it does not do: catch an exception from the code that registers an activation, reject `jmp`, assert which path
a call took, or keep a frame's entry in one word.

### One defect found while building it

The first version removed the faulted body with `unwind_frame`, as the unwinder removes every other frame.
`MethodInfo.Invoke` of a method that throws then stopped the VM with "stale native return destination".
`unwind_frame` also retires native work of the frame below (`unwind_native_at(caller)`), because an exception that
leaves a frame normally goes on through that work. Here the exception ends in the frame, and the native work is
where the task has to go. The second version retires only the native work of the body itself.

## Instructions

Method as in [plan 42's slice 1](42-direct-async-calls.md#method): (count at `N` − count at `N=0`) / `N` from
`perf stat -e instructions:u`, two runs each. "Now" is `77b50e4b`. "Bound" is a non-async callee that returns the same
finished task to the same caller.

`N=20000`; bounds and `plain` at `N=5000`. The two runs of a build differ by up to 0.4%, and by up to 1.5% for `sync`:

| Case | Now | Prototype | Change | Bound |
|---|---:|---:|---:|---:|
| `stored` | 404,247 | 224,247 | −44.5% | 216,747 (`taskleaf`) |
| `storedvt` | 342,347 | 134,424 | −60.7% | 127,219 (`vtleaf`) |
| `storedvoid` | 275,195 | 107,092 | −61.1% | 103,970 (`voidleaf`) |
| `blocking` | 364,209 | 183,603 | −49.6% | 178,355 (`blockingleaf`) |
| `tasksuspend` | 1,366,031 | 1,316,606 | −3.6% | |
| `sync` | 12,937 | 10,641 | −17.7% | |
| `plain` | 9,907 | 9,912 | +0.1% | |

`N=5000`:

| Case | Now | Prototype | Change |
|---|---:|---:|---:|
| `suspend` | 795,247 | 797,388 | +0.3% |
| `suspendcall` | 1,087,124 | 1,088,010 | +0.1% |
| `thrown` | 2,190,352 | 1,830,870 | −16.4% |

The two runs of `thrown` differ by up to 1.8%.

Four cases are new in [`40-async-cost.cs`](40-async-cost.cs), all called from a method that is not async.
`blockingleaf` is `blocking` over a non-async callee. `tasksuspend` calls a method that suspends once and runs its
continuation. `thrown` calls a method that throws at once and reads `IsFaulted`. `caught` does the same with a
non-async method, a `catch` and `Task.FromException`, and costs 1,544,799 now.

`sync` is a direct call, which the prototype does not change on purpose. The cause of its difference was not looked for;
code layout and inlining are possible. It should not be counted as a saving.

### A managed thunk instead

The alternative to a new frame state is a support method that calls `Run` in a `try`, catches, and returns
`Task.FromResult(result)`, with no change to the VM. A version for `Task<T>` that neither saves the contexts nor handles
a suspension costs 252,882 for `stored` and 213,213 for `blocking` (`N=5000`). That is about 29,000 more than the
prototype before the missing parts are added. Saving the contexts through public
API alone costs [about 74,000](../42-direct-async-calls.md#bounds).

### Programs

[`42-framework-async.cs`](42-framework-async.cs), one run per figure, in million instructions. "Per run" is (count at
`N=11` − count at `N=1`) / 10. "Once" is the whole process at `N=1`. The bound is
[plan 42's](42-direct-async-calls.md#what-deferred-activation-could-save-in-a-program). Both builds printed the same output.

| Program | Per run, now | Prototype | Change | Bound | Once, now | Prototype | Change |
|---|---:|---:|---:|---:|---:|---:|---:|
| `text` | 444 | 371 | −16.4% | −16.8% | 962 | 888 | −7.7% |
| `files` | 1,740 | 1,522 | −12.5% | −12.5% | 2,353 | 2,147 | −8.8% |
| `xmlwrite` | 1,052 | 932 | −11.4% | −11.5% | 1,699 | 1,581 | −7.0% |
| `gzip` | 123 | 113 | −8.6% | −7.6% | 602 | 590 | −2.0% |
| `xlinq` | 3,966 | 3,739 | −5.7% | −5.7% | 4,679 | 4,429 | −5.3% |
| `zip` | 701 | 663 | −5.4% | −5.3% | 1,827 | 1,786 | −2.2% |
| `xmlread` | 1,621 | 1,589 | −2.0% | −2.3% | 2,255 | 2,224 | −1.4% |
| `json` | 368 | 369 | +0.2% | 0.0% | 1,178 | 1,178 | −0.1% |

`gzip` and `zip` are past their bounds. Those bounds counted a `ValueTask` as a `Task`, which costs less to begin
with and saves less, and are themselves from single runs. `semaphore`, `parallel`, `sockets` and `http` were not run.

## What `dotnet` does

### Sources

`~/Desktop/runtime` at `f5645e2a` (June 2026, before 11.0.1):

- The task-returning thunk (`MethodDesc::EmitTaskReturningThunk`, `src/coreclr/vm/asyncthunks.cpp`) calls the body in a
  `try`. On a return it gives back `Task.FromResult`, `Task.CompletedTask`, `ValueTask.FromResult` or
  `ValueTask.CompletedTask`. Its `catch (Exception)` calls `AsyncHelpers.TaskFromException`. If the call left a
  continuation, it calls `FinalizeTaskReturningThunk`, which only then allocates a `RuntimeAsyncTask<T>`.
- `TaskFromException` makes a `Task` or `Task<T>` and calls `TrySetCanceled(token, exception)` for an
  `OperationCanceledException`, `TrySetException` for any other. `AsyncTaskMethodBuilder<T>.SetException` makes the
  same two calls.
- The JIT saves the contexts at the start of the body and restores them when it returns and in a `fault` region
  (`Compiler::SaveAsyncContexts`, `src/coreclr/jit/async.cpp`). So they are restored before the thunk's `catch` runs.
  `RestoreContexts` has the comparisons and the order of `AsyncMethodBuilderCore.Start`: synchronization context first.
- `Task.FromResult` holds the cache: null, both `bool` values, `int` from −1 to 8, and the default of other
  value types of 1, 2, 4, 8 or 16 bytes without references. The builder's `SetResult` calls it.

### Probes

[`43-deferred-outcomes.cs`](43-deferred-outcomes.cs) prints 164 lines and
[`43-deferred-composition.cs`](43-deferred-composition.cs) 124. Both ran on `dotnet` 11.0.1, the VM and the prototype.

| Observation on `dotnet` 11.0.1 | VM now | Prototype |
|---|---|---|
| Callee sets an `AsyncLocal` to 5 over 1 and returns: `1->5`, `5->1`, before the caller goes on | same | same |
| Callee sets 6 and throws: `1->6`, its `finally` with 6 and its own `SynchronizationContext`, `6->1`. The caller's `catch when` does not run and its `finally` runs after the call | same | same |
| Callee suspends: `7->1` once, also if a direct callee had changed 9 to 7 | same | same |
| `ExecutionContext.SuppressFlow` in the callee is undone for the caller | same | same |
| `Task` from a method that returns: the object `Task.CompletedTask` | same | same |
| `Task<T>`: the object `Task.FromResult` returns for −1, 0, 8, `true`, `false`, null, `0L` and `Guid.Empty`; a new one for −2, 9 and `"a"` | same | same |
| `OperationCanceledException`: `Canceled`, also with no token. `GetResult` throws the original object with its message and token; `Wait` wraps a new `TaskCanceledException` | same | same |
| `GetType()` of a faulted or canceled `Task` without a result: `Task` | `Task<VoidTaskResult>` | as now |
| `GetType()` of a task whose method suspended: `RuntimeAsyncTask<T>` | `AsyncStateMachineBox<T>` | as now |
| `new StackTrace(e)` from the faulted task: the body and its direct callees. After `GetResult` in `Main`, `Main` too; a second `GetResult` prints the same | same | same |
| `new StackTrace()` in a body that has not suspended: only the program's methods | adds `AsyncMethodBuilderCore.Start` | same as `dotnet` |
| A type initializer that throws: `TypeInitializationException` at the call, visible to the caller's filter, no task | same | same |
| `callvirt` on null: `NullReferenceException` at the call, no task | same | same |
| The awaiter's `OnCompleted` throws: the call returns a task that never completes, and the exception is unhandled on a pool thread | same exception, unhandled; the process ended before `Main` printed the status | as now |

The second program found no difference on either build. It covers: a multicast delegate whose targets throw and suspend;
`MethodInfo.Invoke` of methods that throw, suspend and throw after a suspension; a direct chain of three below a call
that needs a task; recursion 400 deep through stored tasks; a filter that calls a throwing method and then throws; an
`AsyncLocal` handler that calls a throwing method while the contexts are restored; calls in a `finally`, a `catch` and
a filter; struct receivers; generic methods; collections while a method is suspended; `Task.WhenAll`; a second thread;
and `TaskScheduler.UnobservedTaskException`.

### `jmp`

C# cannot emit `jmp`, so the IL of three methods was patched to `jmp` to a method with the same signature:

| Method with `jmp` | `dotnet` 11.0.1 | VM |
|---|---|---|
| runtime-async, to a runtime-async method | faulted task, `InvalidProgramException` | stops with "invalid stack value ObjectRef(...) for conversion into i32" |
| runtime-async, to a method that is not | faulted task, `InvalidProgramException` | not reached |
| not async, to a method that is not (control) | runs | not run |

### `Synchronized`

C# rejects `MethodImplOptions.Synchronized` on an async method (CS4015), and the specification calls the combination
invalid (`docs/design/specs/runtime-async.md`). It was not tried in IL.

## Not measured or tested for the prototype

- Wall time.
- An exception object that does not derive from `Exception`, which only IL can throw. Slice 2 probed it.
- The prototype without the `multithreading` feature, under clippy or under Miri.
- Server programs.

## Slice 2

Collected on 2026-12-30 with release builds of `72cf9f4f` ("Before") and of slice 2. SDK, framework, programs, limits and
methods are those above.

### Instructions after slice 2

`N=20000` for the first six cases and `N=5000` for the others, two runs each. The two runs differ by up to 0.2%, except
where noted.

| Case | Before | After | Change | Prototype |
|---|---:|---:|---:|---:|
| `stored` | 405,412 | 224,067 | −44.7% | 224,247 |
| `storedvt` | 343,612 | 134,578 | −60.8% | 134,424 |
| `storedvoid` | 276,335 | 106,750 | −61.4% | 107,092 |
| `blocking` | 365,203 | 183,352 | −49.8% | 183,603 |
| `tasksuspend` | 1,369,039 | 1,308,407 | −4.4% | 1,316,606 |
| `sync` | 13,207 | 10,629 | −19.5% | 10,641 |
| `plain` | 9,929 | 9,930 | +0.0% | 9,912 |
| `suspend` | 798,175 | 797,562 | −0.1% | 797,388 |
| `suspendcall` | 1,088,827 | 1,089,737 | +0.1% | 1,088,010 |
| `thrown` | 2,159,338 | 1,715,771 | −20.5% | 1,830,870 |

The two runs differ by 0.7% (before) and 3.3% (after) for `thrown`, 1.3% for `sync` before, 0.9% for `storedvt` after
and up to 0.4% for `plain`.
Every case but `thrown` is within 1% of the prototype. `thrown` is cheaper; a likely cause is that `Faulted*` calls
`Task.FromException` where the prototype used the builder, but the effect was not isolated. `sync` is cheaper than before, as it was in the prototype, for a cause that is still not known.

Programs, in million instructions, one run per figure. Both builds printed the same output.

| Program | Per run, before | After | Change | Once, before | After | Change |
|---|---:|---:|---:|---:|---:|---:|
| `text` | 445 | 371 | −16.6% | 964 | 889 | −7.8% |
| `files` | 1,744 | 1,518 | −12.9% | 2,355 | 2,148 | −8.8% |
| `xmlwrite` | 1,055 | 933 | −11.5% | 1,704 | 1,582 | −7.2% |
| `gzip` | 124 | 113 | −8.8% | 603 | 591 | −2.0% |
| `xlinq` | 3,980 | 3,745 | −5.9% | 4,692 | 4,439 | −5.4% |
| `zip` | 704 | 663 | −5.8% | 1,840 | 1,797 | −2.4% |
| `xmlread` | 1,628 | 1,594 | −2.1% | 2,267 | 2,222 | −2.0% |
| `json` | 369 | 369 | +0.0% | 1,181 | 1,180 | −0.1% |

### Wall time after slice 2

The `end_to_end` benchmark fixtures on net10.0, `EfInMemory.dll` and five of the programs above (`N=3`), run directly with
the two builds in alternating order, seven runs of each. No other tests were running; the load average was 5.2 at the
start, left over from a run that had ended, and 1.3 at the end. Medians in milliseconds, with the range of the change within a pair:

| Program | Before | After | Change | Range |
|---|---:|---:|---:|---:|
| `TightLoop` | 174.5 | 174.1 | −0.2% | −1.4% to +1.8% |
| `AsyncAwaitBenchmark` | 67.3 | 67.1 | −0.3% | −2.1% to +12.5% |
| `VirtualDispatchStress` | 248.9 | 252.8 | +1.6% | +0.5% to +3.1% |
| `ExceptionMessages` | 68.7 | 68.8 | +0.2% | −2.2% to +3.3% |
| `ResourceColdLoad` | 51.8 | 51.2 | −1.1% | −11.0% to +11.8% |
| `ResourceWarmLookup` | 69.0 | 68.1 | −1.3% | −4.4% to +1.4% |
| `AllocationPressure` | 173.6 | 173.3 | −0.2% | −1.1% to +2.1% |
| `AllocationThroughput` | 204.8 | 206.9 | +1.0% | −1.2% to +4.1% |
| `CrossArenaGcPressure` | 98.6 | 99.3 | +0.7% | −0.9% to +4.1% |
| `ConditionalWeakTableOps` | 803.8 | 817.8 | +1.7% | −3.2% to +7.5% |
| `GcHandleOps` | 250.9 | 248.4 | −1.0% | −5.1% to +0.8% |
| `WeakReferenceGet` | 87.4 | 87.1 | −0.3% | −2.1% to +2.5% |
| `GenericsStress` | 4972.1 | 4915.4 | −1.1% | −2.8% to +0.5% |
| `HeapAccessOps` | 297.8 | 295.6 | −0.7% | −1.0% to +0.4% |
| `JsonBenchmark` | 103.6 | 104.8 | +1.2% | −2.1% to +2.3% |
| `JsonDomBenchmark` | 177.1 | 176.8 | −0.2% | −3.2% to +1.6% |
| `LinqPipelineBenchmark` | 253.6 | 254.7 | +0.4% | −0.9% to +1.3% |
| `MemoryBulkOps` | 244.6 | 242.8 | −0.7% | −2.0% to +1.0% |
| `ReflectionEnumeration` | 237.3 | 239.0 | +0.7% | −0.3% to +1.2% |
| `SpanEquality` | 157.4 | 157.2 | −0.2% | −3.0% to +3.2% |
| `SpanEqualityFocused` | 174.0 | 175.3 | +0.7% | −1.5% to +1.1% |
| `StackOpsStress` | 343.7 | 343.1 | −0.2% | −2.8% to −0.1% |
| `StringOpsSimd` | 333.2 | 303.1 | −9.0% | −10.6% to −6.6% |
| `CanonicalObjects` | 46.2 | 47.1 | +2.0% | −4.5% to +11.0% |
| `EventHandoff` | 50.6 | 51.1 | +0.9% | −15.6% to +2.5% |
| `EventReady` | 51.2 | 51.6 | +0.7% | −6.7% to +15.0% |
| `WorkerJoin` | 54.4 | 55.6 | +2.1% | −7.4% to +15.2% |
| `UnsafeBufferOps` | 203.5 | 206.2 | +1.3% | −0.3% to +1.4% |
| `ef_inmemory` | 1229.0 | 1214.9 | −1.2% | −2.5% to +1.1% |
| `text (net11)` | 167.1 | 149.2 | −10.7% | −14.3% to −9.5% |
| `files (net11)` | 477.7 | 421.0 | −11.9% | −12.9% to −10.9% |
| `xmlwrite (net11)` | 325.1 | 291.7 | −10.3% | −10.6% to −9.4% |
| `xlinq (net11)` | 994.7 | 928.3 | −6.7% | −7.9% to −5.6% |
| `json (net11)` | 185.4 | 183.5 | −1.0% | −2.8% to +0.2% |

`VirtualDispatchStress` is the only one slower in every pair. In 15 more pairs it executed 0.07% fewer instructions and
took 1.3% more cycles, so the cause is probably code layout. It was not looked for. The cause of the change in
`StringOpsSimd`, which has no async code, was not looked for either.

### Differences from `dotnet` in the probe programs

[`43-deferred-composition.cs`](43-deferred-composition.cs) prints the same on both.
[`43-deferred-outcomes.cs`](43-deferred-outcomes.cs) differs in five lines, all names of task types: suspended tasks are
`AsyncStateMachineBox` instead of `RuntimeAsyncTask`, and a canceled `Task` without a result is `Task<VoidTaskResult>`
instead of `Task`. A faulted one is now a `Task` on both.

With `TA` set, the composition program registers with an awaiter whose `OnCompleted` throws. `dotnet` prints the
exception from `AppDomain.UnhandledException` and the status `WaitingForActivation`, then aborts. The VM reports the same
exception as unhandled and ends before `Main` prints, before and after slice 2.

### Rejected bodies

Methods with `jmp` were made by patching IL, for each of the four return types, and called through a lambda, a delegate, a
multicast delegate and reflection. On `dotnet` 11.0.1:

| Observation | `dotnet` 11.0.1 | Before | After |
|---|---|---|---|
| A runtime-async body with `jmp`, called for a task | `Faulted`, `InvalidProgramException`, "Common Language Runtime detected an invalid program." | the same status and type; the message has VM detail | same as `dotnet` |
| `new StackTrace(e)` of that task | the body | lacks the body | same as `dotnet` |
| The body's own `catch` and `finally`, and the caller's filter | do not run | same | same |
| Awaited at once | caught at the await; trace of the body, then the caller | lacks the body | same as `dotnet` |
| `e.HResult` | `0x8013153A` | 0 | 0 |
| `typeof(S)` in the body, where the struct `S` has a `Synchronized` method | `Faulted`, `TypeLoadException`, trace of the body; its handlers do not run | the same, but the trace lacks the body | same as `dotnet` |
| A thrown object that is not an `Exception` | `Faulted`, `RuntimeWrappedException` | the object reaches the caller | the object reaches the caller |

In the last case the caller's contexts are restored on the VM. `RuntimeWrappedException` is missing from the VM as a
whole, not only here, and is listed under [Not yet planned](../README.md#not-yet-planned).

## Slice 3

Collected on 2026-12-30 with SDK 11.0.101 and the frameworks 10.0.16 and 11.0.1. Four release builds with default features, all
compiled in the same directory:

| Build | What it is |
|---|---|
| `2dbdb410` | the commit before slice 1 (`43947e70`, one commit) |
| `051a581a` | the commit before slice 2 |
| `6e3f2972` | slice 2 |
| `11ea2b7d` | `main` |

`2dbdb410` to `11ea2b7d` also contains slices 1 to 5 of [plan 44](../44-native-call-threads.md). `051a581a` to
`6e3f2972` is slice 2 alone. VM runs were limited by `ulimit -v 4000000` and `timeout`.

### Final instructions

Method as above, two runs a figure. `N=20000` for the first six cases and `N=5000` for the others. The two runs of a build differ by
up to 1.2% for `sync`, 1.0% for `plain` and `thrown`, 0.7% for `storedvt` and `vtleaf`, and 0.4% for the rest.

| Case | `2dbdb410` | `051a581a` | `6e3f2972` | `11ea2b7d` | Plan 43 and 44 | Slice 2 alone |
|---|---:|---:|---:|---:|---:|---:|
| `stored` | 404,483 | 405,179 | 223,978 | 224,166 | −44.6% | −44.7% |
| `storedvt` | 342,534 | 343,285 | 134,363 | 134,988 | −60.6% | −60.9% |
| `storedvoid` | 275,308 | 276,272 | 106,838 | 106,760 | −61.2% | −61.3% |
| `blocking` | 363,821 | 365,175 | 183,432 | 183,521 | −49.6% | −49.8% |
| `tasksuspend` | 1,365,051 | 1,368,252 | 1,306,926 | 1,308,000 | −4.2% | −4.5% |
| `sync` | 13,119 | 13,030 | 10,637 | 10,614 | −19.1% | −18.4% |
| `plain` | 9,889 | 9,991 | 9,935 | 9,913 | +0.2% | −0.6% |
| `suspend` | 794,613 | 796,703 | 797,626 | 797,852 | +0.4% | +0.1% |
| `suspendcall` | 1,086,739 | 1,087,538 | 1,088,772 | 1,090,642 | +0.4% | +0.1% |
| `thrown` | 2,184,048 | 2,187,210 | 1,677,308 | 1,693,437 | −22.5% | −23.3% |
| `caught` | 1,560,250 | 1,569,783 | 1,561,927 | 1,560,270 | 0.0% | −0.5% |
| `taskleaf` | 216,706 | 217,361 | 216,979 | 217,185 | +0.2% | −0.2% |
| `vtleaf` | 127,578 | 127,454 | 127,202 | 127,527 | 0.0% | −0.2% |
| `voidleaf` | 103,956 | 104,509 | 104,209 | 104,443 | +0.5% | −0.3% |
| `blockingleaf` | 178,526 | 178,864 | 178,808 | 178,815 | +0.2% | 0.0% |

The four cases that slice 2 changed most are within 0.5% of the prototype and 2% to 6% above their bounds (`taskleaf`, `vtleaf`,
`voidleaf` and `blockingleaf`).

Programs, in million instructions, one run a figure:

| Program | Per run, `2dbdb410` | `051a581a` | `6e3f2972` | `11ea2b7d` | Plan 43 and 44 | Slice 2 alone | Once, plan 43 and 44 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `text` | 444 | 445 | 372 | 371 | −16.3% | −16.6% | −7.6% |
| `files` | 1,736 | 1,742 | 1,518 | 1,522 | −12.3% | −12.8% | −8.7% |
| `xmlwrite` | 1,052 | 1,055 | 931 | 932 | −11.4% | −11.7% | −6.9% |
| `gzip` | 124 | 124 | 113 | 114 | −8.0% | −9.3% | −1.9% |
| `xlinq` | 3,962 | 3,978 | 3,745 | 3,743 | −5.5% | −5.8% | −5.1% |
| `zip` | 701 | 704 | 663 | 664 | −5.3% | −5.8% | −1.7% |
| `xmlread` | 1,622 | 1,627 | 1,589 | 1,592 | −1.9% | −2.4% | −1.6% |
| `json` | 368 | 369 | 369 | 369 | +0.2% | −0.2% | +0.2% |

`semaphore` and `parallel` use the thread pool and vary between runs. In eight runs of each build, `semaphore` took 789 to 828 million and
`parallel` 399 to 420 million, and the ranges of the four builds overlap.

### Final wall time

Five binaries ran one after the other in each round: the four builds and a second copy of `2dbdb410` as the control. The order was rotated
between rounds and reversed in every second one. `VirtualDispatchStress` had 40 rounds, the others 24. Each run is a whole process.
Six CI runner containers existed and used no CPU at the checks before and after the instruction runs. A browser, a music
player and, from about the ninth program on, an editor were open; the load average was 2 to 4. A round started when less than 12% of the CPU was in use.

Milliseconds. A change is that of the medians, followed by the range of the change within a round. `N` is 20,000 for
`stored`, `storedvt`, `storedvoid` and `blocking`, 100,000 for `sync`, 5,000 for the other cost cases and 3 for the framework programs.

| Program | `2dbdb410` | `11ea2b7d` | Plan 43 and 44 | Control | Slice 2 alone | `6e3f2972` to `11ea2b7d` |
|---|---:|---:|---:|---:|---:|---:|
| `VirtualDispatchStress` | 241.8 | 239.9 | −0.8% (−3.9% to +1.5%) | +0.9% (−1.8% to +5.1%) | +1.4% (−3.6% to +5.0%) | −2.7% (−6.7% to 0.0%) |
| `AsyncAwaitBenchmark` | 69.8 | 69.8 | 0.0% (−13.1% to +12.0%) | +0.8% (−11.5% to +14.8%) | −0.3% (−10.2% to +13.2%) | +0.4% (−15.2% to +12.4%) |
| the same, built for net11.0 with runtime-async | 82.5 | 82.4 | −0.1% (−8.6% to +8.0%) | −0.4% (−6.4% to +8.0%) | +0.4% (−12.5% to +6.2%) | +0.6% (−3.7% to +12.4%) |
| `ExceptionMessages` | 74.5 | 73.7 | −1.0% (−12.3% to +5.8%) | +0.2% (−5.7% to +7.5%) | −0.8% (−9.4% to +10.2%) | −0.2% (−9.5% to +8.8%) |
| `JsonBenchmark` | 99.0 | 99.4 | +0.4% (−7.6% to +4.8%) | +1.5% (−5.7% to +6.9%) | +0.1% (−6.2% to +4.4%) | −0.5% (−7.2% to +3.7%) |
| `TightLoop` | 165.8 | 165.5 | −0.2% (−4.9% to +6.3%) | 0.0% (−5.1% to +3.7%) | +0.7% (−2.5% to +10.6%) | −0.2% (−5.5% to +5.1%) |
| `StringOpsSimd` | 324.9 | 326.1 | +0.4% (−2.2% to +7.8%) | −0.3% (−3.3% to +8.7%) | −8.8% (−12.4% to −0.6%) | +9.9% (+4.2% to +13.4%) |
| `stored` | 676.5 | 395.0 | −41.6% (−44.4% to −36.4%) | 0.0% (−3.1% to +2.4%) | −41.3% (−43.6% to −37.9%) | −1.2% (−6.0% to +2.8%) |
| `storedvt` | 572.8 | 260.8 | −54.5% (−59.0% to −49.3%) | +0.3% (−13.4% to +9.1%) | −55.7% (−57.5% to −52.8%) | +0.5% (−6.0% to +5.3%) |
| `storedvoid` | 463.7 | 218.8 | −52.8% (−55.7% to −51.3%) | +0.7% (−6.3% to +3.7%) | −53.5% (−55.0% to −51.7%) | −0.1% (−7.3% to +1.8%) |
| `blocking` | 611.0 | 335.9 | −45.0% (−46.7% to −43.1%) | +0.9% (−1.6% to +2.9%) | −44.9% (−46.1% to −42.4%) | −1.1% (−5.5% to +4.6%) |
| `tasksuspend` | 589.9 | 564.9 | −4.2% (−5.6% to −2.3%) | −0.1% (−2.6% to +2.9%) | −4.4% (−6.2% to −1.6%) | −0.1% (−2.3% to +2.1%) |
| `thrown` | 621.9 | 492.6 | −20.8% (−26.9% to −15.1%) | +3.5% (−5.6% to +13.4%) | −21.0% (−30.3% to −15.0%) | −2.4% (−11.0% to +7.8%) |
| `sync` | 133.1 | 120.2 | −9.7% (−13.0% to −4.5%) | +0.3% (−5.4% to +4.4%) | −8.6% (−13.3% to −5.3%) | −1.0% (−7.2% to +3.8%) |
| `suspend` | 349.6 | 348.5 | −0.3% (−4.4% to +6.1%) | −0.1% (−5.5% to +4.0%) | −0.6% (−5.4% to +5.0%) | −0.8% (−3.5% to +3.8%) |
| `suspendcall` | 456.8 | 459.5 | +0.6% (−2.1% to +4.0%) | +0.4% (−2.9% to +2.7%) | −0.1% (−2.2% to +2.0%) | +0.2% (−3.6% to +2.8%) |
| `text` | 171.7 | 151.6 | −11.7% (−15.1% to −8.4%) | −0.2% (−2.6% to +3.4%) | −11.1% (−16.9% to −5.5%) | −1.3% (−5.0% to +0.8%) |
| `files` | 492.9 | 429.7 | −12.8% (−15.1% to −10.3%) | +0.4% (−4.5% to +3.5%) | −12.3% (−16.3% to −10.4%) | −1.1% (−4.6% to +4.6%) |
| `xmlwrite` | 332.8 | 299.1 | −10.1% (−13.0% to −7.2%) | −0.5% (−3.6% to +5.0%) | −9.7% (−15.3% to −5.7%) | −1.2% (−4.9% to +1.9%) |
| `gzip` | 101.0 | 96.6 | −4.4% (−15.0% to +0.1%) | −0.3% (−10.6% to +24.1%) | −3.9% (−8.9% to +2.2%) | +0.6% (−4.6% to +7.3%) |
| `xlinq` | 1010.5 | 935.8 | −7.4% (−8.9% to −5.6%) | +0.4% (−1.3% to +2.9%) | −7.1% (−8.4% to −2.7%) | −1.2% (−6.1% to +1.0%) |
| `zip` | 303.6 | 293.4 | −3.4% (−6.7% to −0.7%) | +0.6% (−2.2% to +5.9%) | −3.4% (−8.9% to +1.1%) | −1.3% (−3.9% to +2.7%) |
| `xmlread` | 449.2 | 435.1 | −3.1% (−7.0% to −0.3%) | +0.2% (−2.9% to +3.3%) | −2.1% (−4.1% to −0.2%) | −1.6% (−4.0% to +0.8%) |
| `json` | 187.9 | 191.1 | +1.7% (−1.8% to +7.6%) | +1.1% (−2.3% to +7.0%) | +0.2% (−4.4% to +7.4%) | 0.0% (−7.9% to +5.1%) |

- The programs that call runtime-async methods without awaiting them at once are faster in every round, except `gzip`, which was slower in
  2 of 24. Wall time falls by about as much as instructions do in `text`, `files` and `xmlwrite`.
- `AsyncAwaitBenchmark` does not change. Built for net10.0 it has state machines. Built with runtime-async it executes
  0.9% fewer instructions, which its wall time is too noisy to show.
- `VirtualDispatchStress` shows no regression over the whole range. Slice 2 alone made it 1.4% slower by medians and slower in 30 of 40
  rounds; the copy of `2dbdb410` was 0.9% slower than the original and slower in 26. The later commits made it faster in every round. Slice 2 executes 0.13% fewer
  instructions here. Code layout would explain a change that comes and goes like this. It was not tested.
- `StringOpsSimd` got 8.8% faster with slice 2 and slower again by as much with the commits after it, at the same number of instructions. The first change
  should not be counted as a saving, and the second is not a cost against the state before the plan.

### Final comparison with `dotnet`

`11ea2b7d` against `dotnet` 11.0.1, or 10.0.16 where the program is built for net10.0. "Before" is `2dbdb410`.

| Case | Before | `main` | What differs on `main`, and why it stays |
|---|---|---|---|
| [`43-deferred-outcomes.cs`](43-deferred-outcomes.cs), 164 lines | 6 lines differ and 2 are extra | 5 lines differ | Type names. Three suspended tasks are `AsyncStateMachineBox`, not `RuntimeAsyncTask`: the VM keeps CoreLib's builder. Two canceled tasks are `Task<VoidTaskResult>`, not `Task`: no public API keeps the exception object ([decision 3](../43-deferred-activation.md#decisions-for-the-maintainer)) |
| [`43-deferred-composition.cs`](43-deferred-composition.cs), 124 lines | same | same | |
| The same with `TA` set: `OnCompleted` throws | differs | differs | `dotnet` calls the `UnhandledException` handler, prints the task's status and aborts. The VM reports the same exception and ends with status 1. General defect, not of async methods; logged |
| `jmp` in a body, for the four return types, with handlers in the body, and through a delegate, a multicast delegate and reflection | runs the body, then stops | same except `HResult` | `HResult` is 0, not `0x8013153A`; logged |
| `jmp` in a body that is awaited at once | not reached | same | |
| `ldtoken` of a struct with a `Synchronized` method, called for a task | trace lacks the body, `HResult` 0 | same except `HResult` | `HResult` is 0, not `0x80131522`; logged |
| The same, awaited at once | trace lacks the body | same | |
| A thrown object that is not an `Exception` | differs | differs | No `RuntimeWrappedException`; logged |
| [Program A of plan 40](40-runtime-async.md#program-a), for net10.0 and for net11.0 with runtime-async | same | same | |
| [`42-framework-async.cs`](42-framework-async.cs): `text`, `files`, `xmlwrite`, `xmlread`, `xlinq`, `gzip`, `zip`, `json`, `semaphore`, `parallel` | same | same | |
| The same program: `sockets`, `http` | right output, then never exits | same | Plan 44 fixed the exit |

The [differences that plan 42 left](42-direct-async-calls.md#differences-from-dotnet-that-remain) were not probed again.

The differential fixtures for net11.0 pass: 38 with default features and 30 with `--no-default-features`, which has no thread-pool
fixtures.

### Defects reproduced

Each was reproduced once on `11ea2b7d` with a small program, and behaves the same on `2dbdb410`, so plan 43 did not cause it. Plan 43 fixed none.
The first was fixed afterwards; the others are under [Not yet planned](../README.md#not-yet-planned).

| Trigger | `dotnet` | VM |
|---|---|---|
| `static int F(int d) { try { return d + M(d); } finally { N(); } }`, where `M` throws and the caller of `F` catches | `N` runs, the caller catches | "Internal error: invocation destination stack window is inconsistent", status 1; `N` does not run |
| The same with `return M(d) + d;` | the same | the same as `dotnet` |
| `throw Unsafe.As<Exception>(new object())` in a method called under `catch (Exception)`, then a bare `catch` | `catch (Exception)` gets a `RuntimeWrappedException` | the bare `catch` runs |
| The same throw in a runtime-async method called for a task | `Faulted`, `RuntimeWrappedException` | the object reaches the caller |
| `throw Unsafe.As<Exception>("text")` | as for `new object()` | panics: "called ObjectRef::as_object on non-object heap reference: variant=Str", status 101 |
| `e.HResult` after `1 / zero` | `0x80020012` | 0 |
| after a null dereference | `0x80004003` | 0 |
| after `array[5]` of one element | `0x80131508` | 0 |
| after a failed cast | `0x80004002` | 0 |
| after an overflow in `checked`, and after `new int[-1]` | `0x80131516` | 0 |
| after `throw new Exception()` or `throw new DivideByZeroException()` | nonzero | the same as `dotnet` |
| A thread throws and `AppDomain.UnhandledException` has a handler | the handler runs, status 134 | the handler does not run, status 1 |

### What a throw costs

`thrown` and `caught` cost about 1.6 million instructions, which looks like the price of a throw. It is not. One loop on `11ea2b7d`, `N=5000`,
mean of two runs that differ by up to 1%, net11.0; net10.0 is within 2%. The counts include the finalizer thread. Times are one loop of 5,000
on the VM and one of 50,000 on `dotnet`, so they are rough:

| Each iteration | Instructions | VM | `dotnet` 11.0.1 |
|---|---:|---:|---:|
| nothing | 24,500 | 2.5 µs | 0.1 µs |
| `new Exception()` | 46,000 | 4.2 µs | 0.1 µs |
| the same, thrown by a callee and caught | 78,100 | 6.5 µs | 0.9 µs |
| `ExceptionDispatchInfo.Capture(new Exception())` | 87,900 | 7.3 µs | 0.1 µs |
| `Task.FromException<int>(new Exception())` | 1,443,000 | 68 and 78 µs | 0.4 µs |
| the same, and `Task.Exception` read | 2,237,000 | 174 µs | 0.4 µs |

A throw and catch one frame up adds about 32,000 instructions to the exception. Recursion 50 deep adds about 3,800 a frame. Making the
faulted task adds 1.4 million.

A VM profile of the `Task.FromException` case (`N=20000`, 3,320 samples) has 37% of the CPU time in `TaskExceptionHolder.Finalize`, which runs for a
task whose exception nobody read. 30% of the time is `SR.get_TaskExceptionHolder_UnhandledException`, a lookup by
`ResourceManager`. Reading the exception avoids the finalizer's work but makes an `AggregateException`, and costs more. That its message
is looked up the same way is likely, but this case was not profiled.

### Not measured in slice 3

- What fewer allocations do to collections. The wall times contain the effect, but it was not separated.
- Why `sync` costs 18% fewer instructions since slice 2. It is also 9% faster in wall time.
- `ef_inmemory` and the other `end_to_end` fixtures that are not in the table. Slice 2 measured them in seven rounds.
- Server programs.
