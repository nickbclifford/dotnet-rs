# Build-Time Code Generation

This document describes the build-time code generation systems that wire up instruction dispatch, intrinsic method resolution, and the embedded support-assembly storage ABI without manual registration.

## Overview

The `dotnet-vm` build script (`crates/dotnet-vm/build.rs`) scans source files at compile time and generates two lookup tables:

1. **Instruction dispatch** — generates a monomorphic `match`-based dispatcher for CIL instructions
2. **Intrinsic PHF lookup table** — maps string keys to native handler IDs and generates ID-based dispatchers

These are emitted as three generated files (`instruction_dispatch.rs`, `intrinsics_dispatch.rs`, `intrinsics_phf.rs`) into `$OUT_DIR/` and included via `include!()` in the compiled crate.

`build.rs` is a thin driver over `crates/dotnet-vm/build_support/`:

| Module | Contents |
|---|---|
| `parser.rs` | `process_instruction_file`, `process_intrinsic_file`, `assert_unique_instruction_variants` |
| `scanner.rs` | `instruction_source_roots`, `intrinsic_source_roots`, `scan_rs_files` (walks with `dotnet_build_tools::collect_files_with_extension`), `assert_handler_discovery` (the build panics if a root set yields no files or no handlers), `emit_rerun_directives` |
| `codegen.rs` | `generate_instruction_table`, `generate_intrinsic_phf` |

`crates/dotnet-assemblies/build.rs` has a separate, contract-driven generator for the support assembly. It emits Rust and C# products from one committed definition before the C# support library is built.

## Support-assembly storage ABI generation

### Source: `support_slots.def`

`crates/dotnet-assemblies/support_slots.def` is the authoritative declarative contract for the support fields whose storage Rust accesses. Each row supplies a stable numeric semantic ID, a `WellKnown` declaring owner, field name and staticness, the exact ECMA-335 signature, its Rust storage representation, one required typed primary accessor, and any explicitly allowed alternate or layout-only view. The parser in `dotnet-build-tools::support_slots` rejects malformed records and contract inconsistencies.

Numeric IDs are ABI values: new slots must receive a new ID and existing IDs must not be renumbered. The current schema requires a dense `1..N` sequence, so supporting a retired/reserved ID requires an explicit schema and generated-lookup migration before removing its row. The semantic name, rather than a string field-kind table or a type/field pair, is the identity carried by the generated `RuntimeSlotId` enum.

### Generation order and products

The assembly build script parses the definition and writes both products into `$OUT_DIR` **before** evaluating `DOTNET_SKIP_BUILD`:

1. `support_slots.rs`, included by `support_contract.rs`, defines `RuntimeSlotId`, exact descriptor data, and the generated `SupportSlotOps` accessor trait and `AssemblyLoader` implementation.
2. `support-generated/RuntimeSlotId.g.cs`, passed to MSBuild as `RuntimeSlotGeneratedFile`, defines the matching C# enum used by `[RuntimeSlot(RuntimeSlotId.<SemanticId>)]` annotations.
3. A normal build invokes MSBuild with that generated C# file included by `support.csproj` and embeds the resulting `support.dll`.

This ordering deliberately also generates the Rust/C# contract artifacts in analysis skip mode. Skip mode writes or retains an empty `support.dll` stub only so Rust's `include_bytes!` compiles; it does not compile the C# support assembly and must not be treated as C# or loader-contract validation.

At loader initialization, the support assembly's annotations are checked against the generated descriptors: the attribute constructor must use generated `RuntimeSlotId`, every ID must occur once at its prescribed owner/field, staticness and the full signature must match, and every ID in the definition must be present. The resulting registry binds an ID to the exact resolved declaring descriptor. Generated accessors consequently cannot select a same-named field from another assembly.

The contract distinguishes storage access from two intentional exceptions. The three runtime-handle `nint` fields have generated `ObjectRef` accessors (and one width-checked `usize` view) so layout can trace their actual runtime references. Span and ReadOnlySpan have separate generated IDs and layout-only accessors because their byref fields are consumed for layout rather than ordinary storage access.

## Instruction Table Generation

### Source: `#[dotnet_instruction(Opcode)]` attribute

