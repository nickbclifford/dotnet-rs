# Implementation surface versus ECMA-335 and the BCL

Survey of 2026-12-15, on `main` at 046dd96e. It measures where dotnet-rs cuts into the shared
class library: every `#[dotnet_intrinsic]` registration, every InternalCall extern in the support
assembly, and the BCL's own runtime-facing seams (InternalCall, QCall, `[Intrinsic]`, and the
public abstract types each runtime subclasses privately). The inventories and probes below are historical;
current dispositions follow the relevant findings.

## Sources and method

- CoreLib metadata from `System.Private.CoreLib.dll` 10.0.14 (41,569 methods) and 11.0.0 (44,951),
  read with a `System.Reflection.Metadata` scanner. For each method the scanner records access,
  type visibility, body kind (IL, InternalCall, QCall, P/Invoke, runtime, abstract), `[Intrinsic]`,
  and for `[Intrinsic]` methods what the IL fallback does: real code, calls itself (only correct if
  the JIT expands it), or throws.
- Runtime partitions from a dotnet/runtime clone at f5645e2af5f (2026-06-12):
  `src/libraries/System.Private.CoreLib` (shared, runtime-neutral), and the CoreCLR, Mono and
  NativeAOT partitions. A member implemented in all three runtime partitions is what every runtime
  supplies; a member only in the CoreCLR partition is CoreCLR's private business.
- The registry: 644 `#[dotnet_intrinsic]` attributes, 637 excluding the `dotnet-macros` test
  fixtures. Lookup builds one key from the canonical declaring type, member name, arity and
  static flag (`crates/dotnet-vm/src/intrinsics/mod.rs:295`); parameter types matter only through
  `select =` filters. Registration keys are taken verbatim from the attribute string
  (`crates/dotnet-vm/build_support/codegen.rs:43`).
- The support assembly as built (`support.dll`, 41 types, 113 InternalCall externs, 12
  `[Stub(InPlaceOf = ...)]` replacements).
- ECMA-335 6th edition, via the ecma-search index.
- Behaviour probes: small C# programs run on the CLR (10.0.14) and on
  `target/vm-profiler/debug/dotnet-rs`, one process per case where a failure is fatal.

## What ECMA-335 asks of the VES

The standard's contract with a runtime is narrow:

- Special types the VES synthesizes: delegate `.ctor`/`Invoke`/`BeginInvoke`/`EndInvoke` declared
  `runtime managed` (II.14.6), and array constructors and `Get`/`Set`/`Address` (II.14.2).
- `internalcall` "specifies that the method body is provided by this CLI ... It shall not be applied
  to methods that are intended for use across implementations of the CLI" (II.15.4.3.3). Every
  InternalCall and QCall in CoreLib is therefore CoreCLR's private contract by definition, while the
  support assembly's own externs are the use the standard intends: our library, our CLI.
- `IntrinsicAttribute` is not in the standard. It only lets a JIT replace a body; the VM already
  documents this at `crates/dotnet-vm/src/intrinsics/metadata.rs:180`.
- The Kernel Profile needs only an opaque `System.Type` that carries a name (IV.4.1.3). Member
  enumeration, invocation and the rest of reflection belong to the separate Reflection Library.

Everything beyond delegates, arrays and that opaque `Type` is a choice about where to cut into
CoreCLR's CoreLib. The partitions in dotnet/runtime show where the other two runtimes cut.

## Inventory

Registration liveness over the 637 non-test registrations, checked against CoreLib 10 and 11, the
support assembly, `System.Linq.Expressions` and `System.Text.Json`:

| State | Count |
|---|---|
| Resolves on both 10 and 11 | 564 |
| Resolves on 10 only (CoreCLR internals .NET 11 removed) | 7 |
| Resolves on 11 only (the intercepts added in 046dd96e) | 11 |
| Can never match | 55 |

The 530 registrations that resolve to a CoreLib method, by declared visibility and body kind:

| Visibility | Body | JIT `[Intrinsic]` | Count |
|---|---|---|---|
| public | IL | no | 164 |
| public | IL | yes | 150 |
| internal | IL | no | 103 |
| public | InternalCall | yes | 47 |
| internal | InternalCall | no | 22 |
| internal | IL | yes | 15 |
| public | abstract | | 11 |
| public | InternalCall | no | 9 |
| internal | QCall | | 9 |

The same 530, by the partitions that implement the member:

| Visibility | shared only | shared + CoreCLR | all three runtimes | CoreCLR only | CoreCLR + NativeAOT | CoreCLR + Mono | not found by name |
|---|---|---|---|---|---|---|---|
| internal | 50 | 34 | 34 | 15 | 5 | 4 | 7 |
| public | 252 | 59 | 63 | 0 | 0 | 1 | 6 |

