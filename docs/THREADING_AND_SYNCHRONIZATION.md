# Threading and Synchronization

This document describes the threading model, feature-gated implementations, monitor-style synchronization, and the coordination protocols between threads, GC, and static initialization.

## Overview

Threading is feature-gated with **two parallel implementations** that share a common trait interface:

| Feature          | Threading Module         | Sync Module                   | Behavior                                                |
|------------------|--------------------------|-------------------------------|---------------------------------------------------------|
| (none)           | `threading/stub.rs`      | `sync/single_threaded.rs`     | Executor-confined execution; owner-checked monitors without host-thread locks |
| `multithreading` | `threading/basic.rs`     | `sync/threaded.rs`            | Real OS threads, monitor locks, and STW GC coordination |

The feature controls managed VM concurrency, not whether host code may create OS threads; the
CLI's Rayon pool, tracer, and integration-test timeout harness can do so in either configuration.

## Invariants

The `// SAFETY:` predicates for atomics, publication, lock order and per-thread state are stated
in the [invariant registry](INVARIANT_REGISTRY.md): `F1.LentArenaExclusive`, `F4.WidthAligned`,
`F6.EventWaitRegistration`, `F6.PoolPlaceholderRoot`, `F6.ThreadStaticRoot`,
`F6.InitializerClaimLifetime`, `F7.InitializationPublished`, `F8.LockOrderRespected`,
`F8.NoSafepointWhileHeapBorrowed`, `F11.NativeCallOperandsRetained`,
`F11.ObjectPointerThreadSafe` and `F11.PInvokeLastErrorArenaLocal`.

## Verification

