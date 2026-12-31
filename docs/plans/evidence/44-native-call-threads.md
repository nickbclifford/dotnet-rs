# Plan 44 evidence: native calls that do not return

Collected on 2026-12-29 for [plan 44](../44-native-call-threads.md), with the VM at `5471508e` in release mode and `dotnet`
10.0.16 on x86-64 Linux. VM runs were limited by `ulimit -v 4000000` and `timeout`.

## Behaviour

[`44-native-calls.cs`](44-native-calls.cs), built for net10.0 in Release with `AllowUnsafeBlocks`. The environment variable
`CASE` selects a case. "Hangs" means that `timeout 10` ended it.

| Case | `dotnet` | VM | Prototype |
|---|---|---|---|
| `exit`: background thread in `pause()`, `Main` returns | 0 | prints `done`, hangs | 0 |
| `collect`: the same, with `GC.Collect()` | 0 | hangs in the collection | 0 |
| `foreground-exit`: foreground thread in `pause()`, `Environment.Exit(3)` | 3 | hangs | 3 |
| `main-in-native`: main thread in `pause()`, another calls `Environment.Exit(4)` | 4 | hangs | 4 |
| `throw-main-in-native`: the same, with an unhandled exception | 134 | hangs | 1, exception printed |
| `roots`: collections while `read` fills a pinned buffer | 0 | hangs | 0, same output |
| `array`: a write to the array that `read` is filling | 0 | hangs before `wrote` | 0, same output |
| `return-during-gc`: three threads in short calls, 200 collections | 0 | 0 | 0 |
| `finalizer`: finalizers run while a thread is in `pause()` | 0 | hangs | 0 |
| `exit-race`: exit while three threads enter and leave | 0 | 0 | 0 |
| `finalizer-in-native`: a finalizer in `pause()` | prints `done`, hangs | hangs, no `done` | hangs, no `done` |
| `shapes`: delegate, reflection, `out`, errno | `-1 9`, `True True` | `-1 0`, `True False` | as the VM |
| `callback`: `qsort` with a managed comparer | 0 | crashes (139) | crashes (139) |

The VM reports every unhandled exception with exit code 1.

A program that creates a `Socket` and returns hangs on the VM and exits with 0 on the prototype.

### A finalizer in native code

With `WARM=1`, `finalizer-in-native` prints the line `done` once before the finalizer runs. The VM then prints it
again at the end. Without it, the main thread stops before it enters `Console.WriteLine("done")`. In `gdb` it is in
`WakeEndpoint::wait` under `Executor::run_inner`, a managed wait and not a collection. With `Thread.Sleep(-1)` in
the finalizer in place of `pause()`, `done` is printed.

`Executor::service_canonical` explains all three: the finalizer thread allocates new string literals for the others, does so
between turns and while it is parked, and cannot while it is in native code. This is inferred from the code and these runs. The
waiting key was not inspected.

### By-ref arguments

`time(&a)` sets `a`, and `time(ref b)` leaves `b` at 0. For a `ref` or `out` argument, `marshal_and_call` gives libffi the
address of the copied bytes (`set_bytes_arg_ptr`), where libffi expects the address of a pointer to them. The function
therefore receives the value. Pointer arguments go through `push_ptr_arg`, which adds that level. `LibraryImport` stubs
pass pointers, which is why the class library is not affected.

## Prototype

Fourteen files, 509 added and 158 removed lines. The patch against `5471508e` is not in the repository. It is kept on
the development machine at `~/.cache/dnrs-research/plan44/native-call-threads-prototype.patch`.

It implements the call outside the mutation, the thread states, tracing by the collector, abandoned workers and the host
hook. It does not cover:

- unmanaged `calli`, which still runs inside the mutation;
- errno;
- the canonical service;
- the end of an abandoned thread, which it parks;
- a registry that tries again when a collector holds the arena at exit. The prototype relies on other wake-ups.

It swaps the managed thread ID in the thread-local while it processes another thread's arena.