Most registrations replace public, runtime-neutral code (252 in shared). The fragile set is small
and identifiable: the 15 CoreCLR-only internals (`DependentHandle.Internal*` ×7,
`Exception.GetMessageFromNativeResources`, `IsImmutableAgileException`,
`PrepareForForeignExceptionRaise`, `Thread.InternalFinalize`, `GC.GetMemoryInfo`,
`MethodTable.GetPrimitiveCorElementType`, `Debugger.LogInternal`,
`ObjectHeader.TryAcquireThinLock`), plus the 9 two-runtime internals. All 27 .NET 11 failures fixed
in 046dd96e came from this class.

CoreLib's own runtime-facing populations and how many we register:

| Population | .NET 10 | .NET 11 |
|---|---|---|
| InternalCall methods, registered / total | 79 / 204 | 75 / 200 |
| QCall P/Invokes, registered / total | 9 / 357 | 7 / 328 |
| `[Intrinsic]` methods, registered / total | 243 / 2,876 | 245 / 3,127 |
| `[Intrinsic]` with self-calling IL | 31 | 37 |

Raw InternalCall coverage understates what works. `RuntimeTypeHandle`, `RuntimeMethodHandle`,
`RuntimeFieldHandle`, `Delegate`, `Array` and `RuntimeType` are replaced wholesale by support
stubs, so their 50-odd icalls are never reached, and `MetadataImport` (22 icalls) is reached only
from CoreCLR reflection internals the stubs replace.

Data coupling outside the registry is small. Rust code names 11 internal CoreLib types as string
literals (`System.RuntimeType`, `Exception+DispatchState`, `LowLevelLock`, `Marvin`,
`RawArrayData`, `RawData`, `Reflection.RuntimeAssembly`, `MethodTable`, `ByReference`,
`ThreadPoolWorkQueue`, `IntrinsicAttribute`) and reads about ten private fields:
`String._firstChar`, `Exception._message`/`_innerException`/`_stackTraceString`,
`ArgumentException._paramName`, `TypeInitializationException._typeName`,
`Reflection.Pointer._ptr`/`_ptrType`, `Nullable<T>.hasValue`/`value`, `TypeDelegator.typeImpl`.
Those are layout facts the three runtimes share, apart from `typeImpl` (see F3).

## Findings

### F1. 55 registrations can never fire, and nothing checks keys

**Disposition:** Closed by [the registry boundary work](../38-intrinsic-registry-boundary.md).
Dead aliases were removed and `registration_keys_resolve` checks each generated candidate, selector
and handler against .NET 10 metadata; one CI lane also checks the pinned .NET 11 metadata. A local
rehearsal with .NET 10.0.14 and the extracted 11.0.0 pack checked 616 registrations on each major.

| Cause | Count | Examples |
|---|---|---|
| `System.RuntimeType` or `RuntimeTypeHandle` member that exists neither in CoreLib nor in the stub | 16 | `RuntimeType::GetIsValueType`, `get_IsInterface`, `GetName`, `GetAssembly`, `RuntimeTypeHandle::GetActivationInfo/5` |
| `DotnetRs.MethodInfo`/`ConstructorInfo` member the support class does not declare | 15 | `DotnetRs.MethodInfo::get_ReturnType`, `GetAttributes`, `get_IsGenericMethod`, `CreateDelegate` |
| Keyed to a stub's own name (`DotnetRs.RuntimeType::...`); lookup always uses the canonical `System.RuntimeType` | 14 | `DotnetRs.RuntimeType::ToString`, `MakeArrayType`, `GetCustomAttributes` |
| CoreCLR-private name gone from both 10 and 11 | 6 | `Monitor::ReliableEnter`, `GCHandle::InternalAddrOfPinnedObject`, `Exception::GetStackTracesDeepCopy` |
| Keyed to a base type that does not declare the member | 4 | `MethodInfo::get_Name` (declared on `MemberInfo`), `Type::get_Name` |

49 of the 55 are in `dotnet-intrinsics-reflection`, mostly in the alias lists on
`runtime_type_intrinsic_call` (`crates/dotnet-intrinsics-reflection/src/types/mod.rs:78`), where one
handler is registered under `System.Type::X`, `System.RuntimeType::X`, `System.RuntimeType::GetX`
and `DotnetRs.RuntimeType::X` in the hope that one matches. A name that matches nothing is silently
inert (`codegen.rs` emits it, lookup never produces its key).

