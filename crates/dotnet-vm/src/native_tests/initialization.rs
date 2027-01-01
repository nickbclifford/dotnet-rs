use super::exception_boundaries::{boundary_handle, boundary_throw_inner};
use super::*;

fn native_ensure_initialized_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let target = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        fx.ensure_initialized(target.parent, GenericLookup::default())
            .await?;
        let mut vm = fx.vm().await?;
        let mut chars = Vec::new();
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn native_initializer_claim_executes_and_publishes_success() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "SuccessSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let frame = engine.stack.execution.frame_stack.current_frame();
                assert!(frame.state.info_handle.is_cctor);
                assert!(frame.return_destination.is_some());
                assert!(matches!(
                    engine
                        .stack
                        .shared
                        .statics
                        .get_init_state(subject, &GenericLookup::default()),
                    crate::statics::InitState::Initializing(_)
                ));
            })
        })
        .unwrap();
    for _ in 0..16 {
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap()
        {
            break;
        }
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert_eq!(engine.stack.execution.evaluation_stack.stack.len(), 1);
            })
        })
        .unwrap();
    assert_eq!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Initialized
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_initializer_preserves_registered_cctor_intercept() {
    let (mut executor, _) = boundary_executor(false);
    let mut assembly = Resolution::new(Module::new("EnvironmentProbe.dll"));
    assembly.assembly = Some(Assembly::new("EnvironmentProbe"));
    let ty =
        assembly.push_type_definition(TypeDefinition::new(Some("System".into()), "Environment"));
    let mut signature = parameterless_i32_signature();
    signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        signature,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    assembly.push_method(ty, cctor);
    let assembly = executor.shared.loader.register_owned_assembly(assembly);
    let subject = TypeDescription::new(assembly, ty);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = subject.static_initializer());

    let first = start_initializer_test(&mut executor);
    assert!(matches!(
        first,
        StepResult::NativeSuspended(_) | StepResult::Yield
    ));
    for _ in 0..16 {
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap()
        {
            break;
        }
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
    }
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Initialized
    );
}

pub(super) fn initializer_test_subject(executor: &Executor, name: &str) -> TypeDescription {
    let mut assembly = Resolution::new(Module::new(format!("{name}.dll")));
    assembly.assembly = Some(Assembly::new(name.to_string()));
    let index = assembly.push_type_definition(TypeDefinition::new(None, name.to_string()));
    let mut signature = parameterless_i32_signature();
    signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        signature,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    assembly.push_method(index, cctor);
    let assembly = executor.shared.loader.register_owned_assembly(assembly);
    let ty = TypeDescription::new(assembly, index);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = ty.static_initializer());
    ty
}

pub(super) fn start_initializer_test(executor: &mut Executor) -> StepResult {
    start_initializer_test_with(executor, native_ensure_initialized_body)
}

fn start_initializer_test_with(
    executor: &mut Executor,
    entry: fn(dotnet_vm_ops::effects::VmEffects) -> dotnet_vm_ops::effects::NativeFuture,
) -> StepResult {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let method = substring_method(executor, true);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    entry,
                )
            })
        })
        .unwrap()
}

#[test]
fn static_store_operand_survives_initializer_and_collection() {
    static_store_operand_collection(true);
}

#[test]
fn static_store_operand_released_after_abandonment() {
    static_store_operand_collection(false);
}

fn static_store_operand_collection(complete: bool) {
    use crate::stack::ops::{StaticFieldAction, StaticFieldKind};
    use dotnet_types::members::FieldDescription;
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let mut assembly = Resolution::new(Module::new("StaticStore.dll"));
    assembly.assembly = Some(Assembly::new("StaticStore"));
    let index = assembly.push_type_definition(TypeDefinition::new(None, "Subject"));
    assembly.push_field(
        index,
        Field::static_member(
            Accessibility::Public,
            "Prefix",
            MemberType::Base(Box::new(BaseType::UInt8)),
        ),
    );
    assembly.push_field(
        index,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(BaseType::Object)),
        ),
    );
    let mut signature = parameterless_i32_signature();
    signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        signature,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    assembly.push_method(index, cctor);
    let assembly = executor.shared.loader.register_owned_assembly(assembly);
    let subject = TypeDescription::new(assembly, index);
    let field = FieldDescription::new(subject, 1);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the arena root throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let object = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("retained")));
                engine
                    .stack
                    .shared
                    .gc_handles
                    .alloc(object, GCHandleType::Weak);
                engine.stack.local.heap.needs_full_collect.set(true);
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(object));
                ctx.start_static_field_effect(StaticFieldAction {
                    field,
                    generics: GenericLookup::default(),
                    kind: StaticFieldKind::Store { volatile: false },
                })
            })
        })
        .unwrap();
    assert_eq!(
        result,
        StepResult::Yield,
        "GC blocks the first access grant"
    );
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                let work = execution.call_state.native.last().unwrap();
                assert!(matches!(work.operands.as_slice(), [StackValue::ObjectRef(object)] if object.0.is_some()));
                assert!(work.outputs.is_empty());
                assert!(execution.evaluation_stack.stack.is_empty());
                assert_eq!(execution.frame_stack.current_frame().state.ip, work.caller_ip);
            })
        })
        .unwrap();
    let result = resume(&mut executor);
    assert!(
        matches!(
            result,
            StepResult::FramePushed | StepResult::NativeSuspended(_) | StepResult::Continue
        ),
        "{result:?}"
    );
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(
                    // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_some()
                );
                let storage = engine
                    .stack
                    .shared
                    .statics
                    .get(field.parent, &GenericLookup::default());
                let layout = storage.layout();
                let value_layout = layout.get_field(field.parent, "Value").unwrap();
                let (base, _) = storage.storage.observe_data_block();
                assert_eq!(value_layout.position.as_usize(), 8);
                assert_eq!(base.addr() % 8, 0);
                let work = engine.stack.execution.call_state.native.last().unwrap();
                assert!(
                    work.operands.is_empty(),
                    "store operand transferred to future root"
                );
                assert!(work.outputs.is_empty());
                assert_eq!(work.caller_ip, 0);
            })
        })
        .unwrap();
    if !complete {
        executor
            .with_arena(|arena| {
                arena.mutate_root(|_, engine| {
                    engine.cleanup_native_execution();
                })
            })
            .unwrap();
        collect(&mut executor);
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let statics = &engine.stack.shared.statics;
                    assert_eq!(
                        statics.get_init_state(field.parent, &GenericLookup::default()),
                        crate::statics::InitState::Failed
                    );
                    let storage = statics.get(field.parent, &GenericLookup::default());
                    assert!(
                        storage
                            .storage
                            .with_data(|bytes| bytes.iter().all(|byte| *byte == 0)),
                        "abandonment must not publish the store"
                    );
                    assert!(
                        // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                        unsafe { engine.stack.shared.gc_handles.get(0) }
                            .unwrap()
                            .0
                            .0
                            .is_none()
                    );
                })
            })
            .unwrap();
        return;
    }
    for _ in 0..16 {
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap()
        {
            break;
        }
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    1
                );
                assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
            })
        })
        .unwrap();
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — engine is the live mutation root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                // SAFETY: F1.GcHandleRooted — witness is used only in this mutation.
                let witness = unsafe { engine.stack.shared.gc_handles.get(0) }.unwrap().0;
                let reflected = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("reflected")));
                engine
                    .stack
                    .shared
                    .gc_handles
                    .alloc(reflected, GCHandleType::Weak);
                assert!(
                    // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_some()
                );
                let mut ctx = engine.ves_context(gc);
                assert_eq!(
                    ctx.start_static_field_effect(StaticFieldAction {
                        field,
                        generics: GenericLookup::default(),
                        kind: StaticFieldKind::Load { volatile: false },
                    }),
                    StepResult::Continue
                );
                assert!(matches!(ctx.pop(), StackValue::ObjectRef(value) if value == witness));

                dotnet_intrinsics_reflection::ReflectionStaticFieldHost::reflection_static_write(
                    &ctx,
                    &field,
                    &GenericLookup::default(),
                    Some(StackValue::ObjectRef(reflected)),
                )
                .expect("reflection static reference write");
            })
        })
        .unwrap();
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — engine is the live mutation root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                // SAFETY: F1.GcHandleRooted — the weak witness is read only in this mutation.
                let reflected = unsafe { engine.stack.shared.gc_handles.get(1) }
                    .expect("reflected weak witness")
                    .0;
                assert!(reflected.0.is_some(), "the reflected static slot is traced");
                let mut ctx = engine.ves_context(gc);
                let reflected_read =
                    dotnet_intrinsics_reflection::ReflectionStaticFieldHost::reflection_static_read(
                        &ctx,
                        &field,
                        &GenericLookup::default(),
                    )
                    .expect("reflection static reference read");
                assert!(
                    matches!(reflected_read, StackValue::ObjectRef(value) if value == reflected)
                );
                assert_eq!(
                    ctx.start_static_field_effect(StaticFieldAction {
                        field,
                        generics: GenericLookup::default(),
                        kind: StaticFieldKind::Load { volatile: false },
                    }),
                    StepResult::Continue
                );
                assert!(matches!(ctx.pop(), StackValue::ObjectRef(value) if value == reflected));
            })
        })
        .unwrap();
}