**Tests.** `cargo nextest run -p dotnet-vm -p dotnet-cli` with default features: 1,460 run, 1,459 passed. The failure is
`test_managed_thread_get_state_valid_and_invalid`, which stores 3 as an invalid state. 3 is `Native` in the prototype. The
`--no-default-features` configuration, clippy, loom and Miri were not run.

**Repeated runs.** 100 runs of each of the first ten cases in the table gave the same output and exit code every time. `callback`,
`shapes` and `finalizer-in-native` were not repeated.

## Cost

`perf stat -e instructions:u`, one run each. Per iteration is (count at `N=100000` − count at `N=0`) / 100,000. `loop` calls
`getpid()`, `empty` is the same loop without the call.

| | `loop` | `empty` | Difference |
|---|---:|---:|---:|
| VM | 12,614 | 5,695 | 6,919 |
| Prototype | 14,047 | 5,751 | 8,296 |
| Change | +1,433 | +56 | +1,377 (+19.9%) |

An earlier version of the prototype, measured three times between `N=20000` and `N=120000`, gave +1,376. The loop took 750 to 764 ns per
iteration on the VM and 806 to 815 ns with that version. `dotnet` takes 33 ns. A profile shows no single new hot function;
the largest new ones are `execute_driver_action` (1.5%), `finish_call` (1.2%) and `run_inner` (1.1%).

Programs that do I/O, per iteration, from `N=0` and `N=2000`, one run each, with output to `/dev/null`:

| | VM | Prototype | Change |
|---|---:|---:|---:|
| `Console.WriteLine("line")` | 1,389,675 | 1,397,407 | +0.6% |
| `File.WriteAllText`, then `File.ReadAllText`, 9 characters | 13,484,529 | 13,560,385 | +0.6% |

## CoreCLR

Read in `dotnet/runtime` at `f5645e2af5f`:

- `Thread::RareDisablePreemptiveGC` (`src/coreclr/vm/threadsuspend.cpp`) is the wait of a thread that returns
  from native code during a suspension. It keeps the last error across the wait (`PreserveLastErrorHolder`).
- `WaitForEndOfShutdown` (`src/coreclr/vm/ceemain.cpp`) waits forever. Threads that enter the runtime during shutdown end up
  there.
- `FinalizerThread::RaiseShutdownEvents` (`src/coreclr/vm/finalizerthread.cpp`) waits for the finalizer thread without a
  limit. This agrees with the hang in `finalizer-in-native`.

## Slice 1

Collected on 2026-12-30 in the same environment. "Before" is `main` at `2dbdb410`; "after" is slice 1 with the two fixes
before it. User-space instructions from `perf stat -e instructions:u`, release mode. A call is
(N = 20,000 − N = 0) / 20,000 of the cases `loop` and `empty` of [`44-native-calls.cs`](44-native-calls.cs), three runs each. The
`Console.WriteLine` program uses N = 2,000, two runs.

| | Before | After | Change |
|---|---:|---:|---:|
| `getpid()` with its loop | 12,892, 12,883, 12,918 | 14,406, 14,378, 14,410 | |
| the loop alone | 5,964, 5,972, 5,972 | 5,996, 5,989, 5,997 | |
| one `getpid()` call | 6,928 | 8,404 | +1,476 (+21%) |
| one `Console.WriteLine` | 1,389,682, 1,389,857 | 1,397,643, 1,398,100 | +0.6% |

| Case | `dotnet` | Before | After |
|---|---|---|---|
| `array` | 0 | hangs before `wrote` | 0, same output |
| `shapes` | `-1 9`, `True True` | `-1 0`, `True False` | `-1 0`, `True True` |
| `return-during-gc` | 0 | 0 | 0 |

The other errno in `shapes` is `SetLastError`, which is outside the plan. The remaining cases belong to later slices and were
not run.

Two gaps that slice 1 did not cause appeared while its fixtures were written. Both also fail before it:

- `MethodInfo.Invoke` of a P/Invoke that returns a structure panics in libffi (`prep_cif: Typedef`). The same call without
  reflection works.