The module docs at `crates/dotnet-vm/src/intrinsics/mod.rs:116` describe a "Check
VirtualOverride intrinsics" step inside `resolve_virtual_method`. That step no longer exists:
virtual resolution (`crates/dotnet-runtime-resolver/src/methods.rs:426`) runs first and the
registry is consulted on the resolved method.

### F2. Support-assembly externs with no handler

**Disposition:** The support InternalCall audit requires handlers and the missing handlers were
implemented. `EventInfo`-backed queries and event invocation are explicitly deferred to
[reflection object modeling](../39-reflection-object-model.md); other supported query and invocation
paths have differential fixtures. Method implementation flags use raw MethodDef bits for application
and support metadata, retaining the decoded fallback for synthetic methods; the fixture checks the
`AggressiveInlining | AggressiveOptimization` value.

Of the 113 InternalCall externs in `support.dll`, 19 have no registration under the key lookup would
build. Probing each on the VM, 5 are harmless because an intercepted caller never reaches them
(`MethodInfo.GetMethodFlags` sits behind an intercepted `get_Attributes`). The other 14 fail on
ordinary public API:

| Public API (CLR result) | VM result |
|---|---|
| `Type.AssemblyQualifiedName` | no body: `DotnetRs.RuntimeType.GetQualifiedName` |
| `Type.GetMembers(flags)` | no body: `GetMembers` |
| `Type.GetEvent`, `GetEvents` | no body |
| `Type.GetNestedType`, `GetNestedTypes` | no body |
| `Type.GUID` | no body: `GetGuid` |
| `Type.InvokeMember` | no body |
| `Type.IsCOMObject` | no body: `IsCOMObjectImpl` |
| `MethodInfo.GetMethodImplementationFlags` | no body |
| `MethodInfo.ReturnTypeCustomAttributes` | no body: `GetReturnTypeAttributes` |
| `ConstructorInfo.GetMethodImplementationFlags` | no body |
| `RuntimeMethodHandle.GetFunctionPointer` | no body |
| `EqualityComparer<SomeEnum>.Default.Equals` | `InvalidCastException` |

"No body" is the fatal `Not implemented: no body in executing method`, not a catchable exception.

### F3. The reflection object model does not match the runtimes' class shapes

**Disposition:** [Plan 39](../39-reflection-object-model.md) addresses these shapes and dispatch
boundaries. The table and registration inventory below record the original survey observations.

All three runtimes implement the reflection abstractions with private subclasses:
`RuntimeType : TypeInfo`, `RuntimeMethodInfo`, `RuntimeConstructorInfo`,
`RuntimeFieldInfo`/`RtFieldInfo`, `RuntimePropertyInfo`, `RuntimeEventInfo`,
`RuntimeParameterInfo`, `RuntimeAssembly`, `RuntimeModule`, `RuntimeCustomAttributeData`. CoreCLR and
Mono add `RuntimeMethodBody`, `RuntimeLocalVariableInfo` and the Emit builders. The support
assembly follows this pattern for most types, using overrides that call private InternalCall
externs (`DotnetRs.MethodInfo`). Where it departs from the pattern, probes show the difference:

| Probe | CLR | VM |
|---|---|---|
| `typeof(string) is TypeInfo` | True | False: `DotnetRs.RuntimeType : Type`, not `TypeInfo` |
| `ReferenceEquals(t.GetTypeInfo(), t)` | True | False: `GetTypeInfo` wraps in a `TypeDelegator`, which is why reflection code reads `TypeDelegator.typeImpl` |
| `t.GetType().FullName` | `System.RuntimeType` | `DotnetRs.RuntimeType` |
| `typeof(P).Assembly.GetType()` | `RuntimeAssembly` | CoreCLR's own internal `RuntimeAssembly`, kept alive by 4 intercepts on its members, while every other reflection object is a `DotnetRs.*` type |
| `GetEvent("Ev")` | `RuntimeEventInfo` | fatal (no `EventInfo` implementation) |
| `GetCustomAttributesData().Count` | 3 | 0 (hard-coded empty list) |
| `GetMethodBody()` | body of 589 bytes | `InvalidOperationException` |
| `typeof(string).GetField("Empty")`, `GetFields().Length`, `GetProperty("Length")` | field, 1, property | null, 0, null |

33 registrations intercept virtual members on the public abstract bases themselves (`Type` 20,
`MethodBase` 8, `MethodInfo` 4, `Assembly` 1). Because the registry runs after virtual resolution,
each one fires for every subclass that does not override the member: the support classes, and also
user or library subclasses (`TypeDelegator`, Emit types, Newtonsoft-style wrappers), which should
see the BCL base behaviour. An override on the support subclass gives the same behaviour to our
objects only.