#[test]
fn static_reference_field_round_trip_and_trace() {
    static_store_operand_collection(true);
}

/// Byte storage isolates the real typed backend for all three cold leaf shapes
/// from reference-field atomic transport.
#[test]
fn cold_static_field_operations_complete_on_typed_backend() {
    use crate::stack::ops::StaticFieldKind;
    for kind in [
        StaticFieldKind::Load { volatile: true },
        StaticFieldKind::Store { volatile: true },
        StaticFieldKind::Address,
    ] {
        cold_static_field_operation(kind, None, false);
    }
    // A pointer slot can observe signed, out-of-bounds static displacements
    // without dereferencing them. A cold store must not reject that value.
    cold_static_field_operation(StaticFieldKind::Store { volatile: false }, None, true);
}

#[test]
fn cold_static_store_unrootable_operand_fails_after_initializer() {
    cold_static_field_operation(
        crate::stack::ops::StaticFieldKind::Store { volatile: false },
        Some(ColdStoreFailure::Host),
        false,
    );
}

#[test]
fn cold_static_store_raises_access_violation_after_initializer() {
    cold_static_field_operation(
        crate::stack::ops::StaticFieldKind::Store { volatile: false },
        Some(ColdStoreFailure::AccessViolation),
        false,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColdStoreFailure {
    Host,
    AccessViolation,
}

fn cold_static_field_operation(
    kind: crate::stack::ops::StaticFieldKind,
    failure: Option<ColdStoreFailure>,
    store_displaced_static_pointer: bool,
) {
    use crate::stack::ops::{
        RawMemoryOps, StaticFieldAction, StaticFieldKind, ThreadOps, VmResolutionOps,
    };
    use dotnet_types::members::FieldDescription;
    use dotnet_value::pointer::ManagedPtr;
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let pointer_field =
        store_displaced_static_pointer || failure == Some(ColdStoreFailure::AccessViolation);
    let mut assembly = Resolution::new(Module::new("ColdStatic.dll"));
    assembly.assembly = Some(Assembly::new("ColdStatic"));
    let index = assembly.push_type_definition(TypeDefinition::new(None, "Subject"));
    assembly.push_field(
        index,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(if pointer_field {
                BaseType::ValuePointer(vec![], None)
            } else {
                BaseType::UInt8
            })),
        ),
    );
    let mut signature = parameterless_i32_signature();
    signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        signature,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    assembly.push_method(index, cctor);
    let source_index = assembly.push_type_definition(TypeDefinition::new(None, "Source"));
    assembly.push_field(
        source_index,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(BaseType::UInt8)),
        ),
    );
    let assembly = executor.shared.loader.register_owned_assembly(assembly);
    let source = TypeDescription::new(assembly, source_index);
    let subject = TypeDescription::new(assembly, index);
    let field = FieldDescription::new(subject, 0);
    let mut expected_pointer = 0usize;
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — engine is the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                if matches!(kind, StaticFieldKind::Store { .. }) {
                    ctx.push(match failure {
                        Some(ColdStoreFailure::Host) => StackValue::UninitializedTypedRef,
                        Some(ColdStoreFailure::AccessViolation) => StackValue::NativeFloat(0.0),
                        None if store_displaced_static_pointer => {
                            let generics = GenericLookup::default();
                            let resolution = ctx
                                .current_context()
                                .for_type_with_generics(source, &generics);
                            let statics = &ctx.shared.statics;
                            assert!(matches!(
                                statics.init(source, &resolution, ctx.thread_id()),
                                Ok(crate::statics::StaticInitResult::Initialized)
                            ));
                            let (base, _) =
                                statics.get(source, &generics).storage.observe_data_block();
                            let pointer = ManagedPtr::new_static(
                                std::ptr::NonNull::new(base.cast_mut()),
                                TypeDescription::NULL,
                                source,
                                generics,
                                false,
                                crate::ByteOffset::new(0),
                            )
                            .checked_offset(-1)
                            .unwrap();
                            expected_pointer = pointer.observe_address().unwrap().as_ptr().addr();
                            StackValue::ManagedPtr(pointer.into())
                        }
                        None => StackValue::Int32(42),
                    });
                }
                ctx.start_static_field_effect(StaticFieldAction {
                    field,
                    generics: GenericLookup::default(),
                    kind: kind.clone(),
                })
            })
        })
        .unwrap();
    assert!(
        matches!(
            result,
            StepResult::NativeSuspended(_) | StepResult::FramePushed
        ),
        "{result:?}"
    );
    let mut observed = None;
    for _ in 0..16 {
        let result = resume(&mut executor);
        observed = match result {
            StepResult::Error(_) => Some(ColdStoreFailure::Host),
            StepResult::MethodThrew(exception) => {
                assert_eq!(exception.type_name, "System.AccessViolationException");
                Some(ColdStoreFailure::AccessViolation)
            }
            _ => None,
        };
        if observed.is_some() {
            break;
        }
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap()
        {
            break;
        }
    }
    assert_eq!(observed, failure);
    executor.with_arena(|arena| arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — engine is the live arena root.
            let gc = unsafe { test_gc_handle(gc, engine) };
            let mut ctx = engine.ves_context(gc);
            assert!(ctx.call_state.native.is_empty());
            if failure == Some(ColdStoreFailure::AccessViolation) {
                assert!(ctx.frame_stack.is_empty(), "the unhandled leaf exception unwinds the entry");
            } else {
                assert_eq!(ctx.frame_stack.current_frame().state.ip, usize::from(failure.is_none()));
            }
            assert_eq!(ctx.shared.statics.get_init_state(subject, &GenericLookup::default()), crate::statics::InitState::Initialized);
            match kind {
                StaticFieldKind::Load { .. } => assert!(matches!(ctx.pop(), StackValue::Int32(0))),
                StaticFieldKind::Store { .. } => {
                    let storage = ctx.shared.statics.get(subject, &GenericLookup::default());
                    let expected = if pointer_field {
                        expected_pointer.to_ne_bytes().to_vec()
                    } else {
                        vec![if failure.is_some() { 0 } else { 42 }]
                    };
                    assert_eq!(storage.storage.get_field_atomic(subject, "Value", std::sync::atomic::Ordering::Acquire, ctx.transfer_permit(), storage.exposed()), expected);
                }
                StaticFieldKind::Address => {
                    let StackValue::ManagedPtr(pointer) = ctx.pop() else {
                        panic!("address operation did not return a managed pointer");
                    };
                    assert!(matches!(pointer.origin(), dotnet_value::pointer::PointerOrigin::Static(metadata) if metadata.type_desc == subject));
                    let offset = pointer.byte_offset().unwrap();
                    // SAFETY: F10.RawMemoryAccessValid; F6.ThreadStaticRoot — the byref
                    // designates the live, initialized byte field in this arena.
                    unsafe { ctx.write_bytes(pointer.origin().clone(), offset, &[42]) }.unwrap();
                    let storage = ctx.shared.statics.get(subject, &GenericLookup::default());
                    assert_eq!(storage.storage.get_field_atomic(subject, "Value", std::sync::atomic::Ordering::Acquire, ctx.transfer_permit(), storage.exposed()), vec![42]);
                }
            }
            assert!(ctx.evaluation_stack.stack.is_empty());
        })).unwrap();
}

