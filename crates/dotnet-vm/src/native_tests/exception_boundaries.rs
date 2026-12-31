use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BoundarySnapshot {
    drops: usize,
    resumes: usize,
    next: usize,
    drop_order: Vec<usize>,
}

thread_local! {
    static BOUNDARY_OBSERVATION: RefCell<BoundarySnapshot> = const {
        RefCell::new(BoundarySnapshot { drops: 0, resumes: 0, next: 0, drop_order: Vec::new() })
    };
}

struct BoundaryObservation;

impl BoundaryObservation {
    fn reset() {
        BOUNDARY_OBSERVATION
            .with(|observation| *observation.borrow_mut() = BoundarySnapshot::default());
    }

    fn snapshot() -> BoundarySnapshot {
        BOUNDARY_OBSERVATION.with(|observation| observation.borrow().clone())
    }

    fn started() -> usize {
        BOUNDARY_OBSERVATION.with(|observation| {
            let mut observation = observation.borrow_mut();
            observation.next += 1;
            observation.next
        })
    }

    fn resumed() {
        BOUNDARY_OBSERVATION.with(|observation| observation.borrow_mut().resumes += 1);
    }

    fn dropped(id: Option<usize>) {
        BOUNDARY_OBSERVATION.with(|observation| {
            let mut observation = observation.borrow_mut();
            observation.drops += 1;
            if let Some(id) = id {
                observation.drop_order.push(id);
            }
        });
    }
}

// The synchronous-throw witness has no numbered activation in the drop-order protocol.
struct BoundaryWitness(Option<usize>);

impl Drop for BoundaryWitness {
    fn drop(&mut self) {
        BoundaryObservation::dropped(self.0);
    }
}

#[test]
fn boundary_observation_is_thread_local_and_records_unwind_drops() {
    BoundaryObservation::reset();
    let id = BoundaryObservation::started();
    let other = std::thread::spawn(|| {
        assert_eq!(BoundaryObservation::snapshot(), BoundarySnapshot::default());
        let result = std::panic::catch_unwind(|| {
            let _witness = BoundaryWitness(Some(BoundaryObservation::started()));
            BoundaryObservation::resumed();
            panic!("exercise witness cleanup");
        });
        assert!(result.is_err());
        BoundaryObservation::snapshot()
    })
    .join()
    .unwrap();
    assert_eq!(
        other,
        BoundarySnapshot {
            drops: 1,
            resumes: 1,
            next: 1,
            drop_order: vec![1]
        }
    );
    assert_eq!(
        BoundaryObservation::snapshot(),
        BoundarySnapshot {
            next: id,
            ..BoundarySnapshot::default()
        }
    );
    BoundaryObservation::reset();
}

fn boundary_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let target = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let id = BoundaryObservation::started();
        let _witness = BoundaryWitness(Some(id));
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
        BoundaryObservation::resumed();
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

pub(super) fn boundary_executor(with_trace: bool) -> (Executor, TypeDescription) {
    boundary_executor_with_initializer(with_trace, false)
}

pub(super) fn boundary_executor_with_initializer(
    with_trace: bool,
    with_initializer: bool,
) -> (Executor, TypeDescription) {
    let executor = executor();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    for name in [
        "Object",
        "Exception",
        "ArgumentException",
        "NullReferenceException",
        "ArgumentOutOfRangeException",
        "AccessViolationException",
        "Enum",
        "ValueType",
        "Byte",
        "Array",
        "String",
    ] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some("System".into());
        let index = core.push_type_definition(ty);
        if name == "Object" {
            let mut signature = parameterless_i32_signature();
            signature.instance = true;
            signature.return_type = ReturnType(vec![], None);
            let mut finalizer = Method::new(
                Accessibility::Public,
                signature,
                "Finalize",
                Some(make_test_method!(max_stack: 1, instructions: vec![Instruction::Return])),
            );
            finalizer.virtual_member = true;
            core.push_method(index, finalizer);
        }
        if name == "Exception" && with_trace {
            core.push_field(
                index,
                Field::instance(
                    Accessibility::Public,
                    "_stackTraceString",
                    MemberType::Base(Box::new(BaseType::String)),
                ),
            );
        }
    }
    if with_initializer {
        let exception = core
            .enumerate_type_definitions()
            .find(|(_, ty)| ty.name == "Exception")
            .unwrap()
            .0;
        core.push_field(
            exception,
            Field::instance(
                Accessibility::Public,
                "_innerException",
                MemberType::Base(Box::new(BaseType::Object)),
            ),
        );
        let mut wrapper = TypeDefinition::new(None, "TypeInitializationException");
        wrapper.namespace = Some("System".into());
        wrapper.extends = Some(exception.into());
        core.push_type_definition(wrapper);
    }
    executor.shared.loader.register_owned_assembly(core.clone());
    core.assembly = Some(Assembly::new("mscorlib"));
    executor.shared.loader.register_owned_assembly(core);
    let ty = executor
        .shared
        .loader
        .corlib_type("System.Exception")
        .unwrap();
    BoundaryObservation::reset();
    (executor, ty)
}

#[test]
fn handler_unwind_stack_resumes_and_discards_exited_handlers() {
    use crate::stack::ops::VmStackOps;
    use dotnet_vm_data::{HandlerAddress, UnwindState, UnwindTarget, exceptions::HandlerKind};
    let (mut executor, _) = boundary_executor(false);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.current_frame_mut().state.info_handle.exceptions = vec![
                    Arc::new(boundary_section(HandlerKind::Finally, 0..1, 1..20)),
                    Arc::new(boundary_section(HandlerKind::Finally, 2..3, 3..10)),
                ];
                let state = |section_index| UnwindState {
                    exception: None,
                    target: UnwindTarget::Instruction(30 + section_index),
                    cursor: HandlerAddress {
                        frame_index: 0,
                        section_index,
                        handler_index: 0,
                    },
                };
                ctx.current_frame_mut().state.ip = 2;
                ctx.push_handler_unwind(state(1));
                ctx.current_frame_mut().state.ip = 4;
                ctx.push_handler_unwind(state(2));
                assert_eq!(ctx.resume_handler_unwind(Some((0, 5))), Some(state(2)));
                assert_eq!(ctx.resume_handler_unwind(Some((0, 15))), Some(state(1)));
                ctx.current_frame_mut().state.ip = 2;
                ctx.push_handler_unwind(state(1));
                ctx.current_frame_mut().state.ip = 4;
                ctx.push_handler_unwind(state(2));
                assert_eq!(ctx.resume_handler_unwind(Some((0, 15))), Some(state(1)));
                assert_eq!(ctx.resume_handler_unwind(Some((0, 15))), None);
                ctx.current_frame_mut().state.ip = 2;
                ctx.push_handler_unwind(state(1));
                assert_eq!(ctx.resume_handler_unwind(Some((0, 25))), None);
            })
        })
        .unwrap();
}

