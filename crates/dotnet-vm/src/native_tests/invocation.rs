use super::*;

fn queue_test_redirect(executor: &mut Executor) -> StepResult {
    use crate::stack::ops::EvalStackOps;
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let root = engine.stack.execution.frame_stack.current_frame_mut();
                root.state.info_handle.instructions = &[
                    Instruction::Pop,
                    Instruction::Pop,
                    Instruction::LoadConstantInt32(0),
                    Instruction::Return,
                ];
                let source = root.state.info_handle.source.clone();
                let method = MethodDescription::new(
                    source.parent,
                    GenericLookup::default(),
                    MethodMemberIndex::Method(1),
                );
                let string =
                    ObjectRef::new(gc, HeapStorage::Str(CLRString::from("redirect packet")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(string));
                ctx.queue_redirect(method, GenericLookup::default())
            })
        })
        .unwrap()
}

#[test]
fn redirect_packet_survives_collection_and_gc_stop_precedes_dispatch() {
    use dotnet_vm_data::StepResult;

    let mut executor = executor();
    assert_eq!(
        queue_test_redirect(&mut executor),
        StepResult::InvocationQueued
    );
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let pending = engine
                    .stack
                    .execution
                    .call_state
                    .pending_invocation
                    .as_ref()
                    .expect("redirect remains queued across collection");
                let [StackValue::ObjectRef(ObjectRef(Some(object)))] = pending.arguments.as_slice()
                else {
                    panic!("redirect operands were not retained as a traced string");
                };
                assert!(matches!(&object.borrow().storage, HeapStorage::Str(_)));
            })
        })
        .unwrap();

    #[cfg(feature = "multithreading")]
    {
        let thread_manager = executor.shared.thread_manager.clone();
        let stop = thread_manager.request_stop_the_world();
        let (result, work, still_queued) = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let result = engine.run_outcome(gc);
                    (
                        result,
                        engine.stack.execution.call_state.driver_work_used,
                        engine
                            .stack
                            .execution
                            .call_state
                            .pending_invocation
                            .is_some(),
                    )
                })
            })
            .unwrap();
        drop(stop);
        assert_eq!(result, crate::dispatch::DriverOutcome::SafepointRequested);
        assert_eq!(work, 0, "GC stop precedes every driver transition");
        assert!(
            still_queued,
            "the queued invocation remains traced at the stop"
        );
    }

    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.run(gc)
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Return);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(
                    engine
                        .stack
                        .execution
                        .call_state
                        .pending_invocation
                        .is_none()
                );
                assert_eq!(
                    engine.stack.execution.evaluation_stack.stack,
                    [StackValue::Int32(0)]
                );
            })
        })
        .unwrap();
}

#[test]
fn redirect_packet_is_not_dispatched_after_abort() {
    use dotnet_vm_data::StepResult;

    let mut executor = executor();
    assert_eq!(
        queue_test_redirect(&mut executor),
        StepResult::InvocationQueued
    );
    executor.shared.abort_signal().request_abort();
    let (result, work, still_queued) = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let result = engine.run_outcome(gc);
                (
                    result,
                    engine.stack.execution.call_state.driver_work_used,
                    engine
                        .stack
                        .execution
                        .call_state
                        .pending_invocation
                        .is_some(),
                )
            })
        })
        .unwrap();
    assert!(matches!(
        result,
        crate::dispatch::DriverOutcome::HostFailure(VmError::Execution(ExecutionError::Aborted(_)))
    ));
    assert_eq!(work, 0, "abort precedes every driver transition");
    assert!(still_queued, "abort cannot consume the committed redirect");
}

#[test]
fn retained_sync_invocation_returns_value_after_initializer_gc() {
    use crate::stack::ops::VmCallOps;

    let mut executor = executor();
    let mut core = Resolution::new(Module::new("mscorlib.dll"));
    core.assembly = Some(Assembly::new("mscorlib"));
    for name in ["Object", "ValueType", "Enum"] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some("System".into());
        core.push_type_definition(ty);
    }
    let mut math = TypeDefinition::new(None, "Math");
    math.namespace = Some("System".into());
    let math = core.push_type_definition(math);
    let mut cctor_signature = parameterless_i32_signature();
    cctor_signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        cctor_signature,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    core.push_method(math, cctor);
    let mut min_signature = parameterless_i32_signature();
    let i32_type = ParameterType::Value(MethodType::Base(Box::new(BaseType::Int32)));
    min_signature.parameters = vec![
        Parameter(vec![], i32_type.clone()),
        Parameter(vec![], i32_type),
    ];
    let min = core.push_method(
        math,
        Method::new(Accessibility::Public, min_signature, "Min", None),
    );
    let caller = core.push_type_definition(TypeDefinition::new(None, "Caller"));
    core.push_method(
        caller,
        Method::new(
            Accessibility::Public,
            parameterless_i32_signature(),
            "CallMin",
            Some(make_test_method!(max_stack: 2, instructions: vec![
                Instruction::LoadConstantInt32(7),
                Instruction::LoadConstantInt32(13),
                Instruction::Call { tail_call: false, param0: MethodSource::User(UserMethod::Definition(min)) },
                Instruction::Return,
            ])),
        ),
    );
    let core = executor.shared.loader.register_owned_assembly(core);
    let math = TypeDescription::new(core, math);
    let caller = MethodDescription::new(
        TypeDescription::new(core, caller),
        GenericLookup::default(),
        MethodMemberIndex::Method(0),
    );
    let caller = executor
        .shared
        .caches
        .get_method_info(caller, &GenericLookup::default(), executor.shared.clone())
        .unwrap();
    crate::stack::native_effects::PENDING_INVOCATION_STOP_AFTER_INITIALIZER.set(true);
    let parked = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine
                    .ves_context(gc)
                    .call_frame(caller, GenericLookup::default())
                    .unwrap();
                for _ in 0..8 {
                    let result = engine.step(gc);
                    assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
                    if result == StepResult::Yield {
                        let execution = &engine.stack.execution;
                        assert!(execution.evaluation_stack.stack.is_empty());
                        assert!(execution.call_state.pending_invocation.is_some());
                        assert!(execution.call_state.native.is_empty());
                        return true;
                    }
                }
                false
            })
        })
        .unwrap();
    assert!(
        parked,
        "retained invocation did not stop after initializer completion"
    );
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                for _ in 0..8 {
                    let result = engine.step(gc);
                    assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
                    let frames = &engine.stack.execution.frame_stack;
                    if frames.len() == 2 && frames.current_frame().state.ip == 3 {
                        assert_eq!(
                            engine
                                .stack
                                .shared
                                .statics
                                .get_init_state(math, &GenericLookup::default()),
                            crate::statics::InitState::Initialized
                        );
                        assert_eq!(frames.current_frame().stack_height.as_usize(), 1);
                        assert!(matches!(
                            engine.ves_context(gc).peek_stack_at(0),
                            StackValue::Int32(7)
                        ));
                        return;
                    }
                }
                panic!("the retained intrinsic did not reach its caller's return instruction");
            });
        })
        .unwrap();
    crate::stack::native_effects::PENDING_INVOCATION_STOP_AFTER_INITIALIZER.set(false);
}

