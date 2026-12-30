# Deferred activation of runtime-async methods

**Status:** In progress; slice 1 of 3 is done
**Outcome:** A call of a runtime-async method that needs a task runs the method's body at once, in a frame of its
own. If the body returns or throws, the caller gets a finished task and no `AsyncActivation` was created; one is
created only when the body suspends. Contexts, exceptions, handler order, task status and stack traces match
`dotnet` 11.0.1 in differential fixtures.

**Dependencies:** [plan 42](42-direct-async-calls.md) (complete).

## Problem

A runtime-async method whose caller does not await it at once goes through `start_async_invocation`
(`crates/dotnet-vm/src/stack/runtime_async.rs`). It saves the arguments in a heap object, and
`RuntimeAsync.StartTaskOf<T>` allocates an `AsyncActivation<T>`, whose builder runs
`Start`, `MoveNext` and `Run` before the body gets a frame. All of that serves a suspension. In twelve programs over
framework async methods, 98% of these calls did not suspend
([evidence](evidence/42-direct-async-calls.md#invocations)). Each costs 275,000 to 404,000 instructions, against
104,000 to 217,000 for a non-async method that returns the same finished task.

A program can see one effect: `new StackTrace()` in such a body lists `AsyncMethodBuilderCore.Start`, where CoreCLR
lists only the program's methods.

**A prototype confirms the design below.** It handles returns, exceptions and suspensions, passes the 1,458 tests of
`dotnet-cli` and `dotnet-vm` with default features, and comes within 6% of the non-async callee. The programs that read or
write text, files, XML and archives execute 2% to 16% fewer instructions
([evidence](evidence/43-deferred-activation.md)). It is not in the repository.

## Scope

In: every call that takes the task path today (a non-async caller, a stored task, reflection, a multicast delegate, a
segment entry point), for the four return types.

Out:

- **Calls through a method that only returns the task.** `StreamReader.ReadLineAsync` returns the task of
  `ReadLineAsyncInternal`. Running that directly for an awaiting caller could reach 19% of the task invocations measured
  and needs its own recogniser. Such calls get a deferred body here.
- **The cost of a finished task.** `Task.FromResult` and the `Await` of its result are most of what is left. Any code
  that uses tasks pays it.
- **The cost of a suspension.** It falls by about 4% on the side.
- **A native implementation of the finished task.** The VM would have to know the layout of `Task<T>`.

## Design

### Frame state

A body's frame already records who receives what the body produces, for a directly awaited one. A caller that needs a
task becomes a third receiver:

```rust
/// Set on the body of a runtime-async method, unless `RuntimeAsync.Resume` runs it for its activation.
enum AsyncEntry<'gc> { None, Body(Box<AsyncReceiver<'gc>>) }   // `Awaited(Box<AwaitingCaller>)` today

enum AsyncReceiver<'gc> {
    /// The frame below awaits the body directly.        (`Running` today)
    Caller(ThreadContexts<'gc>),
    /// A detached method awaits it.                     (`Suspended` today)
    SuspendedCaller(ObjectRef<'gc>),
    /// The return destination expects a task. The contexts are those of the call.
    Task(ThreadContexts<'gc>),
}
```

The variant goes inside the box because a second boxed variant of `AsyncEntry` would add a word to every frame.

`install_invocation_frame` decides as it does now. `AsyncInvocation::Task` then installs the body's own frame with the
return destination of the call and sets `Task(thread_contexts())`. The arguments stay where they are. No other frame
is involved, so `Caller`, `Native` and `SegmentRoot` destinations need no cases of their own. The kind of task is
`AsyncBody::returns` of the frame's method and is not stored again.

A frame with this entry has an obligation, so `should_honor_tail_call` is false for it, as for the others.

The body ends in one of three ways. In each the VM removes its frame and calls a support method with the frame's return
destination, as `return_through_context_restore` does today for `Leave`. That method returns the task.

| The body | Support method | What it does |
|---|---|---|
| returns, contexts unchanged | `Completed*(result)` | wraps the result |
| returns, contexts changed | `Completed*(result, execution, synchronization)` | `LeaveVoid`, then wraps |
| throws | `Faulted*(exception, execution, synchronization)` | `LeaveVoid`, then a faulted or canceled task |
| suspends | `Activate*(suspended, execution, synchronization)` | creates the activation, registers it, `LeaveVoid`, returns its task |

`*` is one of `Task`, `TaskOf<T>`, `ValueTask`, `ValueTaskOf<T>`: sixteen short methods, found through one table by
return kind and ending.

### A return

The wrappers use public API and give back the objects CoreCLR's thunk does:

| Returns | Wrapper |
|---|---|
| `Task` | `Task.CompletedTask` |
| `Task<T>` | `Task.FromResult(result)` |
| `ValueTask` | `default` |
| `ValueTask<T>` | `new ValueTask<T>(result)` |

Task identity can be observed, and it does not change. `Task.FromResult` holds the cache for null, `bool`, `int` from −1 to 8 and
small default values, and the builder's `SetResult` calls it today. A probe compared nine cached and three uncached
values.

### Contexts

`AsyncMethodBuilderCore.Start` saves the two contexts, and restores the synchronization context first and then the
execution context. The frame saves them at the call, and `LeaveVoid` restores in that order. `AsyncLocal` handlers run
during `LeaveVoid`, once, with the callee's value as the previous one. The common case compares two references and calls
nothing.

After a suspension the innermost method's contexts are still current. `Activate*` registers the awaited operation under
them, because the builder captures the execution context there. `LeaveVoid` then goes back to the caller's in one step. A
chain that set 9 and then 7 under a caller with 1 notifies `7->1`, as on CoreCLR.

### An exception

The exception must end at the body's frame, and the first pass has to know that. Otherwise a filter in the caller would
run, before the body's `finally` blocks.

**First pass.** `search_for_handler` looks at the body's own regions first. If none matches, the frame's receiver is
`Task` and the object derives from `Exception`, the search ends there, as at a `catch (Exception)` around the call. The
frame is in the trace by then and nothing below it is, so `new StackTrace(e)` on the faulted task ends with the body. A
native call made by the body itself is asked first, as today.

**Second pass.** A new target, `UnwindTarget::Task(FrameAddress)`, runs the `finally` and `fault` blocks above and in the
frame. Direct callees above it get their contexts restored on the way, as now. At the target the VM

1. discards the saved handler unwinds of the frame and resumes the one below, as for a `catch` in a callee;
2. takes the contexts and the return destination, and removes the frame;
3. calls `Faulted*`.

Step 2 must not use `unwind_frame`. That also retires native work of the frame below, which for `MethodInfo.Invoke` or a
multicast delegate is where the task has to go. The first version of the prototype stopped the VM here with
"stale native return destination".

**The task.** `Faulted*` uses the public builder: `AsyncTaskMethodBuilder<T>.Create()`, `SetException(e)`, `Task`. It maps an
`OperationCanceledException` to a canceled task that keeps the exception object and its token, which
`Task.FromException` and `Task.FromCanceled` do not. For a `Task` without a result see decision 3.

**`ExceptionDispatchInfo`.** Nothing changes. The task holds the exception as `TrySetException` stores it. `GetResult`
rethrows it, and the trace continues from the body to the rethrowing method.

**Nested control flow.** An exception inside a filter's callee ends at a deferred body before the search reaches the
filter's frame. One inside a `finally`, or in an `AsyncLocal` handler that an unwind called, ends in a frame above the one
the interrupted unwind has reached, so that unwind resumes. The probe programs cover each case.

**What stays an exception of the call.** `NullReferenceException` for a null receiver and `TypeInitializationException`
are raised before the body has a frame. On CoreCLR 11.0.1 they reach the caller as well.

### A suspension

`suspension_base` walks down over directly called bodies as it does now and accepts a root whose receiver is `Task`. Such a
root needs no `Resume` below it. The checks for handlers, filters and native work are the same.

`suspend_async_frames` detaches the chain as now. Its callers become `AwaitingCallee` objects, and the innermost one becomes an
`Awaiting`. The root's holder has no caller, because a task receives its result. Then:

- If the root was run by `Resume`, that call's method returns the `Awaiting`, as now.
- If the root's receiver was `Task`, the VM calls `Activate*` with the root's return destination.

`Activate*` creates today's activation with `suspended` as its first invocation and runs the statements that follow
`Run` in `MoveNext`: `SimpleAwaitingOf(suspended) ?? Suspended(suspended)`, then `AwaitUnsafeOnCompleted`. They stay
inside a `try` that calls `SetException`, as in `MoveNext`. The operation may complete during the registration, or
on another thread before `Activate*` returns. Both happen today, and the order is the same: `_frames` and the builder's
task are written before the awaiter sees the continuation.

From then on nothing is new. The activation resumes a root with the entry `None`, and `RunCallees` continues the
callers. A chain may be direct above a deferred root, and a method that a resumed body calls may be deferred itself.

### What is removed

When suspensions are deferred, nothing starts an invocation up front. `AsyncRecord::Start`, `start_async_invocation` and the
four `Start*` methods go away.

A body that contains `jmp` still needs them today, because `jmp` replaces the frame that holds the contexts.
On CoreCLR 11.0.1 such a method produces a task faulted with `InvalidProgramException`, whatever it jumps to. The VM
runs the target and then fails on the task it returns. So the VM raises `InvalidProgramException` in the
body's frame before its first instruction. `AsyncBody::runs_directly` then no longer chooses a path and becomes
`contains_jmp`.

### Boundary with CoreLib

No new private member, `QCall` or intrinsic is needed. The three members that plan 42 lists (decision 1 there) cover the
contexts: `Thread._executionContext`, `Thread._synchronizationContext` and `ExecutionContext.RestoreInternal`. Everything new in the
support library is public API.

## Slices

Each slice runs the clippy and nextest lanes, `scripts/check_doc_drift.sh` and `scripts/check_provenance_lints.sh`.

1. **`jmp` in a runtime-async body (done).** It raises `InvalidProgramException`, through the task or at the direct await.
   `runs_directly` became `contains_jmp`, which no longer chooses the path: a body with `jmp` can be a direct callee.
   `install_invocation_frame` fails before it installs the body's frame, so a handler of the body that covers its first
   instruction does not catch the exception. On the task path the body is installed by `RuntimeAsync.Resume`, and the
   exception faults the task; on the direct path the caller gets it at its await. It is raised even if the `jmp`
   instruction is never reached. Tests in `direct_async_tests.rs`: `a_jumping_method_returns_a_faulted_task` and
   `a_directly_awaited_jumping_method_throws_at_the_await`.

   **For slice 2:** once the call itself installs a deferred body, failing before the frame would throw from the call.
   That path still has to produce a faulted task, and the body's handlers must not see the exception.
2. **Deferred bodies.** The frame entry, `Completed*`, `Faulted*`, the unwinder target, `Activate*` and the new root
   in `suspension_base`, for every method, and the removals above. The maintainer chose one slice for returns,
   exceptions and suspensions (decision 2).

   Fixtures in `async/`: `deferred_results_42.cs` (each return kind, identity, contexts and notifications) and
   `deferred_exceptions_42.cs` (handler order, cancellation, traces before and after `GetResult`,
   calls in filters, handlers and `AsyncLocal` handlers, `MethodInfo.Invoke`, multicast delegates). The probe programs are
   the starting point.

   Also `async/deferred_suspends_42.cs` (a root alone and with direct callees, exceptions before and after the
   suspension, notifications, suppressed flow, a completion inside `OnCompleted`, struct and generic
   methods, collections), `async/running_stack_trace_42.cs` (`new StackTrace()` before a suspension) and
   `pool/deferred_changes_threads_42.cs` (`Task.Yield`, `Task.Delay`, a completion that races with the return of the
   task, an `OnCompleted` that throws).

   Miri: a frame with receiver `Task` whose contexts nothing else refers to survives a collection, and a chain with
   a deferred root is suspended, collected and resumed. The existing
   `suspended_chain_survives_collection` covers a root under `Resume`. Creating the activation needs CoreLib, so the VM
   operation is split: one part detaches the chain and returns the object, the contexts and the destination, and the
   test calls that part. New selectors go into the `async-chain` shards of `ci.yml` in both
   configurations, and into the `ASYNC` set of `scripts/tests/test_ci_cross_arena_manifest.py`.
3. **Measure and close.** Repeat the tables below with the final code, and update `docs/EXCEPTION_HANDLING.md` and the README
   entries on deferred activation and on the stack traces of a running method.

2 can remove the up-front path only after 1.

### Bounds

Instructions per iteration ([evidence](evidence/43-deferred-activation.md#instructions)). "Now" and "Prototype" are
measured. "Bound" is a non-async callee that returns the same finished task, also measured.

| Case | Now | Prototype | Bound | What the bound leaves out |
|---|---:|---:|---:|---|
| `Task<int>`, stored, then awaited (`stored`) | 404,247 | 224,247 | 216,747 | saving and comparing the contexts, about 2,400; the call of the wrapper |
| `ValueTask<int>` (`storedvt`) | 342,347 | 134,424 | 127,219 | the same |
| `Task` (`storedvoid`) | 275,195 | 107,092 | 103,970 | the same |
| `Task<int>`, blocking caller (`blocking`) | 364,209 | 183,603 | 178,355 | the same |
| Suspends once (`tasksuspend`) | 1,366,031 | 1,316,606 | not known | |
| Throws at once (`thrown`) | 2,190,352 | 1,830,870 | not known; 1,544,799 for a non-async `throw`, `catch` and `Task.FromException` | the difference between two ways to unwind |

**Prediction:** the final code reaches the prototype's figures within 2%. It adds one check per call for `jmp`,
which the scan has already answered, and a `try` around the registration. It does the same work otherwise.

A program saves about what plan 42 calculated as its bound: `text` 16.4%, `files` 12.5%, `xmlwrite` 11.4%, `gzip`
8.6%, `xlinq` 5.7%, `zip` 5.4%, `xmlread` 2.0% and `json` nothing. In a process that runs its program once, the
range is 0% to 9%.

Not included in any of these: wall time, allocation and collection.

## Verification

- The net11 fixtures from plans 40 and 42 pass unchanged on both configurations.
- `direct_async_tests.rs` asserts which bodies ran directly and which were deferred, with a test-only log like
  `DIRECT_ASYNC_CALLS`.
- Unit tests for the unwinder: the search stops at a deferred body and not at a direct one; `finally` blocks run
  before the frame goes; a body called by native code delivers its task; an unwind that was running a `finally` resumes.
- [`43-deferred-outcomes.cs`](evidence/43-deferred-outcomes.cs) and
  [`43-deferred-composition.cs`](evidence/43-deferred-composition.cs) print what they print on `dotnet` 11.0.1, except for
  the type names in decision 3.
- `plain`, `sync`, `suspend` and `suspendcall` stay within 1% of their costs before the plan, or the cause of the change is
  known. No count is a CI gate.
- Compare interleaved wall time on the `end_to_end` benchmarks before and after slice 2, on an idle machine. A regression
  above noise blocks it.

## Decisions for the maintainer

Decided on 2026-12-29: the recommendation for 1, 3, 4 and 5; for 2 the alternative, so returns, exceptions and
suspensions land as one slice. The slices above are numbered accordingly, and the three framework gaps under
"Not yet planned" come before slice 1.

1. **A frame state in the VM, or a managed thunk.** Recommended: the frame state. The thunk is a support method that runs
   the body in a `try`, which is close to what CoreCLR does and leaves the unwinder alone. A version without
   contexts and suspensions costs 252,882 for `stored`, against 224,000, and still allocates the object that holds the
   arguments. Choose it if another unwind target is worse than about 29,000 instructions a call, plus what the
   contexts add.
2. **Returns and exceptions in a slice before suspensions.** Recommended: yes. The first holds all of the unwinder's
   change with a small set of callees. The price is a temporary restriction, and one slice during which a delegate to
   `AsyncHelpers.Await` cannot suspend a deferred body. Merge them if that is not worth a second review. The prototype did both in 258
   lines.
3. **The type of a faulted `Task` without a result.** `t.GetType()` is `Task` on CoreCLR and `Task<VoidTaskResult>` on
   the VM, because the builder makes it. Recommended: use `Task.FromException` for a fault, which gives a plain `Task`, and the
   builder for a cancellation, where no public API keeps the exception object. The canceled task then still differs. An
   exact match needs the internal `Task` constructor and `TrySetCanceled`, which is not worth a new private dependency.
   Use the builder for both if one path is worth more than the match.
4. **`InvalidProgramException` for `jmp`.** Recommended: yes. It is what CoreCLR 11.0.1 does, and it removes the last user of the
   up-front path. The alternative keeps five methods and a record for programs that no compiler emits and that fail
   today.
5. **When.** Plan 42 recommended not to put this ahead of correctness work. The prototype does not change that: it shows
   the saving is real, and nothing depends on it. Recommended: after the three framework gaps that plan 42
   found, which stop or hang programs. Start now if programs like `text` and `files` matter more.

## Not determined

- Wall time, and what fewer allocations do to collections.
- Why the prototype makes a direct call (`sync`) 17% cheaper. It changes nothing there on purpose. Slice 3 should not count it.
- An exception object that does not derive from `Exception`. Only IL can throw one. The search passes a
  deferred body then, as the activation's `catch (Exception)` does today, so the unwinder has to restore the contexts of
  a `Task` receiver that it passes. CoreCLR's behaviour was not probed.
- The prototype in the `--no-default-features` configuration and under Miri.
