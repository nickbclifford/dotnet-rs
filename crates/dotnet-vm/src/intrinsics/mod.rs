//! This module handles .NET intrinsic methods.
//!
//! Intrinsics are methods implemented directly in the VM rather than in CIL.
//! They are used for:
//! 1. Performance (e.g., Math functions)
//! 2. Low-level operations (e.g., Unsafe, Memory manipulation)
//! 3. VM-specific functionality (e.g., Reflection, GC control)
//!
//! ## Architecture Overview
//!
//! The intrinsic system is built on a unified classification and dispatch pipeline:
//!
//! ### Intrinsic Classification
//!
//! All intrinsics are classified into three categories via [`IntrinsicKind`]:
//!
//! - **`Static`**: VM-only implementations with no BCL equivalent.
//!   - Examples: `GC.Collect`, `Monitor.Enter`, reflection internals.
//!   - These methods provide VM-specific functionality.
//!
//! - **`VirtualOverride`**: Runtime type-specific implementations.
//!   - Examples: `DotnetRs.RuntimeType` overriding `System.Type` methods.
//!   - Virtual dispatch selects the correct implementation based on runtime type.
//!   - Integrated with standard CIL virtual method resolution.
//!
//! - **`DirectIntercept`**: Must bypass BCL for correctness.
//!   - Examples: `String.get_Length`, `Unsafe.*`, `Buffer.Memmove`.
//!   - VM's internal representation differs from BCL expectations.
//!   - Must be intercepted even when BCL implementation exists.
//!
//! ### Virtual Dispatch Integration
//!
//! Virtual intrinsics are integrated into the standard virtual method resolution
//! flow in `resolve_virtual_method()` (in `crates/dotnet-runtime-resolver/src/methods.rs`).
//!
//! When resolving a virtual call:
//! 1. Check if the target method has a `VirtualOverride` intrinsic for the runtime type.
//! 2. If yes, return the intrinsic override immediately (respects VMT cache).
//! 3. Otherwise, fall back to standard ancestor search.
//!
//! ### Unified Dispatch Pipeline
//!
//! All method calls flow through a unified dispatch pipeline (see `src/dispatch/mod.rs`):
//! 1. **Generic resolution**: Resolve the method from instruction operand.
//! 2. **Virtual resolution**: Resolve the runtime type-specific method (if virtual).
//! 3. **Intrinsic check**: Use [`classify_intrinsic`] and the generated PHF table to resolve an
//!    intrinsic metadata entry containing a `MethodIntrinsicId`.
//! 4. **Execution**: Dispatch by ID (`dispatch_method_intrinsic`), P/Invoke, or managed bytecode.
//!
//! Dispatch priority: **Intrinsics (including DirectIntercept) → P/Invoke → Managed**.
//!
//! ## Adding a New Intrinsic
//!
//! To implement a new intrinsic method:
//!
//! 1.  **Define the handler function**:
//!     Create a function with the following signature and apply the `#[dotnet_intrinsic]`
//!     attribute. Bound `T` by the narrowest capability traits the handler uses (here
//!     `TypedStackOps`), not the full `VesOps`. From `dotnet-intrinsics-core/src/math.rs`:
//!     ```rust,ignore
//!     #[dotnet_intrinsic("static double System.Math::Sqrt(double)")]
//!     pub fn intrinsic_math_sqrt<'gc, T: TypedStackOps<'gc>>(
//!         ctx: &mut T,
//!         _method: MethodDescription,
//!         _generics: &GenericLookup,
//!     ) -> StepResult {
//!         let val = ctx.pop_f64();
//!         ctx.push_f64(val.sqrt());
//!         StepResult::Continue
//!     }
//!     ```
//!     Place VM-local handlers in the appropriate submodule (for example,
//!     `src/intrinsics/object_ops.rs`) or in the responsible `dotnet-intrinsics-*` crate.
//!
//! 2.  **Use the `#[dotnet_intrinsic]` attribute**:
//!     The attribute takes a C#-style signature string. This automatically registers the handler
//!     in the static PHF-based registry at build time.
//!
//!     The signature string format:
//!     `[static] <ReturnType> <Namespace>.<Type>::<MethodName>(<ParamTypes>)`
//!
//!     Examples:
//!     - `"static double System.Math::Sqrt(double)"`
//!     - `"int System.String::get_Length()"`
//!     - `"System.Type System.Type::GetTypeFromHandle(System.RuntimeTypeHandle)"`
//!
//! ### Support Library Conventions
//!
//! When implementing intrinsics for types in the support library (`crates/dotnet-assemblies/src/support/`):
//!
//! - **Stubbed Types**: If the C# type has a `[Stub(InPlaceOf = "System.X")]` attribute,
//!   always use the canonical `System.X` name in the `#[dotnet_intrinsic]` signature.
//!   The VM automatically normalizes `DotnetRs.X` to `System.X` during dispatch.
//!   - *Example*: Use `System.Delegate` instead of `DotnetRs.Delegate`.
//!
//! - **Internal Types**: If the C# type is purely internal (no `[Stub]` attribute),
//!   use its actual `DotnetRs.X` name in the `#[dotnet_intrinsic]` signature.
//!   - *Example*: Use `DotnetRs.Assembly` (which extends `System.Reflection.Assembly`).
//!
//! 3.  **Ensure the method is marked as intrinsic**:
//!     The method in the .NET assembly should be marked with `[IntrinsicAttribute]`
//!     or be an `InternalCall`.
//!
//! ## Dispatch Flow
//!
//! The complete dispatch flow for method calls:
//!
//! ```text
//! Call/CallVirtual instruction
//!   ↓
//! unified_dispatch()
//!   ↓
//! Stage 1: find_generic_method()
//!   ↓
//! Stage 2: resolve_virtual_method() [if virtual]
//!   ├─→ Check VirtualOverride intrinsics
//!   └─→ Standard ancestor search
//!   ↓
//! Stage 3: dispatch_method()
//!   ├─→ is_intrinsic_cached() [checks DirectIntercept, Static, VirtualOverride]
//!   ├─→ dispatch_method_intrinsic(id, ..., mode) [if intrinsic]
//!   ├─→ external_call() [if P/Invoke]
//!   └─→ call_frame() [managed CIL]
//! ```
use crate::{error::ExecutionError, stack::ops::VesOps};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{
    generics::GenericLookup,
    members::{FieldDescription, MethodDescription},
};