Instruction handlers are annotated in `src/instructions/**/*.rs`:

```rust
#[dotnet_instruction(Add)]
pub fn add<'gc, T: VesOps<'gc>>(ctx: &mut T) -> StepResult { ... }
```

(Handlers take `ctx` and any operands bound by the `#[dotnet_instruction(...)]` mapping; most take only `ctx`.)

### Build Process

1. `process_instruction_file` walks the `src/instructions/` source tree.
2. Parses each file with `syn` looking for functions with `#[dotnet_instruction(...)]`
3. Extracts the opcode variant name and the module path of the handler function
4. `generate_instruction_table` creates `instruction_dispatch.rs` containing the `dispatch_monomorphic` function.

### Runtime Usage

`dispatch/registry.rs` is just the include site for the generated file:

```rust
include!(concat!(env!("OUT_DIR"), "/instruction_dispatch.rs"));
```

`InstructionRegistry::dispatch` in `dispatch/mod.rs` is the actual entry point:

```rust
impl InstructionRegistry {
    #[inline(always)]
    pub fn dispatch<'gc, T: VesOps<'gc>>(ctx: &mut T, instr: &Instruction) -> StepResult {
        registry::dispatch_monomorphic(ctx, instr)
    }
}
```

The generated dispatcher uses a `match` on the `Instruction` enum, allowing the Rust compiler to inline and optimize instruction handlers effectively.

## Intrinsic PHF Table Generation

### Source: `#[dotnet_intrinsic("Signature")]` and `#[dotnet_intrinsic_field("Signature")]`

Intrinsic implementations are annotated in VM-local and extracted intrinsic crates:
- `src/intrinsics/**/*.rs` (`dotnet-vm` local handlers and registry/metadata helpers)
- `../dotnet-intrinsics-*/src/**/*.rs` (handler crates)

Synchronous handlers keep the existing convention: a generic VM context, method metadata,
generic metadata and a `StepResult` result. For example:

```rust
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::ops::TypedStackOps;

#[dotnet_intrinsic("static int System.Math::Abs(int)")]
pub fn intrinsic_math_abs_int<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_i32();
    ctx.push_i32(value.abs());
    StepResult::Continue
}
```

An async-intrinsic crate must list direct dependencies on `dotnet-macros`, `dotnet-vm-ops`,
`dotnet-vm-data`, `dotnet-types` and `dotnetdll`: the generated code refers to the effects API, its
return type, the method/generic metadata and, in signature filters for primitive parameters,
`dotnetdll`'s signature types by those crate paths. Extracted intrinsic crates conventionally keep
the feature-bearing VM dependencies' defaults disabled so the VM selects the configuration:

```toml
[dependencies]
dotnet-macros = { workspace = true }
dotnet-types = { workspace = true }
dotnetdll = { workspace = true }
dotnet-vm-data = { workspace = true, default-features = false }
dotnet-vm-ops = { workspace = true, default-features = false }
```

