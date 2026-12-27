# System.Private.CoreLib 10.0.16 vs 11.0.1 against the dotnet-rs intercepted boundary

Assemblies: `Microsoft.NETCore.App` 10.0.16 and 11.0.1. The repo's audits pin 11.0.0. Method counts (41,569 and 44,951)
equal those the repo's boundary survey records for 10.0.14 and 11.0.0; I did not diff 11.0.0 against 11.0.1.
Nothing was executed: every runtime consequence below is **inferred** from IL plus the Rust source. IL facts are observed.

Rust paths are relative to `crates/`. Line numbers are from the uncommitted working tree on
2026-12-26/27 (it was being edited at the time). The comparison used a throwaway metadata and
IL reader that decoded every method body in both versions; its scripts and raw output were not kept.

Classes: (a) already in the audit lists; (b) a break the audit would catch; (c) nothing catches it. For (c) I say whether
the failure is silent (wrong value) or loud (error, hang) at run time.

## Findings that need work

### F1. Framework async methods are runtime-async in 11 (c; partly silent)
- `MethodImplAttributes.Async` (0x2000) means the signature says `Task`/`Task<T>`/`ValueTask[<T>]` while the IL returns
  nothing/`T`. Framework methods carrying it: 10 in 10.0.16 (all CoreLib `AsyncHelpers`), **901 in 11.0.1**.
  CoreLib 101 (27 `AsyncHelpers`, 74 others), System.Private.Xml 310, Net.Http 119, IO.Compression 82, Formats.Tar 39,
  Net.Mail 36. State-machine attributes in CoreLib fell from 71 to 5. (`ra.py`; about 20 facade DLLs per major did not parse.)
- CoreLib examples, same signature in both majors, compiler state machine in 10 and 0x2000 in 11:
  `StreamReader.ReadToEndAsyncInternal(CancellationToken) : Task<string>`, `ReadLineAsyncInternal`,
  `File.InternalReadAllTextAsync`, `StreamWriter.WriteAsyncInternal`, `Stream.<CopyToAsync>g__Core`,
  `BufferedStream.DisposeAsync : ValueTask`, `SemaphoreSlim.WaitUntilCountOrTimeoutAsync : Task<bool>`.
- No registration is affected; the VM ignores the flag. No Rust source handles impl flag 0x2000 (grep), and
  dotnetdll 0.5.1 `resolution/read.rs:1095-1123` does not decode it.
- Consequence in `return_frame` (`dotnet-vm/src/stack/context.rs`, about 887-920): a `Task<T>`/`ValueTask<T>` body leaves one
  value, the shape check passes, and the raw `T` is returned as the task (**silent**). A `Task`/`ValueTask` body leaves none and
  hits "managed return result shape mismatch" (loud). Incomplete awaits end at `AsyncHelpers.TailAwait`/`AsyncSuspend`, whose IL
  only throws `UnreachableException`.
- User code built for net10.0 keeps its state machines. A grep of the fixtures for the StreamReader/StreamWriter/File async and
  contended SemaphoreSlim APIs found none, which would explain why the recorded 11.0.0 sweep passes.

### F2. `Math.Round(x, digits)` reaches a self-recursive `Fma.IsSupported` in 11 (c; loud or a hang)
- 10: `System.Math::Round(double, int, MidpointRounding) : double` scales by a power-of-ten table.
  11: same signature, calls the new `System.Number::TryRoundToDecimalDigitsFast(double, int, MidpointRounding, double&) : bool`,
  whose first instruction is `call X86.Fma::get_IsSupported()`. `MathF.Round(float, int, MidpointRounding)` does the same;
  `Half.Round` with digits goes through `MathF`.
- `Fma::get_IsSupported()` is `call self; ret` in both majors and has no handler (`dotnet-vm/src/intrinsics/cpu_intrinsics.rs`
  registers other ISAs). Its `[Intrinsic]` is on the **type**, while `classify_intrinsic_with_signature`
  (`dotnet-vm/src/intrinsics/metadata.rs:137-198`) reads method attributes only, so it classifies as ordinary IL and recurses.
  I found no guest stack-overflow limit in a grep.
- `double.DegreesToRadians`/`RadiansToDegrees` reach the same call in 11 through `Double::MultiplyWide` -> `MultiplyRoundoff`.
- No fixture or benchmark source calls `Math.Round` with digits (grep).
- The audit has the same blind spot: `non_runnable_public_intrinsics_are_handled` also looks at method attributes only. 56
  self-calling `get_IsSupported` have no handler in 10 and 58 in 11 (11 adds `Avx512Bmm` and `Avx512Bmm/X64`).
