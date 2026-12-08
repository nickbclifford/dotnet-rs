//! Intrinsic metadata and classification.
//!
//! This module provides a unified taxonomy for intrinsic methods, allowing
//! the VM to understand WHY a method is intrinsic and HOW it should be dispatched.
//!
//! ## Intrinsic Categories
//!
//! ### Static
//! Methods that are always implemented by the VM, with no BCL implementation.
//! These are typically marked with `internal_call` or provide VM-specific functionality.
//! Examples: GC.Collect, RuntimeHelpers.InitializeArray
//!
//! ### VirtualOverride
//! Methods where the runtime type determines dispatch. The base type may have a BCL
//! implementation, but derived types in the VM override it with intrinsic implementations.
//! Examples: System.Type methods overridden by DotnetRs.RuntimeType
//!
//! ### DirectIntercept
//! Methods that MUST bypass any BCL implementation for correctness or performance.
//! The VM intercepts these calls even when a BCL implementation exists.
//! Examples: String.Length (internal representation differs), Math functions (performance)
use crate::intrinsics::{INTRINSIC_ATTR, IntrinsicMethodId, IntrinsicRegistry, MethodIntrinsicId};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::members::MethodDescription;

/// Classification of intrinsic methods based on their dispatch behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntrinsicKind {
    /// Always use VM implementation. No BCL code exists or is ignored.
    /// Typically used for VM-specific operations (GC, reflection internals, etc.)
    Static,

    /// Runtime type determines dispatch. Used when derived types override base intrinsics.
    /// The VM checks the actual runtime type of `this` to select the appropriate handler.
    VirtualOverride,

    /// Must intercept and bypass BCL implementation.
    /// Used when VM's internal representation differs or for performance-critical operations.
    DirectIntercept,
}

/// Metadata about an intrinsic method.
///
/// This provides documentation and classification for each intrinsic,
/// making the codebase more maintainable and easier to understand.
#[derive(Clone)]
pub struct IntrinsicMetadata {
    /// The kind of intrinsic, determining dispatch behavior
    pub kind: IntrinsicKind,

    /// The handler ID that implements this intrinsic
    pub handler: MethodIntrinsicId,

    /// Native entry owns fallback selection and retention; direct handlers do not.
    pub uses_native_entry: bool,

    /// Human-readable explanation of why this method is intrinsic.
    /// Should explain the technical reason (e.g., "VM internal representation",
    /// "performance optimization", "no BCL implementation available")
    pub reason: &'static str,

    /// Optional filter to distinguish between overloads.
    /// If present, this function must return true for the intrinsic to match.
    pub signature_filter: Option<fn(&MethodDescription) -> bool>,
}

impl IntrinsicMetadata {
    /// Creates new intrinsic metadata.
    pub const fn new(
        kind: IntrinsicKind,
        handler: IntrinsicMethodId,
        reason: &'static str,
    ) -> Self {
        Self {
            kind,
            handler,
            uses_native_entry: false,
            reason,
            signature_filter: None,
        }
    }

    /// Creates new intrinsic metadata with a signature filter.
    pub const fn with_filter(
        kind: IntrinsicKind,
        handler: IntrinsicMethodId,
        reason: &'static str,
        filter: fn(&MethodDescription) -> bool,
    ) -> Self {
        Self {
            kind,
            handler,
            uses_native_entry: false,
            reason,
            signature_filter: Some(filter),
        }
    }

    /// Creates metadata for a static intrinsic.
    pub const fn static_intrinsic(handler: IntrinsicMethodId, reason: &'static str) -> Self {
        Self::new(IntrinsicKind::Static, handler, reason)
    }

    /// Creates metadata for a virtual override intrinsic.
    pub const fn virtual_override(handler: IntrinsicMethodId, reason: &'static str) -> Self {
        Self::new(IntrinsicKind::VirtualOverride, handler, reason)
    }

    /// Creates metadata for a direct intercept intrinsic.
    pub const fn direct_intercept(handler: IntrinsicMethodId, reason: &'static str) -> Self {
        Self::new(IntrinsicKind::DirectIntercept, handler, reason)
    }
}