- `NativeLibrary.Load` throws `DllNotFoundException` for the library `QCall`. The `calli` fixture uses `dlopen` and `dlsym`.

## Slice 2

Collected on 2026-12-30 with the method of slice 1. "Before" is `main` at `72cf9f4f`. Each value is one of three runs.

| | Before | After | Change |
|---|---:|---:|---:|
| `getpid()` with its loop | 14,392, 14,380, 14,407 | 14,556, 14,552, 14,556 | |
| the loop alone | 6,004, 6,000, 6,005 | 5,993, 5,994, 5,992 | |
| one `getpid()` call | 8,390 | 8,562 | +172 (+2.1%) |
| one `Console.WriteLine` | 1,399,277, 1,396,524, 1,400,041 | 1,397,852, 1,396,854, 1,398,180 | within the spread |

| Case | `dotnet` | Before | After |
|---|---|---|---|
| `collect` | prints `collected`, `done`, 0 | hangs in the collection | same output, hangs at exit |
| `roots` | 0 | hangs | 0, same output |
| `finalizer` | 0 | hangs | same output, hangs at exit |
| `return-during-gc` | 0 | 0 | 0 |
| `array` | 0 | 0 | 0, same output |

100 runs of each of these cases on the VM gave one output. `collect` and `finalizer` were ended by `timeout 1`.
100 runs of each new fixture gave 42. `exit` and `main-in-native` still hang. The other exit cases were not run.

Pause times with many threads in native code were not measured.

## Slice 3

Collected on 2026-12-30 with the method of slice 1. "Before" is `main` at `051a581a`. Each value is one of three runs.

| | Before | After | Change |
|---|---:|---:|---:|
| `getpid()` with its loop | 14,551, 14,555, 14,559 | 14,556, 14,558, 14,577 | |
| the loop alone | 6,006, 6,009, 6,021 | 5,995, 5,997, 6,006 | |
| one `getpid()` call | 8,546 | 8,561 | within the spread |
| one `Console.WriteLine` | 1,397,972, 1,398,436, 1,398,485 | 1,396,719, 1,398,206, 1,399,171 | within the spread |

| Case | `dotnet` | After |
|---|---|---|
| `exit` | 0 | 0, same output |
| `collect` | 0 | 0, same output |
| `foreground-exit` | 3 | 3, same output |
| `finalizer` | 0 | 0, same output |
| `roots`, `array`, `return-during-gc`, `exit-race` | 0 | 0, same output |
| a program that waits for a connection on a `Socket` and returns | 0 | 0, same output |
| `main-in-native`, `throw-main-in-native` | 4, 134 | hang (slice 5) |
| `finalizer-in-native` | prints `done`, hangs | hangs, no `done` (slice 4) |
| `shapes` | `-1 9`, `True True` | `-1 0`, `True True` (`SetLastError` is outside the plan) |

100 runs of each case in the first five rows gave one output and exit code. 100 runs of each new fixture gave 42.
`callback` was not run.

## Slice 4

Collected on 2026-12-30 with the method of slice 1. "Before" is `main` at `d346624e`. Each value is one of three runs.

| | Before | After | Change |
|---|---:|---:|---:|
| `getpid()` with its loop | 14,554, 14,555, 14,563 | 14,543, 14,544, 14,547 | |
| the loop alone | 5,992, 6,005, 6,016 | 5,984, 5,993, 5,994 | |
| one `getpid()` call | 8,551 | 8,554 | within the spread |
| one `Console.WriteLine` | 1,396,379, 1,397,420, 1,399,144 | 1,396,098, 1,396,349, 1,397,454 | within the spread |

| Case | `dotnet` | Before | After |
|---|---|---|---|
| `finalizer-in-native` | prints `blocking`, `done`, hangs | hangs, no `done` | prints `blocking`, `done`, hangs |
| `finalizer`, `exit`, `collect`, `exit-race`, `roots`, `array`, `return-during-gc` | 0 | not run again | 0, same output |
| `foreground-exit` | 3 | not run again | 3, same output |

