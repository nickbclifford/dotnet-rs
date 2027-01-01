#[allow(unused_imports)]
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::integration_tests_impl::harness::TestHarness;
use dotnet_vm::state;

/// Helper function to set up a multi-arena test.
///
/// Returns the built DLL path for the given fixture.
/// Used by multi-arena tests that spawn threads to run the same program.
#[cfg(feature = "multithreading")]
pub fn setup_multi_arena_fixture(fixture_path: &str) -> PathBuf {
    let harness = TestHarness::get();
    harness.ensure_dll(Path::new(fixture_path))
}

#[test]
fn test_cache_observability() {
    let harness = TestHarness::new();
    let dll_path = harness
        .build(Path::new(
            "tests/fixtures/arithmetic/arithmetic_operations_42.cs",
        ))
        .unwrap();
    let type_cache_before = harness.loader.type_cache_size();
    let method_cache_before = harness.loader.method_cache_size();
    let exit_code = harness.run(&dll_path);
    assert_eq!(exit_code, 42, "arithmetic fixture execution failed");

    assert!(
        harness.loader.type_cache_size() > type_cache_before,
        "successful fixture execution did not populate the type cache"
    );
    assert!(
        harness.loader.method_cache_size() > method_cache_before,
        "successful fixture execution did not populate the method cache"
    );
}

#[test]
fn arithmetic_operations_fixture_contains_the_expected_il() {
    use dotnetdll::prelude::{Instruction, ReadOptions, Resolution};

    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/fixtures/arithmetic/arithmetic_operations_42.cs",
    ));
    let bytes = std::fs::read(&dll).expect("read arithmetic fixture assembly");
    let resolution = Resolution::parse(&bytes, ReadOptions::default())
        .expect("parse arithmetic fixture assembly");
    let mut seen = [false; 10];
    for instruction in resolution
        .type_definitions
        .iter()
        .flat_map(|ty| &ty.methods)
        .filter_map(|method| method.body.as_ref())
        .flat_map(|body| &body.instructions)
    {
        match instruction {
            Instruction::Divide(_) => seen[0] = true,
            Instruction::Remainder(_) => seen[1] = true,
            Instruction::ShiftLeft => seen[2] = true,
            Instruction::ShiftRight(_) => seen[3] = true,
            Instruction::And => seen[4] = true,
            Instruction::Or => seen[5] = true,
            Instruction::Xor => seen[6] = true,
            Instruction::Multiply => seen[7] = true,
            Instruction::Add => seen[8] = true,
            Instruction::Subtract => seen[9] = true,
            _ => {}
        }
    }
    for (operation, present) in [
        ("division", seen[0]),
        ("remainder", seen[1]),
        ("left shift", seen[2]),
        ("right shift", seen[3]),
        ("and", seen[4]),
        ("or", seen[5]),
        ("xor", seen[6]),
        ("multiply", seen[7]),
        ("add", seen[8]),
        ("subtract", seen[9]),
    ] {
        assert!(
            present,
            "arithmetic fixture IL has no {operation} instruction"
        );
    }
}