/// Result of intrinsic classification.
pub type ClassificationResult = Option<IntrinsicMetadata>;

/// Classifies a method to determine if it's intrinsic and what kind.
///
/// This is the single source of truth for intrinsic detection. It checks
/// all possible sources in a consistent order:
/// 1. Registry → Returns associated metadata (primary source)
/// 2. `internal_call` flag → Static intrinsic
/// 3. IntrinsicAttribute → Not in the registry: runs its managed body, or is `Missing` without one
///
/// # Arguments
/// * `method` - The method to classify
/// * `loader` - Assembly loader for attribute resolution
/// * `registry` - Intrinsic registry for dynamic intrinsics (set to None during bootstrap)
///
/// # Returns
/// `Some(IntrinsicMetadata)` if the method is intrinsic, `None` otherwise.
pub fn classify_intrinsic(
    method: &MethodDescription,
    loader: &AssemblyLoader,
    registry: Option<&IntrinsicRegistry>,
) -> ClassificationResult {
    classify_intrinsic_with_signature(method, loader, registry, method.signature())
}

/// Reuse the decoded target signature when the invocation also needs its operand/result shape.
pub(crate) fn classify_intrinsic_with_signature(
    method: &MethodDescription,
    loader: &AssemblyLoader,
    registry: Option<&IntrinsicRegistry>,
    signature: &dotnetdll::prelude::ManagedMethod<dotnetdll::prelude::MethodType>,
) -> ClassificationResult {
    // 1. Check registry first if available (most efficient and now source of truth)
    if let Some(registry) = registry
        && let Some(metadata) = registry.get_metadata_with_signature(method, loader, signature)
    {
        return Some(metadata);
    }

    // 2. Check internal_call flag - fall back to generic static if registry didn't have it
    if method.method().internal_call {
        // We still check registry.get(&method) in case it's registered without full metadata
        if let Some(registry) = registry
            && let Some(handler) = registry.get(method, loader)
        {
            return Some(IntrinsicMetadata::static_intrinsic(
                handler,
                "Marked as internal_call in metadata",
            ));
        }
        return None;
    }

    // 3. Check for IntrinsicAttribute
    let method_attrs = method
        .resolution()
        .definition()
        .method_attributes(method.method_index())
        .unwrap_or_default();
    for a in method_attrs {
        if let Ok(ctor) = loader.locate_attribute(method.resolution(), &a)
            && ctor.parent.type_name() == INTRINSIC_ATTR
        {
            // If we're here, it means the intrinsic was NOT found in the registry (step 1).
            //
            // ECMA-335 does not know this attribute: it only permits a JIT to expand the call. Most
            // such bodies are correct software fallbacks (`Math.Min(long, long)`,
            // `BitOperations.PopCount`, ...), so a method with a body runs that body. Some bodies
            // only call themselves and rely on the JIT always expanding them
            // (`Volatile.ReadBarrier`, `Math.ReciprocalEstimate`, `Thread.FastPollGC`, ...);
            // running those would recurse until the stack overflows, so they stay missing, as does
            // a method without a body.
            if let Some(body) = method.body()
                && !body_calls_itself(method, body)
            {
                return None;
            }
            return Some(IntrinsicMetadata::direct_intercept(
                MethodIntrinsicId::Missing,
                "Marked with IntrinsicAttribute but not implemented",
            ));
        }
    }

    None
}

/// Cheap conservative check for the two sources of intrinsic metadata on a bodied `.cctor`.
/// Derive the registry candidates from the same generated entries used by classification.
pub(crate) fn may_intercept_cctor(method: &MethodDescription, loader: &AssemblyLoader) -> bool {
    use crate::intrinsics::{INTRINSIC_ENTRIES, StaticIntrinsicHandler};
    use std::sync::LazyLock;

    static REGISTERED_TYPES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
        INTRINSIC_ENTRIES
            .iter()
            .filter(|entry| {
                entry.member_name == ".cctor"
                    && entry.is_static
                    && entry.arity == 0
                    && matches!(entry.handler, StaticIntrinsicHandler::Method(_))
            })
            .map(|entry| entry.type_name)
            .collect()
    });
    let raw_name = method.parent.type_name();
    let name = loader.canonical_type_name(&raw_name).replace('/', "+");
    REGISTERED_TYPES.contains(&name.as_str())
        || method
            .resolution()
            .definition()
            .method_attributes(method.method_index())
            .is_ok_and(|attrs| !attrs.is_empty())
}