pub(super) fn boundary_start(executor: &mut Executor) {
    boundary_start_with(executor, boundary_body);
}

fn boundary_start_with(
    executor: &mut Executor,
    body: fn(dotnet_vm_ops::effects::VmEffects) -> dotnet_vm_ops::effects::NativeFuture,
) {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let method = substring_method(executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let target = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone();
                CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
                let mut ctx = engine.ves_context(gc);
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    body,
                )
            })
        })
        .unwrap();
    assert!(
        matches!(result, StepResult::NativeSuspended(_)),
        "{result:?}"
    );
}

pub(super) fn boundary_throw(
    executor: &mut Executor,
    exception_type: TypeDescription,
    child: Vec<ProtectedSection>,
    parent: Vec<ProtectedSection>,
) -> StepResult {
    boundary_throw_inner(executor, exception_type, child, parent, false)
}

pub(super) fn boundary_throw_inner(
    executor: &mut Executor,
    exception_type: TypeDescription,
    child: Vec<ProtectedSection>,
    parent: Vec<ProtectedSection>,
    weak: bool,
) -> StepResult {
    use crate::stack::ops::ExceptionOps;
    use dotnet_vm_ops::MemoryOps;
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.frame_stack.frames[0].state.info_handle.exceptions =
                    parent.into_iter().map(Arc::new).collect();
                ctx.frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .exceptions = child.into_iter().map(Arc::new).collect();
                ctx.frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .instructions = &[
                    Instruction::LoadConstantInt32(0),
                    Instruction::EndFinally,
                    Instruction::EndFinally,
                ];
                let exception = ctx.new_object(exception_type).unwrap();
                let exception = ctx.alloc_obj_ref(gc, exception);
                if weak {
                    ctx.shared.gc_handles.alloc(exception, GCHandleType::Weak);
                }
                ctx.throw(exception)
            })
        })
        .unwrap()
}

pub(super) fn boundary_section(
    kind: HandlerKind,
    instructions: std::ops::Range<usize>,
    handler: std::ops::Range<usize>,
) -> ProtectedSection {
    ProtectedSection {
        instructions,
        handlers: vec![Handler {
            instructions: handler,
            kind,
        }],
    }
}

pub(super) fn boundary_handle(executor: &mut Executor, endfinally: bool) -> StepResult {
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                if endfinally {
                    engine.step(gc)
                } else {
                    engine.ves_context(gc).handle_exception()
                }
            })
        })
        .unwrap()
}

fn capturing_boundary_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let target = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            let _source = vm.pop_string()?;
        }
        let result = fx
            .try_call(dotnet_vm_ops::effects::NativeCall {
                method: target,
                generics: GenericLookup::default(),
                arguments: Vec::new(),
            })
            .await;
        let Err(dotnet_vm_ops::effects::NativeFailure::Managed(exception)) = result else {
            panic!("expected captured exception");
        };
        BoundaryObservation::resumed();
        fx.yield_now().await?;
        Err(dotnet_vm_ops::effects::NativeFailure::Managed(exception))
    })
}

#[test]
fn native_capture_filters_and_child_cleanup_precede_outer_search() {
    use crate::stack::ops::ExceptionOps;
    let (mut executor, ty) = boundary_executor(false);
    boundary_start_with(&mut executor, capturing_boundary_body);
    let child = vec![
        boundary_section(HandlerKind::Filter { clause_offset: 1 }, 0..1, 1..2),
        boundary_section(HandlerKind::Finally, 0..1, 1..2),
        boundary_section(HandlerKind::Fault, 0..2, 2..3),
    ];
    let parent = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw_inner(&mut executor, ty, child, parent, true),
        StepResult::Exception
    );
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                assert_eq!(engine.stack.execution.frame_stack.len(), 2);
                assert_eq!(engine.ves_context(gc).endfilter(0), StepResult::Exception);
            })
        })
        .unwrap();
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    for ip in [1, 2] {
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    assert_eq!(
                        engine.stack.execution.frame_stack.current_frame().state.ip,
                        ip
                    );
                    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
                })
            })
            .unwrap();
        let result = boundary_handle(&mut executor, true);
        assert_eq!(
            result,
            if ip == 1 {
                StepResult::Continue
            } else {
                StepResult::Yield
            }
        );
    }
    executor.perform_full_gc().unwrap();
    assert_eq!(resume(&mut executor), StepResult::Yield);
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
    executor.perform_full_gc().unwrap();
    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                let original = unsafe { engine.stack.shared.gc_handles.get(0) }.unwrap().0;
                assert!(original.0.is_some(), "captured exception was collected");
                assert_eq!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .exception_stack
                        .last(),
                    Some(&original)
                );
                assert_eq!(engine.ves_context(gc).endfilter(0), StepResult::Exception);
            })
        })
        .unwrap();
    let result = boundary_handle(&mut executor, false);
    assert!(matches!(result, StepResult::MethodThrew(_)), "{result:?}");
}

#[test]
fn native_capture_initializer_does_not_wrap_before_reply() {
    let (mut executor, ty) = boundary_executor(false);
    boundary_start_with(&mut executor, capturing_boundary_body);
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
                    .is_cctor = true;
            })
        })
        .unwrap();
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], vec![]),
        StepResult::Yield
    );
    assert_eq!(resume(&mut executor), StepResult::Yield);
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
    let StepResult::MethodThrew(exception) = resume(&mut executor) else {
        panic!("expected the captured exception");
    };
    assert_eq!(exception.type_name, "System.Exception");
}