#[test]
fn lazy_method_body_retains_original_il_and_signature_token() {
    use dotnet_types::resolution::{MetadataArena, ResolutionS};
    use dotnetdll::{binary::cli::RVASize, prelude::MethodMemberIndex};

    let harness = TestHarness::get();
    let dll_path = harness.ensure_dll(Path::new("tests/fixtures/reflection/method_body_42.cs"));
    let resolution = harness.loader.load_resolution_from_file(&dll_path).unwrap();
    let metadata = resolution.definition();
    let (ty, definition) = metadata
        .enumerate_type_definitions()
        .find(|(_, ty)| ty.name == "BodyFixture`1")
        .unwrap();
    let bytes = std::fs::read(dll_path).unwrap();
    let dll = dotnetdll::dll::DLL::parse(&bytes).unwrap();
    let (_, _, _, _, tables) = dll.get_all_streams().unwrap();
    for name in ["Tiny", "FatWithoutLocals", "Work", "Filter", "Generic"] {
        let index = definition
            .methods
            .iter()
            .position(|method| method.name == name)
            .unwrap();
        assert!(
            definition.methods[index].body.is_none(),
            "fixture must use lazy bodies"
        );
        let member = MethodMemberIndex::Method(index);
        let row = resolution.raw_method_row(ty, member).unwrap();
        let def = &tables.tables.method_def[row];
        let first = dll
            .at_rva(&RVASize {
                rva: def.rva,
                size: 1,
            })
            .unwrap()[0];
        let (header_len, length, token) = if first & 3 == 2 {
            (1, u32::from(first >> 2), 0)
        } else {
            let header = dll
                .at_rva(&RVASize {
                    rva: def.rva,
                    size: 12,
                })
                .unwrap();
            (
                u32::from(header[1] >> 4) * 4,
                u32::from_le_bytes(header[4..8].try_into().unwrap()),
                u32::from_le_bytes(header[8..12].try_into().unwrap()),
            )
        };
        let expected = dll
            .at_rva(&RVASize {
                rva: def.rva + header_len,
                size: length,
            })
            .unwrap();
        let original = resolution
            .raw_method_body(ty, member)
            .unwrap()
            .unwrap()
            .unwrap();
        let repeated = resolution
            .raw_method_body(ty, member)
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&original, &repeated));
        assert_eq!(original.il, expected);
        assert_eq!(original.local_signature_token, token);
        if name == "Tiny" {
            assert_eq!(header_len, 1);
            assert_eq!(token, 0);
        }
        if name == "FatWithoutLocals" {
            assert!(header_len >= 12);
            assert_eq!(token, 0);
            assert_eq!(original.clauses.len(), 1);
        }
        if name == "Work" {
            assert_ne!(token, 0);
            assert_eq!(original.clauses.len(), 2);
        }
        let empty_arena = Arc::new(MetadataArena::new());
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. `empty_arena` and the loader that owns
        // `resolution` both outlive this use of the handle.
        let no_source = unsafe { ResolutionS::new(resolution.as_raw(), &empty_arena) };
        assert!(no_source.raw_method_body(ty, member).is_none());
    }
    let (interface, definition) = metadata
        .enumerate_type_definitions()
        .find(|(_, ty)| ty.name == "IBody")
        .unwrap();
    let index = definition
        .methods
        .iter()
        .position(|method| method.name == "Missing")
        .unwrap();
    assert!(
        resolution
            .raw_method_body(interface, MethodMemberIndex::Method(index))
            .unwrap()
            .unwrap()
            .is_none()
    );
}

#[test]
fn lazy_property_signatures_match_eager_metadata() {
    use dotnetdll::prelude::{ReadOptions, Resolution};

    let harness = TestHarness::get();
    let path = harness.ensure_dll(Path::new("tests/fixtures/reflection/method_body_42.cs"));
    let lazy = harness.loader.load_resolution_from_file(&path).unwrap();
    let bytes = std::fs::read(path).unwrap();
    let eager = Resolution::parse(&bytes, ReadOptions::default()).unwrap();
    let find_type = |res: &Resolution<'_>| {
        res.enumerate_type_definitions()
            .find(|(_, ty)| ty.name == "BodyFixture`1")
            .unwrap()
            .0
    };
    let lazy_type = find_type(lazy.definition());
    let eager_type = find_type(&eager);
    assert!(harness.loader.read_options().lazy_property_signatures);
    for name in ["Number", "Static", "Item"] {
        let (lazy_index, _) = lazy
            .enumerate_properties(lazy_type)
            .find(|(_, property)| property.name == name)
            .unwrap();
        let (eager_index, _) = eager
            .enumerate_properties(eager_type)
            .find(|(_, property)| property.name == name)
            .unwrap();
        assert_eq!(
            lazy.property_signature(lazy_index).unwrap(),
            eager.property_signature(eager_index).unwrap()
        );
    }
}

