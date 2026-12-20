# Check the intrinsic registry against the class library it intercepts

**Status:** Complete
**Outcome:** A test fails when an intrinsic registration names no real member, when a support
InternalCall extern has no handler, or when a public CoreLib `[Intrinsic]` method that cannot run
its IL has no handler and is not listed by name as a known gap. The APIs that test finds broken
today work and match `dotnet` in differential fixtures.

## Problem

The following failures were found before the boundary checks and fixes. The
[boundary survey](evidence/bcl-boundary-survey.md) found that nothing tied the registry to the
assemblies it intercepted:

- 55 of 637 registrations can never fire (49 in `dotnet-intrinsics-reflection`). Registration keys
  are taken verbatim from the attribute string (`crates/dotnet-vm/build_support/codegen.rs`), while
  lookup uses the canonical declaring type, name, arity and static flag
  (`IntrinsicRegistry::build_method_key`, `crates/dotnet-vm/src/intrinsics/mod.rs`). Keys that name
  a stub's own type (`DotnetRs.RuntimeType::...`), a base type that does not declare the member
  (`MethodInfo::get_Name`), a support member that does not exist (`DotnetRs.MethodInfo::get_ReturnType`)
  or a CoreCLR name removed before .NET 10 (`Monitor::ReliableEnter`) are inert without any signal.
- 19 support InternalCall externs had no handler; 14 caused observed API failures.
  `Type.AssemblyQualifiedName`, `GetMembers`,
  `GetEvent(s)`, `GetNestedType(s)`, `GUID`, `InvokeMember`, `IsCOMObject`,
  `MethodInfo`/`ConstructorInfo.GetMethodImplementationFlags`,
  `MethodInfo.ReturnTypeCustomAttributes` and `RuntimeMethodHandle.GetFunctionPointer` stop the VM
  with "no body in executing method"; `EqualityComparer<SomeEnum>.Default.Equals` throws
  `InvalidCastException`.
- Public `[Intrinsic]` methods whose IL calls itself fail with "Missing intrinsic implementation"
  (`Math.ReciprocalEstimate`, `ReciprocalSqrtEstimate`, `double`/`float` `ConvertToIntegerNative`
  and `MultiplyAddEstimate`, `Volatile.ReadBarrier`, `Volatile.WriteBarrier`), and
  `Unsafe.Unbox<T>` and both `Unsafe.Copy` overloads run IL that throws
  `PlatformNotSupportedException`.
- `Enum.ToString()` is reimplemented in Rust (`enum_to_string`,
  `crates/dotnet-vm/src/intrinsics/text_ops.rs`) without `[Flags]` formatting:
  `(BindingFlags.Public | BindingFlags.Static).ToString()` is `24`, not `Static, Public`.
- The .NET 11 sweep found 27 breaks only by running fixtures; the next major version's renames will
  again surface one fixture at a time.

## Scope

In:
- Registrations, support externs and public CoreLib `[Intrinsic]` methods, checked against the
  CoreLib the harness resolves (10.x), and against explicit .NET 11 metadata in one CI lane.
- Fixing every failure the check reports in the classes above, except members plan 39 replaces.
- `Enum` formatting and parsing through the cross-runtime seam.

Out:
- Reflection object shapes (`RuntimeType : TypeInfo`, `EventInfo`, `CustomAttributeData`,
  `MethodBody`, `Assembly`) and the intercepts on reflection base virtuals: plan 39. This plan
  deletes their dead keys; it does not move live ones.
- Internal CoreLib `[Intrinsic]` methods the VM never reaches (`StubHelpers`, `StaticsHelpers`,
  `AsyncHelpers` runtime-async entry points): the check covers public methods and anything a
  fixture reaches.
- Vector and hardware-ISA `[Intrinsic]` methods with real software fallbacks: they run correctly,
  and their speed belongs to the SIMD design.
- Counting or capping registrations: the checks are existence checks with named exceptions.

## Design

Extend the existing loaded-CoreLib test pattern
(`math_and_mathf_bodiless_methods_have_intrinsic_handlers`, `crates/dotnet-vm/src/intrinsics/metadata.rs`):
build the loader the harness uses plus the support assembly, then walk `INTRINSIC_ENTRIES`.

1. **Every key resolves.** For each entry, look up the canonical type (CoreLib, support stub
   target, or the support type) and require a method with that name, arity and static flag, and
   that the entry's `select` filter accepts at least one. Library targets outside CoreLib
   (`System.Linq.Expressions`, `System.Text.Json`) are checked against those assemblies. Version
   differences are explicit: an entry may be marked as existing in one major only, and the test
   checks that claim against each selected major.
2. **Every support extern is handled.** Walk the support assembly's InternalCall methods and
   require `classify_intrinsic` to return a non-`Missing` handler under the canonical key.
3. **Every non-runnable public `[Intrinsic]` is handled or named.** Check for a bodiless declaration or a body whose reachable paths only self-call or throw; require a handler or membership in a named known-gap
   list in the test file.

The failures are fixed as each check lands, so the test enters CI green. The three `Type`
virtuals whose base bodies deliberately throw are recognized by exact name and throw-only body;
the audit separately checks their support overrides and handlers rather than intercepting those
base calls. Other throw-only intrinsic placeholders remain subject to the audit.

`Enum` moves down to the seam every runtime supplies: `Enum.GetEnumInfo<TStorage>(RuntimeType,
bool)` (CoreCLR and Mono through a `GetEnumValuesAndNames` QCall, NativeAOT from metadata). The VM
builds `EnumInfo<TStorage>` from metadata and shared code does formatting, `[Flags]`, parsing,
`GetNames` and `IsDefined`. `enum_to_string` and `enum_try_format_unconstrained` are removed if the
shared path covers them; measure `Enum.ToString` with the plan 36 profiler before and after and
record the cost.

