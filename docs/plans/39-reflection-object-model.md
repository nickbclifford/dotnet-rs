# Reflection objects shaped like the runtimes' own

**Status:** Not started
**Outcome:** Reflection objects the VM creates are support-assembly subclasses of the same BCL
abstractions CoreCLR, Mono and NativeAOT subclass (`RuntimeType : TypeInfo`, plus `EventInfo`,
`CustomAttributeData` and `MethodBody` implementations), VM behaviour for them lives in overrides on
those subclasses rather than intercepts on public base virtuals, and differential fixtures for
`TypeInfo` identity, events, custom attribute data, method bodies and string members match `dotnet`.

## Problem

All three runtimes implement reflection with private subclasses of public abstract types:
`RuntimeType : TypeInfo`, `RuntimeMethodInfo`, `RuntimeConstructorInfo`, `RuntimeFieldInfo`,
`RuntimePropertyInfo`, `RuntimeEventInfo`, `RuntimeParameterInfo`, `RuntimeAssembly`,
`RuntimeModule` and `RuntimeCustomAttributeData`. The support assembly follows that pattern for
methods, constructors, fields, properties, parameters and modules, with overrides that call private
InternalCall externs (`DotnetRs.MethodInfo`). Where it departs, probes in the
[boundary survey](evidence/bcl-boundary-survey.md#f3-the-reflection-object-model-does-not-match-the-runtimes-class-shapes)
differ from the CLR:

- `DotnetRs.RuntimeType` derives from `Type`. `typeof(string) is TypeInfo` is false,
  `GetTypeInfo()` returns a new `TypeDelegator`, and reflection code reads the private
  `TypeDelegator.typeImpl` field to see through it. `t.GetType().FullName` is
  `DotnetRs.RuntimeType`.
- There is no `EventInfo`. Plan 38 deferred `GetEvent`/`GetEvents`, event results from
  `GetMember`/`GetMembers` and event binding in `InvokeMember` until one exists.
- `DotnetRs.RuntimeType` inherits `Type`'s base enum members instead of `RuntimeType`'s overrides:
  `Enum.GetValues(Type)` throws `NotImplementedException`, `GetEnumName` and
  `Enum.IsDefined(Type, value)` stop in `RuntimeTypeHandle.get_Value`, and `GetNames` and
  `GetEnumValuesAsUnderlyingType` return the wrong order (README "Enum reflection on `Type`").
- `GetCustomAttributesData()` returns an empty list on every support member, and
  `DotnetRs.ParameterInfo` returns no custom attributes at all (README entry "ParameterInfo custom
  attributes"), so `ParamArrayAttribute` is invisible.
- `GetMethodBody()` throws `InvalidOperationException`.
- `Assembly` objects are CoreCLR's internal `System.Reflection.RuntimeAssembly`, kept working by
  intercepts on four of its members, beside `DotnetRs.Module`.
- `typeof(string).GetField("Empty")`, `GetFields()` and `GetProperty("Length")` find nothing.
- 33 registrations intercept virtual members of `Type` (20), `MethodBase` (8), `MethodInfo` (4) and
  `Assembly` (1). The registry is consulted after virtual resolution, so each fires for every
  subclass that does not override the member, including `TypeDelegator`, Emit types and library
  wrappers that should see BCL base behaviour. The same handlers are registered under three or
  four alias names (`runtime_type_intrinsic_call`, `crates/dotnet-intrinsics-reflection/src/types/mod.rs`).
- `DotnetRs.RuntimeType` compiles against net10.0, so .NET 11's new virtual
  `Type.GetNullableUnderlyingType()` is answered at the base (README ".NET 11 class library").

## Scope

In:
- Base types and members of the support reflection classes, the intercepts on reflection base
  virtuals, `Assembly` representation, `EventInfo`, `CustomAttributeData`, `MethodBody` with
  `GetILAsByteArray`, locals and exception clauses, and string members through reflection.
- README entries absorbed: "ParameterInfo custom attributes", "Generic field declaring type",
  "Reflection binding gaps" (`GetConstructor` binder arguments; `InvokeMember` on events and the
  event results of `GetMember`/`GetMembers`, which plan 38 deferred), "Enum reflection on `Type`",
  and the missing static `Delegate.CreateDelegate(Type, MethodInfo)` overloads from "Delegate creation
  gaps".

Out:
- Reflection member identity (one canonical object per member, `ReflectedType`): plan 14's
  documented limit stays.
- Emit builders (`TypeBuilder` and friends): `IsDynamicCodeCompiled` is false, matching NativeAOT,
  which has none.
- The per-call `GetParameters` allocation from "Per-call allocations the CLR caches": a cost lead,
  handled only if a slice touches the same code and the profiler shows the change.

## Design

Each reflection abstraction gets one support subclass, and the VM implements it as overrides that
call private externs, which plan 38's check 2 guarantees have handlers. Intercepts stay only where
CoreLib code calls a non-virtual member directly on `RuntimeType` (`resolution.rs` already
redirects those calls to the stub). An intercept on a public base virtual is replaced by an override
on the support subclass, and its alias registrations are deleted.

`DotnetRs.RuntimeType` derives from `TypeInfo` and implements `IReflectableType` the way
`RuntimeType` does, so `GetTypeInfo()` returns the same object. Custom attribute data is built from
the same metadata decoding `GetCustomAttributes` already uses. `MethodBody` exposes the method's IL,
locals signature and exception clauses from the loaded body. `Assembly` becomes a support
`DotnetRs.Assembly : Assembly` unless CoreLib code paths need `RuntimeAssembly` by type; slice 1
answers that and records the answer here.

## Slices

1. **`RuntimeType : TypeInfo` and the type overrides.** Change the base; replace the `Type`
   base-virtual intercepts with overrides; delete the alias registrations. Override the enum
   members (`GetEnumName`, `GetEnumNames`, `GetEnumValues`, `GetEnumValuesAsUnderlyingType`,
   `IsEnumDefined`, `GetEnumUnderlyingType`) the way CoreLib's `RuntimeType` does, on
   `Enum.GetEnumInfo<TStorage>`, whose metadata cache plan 38 added; this fixes
   `Enum.GetValues(Type)`, `Enum.IsDefined(Type, value)`, `GetNames` order and the
   `RuntimeTypeHandle.get_Value` stop, and deletes the `GetEnumValuesAsUnderlyingType` intercept.
   Fixture `enums/enum_type_reflection_42` covers each with signed and unsigned underlying types
   and high-bit values. Decide the `Assembly`
   representation by tracing which CoreLib paths cast to `RuntimeAssembly`. Fixture
   `reflection/typeinfo_identity_42` (`is TypeInfo`, `GetTypeInfo` identity, `AsType`,
   `GetType().FullName`, `DeclaredMembers`) and a `TypeDelegator` subclass fixture that observes
   BCL base behaviour.
2. **Method base virtuals and `Assembly`.** Replace the `MethodBase`/`MethodInfo`/`Assembly`
   base-virtual intercepts with overrides on the support classes; move `Assembly` to the slice 1
   decision. Fixed: generic field `DeclaringType`, `GetConstructor` binder arguments.
3. **Events.** Add `DotnetRs.EventInfo` with add/remove/raise methods; `GetEvent`/`GetEvents` and
   `BindingFlags` filtering, event results from `GetMember`/`GetMembers`, and event binding in
   `Type.InvokeMember`. Fixture `reflection/events_42`.
4. **Custom attribute data.** `GetCustomAttributesData` on types, members, parameters and
   assemblies, and parameter custom attributes. Plan 38 reads return-parameter attributes from
   metadata (`MetadataArena`, lazily re-parsed per assembly); ordinary parameters reuse that path
   rather than adding a second one. The fixture covers constructor and named arguments,
   arrays, enums and `ParamArrayAttribute`, plus `Activator.CreateInstance` binding a `params`
   constructor.
5. **Method bodies and string members.** `GetMethodBody` and its locals and clauses;
   `typeof(string)` fields and properties visible to reflection. Fixture
   `reflection/method_body_42`.

## Done when

- No registration targets a virtual member of a public reflection base type.
- The slice fixtures match `dotnet` in the no-features and multithreading lanes, and the
  Newtonsoft and EF host rungs still match.
- The absorbed README entries are removed, and survey finding F3 points here.

## Ask the maintainer only if

- CoreLib needs objects of type `System.Reflection.RuntimeAssembly` in a way a support subclass
  cannot satisfy.
- Moving to `TypeInfo` changes canonical reflection object identity (plan 14) or a host rung.
- `MethodBody` needs body data the loader does not retain under lazy decoding.