fn capturing_success_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let target = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        let result = fx
            .try_call(dotnet_vm_ops::effects::NativeCall {
                method: target,
                generics: GenericLookup::default(),
                arguments: Vec::new(),
            })
            .await?;
        assert!(matches!(
            result,
            dotnet_vm_ops::effects::NativeValue::Value(_)
        ));
        BoundaryObservation::resumed();
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn native_capture_child_handler_returns_normally() {
    let (mut executor, ty) = boundary_executor(false);
    boundary_start_with(&mut executor, capturing_success_body);
    let child = vec![boundary_section(HandlerKind::Catch(ty.into()), 0..1, 1..2)];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, vec![]),
        StepResult::Exception
    );
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                assert_eq!(ctx.frame_stack.len(), 2);
                ctx.pop();
                ctx.push(StackValue::Int32(0));
                assert!(matches!(
                    ctx.handle_return(),
                    StepResult::NativeSuspended(_)
                ));
            })
        })
        .unwrap();
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
}

#[test]
fn native_capture_child_catch_preserves_interrupted_handler() {
    use dotnet_vm_data::{HandlerAddress, UnwindState, UnwindTarget, exceptions::HandlerKind};
    let (mut executor, ty) = boundary_executor(false);
    fn ambient<'gc>() -> UnwindState<'gc> {
        UnwindState {
            exception: None,
            target: UnwindTarget::Instruction(2),
            cursor: HandlerAddress {
                frame_index: 0,
                section_index: 0,
                handler_index: 0,
            },
        }
    }
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                engine.stack.execution.exception_mode = ExceptionState::ExecutingHandler(ambient());
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame_mut()
                    .state
                    .ip = 1;
            })
        })
        .unwrap();
    boundary_start_with(&mut executor, capturing_success_body);
    let child = vec![boundary_section(HandlerKind::Catch(ty.into()), 0..1, 1..2)];
    assert_eq!(
        boundary_throw(
            &mut executor,
            ty,
            child,
            vec![boundary_section(HandlerKind::Finally, 0..1, 1..3)],
        ),
        StepResult::Exception
    );
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.pop();
                ctx.push(StackValue::Int32(0));
                assert!(matches!(
                    ctx.handle_return(),
                    StepResult::NativeSuspended(_)
                ));
                assert_eq!(
                    *ctx.exception_mode,
                    ExceptionState::ExecutingHandler(ambient())
                );
            })
        })
        .unwrap();
    assert_eq!(resume(&mut executor), StepResult::Continue);
}

fn capturing_synchronous_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let (source, start, length) = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            let source = vm.pop_string()?;
            let start = vm.with(|region| region.root(StackValue::Int32(-1)))??;
            let length = vm.with(|region| region.root(StackValue::Int32(1)))??;
            (source, start, length)
        };
        let Err(dotnet_vm_ops::effects::NativeFailure::Managed(exception)) = fx
            .try_call(dotnet_vm_ops::effects::NativeCall {
                method,
                generics: GenericLookup::default(),
                arguments: vec![source, start, length],
            })
            .await
        else {
            panic!("expected captured synchronous exception")
        };
        BoundaryObservation::resumed();
        Err(dotnet_vm_ops::effects::NativeFailure::Managed(exception))
    })
}

#[test]
fn native_capture_intrinsic_throw_precedes_outer_filter() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, _) = boundary_executor(false);
    let method = substring_method(&executor, true);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method.clone()));
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .exceptions = vec![Arc::new(boundary_section(
                    HandlerKind::Filter { clause_offset: 1 },
                    0..1,
                    1..2,
                ))];
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    capturing_synchronous_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::NativeSuspended(_)));
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
    executor.perform_full_gc().unwrap();
    let mut filtering = false;
    for _ in 0..8 {
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        filtering = executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    matches!(
                        engine.stack.execution.exception_mode,
                        ExceptionState::Filtering(_)
                    )
                })
            })
            .unwrap();
        if filtering {
            break;
        }
    }
    assert!(
        filtering,
        "captured exception did not resume outer filter search"
    );
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
}

fn capturing_handled_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let target = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        assert!(matches!(
            fx.try_call(dotnet_vm_ops::effects::NativeCall {
                method: target,
                generics: GenericLookup::default(),
                arguments: Vec::new(),
            })
            .await,
            Err(dotnet_vm_ops::effects::NativeFailure::Managed(_))
        ));
        BoundaryObservation::resumed();
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn native_capture_destination_does_not_match_a_stale_same_depth_frame() {
    use crate::stack::ops::VesInternals;
    let (mut executor, _) = boundary_executor(false);
    boundary_start_with(&mut executor, capturing_success_body);

    let boundary = executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                engine
                    .stack
                    .execution
                    .call_state
                    .native
                    .iter()
                    .rev()
                    .find(|work| matches!(work.activity, NativeActivity::Calling(_)))
                    .map(|work| (work.caller_frame, work.caller_depth))
            })
        })
        .unwrap();
    let (caller, caller_depth) = boundary.expect("capturing child call must install its boundary");

    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let execution = &mut engine.stack.execution;
                let caller_index = execution
                    .frame_stack
                    .frames
                    .iter()
                    .position(|frame| {
                        frame.segment == caller.segment && frame.identity == caller.frame
                    })
                    .expect("native caller frame must remain active");
                let depth = execution.frame_stack.len();
                let info = execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .clone();
                let replacement = execution.frame_stack.install_frame(
                    BasePointer::default(),
                    info,
                    Default::default(),
                    Default::default(),
                    None,
                );
                let recycled = execution.frame_stack.pop().unwrap();
                drop(recycled);
                assert_ne!(replacement, caller.frame);
                assert_eq!(execution.frame_stack.len(), depth);

                let ctx = engine.ves_context(gc);
                assert!(ctx.native_capture_at(caller).is_some());
                assert_eq!(caller_index + 1, caller_depth);
                assert_eq!(
                    ctx.native_capture_at(dotnet_vm_data::FrameAddress {
                        segment: caller.segment,
                        frame: replacement,
                    }),
                    None,
                    "a different frame identity at the same depth is not a capture boundary"
                );
                drop(ctx);
                engine.cleanup_native_execution();
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_capture_inside_filter_restores_outer_exception() {
    use crate::stack::ops::ExceptionOps;
    use dotnet_vm_ops::{
        MemoryOps,
        effects::{NativeDispatchMode, NativeIntrinsicHost},
    };
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let parent = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], parent),
        StepResult::Exception
    );
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                assert!(matches!(*ctx.exception_mode, ExceptionState::Filtering(_)));
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    capturing_handled_body,
                )
            })
        })
        .unwrap();
    assert!(
        matches!(result, StepResult::NativeSuspended(_)),
        "{result:?}"
    );
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let exception = ctx.new_object(ty).unwrap();
                let exception = ctx.alloc_obj_ref(gc, exception);
                ctx.throw(exception)
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Yield);
    executor.perform_full_gc().unwrap();
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                assert!(matches!(*ctx.exception_mode, ExceptionState::Filtering(_)));
                ctx.pop();
                assert_eq!(ctx.endfilter(1), StepResult::Exception);
            })
        })
        .unwrap();
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
}

