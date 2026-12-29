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