thread_local! {
    static COMMITTED_CALL_REPLIES: Cell<usize> = const { Cell::new(0) };
    static COMMITTED_CALL_EFFECTS: Cell<usize> = const { Cell::new(0) };
}

fn native_committed_redirect_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        let dotnet_vm_ops::effects::NativeValue::Value(value) = fx
            .call(dotnet_vm_ops::effects::NativeCall {
                method,
                generics: GenericLookup::default(),
                arguments: vec![source.clone()],
            })
            .await?
        else {
            panic!("expected object")
        };
        COMMITTED_CALL_REPLIES.with(|replies| replies.set(replies.get() + 1));
        let mut vm = fx.vm().await?;
        let (source_pointer, returned_pointer) = vm.with(|region| {
            let StackValue::ObjectRef(source) = region.fetch(&source)? else {
                panic!("expected rooted source object")
            };
            let StackValue::ObjectRef(returned) = region.fetch(&value)? else {
                panic!("expected returned source object")
            };
            Ok::<_, VmError>((source.as_ptr(), returned.as_ptr()))
        })??;
        assert_eq!(
            source_pointer, returned_pointer,
            "redirected target received the committed operand"
        );
        let mut chars = Vec::new();
        vm.string(&value).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn queued_redirect_keeps_changed_operand_rooted_through_initializer() {
    use dotnetdll::resolved::types::TypeDefinition;

    let mut executor = executor();
    let loader = &executor.shared.loader;
    let mut corlib = Resolution::new(Module::new("mscorlib.dll"));
    corlib.assembly = Some(Assembly::new("mscorlib"));
    for name in ["Object", "ValueType", "Enum"] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some("System".into());
        corlib.push_type_definition(ty);
    }
    loader.register_owned_assembly(corlib);

    let mut res = Resolution::new(Module::new("QueuedRedirectInit.dll"));
    res.assembly = Some(Assembly::new("QueuedRedirectInit"));
    let ty = res.push_type_definition(TypeDefinition::new(None, "QueuedRedirectInit"));
    let calls_field = FieldSource::Definition(res.push_field(
        ty,
        Field::static_member(
            Accessibility::Public,
            "Calls",
            MemberType::Base(Box::new(BaseType::Int32)),
        ),
    ));
    let mut cctor_signature = parameterless_i32_signature();
    cctor_signature.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        cctor_signature.clone(),
        ".cctor",
        Some(
            make_test_method!(max_stack: 0, instructions: vec![Instruction::NoOperation, Instruction::Return]),
        ),
    );
    cctor.runtime_special_name = true;
    res.push_method(ty, cctor);
    res.push_method(
        ty,
        Method::new(
            Accessibility::Public,
            cctor_signature,
            "Nested",
            Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
        ),
    );

    let object_type = ParameterType::Value(MethodType::Base(Box::new(BaseType::Object)));
    let mut target_signature = parameterless_i32_signature();
    target_signature
        .parameters
        .push(Parameter(vec![], object_type.clone()));
    target_signature.return_type = ReturnType(vec![], Some(object_type));
    res.push_method(
        ty,
        Method::new(
            Accessibility::Public,
            target_signature,
            "Target",
            Some(make_test_method!(max_stack: 2, instructions: vec![
                Instruction::LoadStaticField { param0: calls_field, volatile: false },
                Instruction::LoadConstantInt32(1),
                Instruction::Add,
                Instruction::StoreStaticField { param0: calls_field, volatile: false },
                Instruction::LoadArgument(0),
                Instruction::Return,
            ])),
        ),
    );
    let res = loader.register_owned_assembly(res);
    let subject = TypeDescription::new(res, ty);
    let index = subject
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "Target")
        .unwrap();
    let target = MethodDescription::new(
        subject,
        GenericLookup::default(),
        MethodMemberIndex::Method(index),
    );
    let nested_index = subject
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "Nested")
        .unwrap();
    let nested = MethodDescription::new(
        subject,
        GenericLookup::default(),
        MethodMemberIndex::Method(nested_index),
    );

    let queued = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let caller = engine.stack.execution.frame_stack.current_frame_mut();
                caller.state.info_handle.instructions =
                    &[Instruction::LoadConstantInt32(9), Instruction::Return];
                let original =
                    ObjectRef::new(gc, HeapStorage::Str(CLRString::from("source operand")));
                let redirected =
                    ObjectRef::new(gc, HeapStorage::Str(CLRString::from("changed operand")));
                engine
                    .stack
                    .shared
                    .gc_handles
                    .alloc(redirected, GCHandleType::Weak);
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(original));
                ctx.push(StackValue::ObjectRef(redirected));
                ctx.queue_redirect(target.clone(), GenericLookup::default())
            })
        })
        .unwrap();
    assert_eq!(queued, StepResult::InvocationQueued);

    let preflight = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.step(gc)
            })
        })
        .unwrap();
    assert!(!matches!(preflight, StepResult::Error(_)), "{preflight:?}");
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                let pending = execution
                    .call_state
                    .native
                    .first()
                    .unwrap()
                    .resume_target
                    .as_ref()
                    .and_then(|target| match target {
                        crate::stack::context::InitializerResumeTarget::Invocation(invocation) => {
                            Some(invocation)
                        }
                        crate::stack::context::InitializerResumeTarget::NativeParent(_) => None,
                    })
                    .expect("initializer must own the waiting redirect");
                assert!(execution.call_state.pending_invocation.is_none());
                assert_eq!(execution.evaluation_stack.stack.len(), 1);
                let [StackValue::ObjectRef(ObjectRef(Some(operand)))] =
                    pending.arguments.as_slice()
                else {
                    panic!("the redirected operand is not retained in its traced packet");
                };
                let inner = operand.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("redirected argument is not a string");
                };
                assert_eq!(
                    &chars[..],
                    "changed operand".encode_utf16().collect::<Vec<_>>()
                );
                assert_eq!(execution.frame_stack.current_frame().state.ip, 0);
            })
        })
        .unwrap();

    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(
                    // SAFETY: F1.GcHandleRooted — this mutation scopes the weak-handle observation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_some(),
                    "the transformed redirect operand remains rooted through full collection"
                );
                assert!(matches!(
                    engine.stack.execution.call_state.native[0]
                        .resume_target
                        .as_ref(),
                    Some(crate::stack::context::InitializerResumeTarget::Invocation(
                        _
                    ))
                ));
            })
        })
        .unwrap();

    // Model a second redirect at an instruction in the running initializer, while the
    // original invocation still owns its transformed argument.
    let nested_queued = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let initializer = ctx.frame_stack.current_frame();
                assert_eq!(initializer.state.info_handle.source.method().name, ".cctor");
                ctx.queue_redirect(nested, GenericLookup::default())
            })
        })
        .unwrap();
    assert_eq!(nested_queued, StepResult::InvocationQueued);

    let mut advanced_once = false;
    for _ in 0..64 {
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        let (ip, done) = executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let execution = &engine.stack.execution;
                    (
                        execution.frame_stack.current_frame().state.ip,
                        execution.frame_stack.len() == 1
                            && execution.call_state.pending_invocation.is_none()
                            && execution.call_state.native.is_empty(),
                    )
                })
            })
            .unwrap();
        if ip == 1 && done {
            advanced_once = true;
            break;
        }
    }
    assert!(
        advanced_once,
        "the retained target did not finish at the caller"
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                assert_eq!(execution.evaluation_stack.stack.len(), 2);
                let [
                    StackValue::ObjectRef(ObjectRef(Some(source))),
                    StackValue::ObjectRef(ObjectRef(Some(result))),
                ] = execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected the original and redirected result values");
                };
                let expected =
                    // SAFETY: F1.GcHandleRooted — the arena mutation scopes this weak-handle observation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .expect("redirected object remains live on the result stack");
                // SAFETY: F1.GcHandleRooted — the source is live in this mutation.
                let source_ptr = unsafe { source.as_ptr() };
                // SAFETY: F1.GcHandleRooted — the result is live on the evaluation stack.
                let result_ptr = unsafe { result.as_ptr() };
                // SAFETY: F1.GcHandleRooted — the expected value is fetched from the weak handle.
                let expected_ptr = unsafe { expected.as_ptr() };
                assert_ne!(source_ptr, result_ptr);
                assert_eq!(result_ptr, expected_ptr);
            })
        })
        .unwrap();
    let storage = executor
        .shared
        .statics
        .get(subject, &GenericLookup::default());
    assert_eq!(
        storage
            .storage
            .field::<i32>(subject, "Calls")
            .expect("target invocation counter field")
            .read(),
        1,
        "the redirected target executes once after initialization"
    );
    assert_eq!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Initialized,
        "the queued redirect target initializes before dispatch"
    );
}