Besides the multithreaded fixtures and unit tests, the CI `loom` job model-checks the
stop-the-world handshake with parked threads and threads in native code (`crates/dotnet-vm/tests/loom_stw.rs`), the production worker registry's
release, collection and shutdown races (`crates/dotnet-vm/tests/loom_workers.rs`), and the shared GC
handle table and finalizer queue (`crates/dotnet-runtime-memory/tests/loom_shared_tables.rs`).
Commands are in [CI — Loom](CI.md#loom). There is no Loom model for the intern or canonical
reflection tables.

## Thread Lifecycle (`threading/`)

### `ThreadManagerOps` Trait (`threading/mod.rs`)

Common interface implemented by both `basic::ThreadManager` and `stub::ThreadManager`. It uses a generic `Guard: STWGuardOps` to measure stop-the-world duration.

- `register_thread` / `register_thread_traced`: Assigns a managed `ArenaId` to the current OS thread.
- `unregister_thread` / `unregister_thread_traced`: Cleans up the thread state when it exits.
- `current_thread_id`: Returns the `ArenaId` for the calling thread, or `None` if unregistered.
- `thread_count`: Returns the number of currently active managed threads.
- `is_gc_stop_requested`: Returns `true` if a STW pause is pending. Checked at safe points.
- `safe_point` / `safe_point_traced`: Transitions the thread to `AtSafePoint`, waits for GC commands from the coordinator, and resumes when the STW pause ends.
- `execute_gc_command`: Dispatches a specific `GCCommand` (`Mark(MarkPhaseCommand)` or `Sweep(SweepPhaseCommand)`) to the current thread's arena.
- `request_stop_the_world` / `request_stop_the_world_traced` stop managed execution. Dropping the returned `StopTheWorldGuard` releases parked threads and held arenas.

### Thread State Machine (`ThreadState` in `threading/mod.rs`)

```
Running → AtSafePoint → (GC runs) → Running
Running → Native → (native code returns) → Running
Native → NativeHeld → (GC runs) → Native
Native → NativeAbandoned → AbandonedHeld → (GC runs) → NativeAbandoned
NativeHeld → AbandonedHeld
Running → Exited
```

The `ThreadState` enum (`threading/mod.rs`) has seven states:

- **`Running`**: Normal execution
- **`AtSafePoint`**: Thread has paused for GC, waiting for resume signal
- **`Exited`**: Thread has completed
- **`Native`**: The thread is in a [native call](#native-calls) and has lent its arena
- **`NativeHeld`**: A collector uses the arena of a thread that is in a native call, or that has returned
  from one and waits
- **`NativeAbandoned`**: The VM ended while the thread was in a native call. It never runs managed code again.
- **`AbandonedHeld`**: A collector uses the arena of an abandoned thread

### `ManagedThread` (`basic.rs`)
Each thread has:
- `os_thread`: the OS `Thread`
- `managed_id`: `ArenaId` (used for arena and GC coordination; the guest-visible managed thread ID is separate)
- Atomic `ThreadState`
- `lent`: the thread's arena while it is in native code

### Stop-The-World Protocol (`basic.rs` → `request_stop_the_world`)

A stop-the-world (STW) request gives the collector access to each arena. Threads running
managed code park at a safe point, as in the example below. For a thread in a
[native call](#native-calls), the collector claims the lent arena while native code runs.

```mermaid
sequenceDiagram
    participant Coordinator (Thread A)
    participant Thread B
    participant Thread C

    Coordinator (Thread A)->>ThreadManager: request_stop_the_world()
    ThreadManager->>ThreadManager: Set gc_stop_requested = true
    
    Thread B->>ThreadManager: check_gc_safe_point() -> true
    Thread B->>ThreadManager: safe_point()
    ThreadManager->>Thread B: State = AtSafePoint (blocks on condvar)
    
    Thread C->>ThreadManager: check_gc_safe_point() -> true
    Thread C->>ThreadManager: safe_point()
    ThreadManager->>Thread C: State = AtSafePoint (blocks on condvar)
    
    ThreadManager-->>Coordinator (Thread A): B and C parked, returns StopTheWorldGuard
    
    Coordinator (Thread A)->>Coordinator (Thread A): Execute GC commands
    
    Coordinator (Thread A)->>StopTheWorldGuard: drop()
    StopTheWorldGuard->>ThreadManager: Set gc_stop_requested = false
    ThreadManager->>ThreadManager: condvar.notify_all()
    
    Thread B->>Thread B: State = Running, Resumes
    Thread C->>Thread C: State = Running, Resumes
```

New executor registration is serialized with `gc_coordination`, so a thread cannot join after
the collector has counted participants. An initiator waiting for `gc_coordination` parks at its
own safepoint only while another initiator holds it (`stw_initiator_holds_lock`); a registering
thread holds it only briefly, and parking for one would leave the initiator waiting on its own
stop request. After acquiring the lock, the initiator re-asserts `gc_stop_requested`, which the
previous initiator's resume may have cleared. The collection-session flag covers the lead-in to a pause;
the arena-registry stopped-world flag is published only after the registered mutators have parked
and is cleared before they resume. This distinction permits cross-arena mutator access during
stop-request propagation while still validating accesses during collection.

1. **Initiation**: The acquiring thread calls `request_stop_the_world`, which sets `gc_stop_requested = true`, acquires `gc_coordination` and sets the request again. It records a `start_time` (`Instant::now()`).
2. **Synchronization**: It loops over all registered threads, waiting on a condition variable until every other thread is `AtSafePoint`, has unregistered or is held. On each pass it moves the threads in `Native` to `NativeHeld`, and those in `NativeAbandoned` to `AbandonedHeld`, and takes their arenas.
3. **Execution**: Returns a `StopTheWorldGuard`. The coordinator now has exclusive access to the heap and issues commands. Parked threads execute them on their own arenas. The coordinator executes them on its own arena and, one after the other, on the held ones (`execute_gc_command`).
4. **Resumption**: When the `StopTheWorldGuard` is dropped, `gc_stop_requested` is cleared, and `resume_threads()` is called, which broadcasts a condition variable to wake all threads stuck in `safe_point`. The guard then puts the held arenas back, moves their threads to `Native` or `NativeAbandoned` and unparks them, before it releases `gc_coordination` to the next collector. The guard's `elapsed_micros()` provides the total pause timing.

**Panic guards**: `request_stop_the_world` arms a `ResumeOnPanic` guard before acquiring the thread lock; if a panic unwinds before `StopTheWorldGuard` is returned, `ResumeOnPanic::drop` calls `resume_threads()` so mutator threads are never permanently paused. During command execution inside `safe_point`, `CommandCompletionGuard` is typestated (`Armed`/`Disarmed`): armed drop signals `command_finished`, while `disarm(self)` transitions to a no-op drop state after the explicit manual completion signal.

### Stub Implementation (`stub.rs`)
- All operations are no-ops or return fixed values
- `is_gc_stop_requested` always returns `false`
- `safe_point` does nothing
- Compiles out managed-thread coordination overhead for single-threaded mode

### Scoped managed `Thread` support

With the `multithreading` feature, dotnet-rs supports `ThreadStart` and
`ParameterizedThreadStart`, including instance targets and multicast delegates, `Start()`,
`Start(object)` and `UnsafeStart()`, and `Join()` and `Join(int)`. Each managed thread has a stable
`CurrentThread` object and managed ID. Thread records retain their managed objects until the worker
completes; unstarted records remain rooted until arena teardown. The shared worker registry holds
completion and identity metadata for access from other arenas, retaining metadata entries until VM
teardown. These handlers bypass CoreLib's QCall initialization. `Thread.Name` remains available
through its managed field; the runtime omits the optional native OS thread-name notification.

`IsBackground` can be read or changed before or after `Start`. `Priority` is stored and
read back but not passed to the OS, and every constructor is accepted, with the maximum stack size
ignored because a guest frame takes no native stack. `ThreadState` and
[`Interrupt`](#threadinterrupt) are supported. Without `multithreading`,
construction and starting of managed workers report unsupported; entry-thread identity remains
available.

### Managed ThreadPool work

With `multithreading`, CoreLib retains its own work queues and `ThreadPoolWorkQueue.Dispatch`.
Pool management forwards reserve requests under a shared lock and create registered background
executor owners up to `max(2, available_parallelism)`. A worker claims one request, invokes
`Dispatch` once, and reuses its executor and stable managed `Thread` identity. CoreLib's internal
setter marks it as a pool thread. Workers remain live between requests; idle workers sample their
executor wake sequence, recheck pool/finalizer, GC and abort state, then wait outside arena mutations
until a source publishes or the endpoint closes. There is no periodic idle poll. Process exit cancels
them rather than waiting for background work. Unhandled callback exceptions follow the same fatal
publication path as other managed workers; exceptions caught by `Task` remain task faults.

CoreLib's queue-assignment `LowLevelLock` uses its object monitor through the VM monitor path.
Initialization does not create a native `LowLevelMonitor`, and lock acquisition, try-acquisition
and release retain the queue's managed critical section without entering that native API.

Completion notifications count individual dispatched work items. Min/max settings are validated and
reported but do not resize the capped worker set; available-thread reports are approximate. A
traced shared placeholder supplies the completion-count object expected by CoreLib. Fields marked
`ThreadStatic` use zero-initialized storage per logical thread and constructed generic type. Field
addresses retain the originating logical thread key, including when serialized, but do not root
their storage. Completion closes and removes that owner's storage before completion is published;
values reachable only from an exited owner's thread statics can then be collected and finalized.
Ordinary static storage is unaffected. `ThreadLocal<T>` has distinct semantics: untracked values
may be collected when their owner exits, while `trackAllValues: true` retains values in `Values`
until the `ThreadLocal<T>` is disposed and any snapshots release their references.
Without `multithreading`, requests are recorded without creating workers or draining the queue;
an infinite wait for queued work reports the host single-threaded deadlock error.

### Managed worker lifecycle and process exit

`SharedGlobalState` owns the native worker handles (`threading/workers.rs`), and one registry lock
protects each worker's lifecycle and managed result:

```
Running → Completed(outcome) → Retired ⇄ Finalizing
Retired → ShuttingDown → Drained | Leaked          (shutdown)
Retired → Releasing → Released | Leaked            (empty ordinary owner)
Running → Leaked                                   (abandoned in native code)
```

A panic follows the drain-or-leak path. `Thread.Join` observes `Completed` and consumes the outcome
without waiting for the native thread. Publication and thread-static closure share the registry
lock, so Join cannot observe completion before that owner's storage is removed; unwinding closes the
owner before publishing the panic.

**Retirement.** A completed worker does not drop its executor. It discards finished execution
state, native activations, hydrated reflection object caches and managed-pointer decode entries;
clears its current `Thread` root; and prunes completed child records (active or unstarted child
records still root their delegates and arguments). It then enters `Executor::serve_retired`: it
never resumes managed entry code, counts as stopped for stop-the-world, and services the
coordinator's mark, finalize and sweep commands on its own OS thread while its arena stays
registered. Normally it publishes finalizers to the dedicated finalizer worker; if it runs
owner-side finalizers it is `Finalizing` meanwhile, and repeats the cleanup afterwards.

**Release of empty arenas.** After a coordinated sweep that follows that cleanup, an ordinary owner
checks for zero total Gc allocations, no pending finalizers and no retained child records, then
rechecks under collection exclusion (weak clearing and finalizer promotion precede sweep, so the
check excludes objects kept alive by statics, strong handles, finalizers or other arenas). It
moves to `Releasing`, extracts its storage into a retention guard and unregisters from collection
and thread coordination; outside those locks it drains its exact lease registration and frees the
arena (`Released`), or retains it (`Leaked`) if the drain is incomplete. Pool workers, the finalizer
thread, the canonical service thread, and owners with live objects keep their arenas until shutdown.
Live executors join released handles; completion entries and outcomes survive release.

**Fatal exceptions.** An unhandled worker exception is recorded once in `SharedGlobalState` before
worker completion is published, and requests the abort signal. Other executors stop at their next
executor safepoint; `Join` cannot catch the exception. The entry executor returns the recorded
exception to the CLI, which reports it as an unhandled exception. A worker in a native call cannot
observe the abort. It is abandoned, see [Native calls](#native-calls).

**`Environment.Exit`.** A call on any thread raises `AppDomain.ProcessExit`, then
`SharedGlobalState::end_process` records the outcome and requests the abort. Every executor stops at
its next abort check without running further `finally` blocks, and `run` returns the exit code.

**Process exit.** After Main returns, `Executor::run` keeps the entry arena registered and services
GC stops while foreground workers finish (`wait_for_foreground_workers`). The finalizer thread and the
canonical service thread do not delay the exit decision (`WorkerRole::is_service`), but a retired owner
in `Finalizing` does, so a finalizer that never returns there blocks `run`. Running background workers cause an abort request; managed
code observes it at safepoints, including in `Sleep`, and the entry executor keeps participating in
GC until canceled workers stop. Workers in a native call are abandoned instead. A foreground worker in
one delays the exit until something requests the abort, as on CoreCLR. A finalizer in a native call always
delays it. If the entry thread is in one, a worker ends the process through the host's
[exit hook](#exit-hook), and without a hook the exit waits for the call.
`Thread::InternalFinalize` has no native handle to release because the registry owns those handles.

**Shutdown.** The CLI and in-process harness call `SharedGlobalState::shutdown_workers` after
dropping the entry executor, retaining the extracted entry arena until shutdown returns. Shutdown
requests abort, abandons the workers in native calls, waits until no worker is `Running` or `Finalizing`, signals retired owners and joins
the remaining native handles, including joins already claimed by another reaper or shutdown caller.
Each retained owner then excludes collections, rechecks quiescence and that no finalizer is queued
(unless abort abandoned it), moves to `ShuttingDown`, unregisters its exact arena identity, drains
outstanding leases outside the collection lock and frees its arena, or leaks it if the drain cannot
complete or a thread was abandoned. This keeps collection from tracing into freed arenas; the ordering is
`F1.RetiredCollectionExclusion` (see also [Retired worker arenas](GC_AND_MEMORY_SAFETY.md#retired-worker-arenas)).

**Single-threaded finalizers.** Without `multithreading`, finalizers run in a separate segment on
the interrupted arena, with a stable, rooted background `Thread` and a distinct logical owner key.
The caller's segment and `Thread` remain rooted and are restored on completion or error. Automatic
finalizers stay queued while the interrupted owner holds a monitor or initializer claim; later
safepoints retry them. An explicit finalizer wait forces execution, reporting a deadlock if the
finalizer needs the parked owner's monitor or claim.

**Accepted limits.** Arena IDs are monotonic and the process supports at most 65,535 of them;
releasing an empty worker does not recycle its ID, because owner-keyed state and pointer/registration
identities may outlive an execution. A completed worker with live objects keeps its OS thread and
arena until shutdown. The design is in plans [09](plans/09-retired-arena-lifetime.md) and
[26](plans/26-thread-lifecycle-and-multicast-fallback.md).

### Canonical allocation service

Under `multithreading`, canonical reflection objects (types, methods, fields, properties,
assemblies) and canonical strings (literals, `String.Empty`, interned strings) are homed in the
arena of the canonical service thread (`Executor::run_canonical_thread`), which is retained until
shutdown. An activation that misses the authoritative table queues a plain-data `CanonicalKey` with
`threading/canonical.rs`, suspends without holding its arena mutation, and re-probes the table when the service completes the
request; a wake is not proof of publication. The probe returns a rooted object (`Ready` carries the
`ObjectRef`, including the owner or inactive-service case where the probing activation materializes
the key itself), so literal, token, reflection and synchronized type-object lookups push the result
without redispatching. A multi-key query (member arrays) keeps its ordered rooted results until the
array is published. Where a miss is detected before any operand is consumed, the call is replaced by
one operation that consumes the operands and owns the rest of the workflow. A request ends with `Canceled` (every waiter dropped it first), `Shutdown`
or `Materialization` (the owner could not build the object). The tables are rooted as described in
[Shared reflection roots](GC_AND_MEMORY_SAFETY.md#shared-reflection-roots).

The service thread only serves requests and takes part in collections. It runs no managed code, so
no managed wait and no native call can delay a request. The finalizer thread requests objects like any
other thread. `Executor::start_service_threads` starts both before the entry point runs. It returns when
the service accepts requests and does not wait for the finalizer thread. After the abort request the
service closes admission, so that waiting requests end with `Shutdown`, and its thread takes part in
collections as a retired owner until shutdown. The service thread has no managed thread ID. The finalizer
thread has the first ID after the entry thread, 2 in a new process, as on CoreCLR.

Other modules: `threading/pool.rs` (request accounting for CoreLib's work queue and the pool
workers), `threading/wait_objects.rs` (VM-owned unnamed events, mutexes and semaphores), `threading/local.rs` (arena-local
records that root managed `Thread` objects, delegates and start arguments).

## Safe Points

A thread stops for a collection only between the `mutate_root` calls made by the executor loop
(`Executor::run_inner`), which checks `is_gc_stop_requested` and calls `ThreadManagerOps::safe_point`.
The interpreter returns to that loop, usually with `StepResult::Yield`, when a poll observes a
pending request:

- **Dispatch loop.** `ExecutionEngine::run` (`crates/dotnet-vm/src/dispatch/mod.rs`) checks
  abort and `CallStack::check_gc_safe_point` before each driver iteration: every non-instruction
  transition, and each burst of at most 8 consecutive ordinary instructions (which the driver
  re-checks stay ordinary and debits individually). A quantum admits up
  to 32 transitions, shared by IL execution, queued redirects, exception and return work, and
  native resumption. Delegate, span slow-path and abstract-virtual redirects retain traced operands
  and the original return destination until this driver dispatches them. The same bounded driver
  serves `ExecutionEngine::run`, `ExecutionEngine::step`, and `VesOps::run`. It yields at exhaustion
  or earlier for an explicit yield or observed stop. The burst bound is fixed; no environment
  variable configures it.
- **Long-running operations.** Chunked string operations, byte fills, clears and large
  `Memmove` calls into reference-free ranges yield with `VmEffects::yield_now` between chunks.
  A [move into known reference slots](GC_AND_MEMORY_SAFETY.md#how-references-are-recorded)
  finishes in one poll. Like `cpblk`, `initblk`, `Unsafe.CopyBlock` and span comparisons,
  it can delay a stop-the-world request. `newarr` of more than 1024 elements and some
  reflection handlers check for a stop before allocating.
- **Waits.** Admitted native-effect calls use driver-owned condition waits: `monitor_enter` for
  supported `Monitor` calls, `monitor_wait` for `Monitor.Wait`, `sleep_until` for `Thread.Sleep`,
  `wait_finalizers` for `GC.WaitForPendingFinalizers`, and the initializer registration created by
  `ensure_initialized`. The executor sleeps outside a mutation. `sleep_until` parks on the
  executor's sequenced host wake endpoint until its original absolute deadline (or indefinitely);
  abort, GC stop, canonical service changes and shared finalizer publication wake it for a fresh
  scheduler probe. Initializer, `Thread.Join` and canonical completion waits subscribe through
  removable host-only registrations before rechecking readiness; their endpoint notification is
  never itself completion. Join keeps its absolute deadline, while canonical requests retry the
  authoritative table after success, failure or shutdown. Before a GC safe point, active and saved
  native waits detach their host subscriptions without abandoning guest wait state or roots.
  Initializer waits also release their graph edges, so the resumed effect repeats cycle detection. Finalizer-generation waits own removable source subscriptions and
  wake on completion; scheduler-idle finalizer, pool, foreground and retired-owner services use
  sequenced wake tickets without parking under an arena mutation, collection exclusion or lease. Pool
  request and idle accounting remains under its shared lock, and retired release still requires the
  authoritative exclusion probe. All wait replies still require the driver-side readiness probe, and
  finalizer waits use the captured enqueue generation. A `Monitor` `lockTaken` byref with a `Transient` origin is rejected with
  `InvalidProgramException`; other origins, including unmanaged addresses, take the same wait path.
  Every static-initializer trigger (field access, `newobj`, eligible calls, `RunClassConstructor`)
  waits through `ensure_initialized`. See the
  [condition-wait design](plans/08-async-effects/slice-5-condition-waits.md) and
  [static-initialization design](plans/08-async-effects/slice-4-static-initialization.md).

There are two `check_gc_safe_point` methods. `CallStack::check_gc_safe_point` is a bare
`is_gc_stop_requested()` load. `VesContext`'s `RawMemoryOps::check_gc_safe_point`
(`stack/raw_memory_ops_impl/mod.rs`) also consults the `GcScopeGuard` counter.

### Native calls

A P/Invoke or an unmanaged `calli` runs outside the arena mutation, in both feature configurations
(`NativeCallState` in `crates/dotnet-vm/src/stack/native_call.rs`):

1. **Prepare.** The driver marshals the arguments and pins the objects they refer to
   (`dotnet_pinvoke::prepare_call`, `prepare_indirect_call`). The call is `Prepared`, and the next
   transition ends the segment with `DriverOutcome::NativeCall`.
2. **Call.** `Executor::run_native_call` calls the function. The state is `Running`. The thread borrows no
   arena and holds no object lock, so other threads can read and write the objects that native code uses.
3. **Finish.** The call is `Returned`. The driver writes copied `ref` arguments back, unpins the objects,
   replaces the arguments with the result and completes the invocation.

The arguments stay on the evaluation stack and no frame is popped between steps 1 and 3, so what native
code points to stays allocated. `CallState::native_errno` holds the `errno` of the last native call. It is
restored right before the next one, because the VM's own work in between can change it.

**Collections.** A thread in step 2 does not reach a safe point. With `multithreading` it lends its arena instead
(`threading/native.rs`, `F1.LentArenaExclusive`), so a collection does not wait for the call:

- `OwnThread::enter` puts the arena in the thread's `ManagedThread`, stores `Native` and then checks for a stop
  request. That store and the store of the request are sequentially consistent. Either the thread sees the
  request and notifies the collector, or the collector sees `Native`.
- The collector claims the arena (`Native → NativeHeld`) and keeps it in the `StopTheWorldGuard`. Roots are
  exact, because the thread left its mutation in step 1.
- `OwnThread::leave` is `Native → Running`. If a collector holds the arena, the thread parks until the guard
  has returned it. The code after the call then runs only after the collection.

Native code keeps running during the collection. The collector keeps pinned buffers in place
and reads only the reference slots in objects, arrays, statics and frame homes. A native writer
can update an adjacent integer while the collector reads a reference. It must leave every word
of an object reference or managed pointer untouched. The runtime assumes this at the native
boundary (`F11.NativeWritesNoReferences`). Managed field access still has separate synchronization
limits described in [the memory safety queue](plans/README.md#memory-safety-and-soundness).

**Exit.** The end of the VM does not wait for a worker in step 2. After the abort request,
`WorkerRegistry::abandon_native_callers` moves its thread to `NativeAbandoned` and its entry to `Leaked`, and drops the
join handle:

- The abort request and `Native` are both sequentially consistent. A thread that enters native code after the
  search for such threads sees the request, does not call and stops as usual (`Executor::invoke_native`).
- If the call returns, `OwnThread::leave` finds that the thread was abandoned and parks it until the process exits. The
  thread runs no managed code, touches no arena and does not unwind, so its executor and the buffers of the
  call stay.
- The arena stays in the `ManagedThread`. A collection before the VM is gone still traces it. If a collector
  holds the arena at that moment, the state becomes `AbandonedHeld`, and the collector puts the arena back.
- Native code may still write to an object of any thread, so every arena that is torn down
  after that is leaked (`F1.ExecutorArenaRetained`). The abandoned executor keeps the `SharedGlobalState` with
  its statics, metadata and native libraries.

The CLI ends the process right after. An embedder keeps the VM and one parked OS thread for each abandoned
worker. The registry only knows the thread of a worker that has an executor and does not run finalizers. It never abandons
the finalizer thread or a retired owner that is `Finalizing`. While a finalizer is in native code, only other
finalizers wait for it. New string literals and reflection objects come from the
[canonical service thread](#canonical-allocation-service).

#### Exit hook

If the entry thread is in step 2, `Executor::run` is below the native call on its stack and cannot return. A host that
can end its process sets a hook, `SharedGlobalState::set_exit_hook(fn(ExecutorResult) -> !)`. The CLI does, with
`multithreading`. `EntryThread` in `threading/workers.rs` has the state:

| State | Meaning |
|---|---|
| `Unhooked` | The host set no hook. |
| `Hooked` | The entry point has not started, or has ended. |
| `Running` | The entry point runs, and its thread can be abandoned. |
| `Abandoned` | The entry thread is given up. The worker that did it calls the hook. |

- Every worker that stops calls `Executor::end_process_without_entry_thread` when it has retired. After an abort request
  this abandons the entry thread if it is in native code, with the same transitions as for a worker. The canonical
  service thread stops after every abort request and is never in native code, so there is always such a worker. That
  holds if a worker, a finalizer or the host itself requested the abort.
- One worker gets the hook. It waits for the others as `run` does (`wait_for_foreground_workers`), so a finalizer in native code
  still delays the exit. It then calls the hook with the result that `run` would have returned.
- An entry thread that was not in native code sees the abort request before it calls. `run` returns, and the hook is
  not called.

The hook runs on that worker's thread, which holds no lock and borrows no arena. It must end the process, and must not
call `shutdown_workers`, which would wait for the thread that the hook runs on. The CLI's hook writes the profile, prints an
unhandled exception and exits, as after `run`.

Without a hook the entry thread is never abandoned. The abort stops the managed code of the other threads, `run` returns after
the native call has, and the VM can be freed if no worker was abandoned. A VM with a hook runs one entry point at
a time.

### Executor wake protocol and bounded fallback audit

<a id="executor-wake-protocol-and-bounded-fallback-audit"></a>
Every executor owns one host-only, sequenced wake endpoint. A scheduler turn samples its sequence
before inspecting source predicates; producers publish their source state before notifying subscribed
endpoints. The ticket carries that earlier sequence through ticket publication and validation into the
condition-variable handoff, so a publication in any intervening window forces another authoritative
probe. A wake is never readiness or a grant. The endpoint mutex closes the final probe-to-block race,
and no source/service lock is held while blocking. The source's zero-subscriber fast path publishes
through the subscriber counter itself: a racing subscriber either receives that publication before
rechecking even an atomic predicate, or is included in the fanout unless it has unsubscribed.

Native-effect park reasons use this protocol without a polling interval: monitor entry rechecks
ownership; `Monitor.Wait` observes pulse, timeout and monitor reacquisition; wait-handle waits observe grants
and their original deadlines; `Thread.Sleep` uses its original absolute deadline; initializer, Join,
canonical and finalizer waits observe their registered completion sources. GC stop, abort and service
publication request a scheduler turn by notification. The entry executor also participates in GC
while waiting for canonical startup. Idle finalizer, pool, foreground teardown and retired-owner
services likewise park on the same endpoint, with lifecycle and collection-exclusion
state re-probed before any transition. A retired owner subscribes to exclusion releases only on
contention; an exclusion probe that successfully took the lock but found no work does not wake
itself by unlocking. All semantic registrations and roots remain owned by the pending wait, not the
unbranded ticket.

The only retained bounded timed recheck in the MT park audit is the 10 ms
`ThreadManager::request_stop_the_world` wait for `all_threads_stopped`. It runs only while a collector
is waiting for stop-the-world participants. Its predicate uses the thread registry and safepoint
counter, which are updated outside `gc_coordination`: `safe_point` increments the counter and
notifies, `unregister_thread` removes the registry entry and notifies, and `OwnThread::enter` stores
`Native` and notifies. A racing notification can
therefore precede the condition-variable handoff; the 10 ms recheck bounds missed-notification
detection to 10 ms (plus host scheduling delay). With no active stop-the-world request the wait site
is not entered, so idle invocation overhead is zero by construction. Quiet-window captures did not
exercise an active collector and do not measure its active-wait CPU cost; see the
[scheduling exit evidence](plans/evidence/33-scheduling-exit.md).

Other timed waits are separate from executor/native park fallbacks: synchronous `SyncBlock` entry
uses its monitor condition variable and original deadline, while the `deadlock-diagnostics`-gated
reporter periodically samples deadlock state (`DOTNET_DEADLOCK_DIAGNOSTICS_INTERVAL_MS`, default
10 s) and is explicitly diagnostic, not a readiness or liveness mechanism. The reporter is stopped
by setting its shutdown flag and unparking it. The 10 ms sleeps and 50 µs delay in GC coordinator
helpers are test-only. Lock-registration and coordinator-lock contention loops use scheduler
`yield_now`, not timed host sleeps.

### Wait handles

`threading/wait_objects.rs` implements unnamed events, mutexes and semaphores as VM-owned
`WaitObject`s in the shared `WaitObjects` registry. A handle value is the object's positive
registry ID. IDs are never reused and the registry retains every object until VM teardown, so
disposal and finalization never close a native handle.

`EventWaitHandle.CreateEventCore` creates an event and installs a real non-owning `SafeWaitHandle`
through its managed constructor and the `WaitHandle.SafeWaitHandle` setter. The support library's
`Mutex` and `Semaphore` (`DotnetRs.Mutex`, `DotnetRs.Semaphore`) replace CoreLib's types; they
validate arguments and choose exception types in managed code, and create and signal their object
through the `DotnetRs.WaitObjects` natives. CoreLib's `WaitHandle` keeps its usual
`DangerousAddRef`/release, disposal and argument checks above the three wait hooks:
`WaitOneCore`, `WaitMultipleIgnoringSyncContextCore` (`WaitAny` and `WaitAll`) and
`SignalAndWaitCore`. The event Set/Reset intrinsics check the managed handle state themselves. An
ID that names no object, or a signal applied to the wrong kind of object, is a host error.

Each object has an `Availability` and a queue of waiters under its own `state` lock:

- **Manual-reset event.** Stays signaled until Reset; a wait does not consume it, so a Set
  releases every live waiter.
- **Auto-reset event.** One wait consumes the signal. A Set grants the first live waiter or
  stores the signal.
- **Mutex.** Owned by one thread, identified by its `ArenaId`, with a recursion count. The owner
  can acquire it again; a release by another thread is `ApplicationException`. Ownership is not
  released when the owning thread exits, so a later waiter blocks instead of receiving
  `AbandonedMutexException`.
- **Semaphore.** A wait takes one count. A release that would exceed the maximum is
  `SemaphoreFullException`.

`WaitObject::begin` registers a waiter and tries to acquire in the same critical section.
`WaitObject::signal` applies the Set, Reset, mutex release or semaphore release, then
`State::expire_waiters` marks waiters whose deadline has passed and `State::grant_waiters` grants
the remaining waiters in arrival order for as long as the object stays available. Reset cannot
revoke a grant; timeouts, signals and cancellation are serialized by the lock. A `Registration`
dropped after a grant it never observed returns the grant to the object (re-signals the auto-reset
event, releases the mutex recursion, restores the semaphore count) and grants the next waiter.

`ObjectWait` is the wait owned by the pending native activation. A single-handle wait and
`WaitAny` hold one `Registration` per object in handle order, stopping at the first object that is
granted at registration; the lowest granted index wins and dropping the other registrations
returns any grant that raced with it. `WaitAll` queues nothing: each probe locks the distinct
objects in address order and acquires all of them only when every one is available, so it never
holds part of the set. A `WaitAll` naming the same handle twice throws
`DuplicateWaitObjectException`. `SignalAndWait` signals the first object (Set for an event, one
release for a mutex or semaphore) and then waits on the second as a single-handle wait; the two
steps are not atomic.

Each wait keeps its absolute deadline across stops. The native effect driver probes, subscribes
the executor's wake endpoint to every object's wake source, and probes again; the executor then
parks outside mutation with no branded reference or arena lease until a notification or the
unchanged deadline. Wakeups merely cause another probe. In single-threaded mode an available
object is acquired, a finite wait can time out, and an infinite wait on an unavailable object
reports a host deadlock.

Named events, mutexes and semaphores are not implemented. A named `Mutex` or `Semaphore` request
throws `PlatformNotSupportedException` before any object is created. `CreateEventCore` is hooked
only in its unnamed form, so a named event runs CoreLib's own implementation, whose native
imports the VM does not provide.

### Managed timers

CoreLib's `TimerQueue` and timer thread remain managed. With `multithreading`, the timer thread
starts through `Thread.UnsafeStart`, waits on its unnamed auto-reset event, and queues expired timer
work to CoreLib's thread pool. Timer callbacks therefore run on the capped background pool workers.
`Task.Delay`, `CancellationTokenSource.CancelAfter` and `System.Threading.Timer` use this same path;
the VM does not create host timers. Without `multithreading`, timer-thread startup reports the
existing `PlatformNotSupportedException` for managed thread creation. Timer and pool workers are
background threads, so idle workers do not keep the process alive after the entry point returns.

### Safe Point ↔ GcScopeGuard Interaction
When a `GcScopeGuard` is active (the `active_borrows` scope counter > 0), `VesContext`'s `RawMemoryOps::check_gc_safe_point` returns `false` early without blocking. (The plain `CallStack::check_gc_safe_point` does *not* consult the counter — it only loads `is_gc_stop_requested()`.) This prevents deadlocks when a thread holds GC-managed borrows but the coordinator requests STW.

The path to thread suspension:
1. `VesContext::check_gc_safe_point()` first checks the `active_borrows` scope counter; if it is > 0 it returns `false` to prevent deadlocks (the thread cannot safely park while holding GC borrows). Otherwise it evaluates `ThreadManager::is_gc_stop_requested()`.
2. If `true`, the operation yields after bounded work. Native activations retain their progress and resume without replaying the instruction.
3. The executor loop in `crates/dotnet-vm/src/executor.rs` sees the request after `mutate_root` returns and calls `ThreadManagerOps::safe_point(thread_id, coordinator)`.
4. In `basic.rs`, `safe_point()` first short-circuits (returns immediately) if `is_gc_stop_requested()` is false, the thread-local `IS_PERFORMING_GC` flag is set, or the thread holds a `ThreadSafeLock` write guard (`has_active_thread_safe_write_guard`; marking needs the read lock). It flushes the thread's write-barrier buffer before it is counted as stopped; `request_stop_the_world` asserts that the initiator holds no write guard and flushes its own buffer. Otherwise it sets the thread state to `AtSafePoint`, notifies the STW coordinator, and blocks on a condition variable.
5. While blocked, it may be woken up to process a `GCCommand` (via `execute_gc_command_for_current_thread`) before going back to sleep.
6. Once the STW guard is dropped, the condition variable is pulsed, the state resets to `Running`, and execution resumes.

### Cross-arena leases and shared access

Under `multithreading`, cross-arena checked operations acquire an `ArenaLease` for each
synchronous access or closure. A resumable copy roots its operands across yields. On each
poll it resolves both ranges again, keeps the `RetainedPtr` leases through the copy and
drops them before yielding. See [arena liveness and leases](GC_AND_MEMORY_SAFETY.md#arena-liveness-and-leases).

Field, element, static and indirect loads and stores pass an `AccessKind` to the byte
transfer: plain, or volatile when the instruction carries `volatile.`. A volatile read
acquires and a volatile write releases (ECMA-335 I.12.6.7); statics no longer use
sequential consistency. Aligned transfers of 1, 2, 4 or 8 bytes are one atomic instruction.

A raw address from `conv.u` carries none of its storage's locks. Each object, static block
and frame home block has a sticky `exposed` flag, set under the owner's write guard when the
VM issues an address for it as an integer or to native code. A scalar transfer on exposed
storage, and every transfer through an unmanaged address, holds the VM's `TransferLock` for
the byte transfer, so an owner-path access and an access through the address are ordered.
Unexposed storage takes no lock beyond its owner's guards. The types are in
[`dotnet_utils::sync::transfer`](../crates/dotnet-utils/src/sync/transfer.rs).

Block operations (`cpblk`, `initblk`, `Buffer` and span copies and fills), the P/Invoke
copy-back, and the string and span helpers that borrow payload bytes do not take the lock
yet; [plan 46](plans/46-shared-memory-access.md) slices 3 and 4 cover them.

## Monitor Synchronization (`sync/`)

### Synchronized method entry (`stack/synchronized.rs`)

A synchronized frame carries an explicit `SynchronizedEntryState` (`NotEntered`, `Pending(lock)`,
`Entered(lock)`, `Failed`) in place of the former synthetic `break` at IL 0 and the
IP-as-ownership convention; branch targets and exception ranges are not shifted. The common driver
starts entry through an operation that resolves the lock object (the instance, or the canonical type
object for a static method), acquires the monitor and publishes `Entered` on the validated frame
address in the same non-suspending VM transition as the successful `try_enter`. The body cannot
run until the frame is `Entered`. Cancelling a pending entry releases nothing (an outer recursive
level is untouched); a frame that has been entered releases its single level once on normal return
or unwind, after its handlers, and `tail.` is ignored when leaving a synchronized method.
`jmp`, abandoned child/filter frames and executor teardown release through the same state.
When retiring a finalizer segment, cleanup uses that segment's logical owner before restoring the
caller.

### `SyncManagerOps` and `SyncBlockOps` Traits (`sync/mod.rs`)

Implements .NET's `Monitor.Enter`/`Monitor.Exit` semantics (the `lock` keyword) and `wait`/`pulse` signals.

- `SyncManagerOps`:
  - `create_sync_block`: Allocates a new sync block and its index.
  - `get_sync_block`: Retrieves an existing sync block by index.
  - `try_enter_block`: Attempts to acquire a block without waiting.
- `SyncBlockOps`:
  - `try_enter`: Non-blocking lock attempt.
  - `enter`: Blocking lock acquisition. Records contention metrics.
  - `enter_with_timeout`: Blocking lock with an explicit timeout.
  - `exit`: Release the lock (decrements recursion count; unlocks if 0).
  - `is_owned`: Whether the given thread owns the lock.
  - `begin_wait` / `poll_wait` / `cancel_wait` / `restore_wait` / `pulse`: Register a condition
    waiter and release the monitor, poll or cancel it, restore recursion on reacquisition, and
    select waiting threads for `Monitor.Wait`, `Pulse`, and `PulseAll`.

GC-aware monitor waiting is not a `SyncBlockOps` method: a contended native-effect `Monitor` call
publishes a monitor `ParkTicket`, and the executor waits outside a mutation on its sequenced endpoint
until a monitor release or another scheduler notification (see [Safe Points](#safe-points)).

### Threaded Implementation (`sync/threaded.rs`)

- **`SyncBlockManager` Data Structure**: Uses an ordered mutex `blocks` over `HashMap<NonZeroUsize, Arc<SyncBlock>>` mapping a unique index to a sync block, and an ordered mutex `next_index` (starting at 1) for index generation.
- **`SyncBlock` Data Structure**: Contains a `Mutex<SyncBlockState>` and a `Condvar`.
- **`SyncBlockState`**: Tracks the `owner_thread_id` (`ArenaId`), `recursion_count` and the
  queue of condition waiters. A wait atomically queues its waiter and releases all recursion;
  pulse selection and timeout removal are serialized under the state lock. A selected or timed-out
  waiter reacquires the monitor and restores its recursion before returning. Cancellation removes
  the queue entry. In ST a timed wait returns false, while an infinite wait reports a deadlock.
- Objects are identified by their sync block index, stored in the `ObjectInner::sync_block_index` field (`0` means none yet).

#### Sync block assignment

`SyncBlockManager::create_sync_block` locks `blocks`, then `next_index` (`lock_after`), inserts a new
block and returns `(index, Arc<SyncBlock>)`. No external callback runs under `blocks`.

`VesContext::monitor_get_or_create_sync_block_for_object`
(`crates/dotnet-vm/src/stack/context_ops.rs`) calls
`ObjectRef::get_or_assign_sync_block_index(gc, create)` (`crates/dotnet-value/src/object/mod.rs`),
which returns the object's existing index or, under the object's lock, calls `create` and stores
the new index. An object therefore receives at most one index. Sync blocks are never removed, so a
published index always resolves.

### Single-Threaded Implementation (`sync/single_threaded.rs`)

- Tracks a logical owner, recursion and condition waiters, rejecting wrong-owner operations.
- Restores all recursion after a timed wait; contended infinite entry reports a deadlock instead of
  re-entering the parked caller's monitor. A timed entry can expire without acquiring it.

## Non-Obvious Connections

### Threading ↔ GC Coordinator
`ThreadManager` holds a `Weak<GCCoordinator>` (set via `set_coordinator`). The coordinator uses the thread manager to:
- Know which threads exist
- Wait for managed threads to park and claim arenas lent by native callers
- Resume threads after collection

### Threading ↔ Static Initialization

`StaticStorageManager::init` claims a constructor under its initialization mutex. Same-thread
recursion and detected wait cycles follow the recursive-initialization policy; a single-threaded
build reports a deadlock if the other owner is the parked segment. An owned wait registration
removes its particular edge on completion, cancellation or unwind. The graph can hold multiple edges from one arena because a
finalizer or a suspended exception segment can have its own wait while another is parked. Cycle
checking and insertion are atomic under the graph lock.

`VmEffects::ensure_initialized` runs a claimed constructor through a capturing call. Its claim
publishes success or failure and wakes waiters; abandoning it publishes failure without running
managed code. Wait registrations are held by the activation and block outside mutations on the
executor wake endpoint. `Executor` releases them before a GC stop or collection so the resumed effect
probes and checks for a cycle again. Notifications make the waiter eligible to re-probe.
`VesContext::initialize_type_then` uses the same path. A committed
workflow (managed `newobj`, retained invocation, reflection call) hands its retained invocation to
the initializer activation, which enqueues it exactly once on success; on failure the invocation
is dropped before the capturing boundary exposes `TypeInitializationException`. No workflow
re-executes its instruction after an initializer.

### Threading ↔ Executor
Each `Executor` owns a `GCArena`: directly in ST and via a private owner-qualified TLS slot in MT. Thread creation (`threading/basic.rs`) spawns a new OS thread, which creates its own `Executor` and registers with the `ThreadManager`. Allocation identity remains the `ArenaId` used by the GC and existing pointer serialization; managed execution uses a logical owner key, and the guest-visible managed `Thread` ID is separate. In ST the finalizer segment has a distinct logical owner and rooted `Thread` from the parked caller, without changing arena ownership or pointer bytes.

`CallStack` owns the executor's `ArenaLocalState`, including the cached P/Invoke last-error scalar; `VesContext` borrows it directly, so no ThreadManager lookup or shared lock is involved. `SetLastError = true` is ignored. The `errno` that a native call leaves is kept for the next one, see [Native calls](#native-calls).

### SyncBlock ↔ Object Identity
Monitor locks are keyed by a lazily allocated sync block index stored in the object's `ObjectInner`. Sync blocks are therefore allocated on demand, and objects without a monitor carry only the zero index.

### Feature Flag Interactions
- `multithreading`: Full multi-threaded execution with per-thread arenas, monitor locking, and STW coordination across arenas.
- The stub threading module compiles out ALL threading overhead, including atomic operations in some cases.

## Canonical Lock Order (Multithreading)

The authoritative typed lock DAG is the `define_lock_order_dag!` invocation in
[`crates/dotnet-utils/src/sync/lock_order.rs`](../crates/dotnet-utils/src/sync/lock_order.rs).
The table below is its human-readable view of the observed runtime chains for
`feature = "multithreading"`; the source `roots` and `edges` declarations determine which
`AcquireAfter` implementations exist. Acquire locks only in the listed direction. Any reverse
acquisition is a lock-order bug.

`Unlocked` is a sentinel, not an acquirable lock. Of the concrete lock levels, only
`SyncBlockManager::next_index` is omitted from `roots`: its unqualified `.lock()` does not
compile and it must be acquired with `.lock_after()` while `SyncBlockManager::blocks` is held.
The other levels remain root-acquirable for legitimate top-level paths, so callers must not use
an unqualified acquisition merely because another guard happens to be in scope.

| Chain | Ordered locks | Observed call path(s) |
|-------|---------------|-----------------------|
| GC/STW top-level | `GCCoordinator::collection_lock` → `ThreadManager::gc_coordination` | `Executor::perform_full_gc` (`begin_collection` then `request_stop_the_world`) |
| STW bookkeeping | `ThreadManager::gc_coordination` → `ThreadManager::threads` | `ThreadManager::request_stop_the_world` (thread counts, warning dump) |
| Thread registry under collection | `GCCoordinator::collection_lock` → `ThreadManager::threads` | Thread-registry reads while a `CollectionSession` holds the collection lock |
| GC command routing | `GCCoordinator::collection_lock` → `GCCoordinator::arenas` → `ArenaHandle::current_command` | `CollectionSession::{send_command_to_all_and_wait,wait_on_other_arenas,enqueue_command_for_arena}` |
| GC cross-arena table | `GCCoordinator::collection_lock` → `GCCoordinator::cross_arena_refs` | `CollectionSession::collect_all_arenas` |
| Static init deadlock detection | `StaticStorage::init_mutex` → `StaticStorageManager::wait_graph` | `StaticStorageManager::init` (`InitState::Initializing` branch) |
| Monitor metadata allocation | `SyncBlockManager::blocks` → `SyncBlockManager::next_index` | `SyncBlockManager::create_sync_block` |
| Wait-object registry | `WaitObjects::objects` is a leaf lock (convention outside the typed DAG) | `WaitObjects::{create,get}`; released before any `WaitObject::state` is taken |
| Wait-object state | `WaitObject::state` nests only under other `WaitObject::state` locks, in ascending object address order (convention outside the typed DAG) | one lock for `WaitObject::{begin,signal}`, `Registration::poll` and registration drop; several at once only in the wait-all probe of `ObjectWait::poll` |
| Per-monitor ownership | `SyncBlock::state` is a leaf lock | `SyncBlock::{try_enter,enter,enter_with_timeout,exit}` and the wait methods |
| Byte transfers on exposed storage | object, static or descriptor guard (outside the typed DAG) → `TransferLock::mutex`, a leaf lock | `TransferPermit::acquire` in the `RawMemoryAccess` and `FieldStorage` leaves, for the byte transfer only |

### Forbidden Inversions

- For any path that needs both locks, acquire `GCCoordinator::collection_lock` before `ThreadManager::gc_coordination` (never the reverse).
- `ThreadManager::threads` must never be held while trying to acquire `ThreadManager::gc_coordination`.
- `GCCoordinator::arenas` or `ArenaHandle::current_command` must never be held while trying to acquire `GCCoordinator::collection_lock`.
- `ArenaHandle::current_command` must never be held while calling paths that take `GCCoordinator::arenas` (for example `get_arena` and `command_finished`).
- Worker completion takes the registry lock before the thread-static table lock; no table operation
  may acquire the registry lock while holding the table lock. (Convention outside the typed DAG:
  neither lock is a DAG level.)
- `StaticStorageManager::wait_graph` must never be held while acquiring `StaticStorage::init_mutex` (keep `wait_graph` updates short and non-blocking).
- A `StaticWaitRegistration` must retire its own wait-graph edge before a terminal return or a GC-stop retry; unrelated registrations on the same thread remain intact.
- `SyncBlockManager::next_index` must never be acquired before `SyncBlockManager::blocks`.
- Nothing is acquired and no safe point is polled while a `TransferGuard` is held. Debug builds
  check this with `assert_not_transferring` in `OrderedMutex`, `OrderedRwLock`, `ThreadSafeLock`,
  lease acquisition and `check_gc_safe_point`.
- `SyncBlock::state` must be dropped before any safe-point check (`is_gc_stop_requested` / `check_gc_safe_point`) to avoid blocking STW progress while waiting on monitor ownership.

The trait-level inversion rules above are guarded by negative compile-time `AcquireAfter`
assertions beside the DAG, including a separate assertion that
`SyncBlockManager::next_index` is not root-acquirable. The wait-registration cleanup and `SyncBlock::state` safe-point rules are sequencing/lifetime
invariants that are not expressible as trait edges; they remain enforced by the implementation
structure and code review.

## Subsystem Details

### GC Command Processing (`execute_gc_command_for_current_thread`)
During a STW pause, the coordinator issues commands (`Mark(MarkPhaseCommand::{All, Objects, Dependents, TraceDependents})` and `Sweep(SweepPhaseCommand::{ClearWeak, Finalize, ClearLongWeak, Sweep})`). Suspended threads briefly wake up to execute these commands locally via `execute_gc_command_for_current_thread` in `basic.rs`. In MT they access the optional Box through the private TLS slot without needing a global arena lock; if the Box is absent (including after extraction), the command performs no arena work. Once the local arena command completes, the thread goes back to the `AtSafePoint` suspended state. `CommandCompletionGuard<Armed>` wraps each command dispatch so panic paths still signal `command_finished`; normal paths call `disarm(self)` and then explicitly signal completion once.

### Cross-Arena References (`record_found_cross_arena_refs`)
In a multi-arena GC, objects in one thread's arena might reference objects in another. During a mark phase, when a thread discovers a reference pointing outside its own arena, it logs it. `record_found_cross_arena_refs` takes these accumulated references and registers them with the central `GCCoordinator` so they can be pushed to the owning arena's root set in a subsequent marking iteration.

Cross-arena discovery transports `CrossArenaRef`: the retained raw pointer and exact registration identity, not a reconstructed numeric address. Producers capture identity under a lease or carry the existing origin identity; harvest reacquires an exact lease. The owner checks its original identity and a live exact lease before installation, and publishes roots via `mutate_root`.

MT executor teardown (extraction, thread affinity, draining and deliberate leaks on incomplete cleanup) follows the [arena lifecycle contract](GC_AND_MEMORY_SAFETY.md#per-thread-arenas).

### Thread-Local Storage Patterns
- `THREAD_ARENA` (MT only): private `RefCell<Option<Slot>>`, where `Slot` holds an optional exact identity and optional `Box<GCArena>`. An initializing or extracted slot remains reserved until its owner drops; internal safepoint dispatch can borrow the Box but cannot replace or extract it.
- `MANAGED_THREAD_ID`: A thread-local `Cell<Option<ArenaId>>` in `dotnet_utils::sync`, cached via `get_current_thread_id()` for GC arena/owner lookup. It is not the guest-visible managed `Thread` ID; that ID is separate, and the ST finalizer segment has its own logical owner key without a new allocation arena.
- Managed `[ThreadStatic]` storage is keyed by type, generic arguments and logical owner. Only the
  owner may create a missing entry. Closure and removal share the table lock, and saved metadata
  for an exited owner fails rather than recreating storage. Pool and finalizer executors keep their
  storage while serving their work; ordinary statics are unaffected.

### Architecture Routing (`SharedGlobalState`)
The concrete `ThreadManager` (implementing `ThreadManagerOps`) is instantiated once and held as `Arc<ThreadManager>`. It is distributed throughout the VM by being embedded inside `SharedGlobalState` (the `thread_manager` field). Every `VesContext` has a reference to `SharedGlobalState`, granting all CIL instructions and BCL intrinsics access to threading and synchronization primitives.

### Utility Locks (`dotnet_utils::sync`)
The codebase uses a conditional aliasing pattern in `dotnet-utils/src/sync.rs` to abstract locking:
- **With `multithreading`**: Aliases point to `parking_lot::Mutex` and `parking_lot::RwLock`.
- **Without `multithreading`**: Aliases point to `compat::Mutex` and `compat::RwLock`, which are lightweight wrappers around `std::cell::RefCell` (bypassing OS locking overhead entirely). These wrappers intentionally do not implement `Sync`.
  In this configuration, `SharedGlobalState` is deliberately `!Send` and executor-confined. The
  integration-test timeout waiter receives only an `AbortSignal`, whose private state is an
  `Arc<AtomicBool>`; it cannot access the VM state or compat locks.
*(Note: `ThreadSafeLock` lives in `dotnet-utils/src/gc/thread_safe_lock.rs` as a GC-specific lock wrapper that switches between `parking_lot::RwLock` (multi-threaded) and `gc_arena::RefLock` (single-threaded). The general-purpose `Mutex`/`RwLock` aliases in `dotnet-utils/src/sync.rs` are separate.)*

## Asynchronous Exceptions (Thread.Abort and Thread.Interrupt)

### Thread.Abort

Following the direction of modern .NET (.NET 5+ and .NET Core), `dotnet-rs` **does not support** `Thread.Abort`. 

- **Rationale**: `Thread.Abort` is inherently unsafe as it injects a `ThreadAbortException` at arbitrary execution points (asynchronous exceptions per ECMA-335 §I.12.4.2.3). This can interrupt static constructors, leave shared state in an inconsistent manner, or fail to release unmanaged resources.
- **Compliance**: While ECMA-335 §I.12.4.2.3 describes the mechanism for asynchronous exceptions, it does not mandate that a CLI implementation must provide a public `Thread.Abort` API.
- **Behavior**: The VM has no `Thread.Abort` intrinsic and no guard for it. A call reaches whatever the loaded CoreLib or support assembly provides; the VM does not itself throw `PlatformNotSupportedException` as modern .NET does.

### Thread.Interrupt

`Thread.Interrupt` ends the target's current guest wait, or its next one, with `ThreadInterruptedException`. It never interrupts running code.

- Each managed thread has a `ThreadControl` (`crates/dotnet-vm/src/threading/control.rs`): whether an interrupt is pending, whether the thread is in a guest wait, and the endpoint that wakes it. `Thread.ThreadState` reports `WaitSleepJoin` from the same flag.
- Guest waits are `Thread.Sleep`, `Thread.Join`, waits on events and other wait handles, contended `Monitor.Enter`, and `Monitor.Wait`. A pending interrupt ends a wait even if the wait could have completed at once. Two exceptions: `Monitor.Enter` on a free monitor does not wait, and a `Monitor.Wait` that was already pulsed completes and leaves the interrupt pending. An interrupted `Monitor.Wait` acquires the monitor again before it throws.
- Waits the guest did not ask for are not interruptible: `LowLevelLock`, type initialization by another thread, finalizers and stop-the-world.

## Upstream Crate Contributor Notes

### `dashmap`: Deadlock Caveats (`len` / `iter_mut` / shard references)

**Source reference:** `DashMap::len`, `DashMap::iter_mut` and the `Ref`/`RefMut` guards.

`DashMap` shards its data across a fixed set of `RwLock`-protected buckets. Several operations lock **all** shards simultaneously, which interacts dangerously with live shard references:

#### Self-deadlock rules
- **`DashMap::len()`** acquires a read lock on every shard in order to sum their lengths. If the calling thread already holds **any** shard reference on the same map (from `get()`, `get_mut()`, `entry()`, or a live iterator), calling `len()` will deadlock.
- **`DashMap::iter_mut()`** holds write locks on all shards for the duration of the iterator. No concurrent read or write to the map can proceed while the iterator is live. Do not hold an `iter_mut()` iterator across an `await` point or across a scope that calls back into the same map.
- **Shard reference lifetimes**: `Ref<'_, K, V>` and `RefMut<'_, K, V>` guards returned by `get()`/`get_mut()` hold a shard read/write lock. Always drop these guards before calling any full-map-locking method on the same `DashMap`.

#### Usage rules in this codebase
- `DashMap` backs the reflection tables, the global caches, the assembly loader's caches and the static pointer registry. Accesses use `get` / `insert` / `entry` and release the guard before any subsequent operation on the same map.
- **Never call `len()` while holding a `Ref` or `RefMut` from the same map.** If a count is needed for metrics or logging inside a code path that already holds a shard guard, capture the count before entering the guarded scope or use a separate `AtomicUsize` counter.
- When iterating with `iter()` or `iter_mut()`, complete the iteration and drop the iterator before calling `insert`, `remove`, `get`, or `len` on the same map.

---

### `crossbeam-channel`: Bounded vs Unbounded Behavior

**Source reference:** `crossbeam-channel 0.5.15`, `bounded`, `unbounded`, `Sender::try_send` and `select!`.

`crossbeam-channel` offers two channel flavors with fundamentally different backpressure properties:

#### Unbounded channels (`unbounded()`)
- The sender **never blocks** and the channel grows without limit.
- Risk: a producer that outpaces the consumer will cause unbounded heap growth, eventually leading to OOM.
- **Do not introduce new unbounded channels** in hot VM paths (execution dispatch, GC, or tracing) without an explicit justification and a documented drop/trim policy.

#### Bounded channels (`bounded(n)`)
- The sender blocks on `send()` when the channel is at capacity, providing natural backpressure.
- `try_send()` returns `Err(TrySendError::Full(_))` immediately when full; the caller is responsible for the drop/retry policy.
- `try_recv()` returns `Err(TryRecvError::Empty)` immediately when the channel is empty.

#### Current usage in this codebase
- The tracer (`crates/dotnet-tracer/src/lib.rs`) uses a **bounded** channel with `TRACER_CHANNEL_CAPACITY = 8_192` and `try_send` on the hot path. Events dropped due to a full channel are counted in `dropped_by_backpressure` (`AtomicU64`) and reported by the flusher. An explicit flush waits for queued entries and reports pending drops; concurrent emitters can still produce events or drops after the flush barrier. Reports are visible when the `tracer` warning target is enabled.
- Any new diagnostic or inter-thread channel must use `bounded` with an explicit capacity and a documented policy for `TrySendError::Full` (drop-newest, drop-oldest, or block).
- **Never use `send()` (blocking) on a channel from the VM execution thread** — this stalls managed code execution and can interact with the STW safe-point protocol, potentially causing a deadlock if the receiver thread is itself waiting at a safe point.
- **`select!` with multiple bounded channels**: if all branches are full and no receiver is draining, the `select!` macro will block indefinitely. Prefer `try_send`/`try_recv` variants (`select!` with `default`) in hot paths.

---

### `parking_lot`: Condvar One-Mutex Rule and Fairness

**Source reference:** `parking_lot` (current pinned version), `Condvar` docs.

#### One-mutex rule (enforced at runtime)
`parking_lot::Condvar::wait(&self, guard: MutexGuard<'_, T>)` records the address of the mutex that issued the guard on the first `wait` call. **Every subsequent `wait` on the same `Condvar` must supply a guard from that exact same mutex.** Violating this rule causes an unconditional panic at runtime:

```
attempted to use a condition variable with two mutexes
```

Rules in this codebase:
- Each `Condvar` must be declared alongside its paired `Mutex` as a logical unit (e.g., in the same struct or adjacent `static`/field slots).
- **Never pass a guard from mutex A to a `Condvar` that was previously used with mutex B**, even if the types are identical. For example, `ThreadManager::all_threads_stopped` (`crates/dotnet-vm/src/threading/basic.rs`) is always waited on with the `ThreadManager::gc_coordination` guard.
- When refactoring: if a `Condvar` is moved to a new mutex, also reset (replace) the `Condvar` itself.

#### Fairness and notification semantics
`parking_lot::Mutex` parks contended waiters in a queue but is **not fair**: a thread that releases and immediately re-acquires can barge ahead of a woken waiter. Version 0.12 forced an occasional fair handoff (eventual fairness); 0.13 removed it and defers waking parked threads until after unlock. Do not rely on a waiting thread making progress while another thread loops on the same lock. Code that must hand a lock to a waiter needs an explicit `MutexGuard::unlock_fair` or `MutexGuard::bump`.
- `Condvar::notify_one()` wakes the **longest-waiting** thread in the wait set, not an arbitrary one.
- `Condvar::notify_all()` wakes **all** waiting threads; each then races to re-acquire the paired mutex. Use this for broadcast scenarios (e.g., resuming all threads after a STW pause via `resume_threads()`).
- `parking_lot` mutexes do **not** support lock poisoning (unlike `std::sync::Mutex`). A thread that panics while holding a `parking_lot` mutex simply drops the guard normally; the mutex is released without poisoning. This is intentional — it matches the codebase's use of RAII cleanup guards and means `lock()` always returns a `MutexGuard` directly (no `LockResult` unwrapping needed).

#### Deadlock detection
`parking_lot` does **not** detect deadlocks by default. For debugging suspected deadlock scenarios, enable the `deadlock_detection` cargo feature of `parking_lot` locally and call `parking_lot::deadlock::check_deadlock()` from a background thread. Do not enable `deadlock_detection` in production or CI builds — it adds per-lock overhead.