#[test]
fn native_initializer_failure_is_published_with_original_inner() {
    let (mut executor, exception_type) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "InitializerSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
    assert!(matches!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Initializing(_)
    ));
    assert_eq!(
        boundary_throw_inner(&mut executor, exception_type, vec![], vec![], true),
        StepResult::Yield
    );
    executor.perform_full_gc().unwrap();
    let result = resume(&mut executor);
    assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
    executor.perform_full_gc().unwrap();
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let cached = engine
                    .stack
                    .shared
                    .statics
                    .failed_exception(subject, &GenericLookup::default(), gc)
                    .expect("cached failure");
                let inner = cached.as_object(|object| {
                    let field = object
                        .instance_storage
                        .field::<ObjectRef>(exception_type, "_innerException")
                        .unwrap();
                    // SAFETY: F1.GcHandleRooted — the cached exception is a traced static root
                    // and this field retains its inner exception.
                    unsafe { field.read_reference() }
                });
                // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                let original = unsafe { engine.stack.shared.gc_handles.get(0) }.unwrap().0;
                assert!(original.0.is_some());
                assert_eq!(inner, original);
                assert_eq!(
                    engine
                        .stack
                        .shared
                        .statics
                        .get_init_state(subject, &GenericLookup::default()),
                    crate::statics::InitState::Failed
                );
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_initializer_abandoned_claim_fails_on_cleanup() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "InitializerSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                engine.cleanup_native_execution();
            })
        })
        .unwrap();
    assert_eq!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Failed
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_initializer_recursion_does_not_wait_for_same_thread() {
    use crate::stack::ops::VmResolutionOps;
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "RecursiveSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let ctx = engine.ves_context(gc);
                assert!(matches!(
                    ctx.shared
                        .statics
                        .init(
                            subject,
                            &ctx.with_generics(&GenericLookup::default()),
                            crate::stack::ThreadOps::thread_id(&ctx)
                        )
                        .unwrap(),
                    crate::statics::StaticInitResult::Recursive
                ));
            })
        })
        .unwrap();
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(not(feature = "multithreading"))]
#[test]
fn pending_finalizer_retries_after_monitor_is_released() {
    use crate::sync::{SyncBlockOps, SyncManagerOps};

    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    enqueue_test_finalizer(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let owner = crate::stack::ThreadOps::thread_id(&engine.ves_context(gc));
                let (_, block) = engine.stack.shared.sync_blocks.create_sync_block();
                assert!(block.try_enter(owner));
                assert!(block.try_enter(owner));
                assert_eq!(engine.process_pending_finalizers(gc), StepResult::Continue);
                assert!(engine.stack.local.heap.has_pending_finalizers());
                assert!(block.exit(owner));
                assert_eq!(engine.process_pending_finalizers(gc), StepResult::Continue);
                assert!(block.exit(owner));
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                assert!(engine.stack.parked_finalizer_caller.is_some());
            })
        })
        .unwrap();
}

#[cfg(not(feature = "multithreading"))]
#[test]
fn finalizer_cannot_reenter_parked_initializer_fast_paths() {
    use crate::stack::ops::{StaticFieldAction, StaticFieldKind, VmResolutionOps};
    use crate::statics::StaticInitResult;
    use dotnet_types::members::FieldDescription;

    for field_path in [false, true] {
        let (mut executor, _) = boundary_executor_with_initializer(false, true);
        let mut assembly = Resolution::new(Module::new("OwnerSubject.dll"));
        assembly.assembly = Some(Assembly::new("OwnerSubject"));
        let index = assembly.push_type_definition(TypeDefinition::new(None, "Subject"));
        assembly.push_field(
            index,
            Field::static_member(
                Accessibility::Public,
                "Value",
                MemberType::Base(Box::new(BaseType::Int32)),
            ),
        );
        let mut signature = parameterless_i32_signature();
        signature.return_type = ReturnType(vec![], None);
        let mut cctor = Method::new(
            Accessibility::Private,
            signature,
            ".cctor",
            Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
        );
        cctor.runtime_special_name = true;
        assembly.push_method(index, cctor);
        let assembly = executor.shared.loader.register_owned_assembly(assembly);
        let subject = TypeDescription::new(assembly, index);
        let field = FieldDescription::new(subject, 0);
        let claim = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let ctx = engine.ves_context(gc);
                    match ctx
                        .shared
                        .statics
                        .init(
                            subject,
                            &ctx.with_generics(&GenericLookup::default()),
                            crate::stack::ThreadOps::thread_id(&ctx),
                        )
                        .unwrap()
                    {
                        StaticInitResult::Execute(_, claim) => claim,
                        other => panic!("expected a new initializer claim: {other:?}"),
                    }
                })
            })
            .unwrap();
        enqueue_test_finalizer(&mut executor);
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    assert_eq!(engine.process_pending_finalizers(gc), StepResult::Continue);
                    assert!(engine.stack.parked_finalizer_caller.is_none());
                    assert!(engine.stack.local.heap.has_pending_finalizers());
                    assert_eq!(
                        engine.process_pending_finalizers_with_force(gc, true),
                        StepResult::FramePushed
                    );
                    let mut ctx = engine.ves_context(gc);
                    assert!(matches!(
                        ctx.shared
                            .statics
                            .init(
                                subject,
                                &ctx.with_generics(&GenericLookup::default()),
                                crate::stack::ThreadOps::thread_id(&ctx)
                            )
                            .unwrap(),
                        StaticInitResult::WouldDeadlock
                    ));
                    if field_path {
                        ctx.start_static_field_effect(StaticFieldAction {
                            field,
                            generics: GenericLookup::default(),
                            kind: StaticFieldKind::Load { volatile: false },
                        })
                    } else {
                        ctx.initialize_type_then(subject, &GenericLookup::default(), None)
                    }
                })
            })
            .unwrap();
        assert!(matches!(result, StepResult::Error(_)), "{result:?}");
        drop(claim);
    }
}

