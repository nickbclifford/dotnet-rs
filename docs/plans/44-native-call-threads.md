# Native calls that do not return

**Status:** Complete
**Outcome:** A managed thread inside a P/Invoke stops neither a collection nor the end of the process, for every
native function and without a list of functions. The cases in
[`44-native-calls.cs`](evidence/44-native-calls.cs) that are in scope print what they print on `dotnet` 10.

**Dependencies:** none.

## Problem

A background thread calls libc `pause()`. `Main` returns, and the process stays alive. If `Main` calls
`GC.Collect()` first, that call never returns. `dotnet` 10 exits with 0 and collects. The first `Socket` in a program
has the same effect, because `SocketAsyncEngine` starts a thread that waits in `epoll_wait`.

The native call runs inside `arena.mutate_root` (`marshal_and_call`, `crates/dotnet-pinvoke/src/call.rs`), under
the executor's borrow of the thread-local arena. Four things follow:

- **Collections wait for the thread.** `ThreadManager::request_stop_the_world`
  (`crates/dotnet-vm/src/threading/basic.rs`) waits until all other threads have entered `safe_point`. The executor
  calls that only between mutations.
- **No other thread could trace its arena.** After the stop, each thread executes the collector's commands on its own
  arena (`execute_gc_command_for_current_thread`). Counting the thread as stopped is therefore not enough.
- **Exit waits for the thread, three times:** `Executor::wait_for_foreground_workers`, the quiescence check in
  `WorkerRegistry::shutdown`, and the joins there. Each expects the worker to notice the abort request.
- **Other threads wait for object locks.** `marshal_and_call` holds a read lock on each object argument for the whole
  call. A thread that writes to an array while native code fills it stops until the native call returns.

Two more hangs have related causes:

- **The finalizer thread also allocates shared objects.** It serves the queue of canonical objects, such as string
  literals and `Type` objects (`Executor::service_canonical`). While a finalizer is in native code, a thread that
  needs a new literal waits.
- **The main thread can be the one in native code.** If another thread calls `Environment.Exit` or throws, `dotnet` ends
  the process. The VM cannot, because `Executor::run` is below the native call on the stack.