use std::sync::Arc;

pub mod app_context;
pub mod constants;
pub mod cpu_intrinsics;
pub mod diagnostics;
mod enum_ops;
pub mod exceptions;
pub mod gc;
pub mod linq_expressions;
pub mod metadata;
pub mod numeric;
pub mod object_ops;
pub mod static_registry;

include!(concat!(env!("OUT_DIR"), "/intrinsics_dispatch.rs"));
include!(concat!(env!("OUT_DIR"), "/intrinsics_phf.rs"));

pub mod text_ops;
pub mod value_type;

pub use metadata::{IntrinsicKind, IntrinsicMetadata, classify_intrinsic};

use super::{StepResult, context::ResolutionContext};

pub const INTRINSIC_ATTR: &str = "System.Runtime.CompilerServices.IntrinsicAttribute";

#[cfg(feature = "bench-instrumentation")]
fn method_arity(method: &MethodDescription) -> usize {
    let signature = method.signature();
    signature.parameters.len() + usize::from(signature.instance)
}

#[cold]
#[inline(never)]
fn unsupported_intrinsic_step_result(method: &MethodDescription) -> StepResult {
    StepResult::Error(
        ExecutionError::NotImplemented(format!("unsupported intrinsic {:?}", method).into()).into(),
    )
}

#[cold]
#[inline(never)]
fn unsupported_intrinsic_field_step_result(field: &FieldDescription) -> StepResult {
    StepResult::Error(
        ExecutionError::NotImplemented(
            format!("unsupported load from intrinsic field: {:?}", field).into(),
        )
        .into(),
    )
}

// ============================================================================
// Intrinsic Registry Infrastructure
// ============================================================================

/// Type aliases for generated intrinsic dispatch IDs.
///
/// `MethodIntrinsicId` and `FieldIntrinsicId` are generated by `build.rs` into
/// `$OUT_DIR/intrinsics_dispatch.rs` from `#[dotnet_intrinsic]` and
/// `#[dotnet_intrinsic_field]` annotations across VM/intrinsic crates.
pub type IntrinsicMethodId = MethodIntrinsicId;