fn start_queued_real_sync_redirect(prime_arguments: bool) -> Executor {
    use crate::stack::native_effects::{SYNC_INVOCATION_IP_ADVANCES, SYNC_INVOCATION_SELECTIONS};
    use crate::stack::ops::{ReflectionLookupOps, VmCallOps};
    use dotnet_runtime_resolver::VmtCacheAdapter;

    let mut executor = executor();
    let (method, generic_type) = committed_type_get_generic_arguments_fixture(&executor);
    // The minimal CoreLib omits unrelated MethodImpl declarations on the support type.
    // This slot uses implicit signature matching, so it needs no explicit overrides.
    let runtime_type = executor
        .shared
        .loader
        .corlib_wkt(dotnet_types::WellKnown::RuntimeType)
        .unwrap();
    crate::resolver::VmResolverService::from_parts(
        executor.shared.loader.clone(),
        executor.shared.caches.clone(),
    )
    .caches
    .set_overrides_cached(
        (runtime_type, GenericLookup::default()),
        crate::sync::Arc::new(Default::default()),
    );
    let caller_index = method
        .parent
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "RedirectCaller")
        .unwrap();
    let caller = MethodDescription::new(
        method.parent,
        GenericLookup::default(),
        MethodMemberIndex::Method(caller_index),
    );
    let info = executor
        .shared
        .caches
        .get_method_info(caller, &GenericLookup::default(), executor.shared.clone())
        .unwrap();
    crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.set(0);
    crate::stack::native_effects::QUEUED_SYNC_TRANSFERS.set(0);
    SYNC_INVOCATION_SELECTIONS.set(0);
    SYNC_INVOCATION_IP_ADVANCES.set(0);
    crate::dispatch::ABSTRACT_REDIRECTS.set(0);
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(true);
    let queued = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.entrypoint_frame(info, GenericLookup::default(), vec![])
                    .unwrap();
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("source")));
                let receiver = ctx.get_runtime_type(generic_type.clone());
                if prime_arguments
                    && let dotnet_types::runtime::RuntimeType::Generic(_, arguments) = &generic_type
                {
                    for argument in arguments {
                        ctx.get_runtime_type(argument.clone());
                    }
                }
                ctx.shared.gc_handles.alloc(receiver, GCHandleType::Weak);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::ObjectRef(receiver));
                engine.step(gc)
            })
        })
        .unwrap();
    assert_eq!(queued, StepResult::Yield);
    assert_eq!(crate::dispatch::ABSTRACT_REDIRECTS.get(), 1);

    executor
}

#[test]
fn queued_redirect_resumes_real_sync_target_after_safepoint_yield() {
    use crate::stack::native_effects::{
        QUEUED_SYNC_TRANSFERS, SYNC_INVOCATION_IP_ADVANCES, SYNC_INVOCATION_SELECTIONS,
    };

    let mut executor = start_queued_real_sync_redirect(true);
    assert_eq!(QUEUED_SYNC_TRANSFERS.get(), 1);
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        1
    );
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.call_state.pending_invocation.is_none());
                let pending = execution
                    .call_state
                    .pending_sync_invocation
                    .as_ref()
                    .expect("the selected synchronous target owns the redirect across yield");
                assert_eq!(pending.arguments.len(), 1);
                assert_eq!(
                    pending.backend.method.0.method().name,
                    "GetGenericArguments"
                );
                assert!(pending.backend.has_return);
                assert_eq!(execution.evaluation_stack.stack.len(), 1);
                assert_eq!(execution.frame_stack.current_frame().state.ip, 0);
                assert!(execution.call_state.native.is_empty());
            })
        })
        .unwrap();
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(
                    // SAFETY: F1.GcHandleRooted — this mutation scopes the weak-handle observation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_some(),
                    "the target receiver remains rooted across the late yield"
                );
            })
        })
        .unwrap();

    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                assert!(execution.call_state.pending_invocation.is_none());
                assert!(execution.call_state.native.is_empty());
                assert_eq!(execution.evaluation_stack.stack.len(), 2);
                let [_, StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("the resumed synchronous target must produce one array result");
                };
                assert_eq!(
                    ObjectRef(Some(*result)).as_vector(|vector| vector.layout.length),
                    1
                );
            })
        })
        .unwrap();
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        2,
        "the target completed after one interrupted and one successful entry check"
    );
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    assert_eq!(QUEUED_SYNC_TRANSFERS.get(), 1);
    assert_eq!(SYNC_INVOCATION_IP_ADVANCES.get(), 1);
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(false);
}

#[test]
fn queued_sync_redirect_abort_consumes_without_reply() {
    use crate::stack::native_effects::{
        QUEUED_SYNC_TRANSFERS, SYNC_INVOCATION_IP_ADVANCES, SYNC_INVOCATION_SELECTIONS,
        SYNC_TARGET_SAFEPOINT_CHECKS,
    };
    let mut executor = start_queued_real_sync_redirect(true);
    collect(&mut executor);
    executor.shared.abort_signal().request_abort();
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let outcome = engine.run_outcome(gc);
                assert!(
                    engine
                        .stack
                        .execution
                        .call_state
                        .pending_sync_invocation
                        .is_some()
                );
                // The executor retires all retained work after a terminal driver outcome.
                engine.abandon_execution();
                let execution = &engine.stack.execution;
                assert!(execution.call_state.pending_sync_invocation.is_none());
                assert!(execution.call_state.pending_invocation.is_none());
                assert_eq!(execution.frame_stack.current_frame().state.ip, 0);
                assert_eq!(execution.evaluation_stack.stack.len(), 1);
                assert_eq!(execution.call_state.driver_work_used, 0);
                outcome
            })
        })
        .unwrap();
    assert!(matches!(
        result,
        crate::dispatch::DriverOutcome::HostFailure(VmError::Execution(ExecutionError::Aborted(_)))
    ));
    assert_eq!(SYNC_TARGET_SAFEPOINT_CHECKS.get(), 1);
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    assert_eq!(QUEUED_SYNC_TRANSFERS.get(), 1);
    assert_eq!(SYNC_INVOCATION_IP_ADVANCES.get(), 0);
}