#[test]
fn native_initializer_abort_publishes_failure() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "AbortSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    assert_eq!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Failed
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_initializer_host_error_publishes_failure() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "ErrorSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                let frames = &mut engine.stack.execution.frame_stack;
                let child = frames.pop().unwrap();
                drop(child);
                frames.current_frame_mut().state.ip += 1;
            })
        })
        .unwrap();
    assert!(matches!(resume(&mut executor), StepResult::Error(_)));
    assert_eq!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Failed
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_initializer_child_cleanup_precedes_outer_filter() {
    initializer_child_cleanup_precedes_outer_filter(false);
    initializer_child_cleanup_precedes_outer_filter(true);
}

fn initializer_child_cleanup_precedes_outer_filter(native_parent: bool) {
    use crate::stack::ops::ExceptionOps;
    let (mut executor, exception_type) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "FilterSubject");
    if native_parent {
        let result = start_initializer_test_with(&mut executor, native_initializer_call_body);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        for _ in 0..8 {
            if executor
                .with_arena(|arena| {
                    arena.mutate(|_, engine| engine.stack.execution.frame_stack.len() == 2)
                })
                .unwrap()
            {
                break;
            }
            let result = resume(&mut executor);
            assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        }
    } else {
        assert!(matches!(
            start_initializer_test(&mut executor),
            StepResult::NativeSuspended(_)
        ));
    }
    let child = vec![boundary_section(HandlerKind::Finally, 0..1, 1..2)];
    let outer = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw_inner(&mut executor, exception_type, child, outer, true),
        StepResult::Exception
    );
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(engine.stack.execution.frame_stack.len(), 2);
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    1
                );
                assert!(matches!(
                    engine
                        .stack
                        .shared
                        .statics
                        .get_init_state(subject, &GenericLookup::default()),
                    crate::statics::InitState::Initializing(_)
                ));
            })
        })
        .unwrap();
    assert_eq!(boundary_handle(&mut executor, true), StepResult::Yield);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                if native_parent {
                    let state = &engine.stack.execution.call_state;
                    assert!(
                        state.suspended_native.iter().any(|segment| {
                            segment.iter().any(|work| {
                                matches!(
                                    &work.activity,
                                    NativeActivity::Calling(call) if call.initializer_failed()
                                )
                            })
                        }),
                        "the native parent must abandon the call before the outer filter runs"
                    );
                }
                let exception = *engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .exception_stack
                    .last()
                    .unwrap();
                assert_eq!(
                    exception.as_object(|object| object.description.type_name()),
                    "System.TypeInitializationException"
                );
                assert_eq!(engine.ves_context(gc).endfilter(0), StepResult::Exception);
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
fn claim_initializer_for(
    executor: &mut Executor,
    ty: TypeDescription,
    owner: ArenaId,
) -> crate::statics::StaticInitResult {
    use crate::stack::ops::VmResolutionOps;
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let ctx = engine.ves_context(gc);
                ctx.shared
                    .statics
                    .init(ty, &ctx.with_generics(&GenericLookup::default()), owner)
                    .unwrap()
            })
        })
        .unwrap()
}