pub type IntrinsicFieldId = FieldIntrinsicId;

pub fn missing_intrinsic_handler<'gc, T: VesOps<'gc>>(
    _ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    StepResult::Error(
        ExecutionError::NotImplemented(
            format!("Missing intrinsic implementation for method: {:?}", method).into(),
        )
        .into(),
    )
}

/// Registry for intrinsic method/field dispatch IDs.
///
/// This provides O(1) lookup via generated PHF keys from method/field metadata,
/// replacing the older O(N) macro-based matching approach.
///
/// The registry is lazily initialized on first use via OnceLock.
pub struct IntrinsicRegistry;

impl IntrinsicRegistry {
    /// Initializes a new registry facade over generated static tables.
    pub fn initialize() -> Self {
        Self
    }

    /// Looks up a generated intrinsic method ID for the given method.
    pub fn get(
        &self,
        method: &MethodDescription,
        loader: &AssemblyLoader,
    ) -> Option<IntrinsicMethodId> {
        self.get_metadata(method, loader).map(|m| m.handler)
    }

    /// The handler that answers every hardware instruction-set probe.
    pub(crate) fn hardware_instruction_set_probe(&self) -> Option<IntrinsicMethodId> {
        let range = INTRINSIC_LOOKUP.get(cpu_intrinsics::PROBE_REGISTRATION_KEY)?;
        INTRINSIC_ENTRIES[range.start..range.start + range.len]
            .iter()
            .find_map(|entry| match entry.handler {
                StaticIntrinsicHandler::Method(handler) => Some(handler),
                StaticIntrinsicHandler::Field(_) => None,
            })
    }

    /// Looks up a generated intrinsic field ID for the given field.
    pub fn get_field(
        &self,
        field: &FieldDescription,
        loader: &AssemblyLoader,
    ) -> Option<IntrinsicFieldId> {
        let mut buf = [0u8; 512];
        let key = self.build_field_key(field, loader, &mut buf)?;
        let range = INTRINSIC_LOOKUP.get(key)?;
        for entry in &INTRINSIC_ENTRIES[range.start..range.start + range.len] {
            if let StaticIntrinsicHandler::Field(h) = entry.handler {
                return Some(h);
            }
        }
        None
    }

    /// Looks up intrinsic metadata for the given method.
    /// Returns full metadata including kind and documentation.
    pub fn get_metadata(
        &self,
        method: &MethodDescription,
        loader: &AssemblyLoader,
    ) -> Option<IntrinsicMetadata> {
        self.get_metadata_with_signature(method, loader, method.signature())
    }

    fn get_metadata_with_signature(
        &self,
        method: &MethodDescription,
        loader: &AssemblyLoader,
        signature: &dotnetdll::prelude::ManagedMethod<dotnetdll::prelude::MethodType>,
    ) -> Option<IntrinsicMetadata> {
        debug_assert!(std::ptr::eq(signature, method.signature()));
        let mut buf = [0u8; 512];
        let key = self.build_method_key(method, loader, signature, &mut buf)?;
        let range = INTRINSIC_LOOKUP.get(key)?;
        for entry in &INTRINSIC_ENTRIES[range.start..range.start + range.len] {
            // The managed seed uses native entropy outside the native-denying fuzzing sandbox.
            #[cfg(not(feature = "fuzzing"))]
            if entry.type_name == "System.Marvin" && entry.member_name == "GenerateSeed" {
                continue;
            }
            if let StaticIntrinsicHandler::Method(h) = entry.handler
                && entry.filter.is_none_or(|f| f(method))
            {
                // Map to IntrinsicMetadata
                let kind = if entry.is_static {
                    IntrinsicKind::Static
                } else {
                    IntrinsicKind::VirtualOverride
                };
                return Some(IntrinsicMetadata {
                    kind,
                    handler: h,
                    uses_native_entry: entry.uses_native_entry,
                    reason: "Registered via PHF",
                    signature_filter: entry.filter,
                });
            }
        }
        None
    }