/// C# cannot put a filter inside a fault block whose handler can be observed, so no fixture
/// covers this.
#[test]
fn exception_leaving_filter_runs_enclosing_fault_once() {
    use crate::stack::ops::ExceptionOps;
    use dotnet_vm_ops::MemoryOps;
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let parent = vec![
        boundary_section(HandlerKind::Filter { clause_offset: 1 }, 0..1, 1..2),
        boundary_section(HandlerKind::Fault, 0..2, 2..3),
    ];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], parent),
        StepResult::Exception
    );
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let ExceptionState::Filtering(filter) = *ctx.exception_mode else {
                    panic!("{:?}", ctx.exception_mode);
                };
                let second = ctx.new_object(ty).unwrap();
                let second = ctx.alloc_obj_ref(gc, second);
                assert_eq!(ctx.throw(second), StepResult::Exception);
                // The fault block runs for the exception that the filter was asked about.
                let ExceptionState::ExecutingHandler(unwind) = *ctx.exception_mode else {
                    panic!("{:?}", ctx.exception_mode);
                };
                assert_eq!(unwind.exception, Some(filter.exception));
                assert_eq!(ctx.frame_stack.active_filter(), None);
                assert_eq!(ctx.frame_stack.len(), 1);
                assert_eq!(ctx.frame_stack.current_frame().state.ip, 2);
                let result = ctx.endfinally();
                assert!(matches!(result, StepResult::MethodThrew(_)), "{result:?}");
            })
        })
        .unwrap();
}

#[test]
fn native_boundary_unhandled_runs_child_cleanup() {
    let (mut executor, ty) = boundary_executor(true);
    boundary_start(&mut executor);
    let sections = vec![
        boundary_section(HandlerKind::Finally, 0..1, 1..2),
        boundary_section(HandlerKind::Fault, 0..2, 2..3),
    ];
    assert_eq!(
        boundary_throw(&mut executor, ty, sections, vec![]),
        StepResult::Exception
    );
    for ip in [1, 2] {
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    assert!(matches!(
                        engine.stack.execution.exception_mode,
                        ExceptionState::ExecutingHandler(_)
                    ));
                    assert_eq!(
                        engine.stack.execution.frame_stack.current_frame().state.ip,
                        ip
                    );
                    assert_eq!(engine.stack.execution.call_state.native.len(), 1);
                })
            })
            .unwrap();
        assert_eq!(BoundaryObservation::snapshot().drops, 0);
        let result = boundary_handle(&mut executor, true);
        if ip == 1 {
            assert_eq!(result, StepResult::Continue);
        } else {
            let StepResult::MethodThrew(exception) = result else {
                panic!("{result:?}")
            };
            let trace = exception.stack_trace.unwrap();
            assert_eq!(trace.matches("[Native 1]").count(), 1, "{trace}");
            assert!(
                trace.contains("Substring") && trace.contains("in IP 0"),
                "{trace}"
            );
        }
    }
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
}

#[test]
fn native_boundary_outer_handler_runs_after_child_cleanup() {
    let (mut executor, ty) = boundary_executor(true);
    boundary_start(&mut executor);
    let child = vec![
        boundary_section(HandlerKind::Finally, 0..1, 1..2),
        boundary_section(HandlerKind::Fault, 0..2, 2..3),
    ];
    let parent = vec![boundary_section(HandlerKind::Catch(ty.into()), 0..1, 1..2)];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, parent),
        StepResult::Exception
    );
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    for ip in [1, 2] {
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    assert_eq!(engine.stack.execution.frame_stack.len(), 2);
                    assert_eq!(
                        engine.stack.execution.frame_stack.current_frame().state.ip,
                        ip
                    );
                })
            })
            .unwrap();
        assert_eq!(BoundaryObservation::snapshot().drops, 0);
        assert_eq!(boundary_handle(&mut executor, true), StepResult::Continue);
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    1
                );
                assert!(engine.stack.execution.call_state.native.is_empty());
            })
        })
        .unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
}

#[test]
fn native_boundary_inner_handler_keeps_parent_alive() {
    let (mut executor, ty) = boundary_executor(true);
    boundary_start(&mut executor);
    let child = vec![boundary_section(HandlerKind::Catch(ty.into()), 0..1, 1..2)];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, vec![]),
        StepResult::Exception
    );
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().drops, 0);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                assert_eq!(ctx.frame_stack.len(), 2);
                assert_eq!(ctx.call_state.native.len(), 1);
                ctx.pop();
                ctx.push(StackValue::Int32(0));
                assert!(matches!(
                    ctx.handle_return(),
                    StepResult::NativeSuspended(_)
                ));
            })
        })
        .unwrap();
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
}