#[test]
fn delegate_dispatch_classification_is_cached_by_resolved_method() {
    let harness = TestHarness::get();
    let dll_path = harness.ensure_dll(Path::new(
        "tests/fixtures/delegates/delegate_multicast_buffer_reuse_42.cs",
    ));
    let resolution = harness
        .loader
        .load_resolution_from_file(&dll_path)
        .expect("delegate fixture must load");
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the no-MT integration test keeps shared state on its sole executor"
    )]
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));

    let result = harness.run_with_shared(resolution, Arc::clone(&shared));
    assert_eq!(
        result.exit_code, 42,
        "delegate fixture failed: {:?}",
        result.stderr
    );

    let cache = shared.get_cache_stats().delegate_dispatch;
    assert!(
        cache.misses > 0,
        "delegate dispatch cache was never populated"
    );
    assert!(cache.hits > 0, "repeated delegate invokes missed the cache");
}

#[cfg(feature = "multithreading")]
#[test]
fn dynamic_method_reflection_keeps_large_method_indexes() {
    use dotnet_utils::sync::Ordering;

    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/fixtures/reflection/dynamic_method_gc_42.cs",
    ));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    shared
        .reflection_registry
        .next_method_index
        .store(u16::MAX as usize + 1, Ordering::Relaxed);

    let result = harness.run_with_shared(resolution, shared);
    assert_eq!(result.exit_code, 42, "fixture failed: {:?}", result.stderr);
}

#[test]
fn static_constrained_dispatch_caches_only_exact_metadata() {
    let harness = TestHarness::get();
    let dll_path = harness.ensure_dll(Path::new(
        "tests/fixtures/interfaces/static_constrained_generic_default_42.cs",
    ));
    let resolution = harness
        .loader
        .load_resolution_from_file(&dll_path)
        .expect("static constrained fixture must load");
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the no-MT integration test keeps shared state on its sole executor"
    )]
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));

    let result = harness.run_with_shared(resolution, Arc::clone(&shared));
    assert_eq!(
        result.exit_code, 42,
        "static constrained fixture failed: {:?}",
        result.stderr
    );

    let cache = shared.get_cache_stats().static_constrained;
    let cache_enabled =
        std::env::var("DOTNET_STATIC_CONSTRAINED_CACHE").map_or(true, |value| value != "0");
    if cache_enabled {
        assert!(
            cache.misses > 0,
            "static constrained cache was never populated"
        );
        assert!(
            cache.hits > 0,
            "repeated static constrained calls missed the cache"
        );
    } else {
        assert_eq!(cache.hits, 0, "disabled cache recorded a hit");
        assert_eq!(cache.misses, 0, "disabled cache recorded a miss");
    }
}

