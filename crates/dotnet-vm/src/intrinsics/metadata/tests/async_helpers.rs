//! `DotnetRs.AsyncHelpers` replaces CoreLib's `AsyncHelpers`, whose bodies are CoreCLR's
//! continuation protocol. `locate_method` redirects only the members the replacement defines, so a
//! framework that calls a member it lacks would run CoreLib's body and fail at run time.
use super::{Major, boundary_metadata_sets, declared_method_indices, outermost_type_name};
use crate::{
    intrinsics::runtime_async::RESTORE_EXECUTION_CONTEXT,
    stack::runtime_async::{
        EXECUTION_CONTEXT_FIELD, FLOW_SUPPRESSED_FIELD, SYNCHRONIZATION_CONTEXT_FIELD,
    },
};
use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
use dotnetdll::prelude::{
    BaseType, Instruction, MemberType, MethodSource, MethodType, ParameterType, ResolvedDebug,
    TypeSource,
};
use std::collections::BTreeSet;

const ASYNC_HELPERS: &str = "System.Runtime.CompilerServices.AsyncHelpers";

/// CoreLib's types that implement CoreCLR's continuation protocol, by outermost type. Only
/// `AsyncHelpers` bodies create them, and `reachable_natives_are_known` fails if one of their
/// native methods becomes reachable.
const CONTINUATION_PROTOCOL: [&str; 3] = [
    ASYNC_HELPERS,
    "System.Runtime.CompilerServices.Continuation",
    "System.Runtime.CompilerServices.RuntimeAsyncTaskContinuation",
];

/// The method an instruction names, for every instruction that names one.
fn named_method(instruction: &Instruction) -> Option<&MethodSource> {
    use dotnetdll::prelude::Instruction::*;
    match instruction {
        Call { param0, .. }
        | CallReadonly(param0)
        | CallVirtual { param0, .. }
        | CallVirtualTail(param0)
        | CallVirtualReadonly(param0)
        | CallConstrained(_, param0)
        | CallConstrainedTail(_, param0)
        | CallVirtualConstrained(_, param0)
        | CallVirtualConstrainedTail(_, param0)
        | LoadMethodPointer(param0)
        | LoadVirtualMethodPointer { param0, .. }
        | LoadTokenMethod(param0)
        | Jump(param0) => Some(param0),
        _ => None,
    }
}

#[test]
fn async_helpers_members_the_frameworks_call_are_replaced() {
    for set in boundary_metadata_sets() {
        let support = *set.resolutions.last().unwrap();
        let mut assemblies = std::fs::read_dir(&set.directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "dll"))
            .collect::<Vec<_>>();
        assemblies.sort();

        let mut replaced = BTreeSet::new();
        let mut missing = BTreeSet::new();
        for path in assemblies {
            // The directory also holds DLLs with no managed metadata.
            let Ok(resolution) = set.loader.load_resolution_from_file(&path) else {
                continue;
            };
            let definition = resolution.definition();
            let defines = definition
                .enumerate_type_definitions()
                .any(|(_, ty)| ty.type_name() == ASYNC_HELPERS);
            let references = definition
                .type_references
                .iter()
                .any(|ty| ty.type_name() == ASYNC_HELPERS);
            if !defines && !references {
                continue;
            }
            for (index, _) in definition.enumerate_type_definitions() {
                let ty = TypeDescription::new(resolution, index);
                // CoreCLR's continuation protocol calls itself, and none of it runs.
                if CONTINUATION_PROTOCOL.contains(&outermost_type_name(&ty).as_str()) {
                    continue;
                }
                for member in declared_method_indices(&ty) {
                    let method = MethodDescription::new(ty, GenericLookup::default(), member);
                    let Some(body) = method.body() else { continue };
                    for source in body.instructions.iter().filter_map(named_method) {
                        let user = match source {
                            MethodSource::User(user) => *user,
                            MethodSource::Generic(generic) => generic.base,
                        };
                        let shown = user.show(definition);
                        // Members of the nested types are shown after `AsyncHelpers/`.
                        if !shown.contains(&format!("{ASYNC_HELPERS}.")) {
                            continue;
                        }
                        let target = set.loader.locate_method(
                            resolution,
                            user,
                            &GenericLookup::default(),
                            None,
                        );
                        match target {
                            Ok(target) if target.resolution() == support => {
                                replaced.insert(shown);
                            }
                            _ => {
                                missing.insert(format!(
                                    "{shown}, called by {}",
                                    method.method().show(definition)
                                ));
                            }
                        }
                    }
                }
            }
        }

        println!(
            ".NET {}: {} AsyncHelpers members called and replaced",
            set.major.name(),
            replaced.len()
        );
        for member in &replaced {
            println!("  {member}");
        }
        // .NET 11's libraries are compiled as runtime-async, so finding no call there means
        // this test no longer recognises one.
        assert!(
            set.major != Major::Net11 || !replaced.is_empty(),
            "found no call to an AsyncHelpers member in .NET 11"
        );
        assert!(
            missing.is_empty(),
            ".NET {} calls AsyncHelpers members that DotnetRs.AsyncHelpers does not define:\n{}",
            set.major.name(),
            missing.into_iter().collect::<Vec<_>>().join("\n")
        );
    }
}