### F4. `[Intrinsic]` and fallback gaps

**Disposition:** The public intrinsic audit checks .NET 10 and, in one CI lane, .NET 11 metadata.
The local pack rehearsal checked 107 and 112 candidates respectively, including property accessors.
C# extension-block grouping types carry throw-only declaration markers; their callable
implementations on the outer type are audited. Exactly four .NET 11 ISA gaps are listed by name.
`ConvertToIntegerNative<T>` routes non-primitive destinations through CoreLib
`ConvertToInteger<T>`, which calls the destination's `CreateSaturating`. Fixtures cover in-range
`Int128`, `UInt128` and `BigInteger` inputs for both precisions and selected non-primitive
exceptional inputs. No .NET 11 fixture execution is implied.

The VM correctly refuses to run `[Intrinsic]` bodies that only call themselves. The public gaps
listed here are now handled by registered reciprocal/reciprocal-sqrt estimate and `MultiplyAddEstimate`
handlers for both precisions, generic `ConvertToIntegerNative<T>` handlers, and Acquire/Release
`Volatile` barriers. `Unsafe.Unbox<T>` returns a typed, rooted managed reference after box validation;
both `Unsafe.Copy` directions use typed memory reads/writes so embedded references retain GC tracing
and write barriers. Differential fixtures cover approximation tolerances, defined conversions,
alias mutation, invalid boxes, typed copies and publication with `Thread.Join` synchronization. The
metadata audit exercises .NET 10 and explicitly selected .NET 11 metadata, and distinguishes these
gaps from managed fallbacks and conditional validation throws.

The remaining named non-runnable public candidates are four .NET 11
`AvxVnni.V512.MultiplyWideningAndAdd` and `MultiplyWideningAndAddSaturate` overloads. They are listed by exact signature in the
metadata audit because the VM does not implement architecture-specific vector ISA expansion; they
are outside this slice's scalar math/numeric boundary.

### F5. Intercept altitude: public API reimplemented above a cross-runtime seam

**Disposition:** `Enum.GetEnumInfo<TStorage>` now supplies typed, cached metadata to shared
CoreLib formatting and parsing. The retained direct `Enum.ToString()` handler uses that cache and
matches CoreLib's alias selection; its cost and the maintainer's decision are in the
[measurement](38-enum-formatting.md). Non-generic parsing and boxing use the shared paths with
support for `IsActualEnum` and `Enum.InternalBoxEnum`. Remaining `Type` enum-reflection gaps are
listed in the [plans README](../README.md). The following description is the original finding.

`Enum.ToString()` is intercepted and reimplemented in Rust
(`crates/dotnet-vm/src/intrinsics/text_ops.rs:152`). The reimplementation does not do `[Flags]`
formatting: `(BindingFlags.Public | BindingFlags.Static).ToString()` gives `24` on the VM and
`Static, Public` on the CLR. The same happens to every flags enum the reflection probes printed. In
dotnet/runtime, each runtime supplies a single seam, `Enum.GetEnumInfo<TStorage>(RuntimeType, bool)`
(CoreCLR and Mono through a `GetEnumValuesAndNames` QCall, NativeAOT from its metadata). Shared code
builds formatting, parsing, `[Flags]`, `GetNames` and `IsDefined` on top of that seam. Supplying
`EnumInfo<TStorage>` would replace a partial Rust copy of public behaviour with the BCL's own code.

The .NET 11 failures were the opposite error: intercepts placed below the cross-runtime line, on
CoreCLR-only names. Together the two cases suggest a placement rule. Intercept the lowest member
that the shared partition calls and that all three runtime partitions implement. Members above that
point duplicate BCL logic; members below it are CoreCLR's private contract.

## Where the BCL expects a runtime to plug in

The internal CoreLib types that subclass a public abstract or open BCL type and live in a runtime
partition are short, and nearly all reflection:

