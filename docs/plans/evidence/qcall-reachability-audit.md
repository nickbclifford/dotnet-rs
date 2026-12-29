# QCall reachability audit

Recorded 2026-12-27 against CoreLib 10.0.16 and 11.0.1. The test is `reachable_natives_are_known` in `crates/dotnet-vm/src/intrinsics/metadata/tests/native_reachability.rs`; run it with `--no-capture` to print the shortest path to every native.

All of this is static analysis. No path was confirmed by running the VM.

**Update, 2026-12-27:** commit `75e87967` (VM-owned mutexes, semaphores and multi-object waits) closed ten of the clusters below and removed them from the test's table: the runtime clusters `System.Threading.WaitHandle`, `System.Threading.Mutex` and `System.Threading.Semaphore`, and the seven `libSystem.Native` clusters reached through named mutexes on .NET 11 (`AutoReleaseFileLock`, `MemoryMappedFileHolder`, `SharedMemoryHelpers`, `SharedMemoryId`, ``SharedMemoryProcessDataHeader`1``, `NamedMutexProcessDataBase`, `NamedMutexProcessDataWithPThreads`). Every total and count in this file predates that commit and has not been recomputed. The affected rows and list items are marked closed in place.

**Update, 2026-12-28:** five commits closed four more clusters, `System.Runtime.DependentHandle` (`49bafb35`), the runtime cluster `System.Environment` (`540a1cfd`), `System.Diagnostics.StackTrace` and `System.Exception` (`35132507`), and the public members of `System.Threading.Thread` (`78b5b386`); `3c33199b` hooked `RuntimeHelpers.GetHashCode` itself. For these members the failures were confirmed by running the VM and `dotnet` before the change. The counts below predate these commits too. Slice 4 of [plan 41](../41-array-shapes.md) then hooked every `Array.CreateInstance` overload, which removed the last path to the `System.Array` natives on both runtimes and that cluster from the test's table.

## Result

Public CoreLib methods can reach 386 natives without a handler on .NET 10 and 404 on .NET 11. The rule does not hold today; the test records the current places in a table and fails on new ones.

| | 10.0.16 | 11.0.1 |
|---|---|---|
| Methods (CoreLib and support assembly) | 42267 | 45649 |
| Public roots | 23750 | 25498 |
| Methods reached | 38071 | 41127 |
| Hooked methods where the walk stopped | 636 | 637 |
| Hardware instruction-set members where it stopped | 9114 | 9489 |
| Reachable natives without a handler | 386 | 404 |
| Clusters (provider and owner type) | 98 | 98 |

Natives in CoreLib as total / with a handler / reachable without one:

| Import | 10.0.16 | 11.0.1 |
|---|---|---|
| `InternalCall` | 204 / 79 / 65 | 200 / 75 / 67 |
| `QCall` | 357 / 3 / 194 | 328 / 3 / 182 |
| `libSystem.Native` | 96 / 0 / 90 | 123 / 0 / 117 |
| `libSystem.Globalization.Native` | 36 / 0 / 35 | 37 / 0 / 36 |
| `libhostpolicy` | 2 / 0 / 2 | 2 / 0 / 2 |

## What the VM does with a native that has no handler

`dispatch_resolved_method` in `call_ops_impl.rs` tries `classify_intrinsic`, then sends any method with a `pinvoke` record to `dotnet_pinvoke::external_call`.

- `QCall`: no special case. The loader looks for a library file called `QCall`, finds none, and the program gets `DllNotFoundException`.
- `InternalCall`: fatal VM error, "no body in executing method".
- `libSystem.Native`, `libSystem.Globalization.Native`, `libhostpolicy`: these files are in the framework directory, so the VM loads them and really calls them. `DefaultSandbox` allows every library; only the `fuzzing` feature denies them.

The test therefore separates `Provider::Runtime` (the first two; a call fails) from `Provider::Library` (a call works). Both are enforced, because the rule covers both, but only the 259 (.NET 10) and 249 (.NET 11) runtime natives are failures waiting to happen.

## Where to hook: the 15 runtime clusters with the most public roots

Ordered by the larger of the two majors.

"Direct roots" counts public methods that get there without assuming which override a virtual call picks. With overrides included almost every cluster saturates at about 9500 roots (10,700 on .NET 11), because `Object.ToString` or `Dispose` can be anything, so that number does not rank.