- **Pre-existing in both majors, same shape:** `BitOperations.PopCount(ulong)` (`Popcnt/X64`) and `TrailingZeroCount(ulong)`
  (`Bmi1/X64`). In 10 only, `Math.BigMul(ulong, ulong, out ulong)` (`Bmi2/X64`); 11 uses `X86Base/X64`, which is hooked.
- Cheapest check, and the one that would refute this: run `BitOperations.PopCount(ulong)` on 10. If it works, a mechanism I did
  not find handles these and F2 falls. Fix: treat type-level `[Intrinsic]` self-calling `IsSupported` as false, and audit it.

### F3. Wait handles other than single-event waits (c; incomplete in both majors, new failure mode in 11)
- 10 implements Mutex/Semaphore/WaitAny/WaitAll over Kernel32-style QCalls, which the VM does not have. 11 replaces them with
  managed `System.Threading.WaitSubsystem`, whose handles are GCHandle pointers.
- The VM hooks only `EventWaitHandle.CreateEventCore(bool, EventResetMode)`, `Set()`, `Reset()`, `Set(SafeWaitHandle)` and
  `WaitHandle.WaitOneCore(nint, int, bool)` (`dotnet-intrinsics-threading/src/events.rs:41,130,134,138,167`). Its handles are
  small event ids.
- In 11, `new Mutex()`/`new Semaphore()` can build a WaitSubsystem handle and `WaitOne` then passes it to the VM: "unsupported
  wait handle" (`dotnet-vm/src/stack/native_effects.rs:4027`), or the wrong event if the value collides with an id.
- In 11, `WaitAny`/`WaitAll`/`SignalAndWait` on VM events pass the id to `HandleManager.FromHandle` ->
  `GCHandle.FromIntPtr(id).Target`: an invalid or unrelated handle. In 10 these fail at the missing QCall.

### F4. `LowLevelMonitor.Initialize()` no-op has a different caller (c)
- `void System.Threading.LowLevelMonitor::Initialize()`, same signature, `dotnet-intrinsics-threading/src/low_level_lock.rs:13`.
- In 10 its only caller is `LowLevelLock`, whose operations are hooked, so the native monitor is never used. In 11 its only
  caller is `WaitSubsystem/ThreadWaitInfo::.ctor`, which then uses the monitor natively. The no-op leaves it uncreated, so the
  native call gets a null handle. Reached by the F3 paths.

### F5. New `Interlocked.CompareExchange(int*, int, int) : int` shares a hooked key (c; not reached today)
- Absent in 10. New, internal and self-calling in 11. It shares key `CompareExchange#3:S`.
- In the current tree it is unhooked: the uncommitted filter in `dotnet-macros/src/lib.rs` requires generic arity 1 for
  `CompareExchange<T>` (`interlocked.rs:33`). Without that filter it is claimed and `resolve_atomic_ref_target_type`
  (`dotnet-intrinsics-threading/src/atomic_dispatch.rs:29`) panics because the parameter is not a `Ref`.
- Its only callers are `ObjectHeader` methods that are hooked, or called only from hooked ones.

## Q1. Registered targets present in one major only
All CoreLib cases are in `MAJOR_SPECIFIC_ENTRIES` (`dotnet-vm/src/intrinsics/metadata.rs`, 19 entries): class (a).

| 10 | 11 | Registration |
|---|---|---|
| `Monitor::TryEnter_FastPath(object) : bool` | gone; `ObjectHeader::AcquireThinLock(object) : void` | `dotnet-intrinsics-threading/src/monitor.rs:59`, `:251` |
| `Monitor::TryEnter_FastPath_WithTimeout(object, int) : EnterHelperResult` | gone; `ObjectHeader::TryAcquireThinLock(object, int) : bool` | `monitor.rs:266`, `:267` |
| `Monitor::IsEnteredNative(object) : bool` | gone; `ObjectHeader::IsAcquired(object) : bool` | `monitor.rs:362`, `:363` |
| (none) | `ObjectHeader::Release(object) : void` | `monitor.rs:18` |
| (none) | `ManagedThreadId::get_Current()`, `get_CurrentManagedThreadIdUnchecked() : int` | `dotnet-vm/src/intrinsics/gc.rs:94`, `:95` |
| `ThreadPool::RequestWorkerThread() : void` | `EnsureWorkerRequested() : void` | `pool.rs:15`, `:16` |
| `ThreadPool::GetOrCreateThreadLocalCompletionCountObject() : object` | `...CountNode() : ThreadInt64PersistentCounter/ThreadLocalNode` | `pool.rs:25`, `:39` |
| `ThreadPool::NotifyWorkItemComplete(object, int) : bool` | `(ThreadLocalNode, int) : bool` | `pool.rs:51`, `:52` |
| (none) | `ThreadPool::YieldFromDispatchLoop(int) : bool` | `pool.rs:69` |
| `MulticastDelegate::Equals(object)`, `GetHashCode()` | overrides removed; `Delegate` has them | `dotnet-intrinsics-delegates/src/operations.rs:115`, `:200` |
| (none) | `X86.AvxVnni/V512::get_IsSupported() : bool` | `cpu_intrinsics.rs:133` |