#[cfg(feature = "validation-all")]
#[test]
fn vmt_dispatch_shadow_matches_uncached_fixtures() {
    if std::env::var_os("DOTNET_VMT_DISPATCH_SHADOW").as_deref() != Some(std::ffi::OsStr::new("1"))
    {
        return;
    }
    let harness = TestHarness::get();
    let initial_checks = dotnet_vm::resolver::vmt_dispatch_shadow_checks();
    for fixture in [
        "tests/fixtures/interfaces/vmt_dispatch_shadow_42.cs",
        "tests/fixtures/interfaces/facade_dispatch_shadow_42.cs",
        "tests/fixtures/interfaces/variance_42.cs",
        "tests/fixtures/interfaces/variance_contravariant_42.cs",
        "tests/fixtures/interfaces/callvirt_generic_resolved_42.cs",
        "tests/fixtures/interfaces/method_impl_generics_42.cs",
        "tests/fixtures/interfaces/dim_covariant_wrapper_42.cs",
        "tests/fixtures/interfaces/dim_interface_override_hierarchy_42.cs",
        "tests/fixtures/structs/constrained_callvirt_42.cs",
        "tests/fixtures/generics/constrained_context_42.cs",
        "tests/fixtures/delegates/delegate_virtual_42.cs",
        "tests/fixtures/delegates/delegate_multicast_42.cs",
        "tests/fixtures/delegates/open_instance_delegate_42.cs",
        "tests/fixtures/reflection/dynamic_method_constrained_tail_42.cs",
        "tests/fixtures/interfaces/static_constrained_generic_default_42.cs",
    ] {
        let dll = harness.ensure_dll(Path::new(fixture));
        let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
        if fixture.ends_with("facade_dispatch_shadow_42.cs") {
            use dotnetdll::prelude::{ResolutionScope, TypeImplementation};
            let metadata = resolution.definition();
            let interface = metadata
                .type_references
                .iter()
                .find(|reference| {
                    reference.name == "IEnumerable`1"
                        && reference.namespace.as_deref() == Some("System.Collections.Generic")
                })
                .expect("fixture must reference the framework IEnumerable interface");
            let ResolutionScope::Assembly(assembly) = interface.scope else {
                panic!("framework interface must be an assembly reference");
            };
            assert_eq!(metadata[assembly].name, "System.Runtime");
            let facade_path = dotnet_assemblies::find_dotnet_app_path()
                .unwrap()
                .join("System.Runtime.dll");
            let facade = harness
                .loader
                .load_resolution_from_file(facade_path)
                .unwrap();
            assert!(facade.definition().exported_types.iter().any(|exported| {
                exported.name == "IEnumerable`1"
                    && exported.namespace.as_deref() == Some("System.Collections.Generic")
                    && matches!(
                        exported.implementation,
                        TypeImplementation::TypeForwarder(target)
                            if facade.definition()[target].name == "System.Private.CoreLib"
                    )
            }));
        }
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT test uses shared state only on its executor"
        )]
        let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
        let before = dotnet_vm::resolver::vmt_dispatch_shadow_checks();
        let result = harness.run_with_shared(resolution, shared);
        assert_eq!(
            result.exit_code, 42,
            "{fixture} failed: {:?}",
            result.stderr
        );
        if fixture.ends_with("vmt_dispatch_shadow_42.cs")
            || fixture.ends_with("facade_dispatch_shadow_42.cs")
        {
            assert!(
                dotnet_vm::resolver::vmt_dispatch_shadow_checks() > before,
                "repeated-call fixture did not exercise a cached VMT dispatch comparison"
            );
        }
    }
    assert!(
        dotnet_vm::resolver::vmt_dispatch_shadow_checks() > initial_checks,
        "fixtures did not exercise a cached VMT dispatch shadow comparison"
    );
}

#[test]
#[cfg(not(feature = "fuzzing"))]
fn hello_world() {
    let harness = TestHarness::get();
    let dll_path = harness
        .build(Path::new("tests/debug_fixtures/hello_world_0.cs"))
        .unwrap();
    let (exit_code, stdout) = harness.run_cli(&dll_path);

    assert_eq!(exit_code, 0);
    assert_eq!(stdout.trim(), "Hello, World!");
}