    #[cfg(test)]
    pub(super) fn method_key_for_test<'a>(
        &self,
        method: &MethodDescription,
        loader: &AssemblyLoader,
        signature: &dotnetdll::prelude::ManagedMethod<dotnetdll::prelude::MethodType>,
        buf: &'a mut [u8],
    ) -> Option<&'a str> {
        self.build_method_key(method, loader, signature, buf)
    }

    #[cfg(test)]
    pub(super) fn field_key_for_test<'a>(
        &self,
        field: &FieldDescription,
        loader: &AssemblyLoader,
        buf: &'a mut [u8],
    ) -> Option<&'a str> {
        self.build_field_key(field, loader, buf)
    }

    fn build_method_key<'a>(
        &self,
        method: &MethodDescription,
        loader: &AssemblyLoader,
        signature: &dotnetdll::prelude::ManagedMethod<dotnetdll::prelude::MethodType>,
        buf: &'a mut [u8],
    ) -> Option<&'a str> {
        use std::fmt::Write;
        let mut w = StackWrite { buf, pos: 0 };
        let is_static = !signature.instance;
        let arity = signature.parameters.len() + usize::from(signature.instance);
        let raw_type_name = method.parent.type_name();
        let canonical_name = loader.canonical_type_name(&raw_type_name);
        let normalized_name = canonical_name.replace('/', "+");
        write!(
            w,
            "M:{}::{}#{}:{}",
            normalized_name,
            &*method.method().name,
            arity,
            if is_static { "S" } else { "I" }
        )
        .ok()?;
        let pos = w.pos;
        std::str::from_utf8(&buf[..pos]).ok()
    }

    fn build_field_key<'a>(
        &self,
        field: &FieldDescription,
        loader: &AssemblyLoader,
        buf: &'a mut [u8],
    ) -> Option<&'a str> {
        use std::fmt::Write;
        let mut w = StackWrite { buf, pos: 0 };
        let raw_type_name = field.parent.type_name();
        let canonical_name = loader.canonical_type_name(&raw_type_name);
        let normalized_name = canonical_name.replace('/', "+");
        write!(
            w,
            "F:{}::{}:{}",
            normalized_name,
            &*field.field().name,
            if field.field().static_member {
                "S"
            } else {
                "I"
            }
        )
        .ok()?;
        let pos = w.pos;
        std::str::from_utf8(&buf[..pos]).ok()
    }
}

struct StackWrite<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> std::fmt::Write for StackWrite<'a> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        if self.pos + bytes.len() > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.pos..self.pos + bytes.len()].copy_from_slice(bytes);
        self.pos += bytes.len();
        Ok(())
    }
}

pub fn is_intrinsic_field(
    field: FieldDescription,
    loader: &AssemblyLoader,
    registry: &IntrinsicRegistry,
) -> bool {
    // Check registry first
    if registry.get_field(&field, loader).is_some() {
        return true;
    }

    // Check for IntrinsicAttribute
    let res = field.parent.resolution.definition();
    let field_attrs = res
        .field_index(field.parent.index, field.index)
        .and_then(|idx| res.field_attributes(idx).ok())
        .unwrap_or_default();
    for a in field_attrs {
        if let Ok(ctor) = loader.locate_attribute(field.parent.resolution, &a)
            && ctor.parent.type_name() == INTRINSIC_ATTR
        {
            return true;
        }
    }

    false
}