- Not listed: `RuntimeType::GetNullableUnderlyingType() : Type` (11 only), registered at
  `dotnet-intrinsics-reflection/src/types/mod.rs:155` and handled.
- Return types are not checked by the key, filter or audit. The one CoreLib mismatch is `TryEnter_FastPath_WithTimeout`,
  registered `bool` but `EnterHelperResult` in 10. It predates 11.
- Five registrations target other assemblies (System.Text.Json `JsonConverter`/`JsonConverter<T>.Type`; System.Linq.Expressions
  `DelegateHelpers` x2 and `LambdaExpression.CanCompileToIL`). All five exist with the same signature in both majors.
- The uncommitted filter drops the `<TValue, TNegator>` search workers, `IndexOf<T>`/`LastIndexOf<T>` over a value span,
  `SequenceCompareTo<T>` and the sign-variant `Interlocked` overloads, identically in both majors. The `Interlocked` ones have
  managed bodies that forward to hooked overloads.

## Q2. Hooked targets whose key still resolves
554 CoreLib targets exist in both majors: 521 have identical IL, flags and parameters, 33 differ (`q3.txt`).

- **SpanHelpers:** every hooked search, compare, `Fill<T>`, `CountValueType<T>`, `ContainsValueType<T>`, `SequenceEqual(byte&,
  byte&, nuint)` and char/byte `IndexOf`/`LastIndexOf`/`SequenceCompareTo` body is identical. Length units (elements vs bytes)
  did not change.
- **`SpanHelpers::Memmove(byte&, byte&, nuint)`** (`dotnet-intrinsics-unsafe/src/buffer.rs:100`) and
  **`ClearWithoutReferences(byte&, nuint)`** (`buffer.rs:186`) differ only in the native tail call: `Buffer.MemmoveInternal`/
  `ZeroMemoryInternal` became `SpanHelpers.MemmoveNative`/`ZeroMemoryNative` (QCalls `memmove`/`memset`). Hooked, so no effect.
- **Identical:** `Buffer::Memmove<T>`, `Marvin::GenerateSeed`, all hooked `RuntimeHelpers`, `String::FastAllocateString`,
  `CopyStringContent`, `GetRawStringData`, `UnicodeUtility`, `GCHandle`, `DependentHandle`.
- **Not registered, so no hook to break:** `Text.Ascii`, `Utf8Utility`, `InvariantModeCasing`, `ComparerHelpers`.
- **Default comparers:** `EqualityComparer<T>`/`Comparer<T>` `.cctor` now call a new private `[Intrinsic] Create()` whose body is
  the old inline sequence. `ComparerHelpers.CreateDefault*` are identical. No effect.
- **New callers of hooked helpers** (`hooks.txt`), same contract: `LastIndexOfChar`, `LastIndexOfAnyChar`,
  `String.CompareOrdinalHelper(string, string)`. `Span.ToArray` no longer calls `Buffer.Memmove<T>` directly. I found no path
  that newly bypasses a hook, apart from F3 and F4.
- **`AppContext::GetData(string)`** (`app_context.rs:55`, always null) hides a new lazy lookup of host properties through QCall
  `AppContext_TryGetHostPropertyValue`. The result is null in both majors.
- Other differing bodies are internal refactors behind full replacements: `Monitor`, `LowLevelLock`, `EventWaitHandle`,
  `Thread.Join(int)`/`SpinWait`, `Delegate` equality and target, `String.Substring`, `Span(void*, int)`,
  `Environment.get_CurrentManagedThreadId` (InternalCall in 10, IL in 11; `gc.rs:93`).