#[cfg(feature = "multithreading")]
#[test]
fn queued_sync_redirect_with_uncanonical_arguments_uses_legacy_dispatch() {
    use crate::stack::native_effects::{QUEUED_SYNC_TRANSFERS, SYNC_INVOCATION_SELECTIONS};
    let mut executor = start_queued_real_sync_redirect(false);
    assert_eq!(QUEUED_SYNC_TRANSFERS.get(), 0);
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.call_state.pending_sync_invocation.is_none());
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                assert_eq!(execution.evaluation_stack.stack.len(), 2);
            })
        })
        .unwrap();
}

#[test]
fn committed_redirect_initializer_resumes_without_replay() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    use dotnetdll::resolved::types::TypeDefinition;
    let mut executor = executor();
    let loader = &executor.shared.loader;
    let mut corlib = Resolution::new(Module::new("mscorlib.dll"));
    corlib.assembly = Some(Assembly::new("mscorlib"));
    for name in ["Object", "ValueType", "Enum"] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some("System".into());
        corlib.push_type_definition(ty);
    }
    loader.register_owned_assembly(corlib);
    let mut res = Resolution::new(Module::new("InitTarget.dll"));
    res.assembly = Some(Assembly::new("InitTarget"));
    let ty = res.push_type_definition(TypeDefinition::new(None, "InitTarget"));
    let calls_field = FieldSource::Definition(res.push_field(
        ty,
        Field::static_member(
            Accessibility::Public,
            "Calls",
            MemberType::Base(Box::new(BaseType::Int32)),
        ),
    ));
    let mut sig = parameterless_i32_signature();
    sig.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        sig,
        ".cctor",
        Some(
            make_test_method!(max_stack: 0, instructions: vec![Instruction::NoOperation, Instruction::Return]),
        ),
    );
    cctor.runtime_special_name = true;
    res.push_method(ty, cctor);
    let mut sig = parameterless_i32_signature();
    let object_type = ParameterType::Value(MethodType::Base(Box::new(BaseType::Object)));
    sig.parameters.push(Parameter(vec![], object_type.clone()));
    sig.return_type = ReturnType(vec![], Some(object_type));
    res.push_method(
        ty,
        Method::new(
            Accessibility::Public,
            sig,
            "Target",
            Some(make_test_method!(max_stack: 2, instructions: vec![
                Instruction::LoadStaticField { param0: calls_field, volatile: false },
                Instruction::LoadConstantInt32(1),
                Instruction::Add,
                Instruction::StoreStaticField { param0: calls_field, volatile: false },
                Instruction::LoadArgument(0),
                Instruction::Return,
            ])),
        ),
    );
    let res = loader.register_owned_assembly(res);
    let ty = TypeDescription::new(res, ty);
    let subject = ty;
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|m| m.name == "Target")
        .unwrap();
    let target = MethodDescription::new(
        ty,
        GenericLookup::default(),
        MethodMemberIndex::Method(index),
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
    COMMITTED_CALL_REPLIES.set(0);
    crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.set(0);
    crate::stack::native_effects::COMMITTED_TARGET_TRANSFERS.set(0);
    crate::stack::native_effects::COMMITTED_INITIALIZER_TRANSFERS.set(0);
    crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.set(0);
    let method = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                engine
                    .stack
                    .shared
                    .gc_handles
                    .alloc(source, GCHandleType::Weak);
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
                    native_committed_redirect_body,
                )
            })
        })
        .unwrap();
    assert!(
        matches!(first, StepResult::Yield | StepResult::NativeSuspended(_)),
        "{first:?}"
    );
    for _ in 0..8 {
        let (result, initialized) = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let result = engine.step(gc);
                    let initialized = engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .state
                        .info_handle
                        .is_cctor;
                    (result, initialized)
                })
            })
            .unwrap();
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        if initialized {
            break;
        }
    }
    let (interrupted_frame, interrupted_ip) = executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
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
                assert!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .return_destination
                        .is_some()
                );
                assert!(
                    engine.stack.execution.evaluation_stack.stack.is_empty(),
                    "the operation call packet must remain rooted off the interrupted stack"
                );
                assert!(
                    engine
                        .stack
                        .execution
                        .call_state
                        .native
                        .last()
                        .unwrap()
                        .resume_target
                        .as_ref()
                        .is_some_and(|target| matches!(
                            target,
                            crate::stack::context::InitializerResumeTarget::NativeParent(_)
                        ))
                );
                assert!(
                    engine
                        .stack
                        .execution
                        .call_state
                        .native
                        .iter()
                        .any(|work| matches!(work.activity, NativeActivity::Calling(_)))
                );
                assert_eq!(
                    crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
                    1
                );
                assert_eq!(
                    crate::stack::native_effects::COMMITTED_INITIALIZER_TRANSFERS.get(),
                    1
                );
                assert_eq!(
                    crate::stack::native_effects::COMMITTED_TARGET_TRANSFERS.get(),
                    0
                );
                assert_eq!(COMMITTED_CALL_REPLIES.get(), 0);
                let caller = engine
                    .stack
                    .execution
                    .frame_stack
                    .frames
                    .first()
                    .expect("interrupted caller frame");
                (caller.identity, caller.state.ip)
            })
        })
        .unwrap();
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(
                    // SAFETY: F1.GcHandleRooted — the arena mutation scopes this weak-handle observation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_some(),
                    "the redirected operand remains rooted while initializer preflight is suspended"
                );
            })
        })
        .unwrap();
    for _ in 0..16 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine.step(gc)
                })
            })
            .unwrap();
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
                let caller = engine.stack.execution.frame_stack.current_frame();
                assert_eq!(caller.identity, interrupted_frame);
                assert_eq!(
                    caller.state.ip,
                    interrupted_ip + 1,
                    "the resumed caller advances exactly once after completion"
                );
                assert_eq!(engine.stack.execution.evaluation_stack.stack.len(), 1);
                let [StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    engine.stack.execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected string result")
                };
                let inner = result.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("expected string output")
                };
                assert_eq!(&chars[..], &[97, 98, 99]);
            })
        })
        .unwrap();
    let storage = executor
        .shared
        .statics
        .get(subject, &GenericLookup::default());
    assert_eq!(
        storage
            .storage
            .field::<i32>(subject, "Calls")
            .expect("target invocation counter field")
            .read(),
        1,
        "the committed target executes exactly once across interruption"
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        2
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_INITIALIZER_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_TARGET_TRANSFERS.get(),
        1
    );
    assert_eq!(
        COMMITTED_CALL_REPLIES.get(),
        1,
        "the caller receives one reply"
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

fn committed_type_get_generic_arguments_fixture(
    executor: &Executor,
) -> (MethodDescription, dotnet_types::runtime::RuntimeType) {
    use dotnet_types::runtime::RuntimeType;
    use dotnetdll::resolved::generic::Generic;

    let loader = &executor.shared.loader;
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut object = TypeDefinition::new(None, "Object");
    object.namespace = Some("System".into());
    let object_index = core.push_type_definition(object);
    let mut value_type = TypeDefinition::new(None, "ValueType");
    value_type.namespace = Some("System".into());
    value_type.extends = Some(object_index.into());
    let value_type_index = core.push_type_definition(value_type);
    let mut enum_type = TypeDefinition::new(None, "Enum");
    enum_type.namespace = Some("System".into());
    enum_type.extends = Some(value_type_index.into());
    core.push_type_definition(enum_type);
    let mut redirect_base = TypeDefinition::new(None, "RedirectTypeBase");
    redirect_base.extends = Some(object_index.into());
    let redirect_base_index = core.push_type_definition(redirect_base);
    let mut system_type = TypeDefinition::new(None, "Type");
    system_type.namespace = Some("System".into());
    system_type.extends = Some(redirect_base_index.into());
    let type_index = core.push_type_definition(system_type);
    let mut type_info = TypeDefinition::new(None, "TypeInfo");
    type_info.namespace = Some("System.Reflection".into());
    type_info.extends = Some(type_index.into());
    let type_info_index = core.push_type_definition(type_info);
    let mut runtime_type = TypeDefinition::new(None, "RuntimeType");
    runtime_type.namespace = Some("System".into());
    runtime_type.extends = Some(type_info_index.into());
    let runtime_type_index = core.push_type_definition(runtime_type);
    core.push_field(
        runtime_type_index,
        Field::instance(
            Accessibility::Private,
            "index",
            MemberType::Base(Box::new(BaseType::IntPtr)),
        ),
    );
    let type_element = MethodType::Base(Box::new(BaseType::Type {
        value_kind: None,
        source: TypeSource::User(type_index.into()),
    }));
    let mut signature = parameterless_i32_signature();
    signature.instance = true;
    signature.return_type = ReturnType(
        vec![],
        Some(ParameterType::Value(MethodType::Base(Box::new(
            BaseType::vector(type_element.clone()),
        )))),
    );
    let mut abstract_slot = Method::new(
        Accessibility::Public,
        signature.clone(),
        "GetGenericArguments",
        None,
    );
    abstract_slot.virtual_member = true;
    abstract_slot.abstract_member = true;
    let redirect_slot = core.push_method(redirect_base_index, abstract_slot);
    let mut implementation = Method::new(
        Accessibility::Public,
        signature.clone(),
        "GetGenericArguments",
        None,
    );
    implementation.virtual_member = true;
    let get_arguments = core.push_method(runtime_type_index, implementation);
    core.push_method(
        runtime_type_index,
        Method::new(
            Accessibility::Public,
            parameterless_i32_signature(),
            "DirectCaller",
            Some(make_test_method!(max_stack: 2, instructions: vec![
                Instruction::Call {
                    tail_call: false,
                    param0: MethodSource::User(UserMethod::Definition(get_arguments)),
                },
                Instruction::Pop,
                Instruction::LoadConstantInt32(0),
                Instruction::Return,
            ])),
        ),
    );
    core.push_method(
        runtime_type_index,
        Method::new(
            Accessibility::Public,
            parameterless_i32_signature(),
            "RedirectCaller",
            Some(make_test_method!(max_stack: 2, instructions: vec![
                Instruction::Call {
                    tail_call: false,
                    param0: MethodSource::User(UserMethod::Definition(redirect_slot)),
                },
                Instruction::Pop,
                Instruction::LoadConstantInt32(0),
                Instruction::Return,
            ])),
        ),
    );
    let mut make_signature = parameterless_i32_signature();
    make_signature.instance = true;
    make_signature.parameters.push(Parameter(
        vec![],
        ParameterType::Value(MethodType::Base(Box::new(BaseType::vector(
            type_element.clone(),
        )))),
    ));
    make_signature.return_type = ReturnType(vec![], Some(ParameterType::Value(type_element)));
    let make_generic = core.push_method(
        runtime_type_index,
        Method::new(
            Accessibility::Public,
            make_signature,
            "MakeGenericType",
            None,
        ),
    );
    core.push_method(
        runtime_type_index,
        Method::new(
            Accessibility::Public,
            parameterless_i32_signature(),
            "DirectMakeGenericCaller",
            Some(make_test_method!(max_stack: 2, instructions: vec![
                Instruction::Call {
                    tail_call: false,
                    param0: MethodSource::User(UserMethod::Definition(make_generic)),
                },
                Instruction::Pop,
                Instruction::LoadConstantInt32(0),
                Instruction::Return,
            ])),
        ),
    );
    let mut system_runtime = core.clone();
    system_runtime.assembly = Some(Assembly::new("System.Runtime"));
    loader.register_owned_assembly(system_runtime);
    let mut mscorlib = core.clone();
    mscorlib.assembly = Some(Assembly::new("mscorlib"));
    loader.register_owned_assembly(mscorlib);
    let core = loader.register_owned_assembly(core);
    let type_description = TypeDescription::new(core, runtime_type_index);
    let method_index = type_description
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "GetGenericArguments")
        .unwrap();
    let method = MethodDescription::new(
        type_description,
        GenericLookup::default(),
        MethodMemberIndex::Method(method_index),
    );

    let mut generic_assembly = Resolution::new(Module::new("CommittedReflectionTarget.dll"));
    generic_assembly.assembly = Some(Assembly::new("CommittedReflectionTarget"));
    let mut generic_owner = TypeDefinition::new(None, "GenericOwner");
    generic_owner.generic_parameters.push(Generic::new("T"));
    let generic_owner_index = generic_assembly.push_type_definition(generic_owner);
    let argument_index =
        generic_assembly.push_type_definition(TypeDefinition::new(None, "CommittedArgument"));
    let generic_assembly = loader.register_owned_assembly(generic_assembly);
    let owner = TypeDescription::new(generic_assembly, generic_owner_index);
    let argument = TypeDescription::new(generic_assembly, argument_index);
    (
        method,
        RuntimeType::Generic(owner, vec![RuntimeType::Type(argument)]),
    )
}