#[test]
fn native_boundary_filter_search_precedes_cleanup() {
    use crate::stack::ops::ExceptionOps;
    let (mut executor, ty) = boundary_executor(true);
    boundary_start(&mut executor);
    let child = vec![boundary_section(HandlerKind::Finally, 0..1, 1..2)];
    let parent = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, parent),
        StepResult::Exception
    );
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert_eq!(BoundaryObservation::snapshot().drops, 0);
                assert_eq!(BoundaryObservation::snapshot().resumes, 0);
                assert_eq!(engine.ves_context(gc).endfilter(1), StepResult::Exception);
            })
        })
        .unwrap();
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().drops, 0);
    assert_eq!(boundary_handle(&mut executor, true), StepResult::Continue);
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
}

#[test]
fn native_boundary_stack_trace_and_cleanup_for_nested_calls() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, ty) = boundary_executor(true);
    boundary_start(&mut executor);
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    boundary_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::NativeSuspended(_)));
    let result = boundary_throw(&mut executor, ty, vec![], vec![]);
    let StepResult::MethodThrew(exception) = result else {
        panic!("{result:?}")
    };
    let trace = exception.stack_trace.unwrap();
    let first = trace.find("[Native 2]").unwrap();
    let second = trace.find("[Native 1]").unwrap();
    assert!(first < second, "{trace}");
    assert_eq!(trace.matches("[Native ").count(), 2, "{trace}");
    assert_eq!(BoundaryObservation::snapshot().drops, 2);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
}

#[test]
fn native_boundary_survives_exception_in_outer_filter() {
    use crate::stack::ops::ExceptionOps;
    use dotnet_vm_data::exceptions::{Handler, HandlerKind, ProtectedSection};
    use dotnet_vm_ops::MemoryOps;
    let (mut executor, ty) = boundary_executor(true);
    boundary_start(&mut executor);
    let parent = vec![ProtectedSection {
        instructions: 0..1,
        handlers: vec![
            Handler {
                instructions: 1..2,
                kind: HandlerKind::Filter { clause_offset: 1 },
            },
            Handler {
                instructions: 1..2,
                kind: HandlerKind::Catch(ty.into()),
            },
        ],
    }];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], parent),
        StepResult::Exception
    );
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let mut info = ctx.frame_stack.current_frame().state.info_handle.clone();
                info.exceptions.clear();
                let top = ctx.top_of_stack();
                ctx.frame_stack.push_frame(
                    BasePointer {
                        arguments: top,
                        locals: top,
                        stack: top,
                    },
                    info,
                    Default::default(),
                    Default::default(),
                );
                let exception = ctx.new_object(ty).unwrap();
                let exception = ctx.alloc_obj_ref(gc, exception);
                ctx.throw(exception)
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().drops, 0);
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
}

#[test]
fn native_boundary_cleanup_survives_collection() {
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let child = vec![boundary_section(HandlerKind::Finally, 0..1, 1..2)];
    let parent = vec![boundary_section(HandlerKind::Catch(ty.into()), 0..1, 1..2)];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, parent),
        StepResult::Exception
    );
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    executor.perform_full_gc().unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 0);
    assert_eq!(boundary_handle(&mut executor, true), StepResult::Continue);
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
}

fn boundary_synchronous_throw_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let _witness = BoundaryWitness(None);
        let (source, start, length) = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            let source = vm.pop_string()?;
            let start = vm.with(|region| region.root(StackValue::Int32(-1)))??;
            let length = vm.with(|region| region.root(StackValue::Int32(1)))??;
            (source, start, length)
        };
        fx.call(dotnet_vm_ops::effects::NativeCall {
            method,
            generics: GenericLookup::default(),
            arguments: vec![source, start, length],
        })
        .await?;
        BoundaryObservation::resumed();
        Ok(())
    })
}

#[test]
fn native_boundary_synchronous_throw_reaches_caller_handler() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, _) = boundary_executor(false);
    let ty = executor
        .shared
        .loader
        .corlib_type("System.ArgumentOutOfRangeException")
        .unwrap();
    let method = substring_method(&executor, true);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method.clone()));
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .exceptions = vec![Arc::new(boundary_section(
                    HandlerKind::Catch(ty.into()),
                    0..1,
                    1..2,
                ))];
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    boundary_synchronous_throw_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::NativeSuspended(_)));
    for _ in 0..4 {
        let result = resume(&mut executor);
        assert_eq!(result, StepResult::Continue);
        if BoundaryObservation::snapshot().drops == 1 {
            break;
        }
    }
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    1
                );
                assert!(engine.stack.execution.call_state.native.is_empty());
            })
        })
        .unwrap();
}

#[test]
fn native_call_in_filter_does_not_reply_to_suspended_call() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, ty) = boundary_executor(true);
    boundary_start(&mut executor);
    let parent = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], parent),
        StepResult::Exception
    );
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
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
    assert!(
        matches!(result, StepResult::NativeSuspended(_)),
        "{result:?}"
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let active = &engine.stack.execution.call_state.native;
                assert_eq!(active.len(), 1);
                assert!(active[0].parent_destination.is_none());
                assert_eq!(engine.stack.execution.call_state.suspended_native.len(), 1);
            })
        })
        .unwrap();
    collect(&mut executor);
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
            arena.mutate_root(|gc, engine| {
                use crate::stack::ops::ExceptionOps;
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.call_state.suspended_native.len(), 1);
                assert_eq!(engine.ves_context(gc).endfilter(1), StepResult::Exception);
                assert_eq!(engine.stack.execution.call_state.native.len(), 1);
                assert!(
                    engine
                        .stack
                        .execution
                        .call_state
                        .suspended_native
                        .is_empty()
                );
            })
        })
        .unwrap();
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
}

pub(super) fn enqueue_test_finalizer(executor: &mut Executor) {
    use dotnet_vm_ops::MemoryOps;
    let ty = executor.shared.loader.corlib_type("System.Object").unwrap();
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let ctx = engine.ves_context(gc);
                let object = ctx.new_object(ty).unwrap();
                let object = ctx.alloc_obj_ref(gc, object);
                engine
                    .stack
                    .local
                    .heap
                    .pending_finalization
                    .borrow_mut()
                    .push(object);
            })
        })
        .unwrap();
}