100 runs of each case, of `finalizer_in_native_call_42` and of `finalizer_never_returns` gave one output and exit code. The runs that hang
were ended by `timeout 1`. `main-in-native` and `throw-main-in-native` (slice 5), `shapes` and `callback` were not run.

A program that prints managed thread IDs gives `main 1 finalizer 2 workers 3 5 7 9` before and after, 100 times out of 100. `dotnet` gives
`main 1 finalizer 2 workers 4 5 6 7`. The VM takes an ID for each worker's executor besides the one of its `Thread`. Slice 4
did not cause this and leaves it.

### Cost of the second service thread

Wall time, release mode, alternating runs on a machine with other work.

| | Before | After |
|---|---:|---:|
| a `Main` that returns at once, median (minimum) of 150 runs | 50.65 (47.04) ms | 50.33 (46.97) ms |
| 5,000 new string literals, whole process, median (minimum) of 40 runs | 97.32 (86.37) ms | 100.06 (84.40) ms |
| `static_fields_cold`, `cold_first_use_load`, median of five estimates | 33.2 µs | 36.5 µs |

`cold_first_use_load` creates and drops a small VM in each iteration. All five estimates after the change (36.0 to 37.0 µs) are above all
before it (32.8 to 33.5 µs). `cold_setup_load`, which starts no service thread, ranged from 63 to 76 µs before and from 64 to 73 µs after.

With Criterion's default times, both versions of this benchmark end in "managed thread ID exhaustion". The runs above used
`--warm-up-time 0.1 --measurement-time 0.15 --sample-size 10`.

## Slice 5

Collected on 2026-12-30 with the method of slice 1. "Before" is `main` at `c7717079`. Each value is one of three runs.

| | Before | After | Change |
|---|---:|---:|---:|
| `getpid()` with its loop | 14,531, 14,535, 14,549 | 14,532, 14,541, 14,559 | |
| the loop alone | 5,974, 5,988, 5,993 | 5,978, 5,983, 5,988 | |
| one `getpid()` call | 8,547 | 8,558 | within the spread |
| one `Console.WriteLine` | 1,395,689, 1,396,741, 1,397,281 | 1,397,202, 1,398,995, 1,399,402 | +0.2% between the medians |

The change adds nothing to the path of a `Console.WriteLine`. The values after it are within the range of earlier slices.

| Case | `dotnet` | Before | After |
|---|---|---|---|
| `main-in-native` | prints `exiting`, 4 | hangs | 4, same output |
| `throw-main-in-native` | 134, exception on stderr | hangs | 1, exception on stderr |
| `exit`, `collect`, `roots`, `array`, `return-during-gc`, `finalizer`, `exit-race` | 0 | not run again | 0, same output |
| `foreground-exit` | 3 | not run again | 3, same output |
| `finalizer-in-native` | prints `blocking`, `done`, hangs | not run again | same output, hangs |

100 runs of each case and of each new fixture gave one output and exit code, on net10.0 with `dotnet` 10. `finalizer-in-native` was ended by
`timeout 1`. `shapes` and `callback` were not run. One run each of `exit_main_in_native_call_42`, `exit_main_in_read_line_42` and
`throw_main_in_native_call` on 11.0.1 gave the same results on both runtimes.

### Finalizers at the end

A finalizer runs when another thread ends the process. One run of each on `dotnet` and on the VM before slice 5, with the
main thread in `Thread.Sleep(-1)`. After slice 5 the VM does the same with the main thread in `pause()`.

| Finalizer | End | `dotnet` | VM |
|---|---|---|---|
| in `pause()` | unhandled exception | 134 at once | hangs |
| in `usleep`, then prints a line | `Environment.Exit(4)` | the line, then `ProcessExit`, 4 | `ProcessExit`, no line, 4 |

With the finalizer in `pause()`, `Environment.Exit` hangs on both. `dotnet` does not raise `ProcessExit` then. The VM does.

## Slice 6

