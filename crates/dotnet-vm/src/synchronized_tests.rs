use crate::sync::SyncBlockOps;
use crate::{
    Executor, StepResult,
    stack::ops::{ExceptionOps, VmCallOps},
    state::SharedGlobalState,
    test_utils::{parameterless_i32_signature, test_gc_handle},
};
use dotnet_assemblies::AssemblyLoader;
use dotnet_intrinsics_threading::MonitorHost;
use dotnet_types::{
    TypeDescription, WellKnown,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, ObjectRef},
    string::CLRString,
};
use dotnet_vm_data::{ProtectedSection, SynchronizedEntryState};
use dotnetdll::{prelude::*, resolved::signature::ReturnType};

fn synchronized_executor(
    foreign_owner: Option<dotnet_utils::ArenaId>,
) -> (Executor, crate::sync::Arc<crate::sync::SyncBlock>) {
    let loader = AssemblyLoader::new_bare("synchronized_entry_test".to_owned()).unwrap();
    let (mut resolution, _, type_index) =
        make_test_assembly!("SynchronizedEntry.dll", "SynchronizedEntry", "Target");
    let mut signature = parameterless_i32_signature();
    signature.instance = true;
    signature.return_type = ReturnType(vec![], None);
    let mut definition = Method::new(
        Accessibility::Public,
        signature,
        "Run",
        Some(make_test_method!(
            max_stack: 0,
            instructions: vec![Instruction::NoOperation, Instruction::NoOperation, Instruction::Return]
        )),
    );
    definition.synchronized = true;
    let method_index = resolution[type_index].methods.len();
    resolution.push_method(type_index, definition);
    let resolution = loader.register_owned_assembly(resolution);
    let target = TypeDescription::new(resolution.clone(), type_index);
    let method = MethodDescription::new(
        target,
        GenericLookup::default(),
        resolution,
        MethodMemberIndex::Method(method_index),
    );
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = crate::sync::Arc::new(SharedGlobalState::new(crate::sync::Arc::new(loader)));
    let info = shared
        .caches
        .get_method_info(method, &GenericLookup::default(), shared.clone())
        .unwrap();
    let mut executor = Executor::new(shared);
    let block = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live root throughout setup.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let object = ObjectRef::new(
                    gc,
                    HeapStorage::Str(CLRString::from("synchronized entry receiver")),
                );
                let mut context = engine.ves_context(gc);
                let block = context.monitor_get_or_create_sync_block_for_object(object, gc);
                if let Some(owner) = foreign_owner {
                    assert!(block.try_enter(owner));
                }
                context
                    .entrypoint_frame(
                        info,
                        GenericLookup::default(),
                        vec![StackValue::ObjectRef(object)],
                    )
                    .unwrap();
                block
            })
        })
        .unwrap();
    (executor, block)
}

fn collect(executor: &mut Executor) {
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| engine.stack.local.heap.needs_full_collect.set(true))
        })
        .unwrap();
    assert_eq!(executor.collection_check().unwrap(), (true, true));
    executor.perform_full_gc().unwrap();
}

fn step(executor: &mut Executor) -> StepResult {
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.step(gc)
            })
        })
        .unwrap()
}

#[test]
fn synchronized_entry_ownership_publication_survives_gc_and_abandonment() {
    let (mut executor, block) = synchronized_executor(None);
    assert_eq!(step(&mut executor), StepResult::Continue);
    let owner = executor.thread_id;
    let wrong_owner = dotnet_utils::ArenaId::new(987653);
    assert!(block.is_owned(owner));
    assert!(!block.exit(wrong_owner));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                let frame = engine.stack.execution.frame_stack.current_frame();
                assert_eq!(
                    frame.state.ip, 0,
                    "entry does not shift the first body instruction"
                );
                assert!(matches!(
                    frame.sync_entry,
                    SynchronizedEntryState::Entered(_)
                ));
                // Cancellation after acquisition leaves the level attached to its frame.
                engine.cleanup_native_execution();
                assert!(matches!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .sync_entry,
                    SynchronizedEntryState::Entered(_)
                ));
            })
        })
        .unwrap();
    collect(&mut executor);
    assert!(block.is_owned(owner));
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.run(gc)
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Return);
    assert!(!block.is_owned(owner));
}

#[test]
fn synchronized_entry_executor_drop_releases_only_its_frame_level() {
    let (mut executor, block) = synchronized_executor(None);
    assert_eq!(step(&mut executor), StepResult::Continue);
    let owner = executor.thread_id;
    assert!(block.is_owned(owner));
    assert!(block.try_enter(owner), "an independent recursive level");
    drop(executor);
    assert!(
        block.is_owned(owner),
        "teardown must leave the other level intact"
    );
    assert!(block.exit(owner));
    assert!(
        !block.is_owned(owner),
        "teardown must release the frame level"
    );
}

