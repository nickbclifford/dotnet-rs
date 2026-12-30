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

## Not measured or tested

- Wall time.
- An exception object that does not derive from `Exception`, which only IL can throw.
- The prototype without the `multithreading` feature, under clippy or under Miri.
- Server programs.
