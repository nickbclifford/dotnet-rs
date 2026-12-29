//! `DotnetRs.AsyncHelpers` replaces CoreLib's `AsyncHelpers`, whose bodies are CoreCLR's
//! continuation protocol. `locate_method` redirects only the members the replacement defines, so a
//! framework that calls a member it lacks would run CoreLib's body and fail at run time.
use super::{Major, boundary_metadata_sets, declared_method_indices, outermost_type_name};
use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
use dotnetdll::prelude::{Instruction, MethodSource, ResolvedDebug};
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
    match instruction {
        Instruction::Call { param0, .. }
        | Instruction::CallReadonly(param0)
        | Instruction::CallVirtual { param0, .. }
        | Instruction::CallVirtualTail(param0)
        | Instruction::CallVirtualReadonly(param0)
        | Instruction::CallConstrained(_, param0)
        | Instruction::CallConstrainedTail(_, param0)
        | Instruction::CallVirtualConstrained(_, param0)
        | Instruction::CallVirtualConstrainedTail(_, param0)
        | Instruction::LoadMethodPointer(param0)
        | Instruction::LoadVirtualMethodPointer { param0, .. }
        | Instruction::LoadTokenMethod(param0)
        | Instruction::Jump(param0) => Some(param0),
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
