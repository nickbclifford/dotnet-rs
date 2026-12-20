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
            // running those would recurse until the stack overflows. Other placeholders throw
            // unconditionally because the JIT must replace them (for example `Unsafe.Copy`). Both
            // shapes and bodiless concrete declarations stay missing; managed fallbacks, including
            // conditional validation throws, continue to run.
            if let Some(body) = method.body()
                && (type_virtual_throw_fallback(method, body) || !body_is_placeholder(method, body))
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

/// These `Type` virtuals deliberately throw when a subclass does not override them.
fn type_virtual_throw_fallback(
    method: &MethodDescription,
    body: &dotnetdll::prelude::body::Method,
) -> bool {
    use dotnetdll::prelude::Instruction;

    method.parent.type_name() == "System.Type"
        && method.method().virtual_member
        && method.signature().parameters.is_empty()
        && matches!(
            &*method.method().name,
            "GetGenericTypeDefinition" | "get_IsByRefLike" | "get_TypeHandle"
        )
        && all_paths_end_at_placeholder(body, |instruction| {
            matches!(instruction, Instruction::Throw | Instruction::Rethrow)
        })
}

/// Recognize JIT placeholders: every reachable path must terminate in a direct self-call or
/// throw. A returning path, exception handler or unresolved loop is not proof of a placeholder.
fn body_is_placeholder(
    method: &MethodDescription,
    body: &dotnetdll::prelude::body::Method,
) -> bool {
    use dotnetdll::prelude::{Instruction, MethodSource, UserMethod};

    let is_placeholder_exit = |instruction: &Instruction| match instruction {
        Instruction::Call { param0, .. }
        | Instruction::CallVirtual { param0, .. }
        | Instruction::Jump(param0) => {
            let user = match param0 {
                MethodSource::User(user) => user,
                MethodSource::Generic(generic) => &generic.base,
            };
            matches!(user, UserMethod::Definition(d) if *d == method.method_index())
        }
        Instruction::Throw | Instruction::Rethrow => true,
        _ => false,
    };
    all_paths_end_at_placeholder(body, is_placeholder_exit)
}

