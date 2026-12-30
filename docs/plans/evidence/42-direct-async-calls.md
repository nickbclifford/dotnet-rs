# Plan 42 evidence: direct async-to-async calls

## Slice 1

`ValueTask` results without a task take the `syncvt` case from 474,100 to 334,056 instructions per
iteration (−30%). No other case moved by more than 0.4%.

### Method

[`40-async-cost.cs`](40-async-cost.cs), built for net11.0 in Release with the properties of
`SingleFileNet11.csproj` (`EnablePreviewFeatures`, `runtime-async=on`), run on the 11.0.1 framework by
two builds of `target/release/dotnet-rs` with default features: `77d34564` and the same tree with this
slice. SDK 11.0.101, 2026-12-29.

```sh
ulimit -v 4000000
CASE=syncvt N=20000 timeout 300 perf stat -x, -e instructions:u dotnet-rs cost.dll
```

Instructions per iteration are (count at `N=20000` − count at `N=0`) / 20,000. An empty run is about
459 million. Each figure is the mean of two runs; the spread column is the larger difference between
the two runs of one build. Across all builds measured that day `vtleaf` ranged from 125,349 to 126,754, so
its +0.38% is noise.

| Case | Before | After | Change | Spread |
|---|---:|---:|---:|---:|
| `plain` | 9,514 | 9,523 | +0.09% | 0.17% |
| `completed` | 107,728 | 107,560 | −0.16% | 0.04% |
| `taskleaf` | 215,696 | 215,834 | +0.06% | 0.18% |
| `vtleaf` | 125,564 | 126,046 | +0.38% | 0.34% |
| `sync` | 395,757 | 395,722 | −0.01% | 0.15% |
| `syncvt` | 474,100 | 334,056 | −29.54% | 0.09% |
| `syncdeep` | 1,176,968 | 1,177,240 | +0.02% | 0.12% |
| `suspend` | 777,260 | 777,150 | −0.01% | 0.10% |
| `suspendcall` | 2,443,595 | 2,443,340 | −0.01% | 0.10% |
| `suspenddeep` | 5,762,992 | 5,760,726 | −0.04% | 0.06% |