The [measurement](evidence/38-enum-formatting.md) found `Enum.ToString()` through shared CoreLib
6.72× slower than before the seam. The maintainer chose to keep a direct `Enum.ToString()` handler
on the `GetEnumInfo<TStorage>` metadata cache. It follows CoreLib's member selection, and the
cache's member order follows the sort in CoreLib's `EnumInfo<TStorage>` constructor, so duplicate-valued members
format as they do on `dotnet` (0.99× the original cost). `ToStringInlined` and `FormatFlagNames`
run in CoreLib. The non-generic `Enum.Parse`, `Enum.TryParse` and `Enum.ToObject` overloads run
CoreLib's bodies: the support `RuntimeType` supplies `IsActualEnum`, and `Enum.InternalBoxEnum` is
intercepted. `Type` enum-reflection overrides are covered by
[plan 39](39-reflection-object-model.md).

## Slices

1. **Keys resolve.** Add check 1. Delete the 55 dead registrations, or re-key the ones whose
   handler is reachable under a correct name. Mark the 18 single-major entries. Exit: the check
   passes on 10.0.14, and on explicitly selected 11.0.0 metadata.
2. **Support externs are handled.** Add check 2. Register handlers for the 14 failing externs
   (several have handlers under wrong names already), with a differential fixture per API family
   (`reflection/type_member_queries_42`, `reflection/method_flags_42`,
   `generics/enum_equality_comparer_42`). The `Type.InvokeMember` entry under "Reflection binding
   gaps" in the README is corrected or closed.
3. **Non-runnable `[Intrinsic]` methods.** Add check 3. Implement `ReciprocalEstimate`,
   `ReciprocalSqrtEstimate`, `ConvertToIntegerNative`, `MultiplyAddEstimate`, `ReadBarrier`,
   `WriteBarrier`, `Unsafe.Unbox` and `Unsafe.Copy`; fixtures compare with `dotnet` (estimates are
   compared within the documented tolerance, not bit-exact).
4. **Enum seam.** Intercept `GetEnumInfo<TStorage>`; route `Enum` formatting and parsing through
   shared code; fixture `enums/flags_format_42` covers `[Flags]` `ToString`, `Parse`, `HasFlag`,
   format specifiers and an undefined value. Record the measured cost.
5. **Second major in CI.** Run the test against the 11.0.0 CoreLib metadata in one CI job
   (metadata only, no fixture run), so a renamed boundary fails the check instead of a sweep. Close
   the "no CI job runs a second major" part of the ".NET 11 class library" README entry.

## Done when

- The three checks run in the default test matrix and pass on 10.0.14; check 1 and check 3 also
  pass on 11.0.0 in CI.
- The fixtures from slices 2–4 match `dotnet` in the no-features and multithreading lanes.
- The known-gap list names each remaining entry with its reason.
- `docs/plans/evidence/bcl-boundary-survey.md` findings F1, F2, F4 and F5 are closed or point here.

## Verification

On 2026-12-16, with .NET SDK 10.0.114 and runtime 10.0.14 selected by `DOTNET_ROOT` and
`PATH`, `cargo fmt --check`, `scripts/check_doc_drift.sh`, `./check.sh --full` and release
Clippy with `--all-targets --no-default-features -- -D warnings` passed, both without features and
with `--features multithreading`. The full check ran debug Clippy and workspace nextest in all ten
shared CI configurations, including fuzzing and the `dotnet-vm` unit tests, as well as the
build-script probes and optional compilation guards.

With `DOTNET_BOUNDARY_SECONDARY_DIR` set to the pinned 11.0.0 runtime-pack DLL directory, both
metadata audits passed: registration checked 616 entries on each major and the public intrinsic
audit checked 107 candidates on .NET 10 and 112 on .NET 11. With the variable unset, both passed
on .NET 10 and explicitly reported the .NET 11 skip. The support InternalCall audit runs on .NET 10.

Reflection, comparer and Enum differential fixtures passed in the no-features and multithreading
matrix lanes. The scalar conversion/estimate, unsafe copy/unbox and volatile barrier fixtures were
also compared directly against the .NET 10 CLR in both lanes; the publication fixture ran in the
multithreading lane. Each CLR and VM execution returned its expected exit code 42 and matched
stdout. The conversion fixture covers in-range and exceptional `Int128`, `UInt128` and `BigInteger` destinations;
it does not assert platform-dependent out-of-range results for primitive destinations. No fixtures were run on .NET 11.

Return-parameter attribute reads reuse the PE bytes already owned by `MetadataArena`; they do
not retain a second PE image. The first lazy return-attribute query for an assembly temporarily
re-parses its metadata with eager attributes but without IL bodies, then keeps only the return
attributes. MethodDef order, MethodImpl flags and raw parameter flags come from a per-method index
that the first reflection query for an assembly builds from the same retained image.

That index was first built at load time, which re-parsed every assembly's metadata tables after
`DLL::resolve` had already parsed them. Callgrind on `basic/arithmetic_message_0` put 22% of
the run's instructions in the second `get_all_streams` and 5% in building the index (42,133
MethodDefs), and debug startup rose from 155 ms to 220 ms (median of seven). Across a test lane's
roughly 720 VM starts this pushed the multithreading,simd and multithreading,memory-validation CI
lanes past their 20-minute step limit (runs 49899359484 and 49924291977). Building the index on
first query brought startup back to 161 ms.


## Ask the maintainer only if

- `Enum` through shared code costs more than 2× on the profiled `Enum.ToString` path.
- A slice needs to change how the build script parses or keys registrations (for example
  canonicalizing stub names at build time) rather than fixing the registrations.
- Adding a second CoreLib to CI needs more than downloading the 11.0.0 runtime pack.