## Q3. New native and bodyless methods in 11
InternalCall+QCall went from 561 to 528: 36 added, 69 removed, none of the 36 hooked. Many re-sign an existing entry point.
Full list with callers: `q4.txt`. A QCall fails with `DllNotFoundException` (`dotnet-pinvoke/src/call.rs`, about 902). All are
class (c), since no audit covers new natives, and all are loud.

- Static reach analysis (`reachc.txt`) lists 32 unhandled natives that some public method reaches in 11 but not in 10. It
  over-approximates and ignores virtual dispatch. I confirmed one by reading, `AppDomain.FirstChanceException` add ->
  `AppContext_SetFirstChanceExceptionHandler`, and did not triage the rest.
- New entry points with no handler: `Array_Ctor`, `Delegate_CreateMethodInfo`, `Delegate_GetMethodDesc`,
  `RuntimeTypeHandle_MakeFunctionPointer`, `RuntimeTypeHandle_AllocateTypeAssociatedMemoryAligned`,
  `RuntimeMethodHandle_GetNativeCode`, `RuntimeMethodHandle.IsAsyncMethod`/`IsCollectible`, `RuntimeAssembly.GetIsCollectible`,
  `MarshalNative_HasLayout`, `StubHelpers_CreateLayoutClassMarshalStubs`, `ObjectHeader_GetOrCreateLockObject`,
  `ObjectHeader.GetLockHandleIfExists`, `ThreadNative_Set/ClearWaitSleepJoinState`, `AsyncHelpers_AddContinuationToExInternal`,
  `TypeMapLazyDictionary_FindPrecached*` x2, `X86Base_CpuId`.
- `docs/plans/README.md` (about 265-290) already records memmove/memset, `Array_Ctor`, the delegate QCalls and
  `SystemNative_LowLevelFutex_*`.
- Self-calling `[Intrinsic]` methods new in 11: `AvxVnni/V512` operations (in `KNOWN_GAPS`, class a), `Avx512Bmm` (missed by the
  audit, see F2; no CoreLib callers), internal `X86Base/X64.BigMul` x2 (guarded by the hooked `IsSupported`), and F5.
- 11 also imports about 30 new `libSystem.Native` functions and `GlobalizationNative_InitOrdinalLowerCasingPage`. They need the
  11 native libraries next to the 11 CoreLib. I did not check library selection.

## Q4. Layout and virtuals
- **Unchanged fields:** String, Span/ReadOnlySpan, Exception, ArgumentException, TypeInitializationException, RuntimeType and the
  Runtime*Handle structs, Nullable, Pointer, AssemblyName, RuntimeAssembly, EnumInfo`1, MethodTable, RawArrayData, GCHandle,
  SafeHandle, WaitHandle, Task`1, ValueTask, Memory, Vector128/256, List, Dictionary. Every field I found Rust reading by name is
  in this set.
- **Changed:** Delegate gains `_helperObject`, `_extraData` and loses `_methodBase`; MulticastDelegate loses `_invocationList`,
  `_invocationCount`. VM delegates use the support stub's layout. Thread gains `_waitInfo`, `_joinEvent`. Lock, LowLevelLock,
  ThreadPoolWorkQueue and GCMemoryInfoData changed; Task gains two statics. A string grep found no Rust reader of these.
- **New virtuals:** `Type.GetNullableUnderlyingType()` (handled), `Type.MakeFunctionPointerType(Type[], bool)`,
  `ConstructorInfo.GetGenericArguments()`, `ILGenerator.EmitCalli(Type)` (the last three have no support override).
- `Type.get_ContainsGenericParameters` now also inspects function-pointer types. The other changed reflection base bodies I read
  only replace `Type.EmptyTypes` with `Array.Empty<Type>()`.
- RuntimeType members that CoreLib reaches with neither stub nor hook: 30 in both majors, none new.
- Stubbed types: `MemoryExtensions` has 11 new public overloads in 11 (`Min`, `Max`, `*WhiteSpace`, `To*Ordinal`). They are not in
  the stub and fall back to CoreLib. Their fallback was not checked.

## Not covered
- Nothing was run on either major, so F1-F5 have no runtime confirmation.
- `[Stub]`/`DotnetRs.*` registrations were not matched against `support.dll`. `SignatureHelper`'s stub was not compared.
- `regs.py` found 636 registrations against 648 raw `dotnet_intrinsic(` text matches; the difference is not itemised.
- Assemblies other than CoreLib were checked only for 0x2000 and the five registrations above.