fn native_initializer_call_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let target = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        fx.call(dotnet_vm_ops::effects::NativeCall {
            method: target,
            generics: GenericLookup::default(),
            arguments: Vec::new(),
        })
        .await?;
        let mut vm = fx.vm().await?;
        let mut chars = Vec::new();
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[cfg(feature = "multithreading")]
#[test]
fn native_call_enters_target_after_initializer_cycle_break() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let first = initializer_test_subject(&executor, "CycleTarget");
    let second = initializer_test_subject(&executor, "CycleOwner");
    let owner = ArenaId::new(9999);
    let thread = executor.thread_id;
    let claim_first = claim_initializer_for(&mut executor, first, owner);
    let claim_second = claim_initializer_for(&mut executor, second, thread);
    assert!(matches!(
        claim_first,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert!(matches!(
        claim_second,
        crate::statics::StaticInitResult::Execute(..)
    ));
    let reverse = claim_initializer_for(&mut executor, second, owner);
    assert!(matches!(
        reverse,
        crate::statics::StaticInitResult::Waiting(_)
    ));
    CALL_TARGET.with(|slot| *slot.borrow_mut() = first.static_initializer());
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_initializer_call_body,
                )
            })
        })
        .unwrap();
    assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
    for _ in 0..32 {
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap()
        {
            break;
        }
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(
                    engine.stack.execution.call_state.native.is_empty(),
                    "initializer cycle was replayed"
                );
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    1
                );
            })
        })
        .unwrap();
    assert!(matches!(
        executor
            .shared
            .statics
            .get_init_state(first, &GenericLookup::default()),
        crate::statics::InitState::Initializing(_)
    ));
    drop(reverse);
    executor
        .shared
        .statics
        .mark_initialized(first, &GenericLookup::default());
    executor
        .shared
        .statics
        .mark_initialized(second, &GenericLookup::default());
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn queued_call_enters_target_after_initializer_cycle_break() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let first = initializer_test_subject(&executor, "QueuedCycleTarget");
    let second = initializer_test_subject(&executor, "QueuedCycleOwner");
    let owner = ArenaId::new(9999);
    let thread = executor.thread_id;
    let claim_first = claim_initializer_for(&mut executor, first, owner);
    let claim_second = claim_initializer_for(&mut executor, second, thread);
    assert!(matches!(
        claim_first,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert!(matches!(
        claim_second,
        crate::statics::StaticInitResult::Execute(..)
    ));
    let reverse = claim_initializer_for(&mut executor, second, owner);
    assert!(matches!(
        reverse,
        crate::statics::StaticInitResult::Waiting(_)
    ));
    let target = first.static_initializer().unwrap();
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine
                    .ves_context(gc)
                    .queue_redirect(target, GenericLookup::default())
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::InvocationQueued);
    for _ in 0..32 {
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let execution = &engine.stack.execution;
                    execution.call_state.pending_invocation.is_none()
                        && execution.call_state.native.is_empty()
                        && execution.frame_stack.len() == 1
                        && execution.frame_stack.current_frame().state.ip == 1
                })
            })
            .unwrap()
        {
            break;
        }
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(
                    execution.call_state.native.is_empty(),
                    "initializer cycle was replayed"
                );
                assert!(execution.call_state.pending_invocation.is_none());
                assert_eq!(execution.frame_stack.len(), 1);
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
            })
        })
        .unwrap();
    assert!(matches!(
        executor
            .shared
            .statics
            .get_init_state(first, &GenericLookup::default()),
        crate::statics::InitState::Initializing(_)
    ));
    drop(reverse);
    executor
        .shared
        .statics
        .mark_initialized(first, &GenericLookup::default());
    executor
        .shared
        .statics
        .mark_initialized(second, &GenericLookup::default());
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_initializer_wait_rechecks_cycle_after_real_collection() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let first = initializer_test_subject(&executor, "FirstSubject");
    let second = initializer_test_subject(&executor, "SecondSubject");
    CALL_TARGET.with(|slot| *slot.borrow_mut() = first.static_initializer());
    let owner = ArenaId::new(9999);
    let thread = executor.thread_id;
    let claim_1 = claim_initializer_for(&mut executor, first, owner);
    assert!(matches!(
        claim_1,
        crate::statics::StaticInitResult::Execute(..)
    ));
    let claim_2 = claim_initializer_for(&mut executor, second, thread);
    assert!(matches!(
        claim_2,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    executor.perform_full_gc().unwrap();
    let reverse = claim_initializer_for(&mut executor, second, owner);
    assert!(
        matches!(reverse, crate::statics::StaticInitResult::Waiting(_)),
        "{reverse:?}"
    );
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert!(matches!(
        executor
            .shared
            .statics
            .get_init_state(first, &GenericLookup::default()),
        crate::statics::InitState::Initializing(_)
    ));
    drop(reverse);
    executor
        .shared
        .statics
        .mark_initialized(first, &GenericLookup::default());
    executor
        .shared
        .statics
        .mark_initialized(second, &GenericLookup::default());
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_initializer_wait_replies_before_collection_when_owner_is_busy() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "CollectionWaitSubject");
    let owner = ArenaId::new(9999);
    let claim = claim_initializer_for(&mut executor, subject, owner);
    assert!(matches!(
        claim,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    assert!(executor.shared.statics.has_initializer_waits());
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| engine.stack.local.heap.needs_full_collect.set(true))
        })
        .unwrap();
    assert_eq!(resume(&mut executor), StepResult::Yield);
    assert!(
        !executor.shared.statics.has_initializer_waits(),
        "collection must release the wait before resumption"
    );
    assert_eq!(executor.collection_check().unwrap(), (true, true));
    executor.perform_full_gc().unwrap();
    executor
        .shared
        .statics
        .mark_initialized(subject, &GenericLookup::default());
    assert_eq!(resume(&mut executor), StepResult::Continue);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_initializer_wait_observes_published_success() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "WaitSubject");
    let owner = ArenaId::new(9999);
    let claim_3 = claim_initializer_for(&mut executor, subject, owner);
    assert!(matches!(
        claim_3,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    executor
        .shared
        .statics
        .mark_initialized(subject, &GenericLookup::default());
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert!(
        !executor.shared.statics.has_initializer_waits(),
        "completed initializer wait retained its graph edge"
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_initializer_wait_abort_removes_graph_edge() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let first = initializer_test_subject(&executor, "WaitAbortFirst");
    let second = initializer_test_subject(&executor, "WaitAbortSecond");
    CALL_TARGET.with(|slot| *slot.borrow_mut() = first.static_initializer());
    let owner = ArenaId::new(9999);
    let thread = executor.thread_id;
    let claim_4 = claim_initializer_for(&mut executor, first, owner);
    assert!(matches!(
        claim_4,
        crate::statics::StaticInitResult::Execute(..)
    ));
    let claim_5 = claim_initializer_for(&mut executor, second, thread);
    assert!(matches!(
        claim_5,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    assert!(matches!(
        claim_initializer_for(&mut executor, second, owner),
        crate::statics::StaticInitResult::Recursive
    ));
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    let reverse = claim_initializer_for(&mut executor, second, owner);
    assert!(
        matches!(reverse, crate::statics::StaticInitResult::Waiting(_)),
        "{reverse:?}"
    );
    drop(reverse);
    executor
        .shared
        .statics
        .mark_failed(first, &GenericLookup::default());
    executor
        .shared
        .statics
        .mark_failed(second, &GenericLookup::default());
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_initializer_executor_wait_wakes_after_registration() {
    use crate::test_utils::worker::Worker;
    use std::{sync::mpsc, time::Duration};
    struct ClearHook;
    impl Drop for ClearHook {
        fn drop(&mut self) {
            WAIT_TEST_HOOK.with(|hook| *hook.borrow_mut() = None);
        }
    }
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "WakeSubject");
    let owner = ArenaId::new(9999);
    let claim_6 = claim_initializer_for(&mut executor, subject, owner);
    assert!(matches!(
        claim_6,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .instructions = &[
                    Instruction::NoOperation,
                    Instruction::Pop,
                    Instruction::LoadConstantInt32(42),
                    Instruction::Return,
                ];
            })
        })
        .unwrap();
    let (send, receive) = mpsc::channel();
    WAIT_TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            let _ = send.send(());
        }))
    });
    let manager = executor.shared.statics.clone();
    let worker = Worker::new(
        std::thread::spawn(move || {
            if receive
                .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(10)))
                .is_ok()
            {
                manager.mark_initialized(subject, &GenericLookup::default());
                true
            } else {
                false
            }
        }),
        ClearHook,
    );
    let result = executor.run();
    let signalled = worker.finish().unwrap();
    assert!(signalled, "executor did not park the registered wait");
    assert!(matches!(result, ExecutorResult::Exited(42)), "{result:?}");
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_initializer_failure_survives_owner_retirement_and_collection() {
    use crate::test_utils::foreign_reference::{decode_reference, encode_reference};
    use std::time::{Duration, Instant};
    struct Shutdown(Arc<SharedGlobalState>);
    impl Drop for Shutdown {
        fn drop(&mut self) {
            self.0.shutdown_workers();
        }
    }
    let (initial, exception_type) = boundary_executor_with_initializer(true, true);
    let shared = initial.shared.clone();
    let _shutdown = Shutdown(shared.clone());
    let mut executor = initial;
    let receiver = executor.thread_id;
    let subject = initializer_test_subject(&executor, "RetiredFailureSubject");
    let caller = executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone()
            })
        })
        .unwrap();
    let owner_state = shared.clone();
    let owner_subject = subject;
    let owner_exception = exception_type;
    let (send, receive) = mpsc::channel();
    let (ready, started) = mpsc::channel();
    let (release, wait_for_release) = mpsc::channel();
    let completion = shared.workers.spawn_owner(move |running| {
        use crate::threading::ThreadManagerOps;
        let mut owner = Executor::new(owner_state.clone());
        owner
            .install_thread_start(caller, GenericLookup::default())
            .unwrap();
        CALL_TARGET.with(|slot| *slot.borrow_mut() = owner_subject.static_initializer());
        assert!(matches!(
            start_initializer_test(&mut owner),
            StepResult::NativeSuspended(_)
        ));
        ready.send(()).unwrap();
        loop {
            owner_state
                .thread_manager
                .safe_point(owner.thread_id, &owner_state.gc_coordinator);
            match wait_for_release.recv_timeout(Duration::from_millis(1)) {
                Ok(()) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    owner
                        .with_arena(|arena| {
                            arena.mutate_root(|_, engine| {
                                engine.cleanup_native_execution();
                                engine.stack.execution =
                                    crate::stack::context::ThreadContext::default();
                            })
                        })
                        .unwrap();
                    owner.serve_retired(running.complete(ExecutorResult::Exited(0)));
                    return;
                }
            }
        }
        assert_eq!(
            boundary_throw_inner(&mut owner, owner_exception, vec![], vec![], true),
            StepResult::Yield
        );
        let result = resume(&mut owner);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        let reference = owner
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                    let original = unsafe { engine.stack.shared.gc_handles.get(0) }.unwrap().0;
                    encode_reference(original)
                })
            })
            .unwrap();
        send.send(reference).unwrap();
        owner
            .with_arena(|arena| {
                arena.mutate_root(|_, engine| {
                    engine.cleanup_native_execution();
                    engine.stack.execution = crate::stack::context::ThreadContext::default();
                })
            })
            .unwrap();
        owner.serve_retired(running.complete(ExecutorResult::Exited(0)));
    });
    started
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
        .unwrap();
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    release.send(()).unwrap();
    let reference = receive
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
        .unwrap();
    let deadline = Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(30));
    while completion.phase() != "retired" {
        assert!(Instant::now() < deadline, "worker failed to retire");
        std::thread::yield_now();
    }
    executor.perform_full_gc().unwrap();
    executor.perform_full_gc().unwrap();
    // Give the waiter a cached failure without a stack trace so it must write one
    // into the exception object whose owner has retired.
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let cached = engine
                    .stack
                    .shared
                    .statics
                    .failed_exception(subject, &GenericLookup::default(), gc)
                    .unwrap();
                cached.as_object(|object| {
                    let field = object
                        .instance_storage
                        .field::<ObjectRef>(exception_type, "_stackTraceString")
                        .unwrap();
                    // SAFETY: F1.GcHandleRooted — null adds no reference needing a barrier.
                    unsafe { field.write_reference(ObjectRef(None)) };
                });
            })
        })
        .unwrap();
    let result = resume(&mut executor);
    assert!(
        matches!(result, StepResult::MethodThrew(ref exception) if exception.type_name == "System.TypeInitializationException"),
        "{result:?}"
    );
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let original = decode_reference(reference, gc);
                let cached = engine
                    .stack
                    .shared
                    .statics
                    .failed_exception(subject, &GenericLookup::default(), gc)
                    .unwrap();
                let (inner, trace) = cached.as_object(|object| {
                    let read_field = |name| {
                        let field = object
                            .instance_storage
                            .field::<ObjectRef>(exception_type, name)
                            .unwrap();
                        // SAFETY: F1.GcHandleRooted — the cached exception is a traced static
                        // root and retains both references through its traced fields.
                        unsafe { field.read_reference() }
                    };
                    (
                        read_field("_innerException"),
                        read_field("_stackTraceString"),
                    )
                });
                assert_eq!(inner, original);
                assert_eq!(trace.as_ptr_info().unwrap().1, receiver);
            })
        })
        .unwrap();
}