Collected on 2026-12-30 with release builds of `43947e70` ("Before") and `1d3e3bd4` ("After"). `43947e70` is the parent of the first
commit of slice 1. The commits between the two are those of plan 44, a stop-the-world fix (`1cce57a3`) and slice 2 of
[plan 43](43-deferred-activation.md) (`6e3f2972`), which changes only runtime-async methods. No program here has one, because all are built for
net10.0. `dotnet` is 10.0.16. VM runs were limited by `ulimit -v 4000000` and `timeout`.

### Final instruction counts

`perf stat -e instructions:u`, with the method of slice 1. Each value is one of three runs, and the builds alternate. The `File` program runs
`File.WriteAllText` and `File.ReadAllText` with nine characters, N = 500. Its count depends on the length of the path (11.6 million
for `/tmp/f44`, 21.9 million for the 57 characters used here), so it is not comparable with the prototype's row.

| | Before | After | Change |
|---|---:|---:|---:|
| `getpid()` with its loop | 12,887, 12,892, 12,895 | 14,538, 14,550, 14,550 | |
| the loop alone | 5,954, 5,965, 5,968 | 5,975, 5,991, 5,995 | |
| one `getpid()` call | 6,927 | 8,559 | +1,632 (+23.6%) |
| one `Console.WriteLine` | 1,390,451, 1,390,453, 1,390,853 | 1,396,476, 1,398,035, 1,398,235 | +0.5% |
| one `File.WriteAllText` and `File.ReadAllText` | 21,777,168, 21,793,008, 21,797,473 | 21,933,938, 21,934,108, 21,939,311 | +0.6% |
| `loop` with N = 0, whole process | 432,829,419, 432,930,919, 432,970,038 | 433,191,045, 433,207,788, 433,209,650 | +0.06% |

The call is within the prediction of +1,700. `1d3e3bd4` without `6e3f2972` gives 8,553 for the call, so plan 43 has no part in it.

### Wall time

Whole processes, the two builds alternating and the order within a pair swapped each time, 20 pairs per program. Medians in
milliseconds. "Pair" is the median and the range of the change within a pair, and "slower" counts the pairs in which the new build took longer.
The `end_to_end` fixtures run with the CLI. The load average was 2.5 at the start and 3.3 at the end.

