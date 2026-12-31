# Direct async-to-async calls

**Status:** Complete; deferred activation is [plan 43](43-deferred-activation.md)
**Outcome:** A runtime-async method that calls another one and awaits it at once runs it as an ordinary
callee, with no activation and no task, whether or not it suspends. Every other way to reach the method
still produces a task. Results, exceptions, stack traces, context flow and the thread or context each
caller continues on match `dotnet` 11.0.1 in differential fixtures.

**Dependencies:** [plan 40](40-runtime-async.md) (complete).

## Problem

Before this plan, every call of a runtime-async method went through `start_async_invocation`
(`crates/dotnet-vm/src/stack/runtime_async.rs`), which allocated a holder for the arguments, an
`AsyncActivation<T>` and a task. The next instruction is nearly always `AsyncHelpers.Await`, which takes
the task apart again. The [slice 5 measurements](evidence/40-runtime-async.md#slice-5) of plan 40 put a
call that does not suspend at 395,626 instructions against 9,524 for a non-async call, and each further
suspended callee at about 1.66 million.

The detour is also visible to programs. Four probe programs, built for net11.0 with
`runtime-async=on` in Release and run on 11.0.1 (2026-12-29, VM at `cb84a643`), differ as follows:

| Observation | `dotnet` 11.0.1 | VM |
|---|---|---|
| `new StackTrace(e).ToString()` for a throw under three nested async callees | the user methods only | adds `RunVoid`, `MoveNext` and "End of stack trace from previous location" per callee |
| `catch when` in the caller, `finally` in the callee, callee did not suspend | filter, then `finally`; the filter sees the callee's `AsyncLocal` value | `finally`, then filter; the filter sees the caller's value |
| The same after the callee suspended | `finally`, then filter; the caller's value | same as `dotnet` |
| `AsyncLocal` change notifications when a callee that set 7 suspends under a caller that set 1 | `7->0` | `7->1`, `1->0` |
| Notifications when that chain finishes, the callee having set 107 | `107->1`, `1->0` | `107->1`, `1->107`, `107->0` |

What the two already agree on, and this plan must keep: where each caller continues under a custom
`SynchronizationContext`, a custom `TaskScheduler`, `ConfigureAwait(false)` and a suppressed flow (a
seven-case probe printed the same lines); cancellation (same exception object, token and `Canceled`
status); `NullReferenceException` from a `callvirt` on null; and overrides that are not async.

## Scope

In: `call`, `callvirt` and both `constrained.` forms of a runtime-async method followed by its `Await`,
with and without `ConfigureAwait(bool)`; a chain of such calls suspended and resumed as a unit;
`ValueTask<T>` results that hold their value; hiding the support frames from stack traces; and a
measurement that decides deferred activation.

Out:

- **CoreCLR's continuation protocol.** Its sources (`~/Desktop/runtime` at `f5645e2a`, June 2026) are
  used for semantics only. Nothing here runs or models `Continuation`, `AsyncSuspend` or `TailAwait`.
- **Deferred activation.** Slice 5 measured what is left for it; see decision 8.
- **`ConfigureAwait(ConfigureAwaitOptions)` with any option but the constants `None` and
  `ContinueOnCapturedContext`**, and a `ConfigureAwait` whose argument is not a constant. They keep the
  task path, which handles every option. The two constants mean the same as `ConfigureAwait(false)` and
  `(true)` and run directly, as on CoreCLR 11.0.1.
- **State-machine and non-async callees.** They return a real task, and there is nothing to skip.
- **`Exception.StackTrace` as a string.** It loses the captured frames at any `ExceptionDispatchInfo`
  rethrow, a separate entry under "Not yet planned". Fixtures here compare `new StackTrace(e)`.

## Design

### Recognising the call site

Roslyn (SDK 11.0.101) emits these shapes. `M` is any call instruction, with its `constrained.` prefix,
which dotnetdll folds into the instruction.

| Source | IL after the arguments | Await is at |
|---|---|---|
| `await M()`, any of the four return types | `M; call Await` | `M` + 1 |
| `await TaskM().ConfigureAwait(false)` | `M; ldc.i4.0; callvirt ConfigureAwait(bool); call Await` | `M` + 3 |
| `await ValueTaskM().ConfigureAwait(false)` | `M; stloc x; ldloca x; ldc.i4.0; call ConfigureAwait(bool); call Await` | `M` + 5 |

The second row also holds for `ConfigureAwait(ConfigureAwaitOptions)` with the constant 0 (`None`) or 1
(`ContinueOnCapturedContext`); only `Task` and `Task<T>` have that overload.

Slice 4 compiled each kind of call with and without optimization and got these shapes in both.

Generic, virtual, interface, static abstract, struct-receiver and delegate calls all produce the same
rows. A task kept in a local (`var t = M(); return await t;`) also does in Release, because Roslyn removes
the local; in Debug the `stloc`/`ldloc` pair stays and the site is not recognised. A `ValueTask` kept in a
local before `ConfigureAwait` has the third row in both.

CoreCLR's JIT matches the same three shapes (`impMatchTaskAwaitPattern`, `jit/importer.cpp`), and only
within one basic block. So a site is not recorded if a branch leads into it, or if a protected region or
handler begins or ends inside it. Two cases follow, and probes on 11.0.1 show a task in both:

- In `await (c ? M(1) : M(2))` one arm falls through to the await and the other branches to it. Neither is
  recognised. Slice 2 recognised the first.
- In `var v = M(); try { await v.ConfigureAwait(false); } catch { }` the region begins at the `ldloca`.

After a call through a delegate or a function pointer CoreCLR recognises nothing: the filter of a caller
runs after the callee's `finally`, and the local of the third row gets the value task. The last two rows
follow it. The first row does not since slice 2, which is under "Not yet planned".

**When.** `build_method_info` scans the instructions of a runtime-async method
(`crates/dotnet-vm/src/async_body.rs`) and stores the result in `MethodInfo::async_body`, which the VM
caches per method instantiation:

```rust
struct AsyncBody {
    returns: AsyncReturn,
    await_sites: Box<[AwaitSite]>, // ordered by call
    runs_directly: bool,           // the IL contains no jmp
}
/// A call whose task the next instructions await and nothing else can see.
struct AwaitSite {
    call: usize,            // index of M
    awaited: usize,         // index of the Await call
    expects: AsyncReturn,   // the task kind that is awaited
    continue_on: ContinueOn,
}
enum ContinueOn { CapturedContext, AnyContext }
```

`runs_directly` is false for a body that contains `jmp`, which replaces the frame that holds the contexts.
In slice 2 it was also false for a body that names an `AsyncHelpers` member. A `tail.` call from a direct callee runs as an ordinary call for the same reason.

`Await` and `ConfigureAwait` are identified by resolving their tokens, after a check on the name of the
declaring type or of the member. `locate_method` already sends every reference to `AsyncHelpers` to the
replacement type, so there is one type to compare with. `ConfigureAwait` must take a `bool`, and the
`Await` overload must take what that `ConfigureAwait` returns. A site inside a `catch`, `filter`, `finally` or `fault` handler is not recorded: a
suspension is invalid there, and the task path reports it from the right method.

**At the call.** `install_invocation_frame` is where every dispatch path meets and where a runtime-async
method is sent to its `Start*` method today. The decision becomes a value:

```rust
enum AsyncInvocation { Direct(AwaitSite), Task(AsyncReturn) }
```

It is `Direct` when the entry is `FrameEntry::Call`, the return destination is `Caller` naming the
current frame at its current instruction, that instruction is an `AwaitSite`, and the resolved method's
return kind equals `expects`. Everything else is `Task`: `MethodInfo.Invoke`, a non-async caller, a
stored task, `Task.WhenAll(M(), N())`, a segment entry point, and each target of a multicast delegate,
whose destination is `Native`. The test sees the method chosen by virtual dispatch, so an override that
is a state machine or not async runs unchanged. The lookup happens only for a runtime-async callee;
other calls pay nothing.

`expects` must match exactly. This covers two cases in which the callee returns `Task<int>` and the
awaited type is `Task`: an override with a covariant return, for which CoreCLR has a result-dropping
thunk, and `Task t = M(); await t;`, for which CoreCLR 11.0.1 throws `InvalidProgramException`
(observed). Both take the task path and work.

### The direct callee

The VM moves the caller's instruction index from the call to the `Await` and installs the callee's own
frame with that instruction as its return destination. The callee's IL already returns the bare `T`, or
nothing, which is what the `Await` call would return. So `ret` is an ordinary return, an exception
unwinds by the ordinary rules, and no filter or `finally` needs special handling. The call and its
`Await` are in the same protected regions, because a site lies in one basic block. The local of the
value-task shape is not written and keeps what it held before (decision 3).

One thing does need work. A callee's changes to `ExecutionContext` and `SynchronizationContext` must not
reach its caller. `AsyncMethodBuilderCore.Start` ensures that today. A frame therefore records how it
was entered:

```rust
enum AsyncEntry<'gc> {
    /// Not a runtime-async body, or one that `RuntimeAsync.Resume` runs. The activation owns the contexts.
    None,
    /// Called directly by the frame below, with the contexts the thread had at the call.
    /// Slice 3 renamed it and gave it a second case; see "Suspension".
    Direct(Box<ThreadContexts<'gc>>),
}
struct ThreadContexts<'gc> { execution: ObjectRef<'gc>, synchronization: ObjectRef<'gc> }
```

The contexts are boxed so that every other frame grows by one word instead of three.

- **Return.** `return_frame` compares the two references with the thread's current ones. If they are the
  same, as in the common case, it returns. If not, it installs a support method
  `RuntimeAsync.Leave<T>(T result, ExecutionContext, SynchronizationContext)` with the callee's return
  destination; that method restores the contexts and returns `result`. A `Task` or `ValueTask` callee
  uses a form without a result.
- **Exception.** The unwinder pops the callee's frame after the callee's own handlers have run, then
  restores before it looks at the caller's handlers. Restoring can call `AsyncLocal` handlers, so it is a
  managed call made during the unwind: `RuntimeAsync.LeaveVoid`, in a frame above the caller whose return
  destination is the new `FrameReturnDestination::Unwind`. Its delivery does what `endfinally` does, and
  `ExecutingHandler` is the state while it runs. The CLR restores in a `fault` block, with the callee's
  frame still there. Popping first needs no mark for "already restored", and an exception inside the
  restore cannot be matched against the callee's handlers. An `AsyncLocal` handler can tell only by taking
  a stack trace, which lacks the callee.

  `leave` and `throw` inside the restore save the interrupted unwind in `handler_unwinds`. An entry there
  named the handler it was running; it now holds an `UnwindStep`, either `Handler` or `Call`.

The VM reads `_executionContext` and `_synchronizationContext` of CoreLib's `Thread` by name, as it does
five other fields of that type (`write_thread_field`, `stack/context_ops.rs`). `RuntimeAsync` restores
through an InternalCall that redirects to CoreLib's `ExecutionContext.RestoreInternal`. The public
`Restore` rejects null, which is how CoreLib stores the default context. The fields and the method are
the same in 10.0.16 and 11.0.1. See decision 1.

### Suspension

`Suspend` walks down from the `AsyncHelpers` frame while each body was called directly by the frame
below it, ending at the body that `Resume` runs. Those frames are contiguous by construction: anything
between two async bodies means the inner one was started as a task. The existing checks
(`suspension_base`) apply to every frame in the range.

Each method becomes its own holder. The chain is not saved as one block:

```rust
enum AsyncRecord {
    Start { method, generics },   // removed by plan 43
    /// The innermost method and its AsyncHelpers frame, waiting for an `Awaiting`.
    Awaiting { frames: Box<[SavedFrame; 2]> },
    /// A caller waiting for the method it called, with the contexts it had at the call.
    AwaitingCallee { frame: SavedFrame },
    /// A caller that can go on, with what its callee returned.
    Returned,
    /// A caller that can go on, with the exception that ended its callee.
    Threw,
}
```

The reason is what happens when a resumed callee finishes. Its caller may have to continue on another
context or thread, and must run under its own execution context. That decision comes between two frames
and needs managed code. Rebuilding the whole stack at once would hide the point where it is made, and
would copy every caller at each suspension of a loop in the leaf. With separate holders a caller is saved
once and rebuilt once, however often its callee suspends. CoreCLR's dispatcher works the same way.

The holders form a list. An `Awaiting` or `AwaitingCallee` refers to the holder of the method that awaits
it, so an activation keeps one reference, to the innermost, and there is no stack of callers to keep in
step with it. When a body runs whose caller is suspended, its frame says so:

```rust
enum AsyncEntry<'gc> { None, Awaited(Box<AwaitingCaller<'gc>>) }
enum AwaitingCaller<'gc> {
    Running(ThreadContexts<'gc>), // the frame below; `Direct` in slice 2
    Suspended(ObjectRef<'gc>),    // the holder of an `AwaitingCallee`
}
```

`return_frame` puts the result of a body with a `Suspended` caller in a `Returned` holder, so managed code
never names its type. If that body suspends again, its new holder refers to the same caller.

A caller's contexts are its callee's `Running` entry, so nothing new is captured. `Suspend` leaves the
thread's contexts alone. The innermost method's contexts are still current while the awaited operation is
registered, and `Builder.Start` or `ExecutionContext.Run` then restores the root's in one step, which
gives the CLR's notifications.

The activation stays the managed half and becomes a loop (`RuntimeAsync.RunCallees` and the four
`MoveNext` methods):

1. Run the invocation. If another method awaits it, `Run` does nothing and `RunCallees` runs it with
   `ResumeCallee`; the outermost method is run by `Run`, which knows the result type.
2. If it suspended, register the activation with the `Awaiting` and return.
3. If it returned or threw and a caller is waiting, decide where that caller continues. Here: restore its
   execution context and go to 1. Elsewhere: schedule the activation there and return.
4. If no caller is waiting, complete the builder.

The value is pushed as the result of the caller's `Await`. An exception is raised at that instruction as
a continuing throw (`throw_continuing`), so the trace grows by one frame per caller without a boundary
marker. A caller whose await is not inside a protected region is not resumed for an exception: `ThrowInto`
adds it to the trace and goes on to the next. This is CoreCLR's behaviour and a program can see it,
because a caller that is passed over is never posted to its context.

**Where a caller continues** follows CoreCLR's `QueueContinuationFollowUpActionIfNecessary`:

| Captured at the suspension | Continues here when | Otherwise |
|---|---|---|
| A `SynchronizationContext` of a derived type | it is current | `Post` |
| A non-default `TaskScheduler` | never decided here | the scheduler, which may run it inline |
| Neither, or `AnyContext` | no derived context and no scheduler is current | the thread pool, local queue |

`AnyContext` is not saved with the caller. A saved caller is at its `Await` instruction, so the VM finds the
site again from the instruction index (`AsyncBody::await_site_awaited_at`). `CapturedContextOf` returns null
for such a caller, and `Suspended` makes no `SchedulerReturn` for it. The caller's execution context is
restored as for any other.

For the scheduler row the activation registers with a `TaskCompletionSource` when it suspends
(`SchedulerReturn`), and completes it to continue. CoreLib's own awaiter then makes the choice, including
the `TryExecuteTaskInline` call that the probe observed. `Task.RunSynchronously` would block and
`StartNew` would skip that call.

Going elsewhere passes through the builder's `AwaitUnsafeOnCompleted`, which captures the thread's
execution context for the continuation. That has to be the caller's, and making it current in the ordinary
way would notify `AsyncLocal` handlers of changes that the CLR does not make. `ContinuingElsewhere`
therefore exchanges `Thread._executionContext` without notification and puts it back before anything else
runs. This is the one place that writes the field.

**Suppressed flow.** A caller whose saved context has flow suppressed is resumed without restoring it.
This needs `ExecutionContext.m_isFlowSuppressed`, read by name. The builder captures no context for a
method that suspends with flow suppressed, and then resumes it without saving the contexts of the thread
that completes the operation. `UnflowedAwaiting` saves and restores them, as the CLR does.

Plan 40's rules for what survives a suspension apply to each frame unchanged.

### `ValueTask<T>` results

`StartValueTaskOf<T>` gets an activation over `AsyncValueTaskMethodBuilder<T>`, and `StartValueTask` one
over the non-generic builder. A method that completes synchronously then returns its value in the
`ValueTask<T>`, or `default` for `ValueTask`, as CoreCLR does. The activations differ only in the
builder, so the loop above belongs in one type that they hold. That type has to be cheap to allocate:
in slice 1 a struct field that held only the frames added about 5,700 instructions to every activation
([evidence](evidence/42-direct-async-calls.md#a-shared-struct-in-the-activations-costs-more-than-it-saves)),
so the four activations repeat `MoveNext`. Slice 3 shares the loop over suspended callees, which is in
`RunCallees`, and measured the rest again: moving the two branches after `Run` into a shared method made
every suspension 1.3% slower, so they are repeated too.

## Slices

1. **`ValueTask<T>` results and hidden support frames.** Done, in the support library only.
   `StartValueTaskOf<T>` and `StartValueTask` run `AsyncValueTaskActivation<T>` and
   `AsyncValueTaskActivation`, over the two `AsyncValueTaskMethodBuilder` types. `syncvt` went from
   474,100 to 334,056 instructions (−30%; state machines take 304,353) and the other nine cases stayed
   within 0.4% ([evidence](evidence/42-direct-async-calls.md#slice-1)).

   `RuntimeAsync`, the four activations and the awaiter adapters are `[StackTraceHidden]`. CoreLib prints
   the last frame of a trace even if it is hidden, and a trace read from a faulted task ends in an
   activation, so `DotnetRs.StackFrameHelper` also leaves hidden support frames at the end out of the
   count. `new StackTrace(e)` then names the same methods as `dotnet`, except for the CoreCLR method that
   ends the trace of a task that faulted after a suspension. Traces of a running async method still show
   the builders' frames ("Not yet planned" in the [plans queue](README.md)).

   Fixtures: `async/value_task_results_42.cs` (synchronous, suspended, faulted and canceled methods, with
   and without a result) and `async/stack_trace_text_42.cs`.
2. **Direct calls to methods that cannot suspend.** Done, for callees whose IL never names an
   `AsyncHelpers` member. Such a callee is never on the stack at a `Suspend`. Recognition of the first
   shape, `AsyncEntry`, `RuntimeAsync.Leave<T>` and `LeaveVoid`, and the unwinder step are as designed
   above. `sync` went from 395,686 to 12,716 instructions and `syncvt` from 333,722 to 13,022. `syncdeep`
   went from 1,176,972 to 796,090: only its leaf qualifies, because a method that awaits anything names
   `AsyncHelpers` ([evidence](evidence/42-direct-async-calls.md#slice-2)).

   `suspension_base` rejects a directly called body. Its IL cannot reach `Suspend`, but a delegate to an
   `AsyncHelpers` member can; that now throws `InvalidOperationException` if the operation is not
   complete, where the VM suspended before. CoreCLR 11.0.1 does not suspend there either: a probe that
   awaited an incomplete `Task<int>` this way got a completed task with a meaningless value. Slice 3
   removes the case.

   Fixtures: `async/direct_dispatch_42.cs` (each kind of dispatch, overrides that are a state machine or
   not async, a covariant override, a discarded `Task<int>`), `async/direct_context_restore_42.cs` (filter
   and `finally` order, contexts after a return and a throw, nested filters, a type initializer) and
   `async/direct_and_task_calls_42.cs` (one method reached directly, by reflection, by a multicast
   delegate and as a stored task; recursion 1,500 deep, which takes the task path at every level but the
   last). `direct_async_tests.rs` asserts which shapes ran directly and `async_body_tests.rs` covers the
   recogniser.
3. **Suspended chains.** Done, as described under "Suspension". `syncdeep` went from 796,042 to 29,533
   instructions, `suspendcall` from 2,446,366 to 1,082,812 and `suspenddeep` from 5,769,842 to 1,381,720.
   A suspension without a caller (`suspend`) costs 2.1% more
   ([evidence](evidence/42-direct-async-calls.md#slice-3)).

   Differences from the first version of this design: the suspended callers are a list of holders and not a
   stack in the activation; `AsyncEntry::Direct` became `Awaited` with two cases; an exception has a record
   of its own, `Threw`; `AwaitingCallee` has no `site`, because the saved instruction index is the `Await`
   call; and callers without a handler are passed over.

   A delegate to `AsyncHelpers.Await` now suspends the chain it is invoked in. CoreCLR 11.0.1 goes on with
   a meaningless value there.

   Fixtures: `async/chain_suspends_42.cs` (repeated suspensions, new direct calls after a resumption,
   operands and homed locals in each frame, value-type and generic results, 200 callers, a completion
   inside `OnCompleted`), `async/chain_exceptions_42.cs` (handlers, filters and `finally` at each level,
   replaced exceptions, cancellation, traces), `async/chain_contexts_42.cs` (notification order,
   synchronization contexts, schedulers, suppressed flow), `async/chain_dispatch_42.cs` (each kind of
   dispatch, and chains split by a stored task, a state machine, reflection and a non-async method),
   `async/abandoned_chain_collected_42.cs` and `pool/chain_changes_threads_42.cs`. `direct_async_tests.rs`
   asserts that a callee with an await runs directly, and `stack/runtime_async_tests.rs` suspends, collects
   and resumes a two-method chain without a framework, so that Miri can run it.
4. **`ConfigureAwait(bool)`.** Done: the other two shapes and `ContinueOn::AnyContext`, as described under
   "Recognising the call site" and "Suspension". A callee that does not suspend went from 440,106 to 12,787
   instructions (`Task<int>`) and from 412,247 to 12,826 (`ValueTask<int>`); one that suspends from
   2,502,176 to 1,085,547 and from 2,728,355 to 1,086,183. These are the costs of the same calls without
   `ConfigureAwait` ([evidence](evidence/42-direct-async-calls.md#slice-4)).

   Differences from the design as it was: a site has to lie in one basic block, which also corrects the
   conditional expression that slice 2 recognised; calls through a delegate or function pointer are left out
   of the two new shapes; and `AnyContext` is derived from the saved instruction index.

   The local of the value-task shape keeps its earlier value, which is the default for a local assigned once.
   CoreCLR 11.0.1 leaves the local alone for a named callee that is not runtime-async too, where the VM
   writes it ("Not yet planned" in the [plans queue](README.md)).

   Fixtures: `async/configure_await_direct_42.cs` (filter order for each shape, calls that need a task, the
   local, each kind of dispatch), `async/configure_await_chain_42.cs` (suspended chains with captured
   contexts and schedulers, exceptions, notifications, suppressed flow) and
   `pool/configure_await_leaves_context_42.cs` (a caller that leaves the context or scheduler its callee
   finished on), and `pool/configure_await_force_yielding_42.cs` for the option that keeps the task. `async_body_tests.rs` covers the recogniser, `direct_async_tests.rs` which calls ran
   directly, and `stack/runtime_async_tests.rs` what a suspended caller captured.
5. **Measure and decide deferred activation.** Done. The question was whether task invocations that complete
   synchronously are a substantial share of all invocations. They are: 98% of the task invocations of twelve
   programs over framework async methods (4,122 of 4,224, against 3,954 direct calls) and 95% of those of the
   net11 fixtures (4,804 of 5,049, against 3,561). CoreLib and most of the framework are compiled with
   runtime-async, and their public methods are often not async themselves but return the task of a method that
   is ([evidence](evidence/42-direct-async-calls.md#slice-5)).

   The calls that still create an activation cost 363,927 instructions when a non-async method calls and blocks
   (`blocking`; state machines 320,443) and 404,000 when the task is stored and then awaited (`stored`; state
   machines 371,850). A non-async callee that returns a finished task costs 217,183.

   Programs: [`40-async-cost.cs`](evidence/40-async-cost.cs) with five new cases, and
   [`42-framework-async.cs`](evidence/42-framework-async.cs).

Slices 1 and 2 are independent. 3 needs 2, and 4 needs 3.

### Bounds

From plan 40's evidence unless marked. None is a prediction.

| Case | Now | Bound | What the bound leaves out |
|---|---:|---:|---|
| Direct callee, no suspension (`sync`) | 395,626 | 12,716 (measured, slice 2); bound 9,524 | reading and comparing the two contexts |
| The same with contexts saved by a public API | 395,626 | about 97,000 (measured 2026-12-29) | the frame of the direct call |
| `ValueTask<int>` callee, no suspension (`syncvt`) | 473,575 | 334,056 (measured, slice 1); 13,022 (measured, slice 2) | as for `sync` |
| Each further suspended callee | 1.66 million | about 149,000 (measured, slice 3) | |

The second row is why decision 1 matters. On the VM, running a call inside `AsyncTaskMethodBuilder.Start`
costs 87,000 instructions more than the bare call, and `ExecutionContext.Capture` with
`SynchronizationContext.Current` and a `finally` costs 74,000 more.

## Verification

- Fixtures go in `crates/dotnet-cli/tests/fixtures_net11/async/`, or `pool/` where a thread pool is
  needed, and compare exit code and output with `dotnet`. The 18 from plan 40 pass unchanged.
- A fixture could pass on the task path, so each slice also asserts in `direct_async_tests.rs`, with a
  test-only counter like `ABSTRACT_REDIRECTS`, that the shapes it claims ran directly and that the
  excluded ones did not.
- Unit tests for the recogniser: each shape, a mismatched local, a site in a handler, a mismatched task
  kind, and a truncated pattern at the end of the body.
- A metadata test beside `async_helpers.rs` asserts that the CoreLib fields and the method named above
  exist on each framework major.
- Miri: a two-method chain with a homed local in each frame, suspended, collected and resumed.
- `StackFrame` grows for every call. Compare interleaved wall time on the `end_to_end` benchmarks before
  and after slice 2; a regression above noise blocks it.
- Each slice runs the clippy and nextest lanes, `scripts/check_doc_drift.sh` and
  `scripts/check_provenance_lints.sh`.

## Decisions for the maintainer

The maintainer accepted all four recommendations on 2026-12-29.

1. **Who saves the contexts of a direct call.** Recommended: the VM, in the frame, reading two private
   `Thread` fields and one of `ExecutionContext`. The alternative is a managed wrapper per call over
   public API. It depends on no private layout and leaves the unwinder alone, but costs at least 74,000
   instructions a call, which is most of what remains. Choose it if a new dependency on CoreLib internals
   is worse than that cost. The same argument would then apply to the `Thread` fields already in use.
2. **A slice of its own for callees that cannot suspend.** Recommended: it lands the new frame state and
   the unwinder step with a small callee set, before the activation changes. Its restriction is removed
   one slice later. Merge 2 and 3 if that temporary rule is not worth a review.
3. **The `ValueTask` local after `ConfigureAwait`.** `var v = M(); await v.ConfigureAwait(false);` then
   `v.Result` prints 0 on CoreCLR and printed 42 on the VM before slice 4. Recommended: do as CoreCLR does, since storing
   a value would require making a task. The documentation already forbids reading a `ValueTask` twice.
4. **`Task t = M(); await t;` where `M` returns `Task<int>`.** CoreCLR 11.0.1 rejects it with
   `InvalidProgramException`. Recommended: keep running it. The C# is valid and the failure looks like a
   CoreCLR defect (inferred from the JIT matching the pattern without checking the result type). Record
   the difference in the README when slice 2 lands.

Slice 4 raised three more, decided on 2026-12-29:

5. **`await f()` through a delegate or function pointer.** CoreCLR gives the target a task; the VM runs
   it directly since slice 2. Kept: a task would cost about 395,000 instructions a call against about
   13,000, and the difference shows only in a caller's `catch when` filter. It is under "Not yet planned".
6. **`ConfigureAwait(ConfigureAwaitOptions.None)` and `ContinueOnCapturedContext` as constants.** Brought
   into scope after slice 4: they are sites like `ConfigureAwait(false)` and `(true)`.
7. **The `ValueTask` local when the callee is not runtime-async.** CoreCLR leaves it at its default; the
   VM writes it. Accepted, and under "Not yet planned".

Slice 5 raised one more. The maintainer asked for the plan, which is [plan 43](43-deferred-activation.md):

8. **A plan for deferred activation.** Recommended: yes, but not ahead of correctness work. A runtime-async
   method that needs a task would run its body at once in a frame of its own. If it returns, the VM hands back a
   finished task or value; it makes an activation only if the body suspends. The most this can save is 2% to 17%
   of the instructions of the seven programs that read or write text, files, XML and archives, and nothing in
   the other three measured ([evidence](evidence/42-direct-async-calls.md#what-deferred-activation-could-save-in-a-program)).
   That is a bound, not an estimate: nothing was built.

   The frame, the saved contexts and the detaching of frames exist since slices 2 and 3. The new part is
   expected to be exceptions: one that leaves the body has to become a faulted task, so the frame must act as a
   catch-all that is found in the first pass. A plan should start with the synchronous return and measure it
   before the rest. Decline it if a few percent in such programs is not worth another way to enter an async
   method; the README entry then closes with these numbers.

## Not determined

- What deferred activation would save in practice, and what it would add to a call that suspends. A prototype
  has since answered both ([plan 43 evidence](evidence/43-deferred-activation.md)).

Reading the two `Thread` fields by name was measured and is not worth caching. A cache saves about 1,000 of the
12,900 instructions of a direct call, and whole programs did not change
([evidence](evidence/42-direct-async-calls.md#reading-the-thread-fields)).

Slice 2 answered two questions that were open:

- **Nested filters.** `FrameReturnDestination::Unwind` needs nothing that `endfinally` does not.
  The `UnwindState` that `ExecutingHandler` holds during the restore says that the unwind ends at the
  active filter (`UnwindTarget::Filter`), so that comes back with the unwind. The frame that owns the
  filter is always below the caller of the direct call. `direct_context_restore_42.cs` runs filters whose code makes direct calls that throw, one caught
  inside the filter and one escaping it, and matches `dotnet`.
- **Delegates.** A delegate with one target passes the caller's destination on, so the target runs
  directly. `direct_async_tests.rs` asserts it for an open static and a closed virtual target; the fixture
  runs a target closed over its first argument, a lambda and an open instance target too, without
  asserting the path. A multicast delegate's targets return to native code and produce tasks. Slice 4 found
  that CoreCLR 11.0.1 gives the single target a task too; see "Recognising the call site".