pub fn intrinsic_constructor_call<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
    kind: dotnet_vm_ops::effects::NativeConstructorKind,
    constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
) -> StepResult {
    let _res_ctx = ResolutionContext::for_method(
        method.clone(),
        ctx.loader_arc(),
        generics,
        ctx.shared().caches.clone(),
        Some(Arc::downgrade(ctx.shared())),
    );

    vm_trace_intrinsic!(
        ctx,
        "CALL",
        &format!("{}.{}", method.parent.type_name(), method.method().name)
    );

    #[cfg(feature = "bench-instrumentation")]
    {
        let arity = method_arity(&method);
        let signature = format!(
            "{}::{}#{}",
            method.parent.type_name(),
            method.method().name,
            arity
        );
        ctx.shared()
            .metrics
            .record_intrinsic_signature_call(signature);
    }

    let metadata = ctx
        .shared()
        .caches
        .classify_intrinsic(&method, ctx.loader());
    // `intrinsic_constructor_call` is entered from paths that already classify/cached the method as
    // intrinsic, so this branch should almost always be taken.
    if vm_likely!(metadata.is_some()) {
        let metadata = metadata.expect("metadata.is_some() checked above");
        ctx.set_current_intrinsic(Some(method.clone()));
        let argument_count = method.signature().parameters.len()
            + usize::from(
                method.signature().instance
                    && !matches!(
                        kind,
                        dotnet_vm_ops::effects::NativeConstructorKind::String
                            | dotnet_vm_ops::effects::NativeConstructorKind::Object
                    ),
            );
        let destination = match ctx.redirect_destination_for_count(argument_count) {
            Ok(destination) => destination,
            Err(error) => {
                ctx.set_current_intrinsic(None);
                return StepResult::Error(error);
            }
        };
        let mut constructor_result = constructor_result;
        let mode = if metadata.uses_native_entry {
            dotnet_vm_ops::effects::NativeDispatchMode::ConstructorWithInvocation {
                kind,
                destination,
                constructor_result: constructor_result.take(),
            }
        } else {
            dotnet_vm_ops::effects::NativeDispatchMode::Constructor(kind)
        };
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::Intrinsic,
            dotnet_profiler::Detail::method(crate::profiler_method(&method, generics)),
        );
        let mut result = dispatch_method_intrinsic(metadata.handler, ctx, method, generics, mode);
        ctx.set_current_intrinsic(None);
        if !metadata.uses_native_entry
            && matches!(result, StepResult::Continue)
            && let Some(home) = constructor_result
            && let Err(error) = ctx.publish_constructor_home(home)
        {
            result = StepResult::Error(error.into());
        }
        return result;
    }

    unsupported_intrinsic_step_result(&method)
}

pub fn intrinsic_field<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    field: FieldDescription,
    type_generics: dotnet_types::generics::GenericArgs,
    is_address: bool,
) -> StepResult {
    vm_trace_intrinsic!(
        ctx,
        "FIELD-LOAD",
        &format!("{}.{}", field.parent.type_name(), field.field().name)
    );
    if let Some(handler) = ctx
        .shared()
        .caches
        .intrinsic_registry
        .get_field(&field, ctx.loader())
    {
        dispatch_field_intrinsic(handler, ctx, field, type_generics, is_address)
    } else {
        unsupported_intrinsic_field_step_result(&field)
    }
}

#[cfg(test)]
mod async_registry_tests {
    use super::ASYNC_INTRINSIC_SIGNATURES;

    #[test]
    fn native_entry_metadata_matches_generated_async_registrations() {
        use super::{INTRINSIC_ENTRIES, StaticIntrinsicHandler};

        for entry in INTRINSIC_ENTRIES {
            let expected = match entry.handler {
                StaticIntrinsicHandler::Method(id) => {
                    let name = format!("{id:?}");
                    ASYNC_INTRINSIC_SIGNATURES
                        .iter()
                        .any(|signature| signature.0 == name)
                }
                StaticIntrinsicHandler::Field(_) => false,
            };
            assert_eq!(
                entry.uses_native_entry, expected,
                "{}::{}",
                entry.type_name, entry.member_name
            );
        }
    }