| Program | Before | After | Change | Pair | Slower |
|---|---:|---:|---:|---:|---:|
| `Main` parses `N=0` and returns | 48.4 | 48.7 | +0.6% | +2.3% (−4.4 to +7.1) | 17 |
| 200,000 `getpid()` calls | 213.7 | 236.9 | +10.8% | +10.9% (+7.7 to +14.9) | 20 |
| 1,000 `Console.WriteLine` | 165.1 | 163.3 | −1.1% | −1.1% (−6.0 to +1.5) | 6 |
| 100 `File` round trips | 216.5 | 219.9 | +1.6% | +1.2% (−1.2 to +4.7) | 16 |
| `TightLoop` | 180.1 | 180.4 | +0.2% | −0.6% (−9.6 to +3.2) | 9 |
| `AsyncAwaitBenchmark` | 70.6 | 70.8 | +0.3% | +1.0% (−11.7 to +14.6) | 11 |
| `VirtualDispatchStress` | 253.8 | 252.7 | −0.4% | −0.5% (−3.0 to +3.9) | 6 |
| `ExceptionMessages` | 71.1 | 72.2 | +1.5% | +1.0% (−7.6 to +9.3) | 13 |
| `ResourceColdLoad` | 53.5 | 53.4 | −0.3% | +0.4% (−15.6 to +13.6) | 11 |
| `ResourceWarmLookup` | 71.1 | 71.7 | +0.8% | +0.7% (−4.7 to +11.6) | 14 |
| `AllocationPressure` | 178.9 | 182.0 | +1.8% | +1.9% (−3.3 to +4.1) | 16 |
| `AllocationThroughput` | 211.4 | 219.4 | +3.8% | +3.9% (−2.2 to +9.1) | 18 |
| `CrossArenaGcPressure` | 104.3 | 103.4 | −0.9% | −0.7% (−5.1 to +3.8) | 6 |
| `ConditionalWeakTableOps` | 813.6 | 805.6 | −1.0% | −1.0% (−8.1 to +8.2) | 8 |
| `GcHandleOps` | 253.1 | 255.7 | +1.0% | +1.3% (−2.8 to +4.5) | 15 |
| `WeakReferenceGet` | 90.8 | 90.3 | −0.5% | −0.1% (−9.5 to +4.6) | 9 |
| `GenericsStress` | 4,904.7 | 4,877.8 | −0.5% | −0.6% (−2.9 to +3.4) | 7 |
| `HeapAccessOps` | 299.8 | 297.9 | −0.6% | −1.4% (−3.1 to +1.0) | 6 |
| `JsonBenchmark` | 107.5 | 106.2 | −1.2% | −1.1% (−4.6 to +1.3) | 3 |
| `JsonDomBenchmark` | 181.1 | 181.1 | 0.0% | −0.2% (−3.6 to +3.4) | 10 |
| `LinqPipelineBenchmark` | 262.6 | 263.9 | +0.5% | +0.5% (−1.9 to +7.0) | 14 |
| `MemoryBulkOps` | 245.2 | 243.5 | −0.7% | −0.2% (−3.1 to +6.4) | 9 |
| `ReflectionEnumeration` | 247.2 | 247.0 | −0.1% | −0.1% (−4.5 to +3.2) | 8 |
| `SpanEquality` | 164.3 | 161.9 | −1.5% | −1.4% (−5.3 to +4.5) | 2 |
| `SpanEqualityFocused` | 181.0 | 179.9 | −0.6% | −0.6% (−2.8 to +1.4) | 7 |
| `StackOpsStress` | 352.0 | 352.7 | +0.2% | +0.9% (−2.7 to +7.0) | 13 |
| `StringOpsSimd` | 335.5 | 337.5 | +0.6% | +0.7% (−3.8 to +11.6) | 15 |
| `CanonicalObjects` | 48.9 | 49.0 | +0.2% | −0.6% (−6.3 to +7.2) | 8 |
| `EventHandoff` | 53.3 | 53.4 | +0.1% | +0.7% (−7.7 to +6.9) | 13 |
| `EventReady` | 53.9 | 54.1 | +0.3% | −0.7% (−6.5 to +7.0) | 8 |
| `WorkerJoin` | 56.9 | 56.7 | −0.3% | +1.4% (−8.1 to +13.5) | 11 |
| `UnsafeBufferOps` | 208.5 | 207.6 | −0.4% | −0.4% (−4.9 to +3.0) | 8 |
| `EfInMemory` | 1,302.2 | 1,350.3 | +3.7% | +3.4% (0.0 to +10.0) | 19 |

`getpid()` is the only program that is slower in every pair, by about 115 ns per call. Most of the others change by less than the spread
within a pair. A difference of 1% to 1.5% cannot be told from noise here: see the control below.

The five other programs that were slower in 16 or more of 20 pairs ran again, for 30 or 40 rounds, together with a second copy of the old build as a
control. A round started when less than 12% of the machine was busy. Medians in milliseconds, and the change against the first copy of the
old build within a round:

| Program | Old | Old, copy | New | Control | New against old | Slower |
|---|---:|---:|---:|---:|---:|---:|
| `EfInMemory` | 1,377.7 | 1,376.3 | 1,443.4 | +1.1% (−17.2 to +13.1) | +5.3% (−9.7 to +20.0) | 28 of 30 |
| `AllocationThroughput` | 214.6 | 211.1 | 216.7 | −1.3% (−7.5 to +2.0) | +1.0% (−4.5 to +6.2) | 20 of 30 |
| `AllocationPressure` | 178.0 | 177.8 | 179.9 | +0.1% (−4.4 to +7.1) | +1.2% (−3.0 to +5.8) | 22 of 30 |
| 100 `File` round trips | 217.4 | 216.1 | 219.6 | −0.5% (−5.6 to +4.8) | +1.0% (−3.1 to +5.8) | 26 of 40 |
| `Main` parses `N=0` and returns | 48.4 | 48.2 | 47.9 | −0.1% (−4.6 to +9.7) | 0.0% (−7.7 to +6.9) | 20 of 40 |