/// A short weak handle in arena A that targets a finalizable object arena B owns must be
/// cleared by the collection that finds the object unreachable, whichever arena finalizes first.
///
/// The coordinator runs the arenas' `Finalize` commands concurrently and B's resurrects the
/// object. The hook holds A's own `Finalize` back until B has finished, which is the order that
/// used to leave A's handle alive; the `ClearWeak` phase before `Finalize` makes it irrelevant.
#[cfg(feature = "multithreading")]
#[test]
fn foreign_short_weak_handle_clears_before_the_owner_finalizes() {
    use crate::{
        gc::coordinator::GcCycleGuard,
        test_utils::{
            foreign_reference::{decode_reference, encode_reference},
            worker::Worker,
        },
        threading::{FINALIZE_TEST_HOOK, FinalizeStage, ThreadManagerOps},
    };
    use dotnet_utils::gc::GCHandleType;
    use dotnet_vm_ops::MemoryOps;
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };

    /// Uninstalls the hook even when an assertion fails, so other tests are unaffected.
    struct HookGuard;
    impl Drop for HookGuard {
        fn drop(&mut self) {
            *FINALIZE_TEST_HOOK.lock().unwrap() = None;
        }
    }

    let (mut a, ty) = boundary_executor(false);
    let state = Arc::clone(&a.shared);
    let a_thread = thread::current().id();

    let (ptr_tx, ptr_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let b_state = Arc::clone(&state);
    let owner = thread::spawn(move || {
        let mut b = Executor::new(Arc::clone(&b_state));
        let id = b.thread_id;
        let storage = b
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let ctx = engine.ves_context(gc);
                    let object = ctx.new_object(ty).unwrap();
                    let object = ctx.alloc_obj_ref(gc, object);
                    // `System.Object` itself never counts as finalizable; mark the instance the
                    // way the resolver would for a type that overrides `Finalize`.
                    object.as_object_mut(gc, |instance| instance.has_finalizer = true);
                    ctx.register_new_object(&object);
                    assert_eq!(
                        engine.stack.local.heap.finalization_queue.borrow().len(),
                        1,
                        "the object must be registered for finalization"
                    );
                    encode_reference(object)
                })
            })
            .unwrap();
        ptr_tx.send((id, thread::current().id(), storage)).unwrap();
        // Park at real safe points so the coordinator can stop and command this arena.
        loop {
            b_state
                .thread_manager
                .safe_point(id, &b_state.gc_coordinator);
            match stop_rx.recv_timeout(Duration::from_millis(1)) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                _ => break,
            }
        }
    });
    let owner = Worker::new(owner, stop_tx);
    let (b_id, b_thread, storage) = ptr_rx
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
        .unwrap();
    assert_ne!(a.thread_id, b_id);

    a.with_arena(|arena| {
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the engine is the live root for this mutation.
            let gc = unsafe { test_gc_handle(gc, engine) };
            let object = decode_reference(storage, gc);
            assert_eq!(
                engine
                    .stack
                    .shared
                    .gc_handles
                    .alloc(object, GCHandleType::Weak),
                0
            );
        })
    })
    .unwrap();

    let owner_finalized = Arc::new(AtomicBool::new(false));
    let _hook = HookGuard;
    *FINALIZE_TEST_HOOK.lock().unwrap() = Some(Arc::new({
        let owner_finalized = Arc::clone(&owner_finalized);
        move |stage| {
            let me = thread::current().id();
            if me == b_thread && stage == FinalizeStage::After {
                owner_finalized.store(true, Ordering::Release);
            } else if me == a_thread && stage == FinalizeStage::Before {
                let deadline =
                    Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(30));
                while !owner_finalized.load(Ordering::Acquire) {
                    assert!(Instant::now() < deadline, "the owner never finalized");
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }));

    let coordinator = Arc::clone(&state.gc_coordinator);
    let session = coordinator.begin_collection().expect("idle coordinator");
    let stw = state.thread_manager.request_stop_the_world();
    let mut cycle = GcCycleGuard::new(session, stw);
    cycle.collect_all_arenas(a.thread_id);
    drop(cycle);
    assert!(
        owner_finalized.load(Ordering::Acquire),
        "the hook must have forced the owner to finalize"
    );

    let cleared = a
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let handles = &engine.stack.shared.gc_handles;
                let cleared =
                    // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                    unsafe { handles.get(0) }.is_none_or(|(object, _)| object.0.is_none());
                // The object is resurrected into B's finalization queue when the bug is present;
                // drop the slot so nothing reads it after the owner goes away.
                handles.free(0);
                cleared
            })
        })
        .unwrap();
    owner.finish().unwrap();
    assert!(
        cleared,
        "a short weak handle to an unreachable object survived because its owner finalized first"
    );
}

#[test]
fn finalizer_preserves_filter_and_suspended_native_context() {
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let parent = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], parent),
        StepResult::Exception
    );
    enqueue_test_finalizer(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::None
                ));
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                let caller = engine.stack.parked_finalizer_caller.as_ref().unwrap();
                assert!(matches!(
                    caller.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                assert_eq!(caller.call_state.suspended_native.len(), 1);
            })
        })
        .unwrap();
    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                use crate::stack::ops::ExceptionOps;
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                assert_eq!(engine.ves_context(gc).endfilter(1), StepResult::Exception);
            })
        })
        .unwrap();
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
}