#[cfg(feature = "multithreading")]
#[test]
fn synchronized_entry_contended_acquisition_publishes_after_gc() {
    let foreign = dotnet_utils::ArenaId::new(987654);
    let (mut executor, block) = synchronized_executor(Some(foreign));
    assert_eq!(step(&mut executor), StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(matches!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .sync_entry,
                    SynchronizedEntryState::Pending(_)
                ));
            })
        })
        .unwrap();
    collect(&mut executor);
    assert!(block.exit(foreign));
    assert_eq!(step(&mut executor), StepResult::Continue);
    let owner = executor.thread_id;
    assert!(block.is_owned(owner));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let frame = engine.stack.execution.frame_stack.current_frame();
                assert_eq!(frame.state.ip, 0);
                assert!(matches!(
                    frame.sync_entry,
                    SynchronizedEntryState::Entered(_)
                ));
            })
        })
        .unwrap();
    assert_eq!(step(&mut executor), StepResult::Continue);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.run(gc)
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Return);
    assert!(!block.is_owned(owner));
}

#[cfg(feature = "multithreading")]
#[test]
fn synchronized_entry_pending_cancellation_owns_no_monitor_level() {
    let foreign = dotnet_utils::ArenaId::new(987654);
    let (mut executor, block) = synchronized_executor(Some(foreign));
    assert_eq!(step(&mut executor), StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                assert!(matches!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .sync_entry,
                    SynchronizedEntryState::Pending(_)
                ));
                engine.cleanup_native_execution();
                assert!(matches!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .sync_entry,
                    SynchronizedEntryState::NotEntered
                ));
            })
        })
        .unwrap();
    assert!(block.is_owned(foreign));
    assert!(block.exit(foreign));
    let owner = executor.thread_id;
    assert!(block.try_enter(owner));
    assert!(block.exit(owner));
}

#[test]
fn synchronized_entry_failure_skips_body_handlers() {
    let loader = AssemblyLoader::new_bare("synchronized_entry_failure_test".to_owned()).unwrap();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut core_type = TypeDefinition::new(None, "Object");
    core_type.namespace = Some("System".into());
    let object = core.push_type_definition(core_type);
    let mut exception = TypeDefinition::new(None, "Exception");
    exception.namespace = Some("System".into());
    exception.extends = Some(object.into());
    let exception = core.push_type_definition(exception);
    let mut invalid_operation = TypeDefinition::new(None, "InvalidOperationException");
    invalid_operation.namespace = Some("System".into());
    invalid_operation.extends = Some(exception.into());
    core.push_type_definition(invalid_operation);
    let mut argument = TypeDefinition::new(None, "ArgumentException");
    argument.namespace = Some("System".into());
    argument.extends = Some(exception.into());
    let argument = core.push_type_definition(argument);
    for (namespace, name, parent) in [
        ("System", "ArgumentNullException", argument),
        ("System", "ArgumentOutOfRangeException", argument),
        ("System", "NullReferenceException", exception),
        ("System", "InvalidProgramException", exception),
        (
            "System.Threading",
            "SynchronizationLockException",
            exception,
        ),
        ("System", "Enum", object),
        ("System", "ValueType", object),
        ("System", "Array", object),
        ("System", "String", object),
        ("System", "Byte", object),
    ] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some(namespace.into());
        ty.extends = Some(parent.into());
        core.push_type_definition(ty);
    }
    loader.register_owned_assembly(core.clone());
    core.assembly = Some(Assembly::new("mscorlib"));
    loader.register_owned_assembly(core);
    let (mut resolution, _, type_index) = make_test_assembly!(
        "SynchronizedEntryFailure.dll",
        "SynchronizedEntryFailure",
        "Target"
    );
    let mut definition = Method::new(
        Accessibility::Public,
        parameterless_i32_signature(),
        "Run",
        Some(make_test_method!(
            max_stack: 1,
            instructions: vec![Instruction::NoOperation, Instruction::Pop, Instruction::Return]
        )),
    );
    definition.synchronized = true;
    let method_index = resolution[type_index].methods.len();
    resolution.push_method(type_index, definition);
    let resolution = loader.register_owned_assembly(resolution);
    let target = TypeDescription::new(resolution.clone(), type_index);
    let method = MethodDescription::new(
        target,
        GenericLookup::default(),
        resolution,
        MethodMemberIndex::Method(method_index),
    );
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the single-thread configuration keeps shared state on its Executor's thread"
    )]
    let shared = crate::sync::Arc::new(SharedGlobalState::new(crate::sync::Arc::new(loader)));
    let mut info = shared
        .caches
        .get_method_info(method, &GenericLookup::default(), shared.clone())
        .unwrap();
    let exception_type = shared.loader.corlib_wkt(WellKnown::Exception).unwrap();
    info.exceptions
        .push(crate::sync::Arc::new(ProtectedSection {
            instructions: 0..1,
            handlers: vec![dotnet_vm_data::exceptions::Handler {
                instructions: 1..3,
                kind: dotnet_vm_data::exceptions::HandlerKind::Catch(ConcreteType::from(
                    exception_type,
                )),
            }],
        }));
    let mut executor = Executor::new(shared);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut context = engine.ves_context(gc);
                context
                    .entrypoint_frame(info, GenericLookup::default(), vec![])
                    .unwrap();
                context.frame_stack.current_frame_mut().sync_entry = SynchronizedEntryState::Failed;
                assert_eq!(
                    context
                        .throw_by_name_with_message("System.InvalidOperationException", "entry",),
                    StepResult::Exception
                );
            })
        })
        .unwrap();
    assert!(matches!(step(&mut executor), StepResult::MethodThrew(_)));
}