A program start does not change. The allocation and `File` programs are about 1% slower, which is no more than the largest difference between
the two copies of the old build. `EfInMemory` is slower: by 3.4%, 5.3% and 3.5% in three separate runs, and by 2.6% in a fourth of 20 rounds, during
which CI jobs started on the machine. The third had one build per slice, 30 rounds, with the same condition for a start. The
instruction counts are medians of three runs each, taken during the fourth:

| Build | Contains | Median, ms | Against the old build | Slower | Instructions, millions |
|---|---|---:|---:|---:|---:|
| `43947e70` | before plan 44 | 1,314.8 | | | 13,999.7 |
| `72cf9f4f` | slice 1 | 1,327.7 | +1.2% (−6.0 to +12.7) | 20 of 30 | 14,099.3 (+0.7%) |
| `c7254c0a` | slice 2 | 1,345.8 | +2.0% (−6.5 to +11.9) | 23 of 30 | 14,081.6 (+0.6%) |
| `1cce57a3` | slice 3, plan 43 slice 2, the stop-the-world fix | 1,344.2 | +2.0% (−8.2 to +11.6) | 23 of 30 | 14,079.8 (+0.6%) |
| `c7717079` | slice 4 | 1,361.7 | +2.5% (−6.6 to +7.5) | 25 of 30 | 14,246.2 (+1.8%) |
| `1d3e3bd4` | slice 5 | 1,367.1 | +3.5% (−6.7 to +5.9) | 27 of 30 | 14,258.1 (+1.8%) |