[Observed results](evidence/44-native-call-threads.md#behaviour) for each case on `dotnet`, the VM and a prototype.

## Scope

In: P/Invoke methods and unmanaged `calli`, however they are reached, in both feature configurations.

Out:

- **Reverse P/Invoke.** Native code cannot call managed code today: `&Method` for an `UnmanagedCallersOnly` method is an
  index, and calling it crashes the process. The states below leave room for it
  ([Callbacks](#callbacks)).
- **Interrupting a native call.** CoreCLR does not either.
- **A finalizer in native code at exit.** `dotnet` 10 waits for it without a limit, and so does the VM.
- **`SetLastError = true` on a hand-written `DllImport`.** It is ignored today: `Marshal.GetLastPInvokeError()` gives 0 where
  `dotnet` gives 9. `LibraryImport` stubs read errno themselves.

## Design

The design is CoreCLR's preemptive mode, adapted to one arena per thread. A thread in native code owns no managed
state. A collector may use its arena meanwhile, and the thread waits on return if one is doing so.

A prototype of all of it except the canonical service, `calli` and errno passes the cases below
([evidence](evidence/44-native-call-threads.md#prototype)).

### The call leaves the mutation

Managed waits already have this shape. The driver returns `DriverOutcome::Parked`, `Executor::run_inner` sleeps
outside the mutation, and a later turn resumes the thread. A native call uses the same three steps:

1. **Prepare**, in the mutation. Marshal the arguments into a value that owns the libffi description, buffers and return
   buffer. Record the call in `CallState` and return `DriverOutcome::PInvoke`.
2. **Call**, in `run_inner`, with no borrow of the arena.
3. **Finish**, in the next mutation, as a `DriverAction`. Write back by-ref arguments, read the result, and complete the
   invocation with its return destination. IL callers, `MethodInfo.Invoke`, delegates and segment entry points
   need no cases of their own.

The wake-up of managed waits cannot be reused. They have a `WakeEndpoint` through which a collector wakes the thread so that
it can take part. Nothing can wake a thread in foreign code, so its arena has to be handed over.

**Pointers stay valid.** The collector does not move objects. Pinning keeps them reachable, and the
arguments stay on the evaluation stack until step 3. Frames are not popped, so `stackalloc` memory and the homes of
locals stay too. Object read locks are released before step 2. Native code then races with managed writers, as it does on
CoreCLR.

**errno.** The transition adds locks and allocations between two native calls, and `LibraryImport` stubs read errno through a
second P/Invoke. Step 2 saves errno right after the call, per thread, and restores it right before the
next one.

### Thread states

`ThreadState` already is the atomic word of a `ManagedThread`. It gets three more values:

| Transition | By | Meaning |
|---|---|---|
| `Running → Native` | the thread | It has put its arena in its `ManagedThread`. It then checks for a stop request and notifies the collector. |
| `Native → Running` | the thread | The call returned. It takes the arena back. |
| `Native → NativeHeld` | a collector | The thread counts as stopped, and the collector has the arena. |
| `NativeHeld → Native` | that collector | The world resumes. A thread whose call has returned is notified. |
| `Native → NativeAbandoned` | the end of the VM | The arena is never given back. |

All five are compare-and-exchange operations, except the first, which has only one possible writer. The stop request and
`Native` are both sequentially consistent: either the thread sees the request, or the collector sees `Native`.

Whoever made the last transition has exclusive use of the arena. That is the argument for the `unsafe` that
lets a `!Send` arena be used by another thread. The arena contains `Rc` values, so shared access would not be sound.
It becomes a new row in `docs/INVARIANT_REGISTRY.md`.

### Collection

`request_stop_the_world` moves every `Native` thread to `NativeHeld` on each pass of its loop and counts it.
`enqueue_command_for_arena` executes a held arena's command on the collector's thread instead of posting it. The
arena is traced like any other, with exact roots and cross-arena references.

The commands take the owner's `ArenaId` from a thread-local today, and so do the GC handle table and the finalizer queue
(`crates/dotnet-runtime-memory/src/handles.rs`, `finalizers.rs`). The owner becomes an argument. The prototype swaps
the thread-local instead, which is easy to forget at a new call site.

Held arenas are processed one after the other. A thread in native code no longer contributes its own core.

### The end of the VM

After an abort request, `WorkerRegistry` moves each worker in `Native` to `NativeAbandoned`, marks its entry
`Lifecycle::Leaked`, and drops the join handle. `Leaked` already means that nobody will wait for this worker or free its arena.
The three waits then skip it.

- **When.** Not before the abort request. A foreground thread in native code keeps the process alive, as on CoreCLR, until
  something calls `Environment.Exit` or an exception is unhandled.
- **Races.** The thread checks for an abort after it has entered `Native` and before it calls. Either it sees the
  request and skips the call, or the registry sees `Native`. If a collector holds the arena, the registry
  tries again when the world resumes.
- **Collections until shutdown.** Finalizers and retired threads can still collect. A collector treats an abandoned
  thread as stopped and traces its arena.

**What is leaked.** The arena, because native code may still write to a pinned buffer in it, and its registration. The arena
holds an `Arc<SharedGlobalState>`, so that VM's loaded assemblies, statics and native libraries stay as well. An
abandoned thread therefore cannot return into an unloaded library or freed metadata. In the CLI the process ends.
An embedder leaks one VM for each VM it ends this way.

**What the thread does when its call returns.** It finds `NativeAbandoned`, runs no managed code, touches no arena, and
parks until the process exits, as on CoreCLR. It never reaches `Executor::drop`, which would abandon the execution,
unregister and drain. An embedder keeps one blocked OS thread for each abandoned thread, besides the leaked VM.

### The main thread in native code

`Executor::run` cannot return, so the ending thread has to finish. `SharedGlobalState` gets a hook that the host may set:
`fn(ExecutorResult) -> !`. When the VM ends and the entry thread is in `Native`, the ending thread abandons it and calls
the hook. The CLI's hook prints the exception and exits with the code, as it does after `run`. Without a hook `run` waits
for the native call, as today.

### The canonical service

The queue moves from the finalizer thread to a service thread with its own arena. It runs no managed code, so
it can never be in a native call. The finalizer thread keeps only finalizers.

### Callbacks

A callback would be `Native → Running` with the same wait, a nested segment, and `Running → Native`. This works because
no borrow of the arena is outstanding during the call. `CallState` would then need a stack of pending calls instead of one.

### Without `multithreading`

The call still leaves the mutation, so there is one path. There is no other thread to collect or to exit, so the states are
not compiled in.

### Alternatives

- **Run native calls on a companion thread.** Native code would see another thread: errno, thread-local storage and
  libraries that insist on the main thread break. Each call costs two context switches.
- **Skip the arena of a native thread, or treat all of it as live.** Its references into other arenas would be
  unknown, and their targets would be freed.
- **Read the arena while `mutate_root` is on its owner's stack.** The owner holds `&mut` to it.
- **Handle known blocking functions.** Ruled out, and any library can block.

## Slices

Each slice runs clippy and nextest in both configurations, `scripts/check_doc_drift.sh` and
`scripts/check_provenance_lints.sh`. New fixtures run on `dotnet` too.

1. **Native calls outside the mutation.** Done, for P/Invoke and unmanaged `calli` in both configurations.
   `prepare_call` and `prepare_indirect_call` replace `marshal_and_call`, `Executor::run_native_call` makes the call, and
   `finish_call` reads the result. The states are `NativeCallState`: `Idle`, `Prepared`, `Running`, `Returned`. One `getpid()`
   went from 6,928 to 8,404 instructions (+1,476, within the prediction) and one `Console.WriteLine` from 1,389,770 to
   1,397,872 (+0.6%) ([evidence](evidence/44-native-call-threads.md#slice-1)). `array` no longer hangs.

   Two defects were fixed first:
   - A `ref` or `out` argument passed the value it refers to as the pointer. It now passes the address. A target in
     another thread's arena is still passed as a copy, and the bytes that native code changed are written back.
   - The buffer of a `TypedReference` argument lay in a `Vec` that later arguments could reallocate. It has its own
     allocation now. The defect was confirmed by reading, not reproduced in a program.

   Differences from the design above:
   - The outcome is `DriverOutcome::NativeCall`, because it also covers `calli`.
   - The result is handed back to the arena in a short mutation of its own, right after the call. The executor's loop can
     then stop for a collection or an abort without holding a call that belongs to the arena.
   - errno is kept in `CallState`. In a build without `multithreading`, finalizers run on the thread of the code they
     interrupt, and their native calls do not change its errno.
   - Each native call adds a turn of the executor's loop. A build without `multithreading` collects its debt every eighth
     turn, so its collections happen at other points than before. `net11/async/abandoned_await_collected_42` read a weak
     reference after its target had become unreachable, and failed because of that. It now reads it earlier.

   Fixtures: `ref_out_arguments_42`, `native_call_shapes_42`, `unmanaged_calli_42`, `errno_after_call_42` and, with
   `multithreading`, `array_written_during_call_42`. `native_call_tests` puts a closure in the place of `ffi_call`: the arena
   and the argument's lock are free, the argument keeps its address through a collection, and errno reaches the next call.
   These tests load the framework and do not run under Miri.
2. **Collections.** Done. `threading/native.rs` has the transitions: `OwnThread::enter` and `leave` for the thread,
   `HeldArenas` for the collector. `execute_gc_command` takes the owner and its arena. One `getpid()` went from 8,390 to
   8,562 instructions (+172) and one `Console.WriteLine` did not change measurably
   ([evidence](evidence/44-native-call-threads.md#slice-2)). `collect`, `roots` and `finalizer` no longer hang in the
   collection. `collect` and `finalizer` still hang at exit, which is slice 3.

   Differences from the design above:
   - The collector takes held arenas out of the `ManagedThread` and keeps them in the `StopTheWorldGuard`. The commands go to
     them from `send_command_to_other_arenas_collecting`, after the parked threads have received theirs, and not from
     `enqueue_command_for_arena`. The parked threads then work at the same time.
   - A thread whose call has returned is woken with `Thread::unpark`, so `ManagedThread` keeps the OS `Thread` in place of
     its ID.
   - `SharedGcHandles` and `Finalizers` no longer implement `Collect`, whose `trace` has no room for the owner. They have a
     `trace` with it, which `CallStack` calls with its own ID.

   Limit: the collector reads the references in an object or a frame home through a shared view of the whole block.
   Native code that writes to another field of it at that moment is a data race in Rust's memory model. The collector does
   not use those bytes. This is open. The fix would be to trace through raw pointers in the `dotnet-value` crate
   ([Not yet planned](README.md#not-yet-planned)).

   Fixtures, with `multithreading`: `collect_during_call_42` (`collect`, `roots` and `finalizer`), `allocate_during_call_42`
   for a collection that allocation starts, and `return_during_collection_42`. `native_call_tests` covers the arguments
   during a collection on another thread, and a call that returns during one. `lent_arena_tests` has two threads in native
   code whose arenas refer to each other, unwinding out of native code, and the Miri test in `ci.yml`: a second thread
   collects while the closure writes to a pinned buffer. `loom_stw` has two models of a thread that enters and
   leaves native code during stops. They mirror the code, as the others in that file do.
3. **Exit.** Done. `WorkerRegistry::abandon_native_callers` gives up the workers in native code after an abort request.
   `Executor::wait_for_foreground_workers` and `WorkerRegistry::shutdown` call it before each check. `OwnThread::leave` parks an
   abandoned thread. `exit`, `collect`, `foreground-exit`, `finalizer` and a program that creates a `Socket` now end as on
   `dotnet`, and the call path costs the same ([evidence](evidence/44-native-call-threads.md#slice-3)).

   Differences from the design above:
   - A thread whose arena a collector holds is abandoned at once: `NativeHeld → AbandonedHeld`. The collector then puts
     the arena back as `NativeAbandoned`. The registry does not have to try again, so the end of a stop needs no wake-up for it.
     A later collector takes the arena of an abandoned thread with `NativeAbandoned → AbandonedHeld`. Whoever holds an arena
     is thus always visible in the state.
   - Once a thread is abandoned, no arena of the VM is freed. The design leaks only the thread's own, but native code can
     write to an object of another thread, such as a buffer that `Main` allocated and the thread pinned.
   - The registry gets the thread through a trait, `NativeCaller`, which the data of `Lifecycle::Running` carries. The
     `loom_workers` models use the production registry with a model of the thread.
   - The finalizer thread is never abandoned, because `dotnet` waits for a finalizer in native code.

   An abort that an embedder requests has the same effect: a worker that is in a native call at that moment, even
   a short one, is abandoned, and the VM is not freed.

   Fixtures, with `multithreading`: `exit_during_call_42`, `environment_exit_during_call_42`, `foreground_call_outlives_main_42`,
   `exit_race_42` and `socket_exit_42`. Each also runs as a process, with a timeout, against `dotnet`. `abandoned_thread_tests` covers
   a call that returns before, during and after the end of the VM, collections with an abandoned arena, and the
   Miri test in `ci.yml`: native code writes to buffers of two threads after their VM is gone and another one has collected.
4. **The canonical service on its own thread.** Done. `Executor::start_service_threads` starts two threads.
   `run_canonical_thread` has its own arena, serves the queue and takes part in collections, and runs no managed code. It ends
   admission when the VM ends. `run_finalizer_thread` only runs finalizers and requests objects like any other thread.
   `finalizer-in-native` now prints what `dotnet` prints. The call path costs the same, a program start does not take
   measurably longer, and a VM that a benchmark creates and drops takes 3.3 µs longer
   ([evidence](evidence/44-native-call-threads.md#slice-4)).

   Additions to the design above:
   - The service thread takes no managed thread ID, and the entry thread reserves the ID of the finalizer thread. Otherwise the
     IDs that a program sees would change and depend on which thread starts first. The finalizer thread keeps ID 2, as on `dotnet`.
   - `WorkerRole` replaces the flags `finalizer` and `release_allowed` of a registry entry. The decision to exit ignores both
     service threads.
   - The entry thread waits until the service accepts requests, but no longer until the finalizer thread has an arena.

   Each VM uses one more of the 65,535 arena IDs of a process.

   Fixtures, with `multithreading`: `finalizer_in_native_call_42`, where the call returns in the end. The process test
   `finalizer_that_never_returns_from_native_code_matches_dotnet` compares the output with `dotnet`, checks that neither process
   has exited, and kills both. `finalizer_thread_identity_42` now prints the two IDs. Two unit tests that had the
   finalizer thread serve requests while it slept in managed code were removed, because it no longer serves any.
5. **The main thread in native code.** Done. `SharedGlobalState::set_exit_hook` takes a `fn(ExecutorResult) -> !`, and the CLI
   sets one. `EntryThread` in `threading/workers.rs` has the states `Unhooked`, `Hooked`, `Running` and `Abandoned`.
   `main-in-native` and `throw-main-in-native` now end, the first with the exit code of `dotnet` and the second with 1, as after every
   unhandled exception. The call path costs the same ([evidence](evidence/44-native-call-threads.md#slice-5)). Without a hook `run`
   returns after the native call has, as before. [Exit hook](../THREADING_AND_SYNCHRONIZATION.md#exit-hook) has the
   contract.

   Differences from the design above:
   - The first worker that stops after the abort request calls the hook, not the thread that ended the VM. That thread
     is inside an arena mutation in `Environment.Exit`, where it cannot wait for other threads, and an abort request can come from a
     thread that the VM does not know. The canonical service thread stops after every request, so there is always
     such a worker.
   - That worker waits for the others before it calls the hook, as `run` does. The plan did not say this. Otherwise the
     process would not wait for a finalizer in native code, as `dotnet` does after `Environment.Exit`.
   - A VM with a hook runs one entry point at a time. Without one, several executors can run entry points as before.

   Left as they were, with the main thread in native code or not: an unhandled exception waits for a finalizer
   in native code, where `dotnet` aborts at once, and `ProcessExit` is raised before the wait for a finalizer
   ([evidence](evidence/44-native-call-threads.md#finalizers-at-the-end)).

   Fixtures, with `multithreading`: `exit_race_with_main_42`, also as a process. `exit_main_in_native_call_42`,
   `exit_main_in_read_line_42` and `throw_main_in_native_call` run only as processes, against `dotnet`. `native_call_tests` covers `run` without
   a hook, and what a hook gets after `Environment.Exit`, an unhandled exception and an abort by the host. `loom_workers` has two
   models of two stopping workers and an entry thread that enters native code.
6. **Measure and close.** Done. [The final tables](evidence/44-native-call-threads.md#slice-6) compare the end of slice 5 with the
   commit before slice 1: instructions, wall time, the cost of creating a VM, and every case on `dotnet` and the VM. The subsystem
   documents and the registry rows were updated by the slices that changed them. `F1.StwParked` now names the limit of slice 2.

2 and 3 need 1. 4 needs none of them. 5 needs 3.

## Deviations from the design

The sections under [Design](#design) are the plan as it was approved. The code differs from them as follows. The slices give the reasons.

| Design | Code | Slice |
|---|---|---|
| The outcome of the driver is `DriverOutcome::PInvoke` | `DriverOutcome::NativeCall`, because it covers `calli` too | 1 |
| Call, then finish in the next mutation | A short mutation right after the call hands the result back. Finishing stays in the next one | 1 |
| errno is saved per thread | It is saved in `CallState`, so finalizers that run on the interrupted thread do not change its errno | 1 |
| `enqueue_command_for_arena` executes a held arena's command | `StopTheWorldGuard` keeps the held arenas. They get their commands after the parked threads have received theirs | 2 |
| A thread that returned during a stop is notified | It is woken with `Thread::unpark` | 2 |
| If a collector holds the arena at exit, the registry tries again | The thread is abandoned at once (`NativeHeld → AbandonedHeld`), and the collector puts the arena back | 3 |
| Only the arena of the abandoned thread is leaked | No arena of the VM is freed after a thread was abandoned, because native code can write to objects of other threads | 3 |
| The registry abandons every worker in native code | The finalizer thread is never abandoned, because `dotnet` waits for it | 3 |
| Not mentioned: thread IDs of the service threads | The canonical service thread has no managed ID, and the finalizer thread keeps ID 2 | 4 |
| The thread that ends the VM calls the exit hook | The first worker that stops after the abort request calls it, after it has waited for the other workers | 5 |
| Not mentioned: entry points at the same time | A VM with a hook runs one entry point at a time | 5 |

## Bounds

User-space instructions, [measured](evidence/44-native-call-threads.md#cost) with the prototype before slice 1:

| Program | Now | Prototype | Change |
|---|---:|---:|---:|
| one `getpid()` call, without its loop | 6,919 | 8,296 | +1,377 (+20%) |
| one `Console.WriteLine` | 1,389,675 | 1,397,407 | +0.6% |
| one `File.WriteAllText` and `File.ReadAllText` | 13,484,529 | 13,560,385 | +0.6% |

The final code, [measured](evidence/44-native-call-threads.md#final-instruction-counts) in slice 6 against the commit before slice 1:

| Program | Before | After | Change |
|---|---:|---:|---:|
| one `getpid()` call, without its loop | 6,927 | 8,559 | +1,632 (+23.6%) |
| one `Console.WriteLine` | 1,390,453 | 1,398,035 | +0.5% |
| one `File.WriteAllText` and `File.ReadAllText`, with a longer path | 21,793,008 | 21,934,108 | +0.6% |

Wall time in 20 or more interleaved pairs ([tables](evidence/44-native-call-threads.md#wall-time)): a `getpid()` loop takes 10.9% longer, about
115 ns per call. `EfInMemory` takes 3% to 5% longer. The other 31 programs stay within about 1.5% in either direction, which these runs cannot tell from noise. A VM
that starts its threads costs 2.9 µs more, 8.4% of `cold_first_use_load`. The plan set no bound for wall time. The slowdown of
`EfInMemory` was not predicted, and is listed under [Not yet planned](README.md#not-yet-planned).

**Prediction**, which the final code meets: it stays within +1,700 instructions per call. This is an estimate. The prototype allocates the prepared call in a
`Box`, which can go. Saving errno and `calli` through the same path add a little.

A collection does the same work for the arena, on another thread. Pause times with many native threads were not measured.

## Done when

All met:

- The cases of `44-native-calls.cs` match `dotnet` 10, except for `callback`, the `SetLastError` value in `shapes` and the exit
  code of `throw-main-in-native` (1 on the VM, 134 on `dotnet`, for any unhandled exception).
  [Final table](evidence/44-native-call-threads.md#final-cases).
- 100 runs of each case give one result.
- No path from `run_inner` to `ffi_call` holds an arena borrow or an object lock. `NativeCall::invoke` has the only `ffi_call`, and
  `the_arena_and_the_arguments_are_free_during_a_native_call` checks both.
- The loom models, the Miri tests and the in-process teardown tests above run in CI.
- The cost per call is within the prediction, or the cause is known. No count is a CI gate.

## Ask the maintainer only if

- a transition costs more than 2,500 instructions per call;
- something besides the canonical queue turns out to need a thread that can be in native code;
- the arena of a native thread cannot be traced exactly in some state.

## Decisions for the maintainer

Decided on 2026-12-29: the recommendation for 1, 3, 4, 5 and 6; for 2 the alternative, so an abandoned thread parks
when its call returns. The design and slice 3 above say so.

1. **A transition on every native call.** Recommended: yes. The cost is 20% of the cheapest call and 0.6% of programs
   that do I/O. CoreCLR lets the declaration opt out with `[SuppressGCTransition]`. Honouring it would save the
   transition, but not the extra driver turn, and is not worth a second path now.
2. **Leak the arena of an abandoned thread and let the thread end.** Recommended: yes. CoreCLR parks such threads until
   the process exits. That is right for a process, but an embedder would keep one blocked OS thread for each,
   after the native call has returned. The alternative is to park, which is simpler: it needs no exit path that skips
   `Executor::drop`. The prototype parks.
3. **The main thread in native code: a host hook.** Recommended: yes, as slice 5, set by the CLI only. The alternatives are to
   leave the hang, or to call `process::exit` inside the VM, which would end an embedder's process.
4. **A service thread for canonical objects.** Recommended: yes. It costs one more OS thread and arena in every multithreaded
   VM. The alternative is that the requesting thread claims the finalizer's lent arena and serves the queue there. That needs no
   thread, but it gives `NativeHeld` a second kind of holder, which collections would have to exclude.
   Leaving the hang is defensible too: a finalizer that never returns stops a `dotnet` process from exiting.
5. **Release object locks during a native call.** Recommended: yes. CoreCLR has none. A program that writes to a buffer while
   native code uses it gets a race instead of a deadlock.
6. **Reverse P/Invoke stays out.** Recommended: yes. It needs native entry stubs and a policy for exceptions that cross
   native frames.

## Not determined

- Whether errno is lost in practice without the save. Inferred from the added lock operations.
- Pause times with many threads in native code.
- Why `EfInMemory` takes longer, beyond the slices in which its instruction count rises.
- Other platforms. Everything was run on x86-64 Linux.