1. **`RuntimeHelpers`** (8498 / 9424). Nearly all through `GetHashCode` -> `GetHashCodeSlow`. That does not run today, because the hooked `TryGetHashCode` never returns 0 for a non-null object. **`GetHashCode` closed by `3c33199b`,** which hooks it directly; `TryGetHashCode` stays hooked because `ConditionalWeakTable` calls it. `SizeOf(RuntimeTypeHandle)`, `Equals` (`ContentEquals`), `PrepareMethod`, `PrepareDelegate`, `RunModuleConstructor` and `AllocateTypeAssociatedMemory` are public and fail when called.
2. **`NativeLibrary`** (8410 / 9327). The count comes from `GlobalizationMode.LoadAppLocalIcu`, which runs only with the app-local ICU switch. The public `Load`, `TryLoad`, `GetExport` and `Free` are the real gap: hook them over `dotnet-pinvoke`'s `NativeLibraries`. On .NET 11 only `LoadByName` is still a QCall; the rest moved to `libSystem.Native`.
3. **`Array`** (617 / 706). **Closed by plan 41,** in the `DotnetRs.Array` stub. `Array.CreateInstance` -> `InternalCreate` and `Array.BinarySearch` -> `GetCorElementTypeOfElementType`. Hook `Array.CreateInstance`, and the untyped `BinarySearch`, `IndexOf`, `LastIndexOf`, `Reverse` and `Sort` paths that ask for the element type.
4. **`Thread`** (580 / 663). **Public members closed by `78b5b386`;** `OptimalMaxSpinWaitsPerSpinIteration` and `CurrentOSThreadId` (`EventWrittenEventArgs.OSThreadId`) remain. Public members next to the hooked ones: `UnsafeStart(object)`, the constructors with `maxStackSize`, `Priority`, `ThreadState`, and `Interrupt` on 10. Hook each at the public member. `SpinWait` -> `OptimalMaxSpinWaitsPerSpinIteration` is avoided at run time because `ProcessorCount` answers 1. .NET 11 adds `SetWaitSleepJoinState` and `ClearWaitSleepJoinState`, both reached from `WaitSubsystem` waits.
5. **`Debugger`** (268 / 644). `Break`, `Launch`, `IsLogging` and `NotifyOfCrossThreadDependency` need the same answer as the hooked `IsAttached`.
6. **`Tracing.NativeRuntimeEventSource`** (91 / 622). Its callers ask the hooked `EventSource.IsEnabled()` first. The rise on 11 is `WaitHandle.WaitOne` logging wait start and stop.
7. **`DependentHandle`** (474 / 578). **Closed by `49bafb35`** with a support type. `ConditionalWeakTable` users. The hooked `InternalAlloc` and `InternalFree` succeed, so the GC-transition fallbacks do not run. Hook the constructor and `Dispose`.
8. **`Tracing.EventPipeInternal`** (507 / 566). Mostly dead behind the hooked `EventSource.IsSupported`, which the analysis does not evaluate. The exception I found in the IL is `EventListener.EnableEvents(NativeRuntimeEventSource.Log, ...)`, which goes to `EventPipeEventDispatcher` without asking `IsSupported`. Hook at the public `EventSource` and `EventListener` members.
9. **`RuntimeTypeHandle`** (290 / 383). `Array.Sort(keys, items)` builds `ArraySortHelper<TKey, TValue>` through `CreateInstanceForAnotherGenericParameter`; `Type.IsVisible` has its own QCall. Hook those two. The rest serves CoreLib's `RuntimeType`, which the support assembly replaces.
10. **`ModuleHandle`** (262 / 355), 11. **`GCHandle.InternalCompareExchange`** (252 / 345) and 12. **`RuntimeMethodHandle`** (249 / 334) are one problem: CoreLib code that builds its own `Runtime*Info` objects, starting at `RuntimeType.GetMethodBase`, `RuntimeType.InitializeCache` and `ModuleHandle.Resolve*Handle`. Return support reflection objects from those, and `MetadataImport`, `Signature` and `CustomAttribute` should go with them.
13. **`StackTrace`** (218 / 303). **Closed by `35132507`,** at `StackFrameHelper`, which every constructor reads the stack through. `new StackFrame()` and `new StackTrace()` -> `GetStackFramesInternal`. Hook the constructors and fill the frames from VM frames.
14. **`WaitHandle`** (115, .NET 10 only). **Closed by `75e87967`.** `WaitAny` and `WaitAll` -> `WaitMultipleIgnoringSyncContext`, and `SignalAndWait`. Hook the managed methods, along with `Mutex` (12) and `Semaphore` (3), which are QCalls from their constructors on.
15. **`AssemblyLoadContext`** (49 / 49). `new AssemblyLoadContext`, `LoadFromAssemblyPath`, `LoadFromStream`, `AppDomain.GetAssemblies`. Hook the public methods over the VM's `AssemblyLoader`.