/// Whether `body` contains a direct `call`/`callvirt`/`jmp` to `method`'s own definition, the shape
/// of an `[Intrinsic]` method the JIT must always expand.
fn body_calls_itself(method: &MethodDescription, body: &dotnetdll::prelude::body::Method) -> bool {
    use dotnetdll::prelude::{Instruction, MethodSource, UserMethod};

    let own = method.method_index();
    body.instructions.iter().any(|instruction| {
        let source = match instruction {
            Instruction::Call { param0, .. } | Instruction::CallVirtual { param0, .. } => param0,
            Instruction::Jump(target) => {
                return matches!(target, MethodSource::User(UserMethod::Definition(d)) if *d == own);
            }
            _ => return false,
        };
        let user = match source {
            MethodSource::User(user) => user,
            MethodSource::Generic(generic) => &generic.base,
        };
        matches!(user, UserMethod::Definition(d) if *d == own)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(miri))]
    fn marvin_seed_uses_intrinsic_only_in_fuzzing() {
        use dotnet_types::generics::GenericLookup;
        use dotnetdll::prelude::MethodMemberIndex;

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let ty = loader.corlib_type("System.Marvin").unwrap();
        let index = ty
            .definition()
            .methods
            .iter()
            .position(|m| m.name == "GenerateSeed")
            .unwrap();
        let method = MethodDescription::new(
            ty.clone(),
            GenericLookup::default(),
            ty.resolution.clone(),
            MethodMemberIndex::Method(index),
        );
        let registry = IntrinsicRegistry::initialize();
        assert_eq!(
            registry.get_metadata(&method, &loader).is_some(),
            cfg!(feature = "fuzzing")
        );
    }

    #[test]
    #[cfg(not(miri))]
    fn unregistered_intrinsic_runs_body_unless_it_only_recurses() {
        use dotnet_types::generics::GenericLookup;
        use dotnetdll::prelude::MethodMemberIndex;

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let registry = IntrinsicRegistry::initialize();
        let classify = |type_name: &str, accept: &dyn Fn(&MethodDescription) -> bool| {
            let ty = loader.corlib_type(type_name).unwrap();
            let method = (0..ty.definition().methods.len())
                .map(|index| {
                    MethodDescription::new(
                        ty.clone(),
                        GenericLookup::default(),
                        ty.resolution.clone(),
                        MethodMemberIndex::Method(index),
                    )
                })
                .find(|method| accept(method))
                .unwrap();
            classify_intrinsic(&method, &loader, Some(&registry)).map(|m| m.handler)
        };

        // `ReadBarrier() => ReadBarrier();` only works when the JIT expands it.
        assert_eq!(
            classify("System.Threading.Volatile", &|m| m.method().name
                == "ReadBarrier"),
            Some(MethodIntrinsicId::Missing)
        );
        // `Math.Min(long, long)` has a correct managed body and no handler.
        assert_eq!(
            classify("System.Math", &|m| {
                m.method().name == "Min"
                    && format!("{:?}", m.signature().parameters[0].1).contains("Int64")
            }),
            None
        );
    }

    #[test]
    #[cfg(not(miri))]
    fn span_copy_methods_are_not_intercepted() {
        use dotnet_types::generics::GenericLookup;
        use dotnetdll::prelude::MethodMemberIndex;

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let registry = IntrinsicRegistry::initialize();
        for name in ["System.Span`1", "System.ReadOnlySpan`1"] {
            let ty = loader.corlib_type(name).unwrap();
            for method_name in ["CopyTo", "TryCopyTo"] {
                let method = (0..ty.definition().methods.len())
                    .map(|index| {
                        MethodDescription::new(
                            ty.clone(),
                            GenericLookup::default(),
                            ty.resolution.clone(),
                            MethodMemberIndex::Method(index),
                        )
                    })
                    .find(|method| method.method().name == method_name)
                    .unwrap();
                assert!(
                    registry.get_metadata(&method, &loader).is_none(),
                    "{name}::{method_name} is intercepted"
                );
            }
        }
    }

    #[test]
    #[cfg(not(miri))]
    fn array_data_reference_overloads_are_intercepted() {
        use dotnet_types::generics::GenericLookup;
        use dotnetdll::prelude::MethodMemberIndex;

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let registry = IntrinsicRegistry::initialize();
        let ty = loader
            .corlib_type("System.Runtime.InteropServices.MemoryMarshal")
            .unwrap();
        let methods: Vec<_> = (0..ty.definition().methods.len())
            .map(|index| {
                MethodDescription::new(
                    ty.clone(),
                    GenericLookup::default(),
                    ty.resolution.clone(),
                    MethodMemberIndex::Method(index),
                )
            })
            .filter(|method| method.method().name == "GetArrayDataReference")
            .collect();
        assert_eq!(methods.len(), 2);
        for method in methods {
            assert!(registry.get_metadata(&method, &loader).is_some());
        }
    }

    #[test]
    #[cfg(not(miri))]
    fn math_and_mathf_bodiless_methods_have_intrinsic_handlers() {
        use dotnet_types::generics::GenericLookup;
        use dotnetdll::prelude::MethodMemberIndex;

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let registry = IntrinsicRegistry::initialize();
        let mut missing = Vec::new();

        for type_name in ["System.Math", "System.MathF"] {
            let ty = loader.corlib_type(type_name).unwrap();
            for index in 0..ty.definition().methods.len() {
                let method = MethodDescription::new(
                    ty.clone(),
                    GenericLookup::default(),
                    ty.resolution.clone(),
                    MethodMemberIndex::Method(index),
                );
                if !method.method().internal_call && method.body().is_some() {
                    continue;
                }

                match classify_intrinsic(&method, &loader, Some(&registry)) {
                    Some(metadata) if metadata.handler != MethodIntrinsicId::Missing => {}
                    Some(metadata) => missing.push(format!(
                        "{type_name}::{} {:?} classified as {:?}",
                        method.method().name,
                        method.signature(),
                        metadata.handler,
                    )),
                    None => missing.push(format!(
                        "{type_name}::{} {:?} was not classified",
                        method.method().name,
                        method.signature(),
                    )),
                }
            }
        }

        assert!(
            missing.is_empty(),
            "bodiless Math/MathF methods need executable handlers:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn test_metadata_constructors() {
        use crate::intrinsics::StaticIntrinsicHandler;

        let registered_handler = crate::intrinsics::INTRINSIC_ENTRIES
            .iter()
            .find_map(|entry| match entry.handler {
                StaticIntrinsicHandler::Method(handler)
                    if handler != MethodIntrinsicId::Missing =>
                {
                    Some(handler)
                }
                _ => None,
            })
            .expect("generated table contains executable method handlers");
        let missing_handler = MethodIntrinsicId::Missing;

        let static_meta = IntrinsicMetadata::static_intrinsic(
            registered_handler,
            "VM implementation without a managed fallback",
        );
        let virtual_meta = IntrinsicMetadata::virtual_override(
            missing_handler,
            "Runtime-type handler is resolved separately",
        );
        let intercept_meta = IntrinsicMetadata::direct_intercept(
            registered_handler,
            "VM representation differs from the managed implementation",
        );

        assert_eq!(static_meta.kind, IntrinsicKind::Static);
        assert_eq!(static_meta.handler, registered_handler);
        assert_eq!(
            static_meta.reason,
            "VM implementation without a managed fallback"
        );
        assert_eq!(virtual_meta.kind, IntrinsicKind::VirtualOverride);
        assert_eq!(virtual_meta.handler, missing_handler);
        assert_eq!(
            virtual_meta.reason,
            "Runtime-type handler is resolved separately"
        );
        assert_eq!(intercept_meta.kind, IntrinsicKind::DirectIntercept);
        assert_eq!(intercept_meta.handler, registered_handler);
        assert_eq!(
            intercept_meta.reason,
            "VM representation differs from the managed implementation"
        );
        assert_ne!(static_meta.handler, virtual_meta.handler);
    }
}