/// Runaway recursion ends the process the way the CLR does: one diagnostic line, the abort exit
/// status, and no managed handler run on the way out.
#[test]
#[cfg(not(feature = "fuzzing"))]
fn stack_overflow_terminates_without_running_handlers() {
    let harness = TestHarness::get();
    let dll_path = harness
        .build(Path::new("tests/debug_fixtures/stack_overflow.cs"))
        .expect("stack overflow fixture must build");
    let output = crate::integration_tests_impl::diff_harness::fixture_output(
        &mut harness.cli_command(&dll_path),
        "VM",
    );

    assert_eq!(output.status.code(), Some(134));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "before");
    // Diagnostic builds also trace collections on stderr; the overflow line is the last one.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.lines().last(), Some("Stack overflow."), "{stderr}");
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn managed_thread_lifecycle() {
    let harness = TestHarness::get();
    let dll_path = harness
        .build(Path::new(
            "tests/debug_fixtures/managed_thread_lifecycle_42.cs",
        ))
        .expect("managed Thread lifecycle fixture must build");
    let (exit_code, stdout) = harness.run_cli(&dll_path);

    assert_eq!(exit_code, 42, "managed Thread lifecycle fixture failed");
    assert!(stdout.trim().is_empty(), "unexpected stdout: {stdout:?}");
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn retired_arena_static_survives_join_and_collection() {
    let harness = TestHarness::get();
    let dll_path = harness
        .build(Path::new("tests/debug_fixtures/retired_arena_static_42.cs"))
        .expect("retired arena fixture must build");
    let result = harness.run_with_timeout(&dll_path, std::time::Duration::from_secs(60));
    assert_eq!(result.exit_code, 42, "fixture failed: {:?}", result.stderr);
    assert_eq!(result.stderr, None);
}

/// Runs a byref-like P/Invoke fixture and requires the specific pre-marshal
/// rejection, not an arbitrary VM error with the same exit code.
#[cfg(not(feature = "fuzzing"))]
fn assert_byref_like_pinvoke_rejected(fixture: &str, what: &str) {
    let harness = TestHarness::get();
    let dll_path = harness.ensure_dll(Path::new(fixture));
    let resolution = harness
        .loader
        .load_resolution_from_file(&dll_path)
        .expect("byref-like P/Invoke fixture must load");
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the no-MT integration test keeps shared state on its sole executor"
    )]
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let result = harness.run_with_shared(resolution, shared);
    assert_eq!(
        result.exit_code, 255,
        "byref-like P/Invoke {what} was not rejected: {:?}",
        result.stderr
    );
    let stderr = result.stderr.unwrap_or_default();
    assert!(
        stderr.contains(&format!("P/Invoke {what} is a byref-like value type")),
        "unexpected rejection diagnostic: {stderr}"
    );
}

/// A byref-like aggregate
/// passed by value is rejected before marshaling, in every configuration.
#[test]
#[cfg(not(feature = "fuzzing"))]
fn pinvoke_byreflike_argument_rejected() {
    assert_byref_like_pinvoke_rejected(
        "tests/fixtures/pinvoke/pinvoke_byreflike_argument_255.cs",
        "argument 0",
    );
}

/// A byref-like aggregate
/// return type is rejected before native code runs, in every configuration.
#[test]
#[cfg(not(feature = "fuzzing"))]
fn pinvoke_byreflike_return_rejected() {
    assert_byref_like_pinvoke_rejected(
        "tests/fixtures/pinvoke/pinvoke_byreflike_return_255.cs",
        "return type",
    );
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn reflection_byref_foreign_owner() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/fixtures/reflection/invoke_byref_foreign_42.cs",
    ));
    let runtime = dotnet_assemblies::find_dotnet_app_path().expect(".NET runtime");
    let mut child = Command::new(env!("CARGO_BIN_EXE_dotnet-rs"))
        .arg("-a")
        .arg(runtime)
        .arg(dll)
        .stdout(Stdio::null())
        .spawn()
        .expect("start VM");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                assert_eq!(status.code(), Some(42));
                break;
            }
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("failed to wait for VM: {error}");
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("foreign-owner fixture timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn pinvoke_last_error_isolation() {
    let harness = TestHarness::get();
    let dll_path = harness.ensure_dll(Path::new(
        "tests/fixtures/pinvoke/pinvoke_last_error_isolation_42.cs",
    ));
    let (exit_code, stdout) = harness.run_cli(&dll_path);

    assert_eq!(
        exit_code, 42,
        "P/Invoke last-error isolation fixture failed"
    );
    assert!(stdout.trim().is_empty(), "unexpected stdout: {stdout:?}");
}

multi_arena_test!(
    test_multiple_arenas_static_ref,
    "tests/fixtures/fields/static_ref_42.cs",
    3,
    42
);