    #[test]
    fn blocking_intrinsics_have_no_sync_fallback() {
        let blocking_methods = [
            ("System.GC", "_Collect"),
            ("System.Threading.Thread", "Join"),
            ("System.Threading.LowLevelLock", "Acquire"),
            ("System.Threading.Monitor", "Enter"),
            ("System.Threading.Monitor", "TryEnter"),
            ("System.Threading.Monitor", "TryEnter_FastPath"),
            ("System.Threading.Monitor", "TryEnter_FastPath_WithTimeout"),
        ];

        // These names are the semantic boundary for operations that must suspend rather than
        // fall back to synchronous execution. Any new overload is checked automatically.
        let mut discovered = 0;
        for (_, type_name, member_name, _, fallback, _, _) in ASYNC_INTRINSIC_SIGNATURES {
            if blocking_methods.contains(&(*type_name, *member_name)) {
                discovered += 1;
                assert!(
                    !fallback,
                    "blocking intrinsic {type_name}::{member_name} has a synchronous fallback"
                );
            }
        }
        assert!(
            discovered > 0,
            "no blocking intrinsic signatures were discovered"
        );

        let has_signature = |type_name: &str,
                             member_name: &str,
                             is_static: bool,
                             result: &str,
                             parameters: &[&str]| {
            ASYNC_INTRINSIC_SIGNATURES.iter().any(
                |(
                    _,
                    actual_type,
                    actual_member,
                    actual_static,
                    _,
                    actual_result,
                    actual_params,
                )| {
                    *actual_type == type_name
                        && *actual_member == member_name
                        && *actual_static == is_static
                        && *actual_result == result
                        && *actual_params == parameters
                },
            )
        };

        // Retain the overloads the VM services through async native effects. These are declared
        // as managed signatures, so their identity does not depend on generated handler hashes.
        for (type_name, member_name, is_static, result, parameters) in [
            (
                "System.GC",
                "_Collect",
                true,
                "Void",
                &["Int32", "Int32", "Boolean"][..],
            ),
            ("System.Threading.Thread", "Join", false, "Void", &[][..]),
            (
                "System.Threading.Thread",
                "Join",
                false,
                "Boolean",
                &["Int32"][..],
            ),
            (
                "System.Threading.LowLevelLock",
                "Acquire",
                false,
                "Void",
                &[][..],
            ),
            (
                "System.Threading.Monitor",
                "Enter",
                true,
                "Void",
                &["Object"][..],
            ),
            (
                "System.Threading.Monitor",
                "Enter",
                true,
                "Void",
                &["Object", "Boolean&"][..],
            ),
            (
                "System.Threading.Monitor",
                "TryEnter",
                true,
                "Boolean",
                &["Object", "Int32"][..],
            ),
            (
                "System.Threading.Monitor",
                "TryEnter",
                true,
                "Void",
                &["Object", "Int32", "Boolean&"][..],
            ),
            (
                "System.Threading.Monitor",
                "TryEnter_FastPath",
                true,
                "Boolean",
                &["Object"][..],
            ),
            (
                "System.Threading.Monitor",
                "TryEnter_FastPath_WithTimeout",
                true,
                "Boolean",
                &["Object", "Int32"][..],
            ),
        ] {
            assert!(
                has_signature(type_name, member_name, is_static, result, parameters),
                "missing async registration for {type_name}::{member_name}({parameters:?}) -> {result}"
            );
        }
    }

    #[test]
    fn async_only_intrinsic_signatures_are_transportable() {
        // Explicit types ensure a new byref-like or pointer-shaped registration gets reviewed.
        let allowed = |ty: &str| {
            matches!(
                ty,
                "Void"
                    | "Boolean"
                    | "Boolean&"
                    | "Int32"
                    | "IntPtr"
                    | "String"
                    | "Object"
                    | "Object[]"
                    | "System.GCCollectionMode"
                    | "System.Threading.EventResetMode"
                    | "System.Reflection.BindingFlags"
                    | "System.Reflection.Binder"
                    | "System.Globalization.CultureInfo"
                    | "System.Type"
                    // By-value struct holding one RuntimeType object reference; consumed from
                    // the operand stack before the effect first suspends.
                    | "System.RuntimeTypeHandle"
                    // Copied out of the operand stack before the effect first suspends; the
                    // span's storage is not referenced afterwards.
                    | "System.ReadOnlySpan`1"
                    | "Microsoft.Win32.SafeHandles.SafeWaitHandle"
            )
        };
        for (name, receiver, _, is_static, fallback, result, parameters) in
            ASYNC_INTRINSIC_SIGNATURES
        {
            if *fallback {
                continue;
            }
            assert!(allowed(result), "unsupported result {result} in {name}");
            for parameter in *parameters {
                assert!(
                    allowed(parameter),
                    "unsupported parameter {parameter} in {name}"
                );
            }
            if !is_static {
                assert!(
                    matches!(
                        *receiver,
                        "System.Threading.Thread"
                            | "System.Threading.LowLevelLock"
                            | "System.Threading.EventWaitHandle"
                            | "DotnetRs.MethodInfo"
                            | "DotnetRs.ConstructorInfo"
                            | "DotnetRs.RuntimeType"
                            | "System.RuntimeType"
                    ),
                    "unsupported receiver {receiver} in {name}"
                );
            }
        }
    }
}

