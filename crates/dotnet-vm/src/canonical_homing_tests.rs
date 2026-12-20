//! Canonical allocation service: owner-arena homing and shutdown.

use super::*;
use dotnet_assemblies::AssemblyLoader;
use dotnet_vm_ops::effects::{CanonicalKey, NativeInitWait};
use std::time::{Duration, Instant};

fn shared() -> Arc<SharedGlobalState> {
    Arc::new(SharedGlobalState::new(Arc::new(
        AssemblyLoader::new_bare("canonical_homing".to_string()).unwrap(),
    )))
}

struct ShutdownOnDrop(Arc<SharedGlobalState>);

impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        self.0.shutdown_workers();
    }
}

fn literal(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_for_registration(wait: &impl NativeInitWait) {
    let endpoint = Arc::new(crate::wake::WakeEndpoint::new());
    let notify_endpoint = endpoint.clone();
    let _registration = wait.subscribe(Arc::new(move || notify_endpoint.notify()));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let observed = endpoint.observe();
        if wait.ready() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for registration"
        );
        endpoint.wait(observed, Some(deadline));
    }
}

/// Every requester misses in its own arena, yet the object is allocated in the service arena.
#[test]
fn canonical_homing_owner_arena() {
    let state = shared();
    let _shutdown = ShutdownOnDrop(state.clone());
    let main = Executor::new(state.clone());
    main.start_finalizer_thread();

    let owner = state
        .canonical
        .owner()
        .expect("service opened before start returns");
    assert_ne!(
        owner, main.thread_id,
        "service owner is the finalizer arena"
    );
    assert!(state.canonical.is_active());

    // The empty string is installed before admission, in the owner's arena.
    let empty = *state
        .interned_strings
        .get(&[][..])
        .expect("empty installed at startup");
    assert_eq!(empty.owner_id(), owner);

    // A request from a non-owner is served by the owner: the arena is not the requester's.
    let key = CanonicalKey::String(literal("canonical-homing literal"));
    let wait = state.canonical.request(&key).expect("admitted");
    wait_for_registration(&wait);
    let homed = *state
        .interned_strings
        .get(literal("canonical-homing literal").as_slice())
        .expect("published before completion");
    assert_eq!(homed.owner_id(), owner);
    assert_ne!(homed.owner_id(), main.thread_id);

    // Simultaneous misses share one object.
    let a = state
        .canonical
        .request(&CanonicalKey::String(literal("shared")))
        .unwrap();
    let b = state
        .canonical
        .request(&CanonicalKey::String(literal("shared")))
        .unwrap();
    wait_until("shared request", || a.ready() && b.ready());
    assert_eq!(
        state
            .interned_strings
            .get(literal("shared").as_slice())
            .unwrap()
            .owner_id(),
        owner
    );
}

#[test]
fn canonical_startup_wait_participates_in_collection() {
    use std::{sync::mpsc, thread};

    let state = shared();
    let mut collector = Executor::new(state.clone());
    let (parked_tx, parked_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let waiting_state = state.clone();
    let waiter = thread::spawn(move || {
        let executor = Executor::new(waiting_state.clone());
        crate::wake::WAKE_WAIT_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let _ = parked_tx.send(());
            }));
        });
        executor.wait_for_canonical_startup();
        done_tx.send(()).unwrap();
        waiting_state.canonical.is_settled() && !waiting_state.is_abort_requested()
    });
    let watchdog = Duration::from_secs(10);
    parked_rx.recv_timeout(watchdog).unwrap();
    let abort = state.abort_signal();
    let watchdog = thread::spawn(move || {
        if done_rx.recv_timeout(watchdog).is_err() {
            abort.request_abort();
        }
    });
    collector.perform_full_gc().unwrap();
    state.canonical.open(collector.thread_id);
    assert!(waiter.join().unwrap(), "startup must survive the GC stop");
    watchdog.join().unwrap();
    state.canonical.close();
}