#[cfg(feature = "multithreading")]
#[test]
fn trigger_initializer_host_error_releases_waiter() {
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    struct OwnerCleanup {
        release: Option<mpsc::Sender<()>>,
        state: Arc<SharedGlobalState>,
    }
    impl Drop for OwnerCleanup {
        fn drop(&mut self) {
            if let Some(release) = self.release.take() {
                let _ = release.send(());
            }
            self.state.shutdown_workers();
        }
    }
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let method = executor
        .with_arena_ref(|arena| {
            arena.mutate(|_, engine| {
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone()
            })
        })
        .unwrap();
    let state = executor.shared.clone();
    let worker_state = state.clone();
    let (send, receive) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let completion = state.workers.spawn_owner(move |running| {
        WORKER_START_TEST_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |executor| {
                let subject = initializer_test_subject(executor, "LegacyFailureSubject");
                executor
                    .with_arena(|arena| {
                        arena.mutate_root(|gc, engine| {
                            // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                            let gc = unsafe { test_gc_handle(gc, engine) };
                            let result = engine.ves_context(gc).initialize_type_then(
                                subject,
                                &GenericLookup::default(),
                                None,
                            );
                            assert!(!matches!(
                                result,
                                StepResult::Error(_) | StepResult::Exception
                            ));
                            assert!(
                                engine
                                    .stack
                                    .execution
                                    .frame_stack
                                    .current_frame()
                                    .state
                                    .info_handle
                                    .is_cctor
                            );
                            assert!(!engine.stack.execution.call_state.native.is_empty());
                        })
                    })
                    .unwrap();
                send.send(subject).unwrap();
                released
                    .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
                    .unwrap();
                ExecutorResult::Error(
                    ExecutionError::InternalError("injected worker failure".into()).into(),
                )
            }));
        });
        Executor::run_thread_start(worker_state, method, GenericLookup::default(), running);
    });
    let mut owner_cleanup = OwnerCleanup {
        release: Some(release),
        state: state.clone(),
    };
    let subject = receive.recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)));
    let waiting = subject.as_ref().ok().map(|subject| {
        CALL_TARGET.with(|slot| *slot.borrow_mut() = subject.static_initializer());
        start_initializer_test(&mut executor)
    });
    // Always release and join the owner before asserting, including setup failure paths.
    let _ = owner_cleanup.release.take().unwrap().send(());
    let deadline = Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(30));
    while !completion.is_finished() && Instant::now() < deadline {
        std::thread::yield_now();
    }
    let finished = completion.is_finished();
    let outcome = completion.take_outcome();
    drop(owner_cleanup);
    assert!(finished, "initializer owner did not finish");
    assert!(matches!(outcome, Some(Ok(ExecutorResult::Error(_)))));
    assert_eq!(waiting, Some(StepResult::Yield));
    assert_eq!(
        state
            .statics
            .get_init_state(subject.unwrap(), &GenericLookup::default()),
        crate::statics::InitState::Failed
    );
    let resumed = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.ves_context(gc).advance_native_effect()
            })
        })
        .unwrap();
    assert!(
        matches!(resumed, StepResult::MethodThrew(ref exception) if exception.type_name == "System.TypeInitializationException"),
        "{resumed:?}"
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn initialized_static_fields_complete_without_activation() {
    static_fields_complete_without_activation(false);
}

#[test]
fn recursive_static_fields_complete_without_activation() {
    static_fields_complete_without_activation(true);
}

fn static_fields_complete_without_activation(recursive: bool) {
    use crate::stack::ops::{StaticFieldAction, StaticFieldKind, VmResolutionOps};
    use crate::statics::StaticInitResult;
    use dotnet_types::members::FieldDescription;
    use dotnet_vm_ops::VesInternals;

    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let mut assembly = Resolution::new(Module::new("StaticFields.dll"));
    assembly.assembly = Some(Assembly::new("StaticFields"));
    let index = assembly.push_type_definition(TypeDefinition::new(None, "Subject"));
    assembly.push_field(
        index,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(BaseType::UInt8)),
        ),
    );
    let mut signature = parameterless_i32_signature();
    signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        signature,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    assembly.push_method(index, cctor);
    let assembly = executor.shared.loader.register_owned_assembly(assembly);
    let subject = TypeDescription::new(assembly, index);
    let field = FieldDescription::new(subject, 0);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the arena root throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let generics = GenericLookup::default();
                let StaticInitResult::Execute(_, mut claim) = ctx
                    .shared
                    .statics
                    .init(
                        subject,
                        &ctx.with_generics(&generics),
                        crate::stack::ThreadOps::thread_id(&ctx),
                    )
                    .unwrap()
                else {
                    panic!("initializer must be newly claimed")
                };
                if !recursive {
                    claim.succeed();
                }
                let native_id = ctx.call_state.last_native_id;
                let ip = ctx.state().ip;
                for volatile in [false, true] {
                    ctx.push(StackValue::Int32(42));
                    for kind in [
                        StaticFieldKind::Store { volatile },
                        StaticFieldKind::Load { volatile },
                        StaticFieldKind::Address,
                    ] {
                        assert_eq!(
                            ctx.start_static_field_effect(StaticFieldAction {
                                field,
                                generics: generics.clone(),
                                kind: kind.clone(),
                            }),
                            StepResult::Continue
                        );
                        match kind {
                            StaticFieldKind::Store { .. } => {}
                            StaticFieldKind::Load { .. } => {
                                assert!(matches!(ctx.pop(), StackValue::Int32(42)))
                            }
                            StaticFieldKind::Address => {
                                assert!(matches!(ctx.pop(), StackValue::ManagedPtr(_)))
                            }
                        }
                        assert_eq!(ctx.call_state.last_native_id, native_id);
                        assert!(ctx.call_state.native.is_empty());
                        assert_eq!(
                            ctx.state().ip,
                            ip,
                            "ordinary instruction dispatch owns IP advancement"
                        );
                    }
                }
                claim.succeed();
            });
        })
        .unwrap();
}