#[test]
fn finalizer_exception_cannot_reach_interrupted_handler() {
    use dotnet_vm_ops::MemoryOps;
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let child = vec![boundary_section(HandlerKind::Finally, 0..1, 1..2)];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, vec![]),
        StepResult::Exception
    );
    enqueue_test_finalizer(&mut executor);
    let caller_identity = executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                (
                    engine.stack.thread_id.get(),
                    engine.stack.local.managed_threads.current_id(),
                )
            })
        })
        .unwrap();
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::ExecutingHandler(_)
                ));
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                let mut ctx = engine.ves_context(gc);
                let exception = ctx.new_object(ty).unwrap();
                let exception = ctx.alloc_obj_ref(gc, exception);
                ctx.push(StackValue::ObjectRef(exception));
                ctx.frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .instructions = &[Instruction::Throw];
                engine.step(gc)
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::MethodThrew(_)), "{result:?}");
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(engine.stack.parked_finalizer_caller.is_none());
                assert_eq!(
                    crate::stack::ThreadOps::thread_id(&engine.ves_context(gc)),
                    caller_identity.0
                );
                assert_eq!(
                    engine.stack.local.managed_threads.current_id(),
                    caller_identity.1
                );
                assert_eq!(engine.stack.thread_id.get(), caller_identity.0);
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::ExecutingHandler(_)
                ));
                assert_eq!(engine.stack.execution.frame_stack.len(), 2);
                assert_eq!(engine.stack.execution.call_state.native.len(), 1);
                assert!(!engine.stack.local.heap.processing_finalizer.get());
            })
        })
        .unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 0);
}

#[test]
fn finalizer_host_failure_does_not_drain_the_interrupted_native_activation() {
    for stepped in [false, true] {
        let (mut executor, _) = boundary_executor(false);
        boundary_start(&mut executor);
        enqueue_test_finalizer(&mut executor);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let id = engine.stack.execution.call_state.native.last().unwrap().id;
                    assert_eq!(
                        engine.admit_pending_finalizer(gc, false).unwrap(),
                        crate::dispatch::FinalizerAdmission::Installed
                    );
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame_mut()
                        .state
                        .info_handle
                        .instructions = &[Instruction::Pop];
                    let outcome = if stepped {
                        engine.step_outcome(gc)
                    } else {
                        engine.run_outcome(gc)
                    };
                    assert!(matches!(
                        outcome,
                        crate::dispatch::DriverOutcome::HostFailure(_)
                    ));
                    assert!(engine.stack.parked_finalizer_caller.is_none());
                    assert_eq!(
                        engine.stack.execution.call_state.native.last().unwrap().id,
                        id
                    );
                })
            })
            .unwrap();
    }
}

#[test]
fn finalizer_segment_resolves_parked_homes_and_preserves_serials() {
    use dotnet_value::pointer::{ManagedPtrResolver, frame_home_window};
    let (mut executor, _) = boundary_executor(false);
    enqueue_test_finalizer(&mut executor);
    let serial = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let caller_identity = crate::stack::ThreadOps::thread_id(&engine.ves_context(gc));
                let caller_managed = engine.stack.local.managed_threads.current_id();
                let frames = &mut engine.stack.execution.frame_stack;
                let serial = frames.issue_home_serial();
                let block = dotnet_value::layout::FieldLayoutManager {
                    fields: Default::default(),
                    total_size: 8,
                    alignment: 1,
                    gc_desc: Default::default(),
                    has_ref_fields: false,
                };
                let layout = dotnet_vm_data::frame_homes::FrameHomeLayout::new(
                    block,
                    Box::new([]),
                    Box::new([]),
                );
                frames.current_frame_mut().homes =
                    dotnet_vm_data::frame_homes::FrameHomes::allocate(Arc::new(layout), serial)
                        .unwrap();
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                #[cfg(not(feature = "multithreading"))]
                {
                    assert_ne!(
                        crate::stack::ThreadOps::thread_id(&engine.ves_context(gc)),
                        caller_identity
                    );
                    assert_ne!(
                        engine.stack.local.managed_threads.current_id(),
                        caller_managed
                    );
                }
                #[cfg(feature = "multithreading")]
                {
                    assert_eq!(
                        crate::stack::ThreadOps::thread_id(&engine.ves_context(gc)),
                        caller_identity
                    );
                    assert_eq!(
                        engine.stack.local.managed_threads.current_id(),
                        caller_managed
                    );
                }
                let next = engine.stack.execution.frame_stack.issue_home_serial();
                assert!(next.get() > serial.get());
                let ctx = engine.ves_context(gc);
                assert!(ctx.frame_home_block(serial).is_some());
                assert!(frame_home_window(&ctx, serial, 0, 8).is_ok());
                assert!(frame_home_window(&ctx, serial, 8, 1).is_err());
                (serial, next, caller_identity, caller_managed)
            })
        })
        .unwrap();
    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let next = engine.stack.execution.frame_stack.issue_home_serial();
                assert!(next.get() > serial.1.get());
                assert!(engine.ves_context(gc).frame_home_block(serial.0).is_some());
                assert_eq!(
                    crate::stack::ThreadOps::thread_id(&engine.ves_context(gc)),
                    serial.2
                );
                assert_eq!(engine.stack.local.managed_threads.current_id(), serial.3);
            })
        })
        .unwrap();
}

#[test]
fn native_call_in_handler_preserves_ambient_unwind() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let child = vec![boundary_section(HandlerKind::Finally, 0..1, 1..2)];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, vec![]),
        StepResult::Exception
    );
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::ExecutingHandler(_)
                ));
                let mut ctx = engine.ves_context(gc);
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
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
    assert!(
        matches!(result, StepResult::NativeSuspended(_)),
        "{result:?}"
    );
    collect(&mut executor);
    for _ in 0..16 {
        let result = resume(&mut executor);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.len() == 1)
            })
            .unwrap()
        {
            break;
        }
    }
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                use crate::stack::ops::ExceptionOps;
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::ExecutingHandler(_)
                ));
                assert_eq!(engine.stack.execution.call_state.native.len(), 1);
                assert_eq!(
                    engine.ves_context(gc).endfinally(),
                    StepResult::MethodThrew(ManagedException {
                        type_name: "System.Exception".into(),
                        message: None,
                        stack_trace: None
                    })
                );
            })
        })
        .unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
}