/// A bounded owner batch must leave the scheduler runnable while requests remain queued.
#[test]
fn canonical_owner_keeps_backlog_runnable_across_batches() {
    let state = shared();
    let mut owner = Executor::new(state.clone());
    owner.open_canonical_service().unwrap();
    let interests: Vec<_> = (0..65)
        .map(|index| {
            state
                .canonical
                .request(&CanonicalKey::String(literal(&format!("batch-{index}"))))
                .expect("canonical request admitted")
        })
        .collect();

    assert!(owner.service_canonical().unwrap());
    assert!(state.canonical.has_work());
    assert!(!owner.service_canonical().unwrap());
    assert!(!state.canonical.has_work());
    assert!(interests.iter().all(NativeInitWait::ready));
    state.canonical.close();
}

/// Assembly wrappers and their reverse metadata mapping are published by the owner.
#[test]
fn canonical_homing_assembly_owner_and_race() {
    use dotnetdll::prelude::{Assembly, Module, Resolution, TypeDefinition, UserType};

    let loader = AssemblyLoader::new_bare("canonical_homing".to_string()).unwrap();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut object = TypeDefinition::new(None, "Object");
    object.namespace = Some("System".into());
    let object = core.push_type_definition(object);
    for name in ["ValueType", "Enum", "Array", "String"] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some("System".into());
        ty.extends = Some(UserType::Definition(object).into());
        core.push_type_definition(ty);
    }
    let mut assembly = TypeDefinition::new(None, "RuntimeAssembly");
    assembly.namespace = Some("System.Reflection".into());
    assembly.extends = Some(UserType::Definition(object).into());
    core.push_type_definition(assembly);
    let resolution = loader.register_owned_assembly(core);
    let state = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let _shutdown = ShutdownOnDrop(state.clone());
    let main = Executor::new(state.clone());
    main.start_finalizer_thread();
    let owner = state.canonical.owner().expect("service owner");
    let key = CanonicalKey::Assembly(resolution.clone());
    let a = state.canonical.request(&key).expect("first request");
    let b = state.canonical.request(&key).expect("second request");
    wait_until("assembly requests", || a.ready() && b.ready());
    let object = *state
        .reflection_registry
        .runtime_assembly_objects
        .get(&resolution)
        .expect("assembly published");
    assert_eq!(object.owner_id(), owner);
    assert_ne!(object.owner_id(), main.thread_id);
    assert_eq!(
        *state
            .reflection_registry
            .runtime_assembly_resolutions
            .get(&object)
            .expect("reverse mapping published"),
        resolution
    );
}

/// A failed materialization wakes the requester without publishing a partial object.
#[test]
fn canonical_homing_assembly_failure() {
    let state = shared();
    let _shutdown = ShutdownOnDrop(state.clone());
    let main = Executor::new(state.clone());
    main.start_finalizer_thread();
    let resolution = dotnet_types::resolution::ResolutionS::NULL;
    let key = CanonicalKey::Assembly(resolution.clone());
    let first = state.canonical.request(&key).expect("request admitted");
    wait_until("failed assembly request", || first.ready());
    assert!(
        !state
            .reflection_registry
            .runtime_assembly_objects
            .contains_key(&resolution)
    );
    assert!(matches!(
        state.canonical.request(&key),
        Err(crate::threading::canonical::CanonicalError::Materialization(_))
    ));
}

/// Shutdown closes admission and releases anything that was still waiting.
#[test]
fn canonical_homing_shutdown_closes_admission() {
    let state = shared();
    let main = Executor::new(state.clone());
    main.start_finalizer_thread();
    assert!(state.canonical.is_active());
    state.shutdown_workers();
    assert!(
        !state.canonical.is_active(),
        "closed with the finalizer owner"
    );
    assert!(
        state
            .canonical
            .request(&CanonicalKey::String(literal("late")))
            .is_err()
    );
    // Without an active service a miss falls back to local allocation instead of waiting.
    assert!(!state.canonical.must_queue(main.thread_id));
}