What each case does is listed in the [plan 40 evidence](40-runtime-async.md#slice-5). State machines take
304,353 for `syncvt`.

### A shared struct in the activations costs more than it saves

The plan put what the four activations share in one type that they hold. That was built first, as a
struct field `AsyncInvocation` holding the frames, with `Run`, `RunVoid` and the suspension step as its
methods. Instructions per iteration of the versions measured:

| Version | `sync` | `syncvt` |
|---|---:|---:|
| Struct field, set by its primary constructor | 414,347 | 354,121 |
| Struct field, set by an object initializer | 411,837 | 348,817 |
| Struct field, assigned in the activation's constructor | 403,540 | 341,553 |
| The same, with `Run` static | 402,521 | 341,271 |
| `object` field, otherwise as the row above | 396,839 | 335,212 |
| Committed version | 395,722 | 334,056 |

The first three rows are single runs and the last three are means of two. Holding the reference in a
struct field instead of directly costs about 5,700 instructions per activation in `sync` (rows 4 and 5). The cause was not profiled. The struct held one reference and saved
three statements in each activation, so the committed version keeps `_frames` in each activation and
repeats `MoveNext`.

`[StackTraceHidden]` on the struct `AwaitingAwaiter` raised `suspend` from 777,512 to 794,921 and
`suspendcall` and `suspenddeep` by more than 1%; the same attribute on the `Awaiting` classes changed
nothing (777,147). It is on that struct's two methods instead. The likely cause is a scan of a value type's
attributes, such as the resolver's search for `IsByRefLikeAttribute`, that is repeated during execution.
That was not traced; if it holds, caching the answer would help every struct that has attributes.

### Stack traces

`async/stack_trace_text_42.cs` prints `new StackTrace(e, false)` for one async method, three nested
ones, `ValueTask` methods, a generic method, an exception caught inside an async method and one
rethrown to `Main`, with and without a suspension.

`[StackTraceHidden]` on the support types was not enough. `StackTrace.ToString` prints the last frame of
a trace even if it is hidden, and the trace of an exception read from a faulted task ends in the
activation that caught it:

```text
   at Program.Thrower()
   at Program.Leaf(Task gate)
   at DotnetRs.AsyncActivation`1.MoveNext()
```

A trace that continues to a `catch` in `Main` does not show this, because its last frame is `Main`.
`DotnetRs.StackFrameHelper` now leaves hidden support frames at the end of a trace out of the count.

Differences from `dotnet` 11.0.1 that remain, seen in a separate probe:

- After a suspension, a trace read from the faulted task ends on `dotnet` with
  `System.Runtime.CompilerServices.AsyncHelpers.RuntimeAsyncTask`1.DispatchContinuations()`, which
  caught the exception. The VM has no such method and ends with the program's own. The fixture drops
  that line before comparing.
- `StackTrace.FrameCount` counts hidden frames. For a throw under three nested async methods that
  do not suspend it is 3 on `dotnet` and 19 on the VM (21 before the trailing ones were dropped).
- `new StackTrace()` taken inside an async method shows `AsyncMethodBuilderCore.Start` between nested
  async methods and, after a suspension, the `AsyncStateMachineBox` and `ExecutionContext.RunInternal`
  frames that resumed it. `dotnet` shows only the program's methods in both cases.

### `ValueTask` results

`async/value_task_results_42.cs` failed in six lines before the change, all of them ways to tell a value
from a task:

| Expression, after a synchronous return | `dotnet` and VM after | VM before |
|---|---|---|
| `Returns(7).Equals(new ValueTask<int>(7))` | `True` | `False` |
| `ReferenceEquals(v.AsTask(), v.AsTask())` for the value 1234567 | `False` | `True` |
| `v.GetHashCode() == 1234567.GetHashCode()` | `True` | `False` |
| `ReturnsVoid(cell) == default` | `True` | `False` |
| `Echo<string>(null) == default` | `True` | `False` |

The sixth line repeats the first for a method that awaits completed operations. Suspended, faulted and
canceled methods already matched and still do.

### Not measured

Wall time, allocation counts, and the cost of a `ValueTask` method that suspends or throws.

## Slice 2

A runtime-async callee that contains no await and is awaited at once now costs about 3,200 instructions
more than a non-async call, down from 386,000 more. Every other case is within 0.5%.

### Instructions

Method as for slice 1, with builds of `bfcd7414` and of this slice. Two runs each, 2026-12-29.

| Case | Before | After | Change | Spread |
|---|---:|---:|---:|---:|
| `plain` | 9,512 | 9,558 | +0.49% | 0.18% |
| `completed` | 107,548 | 107,944 | +0.37% | 0.07% |
| `taskleaf` | 215,744 | 216,192 | +0.21% | 0.21% |
| `vtleaf` | 126,422 | 126,308 | −0.09% | 0.58% |
| `sync` | 395,686 | 12,716 | −96.79% | 1.58% |
| `syncvt` | 333,722 | 13,022 | −96.10% | 0.61% |
| `syncdeep` | 1,176,972 | 796,090 | −32.36% | 0.21% |
| `suspend` | 776,796 | 778,462 | +0.21% | 0.03% |
| `suspendcall` | 2,443,046 | 2,443,446 | +0.02% | 0.04% |
| `suspenddeep` | 5,762,052 | 5,775,108 | +0.23% | 0.10% |

`plain` and `completed` rose by more than their spread: about 46 and 400 instructions an iteration. The
likely cause is the wider `StackFrame` and the check of its entry at each return; the profile does not
separate them. `syncdeep` has three async callees in a chain and only the innermost contains no await.

Holding the two contexts in the frame, instead of the committed `Box`, made the entry 24 bytes instead
of 8 and the whole `StackFrame` 576. In three interleaved runs `plain` cost 9,653 to 9,668
unboxed and 9,504 to 9,556 boxed, against 9,504 to 9,517 before the slice; `sync` was the same for both
(12,713 to 13,133).

Host programs, whole run, three runs each:

| Program | Before | After | Change |
|---|---:|---:|---:|
| `NewtonsoftRoundtrip.dll` | 1,921,957,889 | 1,921,632,917 | −0.02% |
| `EfInMemory.dll` | 13,937,405,817 | 13,952,109,930 | +0.11% |

### Wall time

`StackFrame` grew for every call, so the `end_to_end` benchmarks were run with both builds: five rounds,
the two builds one after the other for each benchmark and in alternating order, 10 samples each. No
regression was found, but the timings alone could not show a small one: CI jobs and another session were
using the machine (load average up to 18). Medians of five in milliseconds, with the range of the change
within a pair:

| Benchmark | Before | After | Change | Range |
|---|---:|---:|---:|---:|
| `json` | 58.10 | 58.31 | +0.4% | −31.8% to +10.5% |
| `arithmetic` | 132.62 | 129.05 | −2.7% | −7.4% to +0.2% |
| `gc` | 138.99 | 149.28 | +7.4% | −2.0% to +45.0% |
| `alloc_throughput` | 195.70 | 172.06 | −12.1% | −24.7% to +11.9% |
| `gc_cross_arena` | 53.58 | 55.19 | +3.0% | −2.5% to +7.7% |
| `gc_handle_ops` | 204.79 | 205.60 | +0.4% | −7.0% to +1.6% |
| `weak_reference_get` | 39.04 | 39.85 | +2.1% | −5.5% to +5.4% |
| `conditional_weak_table_ops` | 786.92 | 779.87 | −0.9% | −7.8% to +2.9% |
| `dispatch` | 201.32 | 200.54 | −0.4% | −2.3% to +2.6% |
| `generics` | 5053.90 | 5322.00 | +5.3% | −1.3% to +24.0% |
| `stack` | 315.78 | 307.42 | −2.6% | −7.6% to +4.5% |
| `span` | 108.00 | 109.91 | +1.8% | −3.6% to +2.4% |
| `span_equality` | 126.22 | 127.27 | +0.8% | −0.4% to +25.8% |
| `memory` | 193.11 | 194.53 | +0.7% | −1.1% to +0.7% |
| `heap_access` | 286.97 | 247.18 | −13.9% | −16.4% to −0.5% |
| `unsafe_buffer` | 158.71 | 164.12 | +3.4% | −2.5% to +60.4% |
| `string` | 287.53 | 284.07 | −1.2% | −3.1% to +1.3% |
| `reflection` | 198.64 | 196.59 | −1.0% | −17.5% to +6.8% |
| `json_dom` | 125.72 | 131.08 | +4.3% | +0.0% to +16.0% |
| `linq_pipeline` | 227.35 | 219.34 | −3.5% | −25.1% to +0.8% |
| `ef_inmemory` | 1704.30 | 1511.20 | −11.3% | −35.0% to +9.2% |
| `async_await` | 20.25 | 19.62 | −3.1% | −35.5% to +15.3% |
| `event_ready` | 7.67 | 7.32 | −4.5% | −8.9% to +3.7% |
| `canonical_objects` | 2.18 | 2.05 | −5.7% | −25.2% to +11.8% |
| `event_handoff` | 6.57 | 6.45 | −1.8% | −12.3% to +1.7% |
| `worker_join` | 10.16 | 10.05 | −1.0% | −4.8% to +60.2% |
| `exception_messages` | 21.97 | 20.28 | −7.7% | −17.7% to +5.4% |
| `resource_cold_load` | 6.57 | 6.63 | +0.9% | −12.4% to +2.9% |
| `resource_warm_lookup` | 12.95 | 12.86 | −0.7% | −28.2% to +14.3% |

The geometric mean of the changes is −1.6%, which is noise. `json_dom` was not faster in any pair, and
`gc`, `generics` and `unsafe_buffer` had higher medians, so their fixtures were also run directly,
alternating the builds, 15 runs each (5 for `generics`):

| Fixture | Instructions, median | Cycles, best run | Cycles, median |
|---|---:|---:|---:|
| `json_dom` | +0.08% | −0.06% | −1.72% |
| `gc` | +0.05% | −1.85% | −3.82% |
| `generics` | −0.04% | +0.64% | −1.11% |
| `unsafe_buffer` | 0.00% | +0.08% | −0.65% |

### Behaviour that changed

`async/direct_context_restore_42.cs` on `bfcd7414` ended with the right exit code but printed other lines
than `dotnet`:

| Observation | `dotnet` and VM after | VM before |
|---|---|---|
| `catch when` in the caller of a callee that set an `AsyncLocal` and threw | sees the callee's value | sees the caller's value |
| Order of that filter and the callee's `finally` | filter first | `finally` first |
| `AsyncLocal` notifications of an async call made inside such a filter | start from and go back to the callee's value | start from and go back to the caller's value |

`async/direct_dispatch_42.cs` and `async/direct_and_task_calls_42.cs` printed the same before and after.
They guard against a direct call where a task is needed.

### Not measured or tested

- `new StackTrace()` taken in an `AsyncLocal` handler while a callee's contexts are being restored. The
  callee's frame is already gone, so the trace should lack it; `dotnet` was not asked.
- The cost of a direct callee that changes the contexts or throws.

## Slice 3

A runtime-async callee that suspends no longer needs a task of its own. Each further method in a
suspended chain costs about 149,000 instructions, down from 1.66 million. A suspension that has no
callers costs 2.1% more than before.

### Instructions

Method as for slice 1, with builds of `460d9d4f` and of this slice. Two runs each, 2026-12-29.

| Case | Before | After | Change | Spread |
|---|---:|---:|---:|---:|
| `plain` | 9,557 | 9,590 | +0.35% | 0.07% |
| `completed` | 107,913 | 108,386 | +0.44% | 0.22% |
| `taskleaf` | 216,328 | 216,859 | +0.25% | 0.07% |
| `vtleaf` | 126,687 | 126,854 | +0.13% | 0.46% |
| `sync` | 12,931 | 12,884 | −0.36% | 1.91% |
| `syncvt` | 12,692 | 12,870 | +1.40% | 2.39% |
| `syncdeep` | 796,042 | 29,533 | −96.29% | 1.13% |
| `suspend` | 777,333 | 793,683 | +2.10% | 0.08% |
| `suspendcall` | 2,446,366 | 1,082,812 | −55.74% | 0.13% |
| `suspenddeep` | 5,769,842 | 1,381,720 | −76.05% | 0.15% |

`suspenddeep` has two suspended callees more than `suspendcall`, and (1,381,720 − 1,082,812) / 2 is
149,454. The first callee costs more, 289,129 over `suspend`; the profile was not taken.

The increase of `suspend` is what a suspension without callers pays for the ones with them: the new shape
of `MoveNext`, and asking the VM whether there is a caller or a suppressed flow. The first version ran
`RunCallees` before `Run` and cost 837,811. Letting `Run` hand back an invocation that has a caller
brought it to 792,574. With the two branches after `Run` in a shared method instead of repeated in the
four activations it was 802,806.

### Other programs

The benchmark fixtures and two host programs, run directly with the two builds in alternating order.
Seven runs of each build, three for the last three rows; load average 2 to 3. Medians:

| Program | Instructions | Cycles | Wall time | Wall time before → after (ms) |
|---|---:|---:|---:|---:|
| `arithmetic` | +0.01% | +0.17% | +0.3% | 178.7 → 179.2 |
| `dispatch` | +0.13% | +1.27% | +0.8% | 257.1 → 259.2 |
| `stack` | +0.08% | −0.59% | −0.8% | 356.2 → 353.4 |
| `alloc_throughput` | +0.13% | +0.36% | −0.4% | 210.9 → 210.1 |
| `json` | +0.23% | +1.46% | −5.5% | 120.3 → 113.7 |
| `json_dom` | +0.25% | −1.72% | −1.6% | 193.7 → 190.5 |
| `linq_pipeline` | +0.28% | +0.78% | −0.6% | 276.8 → 275.1 |
| `reflection` | +0.17% | −0.10% | −0.7% | 264.6 → 262.8 |
| `async_await` (state machines) | +0.18% | −2.67% | −0.3% | 79.5 → 79.2 |
| `exception_messages` | +0.17% | +0.22% | +1.0% | 80.9 → 81.7 |
| `generics` | +1.45% | −0.07% | +0.2% | 4990.9 → 5001.7 |
| `EfInMemory.dll` | +0.23% | −2.43% | −1.2% | 1389.3 → 1372.5 |
| `NewtonsoftRoundtrip.dll` | +0.17% | −0.27% | −0.3% | 228.4 → 227.7 |

Wall time shows no regression. Every program executes slightly more instructions, about 0.2%. The likely
cause is the second case that `return_frame` looks for; it was not isolated. `generics` varies by 1% to
2% between runs of one build: three more pairs gave 83.9, 84.6 and 84.0 billion before and 85.7, 84.4
and 84.4 billion after.

### Behaviour that changed

Differences that `async/chain_contexts_42.cs` shows between `dotnet` and `460d9d4f`, all of which are gone:

| Observation | `dotnet` and VM after | VM before |
|---|---|---|
| `AsyncLocal` notifications when three nested methods that set 1, 3 and 7 suspend | `7->0` | `7->3`, `3->1`, `1->0` |
| The same when the chain finishes | `1->0` at the end | `1->3`, `3->107`, `107->0` |
| An exception passes a caller without a handler that captured context B | nothing is posted to B | posted to B, then to the context of the caller that handles it |
| The thread that completes an operation awaited with suppressed flow | keeps its own `AsyncLocal` values | has the resumed method's |

The fourth was a defect of the activation and not of nested calls.

`async/chain_exceptions_42.cs` differed on `460d9d4f` in the order of filters and `finally` blocks for
callees that did not suspend but contain an await, as slice 2 had fixed for the others. The output of
`async/chain_suspends_42.cs` did not change.

### A delegate to `AsyncHelpers.Await`

A method that awaits an incomplete `Task<int>` by invoking a `Func<Task<int>, int>` over
`AsyncHelpers.Await`, itself awaited at once, suspends on the VM and returns the task's result. On
`dotnet` 11.0.1 the caller's task was complete at once and its result was −1866452694.

### Not measured or tested

- A cache for the two `Thread` fields that each direct call reads by name.
- The `end_to_end` Criterion benchmarks. Their fixtures were run directly, as described above, except for
  those that are not in the table.
- Miri does not run a chain that is resumed in another arena. `suspended_chain_survives_collection` passed
  under Miri with tree borrows, with and without `multithreading`, in one arena.

## Slice 4

A call awaited with `ConfigureAwait(false)` costs the same as one without it: about 12,800 instructions if
the callee does not suspend, down from more than 410,000, and about 1.086 million if it does, down from more
than 2.5 million.

### Instructions

Method as for slice 1, with builds of `67f91611` and of this slice. Two runs each in alternating order,
2026-12-29. Four cases were added to [`40-async-cost.cs`](40-async-cost.cs): `synccfg`, `syncvtcfg`,
`suspendcfg` and `suspendvtcfg` await the callee of `sync`, `syncvt` or `suspendcall`, or a `ValueTask<int>`
version of the last, with `ConfigureAwait(false)`.

| Case | Before | After | Change | Spread |
|---|---:|---:|---:|---:|
| `plain` | 9,569 | 9,618 | +0.51% | 0.31% |
| `completed` | 108,213 | 108,302 | +0.08% | 0.23% |
| `taskleaf` | 217,116 | 217,260 | +0.07% | 0.06% |
| `vtleaf` | 126,700 | 126,728 | +0.02% | 0.06% |
| `sync` | 13,030 | 12,915 | −0.89% | 0.36% |
| `syncvt` | 12,865 | 12,977 | +0.87% | 2.91% |
| `syncdeep` | 29,148 | 29,330 | +0.62% | 0.74% |
| `synccfg` | 440,106 | 12,787 | −97.09% | 0.18% |
| `syncvtcfg` | 412,247 | 12,826 | −96.89% | 1.15% |
| `suspend` | 794,036 | 794,588 | +0.07% | 0.10% |
| `suspendcall` | 1,084,757 | 1,086,254 | +0.14% | 0.13% |
| `suspenddeep` | 1,381,390 | 1,384,560 | +0.23% | 0.06% |
| `suspendcfg` | 2,502,176 | 1,085,547 | −56.62% | 0.23% |
| `suspendvtcfg` | 2,728,355 | 1,086,183 | −60.19% | 0.07% |

Three of the increases are larger than their spread or close to it, so those cases were run six more times
with each build, one after the other. The ranges do not overlap:

| Case | Before | After |
|---|---:|---:|
| `plain` | 9,556 to 9,599 | 9,609 to 9,649 |
| `suspendcall` | 1,082,898 to 1,084,353 | 1,084,621 to 1,086,932 |
| `suspenddeep` | 1,381,219 to 1,383,598 | 1,384,425 to 1,385,775 |

`plain` runs no code that this slice changed. A profile of both builds shows different inlining: the `stloc`
handler calls `set_local` in the new build and had it inlined in the old one. That accounts for some of the
50 instructions; the rest is spread over many functions. In the other two the VM now looks up the await site
of a suspended caller to see where it continues, which is the likely cause; it was not isolated.

### What Roslyn and CoreCLR do

SDK 11.0.101 emits the shapes in the plan for `Task`, `Task<T>`, `ValueTask` and `ValueTask<T>`, with and
without optimization, for static, generic, virtual, interface, `constrained.`, static abstract and delegate
calls.

Which calls CoreCLR 11.0.1 runs directly was observed with a callee that sets an `AsyncLocal`, throws and has a
`finally`, and a caller with a filter that prints the value:

| Await | Filter sees | VM before | VM after |
|---|---|---|---|
| `T().ConfigureAwait(false)` or `(true)`, `Task` and `ValueTask` | callee's value, before `finally` | caller's, after | as `dotnet` |
| `(c ? T() : T2())`, arm that falls through | caller's, after `finally` | callee's, before | as `dotnet` |
| `(c ? T() : T2()).ConfigureAwait(false)`, either arm | caller's, after | caller's, after | as `dotnet` |
| `var v = V(); try { await v.ConfigureAwait(false); }` | caller's, after | caller's, after | as `dotnet` |
| `T().ConfigureAwait(b)`, `b` not constant | caller's, after | caller's, after | as `dotnet` |
| `f().ConfigureAwait(false)`, `f` a delegate or function pointer | caller's, after | caller's, after | as `dotnet` |
| `f()`, `f` a delegate or function pointer | caller's, after | callee's, before | not changed |
| `T().ConfigureAwait(ConfigureAwaitOptions.None)` or `ContinueOnCapturedContext` | callee's, before | caller's, after | as `dotnet`, in a change after slice 4 |
| `T().ConfigureAwait(ConfigureAwaitOptions.ForceYielding)` | caller's, after | caller's, after | as `dotnet` |

### Behaviour that changed

| Observation | `dotnet` and VM after | VM before |
|---|---|---|
| `var v = M(); await v.ConfigureAwait(false); v.Result`, `M` returning 2 | 0 | 2 |
| `AsyncLocal` notifications when nested methods that set 1, 2 and 3 and await with `ConfigureAwait(false)` suspend | `3->0` | `3->2`, `2->1`, `1->0` |
| Where a caller with `ConfigureAwait(false)` continues if its callee finished on a custom `TaskScheduler` | the thread pool, default scheduler | that scheduler |

The third row is from `pool/configure_await_leaves_context_42.cs`; the scheduler there runs tasks inline. The
fixture printed the same lines in 40 runs on `dotnet` and 40 on the VM.

### Differences from `dotnet` that remain

- A call through a delegate or function pointer, awaited without `ConfigureAwait`, runs its target directly,
  since slice 2.
- The local after `ConfigureAwait` for a callee that is not runtime-async. Each of these left the local at its
  default on `dotnet`, and holds the value on the VM: a method that returns `new ValueTask<int>(5)`, a state
  machine, a method over an existing task, virtual overrides that are not async, `MemoryStream.ReadAsync` and
  `ValueTask.FromResult`. For a delegate call, a constructor and a generic method that returns its argument
  both write it.
- `Task t = M(); await t.ConfigureAwait(false);` with `M` returning `Task<int>` throws
  `InvalidProgramException` on `dotnet` and runs on the VM (decision 4).

### Not measured or tested

- Wall time and other programs. No code outside the await-site scan and the queries about suspended callers
  changed.
- Miri runs `suspended_chain_survives_collection`, whose caller now has an await site, but no caller with
  `ConfigureAwait(false)`.

## Slice 5

In ten programs over framework async methods and two over sockets, 98% of the invocations that produced a
task completed without suspending, and they were about as many as the direct ones. If each cost no more than a
non-async call that returns the same finished task, six of the ten would execute 5% to 17% fewer instructions,
one 2% and three no fewer. Caching the `Thread` fields saves 1,000 instructions per direct call and does not
show in a whole program, so it was left out.

### Instructions

Method as for slice 1, with one VM build of `310e79a6`, SDK 11.0.101, framework 11.0.1, 2026-12-29.
[`40-async-cost.cs`](40-async-cost.cs) was compiled with and without `runtime-async=on`, and each case run
twice. The spread is the larger one of the two assemblies.

| Case | State machines | Runtime-async | Difference | Spread |
|---|---:|---:|---:|---:|
| `plain` | 9,595 | 9,637 | +0.4% | 0.23% |
| `completed` | 123,041 | 108,352 | −11.9% | 0.18% |
| `taskleaf` | 228,651 | 217,183 | −5.0% | 0.17% |
| `vtleaf` | 138,293 | 126,921 | −8.2% | 0.24% |
| `voidleaf` | 117,225 | 103,670 | −11.6% | 0.11% |
| `sync` | 370,686 | 12,772 | −96.6% | 0.47% |
| `syncvt` | 305,499 | 13,013 | −95.7% | 1.12% |
| `syncdeep` | 1,070,774 | 29,289 | −97.3% | 2.22% |
| `synccfg` | 409,407 | 12,924 | −96.8% | 1.99% |
| `syncvtcfg` | 378,816 | 13,040 | −96.6% | 3.12% |
| `suspend` | 550,204 | 794,799 | +44.5% | 0.10% |
| `suspendcall` | 1,895,128 | 1,085,917 | −42.7% | 0.12% |
| `suspendcfg` | 1,934,842 | 1,086,076 | −43.9% | 0.03% |
| `suspendvtcfg` | 2,147,785 | 1,085,482 | −49.5% | 0.14% |
| `suspenddeep` | 4,462,995 | 1,385,405 | −69.0% | 0.06% |
| `blocking` | 320,443 | 363,927 | +13.6% | 0.10% |
| `stored` | 371,850 | 404,000 | +8.6% | 0.23% |
| `storedvt` | 306,877 | 342,937 | +11.8% | 0.08% |
| `storedvoid` | 244,147 | 275,334 | +12.8% | 0.22% |

The last four are the calls that still create an activation. `blocking` calls a `Task<int>` method from a
non-async one and takes `GetAwaiter().GetResult()`. The others keep the task in a local and await it after
another statement: `stored` a `Task<int>`, `storedvt` a `ValueTask<int>`, `storedvoid` a `Task`. The slice
asked for the first two; the other two and `voidleaf`, the same loop as `storedvoid` over a non-async callee
that returns `Task.CompletedTask`, show what each return type could save:

| Returns | Through an activation | Non-async callee | Difference |
|---|---:|---:|---:|
| `Task` | 275,334 (`storedvoid`) | 103,670 (`voidleaf`) | 171,664 |
| `Task<int>` | 404,000 (`stored`) | 217,183 (`taskleaf`) | 186,817 |
| `ValueTask<int>` | 342,937 (`storedvt`) | 126,921 (`vtleaf`) | 216,016 |

The difference is the most that deferred activation can save on a call that completes synchronously. It would
still have to record and compare contexts, which costs a direct call about 3,100 instructions, and to turn an
exception into a faulted task. No version of it was built.

### Which code is runtime-async

A scan of the metadata of `Microsoft.NETCore.App` 11.0.1 found 901 methods with the flag and 292 state
machine types. CoreLib has 101 and 5, `System.Private.Xml` 310 and 0, `System.Net.Http` 119 and 2 and
`System.IO.Compression` 82 and 0. `System.Linq.AsyncEnumerable` (200), `System.Text.Json` (20) and
`System.IO.Pipelines` (11) have only state machines. A program that calls framework async methods therefore
runs runtime-async methods however it was compiled itself.

`EfInMemory.dll`, `DependencyInjection.dll` and `NewtonsoftRoundtrip.dll`, with their `runtimeconfig.json`
changed to 11.0.0, made no runtime-async invocation, and neither did the 22 fixtures of `fixtures/async` run
with `-a` on 11.0.1. No host program in the repository is built with runtime-async. So
[`42-framework-async.cs`](42-framework-async.cs) was written for this count, built like the `runtime-async=on`
case above.

### Invocations

A temporary log in `start_async_invocation`, `enter_direct_async_body`, `resume_invocation` and
`suspend_async_frames` recorded each invocation. It is not in the repository. A task invocation suspended if
the frame that `Resume` built for its start was later detached by `Suspend`; one that threw before that counts
as synchronous. "Direct" includes calls whose callee then suspended.

Each program of `42-framework-async.cs`, per run (the mean of ten runs in one process, without the first; one
run for `sockets` and `http`):

| Program | Direct | Task | Task, synchronous | Task, suspended |
|---|---:|---:|---:|---:|
| `xmlread` | 207 | 205 | 205 | 0 |
| `xmlwrite` | 405 | 706 | 706 | 0 |
| `xlinq` | 2,526 | 1,317 | 1,317 | 0 |
| `gzip` | 103 | 55 | 55 | 0 |
| `zip` | 558 | 201 | 201 | 0 |
| `text` | 14 | 416 | 416 | 0 |
| `files` | 25 | 1,218 | 1,191 | 27 |
| `semaphore` | 0 | 9 | 0 | 9 |
| `parallel` | 100 | 5 | 0 | 5 |
| `json` | 0 | 1 | 1 | 0 |
| `sockets` | 0 | 4 | 0 | 4 |
| `http` | 16 | 87 | 30 | 57 |
| Total | 3,954 | 4,224 | 4,122 (98%) | 102 (2%) |

The total depends on how often each program loops, so the rows matter more than the sum.

Every synchronous task invocation in these programs was made by a method that is not async. Nearly all are
framework methods that handle the common case themselves and otherwise return the task of an async one:
`StreamReader.ReadLineAsync` calls `ReadLineAsyncInternal` and keeps the task in a field, and
`XmlWellFormedWriter.StartElementContentAsync` calls `StartElementContentAsync_WithNS`. In a single run of all
twelve programs, 776 of 4,130 such tasks (19%) were only returned, through one or more methods, to a call at an
await site. Extending direct calls to look through such methods could reach no more than those.

The net11 fixtures as of `310e79a6`, debug builds as the tests run them, one run each:

| Fixtures | Direct | Task | Task, synchronous | Task, suspended |
|---|---:|---:|---:|---:|
| `pool/framework_file_io_42` | 66 | 4,016 | 3,989 | 27 |
| `async/direct_and_task_calls_42` | 2,005 | 719 | 719 | 0 |
| The other 30 | 1,490 | 314 | 96 | 218 |
| Total | 3,561 | 5,049 | 4,804 (95%) | 245 (5%) |

The fixtures were written to exercise suspension and dispatch, so their mix says little about programs.
3,988 of the calls in the first row are `StreamReader.ReadLineAsyncInternal`.

### What deferred activation could save in a program

For each program, the synchronous task invocations times the difference for their return type in the table
above (`ValueTask` was not measured and is counted as `Task`), against the instructions of one further run in
the same process, (count at `N=11` − count at `N=1`) / 10. One run each. This is an upper bound:

| Program | Instructions per run | At most saved | Share |
|---|---:|---:|---:|
| `text` | 444 million | 74 million | 16.8% |
| `files` | 1,738 million | 218 million | 12.5% |
| `xmlwrite` | 1,052 million | 121 million | 11.5% |
| `gzip` | 124 million | 9 million | 7.6% |
| `xlinq` | 3,965 million | 228 million | 5.7% |
| `zip` | 701 million | 37 million | 5.3% |
| `xmlread` | 1,621 million | 37 million | 2.3% |
| `json`, `semaphore`, `parallel` | 368, 802, 413 million | 0.2 million, 0, 0 | 0.0% |

For a process that runs a program once, the shares are 1.6% to 9.3% in the first seven rows, because startup
and first use cost the same either way.

### Reading the `Thread` fields

A direct call reads `_executionContext` and `_synchronizationContext` when it is made and again when it
returns. `ExecutionContext.m_isFlowSuppressed` is not read by a direct call, only when a suspended caller
continues.

With 100 extra reads of the pair at each direct call, `sync` costs 133,358 instructions (mean of six runs), so
one read of the pair costs about 1,206 and a direct call spends about 2,400 of its 12,800 on them. The runs
differ by up to 19%: reading a reference at an offset checks the slot against the fields of the layout in hash
order, and the order changes from run to run.

A prototype kept the two offsets in a `OnceLock` of the shared state, as `runtime_async_methods` is kept, and
left that check in place. Five runs of each build in alternating order, instructions per iteration:

| Case | By name | Cached offsets | Change |
|---|---:|---:|---:|
| `sync` | 12,908 | 11,872 | −8.0% |
| `syncdeep` | 29,249 | 26,039 | −11.0% |
| `plain` | 9,622 | 9,624 | 0.0% |

`xlinq`, which makes the most direct calls, went from 3,962 to 3,957 million (−0.1%, means of four runs), and
the four runs of one build differ by 0.2%. `zip` did not change. The saving is about 1,000 instructions per
direct call. It was not kept: the direct calls of these programs are too few for it to matter, and it would
add a second copy of what the layout already records. Reading both fields under one borrow of the object
instead saved 4%, within the spread.

### Defects found on the way

Both are in the VM with the 10.0.16 framework too, in programs without runtime-async, and are under "Not yet
planned" in the [plans queue](../README.md):

- `await foreach` over `ChannelReader<T>.ReadAllAsync()` that has to wait stops the VM.
- `TarWriter.WriteEntry` stops the VM.

A third shows after the program has finished: a process that has created a `Socket` never exits. `sockets` and
`http` printed the right output and were then killed by a timeout, so they have no instruction counts.

### Not measured or tested

- Wall time. CI jobs were using the machine.
- What deferred activation would really save, and what it would cost a call that suspends.
- Task invocations in server programs. ASP.NET Core was not tried.
