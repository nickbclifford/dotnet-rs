# Plans

The project goal is a maintainable ECMA-335 runtime whose supported behavior and safety
boundaries are understandable. Prefer one working runtime path over more infrastructure,
audits or documents.

## Queue

Newest first. Each plan's own `Status:` line is the only record of its status.

| ID | Plan | Note |
|---|---|---|
| 44 | [Native calls that do not return](44-native-call-threads.md) | Complete; native calls run outside the arena mutation and without object locks, a collection uses the arena of a thread that is in one, exit abandons such a thread, the main thread included, and string literals and reflection objects come from a thread that never makes one. A finalizer in a P/Invoke still stops exit, as on `dotnet`. The cheapest call takes 1,632 instructions (24%) more, and `EfInMemory` 3% to 5% more time ([measurements](evidence/44-native-call-threads.md#slice-6)) |
| 43 | [Deferred activation of runtime-async methods](43-deferred-activation.md) | Complete; a call that needs a task runs the body in a frame of its own and creates an activation only if it suspends. A synchronous call costs 45% to 61% fewer instructions and takes 42% to 55% less time, and programs over text, files, XML and archives take 3% to 13% less ([measurements](evidence/43-deferred-activation.md#slice-3)) |
| 42 | [Direct async-to-async calls](42-direct-async-calls.md) | Complete; `ValueTask<T>` results without a task; support frames hidden from stack traces; a callee that is awaited at once, with or without `ConfigureAwait`, runs as an ordinary callee, and suspends and resumes together with its callers ([measurements](evidence/42-direct-async-calls.md)). Deferred activation is [plan 43](43-deferred-activation.md) |
| 41 | [Arrays with rank and lower bounds](41-array-shapes.md) | Complete; array objects record a vector or general shape, casts and store checks respect rank, the VES-supplied `Get`, `Set`, `Address` and constructors run, the `System.Array` and `Buffer` members work for any rank, `Array.CreateInstance` creates every shape, and reflection reports and invokes the array-type members |
| 40 | [Execute runtime-async methods](40-runtime-async.md) | Complete; suspend and resume interpreter frames for impl flag 0x2000, with `AsyncHelpers` replaced at its public surface; the cost of a call that needs a task is the subject of [plan 43](43-deferred-activation.md); [observations](evidence/40-runtime-async.md) |
| 39 | [Reflection objects shaped like the runtimes' own](39-reflection-object-model.md) | Complete; reflection overrides, events, attributes, method bodies and string members |
| 38 | [Check the intrinsic registry against the class library](38-intrinsic-registry-boundary.md) | Complete; boundary audits, .NET 11 metadata in CI, and Enum formatting/parsing seam with an accepted direct `ToString()` handler; from the [boundary survey](evidence/bcl-boundary-survey.md) |
| 37 | [Compact benchmark and profiling artifacts](37-compact-artifacts.md) | Complete; streamed and compressed perf post-processing, run directories packed by rule with an integrity manifest; build-tree options left to the maintainer |
| 36 | [VM-semantic profiler](36-vm-profiler.md) | Complete; guest stacks with sampled Rust frames in a separate profiler lane, exported to Firefox Profiler by `dnprof`; [closeout review](evidence/36-closeout-review.md) ranks optimization leads |
| 35 | [Reduce runtime bookkeeping through ownership](35-runtime-bookkeeping.md) | Explicit invocation ownership, a single effect request handoff, and typed park transitions |
| 34 | [Optimize VM operation execution](34-vm-operation-performance.md) | Complete without runtime changes; [post-33 baseline and admission evidence](evidence/34-vm-operation-performance.md) |
| 33 | [Unify async wait registration and notification](33-async-wait-notification.md) | Complete; [maintainer accepted the unresolved one-core contention slowdown](evidence/33-scheduling-exit.md#maintainer-disposition) |
| 32 | [Separate engine execution from scheduling](32-engine-scheduling-boundary.md) | Explicit engine outcomes, segment eligibility and owned park tickets |
| 31 | [Move suspending VM workflows into async operations](31-async-vm-workflows.md) | Complete; construction, synchronized entry, canonical resolution and reflection; [exit evidence](evidence/31-exit.md) |
| 30 | [Unify invocation, return destinations and the call trampoline](30-unified-invocation.md) | Common call ownership and completion protocol; [final matrix and performance evidence](evidence/30-step20-final-performance.md) |
| 29 | [VM operation capability and lifecycle](29-vm-operation-foundation.md) | Whole-operation static field proof and scoped internal VM access |
| 28b | [Act on the re-trace findings](28b-trace-remediation.md) | Complete. Eight findings dispositioned, combined validation verified, and [baselines archived](evidence/28b-remediation.md#closure-artifact-index). |
| 28a | [Re-trace every benchmark suite and record findings](28a-trace-capture.md) | Complete; captured/dispositioned suite, rewrote findings and populated 28b |
| 27b | [Consolidate tests around intended contracts](27b-test-consolidation.md) | Complete; audit findings resolved with behavior and safety coverage preserved |
| 27a | [Audit test contracts and evidence](27a-test-audit.md) | Complete; every test family inspected, findings in the [ledger](27-test-audit-ledger.md) |
| 26 | [Thread lifecycle reclamation, single-threaded finalizer identity and the multicast fallback](26-thread-lifecycle-and-multicast-fallback.md) | Complete; empty worker arenas released, ST finalizer identity, multicast without a fallback |
| 25 | [Implement `DynamicMethod`](25-dynamicmethod-implementation.md) | Complete except eviction of unreachable dynamic methods (see Not yet planned) |
| 24 | [Investigate Reflection.Emit and `DynamicMethod`](24-reflection-emit-investigation.md) | Complete; `DynamicMethod` via a synthetic module, no `TypeBuilder`; the access violation is fixed |
| 23 | [Runtime behavior gaps: static field reflection, Math FCalls, Array.Fill, Span.CopyTo, signed byref offsets and generic arity](23-runtime-behavior-gaps.md) | Complete; differential fixtures match `dotnet` |
| 22 | [String interning](22-string-interning.md) | Complete; literal, empty and explicit interning identity across threads |
| 21 | [Correctness backlog: byte-read bounds, pointer slots, feature forwarding, thread IDs and the timer flake](21-correctness-backlog.md) | Complete; timer flake not reproduced, diagnostics improved |
| 20 | [Shared GC handles and a dedicated finalizer thread](20-gc-handles-and-finalizer-thread.md) | Complete; shared handle table, cross-arena resurrection and the dedicated finalizer thread |
| 19 | [Reflection invocation matches the CLR](19-reflection-invoke-clr-parity.md) | Complete; wrapping, byref returns, success-only copy-back and ambiguity match the CLR |
| 18 | [Managed API gaps against the CLR](18-managed-api-clr-gaps.md) | Complete; Newtonsoft and EF host rungs match `dotnet` |
| 17 | [Inspection-driven code quality refactor](17-inspection-quality-refactor.md) | Complete; shared semantic contracts replace the inspected duplication |
| 16 | [Retire legacy continuations and move suspending intrinsics to effects](16-retire-legacy-continuations.md) | Complete; suspending intrinsics use effects |
| 15 | [CoreLib `Task` and the thread pool](15-corelib-task-and-thread-pool.md) | Complete; CoreLib tasks and resources, capped pool workers, unnamed events and managed timers |
| 14 | [Canonical reflection objects across threads](14-canonical-reflection-objects.md) | Complete; shared canonical type, member and assembly objects |
| 13 | [Async intrinsic API: the body is the implementation](13-async-intrinsic-api.md) | Complete; body-only registration, inline dispatch at IL call sites, optional fallbacks |
| 12 | [Managed threading intrinsics](12-managed-threading-intrinsics.md) | Complete; managed threads and monitor condition waits |
| 11 | [Exception control flow: handlers inside handlers, unhandled worker exceptions](11-exception-control-flow.md) | Complete; nested handlers, fatal worker exceptions, filter exception boundary |
| 10 | [Async effects hardening](10-async-effects-hardening.md) | Complete; effect control and static initialization are explicit state machines |
| 09 | [Retain arenas after managed thread exit](09-retired-arena-lifetime.md) | Complete; retained-arena lifecycle contract |
| 08 | [Async/await VM effects](08-async-effects.md) | Complete; native effects for suspending intrinsics |
| 07 | [Nested filters keep earlier suspended frames](07-nested-filter-suspension.md) | Complete; nested filter segments preserve suspended frames |
| 06 | [Cross-arena collection fixture through production decoding](06-cross-arena-collection-fixture.md) | Complete; fixtures use production storage decoding |
| 05 | [Safe APIs whose soundness rests on unchecked caller premises](05-safe-api-premises.md) | Complete; typed field and memory-operation premises enforced |
| 04 | [Native continuations: Substring proof](04-native-continuations.md) | Complete; superseded by plan 08, measured large-call cost accepted |
| 03 | [Repair enum and named scalar frame homes](03-frame-home-enum-representation.md) | Complete; enum and named-scalar homes keep scalar semantics |
| 02 | [Stable homes for addressable locals and arguments](02-stable-frame-homes.md) | Complete; measured primitive cost accepted |
| 01 | [Executor teardown ownership](01-executor-teardown-ownership.md) | Complete; pointer to the contract |

Plan IDs normally follow dependency order. Never reuse an ID; a repair or prerequisite found
while executing a plan gets the next free ID, even when it must precede that plan.

Plans 29–34 follow the async runtime review (`docs/async-runtime-review.html`, deleted after plans 29–35 completed; last present at commit `5ff1f750`). Plans 29–31 make
futures useful for implementing VM workflows; plans 32–33 make the driver and scheduler consume
those operations through explicit execution and wait boundaries. Each plan must leave its new
production path enabled and independently validated before the next begins. Plan 34 is conditional
on evidence of an actionable remaining cost: it does not defer correctness or fast-path regression
gates from the five core plans. The interpreter remains synchronous and batched; the series does
not change guest threading or exception semantics or relax GC root and scoped-access invariants.

## Not yet planned

Known problems without a plan. Write a plan for one only when it is chosen as the next work.
Evidence and IDs (p01…, R01…) are defined in the
[pointer-provenance inventory](../pointer-provenance/INVENTORY.md).

- **Named and abandoned mutexes:** `System.Threading.Mutex` is a support-library type over a
  VM wait object (`crates/dotnet-assemblies/src/support/Mutex.cs`,
  `crates/dotnet-vm/src/threading/wait_objects.rs`). A non-empty name throws
  `PlatformNotSupportedException`, where the CLR implements named mutexes on every platform, and
  `OpenExisting`/`TryOpenExisting` throw the same. A thread that exits while owning a mutex
  leaves it owned: the CLR releases it and the next acquirer gets `AbandonedMutexException`
  (wait status 128 + index). The named `EventWaitHandle` constructors are still unhooked.
- **Invariant globalization only:** the VM sets `System.Globalization.Invariant`
  (`crates/dotnet-vm/src/state.rs`), so `CultureInfo.CurrentCulture` is the invariant culture
  whatever `LANG` says and culture-sensitive formatting matches `dotnet` only when it runs with
  `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1`. Culture data would need ICU, which CoreLib reaches
  through `libSystem.Globalization.Native`.
- **Natives reachable from public CoreLib methods without a handler:** the
  [QCall reachability audit](evidence/qcall-reachability-audit.md) lists every cluster by owner
  type with the public member to hook. The wait-handle, mutex, semaphore, named-mutex,
  `StackTrace`, `DependentHandle`, `Exception.TargetSite`, `Array` and `Environment` variable and exit
  clusters are closed, and so are the public `Thread` members. The rest are open; of those, the
  audit ranks the public `GC` methods first by likely user impact.
  `reachable_natives_are_known`
  (`crates/dotnet-vm/src/intrinsics/metadata/tests/native_reachability.rs`) holds the current
  table and fails on a new cluster.
- **Unicode whitespace path:** the amplified `string` fixture shows a 39.30% disjoint
  conversion/whitespace self union, not demonstrated general-workload reach. Design a
  semantics-preserving UTF-16/Unicode path with representative cases and async/safepoint coverage;
  do not remove correctness checks. [Evidence](../TRACING_FINDINGS.md#5-unicode-whitespace-open).
- **Cold metadata/first-use optimization:** identify a concrete loader mechanism and design warm first-use, startup and RSS tradeoffs before proposing
  an optimization; retain support validation. [Cold evidence](../TRACING_FINDINGS.md#5-cold-metadata-and-first-use).
- **Warm-resource instrumentation:** the primed-VM runner emits no allocation/cache snapshot;
  missing counters are not zero. Design metrics with reused-VM scope rather than assuming ordinary
  runner semantics. [Issue](../TRACING_FINDINGS.md#warm-resource-instrumentation-gap).
- **Metadata failures hidden by boolean classification and reflection probes**
  ([27b library scope](27-audit/cleanup-libraries.md), [reflection scope](27-audit/cleanup-cli.md)):
  concrete comparison and assignability propagate resolution errors, while existing bool
  classifiers (`is_class`, `is_interface`, `is_nullable`, `has_default_constructor`, and the
  compatibility `is_value_type`) can reduce lookup failures to a classifier result. Generic
  special-constraint validation still uses those legacy classifiers. Reflection also retains
  optional nullable/primitive probes and constructor-candidate shape handling that can discard
  lookup errors. Audit those query contracts and carry genuine metadata failures to the typed
  VM-error boundary without confusing an ordinary negative query result with failed resolution.
- **Eviction of unreachable `DynamicMethod`s:** compiled dynamic methods and their metadata
  arenas are reclaimed only when their `AssemblyLoader` drops. Safe eviction needs GC-visible owners for delegates, `ParameterInfo`
  and `ldftn` function pointers (today a bare method index), cross-arena marking for the shared
  reflection table, pruning of loader registries and descriptor caches, and a fix for
  `ResolutionS::definition`'s `'static` metadata references. See
  [plan 25's eviction analysis](25-dynamicmethod-implementation.md#eviction-analysis).
- **`DynamicMethod` limits:** managed vararg calls throw `InvalidProgramException` (as the Linux
  CLR does; other platforms untested), and `owner`/`skipVisibility` are not enforced because the
  VM enforces no general member visibility. See
  [plan 25](25-dynamicmethod-implementation.md#limits-and-out-of-scope).
- **SQLite connection-string keywords:** `new SqliteConnection("Data Source=:memory:")` throws
  `ArgumentException: Connection string keyword 'data source' is not supported` on the VM
  (`SqliteConnectionStringBuilder.GetIndex`); `dotnet` accepts it. This is the first wall for an EF Core
  SQLite rung and is not an Emit failure
  ([evidence](evidence/24-demand-survey.txt), probe 4; unconfirmed since).
- **Reflection member identity:** a property accessor is not the same object `GetMethod`
  returns for that method, and the CLR's `ReflectedType` behavior (distinct `MethodInfo`s for one
  method reached through different types) is not modeled
  ([plan 14](14-canonical-reflection-objects.md#remaining-limit)). A user-defined type named
  `System.String` is also normalized to CoreLib's string type; this predates plan 39's string-member
  lookup changes.
- **`RuntimeHelpers.Box`:** the public `RuntimeHelpers.Box(ref byte, RuntimeTypeHandle)` reaches
  `RuntimeType`'s native box cache. The non-generic `Enum.Parse`/`TryParse`/`ToObject` overloads
  avoid it through the `Enum.InternalBoxEnum` intercept. `Type` enum-reflection overrides are
  covered by [plan 39](39-reflection-object-model.md).
- **Array gaps left by the December correctness batch:**
  - `ldelema` does not perform the covariance check of ECMA-335 III.4.9 (`stelem` does).
  - `ldftn`, `ldvirtftn` and `ldtoken` of an array accessor stop with a "not implemented" error; the
    CLR accepts them. `call` of an array constructor does too, where the CLR throws
    `InvalidProgramException`.
  - `newarr` with more than 0x40000000 elements stops the VM with "Massive allocation"; the CLR
    allocates the array or throws `OutOfMemoryException`. General arrays and `Array.CreateInstance`
    always throw at that size.
  - `Type.MakeArrayType` accepts `void`, byref and byref-like element types, where the CLR throws
    `TypeLoadException`. Rank 33 and above throws `IndexOutOfRangeException` instead of
    `TypeLoadException`.
  - `Type.MakePointerType` throws `NotSupportedException`.
  - `typeof(void*)` prints as `System.IntPtr`, and an array of function pointers reports
    `System.Object[]` as its type.
  - `InvalidCastException` messages from casts and `Array.Copy` do not name the two types, as the
    CLR's do.
  - `Buffer.BlockCopy` leaves `ActualValue` null in the `ArgumentOutOfRangeException` for a negative
    offset or count, so its message lacks the "Actual value was" line.
  - An array of references does not implement the invariant generic interfaces of its element's base
    types: `new string[1] is IList<object>` is false, and the CLR says true.
  - `Address` invoked through reflection returns the element for every index. The CLR calls it without
    its type argument, so the element at index 0 fails with `IndexOutOfRangeException` or
    `ArrayTypeMismatchException`. A delegate to `Address` works on the CLR and throws
    `NotSupportedException` on the VM.
  - `RuntimeMethodHandle.GetFunctionPointer` of an array member throws `NotSupportedException`. A
    delegate to `Get` or `Set` has a support-library method as its `Method`.
- **Reflection gaps found by plan 41:** none is specific to arrays.
  - Comparing `RuntimeMethodHandle`s with `==` throws `InvalidCastException` on .NET 10 and
    `AccessViolationException` on .NET 11, and `RuntimeMethodHandle.Value` is 0.
    `MethodBase.GetMethodFromHandle(handle)` returns the exact method for code shared between
    reference types; the CLR returns the shared one.
  - `ConstructorInvoker.Create` and `MethodInvoker.Create` reject the VM's reflection objects.
  - A delegate with an open receiver, such as `typeof(Animal).GetMethod("Name")` as a
    `Func<Animal, string>`, calls the method it was created from and ignores overrides; the CLR calls
    the receiver's override. Found by plan 42.
  - `Delegate.CreateDelegate(Type, object, string)` and `(Type, Type, string)` stop the VM with
    "m_handle is not modeled".
  - `Type.DeclaringType` of a nested type is null, so `IsNested` is false.
  - Type and method parameters report no constraints: `GetGenericParameterConstraints` throws
    `InvalidOperationException`, and `GetMethods` lists only `Object`'s members.
  - A BCL type that the support library replaces lists the replacement's members and prints
    its name: `typeof(Array)` is `DotnetRs.Array` and lacks `Array.Find`.
  - `GetMethods` returns a type's methods before its property accessors; the CLR uses metadata order.
  - `Type.GetProperty(name)` returns the first of several indexers, where the CLR throws
    `AmbiguousMatchException`.
  - The binder passed to `MethodBase.Invoke` is ignored.
  - `typeof(int).MakeByRefType().BaseType` and other queries on a byref type panic: they look for
    `System.ByReference`1`, which .NET 10 does not have.
  - Invoking a constructor of `List<>` names the type `List`1` in the exception, without `[T]`.
- **String storage interning:** `CLRString::new` (`crates/dotnet-value/src/string.rs`) looks every
  new string up in a content-keyed table, process-wide and behind one mutex in multithreaded
  builds, and shares the buffer on a hit. `String.FastAllocateString` and `new string(char, int)`
  opt out because their results are filled through pinned pointers; a program that writes
  through `fixed` into any other string still writes to every string sharing that buffer. The
  table's cost and benefit are unmeasured.
- **Pointer `string` constructors:** `new string(char*, int, int)` binds to the
  `String::.ctor(char[], int, int)` intrinsic and fails with a type mismatch, and
  `new string(sbyte*, int, int, Encoding)` has no implementation.
- **Case-insensitive `Type.GetType`:** `Type.GetType(name, throwOnError, ignoreCase: true)` and
  `Assembly.GetType` with `ignoreCase` throw `NotSupportedException`.
- **`ExceptionDispatchInfo.Throw` loses the captured stack trace string:** the rethrown
  exception's `StackTrace` property starts at the rethrow site. `new StackTrace(exception)` has
  the captured frames; the property reads a string the VM formats separately, with instruction
  indices instead of source lines, down to the thread's first frame instead of the catching one.
- **Stack trace frames the CLR has and the VM does not:** a method the VM implements in Rust
  has no frame when it throws, so `ArgumentNullException.ThrowIfNull(null)` reports its caller as
  `TargetSite`. `StackFrame.GetNativeOffset()` returns `OFFSET_UNKNOWN`: there is no native code.
- **Stack traces of a running async method:** `new StackTrace()` inside a runtime-async method that was
  suspended and resumed shows CoreLib's `AsyncStateMachineBox` and `ExecutionContext.RunInternal` frames, where CoreCLR
  shows only the program's methods. Before the first suspension the two agree. `StackTrace.FrameCount` of an exception counts such frames too. The trace
  of an exception that faulted a task after a suspension lacks CoreCLR's last line,
  `AsyncHelpers.RuntimeAsyncTask`1.DispatchContinuations()`
  ([evidence](evidence/42-direct-async-calls.md#stack-traces)).
- **Thrown objects that are not exceptions:** CoreCLR wraps an object that does not derive from `Exception` in a
  `RuntimeWrappedException`, which `catch (Exception)` catches and which faults the task of a runtime-async method. The
  VM throws the object itself, so only `catch (object)` or a bare `catch` sees it, and it passes a runtime-async method
  into the caller. If the object is a `string`, the VM panics in `ObjectRef::as_object` ("called ObjectRef::as_object
  on non-object heap reference: variant=Str"). C# can throw such an object with `throw Unsafe.As<Exception>(o)`
  ([evidence](evidence/43-deferred-activation.md#defects-reproduced)).
- **`HResult` of exceptions the VM creates:** it is 0 for an exception that the VM raises by name: `1 / zero`, a null
  dereference, an index out of range, a failed cast, an overflow in `checked`, `new int[-1]`, and the
  `InvalidProgramException` and `TypeLoadException` of a rejected runtime-async body. `dotnet` gives each a nonzero
  value, such as `0x80020012` for the division. An exception that a program creates with `new` has the right value
  ([evidence](evidence/43-deferred-activation.md#defects-reproduced)).
- **A filter that runs while a `finally` is running, and leaves a protected block itself:** in `try { … } finally { try {
  Boom(1); } catch (Exception) when (F()) { } }`, where `F` contains `try { return true; } finally { }` or a `catch`
  that handles something, the VM stops with "EndFilter called but not in Filtering mode", status 1. `dotnet` runs it. The
  same happens when the filter is in a method that the `finally` calls, and when `Boom` is called by a `finally` below the
  filter's method; there some programs panic with "executing handler must contain its frame instruction pointer".
  `resume_handler_unwind` (`crates/dotnet-vm/src/stack/context_ops.rs`), which ends the `leave` or `catch` inside `F`,
  resumes the suspended unwind of the outer `finally`, although the filter between them is still running. In an
  experiment, not resuming an unwind of the filter's frame or one below it while the filter is active made 28 small
  programs match `dotnet`. The unwinds of frames that the filter suspended were not examined.
- **A failed type initializer under `MethodInfo.Invoke` with `DoNotWrapExceptions`:** when the call is inside
  `try { … } finally { … }` of the calling method, the VM stops with "native caller changed", status 1, and the `finally`
  does not run. `dotnet` runs it, and the caller catches the `TypeInitializationException`. Without the flag both agree. The
  `Invoke` activation is probably still on its frame when the handler starts: `unwind` retires a frame's activations
  only on reaching the target or removing a frame.
- **Cost of a faulted task:** `Task.FromException` of a new exception takes 1.4 million instructions more than the
  exception alone, on .NET 10 and 11, and reading `Task.Exception` another 0.8 million. It is what a runtime-async
  method that throws, or `catch` with `Task.FromException`, mostly costs. The throw is not: throwing one frame up and
  catching adds 32,000 instructions, about 2.5 µs against 0.8 to 1.0 µs on `dotnet`, plus about 3,800 a frame. In a profile of
  unobserved tasks, 37% of the CPU time is the finalizer of `TaskExceptionHolder`, and most of that is
  `ResourceManager` looking up the text of its exception (30%)
  ([evidence](evidence/43-deferred-activation.md#what-a-throw-costs)).
- **`AppDomain.UnhandledException` is not raised:** the VM reports an unhandled exception and ends the process with
  status 1 without calling the handlers. The CLR calls them first and then aborts (status 134)
  ([evidence](evidence/43-deferred-activation.md#defects-reproduced)).
- **`Task t = M(); await t;` where the runtime-async `M` returns `Task<int>`:** CoreCLR 11.0.1 throws
  `InvalidProgramException` and the VM runs it. This is deliberate: the C# is valid, and the failure looks
  like a CoreCLR defect ([plan 42](42-direct-async-calls.md#decisions-for-the-maintainer), decision 4).
  The same holds for `await t.ConfigureAwait(false)`.
- **Awaited delegate calls that CoreCLR and the VM run differently:** a runtime-async callee either runs
  directly or gets a task. The choice shows in a caller's `catch when` filter, which runs before the `finally`
  blocks of a direct callee that did not suspend and sees its `AsyncLocal` values. `await f()`, where `f` is a
  function pointer or a delegate with one target, runs the target directly on the VM; CoreCLR 11.0.1 gives it
  a task. With `ConfigureAwait` both give it one. Kept deliberately
  ([plan 42](42-direct-async-calls.md#decisions-for-the-maintainer), decision 5;
  [evidence](evidence/42-direct-async-calls.md#differences-from-dotnet-that-remain)).
- **`ValueTask` local after `ConfigureAwait`:** in `var v = M(); await v.ConfigureAwait(false);` CoreCLR
  11.0.1 never writes `v`, even if `M` is a named method that is not runtime-async, so `v.Result` is then 0.
  The VM leaves `v` alone only if `M` is runtime-async. The documentation forbids reading a `ValueTask`
  twice. Accepted ([plan 42](42-direct-async-calls.md#decisions-for-the-maintainer), decision 7).
- **Reflection members on the way to a stack trace:** `MemberInfo.MetadataToken` throws
  `InvalidOperationException` and `Assembly.Location` fails with `DllNotFoundException` for `QCall`.
- **`AppDomain.ProcessExit` when `Main` returns:** the event is raised by `Environment.Exit`
  only. The CLR raises it at the end of every normal run.
- **`Environment.FailFast` does nothing:** the hook
  (`crates/dotnet-intrinsics-core/src/math.rs`) returns to the caller. The CLR aborts the process
  (status 134).
- **`Thread.Interrupt` during `Join` on .NET 11:** the VM interrupts `Join` on every version, as
  .NET 10 does. On .NET 11.0.1 `Join` ignores the interrupt and completes.
- **`ArgumentNullException.ThrowIfNull` drops the parameter name:** the intrinsic throws with the
  message `Value cannot be null.`, without `(Parameter 'name')`.
- **Dead support comparers:** `EqualityComparer<T>.Default` and `Comparer<T>.Default` now run
  CoreLib's `ComparerHelpers`, so `DotnetRs.Comparers`, its `EnumEqualityComparer<T>.Equals`
  intrinsic and the three `WellKnown::SupportComparers*` handles are unreferenced. Removing the
  handles renumbers the support-slot ABI that `wkt.rs` pins.
- **Cast cost:** a cached `castclass`/`isinst` still normalises both types and probes two caches
  (about 5,000 instructions in a release build). `stelem` avoids it with a per-thread memo in
  `instructions/objects/arrays.rs`; the casts themselves have no such front.
- **Userland breadth is untracked:** the only real-application rungs are the Newtonsoft
  roundtrip (`crates/dotnet-cli/tests/host_projects/newtonsoft_roundtrip`) and the EF Core
  InMemory smoke test
  (`crates/dotnet-benchmarks/fixtures/ef_inmemory`). No list of gaps beyond those exists; the
  former EF gap backlog and userland roadmap were deleted. Pick the next application rung
  (for example EF Core SQLite, which [COMPATIBILITY.md](../COMPATIBILITY.md) lists as
  unvalidated) and record its failures here before planning fixes.
- **Positive managed-pointer offsets beyond the compact range:** `ManagedPtr` uses signed 32-bit
  displacements, so positive offsets above `i32::MAX` are not representable. Negative offsets
  may be formed and carried, but access remains checked against the owner's extent; this does not
  permit out-of-range dereferences. See [the memory-safety contract](../GC_AND_MEMORY_SAFETY.md#managed-pointer-displacement-and-access).
- **Static field addresses (R03, p12):** `ldsflda; conv.u` writes and static payload alignment
  (`p12_ldsflda_convu_stind_static`, a suspected-UB diagnostic probe).
- **Instance field alignment (R03, p12):** `FieldStorage` has an aligned representation
  (`FieldStorage::new_aligned`), but only static storage uses it. Instance storage is an ordinary
  `Vec<u8>`, which does not promise the alignment required by `get_field_mut_local`; callers of
  that path can trip its alignment assertion under Miri.
- **Unmanaged pointer serialization (R04):** the managed-pointer codec stores an `Unmanaged`
  origin as a bare integer address and re-forms the pointer from it, so no provenance survives a
  round trip; only the single-allocation round trip (p05) is checked.
- **Wide store into a narrow homed local (R11):** `p_wide_store_into_int_local` (an 8-byte
  `stind.i8` into a 4-byte homed local) is unverified: natively it fails the frame-home bounds
  check with an `AccessViolationException` the mock CoreLib cannot resolve, and its Miri outcome is
  unknown.
- **Native call boundary:** payload addresses, ABI returns, conversion of by-ref arguments and
  pinned lifetime for P/Invoke (R06/R07). The current cross-arena raw-escape and by-value
  managed-pointer aggregate rejections stay until this is done. A `ref` or `out` argument passes the
  address of the variable. `dotnet` converts some types instead: native code that writes a 4-byte
  `BOOL` to an `out bool` overwrites the three bytes after it here, and `ref string` passes the address
  of the reference (from the code, not reproduced). A `ref` into an object of another thread's arena
  passes a copy of the object from that address on; native code cannot keep the pointer, and other
  threads see its writes when the call returns.
- **The collector reads memory that native code may be writing:** while a thread is in a native call, a collection
  reads the references in its objects and frame homes through a shared reference to the whole block
  (`FieldStorage::trace`, `crates/dotnet-value/src/storage.rs`). Native code that writes to another field of the block
  at that moment is a data race in Rust's memory model, although the collector does not use those bytes. The same
  holds for an object of another thread that native code was given. The fix is to trace through raw pointers in
  `dotnet-value`, reading only the reference slots. No failure was observed; the Miri test covers a buffer without
  references, which the collector does not read ([plan 44](44-native-call-threads.md#slices), slice 2).
- **`SetLastError = true` on a hand-written `DllImport` is ignored:** `Marshal.GetLastPInvokeError()` gives 0
  after a failed `close(-1)`, where `dotnet` gives 9. `LibraryImport` stubs read errno themselves and work
  ([evidence](evidence/44-native-call-threads.md#final-cases)).
- **Reverse P/Invoke:** `&Method` for an `UnmanagedCallersOnly` method is an index and not an address, so native code that
  calls it crashes the process (139). [Plan 44](44-native-call-threads.md#callbacks) describes how a
  callback would fit the states of a native call.
- **`MethodInfo.Invoke` of a P/Invoke that returns a structure** panics in libffi (`prep_cif: Typedef`). A direct call
  works ([evidence](evidence/44-native-call-threads.md#slice-1)).
- **Command-line arguments:** for `Main(string[] args)` the VM passes the path of the DLL as `args[0]`; `dotnet` passes
  an empty array when the program gets no arguments. The CLI accepts no arguments for the program, and
  `Environment.GetCommandLineArgs()` is empty where `dotnet` returns the path of the DLL first
  ([evidence](evidence/44-native-call-threads.md#command-line-arguments)).
- **`ManagedThreadId` of later threads:** four threads that a program starts get 3, 5, 7 and 9, and 4, 5, 6 and 7 on
  `dotnet`. The VM takes an ID for each worker's executor besides the one of its `Thread`
  ([evidence](evidence/44-native-call-threads.md#slice-4)).
- **Shared raw-memory access:** one protocol for competing plain, volatile, atomic, block and
  raw-alias accesses to shared storage (heap, statics) under `multithreading` (R09/R12).
  `FieldStorage`'s aligned byte-to-integer atomic path also discards pointer provenance when
  storing object references; a subsequent static-storage GC trace fails under Miri (found while
  validating `thread_static_gc_on_worker_exit`, which does not exercise that path). The protocol
  also has to cover safe byte writes into reference slots: `Vector::get_mut`,
  `FieldStorage::with_data_mut` and `ObjectRef::with_data_mut` (`crates/dotnet-value`) hand out
  `&mut [u8]` over storage the collector traces, so safe code can write forged pointer bytes, and
  `ObjectPtr::with_data_mut` skips the owner barrier (`ThreadSafeLock::borrow_mut_unbarriered`).
  The barrier half overlaps the bulk-operation entry below (R10/R11).
- **Bulk-operation barriers and count width (R10/R11):** `Memmove`, `ClearWithoutReferences` and
  byte `Fill` already keep progress across safepoints, and `cpblk`/`initblk` run to completion by
  design ([plan 16](16-retire-legacy-continuations.md#bulk-operations)). Open: GC write barriers
  for bulk copies of reference slots (reference-containing `Span<T>.CopyTo` stays element-wise),
  and the general count width.
- **Retired-worker arena-ID capacity (R08):** arena IDs are monotonic and capped at 65,535 per process;
  they are not recycled because owner-keyed state and pointer/registration identities may outlive
  an individual execution. Plan 26 releases eligible empty worker arenas and OS threads, but does
  not alter the ID cap or release arenas that retain live objects. A process that builds VMs in a
  loop reaches the cap after about 21,800 VMs, since each MT VM uses three IDs (entry, finalizer and
  canonical service thread): `static_fields_cold` does with Criterion's default times and in its 10 s
  profile mode, and panics with "managed thread ID exhaustion" ([plan 36 closeout](evidence/36-closeout-review.md#finalizer-startup-failure-hangs-the-main-thread)).
- **String layout and warm instruction measurement:** the historical code-placement claim is
  unresolved at C: one layout and setup-inclusive fixed-work instructions cannot establish it.
  Design multi-layout, frontend and isolated warm-loop instruction measurements before proposing
  profile alignment flags. See [legacy reconciliation](../TRACING_FINDINGS.md#legacy-reconciliation).
- **Static storage key aliasing:** static storage keys canonicalize through aliases recorded by
  `StaticStorageManager::init`, so cross-assembly `TypeRef`-versus-`TypeDef` unification depends
  on `init` having seen the spelling first (untested; [plan 16](16-retire-legacy-continuations.md#remaining-limits)).
- **Interpreter original-state dataflow:** strictly write-only is refuted: nested dispatch reads
  and restores execution `original_ip`/`original_stack_height`; filters use distinct fields. Whether
  hot stores are redundant needs dataflow and exception/yield/retry correctness design before
  measuring or removing them. See [legacy reconciliation](../TRACING_FINDINGS.md#legacy-reconciliation).
- **Exit waits for retired-owner finalizers:** `Executor::run` waits while a retired worker is in
  `Finalizing` (`WorkerRegistry::foreground_quiescent`), so a finalizer that never returns there
  blocks `run`; the CLR does not wait for finalizers at exit
  ([plan 11](11-exception-control-flow.md#remaining-limit)).
- **No Loom model for the intern or canonical tables, or for the queue of canonical requests:** the
  shared-table models avoid strings because the interner is global ([plan 22](22-string-interning.md)). Nothing
  models `CanonicalService` (`crates/dotnet-vm/src/threading/canonical.rs`): a request against the service thread
  that parks, a dropped request, and the end of admission. Unit tests cover these.
- **No Loom model for the managed threading intrinsics:** the `loom` CI job models the worker
  registry (`crates/dotnet-vm/tests/loom_workers.rs`), stop-the-world (`loom_stw.rs`) and the
  shared runtime tables (`crates/dotnet-runtime-memory/tests/loom_shared_tables.rs`), but nothing
  in `crates/dotnet-intrinsics-threading` (`monitor.rs`, `low_level_lock.rs`, `events.rs`,
  `pool.rs`, `thread.rs`): Monitor wait/pulse against parking, event signalling and thread-pool
  wakeups are covered only by fixtures, which find an interleaving bug as an intermittent CI
  timeout rather than a reproducible failing schedule.
- **Per-call resolution contexts:** `VesContext::current_context` clones the resolution state,
  source resolution, owner type and method on every call, and one `callvirt` builds three
  contexts. It is 1.8% mean inclusive over the 29 `end_to_end` captures of 2026-12-24 (3.8% at
  most), and dropping each context's `Arc<ResolutionShared>` is another 1.1%
  ([closeout review](evidence/36-closeout-review.md#re-capture-and-cache-hit-batch-2026-12-24)).
  The type-name half of this entry is done: comparisons against a literal use
  `TypeDescription::has_type_name`. `type_name()` still formats for the callers that look the
  name up (`is_type_or_ancestor_named`, `reflection_index_field`, `Ancestors`), about 1% together.
- **Large values returned by every instruction:** after `StackValue` was cut to 16 bytes,
  `ExecutionEngine::step_normal` and `run_outcome` are 28.2% and 12.2% of the `arithmetic`
  benchmark, and 80% of `run_outcome` is one stalled 16-byte load in a copy of the `StepResult`
  each instruction returns ([closeout review](evidence/36-closeout-review.md#stack-value-size-2026-12-25)).
  The same cause as the stack value: a wide enum built with narrow stores and then copied through
  memory. Measure `StepResult`'s size and which variant makes it wide before changing it.
- **Canonical-request parks in reflection:** one `ef_inmemory` run parks 8,463 times (about 3 µs
  each) for canonical requests under reflection operations in EF static constructors, each a full
  scheduler park and wake ([plan 36](36-vm-profiler.md#slice-2-results-2026-12-14)). A request used to wake
  the finalizer thread as well; since 2026-12-30 only the service thread hears the queue
  ([evidence](evidence/44-native-call-threads.md#profile-of-efinmemory)).
- **Boxing value types for null tests:** generic `x == null` compiles to `box` plus a branch,
  which the JIT folds and the interpreter allocates
  ([plan 36's slice 3 results](36-vm-profiler.md#slice-3-results-2026-12-14); the shares measured
  there include the support comparers, which no longer run).
- **Per-call allocations the CLR caches:** `MethodBase.GetParameters` builds new `ParameterInfo`
  objects (12.3% of `ef_inmemory` benchmark bytes), mostly in EF's static constructors
  ([plan 36](36-vm-profiler.md#slice-3-results-2026-12-14)).
- **Reference-counted generic lookups:** `ResolutionS`, `TypeDescription` and
  `FieldDescription` are `Copy` non-owning handles (the loader owns the metadata arenas; see
  [Architecture](../ARCHITECTURE.md#descriptor-ownership-model)), but `ConcreteType` and
  `GenericLookup` still hold `Arc`s, so `MethodDescription` and generic-instantiation clones and
  drops remain atomic reference counting. Interning them is the remaining part of
  [plan 36 closeout lead 1](evidence/36-closeout-review.md#1-reference-counted-metadata-handles),
  whose disposition has the measurements: the handle change cut wall time 10–18%, and leaking
  these two types instead of counting them gains at most 6 points more while multiplying peak RSS
  up to eight times, because the VM rebuilds identical types and lookups. The
  [December re-capture](evidence/36-closeout-review.md#re-capture-after-the-handle-change-2026-12-22)
  put `GenericLookup` clones and drops at 9.6% of mean CPU, mostly of empty argument lists, and
  the `Arc`s of the resolver built by each `ctx.resolver()` call at about 5.5%. Both are fixed
  ([call-path batch](evidence/36-closeout-review.md#call-path-batch-2026-12-22): `GenericArgs`
  keeps an empty list without an `Arc`, and the shared state owns one resolver), so what remains
  here is non-empty argument lists and `ConcreteType`'s `Arc<BaseType>`.
- **VM construction and two service threads per VM:** every VM calls `available_parallelism`
  (uncached in std; 36–49% of building a VM) and allocates DashMap shards sized by it, and on MT
  starts its own finalizer thread, which is most of what MT `static_fields_cold`
  `cold_first_use_*` measures (21–25 µs against 8.5–10.5 µs on ST). The canonical service thread of
  [plan 44](44-native-call-threads.md) added 3.3 µs ([evidence](evidence/44-native-call-threads.md#slice-4)).
  The CLR does each once per process ([leads 8 and 9](evidence/36-closeout-review.md#8-vm-construction)).
- **Cross-arena leases for canonical objects:** reading a reference to a canonical `Type` object
  takes a lease on the canonical service's arena; with other MT-only locking it makes MT
  `runtime_type` 5.5 ms (11%) slower than ST. Skipping the lease needs a soundness argument
  ([lead 10](evidence/36-closeout-review.md#10-cross-arena-leases-on-mt)).
- **`EfInMemory` is slower since plan 44:** it takes 3% to 5% more wall time and 1.8% more instructions than before slice 1. The
  instructions rise in slice 1 (+0.7%) and in slice 4 (+1.2%), which moved canonical requests to a thread of their own.
  Slice 4's wall time (+1.2%) came from waking the finalizer thread on every canonical request and is fixed. Its
  instructions remain, and slice 1's share was not profiled
  ([evidence](evidence/44-native-call-threads.md#profile-of-efinmemory)).
- **Every arena traces the shared statics:** each arena's root trace calls `self.shared.statics.trace`
  (`crates/dotnet-vm/src/stack/mod.rs`), so a collection traces every static once per thread and takes a cross-arena
  lease for each reference found. The canonical service thread added a third arena to `EfInMemory`, which cost 170
  million instructions over 9 collections (+1.2%) and no measurable wall time, because that thread runs beside the
  others. The cost grows with the number of threads; no program with many threads was measured
  ([evidence](evidence/44-native-call-threads.md#profile-of-efinmemory)).
- **`event_handoff` regression lead:** MT `event_handoff` is 4.7% slower than at plan 34
  (6.11 against 5.83 ms) while every other row is within ±2.4%. Unbisected; the A/B of b3891846
  against HEAD needs a quiet host ([lead 11](evidence/36-closeout-review.md#11-event_handoff-is-47-slower-than-at-plan-34)).
- **.NET 11 class library:** runtime-async methods, which most of the .NET 11 framework's `async`
  code now uses, run since [plan 40](40-runtime-async.md); this entry is everything else.
  The VM implements net10.0's (`support.csproj`'s `TargetFramework`), and
  `find_dotnet_app_path` (`crates/dotnet-assemblies/src/host.rs`), which the test and benchmark
  harnesses use, resolves `Microsoft.NETCore.App` 10.x with the CLR's default roll-forward. It used
  to take the newest installed major, so from 2026-11-13 CI ran on the .NET 11 that its ubuntu-26.04
  image ships and failed in `Unsafe.BitCast` on a 32-byte struct. A sweep on 2026-12-15 ran the 427
  fixtures that pass on 10.0.14 against 11.0.0 with the CLI's `-a` option; 27 failed, from runtime
  boundaries that .NET 11 moved. Those boundaries are now handled: `Monitor`
  became managed code over `System.Threading.ObjectHeader`, a thin lock in the CLR object header 4
  bytes before the method-table pointer, which VM objects do not have (`Monitor.IsEntered` on `new
  object()` segfaulted); `Lock` calls the `Environment.GetProcessorCount()` QCall and reads
  `ManagedThreadId`'s `[ThreadStatic]`, which CoreLib expects the runtime to fill; the thread pool's
  boundary was renamed (`EnsureWorkerRequested`, a `ThreadLocalNode` completion token, a
  `DispatchResult` return, `YieldFromDispatchLoop`), so the managed `PortableThreadPool` ran and
  hung; and `Nullable.GetUnderlyingType` calls the new virtual `Type.GetNullableUnderlyingType()`.
  One failure was a VM bug on both majors: `Interlocked` and `Volatile` panicked when IL passed an
  unmanaged address for the byref (`ref *p`, here in `LowLevelThreadBlocker`), now covered by
  `threading/interlocked_native_memory_42`. After these, the same 428 fixtures pass on 10.0.14 and
  11.0.0. What remains for .NET 11 support: `DotnetRs.RuntimeType` still compiles against net10.0,
  so new .NET 11 virtuals generally need a support-side implementation; the nullable query is
  dispatched to a matching support method. .NET 11 also replaced QCalls these
  fixtures did not reach (`SpanHelpers` `memmove`/`memset` behind `Buffer.Memmove`, `Array_Ctor`,
  `Delegate_Construct` and the other delegate-binding QCalls, the managed wait subsystem's
  `SystemNative_LowLevelFutex_*`). CI checks registry keys and non-runnable public intrinsic
  metadata against the .NET 11.0.0 runtime pack in its no-features lane, but all fixture execution
  stays on .NET 10; CI does not run second-major fixtures.
- **Type names of tasks from runtime-async methods:** `GetType()` on the task of a method that suspended is
  CoreLib's `AsyncStateMachineBox` on the VM and `RuntimeAsyncTask` on CoreCLR 11.0.1. On a canceled `Task`
  without a result it is `Task<VoidTaskResult>` and `Task`. Status, result and exception agree
  ([evidence](evidence/43-deferred-activation.md#probes);
  [plan 43](43-deferred-activation.md#decisions-for-the-maintainer), decision 3).
- **A running finalizer at the end of the process:** an unhandled exception waits for a finalizer that is in a native
  call, without a limit. `dotnet` aborts at once. `Environment.Exit` stops a finalizer that is in managed code or returns
  to it, and raises `ProcessExit` before it waits. `dotnet` lets the finalizer finish and then raises the event
  ([evidence](evidence/44-native-call-threads.md#finalizers-at-the-end)).
- **Byrefs survive an await that does not suspend:** the runtime-async draft clears byref and
  byref-like locals after every suspension point, "even if the method continued executing
  synchronously". The VM zeroes them only when frames are detached
  (`value_across_suspension`, `crates/dotnet-vm/src/stack/runtime_async.rs`). Roslyn never reads
  such a local after an await, so only hand-written IL can tell
  ([plan 40](40-runtime-async.md#decisions-for-the-maintainer), decision 2).
- **No thread pool in single-threaded builds:** an await of `Task.Yield()`, `Task.Delay` or
  anything else the pool or a timer completes ends in `Internal VM error: ... event wait would
  deadlock in single-threaded mode` (`crates/dotnet-vm/src/stack/native_effects.rs`), for compiler
  state machines and runtime-async methods alike. Awaits that the main thread completes work
  ([plan 40 evidence](evidence/40-runtime-async.md#slice-3)).

## Writing a plan

A plan is a short, current document an agent can act on. Keep detailed history in git.
Retain validation conclusions, reproducible check commands, accepted costs and unresolved
limits in the relevant plan or subsystem doc. The pointer inventory records current
safety coverage; dated transcripts do not define current requirements.

- **Header:** `Status:` (Not started / In progress / Parked / Complete) and a one-sentence
  **Outcome** that a test can check.
- **Problem:** what goes wrong today, with code paths and test names.
- **Scope:** what is in, and what is out with the reason. Use the spec (ECMA-335 section
  numbers) to rule out cases that valid programs cannot produce.
- **Design:** the chosen approach, briefly. Reuse existing mechanisms where one fits.
- **Slices:** ordered increments. Each slice ends with the VM using the new path and its tests
  enabled. A slice never builds support that only a later slice uses.
- **Done when:** the checkable exit conditions.
- **Ask the maintainer only if:** a short list of specific triggers.

If a slice turns out to need much more than its description (new modules, or support for
cases outside the stated scope), stop and revise the plan rather than splitting the work into
more preparatory steps.
