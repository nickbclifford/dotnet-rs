# Compatibility Notes

`dotnet-rs` runs framework-dependent applications by reading their
`runtimeconfig.json` and `deps.json` files. The explicit `--assemblies` path
remains available for direct assembly-root selection.

In addition to the [managed fixtures](#net-versions), two host applications match
stock `dotnet` in output and exit status.

- The [Newtonsoft.Json application](../crates/dotnet-cli/tests/host_projects/newtonsoft_roundtrip)
  serializes and deserializes an object.
- The [EF Core InMemory application](../crates/dotnet-benchmarks/fixtures/ef_inmemory)
  creates, saves and queries an entity.

A dependency-injection host project (`crates/dotnet-cli/tests/host_projects/dependency_injection`)
is also run as a host rung for dynamic-code changes; its matching output does not prove that the
provider's background compilation succeeded (see [plan 25](plans/25-dynamicmethod-implementation.md)).
Run the host projects with `scripts/diff_run.sh --host` and `DOTNET_RS_BIN` set to a release CLI.

The EF Core work exercised generic method context propagation, reflection and
nullability metadata, by-reference value-type marshalling, and method identity
during query translation. Focused regression fixtures for those runtime fixes
live under `crates/dotnet-cli/tests/fixtures/reflection/`.

## Validated runtime surface

The enabled CLR differential fixtures also validate these runtime behaviors:

- Static `FieldInfo.GetValue`/`SetValue` use initialized static storage for primitive,
  value, reference and native-pointer fields, including generic and thread statics and
  `initonly` checks (`reflection_static_fields_match_dotnet`,
  `pointer_static_fields_match_dotnet`, and `reflection_thread_static_match_dotnet`).
- Event enumeration supports declared and inherited events, visibility and static binding flags,
  accessor methods and `InvokeMember` binding by `add_`/`remove_` names. Attribute-data and
  instantiated event attributes are covered by the reflection fixtures.
- Method bodies expose retained IL bytes, local signatures and exception clauses, including generic,
  pinned and by-reference locals. String fields and properties are visible to reflection
  (`reflection_method_body_matches_dotnet`).
- Registered handlers cover bodiless methods in the loaded `System.Math` and
  `System.MathF` definitions. `math_extern_42` checks deterministic rounding and
  special-value behavior; its `Stopwatch` check is a sanity comparison rather than
  an assertion on elapsed time.
- [Inline arrays](TYPE_RESOLUTION_AND_CACHING.md#resolution--layout--gc) preserve references in
  nested elements across collection, copy by value from static storage and keep the declaring
  type's statics independent of the element count. The [runtime-async fixture](../crates/dotnet-cli/tests/fixtures_net11/async/inline_array_resume_42.cs)
  checks both elements after suspension.
- Both `Array.Fill<T>` overloads and overlapping `Span<T>.CopyTo` paths are exercised.
  Reference-free span elements use `DotnetRs.Internal.Memmove`; reference-containing
  elements use direction-aware typed stores.
- Signed managed byref displacements are exercised below their origin, including
  subtract-and-add-back behavior over arrays, fields and locals. Callee-owned generic
  arguments are exercised through constrained dispatch and native-effect resumption.
- `stdout_before_internal_error_matches_dotnet` compares the guest-output fixture with
  `dotnet`. The debug-only `stdout_is_preserved_on_internal_error_exit_with_pipe_and_file_capture`
  regression verifies the bytes after executor shutdown through both pipe and file
  capture; it does not compare the injected VM failure exit against the CLR's successful exit.
- Under `multithreading`, GC handles are VM-wide, finalizers run on a dedicated finalizer
  thread, and canonical strings and reflection objects keep one identity across threads; see
  [GC and Memory Safety](GC_AND_MEMORY_SAFETY.md#shared-gc-handle-roots).

The implementation paths are in
[`dotnet-intrinsics-core/src/math.rs`](../crates/dotnet-intrinsics-core/src/math.rs),
[`dotnet-assemblies/src/support/Array.cs`](../crates/dotnet-assemblies/src/support/Array.cs),
[`dotnet-assemblies/src/support/Span.cs`](../crates/dotnet-assemblies/src/support/Span.cs),
[`dotnet-value/src/pointer/mod.rs`](../crates/dotnet-value/src/pointer/mod.rs),
[`dotnet-types/src/members.rs`](../crates/dotnet-types/src/members.rs), and
[`dotnet-intrinsics-reflection/src/fields.rs`](../crates/dotnet-intrinsics-reflection/src/fields.rs).

This is compatibility evidence, not a claim of general EF Core or .NET runtime
compatibility. EF Core SQLite, broad framework coverage and networking remain outside the
validated surface. Known gaps are tracked under
[Not yet planned](plans/README.md#not-yet-planned) in the plans README.

## .NET versions

The VM implements the .NET 10 class library boundary. The support library targets `net10.0`
(`crates/dotnet-assemblies/src/support/support.csproj`), and the test and benchmark harnesses
resolve `Microsoft.NETCore.App` 10.x (`find_dotnet_app_path`,
`crates/dotnet-assemblies/src/host.rs`). The CLI uses the framework that the application's
`runtimeconfig.json` names, with the CLR's roll-forward rules.

The [main fixture suite](../crates/dotnet-cli/tests/fixtures/) runs on .NET 10. The
[`test-net11` CI job](CI.md) builds the [runtime-async fixtures](../crates/dotnet-cli/tests/fixtures_net11/)
for `net11.0` with `runtime-async=on` and compares them with `dotnet` 11. Open issues are listed
under ".NET 11 class library" in [Not yet planned](plans/README.md#not-yet-planned).

## Async methods

Compiler-generated state machines run as IL over CoreLib's `Task` and thread pool
([plan 15](plans/15-corelib-task-and-thread-pool.md)).

Runtime-async methods (`MethodImplAttributes.Async`, 0x2000), which most `async` code in the
.NET 11 framework uses, run by suspending and resuming interpreter frames. `AsyncHelpers` is
replaced at its public surface, and none of CoreCLR's continuation internals run
([plan 40](plans/40-runtime-async.md)). A runtime-async callee that is awaited at once runs as an
ordinary callee ([plan 42](plans/42-direct-async-calls.md)), and a call that needs a task creates
an activation only if the body suspends ([plan 43](plans/43-deferred-activation.md)). The
differences from `dotnet` 11.0.1, each described under
[Not yet planned](plans/README.md#not-yet-planned):

- **Type names.** `GetType()` on the task of a method that suspended is CoreLib's
  `AsyncStateMachineBox`, where CoreCLR has `RuntimeAsyncTask`.
- **Stack traces.** After a suspension, a trace shows CoreLib's resumption frames.
- **Awaited delegate and function-pointer calls** run the target directly, where CoreCLR gives it
  a task. A `catch when` filter in the caller can observe the difference.
- **Single-threaded builds** have no thread pool. An await that the pool or a timer completes
  (`Task.Yield()`, `Task.Delay`) stops with an internal VM error.

## Arrays

Arrays of any rank and lower bound work: the `Get`, `Set` and `Address` accessors and both
constructors that the VES supplies, casts and store checks by rank, the `System.Array` and
`Buffer` members, `Array.CreateInstance`, and reflection over the members of an array type
([plan 41](plans/41-array-shapes.md)). Not supported: marshalling a general array through
P/Invoke, `ldftn` or `ldtoken` of an array accessor, and arrays above 0x40000000 elements. The
full list is under "Array gaps" in [Not yet planned](plans/README.md#not-yet-planned).

## Native calls

P/Invoke methods and unmanaged `calli` call native code through `libffi`
(`crates/dotnet-pinvoke`). A thread inside a native call does not hold up a collection or the end
of the process ([plan 44](plans/44-native-call-threads.md)); see
[Native calls](THREADING_AND_SYNCHRONIZATION.md#native-calls) for the mechanism. The differences
from the CLR:

- **Reverse P/Invoke.** Native code cannot call managed code. `&Method` for an
  `UnmanagedCallersOnly` method is an index and not an address, so calling it crashes the
  process.
- **`SetLastError = true`** on a hand-written `DllImport` is ignored. `LibraryImport` stubs work.
- **`ref` and `out` arguments** pass the address of the variable without converting it, so native
  code that writes a 4-byte `BOOL` to an `out bool` overwrites the three bytes after it.
- **`MethodInfo.Invoke`** of a P/Invoke that returns a structure panics.
- **Builds with the `fuzzing` feature** deny native interop.

## Dynamic code and Reflection.Emit

The VM reports `RuntimeFeature.IsDynamicCodeSupported` true and `IsDynamicCodeCompiled` false.
EF Core needs the former. `IsDynamicCodeCompiled` stays false because Newtonsoft's Emit path would
then need `DynamicMethod.InitLocals`, which the recording `DynamicMethod` does not implement.

- **Expression trees** use the Linq interpreter. Generic support-assembly thunks handle up to 16
  parameters without byref, pointer or byref-like types; other shapes use the framework's emitted
  object-array thunk. `CanCompileToIL` stays false because EF InMemory hits an unimplemented
  reflection method when it is true.
- **System.Text.Json** selects its Reflection.Emit member accessor from
  `IsDynamicCodeSupported`, so it runs over `DynamicMethod`
  (`crates/dotnet-cli/tests/fixtures/reflection/json_serializer_poco_42.cs`).
- **`System.Reflection.Emit.DynamicMethod`** uses a recording support-assembly implementation.
  It supports branches, fields, indirect calls, exception regions, generic and nested types,
  byref signatures and modules. Stack traces through dynamic methods are compared with `dotnet`
  (`dynamic_method_stack_trace_matches_dotnet`). Raw `DynamicILInfo` is unsupported, and compiled
  synthetic assemblies are not yet collected (see
  [Not yet planned](plans/README.md#not-yet-planned)). See
  [plan 25](plans/25-dynamicmethod-implementation.md).
- **`AssemblyBuilder`, `TypeBuilder` and `ModuleBuilder`** are not supported and not planned.

## Wait handles

Unnamed `ManualResetEvent`, `AutoResetEvent`, `EventWaitHandle`, `Mutex` and `Semaphore` objects
are VM-owned, and `WaitOne`, `WaitHandle.WaitAny`, `WaitHandle.WaitAll` and
`WaitHandle.SignalAndWait` work across them, with timeouts. The differences from the CLR:

- **Named objects.** A `Mutex` or `Semaphore` constructed with a non-empty name, and their
  `OpenExisting`/`TryOpenExisting` methods, throw `PlatformNotSupportedException`. The CLR
  supports named mutexes on every platform and named semaphores on Windows. Named events are not
  implemented either.
- **Abandoned mutexes.** A mutex is not released when its owning thread exits, and no wait
  throws `AbandonedMutexException`; a later waiter blocks or times out.
- **`SignalAndWait`** signals and then waits as two steps, not atomically.
- **Without `multithreading`**, an infinite wait on an unavailable object reports a host
  deadlock, because no other thread can signal it.

See [Wait handles](THREADING_AND_SYNCHRONIZATION.md#wait-handles) for the mechanism.

## Process behavior

- **Program arguments.** The CLI accepts none for the program. `Main(string[] args)` receives
  the CLI's own arguments (the path of the DLL, and `-a <folder>` if given), where `dotnet` passes an empty array, and
  `Environment.GetCommandLineArgs()` is empty.
- **Unhandled exceptions.** The VM raises `AppDomain.UnhandledException` on the throwing thread,
  runs that thread's `finally` blocks, reports the exception and exits with status 1. The CLR
  reports the exception before the `finally` blocks and aborts with status 134. A handler or a
  `finally` block that calls `Environment.Exit` sets the status on both.
- **Thrown objects that are not exceptions** are wrapped in a `RuntimeWrappedException`, as the
  CLR does for C# assemblies. The VM does not read `RuntimeCompatibility`, so an assembly that
  sets `WrapNonExceptionThrows = false` gets the wrapper too.
- **`AppDomain.ProcessExit`** is raised by `Environment.Exit` only, not when `Main` returns.
- **`Environment.FailFast`** returns to its caller.
- **Culture.** Globalization is invariant: `CultureInfo.CurrentCulture` is the invariant culture
  whatever `LANG` says.

## Remaining boundaries

A managed call chain is limited to 100,000 frames per execution segment (`MAX_CALL_DEPTH` in
[`dotnet-vm-data/src/stack.rs`](../crates/dotnet-vm-data/src/stack.rs)); frames live on the heap,
so the limit is a frame count and not a native stack size. The call that would exceed it fails
with the fatal host error `ExecutionError::StackOverflow`. No managed `StackOverflowException` is
thrown and no `catch`, filter or `finally` runs, as in the CLR. The CLI prints `Stack overflow.`
to stderr and exits with status 134, the status a shell reports for a CLR process aborted by
stack exhaustion. The CLR's own limit depends on the thread's native stack size and each frame's
size, so a program can overflow at a different depth here than under `dotnet`.

Without `multithreading`, a finalizer runs in a separate managed segment with its own stable
`Thread` identity and logical monitor/initializer owner key; arena allocation identity and pointer
serialization are unchanged. Automatic finalizers are deferred while the interrupted thread owns a
monitor or has an initializer claim, then retried at later safepoints. A long-held monitor can
therefore delay automatic finalization until it is released. `GC.WaitForPendingFinalizers` forces
processing; if a finalizer needs a monitor or type initializer held by the waiting caller, the VM
reports a single-threaded deadlock rather than suspending and resuming the caller through a
scheduler.

Managed byref displacements use a signed 32-bit compact range, so positive
displacements above `i32::MAX` are not representable. A negative displacement may
be formed and carried, but an access still has to resolve within its live owner's
range; out-of-range dereferences are rejected. See
[`ManagedPtr::checked_offset`](../crates/dotnet-value/src/pointer/mod.rs) and
[`ManagedPtr::checked_byte_offset`](../crates/dotnet-value/src/pointer/mod.rs).

For [block copies](GC_AND_MEMORY_SAFETY.md#how-references-are-recorded), the VM can check
reference slots only where it knows the layout. A raw address obtained with `conv.u` can
lose that information. Byte fills and `initblk` have separate paths.

The Math coverage walk
checks handler registration for loaded bodiless methods; the differential fixture
does not assert arbitrary transcendental last-bit results across platforms.