If you fix by likely user impact instead of root count, I would start with `WaitHandle`/`Mutex`/`Semaphore` on 10, then `Thread`, `Array.CreateInstance`, `StackTrace`, `Environment.GetEnvironmentVariables`/`SetEnvironmentVariable`/`Exit`, and the public `GC` methods. That order is judgment, not something the audit measures. The first item, `WaitHandle`/`Mutex`/`Semaphore`, is closed by `75e87967`, and `Thread`, `StackTrace` and the `Environment` members by the commits listed at the top, and `Array.CreateInstance` by plan 41; the `GC` methods remain.

## .NET 10 and .NET 11

- Runtime clusters only on 10: `Mutex`, `Semaphore`, `WaitHandle`, `EventWaitHandle` (named events), `Monitor`, `SafeWaitHandle`, `IO.Win32Marshal`, `StubHelpers.MngdNativeArrayMarshaler`. Of these, `Mutex`, `Semaphore` and `WaitHandle` are closed by `75e87967`; the other five remain. Only on 11: `AppContext` (`AppDomain.FirstChanceException`).
- On 11 the wait types go through managed `WaitSubsystem`, which leaves two problems. It blocks in `LowLevelMonitor_Wait`/`TimedWait` in `libSystem.Native`, a real OS wait where the VM sees no GC safepoint. It also calls the `Thread.SetWaitSleepJoinState` and `ClearWaitSleepJoinState` QCalls, which fail. A hook at `WaitHandle`, `Mutex` and `Semaphore` fixes both majors; `75e87967` added those hooks.
- Named mutexes on 11 add seven `libSystem.Native` clusters (`SharedMemory*`, `NamedMutexProcessData*`, `AutoReleaseFileLock`, `MemoryMappedFileHolder`). Hooking `Mutex`'s constructors removes them; `75e87967` did, and the seven clusters are closed.
- `QCall` imports fall from 357 to 328 and `libSystem.Native` imports rise from 96 to 123, partly because `NativeLibrary` moved.

## Runtime-async: found on the way, not enforced

Three `[Intrinsic]` methods that only a JIT can expand are reachable and have no handler. They have bodies, so they are not natives and the test only prints them. `non_runnable_public_intrinsics_are_handled` misses them because they are not public.

- `AsyncHelpers.AsyncSuspend(Continuation)`, both majors, from `AsyncHelpers.AwaitAwaiter`.
- `AsyncHelpers.TailAwait()`, .NET 11, from `AsyncHelpers.Await`.
- `Thread.FastPollGC()`, both, from `Array.SetValue(object, params int[])` through `Buffer.BulkMoveWithWriteBarrier`.

The VM has no `AsyncHelpers` handler at all. An already completed task passes through `Await` without them; the first one that has to suspend stops there.

## How the graph is built

- Direct calls, `newobj`, `ldftn` and `jmp` reach their exact target. Virtual calls reach the declared method and overrides in types that can have instances (rapid type analysis).
- Precise static constructors run with the calls that trigger them, even hooked ones; static field access triggers any static constructor. This is what the VM does.
- Generic methods are analysed once, uninstantiated. Constrained calls on a known value type go to that type's implementation.
- Support-assembly bodies take the place of the CoreLib members they replace.

Precision of virtual calls, as reachable natives without a handler:

| | 10 | 11 |
|---|---|---|
| Declared target only | 362 | 379 |
| Rapid type analysis | 386 | 404 |
| The same, with `ldtoken` types as instantiated (used) | 386 | 404 |
| Every override (class hierarchy analysis) | 468 | 489 |

## Why the table lists clusters