fn all_paths_end_at_placeholder(
    body: &dotnetdll::prelude::body::Method,
    is_placeholder_exit: impl Fn(&dotnetdll::prelude::Instruction) -> bool,
) -> bool {
    use dotnetdll::prelude::Instruction;

    if !body.data_sections.is_empty() {
        return false;
    }
    let mut work = vec![0];
    let mut visited = vec![false; body.instructions.len()];
    while let Some(index) = work.pop() {
        let Some(instruction) = body.instructions.get(index) else {
            return false;
        };
        if std::mem::replace(&mut visited[index], true) || is_placeholder_exit(instruction) {
            continue;
        }
        let branches: &[usize] = match instruction {
            Instruction::Branch(target) => {
                if *target <= index {
                    return false;
                }
                work.push(*target);
                continue;
            }
            Instruction::BranchEqual(target)
            | Instruction::BranchNotEqual(target)
            | Instruction::BranchGreater(_, target)
            | Instruction::BranchGreaterOrEqual(_, target)
            | Instruction::BranchLess(_, target)
            | Instruction::BranchLessOrEqual(_, target)
            | Instruction::BranchFalsy(target)
            | Instruction::BranchTruthy(target) => std::slice::from_ref(target),
            Instruction::Switch(targets) => targets,
            Instruction::Return | Instruction::Leave(_) | Instruction::Jump(_) => return false,
            _ => &[],
        };
        if branches.iter().any(|&target| target <= index) {
            return false;
        }
        work.extend(branches);
        work.push(index + 1);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(miri))]
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    enum Major {
        Net10,
        Net11,
    }

    #[cfg(not(miri))]
    impl Major {
        fn number(self) -> u16 {
            match self {
                Self::Net10 => 10,
                Self::Net11 => 11,
            }
        }

        fn name(self) -> &'static str {
            match self {
                Self::Net10 => "10",
                Self::Net11 => "11",
            }
        }
    }

    #[cfg(not(miri))]
    const BOUNDARY_ASSEMBLIES: [&str; 3] = [
        "System.Private.CoreLib",
        "System.Linq.Expressions",
        "System.Text.Json",
    ];

    #[cfg(not(miri))]
    struct MetadataSet {
        major: Major,
        directory: std::path::PathBuf,
        loader: AssemblyLoader,
        resolutions: Vec<dotnet_types::resolution::ResolutionS>,
    }

    #[cfg(not(miri))]
    fn load_boundary_metadata(
        major: Major,
        directory: &std::path::Path,
    ) -> Result<MetadataSet, String> {
        use dotnet_assemblies::SUPPORT_ASSEMBLY;

        if directory.as_os_str().is_empty() {
            return Err(format!(".NET {} metadata directory is empty", major.name()));
        }
        for name in BOUNDARY_ASSEMBLIES {
            let path = directory.join(format!("{name}.dll"));
            if !path.is_file() {
                return Err(format!(
                    ".NET {} metadata missing {}",
                    major.name(),
                    path.display()
                ));
            }
        }
        let loader =
            AssemblyLoader::new(directory.to_string_lossy().into_owned()).map_err(|error| {
                format!(
                    ".NET {} metadata directory {}: {error}",
                    major.name(),
                    directory.display()
                )
            })?;
        let mut resolutions = Vec::new();
        for name in BOUNDARY_ASSEMBLIES {
            let path = directory.join(format!("{name}.dll"));
            let resolution = loader
                .load_resolution_from_file(&path)
                .map_err(|error| format!("failed to load {}: {error}", path.display()))?;
            let identity = resolution
                .definition()
                .assembly
                .as_ref()
                .ok_or_else(|| format!("{} has no assembly identity", path.display()))?;
            if identity.name != name || identity.version.major != major.number() {
                return Err(format!(
                    "{} has assembly identity {} {}.{}.{}.{}, expected {name} major {}",
                    path.display(),
                    identity.name,
                    identity.version.major,
                    identity.version.minor,
                    identity.version.build,
                    identity.version.revision,
                    major.name()
                ));
            }
            resolutions.push(resolution);
        }
        resolutions.push(
            loader
                .get_assembly(SUPPORT_ASSEMBLY)
                .map_err(|error| format!("failed to load support assembly: {error}"))?,
        );
        Ok(MetadataSet {
            major,
            directory: directory.to_path_buf(),
            loader,
            resolutions,
        })
    }

    #[cfg(not(miri))]
    fn boundary_metadata_sets() -> Vec<MetadataSet> {
        let primary = dotnet_assemblies::find_dotnet_app_path()
            .expect("boundary audits require a .NET 10 shared framework");
        let mut directories = vec![(Major::Net10, primary)];
        if let Some(secondary) = std::env::var_os("DOTNET_BOUNDARY_SECONDARY_DIR") {
            directories.push((Major::Net11, secondary.into()));
        } else {
            println!("Skipping .NET 11 metadata: DOTNET_BOUNDARY_SECONDARY_DIR is not set");
        }
        directories
            .into_iter()
            .map(|(major, path)| {
                load_boundary_metadata(major, &path).unwrap_or_else(|error| panic!("{error}"))
            })
            .collect()
    }

    #[test]
    #[cfg(not(miri))]
    fn boundary_metadata_rejects_invalid_inputs() {
        use std::{
            fs,
            time::{SystemTime, UNIX_EPOCH},
        };

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let directory = std::env::temp_dir().join(format!(
            "boundary-metadata-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert!(load_boundary_metadata(Major::Net11, std::path::Path::new("")).is_err());
        assert!(load_boundary_metadata(Major::Net11, &directory).is_err());
        fs::create_dir(&directory).unwrap();
        for name in BOUNDARY_ASSEMBLIES {
            let file = format!("{name}.dll");
            fs::copy(runtime.join(&file), directory.join(&file)).unwrap();
        }
        assert!(
            load_boundary_metadata(Major::Net11, &directory)
                .err()
                .unwrap()
                .contains("expected System.Private.CoreLib major 11")
        );
        for name in BOUNDARY_ASSEMBLIES {
            let path = directory.join(format!("{name}.dll"));
            let saved = directory.join(format!("{name}.saved"));
            fs::rename(&path, &saved).unwrap();
            assert!(
                load_boundary_metadata(Major::Net11, &directory)
                    .err()
                    .unwrap()
                    .contains(name)
            );
            fs::rename(saved, path).unwrap();
        }
        fs::remove_dir_all(directory).unwrap();
    }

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
    fn intrinsic_body_fallbacks_distinguish_registered_handlers_and_software() {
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

        // The self-recursive CoreLib body must resolve to the registered fence handler.
        assert!(
            classify("System.Threading.Volatile", &|m| m.method().name
                == "ReadBarrier")
            .is_some_and(|handler| handler != MethodIntrinsicId::Missing)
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
    fn throw_only_body_predicate_distinguishes_unconditional_placeholders() {
        use dotnet_types::generics::GenericLookup;
        use dotnetdll::prelude::{Instruction, MethodMemberIndex, MethodSource, UserMethod, body};

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let exception_type = loader
            .corlib_type("System.PlatformNotSupportedException")
            .unwrap();
        let constructor = (0..exception_type.definition().methods.len())
            .map(|index| {
                MethodDescription::new(
                    exception_type.clone(),
                    GenericLookup::default(),
                    exception_type.resolution.clone(),
                    MethodMemberIndex::Method(index),
                )
            })
            .find(|method| {
                method.method().name == ".ctor" && method.signature().parameters.is_empty()
            })
            .unwrap();
        let constructor_index = constructor.method_index();
        let constructor_prologue = body::Method::new(vec![
            Instruction::NewObject(UserMethod::Definition(constructor_index)),
            Instruction::Pop,
            Instruction::Call {
                tail_call: false,
                param0: MethodSource::User(UserMethod::Definition(constructor_index)),
            },
            Instruction::Throw,
        ]);
        let throws = |instruction: &Instruction| matches!(instruction, Instruction::Throw);
        assert!(all_paths_end_at_placeholder(&constructor_prologue, throws));
        let unconditional_throw_after_branch = body::Method::new(vec![
            Instruction::BranchTruthy(2),
            Instruction::NoOperation,
            Instruction::LoadNull,
            Instruction::Throw,
        ]);
        assert!(all_paths_end_at_placeholder(
            &unconditional_throw_after_branch,
            throws
        ));

        let conditional_validation = body::Method::new(vec![
            Instruction::BranchTruthy(3),
            Instruction::LoadNull,
            Instruction::Throw,
            Instruction::Return,
        ]);
        assert!(!all_paths_end_at_placeholder(
            &conditional_validation,
            throws
        ));

        let software_fallback =
            body::Method::new(vec![Instruction::LoadArgument(0), Instruction::Return]);
        assert!(!all_paths_end_at_placeholder(&software_fallback, throws));

        // Type.IsAssignableFrom conditionally calls itself as part of its real managed fallback.
        let type_type = loader.corlib_type("System.Type").unwrap();
        let assignable = (0..type_type.definition().methods.len())
            .map(|index| {
                MethodDescription::new(
                    type_type.clone(),
                    GenericLookup::default(),
                    type_type.resolution.clone(),
                    MethodMemberIndex::Method(index),
                )
            })
            .find(|method| method.method().name == "IsAssignableFrom")
            .unwrap();
        let body = assignable.body().unwrap();
        assert!(!body_is_placeholder(&assignable, body));
    }

    #[test]
    #[cfg(not(miri))]
    fn type_virtual_throw_fallbacks_have_runtime_overrides() {
        use dotnet_types::{WellKnown, generics::GenericLookup};

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let registry = IntrinsicRegistry::initialize();
        let base = loader.corlib_type("System.Type").unwrap();
        let runtime_type = loader.corlib_wkt(WellKnown::RuntimeType).unwrap();
        for name in [
            "GetGenericTypeDefinition",
            "get_IsByRefLike",
            "get_TypeHandle",
        ] {
            let find = |parent: &dotnet_types::TypeDescription| {
                declared_method_indices(parent)
                    .into_iter()
                    .map(|index| {
                        MethodDescription::new(
                            parent.clone(),
                            GenericLookup::default(),
                            parent.resolution.clone(),
                            index,
                        )
                    })
                    .find(|method| {
                        method.method().name == name && method.signature().parameters.is_empty()
                    })
                    .expect("virtual method exists")
            };
            let fallback = find(&base);
            assert!(
                type_virtual_throw_fallback(&fallback, fallback.body().unwrap()),
                "{name}"
            );
            assert!(
                classify_intrinsic(&fallback, &loader, Some(&registry)).is_none(),
                "{name}"
            );
            let implementation = find(&runtime_type);
            assert!(implementation.method().virtual_member, "{name}");
            assert!(implementation.method().internal_call, "{name}");
            assert!(registry.get(&implementation, &loader).is_some(), "{name}");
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

    #[cfg(not(miri))]
    fn declared_method_indices(
        parent: &dotnet_types::TypeDescription,
    ) -> Vec<dotnetdll::prelude::MethodMemberIndex> {
        use dotnetdll::prelude::MethodMemberIndex;

        let mut declared_methods = (0..parent.definition().methods.len())
            .map(MethodMemberIndex::Method)
            .collect::<Vec<_>>();
        for (index, property) in parent.definition().properties.iter().enumerate() {
            if property.getter.is_some() {
                declared_methods.push(MethodMemberIndex::PropertyGetter(index));
            }
            if property.setter.is_some() {
                declared_methods.push(MethodMemberIndex::PropertySetter(index));
            }
            for other in 0..property.other.len() {
                declared_methods.push(MethodMemberIndex::PropertyOther {
                    property: index,
                    other,
                });
            }
        }
        for (index, event) in parent.definition().events.iter().enumerate() {
            declared_methods.push(MethodMemberIndex::EventAdd(index));
            declared_methods.push(MethodMemberIndex::EventRemove(index));
            if event.raise_event.is_some() {
                declared_methods.push(MethodMemberIndex::EventRaise(index));
            }
            for other in 0..event.other.len() {
                declared_methods.push(MethodMemberIndex::EventOther {
                    event: index,
                    other,
                });
            }
        }
        declared_methods
    }

    #[test]
    #[cfg(not(miri))]
    fn non_runnable_public_intrinsics_are_handled() {
        use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
        use dotnetdll::prelude::{
            Accessibility as MemberAccess, MemberAccessibility, ResolvedDebug,
        };
        use dotnetdll::resolved::types::Accessibility as TypeAccess;
        use std::collections::BTreeMap;

        fn effectively_public(
            resolution: &dotnet_types::resolution::ResolutionS,
            index: dotnetdll::prelude::TypeIndex,
        ) -> bool {
            let definition = &resolution.definition()[index];
            match definition.flags.accessibility {
                TypeAccess::Public => definition.encloser.is_none(),
                TypeAccess::Nested(MemberAccess::Public) => definition
                    .encloser
                    .is_some_and(|outer| effectively_public(resolution, outer)),
                _ => false,
            }
        }

        // C# extension blocks emit a signature-only grouping type. The executable API is
        // emitted separately on the enclosing static class and is audited there.
        fn is_extension_group(parent: &TypeDescription, loader: &AssemblyLoader) -> bool {
            let ty = parent.definition();
            if !ty.flags.special_name || ty.encloser.is_none() || !ty.name.starts_with("<G>$") {
                return false;
            }
            parent
                .resolution
                .definition()
                .type_attributes(parent.index)
                .is_ok_and(|attrs| {
                    attrs.iter().any(|attr| {
                        loader
                            .locate_attribute(parent.resolution.clone(), attr)
                            .is_ok_and(|ctor| {
                                ctor.parent.type_name()
                                    == "System.Runtime.CompilerServices.ExtensionAttribute"
                            })
                    })
                })
        }

        // These are deliberately exact signature identities. A gap records why the managed body is
        // not executable and must never turn into a broad type/name exception.
        const KNOWN_GAPS: &[(&str, &str, &str, &str)] = &[
            (
                "System.Runtime.Intrinsics.X86.AvxVnni/V512",
                "MultiplyWideningAndAdd",
                "static valuetype System.Runtime.Intrinsics.Vector512`1<int> (valuetype System.Runtime.Intrinsics.Vector512`1<int>, valuetype System.Runtime.Intrinsics.Vector512`1<short>, valuetype System.Runtime.Intrinsics.Vector512`1<short>)",
                "AVX-VNNI V512 JIT-only ISA intrinsic; vector ISA execution is outside the VM intrinsic boundary.",
            ),
            (
                "System.Runtime.Intrinsics.X86.AvxVnni/V512",
                "MultiplyWideningAndAdd",
                "static valuetype System.Runtime.Intrinsics.Vector512`1<int> (valuetype System.Runtime.Intrinsics.Vector512`1<int>, valuetype System.Runtime.Intrinsics.Vector512`1<byte>, valuetype System.Runtime.Intrinsics.Vector512`1<sbyte>)",
                "AVX-VNNI V512 JIT-only ISA intrinsic; vector ISA execution is outside the VM intrinsic boundary.",
            ),
            (
                "System.Runtime.Intrinsics.X86.AvxVnni/V512",
                "MultiplyWideningAndAddSaturate",
                "static valuetype System.Runtime.Intrinsics.Vector512`1<int> (valuetype System.Runtime.Intrinsics.Vector512`1<int>, valuetype System.Runtime.Intrinsics.Vector512`1<short>, valuetype System.Runtime.Intrinsics.Vector512`1<short>)",
                "AVX-VNNI V512 JIT-only ISA intrinsic; vector ISA execution is outside the VM intrinsic boundary.",
            ),
            (
                "System.Runtime.Intrinsics.X86.AvxVnni/V512",
                "MultiplyWideningAndAddSaturate",
                "static valuetype System.Runtime.Intrinsics.Vector512`1<int> (valuetype System.Runtime.Intrinsics.Vector512`1<int>, valuetype System.Runtime.Intrinsics.Vector512`1<byte>, valuetype System.Runtime.Intrinsics.Vector512`1<sbyte>)",
                "AVX-VNNI V512 JIT-only ISA intrinsic; vector ISA execution is outside the VM intrinsic boundary.",
            ),
        ];

        let registry = IntrinsicRegistry::initialize();
        let mut all_candidates = Vec::new();
        let mut failures = Vec::new();
        let mut total_by_major = BTreeMap::new();
        let metadata_sets = boundary_metadata_sets();
        for metadata in &metadata_sets {
            let major = metadata.major;
            let loader = &metadata.loader;
            let corelib = &metadata.resolutions[0];
            let mut major_candidates = Vec::new();
            let mut observed_gaps = std::collections::BTreeSet::new();

            for (type_index, _) in corelib.definition().enumerate_type_definitions() {
                if !effectively_public(corelib, type_index) {
                    continue;
                }
                let parent = TypeDescription::new(corelib.clone(), type_index);
                if is_extension_group(&parent, loader) {
                    continue;
                }
                for method_index in declared_method_indices(&parent) {
                    let method = MethodDescription::new(
                        parent.clone(),
                        GenericLookup::default(),
                        corelib.clone(),
                        method_index,
                    );
                    if method.method().accessibility
                        != MemberAccessibility::Access(MemberAccess::Public)
                        || method.method().abstract_member
                    {
                        continue;
                    }
                    let intrinsic = method
                        .resolution()
                        .definition()
                        .method_attributes(method.method_index())
                        .unwrap_or_default()
                        .iter()
                        .any(|attribute| {
                            loader
                                .locate_attribute(method.resolution(), attribute)
                                .is_ok_and(|ctor| ctor.parent.type_name() == INTRINSIC_ATTR)
                        });
                    if !intrinsic {
                        continue;
                    }
                    let non_runnable = match method.body() {
                        None => true,
                        Some(body) => {
                            body_is_placeholder(&method, body)
                                && !type_virtual_throw_fallback(&method, body)
                        }
                    };
                    if !non_runnable {
                        continue;
                    }

                    let signature = method.signature().show(method.resolution().definition());
                    let raw_type_name = method.parent.type_name();
                    let type_name = loader.canonical_type_name(&raw_type_name);
                    let identity = format!("{type_name}::{} {signature}", method.method().name);
                    let classification = classify_intrinsic(&method, loader, Some(&registry));
                    let handler = classification
                        .as_ref()
                        .map(|metadata| metadata.handler != MethodIntrinsicId::Missing)
                        .unwrap_or(false);
                    let known_gap = KNOWN_GAPS.iter().enumerate().find(
                        |(_, (candidate_type, candidate_method, candidate_signature, _))| {
                            *candidate_type == type_name
                                && *candidate_method == method.method().name
                                && *candidate_signature == signature
                        },
                    );
                    let status = if handler {
                        "handled".to_owned()
                    } else if let Some((index, (_, _, _, reason))) = known_gap
                        && major == Major::Net11
                    {
                        observed_gaps.insert(index);
                        format!("known gap: {reason}")
                    } else {
                        failures.push(format!(".NET {}: {identity}", major.name()));
                        "MISSING HANDLER OR GAP REASON".to_owned()
                    };
                    major_candidates.push(format!("{identity} [{status}]"));
                }
            }
            if major == Major::Net11 {
                for (index, (ty, name, signature, reason)) in KNOWN_GAPS.iter().enumerate() {
                    if reason.trim().is_empty() || !observed_gaps.contains(&index) {
                        failures.push(format!(
                            ".NET 11: empty or stale known gap: {ty}::{name} {signature}"
                        ));
                    }
                }
            }
            major_candidates.sort();
            total_by_major.insert(major, major_candidates.len());
            all_candidates.extend(
                major_candidates
                    .iter()
                    .map(|candidate| format!(".NET {}: {candidate}", major.name())),
            );
        }
        all_candidates.sort();
        assert!(
            total_by_major.values().all(|count| *count > 0),
            "no non-runnable public CoreLib [Intrinsic] methods found in a checked major"
        );
        assert!(
            failures.is_empty(),
            "non-runnable public CoreLib [Intrinsic] methods need handlers or exact known gaps.\nInventory:\n{}\nFailures:\n{}",
            all_candidates.join("\n"),
            failures.join("\n")
        );
        for metadata in &metadata_sets {
            println!(
                "non_runnable_public_intrinsics_are_handled: .NET {} metadata {}: {} candidates checked",
                metadata.major.name(),
                metadata.directory.display(),
                total_by_major[&metadata.major]
            );
        }
    }

    #[test]
    #[cfg(not(miri))]
    fn registration_keys_resolve() {
        use crate::intrinsics::{
            INTRINSIC_ENTRIES, INTRINSIC_LOOKUP, StaticIntrinsicEntry, StaticIntrinsicHandler,
        };
        use dotnet_types::{
            TypeDescription,
            generics::GenericLookup,
            members::{FieldDescription, MethodDescription},
        };
        use std::collections::HashSet;

        // These are deliberately keyed by generated key and handler identity: multiple
        // independently filtered candidates can share one generated lookup key. A final type
        // marker disambiguates the ThreadLocalNode overload, whose generated filter can only check
        // its primitive `int` argument.
        const MAJOR_SPECIFIC_ENTRIES: &[(&str, &str, Major, Option<&str>)] = &[
            (
                "M:System.Runtime.Intrinsics.X86.AvxVnni+V512::get_IsSupported#0:S",
                "method:System_Runtime_Intrinsics_X86_AvxVnni_V512_get_IsSupported_b8b6560eb5d3d62c",
                Major::Net11,
                None,
            ),
            (
                "M:System.MulticastDelegate::Equals#2:I",
                "method:System_MulticastDelegate_Equals_2ef58a12f5e82745",
                Major::Net10,
                None,
            ),
            (
                "M:System.MulticastDelegate::GetHashCode#1:I",
                "method:System_MulticastDelegate_GetHashCode_1421ed2bdeec6a44",
                Major::Net10,
                None,
            ),
            (
                "M:System.Threading.ManagedThreadId::get_Current#0:S",
                "method:System_Threading_ManagedThreadId_get_Current_aa4529a454b0cda7",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.ManagedThreadId::get_CurrentManagedThreadIdUnchecked#0:S",
                "method:System_Threading_ManagedThreadId_get_CurrentManagedThreadIdUnchecked_6bd99d0289700325",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.Monitor::IsEnteredNative#1:S",
                "method:System_Threading_Monitor_IsEnteredNative_fb61c54752f9f46b",
                Major::Net10,
                None,
            ),
            (
                "M:System.Threading.Monitor::TryEnter_FastPath#1:S",
                "method:System_Threading_Monitor_TryEnter_FastPath_87e6b413d1a80370",
                Major::Net10,
                None,
            ),
            (
                "M:System.Threading.Monitor::TryEnter_FastPath_WithTimeout#2:S",
                "method:System_Threading_Monitor_TryEnter_FastPath_WithTimeout_cbf93f3b6e7975a8",
                Major::Net10,
                None,
            ),
            (
                "M:System.Threading.ObjectHeader::AcquireThinLock#1:S",
                "method:System_Threading_ObjectHeader_AcquireThinLock_179c9fd1fc55f4a2",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.ObjectHeader::IsAcquired#1:S",
                "method:System_Threading_ObjectHeader_IsAcquired_272f8939fcd6f5b3",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.ObjectHeader::Release#1:S",
                "method:System_Threading_ObjectHeader_Release_626206163e7a8015",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.ObjectHeader::TryAcquireThinLock#2:S",
                "method:System_Threading_ObjectHeader_TryAcquireThinLock_ca95eaf9f7655f46",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.ThreadPool::EnsureWorkerRequested#0:S",
                "method:System_Threading_ThreadPool_EnsureWorkerRequested_8ba13b7ef6589696",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.ThreadPool::GetOrCreateThreadLocalCompletionCountNode#0:S",
                "method:System_Threading_ThreadPool_GetOrCreateThreadLocalCompletionCountNode_7c496e8680d7fbed",
                Major::Net11,
                None,
            ),
            (
                "M:System.Threading.ThreadPool::GetOrCreateThreadLocalCompletionCountObject#0:S",
                "method:System_Threading_ThreadPool_GetOrCreateThreadLocalCompletionCountObject_40643ecdbf035312",
                Major::Net10,
                None,
            ),
            (
                "M:System.Threading.ThreadPool::NotifyWorkItemComplete#2:S",
                "method:System_Threading_ThreadPool_NotifyWorkItemComplete_9b9b5826a9ce4cb8",
                Major::Net10,
                None,
            ),
            (
                "M:System.Threading.ThreadPool::NotifyWorkItemComplete#2:S",
                "method:System_Threading_ThreadPool_NotifyWorkItemComplete_c490090312013b54",
                Major::Net11,
                Some("ThreadLocalNode"),
            ),
            (
                "M:System.Threading.ThreadPool::RequestWorkerThread#0:S",
                "method:System_Threading_ThreadPool_RequestWorkerThread_7bbb0fed8a4c4744",
                Major::Net10,
                None,
            ),
            (
                "M:System.Threading.ThreadPool::YieldFromDispatchLoop#1:S",
                "method:System_Threading_ThreadPool_YieldFromDispatchLoop_5677d4a7877fab6d",
                Major::Net11,
                None,
            ),
        ];

        fn normalized_type_name(loader: &AssemblyLoader, name: &str) -> String {
            loader.canonical_type_name(name).replace('/', "+")
        }

        fn generated_entry_key(entry: &StaticIntrinsicEntry) -> String {
            match entry.handler {
                StaticIntrinsicHandler::Method(_) => format!(
                    "M:{}::{}#{}:{}",
                    entry.type_name,
                    entry.member_name,
                    entry.arity,
                    if entry.is_static { "S" } else { "I" }
                ),
                StaticIntrinsicHandler::Field(_) => format!(
                    "F:{}::{}:{}",
                    entry.type_name,
                    entry.member_name,
                    if entry.is_static { "S" } else { "I" }
                ),
            }
        }

        fn handler_identity(entry: &StaticIntrinsicEntry) -> String {
            match entry.handler {
                StaticIntrinsicHandler::Method(handler) => format!("method:{handler:?}"),
                StaticIntrinsicHandler::Field(handler) => format!("field:{handler:?}"),
            }
        }

        fn entry_identity(key: &str, entry: &StaticIntrinsicEntry) -> String {
            format!("{key} [{}]", handler_identity(entry))
        }

        let metadata_sets = boundary_metadata_sets();

        let registry = IntrinsicRegistry::initialize();
        let mut inventory = Vec::new();
        let mut failures = Vec::new();
        let mut seen_entries = HashSet::new();
        let mut range_occurrences = vec![0usize; INTRINSIC_ENTRIES.len()];
        let mut seen_exception_identities = HashSet::new();

        for (lookup_key, range) in INTRINSIC_LOOKUP.entries() {
            let end = range.start.saturating_add(range.len);
            if end > INTRINSIC_ENTRIES.len() {
                failures.push(format!(
                    "key/range failure: {lookup_key} has invalid range {range:?}"
                ));
                continue;
            }
            for (entry_index, entry) in INTRINSIC_ENTRIES[range.start..end].iter().enumerate() {
                let entry_index = range.start + entry_index;
                seen_entries.insert(entry_index);
                range_occurrences[entry_index] += 1;
                let identity = entry_identity(lookup_key, entry);
                let entry_key = generated_entry_key(entry);
                let mut report = format!("{identity} registered-key={entry_key}");
                if entry_key != *lookup_key {
                    failures.push(format!(
                        "key/range failure: {identity} is in generated key {lookup_key}, but its registration fields form {entry_key}"
                    ));
                }

                let missing_handler = match entry.handler {
                    StaticIntrinsicHandler::Method(handler) => {
                        handler == MethodIntrinsicId::Missing
                    }
                    StaticIntrinsicHandler::Field(handler) => {
                        handler == crate::intrinsics::FieldIntrinsicId::Missing
                    }
                };

                let mut major_results = Vec::new();
                for metadata in &metadata_sets {
                    let target_name = normalized_type_name(&metadata.loader, entry.type_name);
                    let mut declared = 0usize;
                    let mut selected = 0usize;
                    let mut selected_declarations = Vec::new();
                    let mut rejected_declarations = Vec::new();

                    match entry.handler {
                        StaticIntrinsicHandler::Method(_) => {
                            for resolution in &metadata.resolutions {
                                for (type_index, _) in
                                    resolution.definition().enumerate_type_definitions()
                                {
                                    let parent =
                                        TypeDescription::new(resolution.clone(), type_index);
                                    if normalized_type_name(&metadata.loader, &parent.type_name())
                                        != target_name
                                    {
                                        continue;
                                    }
                                    for member_index in declared_method_indices(&parent) {
                                        let method = MethodDescription::new(
                                            parent.clone(),
                                            GenericLookup::default(),
                                            resolution.clone(),
                                            member_index,
                                        );
                                        let mut key_buffer = [0u8; 512];
                                        let Some(actual_key) = registry.method_key_for_test(
                                            &method,
                                            &metadata.loader,
                                            method.signature(),
                                            &mut key_buffer,
                                        ) else {
                                            continue;
                                        };
                                        if actual_key != *lookup_key {
                                            continue;
                                        }
                                        declared += 1;
                                        let accepted =
                                            entry.filter.is_none_or(|filter| filter(&method));
                                        let declaration = format!("{method:?}");
                                        if accepted {
                                            selected += 1;
                                            selected_declarations.push(declaration);
                                        } else {
                                            rejected_declarations.push(declaration);
                                        }
                                    }
                                }
                            }
                        }
                        StaticIntrinsicHandler::Field(_) => {
                            for resolution in &metadata.resolutions {
                                for (type_index, _) in
                                    resolution.definition().enumerate_type_definitions()
                                {
                                    let parent =
                                        TypeDescription::new(resolution.clone(), type_index);
                                    if normalized_type_name(&metadata.loader, &parent.type_name())
                                        != target_name
                                    {
                                        continue;
                                    }
                                    for index in 0..parent.definition().fields.len() {
                                        let field = FieldDescription::new(
                                            parent.clone(),
                                            resolution.clone(),
                                            index,
                                        );
                                        let mut key_buffer = [0u8; 512];
                                        let Some(actual_key) = registry.field_key_for_test(
                                            &field,
                                            &metadata.loader,
                                            &mut key_buffer,
                                        ) else {
                                            continue;
                                        };
                                        if actual_key == *lookup_key {
                                            declared += 1;
                                            selected += 1;
                                            selected_declarations.push(format!(
                                                "{}::{}",
                                                parent.type_name(),
                                                field.field().name
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }

                    let exception = MAJOR_SPECIFIC_ENTRIES.iter().find(
                        |(exception_key, exception_handler, _, _)| {
                            entry_identity(exception_key, entry) == identity
                                && handler_identity(entry) == *exception_handler
                        },
                    );
                    if let Some((_, _, expected_major, signature_marker)) = exception {
                        seen_exception_identities.insert(identity.clone());
                        let should_exist = metadata.major == *expected_major;
                        let signature_matches = signature_marker.is_none_or(|marker| {
                            selected_declarations
                                .iter()
                                .any(|declaration| declaration.contains(marker))
                        });
                        let is_present = selected != 0 && signature_matches;
                        if should_exist && !is_present {
                            failures.push(format!(
                                "key/selector failure on .NET {}: {identity} is named as present but no declared candidate passes its filter and signature marker {:?} (declared={declared}, selected={selected}, candidates={selected_declarations:?}, rejected={rejected_declarations:?})",
                                metadata.major.name(), signature_marker
                            ));
                        } else if !should_exist && is_present {
                            failures.push(format!(
                                "unexpected key presence on .NET {}: {identity} is named as absent but matched {:?}",
                                metadata.major.name(), selected_declarations
                            ));
                        }
                        if should_exist && missing_handler {
                            failures.push(format!(
                                "handler failure on .NET {}: {identity} resolves to Missing",
                                metadata.major.name()
                            ));
                        }
                    } else {
                        if selected == 0 {
                            failures.push(format!(
                                "{} failure on .NET {}: {identity} (declared={declared}, selected={selected}, rejected={rejected_declarations:?})",
                                if declared == 0 { "key" } else { "selector" },
                                metadata.major.name()
                            ));
                        }
                        if missing_handler {
                            failures.push(format!(
                                "handler failure on .NET {}: {identity} resolves to Missing",
                                metadata.major.name()
                            ));
                        }
                    }
                    major_results.push(format!(
                        ".NET {} declared={declared} selected={selected} handler_missing={missing_handler}",
                        metadata.major.name()
                    ));
                }
                report.push_str(&format!(" | {}", major_results.join(" | ")));
                inventory.push(report);
            }
        }

        if seen_entries.len() != INTRINSIC_ENTRIES.len() {
            failures.push(format!(
                "key/range failure: generated ranges cover {} of {} intrinsic candidates",
                seen_entries.len(),
                INTRINSIC_ENTRIES.len()
            ));
        }
        for (index, occurrences) in range_occurrences.iter().enumerate() {
            if *occurrences != 1 {
                failures.push(format!(
                    "key/range failure: intrinsic candidate {index} occurs in {occurrences} generated ranges"
                ));
            }
        }
        for (key, handler, _, _) in MAJOR_SPECIFIC_ENTRIES {
            let identity = format!("{key} [{handler}]");
            if !seen_exception_identities.contains(&identity) {
                failures.push(format!(
                    "stale major-specific registration identity: {identity}"
                ));
            }
        }

        inventory.sort();
        failures.sort();
        assert!(
            failures.is_empty(),
            "generated intrinsic registration failures:\n{}\n\nfull sorted key/entry inventory:\n{}",
            failures.join("\n"),
            inventory.join("\n")
        );
        for metadata in &metadata_sets {
            println!(
                "registration_keys_resolve: .NET {} metadata {}: {} registrations checked",
                metadata.major.name(),
                metadata.directory.display(),
                INTRINSIC_ENTRIES.len()
            );
        }
    }

    #[test]
    #[cfg(not(miri))]
    fn support_internal_calls_have_handlers() {
        use dotnet_types::{TypeDescription, generics::GenericLookup};

        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap();
        let registry = IntrinsicRegistry::initialize();
        let support = loader
            .get_assembly(dotnet_assemblies::SUPPORT_ASSEMBLY)
            .expect("embedded support assembly metadata");
        let mut inventory = Vec::new();
        let mut missing = Vec::new();

        for (type_index, _) in support.definition().enumerate_type_definitions() {
            let parent = TypeDescription::new(support.clone(), type_index);
            for method_index in declared_method_indices(&parent) {
                let method = MethodDescription::new(
                    parent.clone(),
                    GenericLookup::default(),
                    support.clone(),
                    method_index,
                );
                if !method.method().internal_call {
                    continue;
                }

                let handler = classify_intrinsic(&method, &loader, Some(&registry))
                    .map(|metadata| metadata.handler);
                let entry = format!(
                    "{}::{} {:?} => {:?}",
                    parent.type_name(),
                    method.method().name,
                    method.signature(),
                    handler,
                );
                inventory.push(entry.clone());
                if !handler.is_some_and(|handler| handler != MethodIntrinsicId::Missing) {
                    missing.push(entry);
                }
            }
        }

        inventory.sort();
        missing.sort();
        assert!(
            missing.is_empty(),
            "support InternalCalls must classify to executable handlers; missing entries:\n{}\n\nfull sorted support InternalCall inventory:\n{}",
            missing.join("\n"),
            inventory.join("\n")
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