fn native_committed_type_arguments_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let receiver = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_object()?
        };
        let dotnet_vm_ops::effects::NativeValue::Value(arguments) = fx
            .call(dotnet_vm_ops::effects::NativeCall {
                method,
                generics: GenericLookup::default(),
                arguments: vec![receiver],
            })
            .await?
        else {
            panic!("GetGenericArguments must return an array")
        };
        COMMITTED_CALL_REPLIES.with(|replies| replies.set(replies.get() + 1));

        // Keep the synchronous child result in the native future while the executor collects.
        fx.yield_now().await?;
        let mut vm = fx.vm().await?;
        let argument_count = vm.with(|region| {
            let StackValue::ObjectRef(array) = region.fetch(&arguments)? else {
                panic!("expected generic-argument array")
            };
            Ok::<_, VmError>(array.as_vector(|vector| vector.layout.length))
        })??;
        assert_eq!(argument_count, 1, "the constructed type has one argument");
        COMMITTED_CALL_EFFECTS.with(|effects| effects.set(effects.get() + 1));
        vm.push_new_string(vec![111, 107])?;
        Ok(())
    })
}

/// A direct IL call in the engine must retain its selected synchronous backend
/// just as a prepared or native child call does.
#[test]
fn direct_sync_invocation_resumes_selected_backend() {
    use crate::stack::native_effects::{
        SYNC_INVOCATION_IP_ADVANCES, SYNC_INVOCATION_SELECTIONS, SYNC_TARGET_STOP_AT_SAFEPOINT,
    };
    use crate::stack::ops::{ReflectionLookupOps, VmCallOps};

    let mut executor = executor();
    let (target, generic_type) = committed_type_get_generic_arguments_fixture(&executor);
    let caller_index = target
        .parent
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "DirectCaller")
        .unwrap();
    let caller = MethodDescription::new(
        target.parent,
        GenericLookup::default(),
        MethodMemberIndex::Method(caller_index),
    );
    let info = executor
        .shared
        .caches
        .get_method_info(caller, &GenericLookup::default(), executor.shared.clone())
        .unwrap();

    SYNC_INVOCATION_SELECTIONS.set(0);
    SYNC_INVOCATION_IP_ADVANCES.set(0);
    SYNC_TARGET_STOP_AT_SAFEPOINT.set(true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.entrypoint_frame(info, GenericLookup::default(), vec![])
                    .unwrap();
                let receiver = ctx.get_runtime_type(generic_type.clone());
                ctx.push(StackValue::ObjectRef(receiver));
                engine.step(gc)
            })
        })
        .unwrap();
    assert_eq!(first, StepResult::Yield);
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.evaluation_stack.stack.is_empty());
                let packet = execution
                    .call_state
                    .pending_sync_invocation
                    .as_ref()
                    .expect("direct IL caller parked the selected backend");
                assert_eq!(packet.arguments.len(), 1);
                assert_eq!(execution.frame_stack.current_frame().state.ip, 0);
            })
        })
        .unwrap();

    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    assert_eq!(SYNC_INVOCATION_IP_ADVANCES.get(), 1);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.call_state.pending_sync_invocation.is_none());
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                let [StackValue::ObjectRef(array)] = execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected exactly one result from the direct synchronous call");
                };
                assert_eq!(array.as_vector(|vector| vector.layout.length), 1);
            })
        })
        .unwrap();
}