multi_arena_test!(
    test_multiple_arenas_allocation_stress,
    "tests/fixtures/gc/cache_test_0.cs",
    4,
    0
);

multi_arena_test!(
    test_multiple_arenas_simple,
    "tests/fixtures/basic/basic_42.cs",
    3,
    42
);

multi_arena_test!(
    test_reflection_race_condition,
    "tests/fixtures/reflection/reflection_stress_0.cs",
    5,
    0
);

multi_arena_test!(
    test_gc_coordinator_multi_arena_tracking,
    "tests/fixtures/gc/cache_test_0.cs",
    2,
    0
);

multi_arena_test!(
    test_cross_arena_reference_tracking,
    "tests/fixtures/fields/static_ref_42.cs",
    2,
    42
);

multi_arena_test!(
    test_allocation_pressure_triggers_collection,
    "tests/fixtures/gc/cache_test_0.cs",
    2,
    0
);

multi_arena_test!(test_stw_stress, "tests/fixtures/gc/cache_test_0.cs", 6, 0);

multi_arena_test!(
    test_statics_circular_init_mt,
    "tests/fixtures/statics/circular_init_mt_42.cs",
    2,
    42
);

include!(concat!(env!("OUT_DIR"), "/tests.rs"));

#[cfg(not(feature = "multithreading"))]
#[test]
fn finalizer_wait_with_owned_monitor_reports_deadlock() {
    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/debug_fixtures/finalizer_forced_monitor_deadlock.cs",
    ));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "single-threaded executor owns the state"
    )]
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let result =
        harness.run_with_shared_timeout(resolution, shared, std::time::Duration::from_secs(10));
    assert_eq!(result.exit_code, 255, "{result:?}");
    assert!(
        result
            .stderr
            .as_deref()
            .unwrap_or_default()
            .contains("monitor entry would deadlock in single-threaded mode"),
        "{result:?}"
    );
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn finalizer_thread_observes_abort() {
    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new("tests/debug_fixtures/retired_finalizer_abort.cs"));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let signal = shared.abort_signal();
    let timer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        signal.request_abort();
    });
    let result = harness.run_with_shared_observed(resolution, shared, |shared, program, _| {
        let storage = shared
            .statics
            .get(program, &dotnet_vm::GenericLookup::default());
        let bytes = storage.storage.get_field_atomic(
            program,
            "Started",
            dotnet_utils::sync::Ordering::Acquire,
            shared.transfer_permit(),
            storage.exposed(),
        );
        assert_eq!(
            i32::from_ne_bytes(bytes.try_into().unwrap()),
            1,
            "finalizer never started"
        );
    });
    timer.join().unwrap();
    assert_eq!(
        result.exit_code, 255,
        "finalizer did not wait for abort: {result:?}"
    );
    assert!(format!("{:?}", result.stderr).contains("Aborted"));
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn harness_timeout_aborts_and_reaps_finalizer_thread() {
    use std::time::Duration;

    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new("tests/debug_fixtures/retired_finalizer_abort.cs"));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let observed = std::cell::Cell::new(false);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        harness.run_with_shared_timeout_observed(
            resolution,
            shared.clone(),
            Duration::from_secs(2),
            |shared, program, result| {
                let storage = shared
                    .statics
                    .get(program, &dotnet_vm::GenericLookup::default());
                let started = storage.storage.get_field_atomic(
                    program,
                    "Started",
                    dotnet_utils::sync::Ordering::Acquire,
                    shared.transfer_permit(),
                    storage.exposed(),
                );
                observed.set(
                    i32::from_ne_bytes(started.try_into().unwrap()) == 1
                        && result.exit_code == 255
                        && format!("{:?}", result.stderr).contains("Aborted"),
                );
            },
        );
    }));
    shared.shutdown_workers();
    assert!(result.is_err(), "harness did not report its timeout");
    assert!(observed.get(), "abort must interrupt the running finalizer");
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn shutdown_interrupts_active_finalizer() {
    use dotnet_types::{TypeDescription, members::MethodDescription};
    use dotnetdll::prelude::{EntryPoint, MethodMemberIndex};
    use std::{sync::mpsc, time::Duration};

    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/debug_fixtures/retired_finalizer_shutdown.cs",
    ));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    let EntryPoint::Method(entry) = resolution.entry_point.unwrap() else {
        panic!("expected method entry point");
    };
    let program = TypeDescription::new(resolution, entry.parent_type());
    let index = program
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &resolution.definition()[entry]))
        .unwrap();
    let method = MethodDescription::new(
        program,
        dotnet_vm::GenericLookup::default(),
        MethodMemberIndex::Method(index),
    );
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let mut executor = dotnet_vm::Executor::new(shared.clone());
    executor.entrypoint(method).unwrap();
    let result = executor.run();
    let storage = shared
        .statics
        .get(program, &dotnet_vm::GenericLookup::default());
    let started = storage.storage.get_field_atomic(
        program,
        "Started",
        dotnet_utils::sync::Ordering::Acquire,
        shared.transfer_permit(),
        storage.exposed(),
    );

    let (entered_tx, entered_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let shutdown_state = shared.clone();
    let shutdown = std::thread::spawn(move || {
        entered_tx.send(()).unwrap();
        shutdown_state.shutdown_workers();
        done_tx.send(()).unwrap();
    });
    let entered = entered_rx.recv_timeout(Duration::from_secs(30)).is_ok();
    let completed_before_abort = done_rx.recv_timeout(Duration::from_millis(200)).is_ok();
    shared.abort_signal().request_abort();
    let completed_after_abort =
        completed_before_abort || done_rx.recv_timeout(Duration::from_secs(30)).is_ok();
    shutdown.join().unwrap();
    drop(executor);
    shared.shutdown_workers();

    assert!(matches!(result, dotnet_vm::ExecutorResult::Exited(42)));
    assert_eq!(i32::from_ne_bytes(started.try_into().unwrap()), 1);
    assert!(entered && completed_before_abort && completed_after_abort);
}

