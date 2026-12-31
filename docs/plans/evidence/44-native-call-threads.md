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