/// Each reflection key is materialized in the service arena and visible to all requesters.
#[test]
fn canonical_homing_token_objects_owner_and_race() {
    run_token_homing(false, false, false);
}

#[test]
fn canonical_homing_token_materialization_failure() {
    run_token_homing(true, false, false);
}

#[test]
fn canonical_homing_token_shutdown() {
    run_token_homing(false, true, false);
}

#[test]
fn canonical_homing_array_collection() {
    run_token_homing(false, false, true);
}

fn run_token_homing(fail: bool, close: bool, array: bool) {
    use crate::stack::BasePointer;
    use dotnet_types::{
        TypeDescription,
        generics::GenericLookup,
        members::{FieldDescription, MethodDescription},
        runtime::RuntimeType,
    };
    use dotnetdll::prelude::*;

    let loader = AssemblyLoader::new_bare("canonical_homing".to_string()).unwrap();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut object = TypeDefinition::new(None, "Object");
    object.namespace = Some("System".into());
    let object = core.push_type_definition(object);
    let mut system_type = None;
    for (namespace, name) in [
        ("System", "ValueType"),
        ("System", "Enum"),
        ("System", "Array"),
        ("System", "String"),
        ("System", "Type"),
        ("System.Reflection", "MethodInfo"),
        ("System.Reflection", "ConstructorInfo"),
        ("System.Reflection", "FieldInfo"),
    ] {
        if fail && name == "Type" {
            continue;
        }
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some(namespace.into());
        ty.extends = Some(UserType::Definition(object).into());
        let index = core.push_type_definition(ty);
        if name == "Type" {
            system_type = Some(index);
        }
    }
    if let Some(system_type) = system_type {
        let mut type_info = TypeDefinition::new(None, "TypeInfo");
        type_info.namespace = Some("System.Reflection".into());
        type_info.extends = Some(UserType::Definition(system_type).into());
        core.push_type_definition(type_info);
    }
    let subject = core.push_type_definition(TypeDefinition::new(None, "Subject"));
    core[subject].extends = Some(UserType::Definition(object).into());
    let member = core.push_method(
        subject,
        Method::new(
            Accessibility::Public,
            crate::test_utils::parameterless_i32_signature(),
            "Test",
            None,
        ),
    );
    let field_index = core.push_field(
        subject,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(BaseType::Int32)),
        ),
    );
    let race = core.push_type_definition(TypeDefinition::new(None, "RaceSubject"));
    core[race].extends = Some(UserType::Definition(object).into());
    let runner = core.push_type_definition(TypeDefinition::new(None, "Runner"));
    core[runner].extends = Some(UserType::Definition(object).into());
    let body = make_test_method!(max_stack: 1, instructions: vec![
        Instruction::LoadTokenType(MethodType::Base(Box::new(BaseType::Type { source: TypeSource::User(UserType::Definition(subject)), value_kind: None }))),
        Instruction::Pop,
        Instruction::LoadTokenMethod(MethodSource::User(UserMethod::Definition(member))),
        Instruction::Pop,
        Instruction::LoadTokenField(FieldSource::Definition(field_index)),
        Instruction::Pop,
        Instruction::LoadConstantInt32(42),
        Instruction::Return,
    ]);
    core.push_method(
        runner,
        Method::new(
            Accessibility::Public,
            crate::test_utils::parameterless_i32_signature(),
            "Run",
            Some(body),
        ),
    );
    let mut mscorlib = core.clone();
    mscorlib.assembly = Some(Assembly::new("mscorlib"));
    loader.register_owned_assembly(mscorlib);
    let mut system_runtime = core.clone();
    system_runtime.assembly = Some(Assembly::new("System.Runtime"));
    loader.register_owned_assembly(system_runtime);
    let res = loader.register_owned_assembly(core);
    let ty = TypeDescription::new(res.clone(), subject);
    let race_type = RuntimeType::Type(TypeDescription::new(res.clone(), race));
    let run_method = MethodDescription::new(
        TypeDescription::new(res.clone(), runner),
        GenericLookup::default(),
        res.clone(),
        MethodMemberIndex::Method(0),
    );
    let lookup = GenericLookup::default();
    let method = MethodDescription::new(
        ty.clone(),
        lookup.clone(),
        res.clone(),
        MethodMemberIndex::Method(0),
    );
    let field = FieldDescription::new(ty.clone(), res, 0);
    let runtime_type = RuntimeType::Type(ty);
    let state = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let _shutdown = ShutdownOnDrop(state.clone());
    let info = state
        .caches
        .get_method_info(run_method, &GenericLookup::default(), state.clone())
        .unwrap();
    let mut main = Executor::new(state.clone());
    main.with_arena(|arena| {
        arena.mutate_root(|_, engine| {
            let frames = &mut engine.stack.execution.frame_stack;
            let segment = frames.segment_id();
            frames.install_frame(
                BasePointer::default(),
                info,
                Default::default(),
                Default::default(),
                Some(dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment)),
            );
        })
    })
    .unwrap();
    use crate::stack::native_effects::CLOSE_CANONICAL_BEFORE_TOKEN_PROBE;
    CLOSE_CANONICAL_BEFORE_TOKEN_PROBE.with(|flag| flag.set(close));
    use crate::stack::native_effects::CANONICAL_TOKEN_ARRAY;
    CANONICAL_TOKEN_ARRAY.with(|flag| flag.set(array));
    if array {
        state
            .collect_between_canonical_lookups
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let result = main.run_entrypoint();
    if array {
        assert!(
            !state
                .collect_between_canonical_lookups
                .swap(false, std::sync::atomic::Ordering::Relaxed),
            "canonical array collection was not reached: {result:?}"
        );
    }
    if close {
        assert!(!CLOSE_CANONICAL_BEFORE_TOKEN_PROBE.with(|flag| flag.replace(false)));
        assert!(
            format!("{result:?}").contains("shut down"),
            "unexpected result: {result:?}"
        );
        assert!(
            !state
                .reflection_registry
                .runtime_type_objects
                .contains_key(&runtime_type)
        );
        return;
    }
    if fail {
        assert!(
            !matches!(result, ExecutorResult::Exited(42)),
            "unexpected token success"
        );
        assert!(
            !state
                .reflection_registry
                .runtime_type_objects
                .contains_key(&runtime_type)
        );
        assert!(
            matches!(
                state.canonical.request(&CanonicalKey::Type(runtime_type)),
                Err(crate::threading::canonical::CanonicalError::Materialization(_))
            ),
            "unexpected token result: {result:?}"
        );
        return;
    }
    assert!(matches!(result, ExecutorResult::Exited(42)));
    let owner = state.canonical.owner().unwrap();
    for key in [
        CanonicalKey::Type(runtime_type.clone()),
        CanonicalKey::Method(method.clone(), lookup.clone()),
        CanonicalKey::Field(field.clone(), lookup.clone()),
    ] {
        let object = match &key {
            CanonicalKey::Type(ty) => *state
                .reflection_registry
                .runtime_type_objects
                .get(ty)
                .expect("type instruction published"),
            CanonicalKey::Method(method, lookup) => *state
                .reflection_registry
                .runtime_method_objects
                .get(&(method.clone(), lookup.clone()))
                .expect("method instruction published"),
            CanonicalKey::Field(field, lookup) => *state
                .reflection_registry
                .runtime_field_objects
                .get(&(field.clone(), lookup.clone()))
                .expect("field instruction published"),
            _ => unreachable!(),
        };
        assert_eq!(object.owner_id(), owner);
        assert_ne!(object.owner_id(), main.thread_id);
    }
    let key = CanonicalKey::Type(race_type.clone());
    let a = state.canonical.request(&key).unwrap();
    let b = state.canonical.request(&key).unwrap();
    wait_until("reflection requests", || a.ready() && b.ready());
    let object = *state
        .reflection_registry
        .runtime_type_objects
        .get(&race_type)
        .expect("race type published");
    assert_eq!(object.owner_id(), owner);
    assert_ne!(object.owner_id(), main.thread_id);
}