#[cfg(feature = "multithreading")]
#[test]
fn operation_thread_static_byref_rejects_retired_owner_and_lease() {
    use crate::stack::ops::{StaticFieldAction, StaticFieldKind};
    use dotnet_types::error::PointerDeserializationError;
    use dotnet_types::members::FieldDescription;
    use dotnet_value::pointer::{ManagedPtr, PointerOrigin};
    use std::time::{Duration, Instant};

    struct Shutdown(Arc<SharedGlobalState>);
    impl Drop for Shutdown {
        fn drop(&mut self) {
            self.0.shutdown_workers();
        }
    }

    let (mut executor, _) = boundary_executor(false);
    let shared = executor.shared.clone();
    let _shutdown = Shutdown(shared.clone());
    let caller = executor
        .with_arena_ref(|arena| {
            arena.mutate(|_, engine| {
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone()
            })
        })
        .unwrap();

    let mut assembly = Resolution::new(Module::new("OperationThreadStatic.dll"));
    assembly.assembly = Some(Assembly::new("OperationThreadStatic"));
    let attribute_type = assembly.push_type_definition(TypeDefinition::new(
        Some("System".into()),
        "ThreadStaticAttribute",
    ));
    let attribute_ctor = assembly.push_method(
        attribute_type,
        Method::constructor(Accessibility::Public, vec![], None),
    );
    let subject_index = assembly.push_type_definition(TypeDefinition::new(None, "Subject"));
    let field_index = assembly.push_field(
        subject_index,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(BaseType::UInt8)),
        ),
    );
    assembly[field_index].attributes.push(Attribute::new(
        attribute_ctor.into(),
        CustomAttributeData {
            constructor_args: vec![],
            named_args: vec![],
        },
    ));
    let mut cctor_signature = parameterless_i32_signature();
    cctor_signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        cctor_signature,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    assembly.push_method(subject_index, cctor);
    let assembly = shared.loader.register_owned_assembly(assembly);
    let subject = TypeDescription::new(assembly, subject_index);
    let field = FieldDescription::new(subject, 0);
    let worker_field = field;
    let worker_state = shared.clone();
    let worker_subject = subject;
    let (send, receive) = mpsc::channel();
    let (release, wait_for_release) = mpsc::channel();
    let completion = shared.workers.spawn_owner(move |running| {
        WORKER_START_TEST_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |worker| {
                let start = worker
                    .with_arena(|arena| {
                        arena.mutate_root(|gc, engine| {
                            // SAFETY: F1.GcHandleRooted — the active mutation owns the worker arena.
                            let gc = unsafe { test_gc_handle(gc, engine) };
                            engine
                                .ves_context(gc)
                                .start_static_field_effect(StaticFieldAction {
                                    field: worker_field,
                                    generics: GenericLookup::default(),
                                    kind: StaticFieldKind::Address,
                                })
                        })
                    })
                    .unwrap();
                assert!(
                    matches!(
                        start,
                        StepResult::NativeSuspended(_) | StepResult::FramePushed
                    ),
                    "{start:?}"
                );
                let mut complete = false;
                for _ in 0..16 {
                    let result = resume(worker);
                    assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
                    if worker
                        .with_arena(|arena| {
                            arena.mutate(|_, engine| {
                                engine.stack.execution.call_state.native.is_empty()
                            })
                        })
                        .unwrap()
                    {
                        complete = true;
                        break;
                    }
                }
                assert!(complete, "thread-static address operation did not finish");
                let owner_id = worker.thread_id.as_u64();
                let encoded = worker
                    .with_arena(|arena| {
                        arena.mutate(|_, engine| {
                            let StackValue::ManagedPtr(pointer) = engine
                                .stack
                                .execution
                                .evaluation_stack
                                .stack
                                .last()
                                .expect("operation-produced static byref")
                            else {
                                panic!("address operation returned a non-byref");
                            };
                            let PointerOrigin::Static(metadata) = pointer.origin() else {
                                panic!("address operation returned a non-static origin");
                            };
                            assert_eq!(metadata.thread_id, Some(owner_id));
                            assert_eq!(metadata.type_desc, worker_subject);
                            let mut encoded = ManagedPtr::serialization_buffer();
                            pointer.write(&mut encoded);
                            encoded
                        })
                    })
                    .unwrap();
                send.send((owner_id, encoded)).unwrap();
                wait_for_release
                    .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
                    .expect("main thread releases static byref owner");
                ExecutorResult::Exited(0)
            }));
        });
        Executor::run_thread_start(worker_state, caller, GenericLookup::default(), running);
    });

    let (owner_id, encoded) = receive
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
        .unwrap();
    let live_lease = dotnet_utils::gc::try_acquire_lease(owner_id.into())
        .expect("operation byref owner remains lease-registered while running");
    drop(live_lease);
    release.send(()).unwrap();
    let deadline = Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(30));
    while completion.phase() != "retired" {
        assert!(
            Instant::now() < deadline,
            "thread-static owner did not retire"
        );
        std::thread::yield_now();
    }
    assert!(matches!(
        completion.take_outcome(),
        Some(Ok(ExecutorResult::Exited(0)))
    ));
    assert!(
        shared
            .statics
            .get_for_thread(subject, &GenericLookup::default(), owner_id, owner_id)
            .is_err()
    );
    let decoded = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the reader mutation owns its arena.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let context = engine.ves_context(gc);
                // SAFETY: F10.RawMemoryAccessValid — the bytes are the exact pointer encoding produced by ManagedPtr::write.
                unsafe { ManagedPtr::read_resolved_unchecked(&encoded, &context) }
            })
        })
        .unwrap();
    assert!(matches!(
        decoded,
        Err(PointerDeserializationError::UnresolvedStaticStorage)
    ));
    executor.start_service_threads();
    collect(&mut executor);
    let deadline = Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(30));
    while !matches!(completion.phase(), "released" | "drained") {
        assert!(
            Instant::now() < deadline,
            "retired static byref owner did not release its arena"
        );
        std::thread::yield_now();
    }
    assert!(
        dotnet_utils::gc::try_acquire_lease(owner_id.into()).is_none(),
        "the retired byref must not acquire a lease after owner storage is released"
    );
}