| BCL abstraction | Runtimes' private type | dotnet-rs |
|---|---|---|
| `TypeInfo` | `RuntimeType` (all three) | `DotnetRs.RuntimeType : Type` (wrong base) |
| `MethodInfo`, `ConstructorInfo` | `RuntimeMethodInfo`, `RuntimeConstructorInfo` (all three) | `DotnetRs.MethodInfo`, `DotnetRs.ConstructorInfo` |
| `FieldInfo` | `RuntimeFieldInfo` (all), `RtFieldInfo`, `MdFieldInfo` | `DotnetRs.FieldInfo` |
| `PropertyInfo` | `RuntimePropertyInfo` (all three) | `DotnetRs.PropertyInfo` |
| `EventInfo` | `RuntimeEventInfo` (all three) | none |
| `ParameterInfo` | `RuntimeParameterInfo` (all three) | `DotnetRs.ParameterInfo` |
| `Assembly` | `RuntimeAssembly` (all three) | CoreCLR's `RuntimeAssembly` plus 4 intercepts |
| `Module` | `RuntimeModule` (all three) | `DotnetRs.Module` |
| `CustomAttributeData` | `RuntimeCustomAttributeData` (all three) | none (empty list) |
| `MethodBody`, `LocalVariableInfo` | `RuntimeMethodBody`, `RuntimeLocalVariableInfo` (CoreCLR, Mono) | none |
| `ILGenerator` | `RuntimeILGenerator`, `DynamicILGenerator` | `DotnetRs.RecordingILGenerator` with a stubbed `DynamicMethod` |
| Emit builders | `Runtime*Builder` (CoreCLR, Mono; not NativeAOT) | none, consistent with `IsDynamicCodeCompiled=false` |
| `Comparer<T>` / `EqualityComparer<T>` defaults | `EnumComparer<T>` (all three), CoreCLR `ComparerHelpers` | `DotnetRs.Comparers.*` |

Outside reflection, the extensible BCL types (`Stream`, `Encoding`, `TaskScheduler`,
`SynchronizationContext`, `SearchValues<T>`, `ArrayPool<T>`) are subclassed only in shared code,
so no runtime is expected to supply anything there. Reflection is where private subclasses are the
intended mechanism, and the support assembly already uses it for most of the reflection types.

## Recommendations

R1. Add a registry contract test (a cheap way to catch F1, F2 and F4 before they reach users).
Load CoreLib and `support.dll` and assert, by name:
- every registration key resolves to a member declared on its canonical type in CoreLib, the
  support assembly, or a named library assembly;
- every support InternalCall extern has a handler under its canonical key;
- every public `[Intrinsic]` method in CoreLib whose IL calls itself or throws has a handler, or
  appears in an explicit, named known-gap list.

These are existence checks with named exceptions, not counts. Running the test against the 11.0.0
CoreLib as well would have listed the 27 .NET 11 breaks in one pass.

R2. Finish the reflection hierarchy the way the runtimes structure it:
- Make `DotnetRs.RuntimeType` derive from `TypeInfo`.
- Add `EventInfo`, `CustomAttributeData` and `MethodBody` implementations.
- Choose one `Assembly` representation, instead of CoreCLR's `RuntimeAssembly` with intercepts
  beside `DotnetRs.Module`.
- Move the 33 base-virtual intercepts into overrides on the support subclasses that call private
  externs, the shape `DotnetRs.MethodInfo` already has.

This removes the alias lists behind most of F1 and confines VM behaviour to VM-created objects.

R3. Adopt the placement rule from F5 for new intercepts, with dotnet/runtime's partitions as the
oracle. Enum formatting is the first candidate to move down to the seam (`GetEnumInfo<TStorage>`).
The 15 CoreCLR-only internals are the candidates to lift: each needs either a cross-runtime caller
to intercept instead, or an entry in the contract test so the next major version reports it.

R4. Log the API gaps in F2 to F5 under "Not yet planned" in `docs/plans/README.md`, per the
CLR-compatibility convention, or fold them into a plan built on R1 and R2.

## Optimization leads (unmeasured)

- Overrides on support subclasses go through ordinary VMT resolution and its cache. Intercepts on
  base virtuals first resolve to the base method and then probe the PHF. Moving to overrides (R2)
  should be neutral or slightly cheaper per call; it is not a speed project.
- Moving `Enum.ToString` to `GetEnumInfo` trades Rust formatting for interpreted shared C# on a
  cached `EnumInfo`. It is likely slower per call. The reason to do it is correctness, so measure
  it with the plan 36 profiler before and after.
- The safe fast-path seams are shared helpers that all runtimes call: `SpanHelpers` (already
  intercepted: `Memmove`, `SequenceEqual`, `Fill`, `ClearWithoutReferences`), `Buffer.Memmove`
  and `Marvin`. The `SpanHelpers.IndexOf*` and `SequenceCompareTo` families are not intercepted
  and sit under string search and comparison. Rank them with plan 36 capture data before acting.
- The 2,376 (.NET 10) vector `[Intrinsic]` methods have real software IL fallbacks, and 7 are
  registered. Which path the BCL takes depends on the configured
  `simd_vector128_is_hardware_accelerated` answer. Any vector fast path should follow the
  existing SIMD design rather than this survey.