The instructions rise in slice 1 and in slice 4. The program makes thousands of canonical requests
([plan 36](../36-vm-profiler.md#slice-2-results-2026-12-14)), and slice 4 added a thread that each of them wakes. That this is the cause is
inferred. It was not profiled. Steps of about 1% between neighbouring builds are not resolved by these runs.

### Profile of `EfInMemory`

Measured 2026-12-30 after the plan closed, on release builds of `1cce57a3` (before slice 4) and `c7717079` (slice 4),
one `EfInMemory` run each.

| | Before slice 4 | Slice 4 |
|---|---:|---:|
| Instructions, main thread (`perf stat -i`) | 13,207M | 13,187M |
| Instructions, whole process | 14,089M | 14,258M |
| Voluntary context switches | 9,476 | 14,132 |
| Collections | 9 | 9 |
| Collection commands sent to all arenas | 99 | 99 |
| Canonical requests | 4,335 | 4,323 |

The main thread does the same work, and the program collects and requests as often. Two things changed.

- **Wake-ups.** `CanonicalService::request` notified a wake source that every executor subscribed to. Before slice 4
  the finalizer thread served the queue, so its wake-up was the useful one. After it, the service thread served the
  request and the finalizer thread woke, found nothing and slept: one more switch for each request. In 30 interleaved
  rounds on a quiet machine, slice 4 took 1.3% and 1.1% more wall time than the commit before it (two copies; medians of
  pairs), and a build in which the finalizer thread did not subscribe took 0.3% more (quartiles −0.9% to +1.9%).
  The service now has two wake sources: every executor hears it open and close, and only the thread that opened it
  hears a queued request. With that, a run makes 9,932 voluntary switches. The wall time of the committed change was
  measured once, on a loaded machine, and that round could not tell any of the builds apart.
- **A third arena in each collection.** The 170 million instructions are on the service thread, in
  `cross_arena::try_acquire_lease`, `StaticStorageManager::trace` and `ExecutionEngine::trace`. Each arena's root trace
  calls `self.shared.statics.trace`, so the third arena traces the shared statics a third time. They remain after the
  wake-up change.

Slice 1's share of the wall time was not profiled.

### Creating a VM

`static_fields_cold`, release mode, with `--warm-up-time 0.1 --measurement-time 0.15 --sample-size 10`, 20 pairs, alternating.
Criterion's middle estimate of each run, in µs:

| | Before, median (range) | After, median (range) | Change within a pair | Slower |
|---|---:|---:|---:|---:|
| `cold_first_use_load` | 34.2 (32.3 to 39.2) | 37.1 (35.9 to 39.2) | +8.4% (−8.3 to +15.5), +2.9 µs | 19 of 20 |
| `cold_setup_load` | 64.8 (56.8 to 73.8) | 64.4 (62.7 to 75.2) | +0.1% (−6.1 to +21.0) | 10 of 20 |

`cold_first_use_load` starts the VM's threads, and the increase agrees with the 3.3 µs that slice 4 measured for the second service
thread. `cold_setup_load` starts none. In a whole process it does not show: `Main` that returns took 48.4 and 48.7 ms.

### Final cases

[`44-native-calls.cs`](44-native-calls.cs), 10 runs on `dotnet` and 100 on the VM, four processes at a time. `socket` is the fixture
`socket_exit_42.cs`. Each row had one output and one exit code in all runs of a runtime.

| Case | `dotnet` | VM | Match |
|---|---|---|---|
| `exit` | `done`, 0 | the same | yes |
| `collect` | `collected`, `done`, 0 | the same | yes |
| `foreground-exit` | `exiting`, 3 | the same | yes |
| `main-in-native` | `exiting`, 4 | the same | yes |
| `throw-main-in-native` | exception on stderr, 134 | exception on stderr, 1 | except the exit code |
| `roots` | `4 10 40 kept 3`, `done`, 0 | the same | yes |
| `array` | `wrote`, `4 10 7`, `done`, 0 | the same | yes |
| `return-during-gc` | `done`, 0 | the same | yes |
| `finalizer` | `finalized` twice, `done`, 0 | the same | yes |
| `exit-race` | `done`, 0 | the same | yes |
| `finalizer-in-native` | `blocking`, `done`, does not exit | the same | yes |
| `finalizer-in-native` with `WARM=1` | `done`, `blocking`, `done`, does not exit | the same | yes |
| `shapes` | `-1 9`, `4 5 6`, `True True`, `done`, 0 | `-1 0`, then the same | except `SetLastError` |
| `callback` | `1234`, `done`, 0 | no output, 139 | no |
| `socket` | 42 | 42 | yes |

`finalizer-in-native` was ended by `timeout`, after 2 s on `dotnet` and 1 s on the VM.

Why the three differences are accepted:

- `throw-main-in-native`: the VM exits with 1 after every unhandled exception, with or without a native call. The format of the stack trace
  also differs.
- `shapes`: `SetLastError = true` on a hand-written `DllImport` is ignored, which the plan leaves out.
- `callback`: reverse P/Invoke is out of scope (decision 6).

The second and the third are listed under "Not yet planned" in the [plans README](../README.md#not-yet-planned).

### Command-line arguments

Found in an earlier slice and checked here. A `Main(string[] args)` that prints its arguments, run without any:

| | `dotnet` | VM |
|---|---|---|
| `args` | empty | one element, the path of the DLL |
| `Environment.GetCommandLineArgs()` | one element, the path of the DLL | empty |

`dotnet args.dll one two` gives `one` and `two`. The VM's CLI rejects them with "unexpected argument 'one' found".

### Other gaps checked again

One run each on both runtimes. Four threads started one after the other have the IDs 3, 5, 7 and 9 on the VM and 4, 5, 6 and 7 on `dotnet`. The
finalizer thread has 2 on both. `MethodInfo.Invoke` of libc `div`, which returns a structure, panics with `prep_cif: Typedef`, and the direct
call returns `3 2`.

### Not measured

- Pause times with many threads in native code.
- Wall time without `multithreading`, and on .NET 11.