#[test]
fn direct_make_generic_type_resumes_across_gc() {
    use crate::stack::{
        native_effects::{
            SYNC_INVOCATION_IP_ADVANCES, SYNC_INVOCATION_SELECTIONS, SYNC_TARGET_SAFEPOINT_CHECKS,
            SYNC_TARGET_STOP_AT_SAFEPOINT,
        },
        ops::{ReflectionLookupOps, VmCallOps, VmReflectionOps},
    };
    use dotnet_types::runtime::RuntimeType;
    use dotnet_vm_ops::ops::MemoryOps;

    let mut executor = executor();
    let (method, constructed) = committed_type_get_generic_arguments_fixture(&executor);
    let RuntimeType::Generic(owner, args) = constructed.clone() else {
        unreachable!("fixture provides a constructed generic type");
    };
    let caller_index = method
        .parent
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "DirectMakeGenericCaller")
        .unwrap();
    let caller = MethodDescription::new(
        method.parent,
        GenericLookup::default(),
        MethodMemberIndex::Method(caller_index),
    );
    let info = executor
        .shared
        .caches
        .get_method_info(caller, &GenericLookup::default(), executor.shared.clone())
        .unwrap();

    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.entrypoint_frame(info, GenericLookup::default(), vec![])
                    .unwrap();
                // Prime the canonical result so MT reaches the actual synchronous handler rather
                // than parking on the canonical-object preflight.
                ctx.get_runtime_type(constructed.clone());
                let receiver = ctx.get_runtime_type(RuntimeType::Type(owner));
                let arg_objects: Vec<_> = args
                    .iter()
                    .cloned()
                    .map(|arg| ctx.get_runtime_type(arg))
                    .collect();
                let mut vector = ctx
                    .new_vector(method.parent.into(), arg_objects.len())
                    .unwrap();
                vector.write_object_ref_elements_mut(&arg_objects);
                let parameters = ObjectRef::new(gc, HeapStorage::Vec(Box::new(vector)));
                ctx.register_new_object(&parameters);
                ctx.push(StackValue::ObjectRef(receiver));
                ctx.push(StackValue::ObjectRef(parameters));
                SYNC_INVOCATION_SELECTIONS.set(0);
                SYNC_INVOCATION_IP_ADVANCES.set(0);
                SYNC_TARGET_SAFEPOINT_CHECKS.set(0);
                SYNC_TARGET_STOP_AT_SAFEPOINT.set(true);
                engine.step(gc)
            })
        })
        .unwrap();
    assert_eq!(
        first,
        StepResult::Yield,
        "the real handler stops at its readiness gate"
    );
    assert_eq!(SYNC_TARGET_SAFEPOINT_CHECKS.get(), 1);
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.evaluation_stack.stack.is_empty());
                let packet = execution
                    .call_state
                    .pending_sync_invocation
                    .as_ref()
                    .expect("MakeGenericType parked both operands");
                assert_eq!(packet.arguments.len(), 2);
                assert_eq!(execution.frame_stack.current_frame().state.ip, 0);
            })
        })
        .unwrap();

    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert_eq!(SYNC_INVOCATION_SELECTIONS.get(), 1);
    assert_eq!(SYNC_TARGET_SAFEPOINT_CHECKS.get(), 2);
    assert_eq!(SYNC_INVOCATION_IP_ADVANCES.get(), 1);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let execution = &engine.stack.execution;
                assert!(execution.call_state.pending_sync_invocation.is_none());
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                let [StackValue::ObjectRef(result)] = execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected exactly one MakeGenericType result");
                };
                let result = *result;
                assert_eq!(
                    engine.ves_context(gc).resolve_runtime_type(result).unwrap(),
                    constructed
                );
            })
        })
        .unwrap();
}