#[test]
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
fn finalizer_thread_keeps_entry_arena_until_completion() {
    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/debug_fixtures/retired_finalizer_entry_owner.cs",
    ));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let result = harness.run_with_shared_observed(resolution, shared, |shared, program, _| {
        let storage = shared
            .statics
            .get(program, &dotnet_vm::GenericLookup::default());
        let bytes = storage.storage.get_field_atomic(
            program,
            "Done",
            dotnet_utils::sync::Ordering::Acquire,
            shared.transfer_permit(),
            storage.exposed(),
        );
        assert_eq!(
            i32::from_ne_bytes(bytes.try_into().unwrap()),
            1,
            "finalizer did not finish"
        );
    });
    assert_eq!(result.exit_code, 42);
}

#[cfg(all(not(feature = "multithreading"), not(feature = "fuzzing")))]
#[test]
fn async_task_delay_requires_multithreading() {
    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/fixtures/async/async_task_delay_elapsed_42.cs",
    ));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "single-threaded executor owns the state"
    )]
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let result = harness.run_with_shared(resolution, shared);

    assert_eq!(result.exit_code, 254, "{result:?}");
    let stderr = result.stderr.unwrap_or_default();
    assert!(
        stderr.contains("Managed Thread(ThreadStart) requires the multithreading feature."),
        "Task.Delay did not fail at managed timer-thread startup: {stderr}"
    );
    assert!(
        !stderr.contains("CreateEventEx") && !stderr.contains("WaitHandle_WaitOneCore"),
        "Task.Delay failed through a native event path: {stderr}"
    );
}

#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
#[test]
fn async_task_delay_elapsed_lower_bound() {
    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/fixtures/async/async_task_delay_elapsed_42.cs",
    ));
    let result = harness.run_with_timeout(&dll, std::time::Duration::from_secs(60));
    assert_eq!(result.exit_code, 42, "{result:?}");
    assert_eq!(
        result.stderr, None,
        "Task.Delay threw instead of completing"
    );
}