#[test]
fn native_activations_follow_nested_filter_segments() {
    use crate::stack::ops::ExceptionOps;
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let outer = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], outer),
        StepResult::Exception
    );
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    boundary_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::NativeSuspended(_)));
    // A filter cannot contain protected regions (ECMA-335 I.12.4.2.7), so the nested filter
    // belongs to the method the first filter called, and a second native call below it throws.
    let nested = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let ctx = engine.ves_context(gc);
                let frames = &mut ctx.frame_stack.frames;
                assert_eq!(frames.len(), 2);
                frames[1].state.info_handle.exceptions = nested.into_iter().map(Arc::new).collect();
            })
        })
        .unwrap();
    let inner_method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    inner_method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    boundary_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::NativeSuspended(_)));
    let outer = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], outer),
        StepResult::Exception
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let calls = &engine.stack.execution.call_state;
                // The first filter parked A; the nested filter parks the call below its owner (C).
                // B, the call the first filter made, stays active.
                assert_eq!(calls.suspended_native.len(), 2);
                assert_eq!(calls.native.len(), 1);
                assert_eq!(BoundaryObservation::snapshot().drops, 0);
            })
        })
        .unwrap();
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert_eq!(engine.ves_context(gc).endfilter(0), StepResult::Exception);
                assert_eq!(engine.stack.execution.call_state.suspended_native.len(), 1);
                assert_eq!(engine.stack.execution.call_state.native.len(), 2);
                assert_eq!(BoundaryObservation::snapshot().drops, 0);
            })
        })
        .unwrap();
    assert!(matches!(
        boundary_handle(&mut executor, false),
        StepResult::MethodThrew(_)
    ));
    assert_eq!(BoundaryObservation::snapshot().drops, 3);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
}

#[test]
fn abort_retires_suspended_native_frames() {
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let parent = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], parent),
        StepResult::Exception
    );
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.call_state.suspended_native.is_empty());
                assert!(execution.frame_stack.suspended_filters().is_empty());
            })
        })
        .unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
}

#[test]
fn finalizer_native_ids_remain_monotonic_across_segments() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let (mut executor, _) = boundary_executor(false);
    boundary_start(&mut executor);
    enqueue_test_finalizer(&mut executor);
    let method = substring_method(&executor, true);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                let mut ctx = engine.ves_context(gc);
                ctx.frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .instructions = &[Instruction::NoOperation, Instruction::Return];
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                assert_eq!(
                    ctx.start_native(
                        method,
                        NativeDispatchMode::Call,
                        &GenericLookup::default(),
                        None,
                        Some(native_test_fallback),
                        native_test_body
                    ),
                    StepResult::Yield
                );
                assert_eq!(ctx.call_state.last_native_id, 2);
            })
        })
        .unwrap();
    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    // The test body returns a string, so discard it before the void finalizer returns.
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.ves_context(gc).pop();
            })
        })
        .unwrap();
    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.parked_finalizer_caller.is_none());
                assert_eq!(engine.stack.execution.call_state.last_native_id, 2);
                assert_eq!(engine.stack.execution.call_state.native.len(), 1);
            })
        })
        .unwrap();
}

#[test]
fn finalizer_exception_cannot_enter_interrupted_filter() {
    use dotnet_vm_ops::MemoryOps;
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let parent = vec![boundary_section(
        HandlerKind::Filter { clause_offset: 1 },
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, vec![], parent),
        StepResult::Exception
    );
    enqueue_test_finalizer(&mut executor);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                let mut ctx = engine.ves_context(gc);
                let exception = ctx.new_object(ty).unwrap();
                let exception = ctx.alloc_obj_ref(gc, exception);
                ctx.push(StackValue::ObjectRef(exception));
                ctx.frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .instructions = &[Instruction::Throw];
                engine.step(gc)
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::MethodThrew(_)), "{result:?}");
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
                assert_eq!(engine.stack.execution.call_state.suspended_native.len(), 1);
                assert_eq!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .suspended_frames()
                        .count(),
                    1
                );
                assert!(!engine.stack.local.heap.processing_finalizer.get());
            })
        })
        .unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 0);
}

#[test]
fn finalizer_frame_preserves_existing_exit_value() {
    let (mut executor, _) = boundary_executor(false);
    enqueue_test_finalizer(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.stack.execution.frame_stack.clear();
                engine
                    .stack
                    .execution
                    .evaluation_stack
                    .push(StackValue::Int32(42));
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                assert_eq!(engine.step(gc), StepResult::Continue);
                assert!(engine.stack.execution.frame_stack.is_empty());
                assert!(matches!(
                    engine.stack.execution.evaluation_stack.stack.as_slice(),
                    [StackValue::Int32(42)]
                ));
                assert_eq!(engine.step(gc), StepResult::Return);
            })
        })
        .unwrap();
}

#[test]
fn abort_drops_suspended_children_before_active_parent() {
    use crate::stack::ops::ExceptionOps;
    use dotnet_vm_ops::{
        MemoryOps,
        effects::{NativeDispatchMode, NativeIntrinsicHost},
    };
    let (mut executor, ty) = boundary_executor(false);
    boundary_start(&mut executor);
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    boundary_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::NativeSuspended(_)));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.frame_stack.frames[1].state.info_handle.exceptions = vec![Arc::new(
                    boundary_section(HandlerKind::Filter { clause_offset: 1 }, 0..1, 1..2),
                )];
                let exception = ctx.new_object(ty).unwrap();
                let exception = ctx.alloc_obj_ref(gc, exception);
                assert_eq!(ctx.throw(exception), StepResult::Exception);
                assert_eq!(ctx.call_state.native.len(), 1);
                assert_eq!(ctx.call_state.suspended_native.len(), 1);
            })
        })
        .unwrap();
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    assert_eq!(BoundaryObservation::snapshot().drop_order, [2, 1]);
}

#[test]
fn abort_cleans_finalizer_and_parked_caller() {
    let (mut executor, _) = boundary_executor(false);
    boundary_start(&mut executor);
    enqueue_test_finalizer(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                assert!(engine.stack.local.heap.processing_finalizer.get());
            })
        })
        .unwrap();
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.parked_finalizer_caller.is_none());
                assert!(!engine.stack.local.heap.processing_finalizer.get());
                assert!(engine.stack.execution.call_state.native.is_empty());
            })
        })
        .unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 1);
}