About 400 rows per major would mostly repeat the same reason, so a row names a provider and the top-level managed type that owns the native. Imports held in the shared `Interop` class count for each type that calls into it. A new type, a new library, or a listed type that starts reaching another provider fails the test. A new native inside a listed type does not. A row that no longer matches fails too, so fixing a cluster means deleting its row. `System.Marvin` is left out of the table in `fuzzing` builds, where `GenerateSeed` has a handler.

## Limits

- Over-approximates: feature switches and return values are not evaluated, so items 1, 2, 6, 7 and 8 above are mostly not reached at run time.
- Misses calls made by reflection, and managed code the VM itself starts. Function pointers and delegates count as called where their address is taken.
- Roots are public CoreLib methods. Protected members and other framework assemblies, some of which have natives of their own, are not walked.
- "The VM really calls it" was read from the `dotnet-pinvoke` source. I did not check that each imported symbol exists in the shipped libraries.

## All clusters

Sorted by direct roots, the larger of the two majors. `-` means not reached on that major.

### Runtime clusters (QCall and InternalCall; the VM fails on these)

| Owner | natives 10/11 | direct roots 10/11 | with overrides 10/11 | Hook to raise |
|---|---|---|---|---|
| `System.Runtime.CompilerServices.RuntimeHelpers` | 7/8 | 8498/9424 | 9517/10680 | the public RuntimeHelpers methods themselves; GetHashCode is hooked since `3c33199b` |
| `System.Runtime.InteropServices.NativeLibrary` | 4/1 | 8410/9327 | 9510/10670 | NativeLibrary.Load, TryLoad, GetExport and Free, on top of dotnet-pinvoke's NativeLibraries |
| `System.Array` | 2/2 | 617/706 | 9507/10670 | **Closed by [plan 41](../41-array-shapes.md).** Array.CreateInstance (all overloads) and the typed fast paths of Array.BinarySearch/IndexOf/LastIndexOf/Reverse/Sort |
| `System.Threading.Thread` | 7/8 | 580/663 | 9519/10682 | Public members closed by `78b5b386`. Left: SpinWait.SpinOnce (OptimalMaxSpinWaitsPerSpinIteration) and EventWrittenEventArgs.OSThreadId |
| `System.Diagnostics.Debugger` | 4/4 | 268/644 | 9511/10674 | Debugger.Break, Launch, IsLogging and NotifyOfCrossThreadDependency, answered like the hooked IsAttached |
| `System.Diagnostics.Tracing.NativeRuntimeEventSource` | 7/9 | 91/622 | 9507/10670 | NativeRuntimeEventSource's event methods; their callers ask the hooked EventSource.IsEnabled first |
| `System.Runtime.DependentHandle` | 2/2 | 474/578 | 9509/10672 | **Closed by `49bafb35`.** DependentHandle's constructor and Dispose; the hooked InternalAlloc and InternalFree are all that keep the GC-transition path from running |
| `System.Diagnostics.Tracing.EventPipeInternal` | 11/11 | 507/566 | 9508/10671 | the public EventSource and EventListener members; what sits behind the hooked EventSource.IsSupported counts here but does not run |
| `System.RuntimeTypeHandle` | 16/16 | 290/383 | 9507/10670 | Type.IsVisible, RuntimeType.InitializeCache, RuntimeHelpers.Box and the ArraySortHelper<TKey, TValue> default |
| `System.ModuleHandle` | 5/5 | 262/355 | 9508/10671 | Module.Resolve{Type,Method,Field} and ModuleHandle.Resolve*Handle; RuntimeType.GetMethodBase for the module type |
| `System.Runtime.InteropServices.GCHandle` | 1/1 | 252/345 | 9507/10670 | RuntimeType.InitializeCache: keep CoreLib from using RuntimeType's native cache (see RuntimeTypeHandle) |
| `System.RuntimeMethodHandle` | 24/26 | 249/334 | 9512/10675 | RuntimeType.GetMethodBase and MethodBase.GetMethodFromHandle: return support reflection objects, so CoreLib's Runtime*Info types never exist |
| `System.Diagnostics.StackTrace` | 1/1 | 218/303 | 9507/10670 | **Closed by `35132507`.** StackTrace and StackFrame constructors: build StackFrame objects from VM frames |
| `System.Threading.WaitHandle` | 2/- | 115/- | 9508/- | **Closed by `75e87967`.** WaitHandle.WaitAny, WaitAll and SignalAndWait |
| `System.Runtime.Loader.AssemblyLoadContext` | 11/11 | 49/49 | 9510/10673 | AssemblyLoadContext's public methods, on top of the VM's AssemblyLoader |
| `System.IO.Stream` | 1/1 | 14/39 | 9507/10670 | Stream.HasOverriddenBeginEndRead and HasOverriddenBeginEndWrite: a method table question the VM can answer |
| `System.Runtime.InteropServices.Marshal` | 8/7 | 39/20 | 9517/10682 | the public Marshal methods (GetDelegateForFunctionPointer, GetFunctionPointerForDelegate, StructureToPtr, PtrToStructure, GetExceptionForHR, Prelink, ...) |
| `System.GC` | 20/20 | 33/33 | 9517/10680 | the public GC methods that forward to these natives (GetTotalMemory, CollectionCount, GetGeneration, AllocateArray, AddMemoryPressure, TryStartNoGCRegion, ...) |
| `System.Buffer` | 1/1 | 23/23 | 9507/10670 | Array.SetValue(object, params int[]) and Buffer.BulkMoveWithWriteBarrier |
| `System.Reflection.Assembly` | 2/2 | 23/23 | 9509/10671 | Assembly.GetEntryAssembly and GetExecutingAssembly |
| `System.Exception` | 1/1 | 21/22 | 22/23 | **Closed by `35132507`.** Exception.TargetSite |
| `System.IO.Win32Marshal` | 1/- | 20/- | 20/- | the Mutex, Semaphore and EventWaitHandle members that report Win32 errors; goes away with hooks on those (still open: `Mutex` and `Semaphore` are hooked since `75e87967`, the named `EventWaitHandle` constructors are not) |
| `System.Reflection.RuntimeAssembly` | 7/7 | 18/20 | 9508/10671 | TypeNameResolver.GetType, Assembly.Load and the RuntimeAssembly name accessors, beside the hooked RuntimeAssembly.GetType and GetName |
| `System.Runtime.CompilerServices.CastHelpers` | 2/2 | 17/17 | 9507/10670 | Array.SetValue(object, params int[]) and RuntimeHelpers.Box; casts in IL never get here |
| `System.Runtime.CompilerServices.TypeHandle` | 2/2 | 15/15 | 9507/10670 | Array.ConstrainedCopy, ConstructorInvoker.Create and MethodInvoker.Create |
| `System.Reflection.Emit.RuntimeAssemblyBuilder` | 1/1 | 14/14 | 9507/10670 | AssemblyBuilder.DefineDynamicAssembly: every other Emit cluster needs its result |
| `System.Runtime.CompilerServices.MethodTable` | 2/2 | 12/12 | 9507/10670 | Array.SetValue(object, params int[]), RuntimeHelpers.Box and TypedReference.ToObject |
| `System.Threading.Mutex` | 3/- | 12/- | 12/- | **Closed by `75e87967`.** Mutex's constructors, OpenExisting and ReleaseMutex |
| `System.StubHelpers.MngdNativeArrayMarshaler` | 3/- | 11/- | 11/- | the object-taking Marshal.Read* and Write* overloads (Marshal.ReadValueSlow and WriteValueSlow) |
| `System.Runtime.InteropServices.ComWrappers` | 6/6 | 10/10 | 10/10 | ComWrappers' public methods; the VM has no COM object model to put behind them yet |
| `System.Reflection.MetadataImport` | 13/13 | 9/9 | 9507/10670 | the reflection entry points that produce CoreLib Runtime*Info objects (MethodBase.GetCurrentMethod, ModuleHandle.Resolve*): return support reflection objects instead |
| `System.Delegate` | 2/2 | 8/8 | 9507/10670 | Delegate.CreateDelegate, for the overloads that bind by name or to a MethodInfo with loose signatures |
| `System.Signature` | 5/5 | 8/8 | 9507/10674 | MethodInvoker.Create and ParameterInfo's custom modifier queries |
| `System.Environment` | 6/6 | 7/7 | 7/7 | **Closed by `540a1cfd`.** Environment.GetEnvironmentVariables, SetEnvironmentVariable, Exit and ExitCode |
| `System.Runtime.GCSettings` | 5/5 | 5/5 | 5/5 | the GCSettings properties |
| `System.Runtime.InteropServices.TrackerObjectManager` | 3/3 | 4/4 | 4/4 | ComWrappers' public methods (see ComWrappers) |
| `System.Threading.EventWaitHandle` | 1/- | 4/- | 4/- | EventWaitHandle's named constructors: CreateEventCore is hooked only for unnamed events |
| `System.IO.FileLoadException` | 2/2 | 3/3 | 9507/10670 | FileLoadException.Message (FormatFileLoadExceptionMessage) |
| `System.Reflection.TypeNameResolver` | 1/1 | 3/3 | 9507/10670 | Type.GetType overloads that end in TypeNameResolver.GetType |
| `System.Runtime.JitInfo` | 3/3 | 3/3 | 3/3 | the public JitInfo methods |
| `System.Threading.Monitor` | 2/- | 3/- | 3/- | Monitor.TryEnter(object) and LockContentionCount |
| `System.Threading.Semaphore` | 2/- | 3/- | 3/- | **Closed by `75e87967`.** Semaphore's constructors, OpenExisting and Release |
| `System.Reflection.Metadata.MetadataUpdater` | 2/2 | 2/2 | 9508/10671 | MetadataUpdater.IsSupported (false) and ApplyUpdate |
| `System.Runtime.GCFrameRegistration` | 2/2 | 2/2 | 9507/10670 | ConstructorInvoker.Invoke and MethodInvoker.Invoke |
| `System.Runtime.InteropServices.TypeMapLazyDictionary` | 1/3 | 2/2 | 2/6 | TypeMapping.GetOrCreate{External,Proxy}TypeMapping |
| `System.String` | 1/1 | 2/2 | 2/2 | String(sbyte*, int, int, Encoding); the other constructors are hooked |
| `System.AppContext` | -/1 | -/1 | -/1 | AppDomain.FirstChanceException add accessor (AppContext.SetFirstChanceExceptionHandler) |
| `System.Reflection.Metadata.AssemblyExtensions` | 1/1 | 1/1 | 1/1 | AssemblyExtensions.TryGetRawMetadata |
| `System.Reflection.MethodBase` | 1/1 | 1/1 | 1/1 | MethodBase.GetCurrentMethod() |
| `System.Runtime.ControlledExecution` | 2/2 | 1/1 | 1/1 | ControlledExecution.Run |
| `System.RuntimeFieldHandle` | 2/2 | 1/1 | 1/10670 | TypedReference.MakeTypedReference |
| `System.Threading.Interlocked` | 1/1 | 1/1 | 1/1 | Interlocked.MemoryBarrierProcessWide |
| `System.TypeLoadException` | 1/1 | 1/1 | 9507/10670 | TypeLoadException.Message (SetMessageField) |
| `Internal.VersionResilientHashCode` | 1/1 | 0/0 | 4/4 | TypeMapping lookups: supply the maps from VM metadata at TypeMapping.GetOrCreate{External,Proxy}TypeMapping |
| `Microsoft.Win32.SafeHandles.SafeWaitHandle` | 1/- | 0/- | 9507/- | SafeWaitHandle.ReleaseHandle: give VM wait objects their own release. VM events pass ownsHandle: false, so they do not get here (still open after `75e87967`) |
| `System.Diagnostics.Tracing.XplatEventLogger` | 1/1 | 0/0 | 9507/10670 | EventSource.Write; XplatEventLogger is created only if the hooked IsEventSourceLoggingEnabled says so |
| `System.Reflection.CustomAttribute` | 3/3 | 0/0 | 9507/10670 | MemberInfo.GetCustomAttributes and IsDefined on CoreLib's Runtime*Info and Runtime*Builder types: return support reflection objects instead |
| `System.Reflection.Emit.RuntimeModuleBuilder` | 9/9 | 0/0 | 9508/10671 | AssemblyBuilder.DefineDynamicAssembly, or the abstract ModuleBuilder surface with a VM subclass |
| `System.Reflection.Emit.RuntimeTypeBuilder` | 21/21 | 0/0 | 9507/10670 | AssemblyBuilder.DefineDynamicAssembly, or the abstract TypeBuilder surface with a VM subclass |