#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
#[test]
fn threading_timer_background_threads_do_not_hold_process_open() {
    use std::{
        process::Stdio,
        time::{Duration, Instant},
    };

    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/fixtures/threading/threading_timer_idle_background_exit_42.cs",
    ));
    let mut command = harness.cli_command(&dll);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start dotnet-rs timer lifecycle fixture");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if child
            .try_wait()
            .expect("failed to poll timer fixture")
            .is_some()
        {
            let output = child
                .wait_with_output()
                .expect("failed to collect timer fixture output");
            assert_eq!(
                output.status.code(),
                Some(42),
                "timer fixture did not exit after its background timer and pool became idle: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.stdout.is_empty());
            return;
        }
        if Instant::now() >= deadline {
            child.kill().expect("failed to stop stuck timer fixture");
            let output = child
                .wait_with_output()
                .expect("failed to collect stuck timer fixture output");
            panic!(
                "timer/pool background workers held the process open: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(feature = "multithreading"))]
#[test]
fn async_queued_task_result_reports_single_threaded_deadlock() {
    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/fixtures/async/async_pool_run_result_42.cs",
    ));
    let resolution = harness.loader.load_resolution_from_file(&dll).unwrap();
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "single-threaded executor owns the state"
    )]
    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&harness.loader)));
    let result = harness.run_with_shared(resolution, shared);
    assert_eq!(result.exit_code, 255, "{result:?}");
    assert!(
        result
            .stderr
            .as_deref()
            .unwrap_or_default()
            .contains("Monitor.Wait would deadlock in single-threaded mode"),
        "{result:?}"
    );
}

#[cfg(not(feature = "fuzzing"))]
#[test]
fn malformed_evaluation_stack_pop_reports_underflow() {
    use dotnetdll::prelude::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    let harness = TestHarness::get();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("dotnet-rs-stack-il-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for invalid in [false, true] {
        let name = if invalid {
            "empty_stack"
        } else {
            "valid_stack"
        };
        let mut resolution = Resolution::new(Module::new(format!("{name}.dll")));
        resolution.assembly = Some(Assembly::new(name));
        let core = resolution.push_assembly_reference(ExternalAssemblyReference::new("mscorlib"));
        let object = resolution.push_type_reference(ExternalTypeReference::new(
            Some("System".into()),
            "Object",
            ResolutionScope::Assembly(core),
        ));
        let program = resolution.push_type_definition(TypeDefinition::new(None, "Program"));
        resolution[program].set_extends(object);
        let mut instructions = Vec::new();
        if invalid {
            instructions.push(Instruction::Pop);
        }
        instructions.extend([Instruction::LoadConstantInt32(42), Instruction::Return]);
        let main = resolution.push_method(
            program,
            Method::new(
                Accessibility::Public,
                ManagedMethod::static_member(
                    ReturnType::value(MethodType::Base(Box::new(BaseType::Int32))),
                    vec![],
                ),
                "Main",
                Some(body::Method::with_locals(vec![], instructions)),
            ),
        );
        resolution.set_entry_point(main);
        let bytes = resolution
            .write(WriteOptions {
                is_32_bit: false,
                is_executable: true,
            })
            .unwrap();
        let dll = dir.join(format!("{name}.dll"));
        fs::write(&dll, bytes).unwrap();
        let mut command = harness.cli_command(&dll);
        command
            .env_remove("DOTNET_RS_TRACE")
            .env_remove("DOTNET_RS_TRACE_LEVEL")
            .env_remove("RUST_LOG");
        let output =
            crate::integration_tests_impl::diff_harness::fixture_output(&mut command, name);
        if invalid {
            assert_eq!(output.status.code(), Some(1));
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("Stack underflow"),
                "unexpected error: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        } else {
            assert_eq!(
                output.status.code(),
                Some(42),
                "control failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