#[cfg(test)]
mod generic_slot_tests {
    use crate::{
        StepResult,
        state::SharedGlobalState,
        sync::Arc,
        test_utils::{new_test_arena, parameterless_i32_signature, test_gc_handle},
    };
    use dotnet_assemblies::AssemblyLoader;
    use dotnet_intrinsics_core::math::{
        intrinsic_numeric_addition, intrinsic_numeric_greater_than, intrinsic_numeric_increment,
        intrinsic_numeric_zero,
    };
    use dotnet_types::{
        TypeDescription,
        generics::{ConcreteType, GenericLookup},
        members::MethodDescription,
    };
    use dotnet_value::StackValue;
    use dotnet_vm_ops::ops::EvalStackOps;
    use dotnetdll::{prelude::*, resolved::generic::Generic};

    #[test]
    #[allow(clippy::arc_with_non_send_sync)]
    fn numeric_handlers_check_declared_type_slots() {
        let loader = Arc::new(AssemblyLoader::new_bare("numeric-slots".into()).unwrap());
        let mut res = Resolution::new(Module::new("NumericSlots.dll"));
        let mut full = TypeDefinition::new(None, "Full");
        for _ in 0..3 {
            full.generic_parameters.push(Generic::new("T"));
        }
        let full = res.push_type_definition(full);
        let mut short = TypeDefinition::new(None, "Short");
        for _ in 0..2 {
            short.generic_parameters.push(Generic::new("T"));
        }
        let short = res.push_type_definition(short);
        for ty in [full, short] {
            res.push_method(
                ty,
                Method::new(
                    Accessibility::Public,
                    parameterless_i32_signature(),
                    "Run",
                    None,
                ),
            );
        }
        let res = loader.register_owned_assembly(res);
        let make = |ty| {
            MethodDescription::new(
                TypeDescription::new(res, ty),
                GenericLookup::default(),
                MethodMemberIndex::Method(0),
            )
        };
        let full = make(full);
        let short = make(short);
        let int = ConcreteType::new(res, BaseType::Int32);
        let long = ConcreteType::new(res, BaseType::Int64);
        let lookup = GenericLookup::new(vec![int.clone(), int, long]);
        let shared = Arc::new(SharedGlobalState::new(loader));
        let mut arena = new_test_arena(&shared);
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the arena root remains live for this mutation.
            let gc = unsafe { test_gc_handle(gc, engine) };
            let mut ctx = engine.ves_context(gc);
            assert!(matches!(
                intrinsic_numeric_zero(&mut ctx, full.clone(), &lookup),
                StepResult::Continue
            ));
            assert!(matches!(ctx.pop(), StackValue::Int32(0)));
            ctx.push(StackValue::Int32(2));
            ctx.push(StackValue::Int32(3));
            assert!(matches!(
                intrinsic_numeric_addition(&mut ctx, full.clone(), &lookup),
                StepResult::Continue
            ));
            assert!(matches!(ctx.pop(), StackValue::Int64(5)));
            ctx.push(StackValue::Int32(4));
            ctx.push(StackValue::Int32(3));
            assert!(matches!(
                intrinsic_numeric_greater_than(&mut ctx, full.clone(), &lookup),
                StepResult::Continue
            ));
            assert!(matches!(ctx.pop(), StackValue::Int32(1)));
            ctx.push(StackValue::Int32(4));
            assert!(matches!(
                intrinsic_numeric_increment(&mut ctx, full, &lookup),
                StepResult::Continue
            ));
            assert!(matches!(ctx.pop(), StackValue::Int32(5)));
            ctx.push(StackValue::Int32(2));
            ctx.push(StackValue::Int32(3));
            assert!(matches!(
                intrinsic_numeric_addition(&mut ctx, short, &lookup),
                StepResult::Error(_)
            ));
        });
    }
}