/// A failed runtime type request wakes its waiters without publishing a candidate.
#[test]
fn canonical_homing_runtime_type_failure() {
    use dotnet_types::runtime::RuntimeType;

    let state = shared();
    let _shutdown = ShutdownOnDrop(state.clone());
    let main = Executor::new(state.clone());
    main.start_finalizer_thread();
    let key = CanonicalKey::Type(RuntimeType::Void);
    let wait = state.canonical.request(&key).expect("request admitted");
    wait_until("failed type request", || wait.ready());
    assert!(
        !state
            .reflection_registry
            .runtime_type_objects
            .contains_key(&RuntimeType::Void)
    );
    assert!(matches!(
        state.canonical.request(&key),
        Err(crate::threading::canonical::CanonicalError::Materialization(_))
    ));
}

/// Missing wrapper ancestry is a materialization error rather than an owner-thread panic.
#[test]
fn canonical_homing_runtime_type_missing_ancestor() {
    use dotnet_types::runtime::RuntimeType;
    use dotnetdll::prelude::{Assembly, Module, Resolution, TypeDefinition};

    let loader = AssemblyLoader::new_bare("canonical_failure".to_string()).unwrap();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut object = TypeDefinition::new(None, "Object");
    object.namespace = Some("System".into());
    core.push_type_definition(object);
    loader.register_owned_assembly(core);
    let state = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let _shutdown = ShutdownOnDrop(state.clone());
    let main = Executor::new(state.clone());
    main.start_finalizer_thread();
    let key = CanonicalKey::Type(RuntimeType::Void);
    let wait = state.canonical.request(&key).expect("request admitted");
    wait_until("failed type ancestry", || wait.ready());
    assert!(
        !state
            .reflection_registry
            .runtime_type_objects
            .contains_key(&RuntimeType::Void)
    );
    assert!(matches!(
        state.canonical.request(&key),
        Err(crate::threading::canonical::CanonicalError::Materialization(_))
    ));
}