Which async intrinsics have selectors or fallbacks, and why, is recorded per intrinsic in
[plan 13](plans/13-async-intrinsic-api.md#target-api) (including the measured Substring
valid-small path, [Substring fast-path measurement](plans/13-async-intrinsic-api.md#substring-fast-path-measurement)).

### Build Process

1. `process_intrinsic_file` walks all configured intrinsic roots:
   - `src/intrinsics`
   - `../dotnet-intrinsics-core/src`
   - `../dotnet-intrinsics-delegates/src`
   - `../dotnet-intrinsics-span/src`
   - `../dotnet-intrinsics-string/src`
   - `../dotnet-intrinsics-threading/src`
   - `../dotnet-intrinsics-reflection/src`
   - `../dotnet-intrinsics-unsafe/src`
2. Parses `#[dotnet_intrinsic("...")]` attributes using `ParsedSignature` from `dotnet-macros-core`
3. Extracts type, member, arity, staticness, handler path, async status, selector and fallback path.
   An async body has signature `async fn(VmEffects) -> NativeResult` and may specify
   `fallback = path`, `select = path`, both, or neither. Stacked annotations must
   agree on both paths, which must be public for the generated re-exports. The scanner
   diagnoses non-public local function definitions; Rust checks visibility for imported,
   conditional and cross-module paths. Async handlers inside inline modules are rejected:
   place them in separate module files so the scanner can register them. The selector
   receives a shared host reference, a `NativeOperandView`, method and generic metadata and
   returns `NativeSelection`. The host reference is for read-only resolution before commitment.
   The proc macro emits a `*_native_entry` wrapper and hidden public aliases for the selector
   and fallback (each only when present). The build script emits a `NativeSelector_<variant>` provider
   for each async registration; it implements `NativeSelectorProvider` and supplies those
   paths to the wrapper. The generated method dispatcher accepts `NativeDispatchMode` and
   sends async arms through the wrapper, while synchronous arms retain their existing
   `(ctx, method, generics)` handler call. The wrapper passes the call/constructor kind, provider
   selector and fallback, and a boxed body to `NativeIntrinsicHost::start_native`. Its selector
   can choose an async invocation, a registered synchronous fallback or rejection before
   operands are consumed. Managed calls, constrained and
   tail calls, delegate targets, abstract redirects and public `ExecutionEngine` dispatch APIs do
   not have a separate mode-only fallback or rejection path.
4. Also handles `#[dotnet_intrinsic_field("...")]` for field intrinsics
5. `generate_intrinsic_phf` creates:
    - `intrinsics_dispatch.rs`: Contains `MethodIntrinsicId` and `FieldIntrinsicId` enums and their respective `dispatch_*` functions.
    - `intrinsics_phf.rs`: Contains the perfect hash function (PHF) table via the `phf_codegen` crate.

### Key Format

The intrinsic key is built from the type name, member name, arity, and static flag. The `IntrinsicRegistry::build_method_key` and `build_field_key` methods reconstruct this key at runtime to perform lookups.

Methods use the format `M:{NormalizedType}::{MemberName}#{Arity}:{StaticFlag}`.
- `NormalizedType`: The canonical type name where nested type separators (`/`) are replaced with `+`.
- `Arity`: The number of parameters. If the method is an instance method, the arity includes the implicit `this` pointer (`parameters.len() + 1`).
- `StaticFlag`: `S` for static methods, `I` for instance methods.
- Example: `M:System.Math::Abs#1:S`

Fields use the format `F:{NormalizedType}::{MemberName}:{StaticFlag}`.
- Example: `F:System.String::Empty:S`

When searching, `IntrinsicRegistry` formats the appropriate key string into a stack-allocated buffer (`StackWrite`) to avoid heap allocations on the hot path. The PHF table (`INTRINSIC_LOOKUP`) maps this string to a `Range` indexing into a static array `INTRINSIC_ENTRIES`. Each entry in `INTRINSIC_ENTRIES` stores a handler ID (`MethodIntrinsicId` or `FieldIntrinsicId`) instead of a function pointer.

### Runtime Usage (`intrinsics/mod.rs`)

- `IntrinsicRegistry` loads the generated PHF table and ID-based dispatchers.
- `get()` looks up a `MethodDescription` by building a key string and retrieving a range of candidates from the PHF.
- Each candidate is checked against its filter function.
- The selected candidate's `MethodIntrinsicId` is returned.
- Dispatch is performed via `dispatch_method_intrinsic`, which matches on the ID.

### Metadata and Filtering

- `IntrinsicEntry` supports a `filter_name` for conditional intrinsic behavior. When parsing a `#[dotnet_intrinsic]` attribute, the build script automatically generates a filter function name based on the handler name and a hash of the signature.
- This filter is stored in the `StaticIntrinsicEntry`. At runtime, `IntrinsicRegistry::get_metadata` invokes the filter function with the current `MethodDescription`. The handler is only selected if the filter returns `true` (or if no filter is present).
- This allows multiple intrinsic handlers to register for the same string key (e.g., generic methods where the behavior depends on the generic type arguments), using the filter to disambiguate at resolution time.
- `get_metadata()` provides an `IntrinsicMetadata` struct holding the selected handler and whether it runs through native entry. Overload filters are applied during the lookup and are not part of the result.

## Proc Macro Crates

### `dotnet-macros` (`crates/dotnet-macros/src/lib.rs`)
- Defines the proc-macro attributes `#[dotnet_instruction]`, `#[dotnet_intrinsic]` and `#[dotnet_intrinsic_field]`, and the `trait_alias!` macro used for composite host traits
- Uses `dotnet-macros-core` for signature parsing, and also generates code: the per-registration filter function (`<handler>_filter_<hash>`) and, for async intrinsics, the `*_native_entry` wrapper and selector/fallback aliases

### `dotnet-macros-core` (`crates/dotnet-macros-core/src/lib.rs`)
- Shared parsing logic used by both the proc macros and the build script
- `ParsedSignature`: Parses `.NET` method signatures (namespace, type, method, parameters)
- `ParsedFieldSignature`: Parses field signatures

## Non-Obvious Connections

### Build Script ↔ Proc Macros Share Code
The build script and the proc macros both depend on `dotnet-macros-core` for signature parsing. This ensures the key format is consistent between compile-time table generation and runtime lookups.

### Build Script ↔ `dotnetdll`
The instruction table generation emits a `match`-based `dispatch_monomorphic` over the `Instruction` enum.

### Deduplication
The build script deduplicates handler registrations via `assert_unique_instruction_variants`, which groups entries by variant name in a `BTreeMap` and panics if any name is registered more than once. (`DefaultHasher`, via `hash_value_u64`, is used only to derive per-signature name suffixes for intrinsic variants/filters, not for duplicate detection.)

### Missing Handler Error Behavior

If the runtime encounters an opcode that has no registered handler, the generated `dispatch_monomorphic` function returns a `VmError::Execution(ExecutionError::NotImplemented)`. The generated intrinsic dispatchers route `MethodIntrinsicId::Missing` to `crate::intrinsics::missing_intrinsic_handler` and return `NotImplemented("Missing field intrinsic: …")` for `FieldIntrinsicId::Missing`.

Similarly, for methods explicitly marked as `internal_call` in their IL metadata, if no intrinsic is found during dispatch, the engine returns `StepResult::Error(VmError::Execution(ExecutionError::NotImplemented(...)))`.

### Incremental Compilation (`cargo:rerun-if-changed`)

The build script emits one directive for each fixed instruction and intrinsic source root:
```rust
println!("cargo:rerun-if-changed=src/instructions");
println!("cargo:rerun-if-changed=src/intrinsics");
// and one cargo:rerun-if-changed=<root> per extracted intrinsic crate
```
These tell Cargo to skip re-running `build.rs` unless files within those directories are modified. Because parsing hundreds of source files with `syn` is computationally expensive, this ensures fast incremental builds when working on core VM components (like the GC or type system) outside the instruction and intrinsic directories.

## Generated Table Code Examples

The build process emits three files into the `OUT_DIR`.

**1. `instruction_dispatch.rs`**
```rust
pub fn dispatch_monomorphic<'gc, T: crate::stack::ops::VesOps<'gc>>(
    ctx: &mut T,
    instr: &Instruction,
) -> crate::StepResult {
    match instr {
        Instruction::Add => crate::instructions::arithmetic::add(ctx),
        // operand-bearing arms bind their operands from the match pattern
        // ...
        _ => crate::StepResult::Error(crate::error::VmError::Execution(
            crate::error::ExecutionError::NotImplemented(format!("{:?}", instr).into()),
        )),
    }
}
```

**2. `intrinsics_dispatch.rs`**
```rust
pub enum MethodIntrinsicId {
    Missing,
    System_Math_Abs_1a2b3c4d,
    System_String_Substring_5e6f7788,
    // ...
}

// One provider is generated for each async registration.
#[allow(non_camel_case_types)]
struct NativeSelector_String_Substring;
impl<'gc, T: crate::stack::ops::VesOps<'gc>>
    dotnet_vm_ops::effects::NativeSelectorProvider<'gc, T> for NativeSelector_String_Substring
{
    fn selector() -> Option<dotnet_vm_ops::effects::NativeSelector<'gc, T>> {
        Some(dotnet_intrinsics_string::search::substring_async_native_selector)
    }
    fn fallback() -> Option<dotnet_vm_ops::effects::NativeSyncHandler<T>> {
        Some(dotnet_intrinsics_string::search::substring_async_native_fallback)
    }
}

pub fn dispatch_method_intrinsic<'gc, T: crate::stack::ops::VesOps<'gc>>(
    id: MethodIntrinsicId,
    ctx: &mut T,
    method: dotnet_types::members::MethodDescription,
    generics: &dotnet_types::generics::GenericLookup,
    _mode: dotnet_vm_ops::effects::NativeDispatchMode,
) -> crate::StepResult {
    match id {
        MethodIntrinsicId::System_Math_Abs_1a2b3c4d => {
            dotnet_intrinsics_core::math::intrinsic_math_abs_int(ctx, method, generics)
        }
        MethodIntrinsicId::System_String_Substring_5e6f7788 => {
            dotnet_intrinsics_string::search::substring_async_native_entry::<
                T,
                NativeSelector_String_Substring,
            >(ctx, method, generics, _mode)
        }
        // ...
    }
}
```

The example is schematic: generated selector-provider and intrinsic-ID identifiers include
signature-derived suffixes. `mode` is forwarded only to async entries; ordinary synchronous
handlers keep the three-argument call.

**3. `intrinsics_phf.rs`**
```rust
use crate::intrinsics::static_registry::{StaticIntrinsicEntry, StaticIntrinsicHandler, Range};

pub static INTRINSIC_ENTRIES: &[StaticIntrinsicEntry] = &[
    StaticIntrinsicEntry { 
        type_name: "System.Math", 
        member_name: "Abs", 
        arity: 1, 
        is_static: true, 
        uses_native_entry: false,
        handler: StaticIntrinsicHandler::Method(MethodIntrinsicId::System_Math_Abs_1a2b3c4d), 
        filter: Some(dotnet_intrinsics_core::math::intrinsic_math_abs_int_filter_1a2b3c4d)
    },
    // ...
];

pub static INTRINSIC_LOOKUP: phf::Map<&'static str, Range> = ...;
```

## dotnet-cli Fixture Test Generation (`crates/dotnet-cli/build.rs`)

`dotnet-cli` also uses build-time generation for integration test wiring. Its `build.rs` scans `tests/fixtures/**/*.cs` and `tests/fixtures_net11/**/*.cs` and emits Rust test macros into `$OUT_DIR/tests.rs`.

Generated forms:

- `fixture_test!(name, dll_path, expected_exit_code, Some(source_path))` for regular fixture runs.
- `multi_arena_test!(name, dll_path, thread_count, expected_exit_code, source_path)` for inherently concurrent fixtures that require multiple executor arenas.
- `net11_diff_test!` for the `fixtures_net11/` programs, which are compared with `dotnet` 11. Without a .NET 11 SDK these tests are ignored, unless `DOTNET_REQUIRE_NET11_FIXTURES=1` makes missing assemblies a build error.

The build script applies feature-aware ignore policy during generation:

- Fixtures that need concurrent executors (monitor, canonical-object, worker, thread-pool, timer, `.cctor`-wait and GC-during-bulk-operation fixtures) are ignored outside `multithreading`; some of them are also ignored under `fuzzing`.
- Fixtures that need P/Invoke or other native entry points are ignored under `fuzzing`, which denies native interop.
- `generic_constraints_fail_0` is ignored unless `generic-constraint-validation` is enabled.

The lists live in `crates/dotnet-cli/build.rs`; read it rather than copying them here.

Fixture binaries default to Cargo-derived output paths (`target/<profile>/dotnet-fixtures`, or
`target/<triple>/<profile>/dotnet-fixtures` for explicit targets), unless overridden via
`DOTNET_FIXTURES_BASE`. A fixture content hash is used to skip unnecessary rebuilds in normal mode.

The fixture build contract is env-driven:

- `DOTNET_SKIP_BUILD=1` skips dotnet restore/build work (analysis-focused mode).
- `DOTNET_USE_PREBUILT_FIXTURES=1` requires prebuilt fixture artifacts and validates
  `${DOTNET_FIXTURES_BASE}/.fixtures_hash` before test generation.
- `DOTNET_FIXTURES_BASE=/path` overrides fixture artifact location for both build and prebuilt modes.

When `DOTNET_USE_PREBUILT_FIXTURES=1` is active, prebuilt validation takes precedence and
`build.rs` does not run dotnet restore/build.