#[cfg(feature = "multithreading")]
#[test]
fn thread_static_gc_on_worker_exit() {
    use crate::stack::ops::{RawMemoryOps, ThreadOps, VmResolutionOps};
    use crate::threading::ThreadManagerOps;
    use dotnet_value::{layout::FieldLayoutManager, object::Object, storage::FieldStorage};
    use std::time::{Duration, Instant};

    struct Shutdown(Arc<SharedGlobalState>);
    impl Drop for Shutdown {
        fn drop(&mut self) {
            self.0.abort_signal().request_abort();
            self.0.shutdown_workers();
        }
    }
    let (mut executor, _) = boundary_executor(false);
    let shared = executor.shared.clone();
    let _shutdown = Shutdown(shared.clone());
    let mut assembly = Resolution::new(Module::new("ThreadStaticRoot.dll"));
    assembly.assembly = Some(Assembly::new("ThreadStaticRoot"));
    let index = assembly.push_type_definition(TypeDefinition::new(None, "Subject"));
    assembly.push_field(
        index,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(BaseType::Object)),
        ),
    );
    let assembly = shared.loader.register_owned_assembly(assembly);
    let subject = TypeDescription::new(assembly, index);
    let method = executor
        .with_arena_ref(|arena| {
            arena.mutate(|_, e| {
                e.stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone()
            })
        })
        .unwrap();
    let worker_subject = subject;
    let worker_shared = shared.clone();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let completion = shared.workers.spawn_owner(move |running| {
        WORKER_START_TEST_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |worker| {
                let id = worker.thread_id.as_u64();
                worker
                    .with_arena(|arena| {
                        arena.mutate_root(|gc, engine| {
                            // SAFETY: F1.GcHandleRooted — this mutation holds the owning arena root.
                            let gc = unsafe { test_gc_handle(gc, engine) };
                            let mut ctx = engine.ves_context(gc);
                            let generics = GenericLookup::default();
                            ctx.shared
                                .statics
                                .init(
                                    worker_subject,
                                    &ctx.with_generics(&generics),
                                    ctx.thread_id(),
                                )
                                .unwrap();
                            let storage = ctx
                                .shared
                                .statics
                                .get_for_thread(worker_subject, &generics, id, id)
                                .unwrap();
                            let ty = ctx.shared.loader.corlib_type("System.Object").unwrap();
                            let layout = Arc::new(FieldLayoutManager {
                                fields: Default::default(),
                                total_size: 0,
                                alignment: 1,
                                gc_desc: Default::default(),
                                has_ref_fields: false,
                            });
                            let object = ObjectRef::new(
                                gc,
                                HeapStorage::Obj(Box::new(Object::new_with_finalizer_flag(
                                    ty,
                                    generics,
                                    FieldStorage::new(layout, vec![]),
                                    true,
                                ))),
                            );
                            ctx.register_new_object(&object);
                            assert_eq!(ctx.shared.gc_handles.alloc(object, GCHandleType::Weak), 0);
                            let mut bytes = vec![0; std::mem::size_of::<usize>()];
                            object.write(&mut bytes);
                            let metadata = dotnet_value::pointer::StaticMetadata {
                                type_desc: worker_subject,
                                generics: GenericLookup::default(),
                                thread_id: Some(id),
                            };
                            let origin = dotnet_value::pointer::PointerOrigin::Static(
                                std::sync::Arc::new(metadata),
                            );
                            // SAFETY: F10.RawMemoryAccessValid — the initialized slot is one object reference wide.
                            unsafe { ctx.write_bytes(origin, ByteOffset::new(0), &bytes) }.unwrap();
                            drop(storage);
                        })
                    })
                    .unwrap();
                ready_tx.send(id).unwrap();
                loop {
                    worker
                        .shared
                        .thread_manager
                        .safe_point(worker.thread_id, &worker.shared.gc_coordinator);
                    match release_rx.recv_timeout(Duration::from_millis(1)) {
                        Ok(()) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => panic!("owner release disconnected"),
                    }
                }
                ExecutorResult::Exited(0)
            }))
        });
        Executor::run_thread_start(worker_shared, method, GenericLookup::default(), running);
    });
    let id = ready_rx
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(60)))
        .unwrap();
    collect(&mut executor);
    assert_eq!(shared.finalizers.snapshot(), 0);
    executor
        .with_arena_ref(|arena| {
            arena.mutate(|_, engine| {
                // SAFETY: F1.GcHandleRooted — the live arena mutation confines the handle observation.
                let handle = unsafe { engine.stack.shared.gc_handles.get(0) };
                assert!(handle.unwrap().0.0.is_some());
            })
        })
        .unwrap();
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(60));
    while !completion.is_finished() && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(completion.is_finished());
    let metadata = dotnet_value::pointer::StaticMetadata {
        type_desc: subject,
        generics: GenericLookup::default(),
        thread_id: Some(id),
    };
    assert!(shared.statics.get_for_metadata(&metadata, id).is_err());
    executor.start_service_threads();
    collect(&mut executor);
    let generation = shared.finalizers.snapshot();
    assert_eq!(generation, 1);
    executor
        .with_arena_ref(|arena| {
            arena.mutate(|_, engine| {
                // SAFETY: F1.GcHandleRooted — the live arena mutation confines the handle observation.
                let handle = unsafe { engine.stack.shared.gc_handles.get(0) };
                assert!(handle.is_none_or(|(object, _)| object.0.is_none()));
            })
        })
        .unwrap();
    let deadline = Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(60));
    while !shared.finalizers.completed(generation) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(shared.finalizers.completed(generation));
    shared.gc_handles.free(0);
}

#[cfg(feature = "multithreading")]
#[test]
fn thread_static_cleanup_on_worker_error_and_unwind() {
    use crate::stack::ops::{ThreadOps, VmResolutionOps};
    use std::time::{Duration, Instant};
    let (executor, _) = boundary_executor(false);
    let shared = executor.shared.clone();
    let mut assembly = Resolution::new(Module::new("WorkerStaticError.dll"));
    assembly.assembly = Some(Assembly::new("WorkerStaticError"));
    let index = assembly.push_type_definition(TypeDefinition::new(None, "Subject"));
    assembly.push_field(
        index,
        Field::static_member(
            Accessibility::Public,
            "Value",
            MemberType::Base(Box::new(BaseType::Int32)),
        ),
    );
    let subject = TypeDescription::new(shared.loader.register_owned_assembly(assembly), index);
    let method = executor
        .with_arena_ref(|arena| {
            arena.mutate(|_, e| {
                e.stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone()
            })
        })
        .unwrap();
    for panic in [false, true] {
        let state = shared.clone();
        let ty = subject;
        let method = method.clone();
        let (send, receive) = mpsc::channel();
        let completion = shared.workers.spawn_owner(move |running| {
            WORKER_START_TEST_HOOK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |worker| {
                    let id = worker.thread_id.as_u64();
                    worker
                        .with_arena(|arena| {
                            arena.mutate_root(|gc, engine| {
                                // SAFETY: F1.GcHandleRooted — this mutation holds the owning arena root.
                                let gc = unsafe { test_gc_handle(gc, engine) };
                                let ctx = engine.ves_context(gc);
                                let lookup = GenericLookup::default();
                                ctx.shared
                                    .statics
                                    .init(ty, &ctx.with_generics(&lookup), ctx.thread_id())
                                    .unwrap();
                                ctx.shared
                                    .statics
                                    .get_for_thread(ty, &lookup, id, id)
                                    .unwrap();
                            })
                        })
                        .unwrap();
                    send.send(id).unwrap();
                    assert!(!panic, "injected worker unwind");
                    ExecutorResult::Error(
                        ExecutionError::InternalError("injected worker error".into()).into(),
                    )
                }))
            });
            Executor::run_thread_start(state, method, GenericLookup::default(), running);
        });
        let id = receive
            .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
            .unwrap();
        let deadline = Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(30));
        while !completion.is_finished() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(completion.is_finished());
        let metadata = dotnet_value::pointer::StaticMetadata {
            type_desc: subject,
            generics: GenericLookup::default(),
            thread_id: Some(id),
        };
        assert!(shared.statics.get_for_metadata(&metadata, id).is_err());
        let result = completion.take_outcome().unwrap();
        if panic {
            assert!(result.is_err());
        } else {
            assert!(matches!(result, Ok(ExecutorResult::Error(_))));
        }
    }
    shared.shutdown_workers();
}