### libSystem.Native clusters (the VM loads the library and calls it)

| Owner | natives 10/11 | direct roots 10/11 | with overrides 10/11 | Hook to raise |
|---|---|---|---|---|
| `System.Runtime.InteropServices.NativeMemory` | 7/7 | 8442/9362 | 9542/10705 | NativeMemory's allocation methods |
| `System.Collections.Generic.RandomizedStringEqualityComparer` | 1/1 | 8407/9327 | 9507/10670 | Interop.GetRandomBytes, called here for the hash seed |
| `System.Runtime.InteropServices.Marshal` | 5/5 | 1059/1110 | 9510/10673 | Marshal.AllocHGlobal, FreeHGlobal, ReAllocHGlobal, GetLastSystemError and GetPInvokeErrorMessage |
| `System.IO.FileSystem` | 16/15 | 963/1037 | 9507/10670 | the internal FileSystem class behind File and Directory |
| `System.IO.Path` | 8/8 | 963/1037 | 9507/10670 | Path.Exists, GetFullPath, GetTempFileName and GetRandomFileName |
| `Microsoft.Win32.SafeHandles.SafeFileHandle` | 15/17 | 836/899 | 9507/10670 | SafeFileHandle.Open and ReleaseHandle |
| `System.DateTime` | 1/1 | 782/871 | 9508/10671 | DateTime.UtcNow |
| `System.IO.Enumeration.FileSystemEnumerator`1` | 6/6 | 783/842 | 9507/10670 | FileSystemEnumerator.MoveNext and its directory handle |
| `System.IO.RandomAccess` | 8/12 | 744/803 | 9507/10670 | RandomAccess.ReadAtOffset, WriteAtOffset and their scatter/gather forms |
| `System.TimeZoneInfo` | 1/1 | 726/785 | 9507/10670 | TimeZoneInfo.Local (the /etc/localtime link) |
| `System.Environment` | 16/16 | 580/670 | 9511/10674 | the public Environment members (CurrentDirectory, GetFolderPath, MachineName, ProcessId, TickCount64, UserName, ...) |
| `System.Threading.LowLevelMonitor` | 1/5 | 0/621 | 9507/10670 | WaitHandle, Mutex, Semaphore, EventWaitHandle and Thread.Interrupt: .NET 11's WaitSubsystem blocks in this monitor, where the VM sees no safepoint. .NET 10 reaches only its Dispose (still open; `Mutex`, `Semaphore` and the `WaitHandle` multi-waits are hooked since `75e87967`) |
| `System.Diagnostics.Stopwatch` | 1/1 | 77/604 | 9517/10680 | Stopwatch.GetTimestamp |
| `System.IO.FileStatus` | 17/17 | 95/95 | 9507/10670 | the internal FileStatus struct behind File and FileSystemInfo attributes and times |
| `System.Threading.Lock` | 1/- | 65/- | 9507/- | Lock.TryEnterSlow's thread id |
| `System.Diagnostics.DebugProvider` | 2/2 | 51/51 | 51/51 | DebugProvider.WriteCore |
| `System.HashCode` | 1/1 | 37/43 | 9509/10671 | Interop.GetRandomBytes, called here for the hash seed |
| `System.IO.PersistedFiles` | 5/5 | 3/12 | 3/10670 | PersistedFiles.GetHomeDirectory, behind TimeZoneInfo and Environment.GetFolderPath |
| `System.IO.AutoReleaseFileLock` | -/1 | -/9 | -/10670 | **Closed by `75e87967`.** SharedMemoryManager's file lock, reached through named mutexes: hook Mutex's constructors |
| `System.IO.MemoryMappedFileHolder` | -/1 | -/9 | -/9 | **Closed by `75e87967`.** named mutexes: hook Mutex's constructors |
| `System.IO.SharedMemoryHelpers` | -/12 | -/9 | -/10670 | **Closed by `75e87967`.** named mutexes: hook Mutex's constructors |
| `System.IO.SharedMemoryId` | -/1 | -/9 | -/9 | **Closed by `75e87967`.** named mutexes: hook Mutex's constructors |
| `System.IO.SharedMemoryProcessDataHeader`1` | -/8 | -/9 | -/10670 | **Closed by `75e87967`.** named mutexes: hook Mutex's constructors |
| `System.Threading.NamedMutexProcessDataBase` | -/4 | -/9 | -/9 | **Closed by `75e87967`.** named mutexes: hook Mutex's constructors |
| `System.Threading.NamedMutexProcessDataWithPThreads` | -/8 | -/9 | -/10670 | **Closed by `75e87967`.** named mutexes: hook Mutex's constructors |
| `System.IO.Strategies.FileStreamHelpers` | 6/6 | 8/8 | 9507/10670 | FileStreamHelpers.Seek, Lock, Unlock and FlushToDisk |
| `System.Marvin` | 1/1 | 8/8 | 9509/10672 | Marvin.GenerateSeed, hooked only for fuzzing |
| `System.Runtime.InteropServices.NativeLibrary` | 1/5 | 1/6 | 1/6 | NativeLibrary (see the Runtime entry); .NET 11 moved most of it here from QCalls |
| `Internal.Console` | 2/2 | 5/5 | 5/5 | Internal.Console.Write and Internal.Console.Error.Write |
| `System.Guid` | 1/1 | 3/3 | 3/3 | Guid.NewGuid |
| `System.Runtime.InteropServices.PosixSignalRegistration` | 9/9 | 2/2 | 9507/10670 | PosixSignalRegistration.Create: native signal threads call back into managed code |
| `System.Runtime.InteropServices.RuntimeInformation` | 2/2 | 2/2 | 2/2 | RuntimeInformation.OSArchitecture and OSDescription |
| `System.AppDomain` | 1/1 | 1/1 | 1/1 | Environment.CpuUsage and AppDomain.MonitoringTotalProcessorTime |
| `System.IO.Directory` | 4/4 | 1/1 | 1/1 | Directory.CreateTempSubdirectory |
| `System.IO.DriveInfoInternal` | 1/1 | 1/1 | 1/1 | Directory.GetLogicalDrives |
| `System.Random` | 1/1 | 1/1 | 19/23 | Random's seed (Interop.GetRandomBytes) |
| `System.IO.Strategies.UnixFileStreamStrategy` | -/4 | -/0 | -/2 | FileStream.SafeFileHandle, which moves the OS file offset first |