/// A directly called runtime-async body gives its caller's contexts back by reading two fields of
/// `Thread` and one of `ExecutionContext` and calling `ExecutionContext.RestoreInternal`, all of
/// them private to CoreLib.
#[test]
fn context_members_exist_in_every_corelib() {
    for set in boundary_metadata_sets() {
        let major = set.major.name();
        let context = set
            .loader
            .corlib_type("System.Threading.ExecutionContext")
            .unwrap();
        let synchronization = set
            .loader
            .corlib_type("System.Threading.SynchronizationContext")
            .unwrap();
        let thread = set.loader.corlib_type("System.Threading.Thread").unwrap();
        for (name, ty) in [
            (EXECUTION_CONTEXT_FIELD, context),
            (SYNCHRONIZATION_CONTEXT_FIELD, synchronization),
        ] {
            let field = thread
                .definition()
                .fields
                .iter()
                .find(|field| field.name == name)
                .unwrap_or_else(|| panic!(".NET {major}: Thread has no field {name}"));
            let MemberType::Base(base) = &field.return_type else {
                panic!(".NET {major}: {name} has a generic type");
            };
            let BaseType::Type {
                source: TypeSource::User(user),
                ..
            } = &**base
            else {
                panic!(".NET {major}: {name} is not of a class type");
            };
            assert_eq!(
                set.loader.locate_type(thread.resolution, *user).unwrap(),
                ty,
                ".NET {major}: {name}"
            );
            assert!(!field.static_member, ".NET {major}: {name} is static");
        }

        let suppressed = context
            .definition()
            .fields
            .iter()
            .find(|field| field.name == FLOW_SUPPRESSED_FIELD)
            .unwrap_or_else(|| panic!(".NET {major}: no field {FLOW_SUPPRESSED_FIELD}"));
        assert!(
            matches!(&suppressed.return_type, MemberType::Base(base)
                if matches!(**base, BaseType::Boolean)),
            ".NET {major}: {FLOW_SUPPRESSED_FIELD} is not a bool"
        );

        let (type_name, method_name) = RESTORE_EXECUTION_CONTEXT;
        let restore = set
            .loader
            .corlib_type(type_name)
            .unwrap()
            .definition()
            .methods
            .iter()
            .filter(|method| method.name == method_name)
            .collect::<Vec<_>>();
        let [restore] = restore.as_slice() else {
            panic!(
                ".NET {major}: {} methods named {method_name}",
                restore.len()
            );
        };
        assert!(!restore.signature.instance, ".NET {major}");
        assert!(restore.signature.return_type.1.is_none(), ".NET {major}");
        let [parameter] = restore.signature.parameters.as_slice() else {
            panic!(".NET {major}: {method_name} does not take one argument");
        };
        let ParameterType::Value(MethodType::Base(base)) = &parameter.1 else {
            panic!(".NET {major}: {method_name} does not take an object");
        };
        assert!(
            matches!(&**base, BaseType::Type { source: TypeSource::User(user), .. }
                if set.loader.locate_type(context.resolution, *user).unwrap() == context),
            ".NET {major}: {method_name} does not take an ExecutionContext"
        );
    }
}