fn start_committed_type_arguments(weak_receiver: bool) -> (Executor, StepResult) {
    use crate::stack::{
        native_effects::{
            COMMITTED_CALL_TRANSFERS, COMMITTED_INITIALIZER_TRANSFERS,
            COMMITTED_REFLECTION_TRANSFERS, COMMITTED_TARGET_TRANSFERS,
            SYNC_TARGET_SAFEPOINT_CHECKS,
        },
        ops::ReflectionLookupOps,
    };
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};

    let mut executor = executor();
    let (method, generic_type) = committed_type_get_generic_arguments_fixture(&executor);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method));
    COMMITTED_CALL_REPLIES.set(0);
    COMMITTED_CALL_EFFECTS.set(0);
    COMMITTED_CALL_TRANSFERS.set(0);
    COMMITTED_INITIALIZER_TRANSFERS.set(0);
    COMMITTED_REFLECTION_TRANSFERS.set(0);
    COMMITTED_TARGET_TRANSFERS.set(0);
    SYNC_TARGET_SAFEPOINT_CHECKS.set(0);

    let operation = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let receiver = ctx.get_runtime_type(generic_type);
                if weak_receiver {
                    ctx.shared.gc_handles.alloc(receiver, GCHandleType::Weak);
                }
                ctx.push(StackValue::ObjectRef(receiver));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(0));
                ctx.start_native(
                    operation,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_committed_type_arguments_body,
                )
            })
        })
        .unwrap();
    (executor, first)
}

#[test]
fn committed_sync_invocation_selects_and_completes_once() {
    crate::stack::native_effects::SYNC_INVOCATION_SELECTIONS.set(0);
    crate::stack::native_effects::SYNC_INVOCATION_IP_ADVANCES.set(0);
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(true);
    let (mut executor, first) = start_committed_type_arguments(false);
    assert_eq!(
        first,
        StepResult::Yield,
        "the selected synchronous child stops at its safepoint"
    );
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::SYNC_INVOCATION_SELECTIONS.get(),
        1
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.evaluation_stack.stack.is_empty());
                let pending = execution
                    .call_state
                    .pending_sync_invocation
                    .as_ref()
                    .expect("the selected target packet survives its safepoint yield");
                assert_eq!(pending.arguments.len(), 1);
                assert_eq!(execution.call_state.native.len(), 1);
                assert!(matches!(
                    execution.call_state.native[0].activity,
                    NativeActivity::Calling(_)
                ));
            })
        })
        .unwrap();
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 0);
    assert_eq!(COMMITTED_CALL_EFFECTS.get(), 0);

    collect(&mut executor);
    let mut complete = false;
    for _ in 0..32 {
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    engine.stack.execution.call_state.native.is_empty()
                        && engine
                            .stack
                            .execution
                            .call_state
                            .pending_sync_invocation
                            .is_none()
                })
            })
            .unwrap()
        {
            complete = true;
            break;
        }
    }
    assert!(complete, "the selected synchronous child did not complete");
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 1);
    assert_eq!(COMMITTED_CALL_EFFECTS.get(), 1);
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        2,
        "one entry check per attempt, with no post-publication safepoint"
    );
    assert_eq!(
        crate::stack::native_effects::SYNC_INVOCATION_SELECTIONS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::SYNC_INVOCATION_IP_ADVANCES.get(),
        1
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                let [StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected the native caller's one string result");
                };
                let inner = result.borrow();
                let HeapStorage::Str(value) = &inner.storage else {
                    panic!("expected the synchronous child reply to complete the string body");
                };
                assert_eq!(&value[..], &[111, 107]);
            })
        })
        .unwrap();
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(false);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn committed_call_gc_stop_precedes_sync_child_completion() {
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(true);
    let (mut executor, first) = start_committed_type_arguments(true);
    assert_eq!(
        first,
        StepResult::Yield,
        "the real synchronous target yields after committed handoff"
    );
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        1,
        "GetGenericArguments observed the injected safepoint stop"
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert_eq!(execution.evaluation_stack.stack.len(), 0);
                assert_eq!(execution.call_state.native.len(), 1);
                assert!(
                    matches!(
                        execution.call_state.native[0].activity,
                        NativeActivity::Calling(_)
                    ),
                    "the committed child remains pending across the stop"
                );
            })
        })
        .unwrap();
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    assert_eq!(
        COMMITTED_CALL_REPLIES.get(),
        0,
        "the child has not completed"
    );
    assert_eq!(
        COMMITTED_CALL_EFFECTS.get(),
        0,
        "the handler has not resumed"
    );

    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert_eq!(execution.evaluation_stack.stack.len(), 0);
                assert_eq!(execution.call_state.native.len(), 1);
                assert!(
                    matches!(
                        execution.call_state.native[0].activity,
                        NativeActivity::Calling(_)
                    ),
                    "the committed child remains pending after full collection"
                );
                assert!(
                    // SAFETY: F1.GcHandleRooted — this mutation scopes the weak-handle observation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_some(),
                    "the committed receiver survives collection before child entry"
                );
            })
        })
        .unwrap();
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 0);
    assert_eq!(COMMITTED_CALL_EFFECTS.get(), 0);
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        1,
        "collection does not redispatch the interrupted target"
    );

    let mut parked_after_reply = false;
    for _ in 0..16 {
        if COMMITTED_CALL_REPLIES.get() == 1 {
            parked_after_reply = true;
            break;
        }
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
    }
    assert!(parked_after_reply, "the synchronous child did not reply");
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 1);
    assert_eq!(COMMITTED_CALL_EFFECTS.get(), 0);
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        2,
        "the target resumed at its sole pre-publication safepoint"
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    0,
                    "the caller does not advance while the reply is still parked"
                );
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
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    1
                );
            })
        })
        .unwrap();
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 1);
    assert_eq!(COMMITTED_CALL_EFFECTS.get(), 1);
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(false);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn committed_sync_target_abort_does_not_retry_or_reply() {
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(true);
    let (mut executor, first) = start_committed_type_arguments(false);
    assert_eq!(first, StepResult::Yield);
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        1,
        "the committed target reached its injected safepoint"
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );

    executor.shared.abort_signal().request_abort();
    let (result, work, ip) = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let result = engine.run_outcome(gc);
                (
                    result,
                    engine.stack.execution.call_state.driver_work_used,
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                )
            })
        })
        .unwrap();
    assert!(matches!(
        result,
        crate::dispatch::DriverOutcome::HostFailure(VmError::Execution(ExecutionError::Aborted(_)))
    ));
    assert_eq!(work, 0, "abort precedes retrying the target continuation");
    assert_eq!(ip, 0, "abort leaves the original call site live");
    assert_eq!(
        crate::stack::native_effects::SYNC_TARGET_SAFEPOINT_CHECKS.get(),
        1,
        "the target is not dispatched again after abort"
    );
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 0);
    assert_eq!(COMMITTED_CALL_EFFECTS.get(), 0);
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    crate::stack::native_effects::SYNC_TARGET_STOP_AT_SAFEPOINT.set(false);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn committed_sync_child_reply_rooting_survives_gc() {
    let (mut executor, first) = start_committed_type_arguments(true);
    assert!(
        matches!(first, StepResult::Yield | StepResult::NativeSuspended(_)),
        "{first:?}"
    );

    let mut parked_after_reply = false;
    for _ in 0..12 {
        if COMMITTED_CALL_REPLIES.get() == 1 {
            parked_after_reply = true;
            break;
        }
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
    }
    assert!(parked_after_reply, "the synchronous child did not reply");
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 1);
    assert_eq!(
        COMMITTED_CALL_EFFECTS.get(),
        0,
        "the result stays in the future until resume"
    );
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(
                    // SAFETY: F1.GcHandleRooted — this mutation scopes the weak-handle observation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_some(),
                    "the transferred Type receiver survives the collection"
                );
            })
        })
        .unwrap();

    for _ in 0..12 {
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
                let [StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    engine.stack.execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected completed native result")
                };
                let inner = result.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("expected string result")
                };
                assert_eq!(&chars[..], &[111, 107]);
            })
        })
        .unwrap();
    assert_eq!(
        crate::stack::native_effects::COMMITTED_CALL_TRANSFERS.get(),
        1
    );
    assert_eq!(
        crate::stack::native_effects::COMMITTED_REFLECTION_TRANSFERS.get(),
        1
    );
    assert_eq!(COMMITTED_CALL_REPLIES.get(), 1);
    assert_eq!(COMMITTED_CALL_EFFECTS.get(), 1);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_nested_activation_progresses_without_recursive_polls() {
    native_nested_activation(false);
}