### libSystem.Globalization.Native clusters (the VM loads the library and calls it)

| Owner | natives 10/11 | direct roots 10/11 | with overrides 10/11 | Hook to raise |
|---|---|---|---|---|
| `System.Globalization.CompareInfo` | 9/9 | 8407/9327 | 9507/10670 | CompareInfo's *Core methods (CompareStringCore, IndexOfCore, GetSortKeyCore, ...) |
| `System.Globalization.CultureData` | 8/8 | 8407/9327 | 9507/10670 | CultureData.InitCultureDataCore and GetLocaleInfoCore |
| `System.Globalization.GlobalizationMode` | 2/2 | 8407/9327 | 9507/10670 | GlobalizationMode.Invariant and the ICU load in its Settings |
| `System.Globalization.OrdinalCasing` | 1/2 | 8407/9327 | 9507/10670 | OrdinalCasing.ToUpper |
| `System.Globalization.CalendarData` | 3/3 | 1414/1662 | 9507/10670 | CalendarData.LoadCalendarDataFromSystemCore, GetCalendarsCore and EnumCalendarInfo |
| `System.Globalization.JapaneseCalendar` | 2/2 | 1414/1662 | 9507/10670 | JapaneseCalendar.GetEraInfo |
| `System.Globalization.TextInfo` | 3/3 | 931/1111 | 9507/10670 | TextInfo.ChangeCaseCore |
| `System.TimeZoneInfo` | 3/3 | 754/809 | 9507/10670 | TimeZoneInfo.GetDisplayName and the Windows/IANA id conversions |
| `System.Globalization.Normalization` | 2/2 | 9/9 | 9/9 | String.IsNormalized and Normalize |
| `System.Globalization.IdnMapping` | 2/2 | 6/7 | 6/7 | IdnMapping.GetAscii and GetUnicode |

### libhostpolicy clusters (the VM loads the library and calls it)

| Owner | natives 10/11 | direct roots 10/11 | with overrides 10/11 | Hook to raise |
|---|---|---|---|---|
| `System.Runtime.Loader.AssemblyDependencyResolver` | 2/2 | 1/1 | 1/1 | AssemblyDependencyResolver's constructor, on top of the VM's deps.json reader |