/// A field type requested by workers is published in the service arena.
#[test]
fn canonical_homing_field_type_accessor_owner() {
    use dotnet_types::{
        TypeDescription, generics::GenericLookup, members::MethodDescription, runtime::RuntimeType,
    };
    use dotnetdll::prelude::{EntryPoint, MethodMemberIndex};
    use std::{path::Path, process::Command};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dotnet-cli");
    let output =
        std::env::temp_dir().join(format!("dotnet-canonical-field-{}", std::process::id()));
    std::fs::create_dir_all(&output).unwrap();
    let source = root.join("tests/fixtures/threading/canonical_field_access_mt_42.cs");
    let build = Command::new("dotnet")
        .arg("build")
        .arg(root.join("tests/SingleFile.csproj"))
        .arg(format!("-p:TestFile={}", source.display()))
        .arg(format!(
            "-p:BaseIntermediateOutputPath={}/",
            output.join("obj").display()
        ))
        .args(["-v:q", "--nologo", "-o"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "fixture build failed: {}",
        String::from_utf8_lossy(&build.stdout)
    );
    let loader = AssemblyLoader::new(
        dotnet_assemblies::find_dotnet_app_path()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    let res = loader
        .load_resolution_from_file(output.join("SingleFile.dll"))
        .unwrap();
    let EntryPoint::Method(entry) = res.entry_point.expect("entrypoint") else {
        panic!("method entrypoint expected")
    };
    let ty = TypeDescription::new(res.clone(), entry.parent_type());
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[entry]))
        .unwrap();
    let method = MethodDescription::new(
        ty,
        GenericLookup::default(),
        res,
        MethodMemberIndex::Method(index),
    );
    let state = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let _shutdown = ShutdownOnDrop(state.clone());
    let mut executor = Executor::new(state.clone());
    executor.entrypoint(method).unwrap();
    assert!(matches!(
        executor.run_entrypoint(),
        ExecutorResult::Exited(42)
    ));
    executor.wait_for_foreground_workers();
    let owner = state.canonical.owner().expect("service owner");
    let entry = state
        .reflection_registry
        .runtime_type_objects
        .iter()
        .find(
            |entry| matches!(entry.key(), RuntimeType::Type(ty) if ty.type_name() == "FieldValue"),
        )
        .expect("field type published");
    assert_eq!(entry.value().owner_id(), owner);
    assert_ne!(entry.value().owner_id(), executor.thread_id);
    drop(entry);
    let declaring = state
        .reflection_registry
        .runtime_type_objects
        .iter()
        .find(|entry| {
            matches!(entry.key(), RuntimeType::Generic(ty, args)
                if ty.type_name() == "GenericOwner`1" && args.as_slice() == [RuntimeType::Int32])
        })
        .expect("declaring type published");
    assert_eq!(declaring.value().owner_id(), owner);
    assert_ne!(declaring.value().owner_id(), executor.thread_id);
    std::fs::remove_dir_all(output).unwrap();
}