#[test]
fn committed_call_operands_survive_collection_before_dispatch() {
    native_nested_activation(true);
}

fn native_nested_activation(collect_before_dispatch: bool) {
    use crate::stack::native_effects::{
        COMMITTED_CALL_STOP_AFTER_TRANSFER, COMMITTED_CALL_TRANSFERS,
    };
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method.clone()));
    crate::stack::native_effects::NATIVE_DRIVER_MAX_DEPTH.set(0);
    COMMITTED_CALL_TRANSFERS.set(0);
    COMMITTED_CALL_STOP_AFTER_TRANSFER.set(collect_before_dispatch);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::new(payload())));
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
                    native_nested_intrinsic_body,
                )
            })
        })
        .unwrap();
    if collect_before_dispatch {
        assert_eq!(first, StepResult::Yield);
        assert_eq!(COMMITTED_CALL_TRANSFERS.get(), 1);
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let execution = &engine.stack.execution;
                    assert_eq!(execution.call_state.native.len(), 1);
                    assert!(matches!(
                        execution.call_state.native[0].activity,
                        NativeActivity::Calling(_)
                    ));
                    assert!(execution.evaluation_stack.stack.is_empty());
                })
            })
            .unwrap();
        collect(&mut executor);
    } else {
        assert!(matches!(
            first,
            StepResult::Yield | StepResult::NativeSuspended(_)
        ));
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let work = &engine.stack.execution.call_state;
                    assert_eq!(work.native.len(), 2);
                    assert_eq!(work.native.last().unwrap().operands.len(), 3);
                })
            })
            .unwrap();
    }

    for _ in 0..8 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine.step(gc)
                })
            })
            .unwrap();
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
                let [StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    engine.stack.execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected string result")
                };
                let inner = result.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("expected string")
                };
                assert_eq!(&chars[..], &[0, 1, 2]);
            })
        })
        .unwrap();
    assert_eq!(
        crate::stack::native_effects::NATIVE_DRIVER_MAX_DEPTH.get(),
        1
    );
    assert_eq!(COMMITTED_CALL_TRANSFERS.get(), 1);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

fn native_replacement_target(executor: &Executor, tail: bool) -> MethodDescription {
    use dotnetdll::resolved::members::{MethodSource, UserMethod};
    let (mut res, _, ty) = make_test_assembly!("NativeTransfer.dll", "NativeTransfer", "Transfer");
    res[ty].flags.before_field_init = true;
    let sig = parameterless_i32_signature();
    let target = res.push_method(ty, Method::new(Accessibility::Public, sig.clone(), "Target", Some(make_test_method!(max_stack: 1, instructions: vec![Instruction::LoadConstantInt32(0), Instruction::Return]))));
    let source = MethodSource::User(UserMethod::Definition(target));
    let instructions = if tail {
        vec![
            Instruction::Call {
                tail_call: true,
                param0: source,
            },
            Instruction::Return,
        ]
    } else {
        vec![Instruction::Jump(source)]
    };
    let method = res.push_method(
        ty,
        Method::new(
            Accessibility::Public,
            sig,
            "Transfer",
            Some(make_test_method!(max_stack: 1, instructions: instructions)),
        ),
    );
    let res = executor.shared.loader.register_owned_assembly(res);
    let desc = TypeDescription::new(res, ty);
    let index = desc
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[method]))
        .unwrap();
    MethodDescription::new(
        desc,
        GenericLookup::default(),
        MethodMemberIndex::Method(index),
    )
}

fn native_replacement_check(tail: bool) {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, _) = boundary_executor(false);
    let target = native_replacement_target(&executor, tail);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
    let method = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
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
                    native_managed_call_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)), "{first:?}");
    let operation_destination = executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .return_destination
                else {
                    panic!("expected the live operation destination")
                };
                destination
            })
        })
        .unwrap();
    let mut observed_handoff_destination = false;
    let mut expected_handoff_destination = None;
    for _ in 0..24 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let current = engine.stack.execution.frame_stack.current_frame();
                    if current.state.info_handle.source.method().name == "Transfer"
                        && let Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) =
                            current.return_destination
                    {
                        expected_handoff_destination = Some(destination);
                    }
                    let result = engine.step(gc);
                    if engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .state
                        .info_handle
                        .source
                        .method()
                        .name
                        == "Target"
                    {
                        let frames = &engine.stack.execution.frame_stack.frames;
                        let target = frames.last().unwrap();
                        if tail {
                            let caller = &frames[frames.len() - 2];
                            assert!(matches!(
                                target.return_destination,
                                Some(dotnet_vm_data::FrameReturnDestination::Caller {
                                    address,
                                    ..
                                }) if address.segment == caller.segment
                                    && address.frame == caller.identity
                            ));
                            let Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) =
                                caller.return_destination
                            else {
                                panic!("declined tail caller lost its live operation destination")
                            };
                            let expected = expected_handoff_destination
                                .expect("replacement must inherit the live operation destination");
                            assert_eq!(destination, expected);
                            assert_eq!(destination.segment, operation_destination.segment);
                            assert_eq!(destination.id, operation_destination.id);
                        } else {
                            let Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) =
                                target.return_destination
                            else {
                                panic!("jmp replacement lost its live operation destination")
                            };
                            let expected = expected_handoff_destination
                                .expect("replacement must inherit the live operation destination");
                            assert_eq!(destination, expected);
                            assert_eq!(destination.segment, operation_destination.segment);
                            assert_eq!(destination.id, operation_destination.id);
                        }
                        observed_handoff_destination = true;
                    }
                    result
                })
            })
            .unwrap();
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
    assert!(
        observed_handoff_destination,
        "the replacement target must exercise its operation return destination"
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert!(matches!(
                    engine.stack.execution.evaluation_stack.stack.as_slice(),
                    [StackValue::ObjectRef(ObjectRef(Some(_)))]
                ));
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_child_tail_decline_returns_to_live_operation() {
    native_replacement_check(true);
}
#[test]
fn native_child_jmp_returns_to_native() {
    native_replacement_check(false);
}
