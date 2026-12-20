# Reflection objects shaped like the runtimes' own

**Status:** Complete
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
InternalCall externs (`DotnetRs.MethodInfo`). At the start of this plan, the departures recorded in
the [boundary survey](evidence/bcl-boundary-survey.md#f3-the-reflection-object-model-does-not-match-the-runtimes-class-shapes)
differed from the CLR:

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
`RuntimeType` does, so `GetTypeInfo()` returns the same object. On .NET 11, the VM resolves the new nullable query to
a matching support virtual; net10.0 reference metadata cannot declare it as a C# override. Custom attribute data is built from
the same metadata decoding `GetCustomAttributes` already uses. `MethodBody` exposes the method's IL,
locals signature and exception clauses from the loaded body. Canonical `Assembly` objects remain
CoreLib `System.Reflection.RuntimeAssembly`: .NET 10's managed `Assembly.SetEntryAssembly` checks
that exact runtime type, and a probe calling `SetEntryAssembly(typeof(Program).Assembly)` followed
by `ReferenceEquals` with `GetEntryAssembly()` returned true on both .NET 10.0.14 and the
unmodified VM. This reachable managed check is independent of CoreCLR native loader paths; it does
not establish that those native paths are supported.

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

## Pseudo-custom attributes

Stock .NET reports eleven attributes that metadata stores as flags and side tables rather than
as custom-attribute blobs. The support `CustomAttributeData` code builds the ones it can answer:
`Serializable` and `ComImport` (type flags; arrays report `Serializable` in their data only),
`NonSerialized`, `FieldOffset` and `MarshalAs` (fields, parameters and return parameters),
`DllImport` and `PreserveSig` (methods) and `In`/`Out`/`Optional` (parameters). They are listed
before the metadata attributes in `GetCustomAttributesData` and appended after them when
instantiated. `StructLayout` is not reported, as in stock .NET.

dotnetdll decodes marshalling descriptors and ImplMap rows lossily, so `MetadataArena` keeps the
original FieldMarshal blobs and ImplMap flags and reads them on first query, sharing the owner
table with raw attribute blobs. `MarshalAs` mirrors the stock reader: `SafeArraySubType` and
`IidParameterIndex` are always zero, and `MarshalTypeRef` resolves in the owner's assembly or is
omitted when the name does not resolve. Fixture `reflection/custom_attribute_pseudo_42` covers
every shape without calling a native method.

## Slice 1 evidence

On the Ryzen 9 9900X host with pinned SDK 10.0.114/runtime 10.0.14 and one prebuilt
`basic/basic_42` DLL, pre-change 30-launch medians on CPU 0 were 58.901 ms (no features,
57.100–60.798 ms) and 60.228 ms (multithreading, 58.018–68.803 ms). Host load made the final
candidate's CPU 0 paired samples noisy (100- and 200-pair runs); a further 100-pair comparison
pinned both binaries to quieter CPU 9. Baseline/candidate medians were 63.386/63.155 ms (no
features; paired delta median −0.003 ms, range −2.827–6.731 ms) and 62.996/62.872 ms
(multithreading; paired delta median −0.104 ms, range −3.816–6.014 ms). Each run alternated
order after warmups and checked exit 42. Commands, versions, identities and all raw samples are in
`/tmp/dotnet-rs-reflection39/slice1-evidence.log` on the test host. The three slice fixtures and
the Newtonsoft and EF host rungs matched in both release lanes. Formatting, `check.sh --full`,
provenance lints, documentation drift and Miri advisory verification in all three configurations
passed; the full log is `/tmp/dotnet-rs-reflection39/slice1-full-check-final2.log`. A .NET 11.0.1
nullable probe separately exercised the matching support method and a delegator fallback; this is
not a .NET 11 fixture-suite claim.

## Slice 2 evidence

On the same host and pinned .NET 10.0.14 runtime, the pre-change 30-launch medians on CPU 9
were 59.064 ms (no features, 58.183–60.884 ms) and 59.127 ms (multithreading,
58.207–60.045 ms). Final comparisons used 10 warmups and 200 alternating pairs per lane,
launching both binaries through the same path. Two runs gave baseline/candidate medians of
58.316/58.291 ms and 58.095/58.116 ms (no features), and 58.884/58.850 ms and
58.210/58.104 ms (multithreading). Paired delta medians were +0.021 and +0.062 ms (ranges
−2.292–1.651 and −1.938–3.812 ms), and −0.013 and −0.062 ms (ranges −1.823–2.571 and
−1.258–2.724 ms), respectively. A same-inode A/A control gave paired medians −0.003 and
−0.085 ms, with ranges −1.865–1.809 and −1.829–2.745 ms. These differences are within the
observed sampling spread. The identical prebuilt `basic/basic_42` DLL, binary hashes, commands,
versions, earlier noisy samples and raw measurements are recorded in
`/tmp/dotnet-rs-reflection39/slice2-evidence.log` on the test host.

The method/Assembly dispatch and constructor-binder fixtures, existing method and constructor
fixtures, and the Newtonsoft and EF host rungs matched in both release lanes. Slice 2 retains
concrete `RuntimeAssembly` handlers for `GetName(bool)`, both `GetCustomAttributes` overloads,
and `GetManifestResourceStream(string)`. Slice 4 adds `GetCustomAttributesData()` on that same
concrete type. The identity fixture checks `SetEntryAssembly` and the inherited `Assembly` fallback
separately. The managed
`GetExecutingAssembly` QCall remains unsupported; retaining the real runtime type does not imply
native loader support. Formatting, `./check.sh --full`, provenance and documentation lints, and
Miri advisory verification in all three configurations passed; the complete log is
`/tmp/dotnet-rs-reflection39/slice2-full-check-final2.log`.

## Slice 3 evidence

On the same Ryzen 9 9900X host and pinned SDK 10.0.114/runtime 10.0.14, the pre-change
30-launch medians on CPU 9 were 62.888 ms (no features, 60.458–71.379 ms) and 68.116 ms
(multithreading, 62.416–78.105 ms). The final comparison used the identical prebuilt
`basic/basic_42` DLL, ten warmups and 100 alternating pairs per lane through the same launch
path. Baseline/candidate medians were 59.253/59.354 ms (no features; paired delta median
+0.024 ms, range −1.529–1.599 ms) and 59.852/59.036 ms (multithreading; paired delta median
−0.652 ms, range −2.361–3.652 ms). Commands, versions, hashes and raw samples are in
`/tmp/dotnet-rs-reflection39/slice3-evidence.log` on the test host. The event fixtures and both
Newtonsoft and EF host rungs matched in both applicable release lanes. The multithreaded fixture
also exercises concurrent first publication of event and other reflection wrappers. A Visual Basic
custom-event fixture verifies a non-null raise accessor and its invocation in both lanes. Formatting,
`./check.sh --full`, provenance and documentation lints, and Miri advisory verification in all
three configurations passed; the complete log is
`/tmp/dotnet-rs-reflection39/slice3-full-check-final4.log`.

## Slice 4 evidence

On the same host with SDK 10.0.114/runtime 10.0.14 and the prebuilt `basic/basic_42` DLL,
pre-change 30-launch medians on CPU 9 were 58.150 ms (no features, 57.308–58.869 ms) and
58.406 ms (multithreading, 57.757–59.263 ms). The final comparison pinned to CPU 11 used ten
warmups and 400 balanced baseline/candidate/same-inode-control triplets per lane, all through the
same path. Baseline/candidate medians were 60.416/60.311 ms (no features; paired delta median
−0.133 ms, range −8.874–5.262 ms) and 58.856/58.527 ms (multithreading; paired delta median
−0.376 ms, range −4.299–4.539 ms). Control paired medians were −0.021 and +0.028 ms, respectively.
The host was noisy; commands, versions, binary and fixture identities, earlier samples and all raw
measurements are in `/tmp/dotnet-rs-reflection39/slice4-evidence.log` on the test host.

The attribute-data, parameter, constructor-binder, event and array fixtures matched .NET in both
release lanes, as did the Newtonsoft and EF host rungs. The multithreaded attribute fixture also
checks concurrent constructor publication. The retained per-assembly metadata reparse serves
ordinary and return parameters as well as property, event and generic-parameter attributes. Support
method signatures are decoded on demand, with constructor signatures retained for attribute
parsing; reflection member lookup uses the signature accessor. Formatting, `./check.sh --full`,
provenance and documentation lints, and Miri advisory verification in all three configurations
passed; the full check log is `/tmp/dotnet-rs-reflection39/slice4-full-check-final5.log`.

## Slice 5 evidence

Before implementation, a .NET 10.0.14 fixture was loaded with lazy method bodies and its
retained MethodDef RVA read directly. The original IL bytes and local-signature token `11000001`
matched `GetILAsByteArray()` and `LocalSignatureMetadataToken` on .NET; the decoded body was still
available afterward. The fixture sources, commands and output are in
`/tmp/dotnet-rs-reflection39/slice5-proof`, and a repository test checks tiny and fat bodies,
missing source and bodiless methods. Accessors read physical exception offsets and IL without
re-encoding instructions; missing source or failed decoding is not treated as an empty body.

On the same host and pinned SDK/runtime, pre-change 30-launch medians on CPU 9 were 59.489 ms
(no features, 57.588–69.754 ms) and 59.153 ms (multithreading, 57.531–60.958 ms). The final
comparison used the identical prebuilt DLL, CPU 11, ten warmups and 240 balanced
baseline/candidate/same-inode-control triplets in each lane. Baseline/candidate medians were
58.948/58.736 ms (no features; paired delta median −0.150 ms, range −4.832–7.209 ms) and
58.676/58.502 ms (multithreading; paired delta median −0.228 ms, range −3.835–4.614 ms).
Control paired medians were +0.009 and +0.032 ms, respectively. Earlier samples exposed small
positive deltas, so the loader now defers property-signature decoding, which reflection does not
need for accessor-based lookups; a test compares lazy and eager metadata signatures. Commands,
versions, binary and fixture hashes, profiling and all samples are in
`/tmp/dotnet-rs-reflection39/slice5-evidence.log` on the test host.

The method-body, method/Assembly fallback and attribute-data fixtures matched .NET in both release
lanes, as did the Newtonsoft and EF host rungs. The multithreaded body fixture checks concurrent
local and catch-type publication and string-field identity. A separate probe found that a user-defined
`System.String` is already identified as CoreLib string by both the pre-slice and candidate binaries;
that pre-existing type-name collision remains documented in the README. Formatting,
`./check.sh --full`, provenance and documentation lints, and Miri advisory verification in all three
configurations passed; the full check log is `/tmp/dotnet-rs-reflection39/slice5-full-check-final2.log`.

After tightening boxed `Array.SetValue` conversions and lock ordering, the rebuilt release lanes
still matched .NET on the slice fixtures and both host rungs. A repeat of the 240 balanced
startup triplets against the slice 5 baseline gave paired medians of −0.646 ms (no features) and
−0.231 ms (multithreading); same-inode controls gave −0.639 and −0.071 ms. Host contention
made the sample ranges much wider than in the original slice 5 run, so this repeat does not
resolve changes smaller than the noise floor. The binary identities and raw samples are in
`/tmp/dotnet-rs-reflection39/review-startup.log`.

## Serialized attribute type resolution evidence

The release fixtures and saved reproducer match .NET 10.0.14 in both lanes, including nested
constructed types, multidimensional and jagged arrays, local names on attributes defined in other
assemblies, forwarded framework types and concurrent Type identity. The Newtonsoft and EF host
rungs also match in both lanes. Concurrent first loads of a referenced assembly now publish one
metadata resolution, so the Type cache sees the same identity on every worker.

On the same host and prebuilt `basic/basic_42` DLL, CPU 11, ten warmups and 100 alternating
baseline/candidate pairs per lane gave medians of 58.572/58.580 ms (no features; paired delta
+0.042 ms, range −11.468–1.577 ms) and 58.109/57.968 ms (multithreading; paired delta −0.086 ms,
range −1.421–1.229 ms). These differences are within the observed spread. The pre-change review
binaries, commands, versions, hashes and raw samples are in
`/tmp/dotnet-rs-reflection39/attribute-evidence.log` and `attribute-startup.log` on the test host.
The final release binaries are byte-for-byte identical to the measured binaries. Formatting,
`./check.sh --full`, provenance and documentation lints, and all three Miri advisory verifications
passed; the full check log is `/tmp/dotnet-rs-reflection39/attribute-full-final.log`.

## Final qualification evidence

The reviewed merge-candidate binaries include typed pseudo-attribute arrays, return-parameter
flags, and on-demand caching of original method bodies. The build used the pinned .NET SDK
10.0.114 and runtime 10.0.14 and Rust 1.95.0. The SHA-256 of `git diff --binary
98234b1bb6426910b0d0ab712586f60b3bba9d60 -- crates` for the qualified source and fixtures is
`199dd7187891d168ed9e68fd53300dbe276a7082981e7f24ec6be9de0fb5c808`.

| Lane | Release binary SHA-256 |
| --- | --- |
| no features | `87a97a167458725c9954fd6a6c4318b7b7420babc7cb3427f6bcce62e504c1be` |
| multithreading | `c30b69357bea84709344ef050ed58e4d8dbbbdbf2ff9ed0c61bfb596aecee8ba` |

Both lanes matched stock `dotnet` on the slice fixtures and the Newtonsoft round-trip and EF
InMemory host comparisons (`scripts/diff_run.sh --host` with the lane's binary as `DOTNET_RS_BIN`).
The threaded serialized-type fixture also checks canonical `MarshalTypeRef` identity.
`./check.sh --full` (clippy with `-D warnings` and nextest across every CI feature configuration,
including fuzzing and the `dotnet-vm` unit tests), `cargo fmt --all -- --check`, the provenance and
documentation lints, and the default-features, no-features and multithreading Miri advisory
verifications all passed. A temporary repository Cargo override let the build-script probe test
`PATH` resolution without the host's forced `PATH`; it was removed after the checks.

Startup was sampled on the prebuilt `basic/basic_42` DLL (SHA-256
`4dab8853db8e6cdb61ae5a6fcb386d74657b5fb3ecf5021f4a089fb2bddf9c69`) with 10 warmups and
100 rotating baseline/candidate/control rounds per lane, pinned to CPU 11, with stdout discarded
and every exit status checked. The baseline is the pre-slice-1 release binary of the same lane;
the control is a byte-identical copy of the baseline on a separate inode.

| Lane | Baseline median | Candidate median | Paired candidate − baseline | Paired control − baseline |
| --- | --- | --- | --- | --- |
| no features | 60.968 ms | 60.527 ms | −0.520 ms (p5 −1.827, p95 +1.221) | −0.035 ms (p5 −1.057, p95 +1.498) |
| multithreading | 59.086 ms | 58.640 ms | −0.396 ms (p5 −1.056, p95 +0.535) | +0.248 ms (p5 −0.638, p95 +0.994) |

Startup did not show a regression against the pre-plan baseline in either lane. Commands, versions,
hashes, host and fixture results, and raw samples are in `/tmp/dotnet-rs-reflection39/review-closeout-*`
on the test host.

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