fn compile_threading_fixture(
    name: &str,
) -> (
    AssemblyLoader,
    dotnet_types::members::MethodDescription,
    std::path::PathBuf,
) {
    use dotnetdll::prelude::EntryPoint;
    use std::{path::Path, process::Command};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dotnet-cli");
    let output = std::env::temp_dir().join(format!(
        "dotnet-canonical-{}-{}",
        std::process::id(),
        name.trim_end_matches(".cs")
    ));
    std::fs::create_dir_all(&output).unwrap();
    let source = root.join("tests/fixtures/threading").join(name);
    let build = Command::new("dotnet")
        .arg("build")
        .arg(root.join("tests/SingleFile.csproj"))
        .arg(format!("-p:TestFile={}", source.display()))
        .arg(format!(
            "-p:BaseIntermediateOutputPath={}/",
            output.join("obj").display()
        ))
        .args(["-v:q", "--nologo", "-o"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "fixture build failed: {}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let loader = AssemblyLoader::new(
        dotnet_assemblies::find_dotnet_app_path()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned(),
    )
    .unwrap();
    let resolution = loader
        .load_resolution_from_file(output.join("SingleFile.dll"))
        .unwrap();
    let EntryPoint::Method(entry) = resolution.entry_point.expect("fixture entrypoint") else {
        panic!("method entrypoint expected")
    };
    let parent = dotnet_types::TypeDescription::new(resolution.clone(), entry.parent_type());
    let index = parent
        .definition()
        .methods
        .iter()
        .position(|candidate| std::ptr::eq(candidate, &resolution.definition()[entry]))
        .unwrap();
    let method = dotnet_types::members::MethodDescription::new(
        parent,
        dotnet_types::generics::GenericLookup::default(),
        resolution,
        dotnetdll::prelude::MethodMemberIndex::Method(index),
    );
    (loader, method, output)
}

/// Reflection producers, including nested property construction, hydrate one coherent set of
/// forward/reverse registries whose newly materialized objects all belong to the service arena.
#[test]
fn canonical_homing_reflection_owner_and_reverse_caches() {
    let (loader, entry, output) = compile_threading_fixture("canonical_reflection_mt_42.cs");
    let state = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let _shutdown = ShutdownOnDrop(state.clone());
    let mut main = Executor::new(state.clone());
    main.entrypoint(entry).unwrap();
    use std::sync::atomic::Ordering;
    state
        .collect_between_canonical_lookups
        .store(true, Ordering::Relaxed);
    let result = main.run_entrypoint();
    assert!(
        matches!(result, ExecutorResult::Exited(42)),
        "fixture result: {result:?}"
    );
    assert!(
        !state
            .collect_between_canonical_lookups
            .swap(false, Ordering::Relaxed),
        "fixture did not collect between canonical lookups"
    );
    main.wait_for_foreground_workers();
    let owner = state.canonical.owner().expect("service owner");

    for object in state.reflection_registry.runtime_type_objects.iter() {
        assert_eq!(
            object.value().owner_id(),
            owner,
            "runtime type {:?}",
            object.key()
        );
        let index = *state
            .reflection_registry
            .runtime_types
            .get(object.key())
            .expect("forward type index")
            .value();
        assert_eq!(
            state
                .reflection_registry
                .runtime_types_rev
                .get(&index)
                .expect("reverse type index")
                .value(),
            object.key()
        );
    }
    for object in state.reflection_registry.runtime_method_objects.iter() {
        assert_eq!(
            object.value().owner_id(),
            owner,
            "runtime method {:?}",
            object.key()
        );
        let index = *state
            .reflection_registry
            .runtime_methods
            .get(object.key())
            .expect("forward method index")
            .value();
        assert_eq!(
            state
                .reflection_registry
                .runtime_methods_rev
                .get(&index)
                .expect("reverse method index")
                .value(),
            object.key()
        );
    }
    for object in state.reflection_registry.runtime_field_objects.iter() {
        assert_eq!(
            object.value().owner_id(),
            owner,
            "runtime field {:?}",
            object.key()
        );
        let index = *state
            .reflection_registry
            .runtime_fields
            .get(object.key())
            .expect("forward field index")
            .value();
        assert_eq!(
            state
                .reflection_registry
                .runtime_fields_rev
                .get(&index)
                .expect("reverse field index")
                .value(),
            object.key()
        );
    }
    for object in state
        .reflection_registry
        .runtime_accessor_member_objects
        .iter()
    {
        assert_eq!(
            object.value().owner_id(),
            owner,
            "runtime property {:?}",
            object.key()
        );
    }
    for object in state.reflection_registry.runtime_assembly_objects.iter() {
        assert_eq!(
            object.value().owner_id(),
            owner,
            "runtime assembly {:?}",
            object.key()
        );
        assert_eq!(
            state
                .reflection_registry
                .runtime_assembly_resolutions
                .get(object.value())
                .expect("reverse assembly resolution")
                .value(),
            object.key()
        );
    }
    drop(main);
    std::fs::remove_dir_all(output).unwrap();
}

/// The main-thread Join race and a guest finalizer parked joining the requesting worker both
/// continue servicing owned reflection requests while their execution frame is parked.
#[test]
fn canonical_homing_finalizer_wait_and_join_race() {
    let (loader, entry, output) = compile_threading_fixture("canonical_join_race_mt_42.cs");
    let state = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let _shutdown = ShutdownOnDrop(state.clone());
    let mut main = Executor::new(state.clone());
    main.entrypoint(entry).unwrap();
    assert!(matches!(main.run_entrypoint(), ExecutorResult::Exited(42)));
    main.wait_for_foreground_workers();
    let owner = state.canonical.owner().expect("service owner");
    for entry in state
        .reflection_registry
        .runtime_accessor_member_objects
        .iter()
    {
        assert_eq!(
            entry.value().owner_id(),
            owner,
            "runtime property {:?} not homed to service",
            entry.key()
        );
    }
    for entry in state.reflection_registry.runtime_method_objects.iter() {
        assert_eq!(
            entry.value().owner_id(),
            owner,
            "runtime method {:?} not homed to service",
            entry.key()
        );
    }
    drop(main);
    std::fs::remove_dir_all(output).unwrap();
}

/// A property whose accessor does not belong to the requested owner fails before publishing a
/// parent entry; no caller can observe a partially materialized property wrapper.
#[test]
fn canonical_homing_nested_failure() {
    use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
    use dotnet_vm_ops::effects::CanonicalKey;
    use dotnetdll::prelude::*;

    // Property materialization must not publish its parent when a nested canonical method
    // dependency is missing. This bare loader has Object but deliberately no MethodInfo wrapper.
    let loader = AssemblyLoader::new_bare("canonical_nested_failure".to_string()).unwrap();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut object = TypeDefinition::new(None, "Object");
    object.namespace = Some("System".into());
    let object = core.push_type_definition(object);
    let runner = core.push_type_definition(TypeDefinition::new(None, "Runner"));
    core[runner].extends = Some(UserType::Definition(object).into());
    let subject = core.push_type_definition(TypeDefinition::new(None, "PropertyOwner"));
    core[subject].extends = Some(UserType::Definition(object).into());
    let mut signature = crate::test_utils::parameterless_i32_signature();
    signature.instance = true;
    core.push_method(
        subject,
        Method::new(Accessibility::Public, signature, "get_Value", None),
    );
    let body = make_test_method!(max_stack: 1, instructions: vec![
        Instruction::LoadConstantInt32(42),
        Instruction::Return,
    ]);
    core.push_method(
        runner,
        Method::new(
            Accessibility::Public,
            crate::test_utils::parameterless_i32_signature(),
            "Run",
            Some(body),
        ),
    );
    let mut mscorlib = core.clone();
    mscorlib.assembly = Some(Assembly::new("mscorlib"));
    loader.register_owned_assembly(mscorlib);
    let mut system_runtime = core.clone();
    system_runtime.assembly = Some(Assembly::new("System.Runtime"));
    loader.register_owned_assembly(system_runtime);
    let resolution = loader.register_owned_assembly(core);
    let owner = TypeDescription::new(resolution.clone(), subject);
    let accessor = MethodDescription::new(
        owner,
        GenericLookup::default(),
        resolution,
        MethodMemberIndex::Method(0),
    );
    let entry = MethodDescription::new(
        TypeDescription::new(accessor.resolution().clone(), runner),
        GenericLookup::default(),
        accessor.resolution().clone(),
        MethodMemberIndex::Method(0),
    );
    let state = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let _shutdown = ShutdownOnDrop(state.clone());
    let mut main = Executor::new(state.clone());
    main.entrypoint(entry).unwrap();
    assert!(matches!(main.run_entrypoint(), ExecutorResult::Exited(42)));
    main.wait_for_foreground_workers();

    let key = CanonicalKey::AccessorMember(accessor.clone(), GenericLookup::default());
    let wait = state
        .canonical
        .request(&key)
        .expect("nested request admitted");
    wait_for_registration(&wait);
    assert!(matches!(
        state.canonical.request(&key),
        Err(crate::threading::canonical::CanonicalError::Materialization(_))
    ));
    assert!(
        !state
            .reflection_registry
            .runtime_accessor_member_objects
            .contains_key(&(accessor.clone(), GenericLookup::default())),
        "a failing nested method must not publish the parent property"
    );
}

/// A finalizer thread that panics before opening the service must not strand the thread that
/// started it: the service closes, the panic becomes the VM's fatal error, and startup returns.
#[test]
fn finalizer_startup_panic_closes_the_service() {
    let state = shared();
    let _shutdown = ShutdownOnDrop(state.clone());
    state.panic_finalizer_startup.store(true, Ordering::Release);

    // Start on a helper thread so a regression fails this test instead of hanging it.
    let (started, returned) = std::sync::mpsc::channel();
    let starter = state.clone();
    std::thread::spawn(move || {
        let main = Executor::new(starter);
        main.start_finalizer_thread();
        started.send(()).expect("the test is waiting");
    });
    returned
        .recv_timeout(Duration::from_secs(20))
        .expect("start_finalizer_thread returns after the finalizer thread panics");

    // Startup may observe the published abort before the panic handler closes admission.
    wait_until("canonical service close after finalizer panic", || {
        state.canonical.is_settled()
    });
    assert!(state.canonical.is_settled(), "the service is closed");
    assert!(!state.canonical.is_active());
    assert!(state.is_abort_requested());
    let error = state
        .fatal_worker_error()
        .expect("the panic is the fatal error");
    assert!(
        error
            .to_string()
            .contains("the finalizer thread panicked: injected finalizer startup panic"),
        "unexpected error: {error}"
    );
}
