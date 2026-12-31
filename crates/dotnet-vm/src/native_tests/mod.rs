//! Executor integration tests for native intrinsics and the shared invocation driver.

#[cfg(feature = "multithreading")]
use super::WAIT_TEST_HOOK;
use super::*;
use crate::stack::context::NativeActivity;
use crate::{
    StepResult,
    error::{ExecutionError, VmError},
    stack::{BasePointer, ops::EvalStackOps},
    test_utils::{parameterless_i32_signature, test_gc_handle},
};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
#[cfg(feature = "multithreading")]
use dotnet_utils::ArenaId;
use dotnet_utils::{ByteOffset, gc::GCHandleType};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, ObjectRef},
    string::CLRString,
};
use dotnet_vm_data::{
    ExceptionState, ProtectedSection,
    exceptions::{Handler, HandlerKind, ManagedException},
};
use dotnetdll::{
    prelude::*,
    resolved::{members::Method, signature::ReturnType},
};
#[cfg(feature = "multithreading")]
use std::sync::mpsc;
#[cfg(feature = "multithreading")]
use std::sync::{Arc as StdArc, atomic::AtomicBool};
use std::{
    cell::{Cell, RefCell},
    future::{Future, pending},
};

mod exception_boundaries;
mod initialization;
mod invocation;
mod substring_copy;

use exception_boundaries::{
    boundary_executor, boundary_executor_with_initializer, boundary_section, boundary_start,
    boundary_throw, enqueue_test_finalizer,
};
use initialization::{initializer_test_subject, start_initializer_test};

pub(crate) use substring_copy::native_substring_gc_control;

thread_local! {
    static PARITY_ECHO_INDEX: Cell<Option<MethodIndex>> = const { Cell::new(None) };
}

fn executor() -> Executor {
    let loader = AssemblyLoader::new_bare("native_substring_test".to_string()).unwrap();
    let (mut res, _, type_idx) =
        make_test_assembly!("NativeSubstring.dll", "NativeSubstring", "Caller");
    res[type_idx].flags.before_field_init = true;
    let method_idx = res.push_method(type_idx, Method::new(
        Accessibility::Public,
        parameterless_i32_signature(),
        "Caller",
        Some(make_test_method!(max_stack: 3, instructions: vec![Instruction::LoadConstantInt32(0), Instruction::Return])),
    ));
    let mut echo_signature = parameterless_i32_signature();
    let string_type = || ParameterType::Value(MethodType::Base(Box::new(BaseType::String)));
    echo_signature
        .parameters
        .push(Parameter(vec![], string_type()));
    echo_signature.return_type = ReturnType(vec![], Some(string_type()));
    let echo_index = res.push_method(type_idx, Method::new(
        Accessibility::Public,
        echo_signature,
        "Echo",
        Some(make_test_method!(max_stack: 3, instructions: vec![Instruction::LoadArgument(0), Instruction::Return])),
    ));
    PARITY_ECHO_INDEX.with(|slot| slot.set(Some(echo_index)));
    let mut byref_signature = parameterless_i32_signature();
    byref_signature.parameters.push(Parameter(
        vec![],
        ParameterType::Ref(MethodType::Base(Box::new(BaseType::Int32))),
    ));
    res.push_method(type_idx, Method::new(
        Accessibility::Public,
        byref_signature,
        "ReadByRef",
        Some(make_test_method!(max_stack: 1, instructions: vec![Instruction::LoadConstantInt32(0), Instruction::Return])),
    ));
    let mut typed_signature = parameterless_i32_signature();
    typed_signature
        .parameters
        .push(Parameter(vec![], ParameterType::TypedReference));
    res.push_method(
        type_idx,
        Method::new(
            Accessibility::Public,
            typed_signature,
            "AcceptTypedReference",
            Some(make_test_method!(max_stack: 1, instructions: vec![
                Instruction::LoadArgument(0), Instruction::ReadTypedReferenceType, Instruction::Pop,
                Instruction::LoadConstantInt32(0), Instruction::Return
            ])),
        ),
    );
    let res = loader.register_owned_assembly(res);
    let ty = TypeDescription::new(res, type_idx);
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[method_idx]))
        .unwrap();
    let method = MethodDescription::new(
        ty,
        GenericLookup::default(),
        MethodMemberIndex::Method(index),
    );
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "single-threaded executor fixture"
    )]
    let shared = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let info = shared
        .caches
        .get_method_info(method, &Default::default(), shared.clone())
        .unwrap();
    let mut executor = Executor::new(shared);
    executor
        .with_arena(|arena| {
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
    executor
}

fn run_outcome_case(
    make_instructions: impl Fn(&Executor) -> Vec<Instruction>,
    stepped: bool,
) -> crate::dispatch::DriverOutcome {
    let mut executor = executor();
    let instructions: &'static [Instruction] =
        Box::leak(make_instructions(&executor).into_boxed_slice());
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                let frame = engine.stack.execution.frame_stack.current_frame_mut();
                frame.state.info_handle.instructions = instructions;
                frame.state.ip = 0;
                engine.stack.execution.evaluation_stack.stack.clear();
            })
        })
        .unwrap();
    for _ in 0..64 {
        let outcome = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    if stepped {
                        engine.step_outcome(gc)
                    } else {
                        engine.run_outcome(gc)
                    }
                })
            })
            .unwrap();
        match outcome {
            crate::dispatch::DriverOutcome::Runnable => continue,
            terminal => return terminal,
        }
    }
    panic!("bounded driver did not reach a terminal outcome");
}

#[test]
fn step_and_batch_publish_the_same_call_branch_and_error_outcomes() {
    use crate::dispatch::DriverOutcome;

    let branch = |_: &Executor| {
        vec![
            Instruction::Branch(2),
            Instruction::LoadConstantInt32(99),
            Instruction::LoadConstantInt32(0),
            Instruction::Return,
        ]
    };
    let call = |_: &Executor| {
        let echo = PARITY_ECHO_INDEX
            .with(Cell::get)
            .expect("the fixture's Echo method index");
        vec![
            Instruction::LoadNull,
            Instruction::Call {
                tail_call: false,
                param0: MethodSource::User(UserMethod::Definition(echo)),
            },
            Instruction::Pop,
            Instruction::LoadConstantInt32(0),
            Instruction::Return,
        ]
    };
    let error = |_: &Executor| vec![Instruction::Pop];

    for make_instructions in [branch as fn(&Executor) -> Vec<Instruction>, call] {
        assert!(matches!(
            run_outcome_case(make_instructions, false),
            DriverOutcome::Completed(Some(0))
        ));
        assert!(matches!(
            run_outcome_case(make_instructions, true),
            DriverOutcome::Completed(Some(0))
        ));
    }
    assert!(matches!(
        run_outcome_case(error, false),
        DriverOutcome::HostFailure(_)
    ));
    assert!(matches!(
        run_outcome_case(error, true),
        DriverOutcome::HostFailure(_)
    ));
}

#[test]
fn step_and_batch_reject_a_non_int32_exit_value() {
    for stepped in [false, true] {
        let outcome = run_outcome_case(
            |_| vec![Instruction::LoadConstantInt64(42), Instruction::Return],
            stepped,
        );
        assert!(matches!(
            outcome,
            crate::dispatch::DriverOutcome::HostFailure(VmError::Execution(
                ExecutionError::TypeMismatch {
                    expected: "Int32",
                    ..
                }
            ))
        ));
    }
}

fn run_immediate_native_outcome(stepped: bool) -> crate::dispatch::DriverOutcome {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};

    let mut executor = executor();
    let method = substring_method(&executor, true);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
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
                    Instruction::LoadConstantInt32(0),
                    Instruction::Return,
                ];
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("ready")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                let result = ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_test_body,
                );
                assert!(matches!(
                    result,
                    StepResult::Yield | StepResult::NativeSuspended(_)
                ));
            })
        })
        .unwrap();
    for _ in 0..64 {
        let outcome = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    if stepped {
                        engine.step_outcome(gc)
                    } else {
                        engine.run_outcome(gc)
                    }
                })
            })
            .unwrap();
        match outcome {
            crate::dispatch::DriverOutcome::Runnable => continue,
            terminal => return terminal,
        }
    }
    panic!("immediately ready native operation did not complete within the transition budget");
}

fn run_nested_eh_outcome(stepped: bool) -> crate::dispatch::DriverOutcome {
    let (mut executor, exception_type) = boundary_executor(true);
    boundary_start(&mut executor);
    let nested_sections = vec![
        boundary_section(HandlerKind::Finally, 0..1, 1..2),
        boundary_section(HandlerKind::Fault, 0..2, 2..3),
    ];
    assert_eq!(
        boundary_throw(&mut executor, exception_type, nested_sections, vec![]),
        StepResult::Exception
    );
    for _ in 0..64 {
        let outcome = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    if stepped {
                        engine.step_outcome(gc)
                    } else {
                        engine.run_outcome(gc)
                    }
                })
            })
            .unwrap();
        match outcome {
            crate::dispatch::DriverOutcome::Runnable => continue,
            terminal => return terminal,
        }
    }
    panic!("nested EH did not reach a terminal outcome within the transition budget");
}

#[test]
fn batch_and_step_match_for_nested_eh_and_immediately_ready_native_work() {
    for stepped in [false, true] {
        assert!(matches!(
            run_immediate_native_outcome(stepped),
            crate::dispatch::DriverOutcome::Completed(Some(0))
        ));
        assert!(matches!(
            run_nested_eh_outcome(stepped),
            crate::dispatch::DriverOutcome::UnhandledManagedException(_)
        ));
    }
}

#[test]
fn abort_at_scheduler_boundary_publishes_the_current_ring_snapshot() {
    let mut executor = executor();
    executor
        .with_arena(|arena| {
            static PROBE: Instruction = Instruction::NoOperation;
            arena.mutate_root(|_, engine| engine.ring_buffer.push(0x2a, &PROBE))
        })
        .unwrap();
    executor.shared.abort_signal().request_abort();
    assert!(matches!(
        executor.run_entrypoint(),
        ExecutorResult::Error(VmError::Execution(ExecutionError::Aborted(_)))
    ));
    assert!(
        executor
            .shared
            .last_instructions
            .lock()
            .dump()
            .contains("[002a] NoOperation"),
        "the abort boundary must publish the most recent instruction ring"
    );
}

#[test]
fn direct_frame_return_rejects_a_recycled_caller_identity() {
    let mut executor = executor();
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let execution = &mut engine.stack.execution;
                let (parent_id, segment, method) = {
                    let parent = execution.frame_stack.current_frame();
                    (
                        parent.identity,
                        parent.segment,
                        parent.state.info_handle.clone(),
                    )
                };
                let recycled_id = execution.frame_stack.install_frame(
                    BasePointer::default(),
                    method.clone(),
                    GenericLookup::default(),
                    Default::default(),
                    None,
                );
                let recycled = execution.frame_stack.pop().unwrap();
                drop(recycled);
                let destination = dotnet_vm_data::FrameReturnDestination::Caller {
                    address: dotnet_vm_data::FrameAddress {
                        segment,
                        frame: parent_id,
                    },
                    instruction: 0,
                    stack_height: crate::StackSlotIndex::new(0),
                    stack_base: crate::StackSlotIndex::new(0),
                };
                let child_id = execution.frame_stack.install_frame(
                    BasePointer::default(),
                    method,
                    GenericLookup::default(),
                    Default::default(),
                    Some(destination),
                );
                assert_ne!(child_id, parent_id);
                assert_ne!(child_id, recycled_id);
                assert_eq!(execution.frame_stack.current_frame().segment, segment);
                execution.frame_stack.frames[0].identity = child_id;
                assert_eq!(engine.step(gc), StepResult::Continue);
                let result = engine.step(gc);
                assert!(matches!(result, StepResult::Error(_)), "{result:?}");
                assert!(format!("{result:?}").contains("stale managed frame return destination"));
            })
        })
        .unwrap();
}

const CHUNK: usize = 64 * 1024;
const LENGTH: usize = CHUNK * 2 + 17;

fn payload_len(length: usize) -> Vec<u16> {
    (0..length + 4).map(|i| (i % 65536) as u16).collect()
}

fn payload() -> Vec<u16> {
    payload_len(LENGTH)
}

fn offer(executor: &mut Executor, eligible: bool) -> Option<StepResult> {
    offer_len(executor, eligible, LENGTH)
}

fn offer_len(executor: &mut Executor, eligible: bool, length: usize) -> Option<StepResult> {
    timed_offer_len(executor, eligible, length).0
}

fn timed_offer_len(
    executor: &mut Executor,
    eligible: bool,
    length: usize,
) -> (Option<StepResult>, std::time::Duration) {
    let method = substring_method(executor, true);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source =
                    ObjectRef::new(gc, HeapStorage::Str(CLRString::new(payload_len(length))));
                engine
                    .stack
                    .shared
                    .gc_handles
                    .alloc(source, GCHandleType::Weak);
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(2));
                ctx.push(StackValue::Int32(length as i32));
                let start = std::time::Instant::now();
                let result = eligible.then(|| {
                    use crate::stack::ops::{UnifiedDispatchTarget, VmCallOps};
                    ctx.unified_dispatch(
                        UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                        None,
                    )
                });
                (result, start.elapsed())
            })
        })
        .unwrap()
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

fn resume(executor: &mut Executor) -> StepResult {
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.step(gc)
            })
        })
        .unwrap()
}

fn substring_method(executor: &Executor, explicit_length: bool) -> MethodDescription {
    use dotnetdll::{
        binary::signature::kinds::CallingConvention,
        resolved::{
            signature::{Parameter, ParameterType, ReturnType},
            types::TypeDefinition,
        },
    };
    let mut res = Resolution::new(Module::new("TestString.dll"));
    res.assembly = Some(Assembly::new("TestString"));
    let mut string = TypeDefinition::new(None, "String");
    string.namespace = Some("System".into());
    string.flags.before_field_init = true;
    let ty_index = res.push_type_definition(string);
    let int_type = || ParameterType::Value(MethodType::Base(Box::new(BaseType::Int32)));
    let signature = MethodSignature {
        instance: true,
        explicit_this: false,
        calling_convention: CallingConvention::Default,
        parameters: (0..if explicit_length { 2 } else { 1 })
            .map(|_| Parameter(vec![], int_type()))
            .collect(),
        return_type: ReturnType(
            vec![],
            Some(ParameterType::Value(MethodType::Base(Box::new(
                BaseType::String,
            )))),
        ),
        varargs: None,
    };
    let method_index = res.push_method(
        ty_index,
        Method::new(Accessibility::Public, signature, "Substring", None),
    );
    let res = executor.shared.loader.register_owned_assembly(res);
    let ty = TypeDescription::new(res, ty_index);
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[method_index]))
        .unwrap();
    MethodDescription::new(
        ty,
        GenericLookup::default(),
        MethodMemberIndex::Method(index),
    )
}

#[cfg(feature = "multithreading")]
fn native_foreign_byref_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let target = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let (_, mut arguments) = {
            let mut vm = fx.vm().await?;
            vm.prepare_multicast()?
        };
        let pointer = arguments.remove(0);
        drop(arguments);
        fx.yield_now().await?;
        let result = fx
            .call(dotnet_vm_ops::effects::NativeCall {
                method: target,
                generics: GenericLookup::default(),
                arguments: vec![pointer],
            })
            .await?;
        assert!(matches!(
            result,
            dotnet_vm_ops::effects::NativeValue::Value(_)
        ));
        let mut vm = fx.vm().await?;
        vm.push_new_string(vec![65])?;
        Ok(())
    })
}

#[cfg(feature = "multithreading")]
#[test]
fn native_foreign_byref_owner_survives_collection_and_child_call() {
    foreign_byref_owner_survives_collection_and_child_call(false);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_cross_arena_byref_owner_survives_collection_and_child_call() {
    foreign_byref_owner_survives_collection_and_child_call(true);
}

#[cfg(feature = "multithreading")]
fn foreign_byref_owner_survives_collection_and_child_call(cross_origin: bool) {
    use crate::{
        gc::coordinator::GcCycleGuard,
        test_utils::{
            foreign_reference::{decode_reference, encode_reference},
            worker::Worker,
        },
        threading::ThreadManagerOps,
    };
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    use std::{sync::mpsc, thread, time::Duration};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    let state = executor.shared.clone();
    let owner_state = state.clone();
    let (send, receive) = mpsc::channel();
    let (command, commands) = mpsc::channel::<()>();
    let (witness, observations) = mpsc::channel();
    let owner = thread::spawn(move || {
        let mut owner = Executor::new(owner_state.clone());
        let id = owner.thread_id;
        let storage = owner
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("foreign")));
                    engine
                        .stack
                        .shared
                        .gc_handles
                        .alloc(source, GCHandleType::Weak);
                    encode_reference(source)
                })
            })
            .unwrap();
        send.send((id, storage)).unwrap();
        loop {
            owner_state
                .thread_manager
                .safe_point(id, &owner_state.gc_coordinator);
            match commands.recv_timeout(Duration::from_millis(1)) {
                Ok(()) => {
                    let alive = owner
                        .with_arena(|arena| {
                            arena.mutate(|_, engine| {
                                // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                                unsafe { engine.stack.shared.gc_handles.get(0) }
                                    .unwrap()
                                    .0
                                    .0
                                    .is_some()
                            })
                        })
                        .unwrap();
                    witness.send(alive).unwrap();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    let owner = Worker::new(owner, command);
    let (owner_id, storage) = receive
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
        .unwrap();
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = decode_reference(storage, gc);
                let parent = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .parent;
                let index = parent
                    .definition()
                    .methods
                    .iter()
                    .position(|method| method.name == "ReadByRef")
                    .unwrap();
                let target = MethodDescription::new(
                    parent,
                    GenericLookup::default(),
                    MethodMemberIndex::Method(index),
                );
                CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
                let pointer = if cross_origin {
                    let lease = dotnet_utils::gc::try_acquire_lease(owner_id).expect("live owner");
                    // SAFETY: F1.ArenaGenerationMatch — the exact owner lease is held. The object is
                    // only weakly held by its owner, but the test requests no collection of the
                    // owner arena before the pointer is placed in the traced activation.
                    unsafe {
                        dotnet_value::ManagedPtr::new_cross_arena(
                            None,
                            TypeDescription::NULL,
                            source.as_ptr().expect("foreign object"),
                            &lease,
                            ByteOffset::new(0),
                        )
                    }
                } else {
                    dotnet_value::ManagedPtr::new(
                        None,
                        TypeDescription::NULL,
                        Some(source),
                        false,
                        Some(ByteOffset::new(0)),
                    )
                };
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::null());
                ctx.push(StackValue::ManagedPtr(pointer.into()));
                ctx.push(StackValue::Int32(0));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_foreign_byref_body,
                )
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Yield);
    let coordinator = state.gc_coordinator.clone();
    let session = coordinator.begin_collection().expect("idle coordinator");
    let stop = state.thread_manager.request_stop_the_world();
    let mut cycle = GcCycleGuard::new(session, stop);
    cycle.collect_all_arenas(executor.thread_id);
    drop(cycle);
    owner.resources().send(()).unwrap();
    assert!(
        observations
            .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
            .unwrap()
    );
    let mut done = false;
    for _ in 0..20 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine.step(gc)
                })
            })
            .unwrap();
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap()
        {
            assert!(matches!(result, StepResult::Continue | StepResult::Yield));
            done = true;
            break;
        }
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
    }
    assert!(done, "native call did not finish");
    owner.finish().unwrap();
}

fn native_test_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let count = fx.invocation().parameter_count;
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(count)?;
            vm.pop_string()?
        };
        fx.yield_now().await?;
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

fn native_test_fallback<'gc>(
    ctx: &mut crate::stack::VesContext<'_, 'gc>,
    method: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    let signature = method.signature();
    let argument_count = signature.parameters.len() + usize::from(signature.instance);
    for _ in 0..argument_count {
        ctx.pop();
    }
    if signature.return_type.1.is_some() {
        ctx.push(StackValue::null());
    }
    StepResult::Continue
}

fn native_test_fallback_without_result<'gc>(
    ctx: &mut crate::stack::VesContext<'_, 'gc>,
    method: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    let argument_count =
        method.signature().parameters.len() + usize::from(method.signature().instance);
    for _ in 0..argument_count {
        ctx.pop();
    }
    StepResult::Continue
}

fn native_test_fallback_with_surplus_results<'gc>(
    ctx: &mut crate::stack::VesContext<'_, 'gc>,
    method: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    let argument_count =
        method.signature().parameters.len() + usize::from(method.signature().instance);
    for _ in 0..argument_count {
        ctx.pop();
    }
    ctx.push(StackValue::null());
    ctx.push(StackValue::null());
    StepResult::Continue
}

#[test]
fn ordinary_managed_invocations_do_not_allocate_native_state() {
    use crate::stack::{native_effects::INVOCATION_ALLOCATIONS, ops::VmCallOps};
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};

    fn complete_void(_: dotnet_vm_ops::effects::VmEffects) -> dotnet_vm_ops::effects::NativeFuture {
        Box::pin(async { Ok(()) })
    }

    let mut executor = executor();
    let mut resolution = Resolution::new(Module::new("InvocationAllocationControl.dll"));
    resolution.assembly = Some(Assembly::new("InvocationAllocationControl"));
    let mut ty = TypeDefinition::new(None, "InvocationAllocationControl");
    ty.flags.before_field_init = true;
    let type_index = resolution.push_type_definition(ty);

    let mut target_signature = parameterless_i32_signature();
    target_signature.return_type = ReturnType(
        vec![],
        Some(ParameterType::Value(MethodType::Base(Box::new(
            BaseType::Int32,
        )))),
    );
    let target_index = resolution.push_method(
        type_index,
        Method::new(
            Accessibility::Public,
            target_signature,
            "ManagedTarget",
            Some(make_test_method!(
                max_stack: 1,
                instructions: vec![Instruction::LoadConstantInt32(7), Instruction::Return]
            )),
        ),
    );

    let mut caller_signature = parameterless_i32_signature();
    caller_signature.return_type = ReturnType(
        vec![],
        Some(ParameterType::Value(MethodType::Base(Box::new(
            BaseType::Int32,
        )))),
    );
    resolution.push_method(
        type_index,
        Method::new(
            Accessibility::Public,
            caller_signature,
            "ManagedCaller",
            Some(make_test_method!(
                max_stack: 1,
                instructions: vec![
                    Instruction::Call {
                        tail_call: false,
                        param0: MethodSource::User(UserMethod::Definition(target_index)),
                    },
                    Instruction::Return,
                ]
            )),
        ),
    );

    let mut native_signature = parameterless_i32_signature();
    native_signature.return_type = ReturnType(vec![], None);
    resolution.push_method(
        type_index,
        Method::new(
            Accessibility::Public,
            native_signature,
            "NativeControl",
            None,
        ),
    );

    let resolution = executor.shared.loader.register_owned_assembly(resolution);
    let ty = TypeDescription::new(resolution, type_index);
    let native_index = ty
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "NativeControl")
        .unwrap();
    let caller_member_index = ty
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "ManagedCaller")
        .unwrap();
    let method = |index| {
        MethodDescription::new(
            ty,
            GenericLookup::default(),
            MethodMemberIndex::Method(index),
        )
    };
    let caller_info = executor
        .shared
        .caches
        .get_method_info(
            method(caller_member_index),
            &GenericLookup::default(),
            executor.shared.clone(),
        )
        .unwrap();
    let native_method = method(native_index);

    let (native_result, positive_control_counts) = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                INVOCATION_ALLOCATIONS.with(|counts| counts.set((0, 0)));
                let result = engine.ves_context(gc).start_native(
                    native_method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    None,
                    complete_void,
                );
                let counts = INVOCATION_ALLOCATIONS.with(std::cell::Cell::get);
                (result, counts)
            })
        })
        .unwrap();
    assert!(
        !matches!(native_result, StepResult::Error(_)),
        "{native_result:?}"
    );
    assert_eq!(positive_control_counts, (1, 1), "native slow-path control");

    let (managed_result, after_managed_call) = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine
                    .ves_context(gc)
                    .call_frame(caller_info, GenericLookup::default())
                    .unwrap();
                let mut result = StepResult::Continue;
                for _ in 0..4 {
                    result = engine.step(gc);
                    assert!(
                        matches!(result, StepResult::Continue | StepResult::FramePushed),
                        "{result:?}"
                    );
                }
                let counts = INVOCATION_ALLOCATIONS.with(std::cell::Cell::get);
                (result, counts)
            })
        })
        .unwrap();
    assert_eq!(managed_result, StepResult::Continue, "{managed_result:?}");
    assert_eq!(after_managed_call, positive_control_counts);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert!(matches!(
                    engine.stack.execution.evaluation_stack.stack.last(),
                    Some(StackValue::Int32(7))
                ));
            })
        })
        .unwrap();
}

#[test]
fn native_activation_real_context_and_collection() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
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
                    native_test_body,
                )
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(!engine.stack.execution.call_state.native.is_empty());
                assert_eq!(
                    engine
                        .stack
                        .execution
                        .evaluation_stack
                        .top_of_stack()
                        .as_usize(),
                    0
                );
                engine.stack.local.heap.needs_full_collect.set(true);
            })
        })
        .unwrap();
    for turn in 0..2 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    if turn == 0 {
                        engine.step(gc)
                    } else {
                        engine.run(gc)
                    }
                })
            })
            .unwrap();
        assert_eq!(result, StepResult::Yield);
    }
    assert_eq!(executor.collection_check().unwrap(), (true, true));
    executor.perform_full_gc().unwrap();
    let mut complete = false;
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
            complete = true;
            break;
        }
    }
    assert!(complete, "native activation did not finish");
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.call_state.native.is_empty());
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                let [StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected string result")
                };
                let inner = result.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("expected string")
                };
                assert_eq!(&chars[..], &[97, 98, 99]);
            })
        })
        .unwrap();
}

fn native_test_select_async<'a, 'gc>(
    _: &crate::stack::VesContext<'a, 'gc>,
    operands: dotnet_vm_ops::effects::NativeOperandView<'_, 'gc>,
    _: &MethodDescription,
    _: &GenericLookup,
) -> dotnet_vm_ops::effects::NativeSelection {
    assert!(matches!(operands.peek_at(0), StackValue::Int32(3)));
    dotnet_vm_ops::effects::NativeSelection::Async(dotnet_vm_ops::effects::NativeInvocation {
        start: 0,
        length: 3,
        parameter_count: 2,
    })
}

fn native_test_select_sync<'a, 'gc>(
    _: &crate::stack::VesContext<'a, 'gc>,
    operands: dotnet_vm_ops::effects::NativeOperandView<'_, 'gc>,
    _: &MethodDescription,
    _: &GenericLookup,
) -> dotnet_vm_ops::effects::NativeSelection {
    assert!(matches!(operands.peek_at(0), StackValue::Int32(3)));
    dotnet_vm_ops::effects::NativeSelection::Fallback
}

fn native_test_select_reject<'a, 'gc>(
    _: &crate::stack::VesContext<'a, 'gc>,
    operands: dotnet_vm_ops::effects::NativeOperandView<'_, 'gc>,
    _: &MethodDescription,
    _: &GenericLookup,
) -> dotnet_vm_ops::effects::NativeSelection {
    assert!(matches!(operands.peek_at(0), StackValue::Int32(3)));
    dotnet_vm_ops::effects::NativeSelection::Reject(
        ExecutionError::InternalError("test selector rejection".into()).into(),
    )
}

fn native_test_host_failure(
    _: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async {
        Err(dotnet_vm_ops::effects::NativeFailure::Host(
            ExecutionError::InternalError("test host failure".into()).into(),
        ))
    })
}

fn malformed_managed_return(
    name: &'static str,
    returns_value: bool,
    instructions: Vec<Instruction>,
    clear_destination: bool,
) -> StepResult {
    let mut executor = executor();
    let (mut resolution, _, owner) =
        make_test_assembly!("ManagedReturnShape.dll", "ManagedReturnShape", "Caller");
    let mut signature = parameterless_i32_signature();
    if !returns_value {
        signature.return_type = ReturnType(vec![], None);
    }
    let index = resolution.push_method(
        owner,
        Method::new(
            Accessibility::Public,
            signature,
            name,
            Some(make_test_method!(max_stack: 2, instructions: instructions)),
        ),
    );
    let resolution = executor.shared.loader.register_owned_assembly(resolution);
    let owner = TypeDescription::new(resolution, owner);
    let method_index = owner
        .definition()
        .methods
        .iter()
        .position(|method| std::ptr::eq(method, &resolution.definition()[index]))
        .unwrap();
    let method = MethodDescription::new(
        owner,
        GenericLookup::default(),
        MethodMemberIndex::Method(method_index),
    );
    let info = executor
        .shared
        .caches
        .get_method_info(method, &GenericLookup::default(), executor.shared.clone())
        .unwrap();
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                {
                    let mut ctx = engine.ves_context(gc);
                    ctx.entrypoint_frame(info, GenericLookup::default(), vec![])
                        .unwrap();
                    if clear_destination {
                        ctx.frame_stack.current_frame_mut().return_destination = None;
                    }
                }
                engine.run(gc)
            })
        })
        .unwrap()
}

/// Bursts of ordinary instructions still debit the quantum one transition each.
#[test]
fn engine_run_bursts_of_instructions_respect_the_32_action_quantum() {
    let mut executor = executor();
    let mut instructions = vec![Instruction::NoOperation; 40];
    instructions.push(Instruction::LoadConstantInt32(42));
    instructions.push(Instruction::Return);
    let instructions = Box::leak(instructions.into_boxed_slice());
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .instructions = instructions;
                let result = engine.run_outcome(gc);
                (
                    result,
                    engine.stack.execution.call_state.driver_work_used,
                    engine.stack.state().ip,
                )
            })
        })
        .unwrap();
    assert_eq!(first, (crate::dispatch::DriverOutcome::Runnable, 32, 32));
    let second = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let result = engine.run_outcome(gc);
                (result, engine.stack.execution.call_state.driver_work_used)
            })
        })
        .unwrap();
    assert_eq!(
        second,
        (crate::dispatch::DriverOutcome::Completed(Some(42)), 10)
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(
                    engine.stack.shared.last_instructions.lock().dump(),
                    engine.ring_buffer.dump(),
                    "terminal outcomes publish the final instruction snapshot"
                );
                assert!(engine.stack.execution.frame_stack.is_empty());
                assert_eq!(
                    engine.stack.execution.evaluation_stack.stack,
                    [StackValue::Int32(42)]
                );
            })
        })
        .unwrap();
}

#[test]
fn ves_ops_run_uses_the_shared_32_action_quantum() {
    use crate::stack::ops::VesOps;

    let mut executor = executor();
    let mut instructions = vec![Instruction::NoOperation; 40];
    instructions.push(Instruction::LoadConstantInt32(42));
    instructions.push(Instruction::Return);
    let instructions = Box::leak(instructions.into_boxed_slice());
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame_mut()
                    .state
                    .info_handle
                    .instructions = instructions;
                VesOps::run(&mut engine.ves_context(gc))
            })
        })
        .unwrap();
    assert_eq!(first, crate::dispatch::DriverOutcome::Runnable);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(engine.stack.execution.call_state.driver_work_used, 32);
                assert_eq!(engine.stack.state().ip, 32);
            })
        })
        .unwrap();
    let second = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                VesOps::run(&mut engine.ves_context(gc))
            })
        })
        .unwrap();
    assert_eq!(second, crate::dispatch::DriverOutcome::Completed(None));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.frame_stack.is_empty());
                assert_eq!(
                    engine.stack.execution.evaluation_stack.stack,
                    [StackValue::Int32(42)]
                );
            })
        })
        .unwrap();
}

#[test]
fn managed_returns_require_one_installed_destination_and_exact_result_shape() {
    for (name, returns_value, instructions, clear_destination, expected) in [
        (
            "VoidWithExtraValue",
            false,
            vec![Instruction::LoadConstantInt32(1), Instruction::Return],
            false,
            "managed return result shape mismatch",
        ),
        (
            "ValueWithExtraValue",
            true,
            vec![
                Instruction::LoadConstantInt32(1),
                Instruction::LoadConstantInt32(2),
                Instruction::Return,
            ],
            false,
            "managed return result shape mismatch",
        ),
        (
            "MissingDestination",
            false,
            vec![Instruction::Return],
            true,
            "managed frame has no installed return destination",
        ),
    ] {
        let result = malformed_managed_return(name, returns_value, instructions, clear_destination);
        assert!(matches!(result, StepResult::Error(_)), "{result:?}");
        assert!(format!("{result:?}").contains(expected), "{result:?}");
    }
}

#[test]
fn native_activation_selection_and_failure() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    for case in ["sync", "async", "host", "reject"] {
        let mut executor = executor();
        let method = substring_method(&executor, true);
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                    let mut ctx = engine.ves_context(gc);
                    ctx.push(StackValue::ObjectRef(source));
                    ctx.push(StackValue::Int32(0));
                    ctx.push(StackValue::Int32(3));
                    let selector = match case {
                        "sync" => native_test_select_sync,
                        "reject" => native_test_select_reject,
                        _ => native_test_select_async,
                    };
                    let entry = if case == "host" {
                        native_test_host_failure
                    } else {
                        native_test_body
                    };
                    ctx.start_native(
                        method,
                        NativeDispatchMode::Call,
                        &GenericLookup::default(),
                        Some(selector),
                        Some(native_test_fallback),
                        entry,
                    )
                })
            })
            .unwrap();
        match case {
            "sync" => assert_eq!(result, StepResult::Continue),
            "async" => assert_eq!(result, StepResult::Yield),
            _ => assert!(matches!(result, StepResult::Error(_))),
        }
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let execution = &engine.stack.execution;
                    assert_eq!(
                        execution.evaluation_stack.top_of_stack().as_usize(),
                        if case == "sync" {
                            1
                        } else if case == "reject" {
                            3
                        } else {
                            0
                        }
                    );
                    assert_eq!(!execution.call_state.native.is_empty(), case == "async");
                })
            })
            .unwrap();
    }
}

#[test]
fn synchronous_native_completion_rejects_missing_result() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};

    let mut executor = executor();
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted during this mutation.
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
                    Some(native_test_select_sync),
                    Some(native_test_fallback_without_result),
                    native_test_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::Error(_)), "{result:?}");
    assert!(format!("{result:?}").contains("synchronous native result shape mismatch"));
}

#[test]
fn synchronous_native_completion_rejects_surplus_results() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};

    let mut executor = executor();
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted during this mutation.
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
                    Some(native_test_select_sync),
                    Some(native_test_fallback_with_surplus_results),
                    native_test_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::Error(_)), "{result:?}");
    assert!(format!("{result:?}").contains("synchronous native result shape mismatch"));
}

#[test]
fn native_activation_identity_exhaustion_preserves_operands() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                engine.stack.execution.call_state.last_native_id = u64::MAX;
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                let result = ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_test_body,
                );
                assert!(matches!(result, StepResult::Error(_)));
                assert!(ctx.call_state.native.is_empty());
                assert_eq!(ctx.frame_stack.current_frame().stack_height.as_usize(), 3);
                assert_eq!(ctx.evaluation_stack.stack.len(), 3);
                assert_eq!(ctx.call_state.last_native_id, u64::MAX);
            })
        })
        .unwrap();
}

#[test]
fn native_activation_abort_and_changed_caller_cleanup() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    for abort in [false, true] {
        let mut executor = executor();
        let method = substring_method(&executor, true);
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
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
                        native_test_body,
                    )
                })
            })
            .unwrap();
        assert_eq!(result, StepResult::Yield);
        if abort {
            executor.shared.abort_signal().request_abort();
            assert!(matches!(executor.run(), ExecutorResult::Error(_)));
        } else {
            let result = executor
                .with_arena(|arena| {
                    arena.mutate_root(|gc, engine| {
                        engine
                            .stack
                            .execution
                            .frame_stack
                            .current_frame_mut()
                            .state
                            .ip += 1;
                        // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                        let gc = unsafe { test_gc_handle(gc, engine) };
                        engine.step(gc)
                    })
                })
                .unwrap();
            assert!(matches!(result, StepResult::Error(_)));
        }
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    assert!(engine.stack.execution.call_state.native.is_empty());
                    assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
                })
            })
            .unwrap();
    }
}

fn native_test_throw(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let exception = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        fx.yield_now().await?;
        Err(dotnet_vm_ops::effects::NativeFailure::Managed(exception))
    })
}

#[test]
fn native_activation_managed_throw_reaches_exception_search() {
    use dotnet_vm_ops::{
        MemoryOps,
        effects::{NativeDispatchMode, NativeIntrinsicHost},
    };
    let mut executor = executor();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    for name in [
        "Object",
        "Exception",
        "Enum",
        "ValueType",
        "Array",
        "String",
    ] {
        let mut ty = TypeDefinition::new(None, name);
        ty.namespace = Some("System".into());
        core.push_type_definition(ty);
    }
    executor.shared.loader.register_owned_assembly(core.clone());
    let mut compatibility = core;
    compatibility.assembly = Some(Assembly::new("mscorlib"));
    executor
        .shared
        .loader
        .register_owned_assembly(compatibility);
    let exception_type = executor
        .shared
        .loader
        .corlib_type("System.Exception")
        .unwrap();
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let exception = ctx.new_object(exception_type).unwrap();
                let exception = ctx.alloc_obj_ref(gc, exception);
                ctx.push(StackValue::ObjectRef(exception));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_test_throw,
                )
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| engine.stack.local.heap.needs_full_collect.set(true))
        })
        .unwrap();
    assert_eq!(executor.collection_check().unwrap(), (true, true));
    executor.perform_full_gc().unwrap();
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.step(gc)
            })
        })
        .unwrap();
    let StepResult::MethodThrew(exception) = result else {
        panic!("expected unhandled exception: {result:?}")
    };
    assert_eq!(exception.type_name, "System.Exception");
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
            })
        })
        .unwrap();
}

fn native_test_immediate(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let mut vm = fx.vm().await?;
        vm.discard_scalars(2)?;
        let _source = vm.pop_string()?;
        vm.push_new_string(vec![120])?;
        Ok(())
    })
}

fn native_test_invalid_pending(
    _: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(pending())
}

#[test]
fn native_activation_immediate_completion_and_bad_poll() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    for valid in [true, false] {
        let mut executor = executor();
        let method = substring_method(&executor, true);
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                    let mut ctx = engine.ves_context(gc);
                    ctx.push(StackValue::ObjectRef(source));
                    ctx.push(StackValue::Int32(0));
                    ctx.push(StackValue::Int32(3));
                    let entry = if valid {
                        native_test_immediate
                    } else {
                        native_test_invalid_pending
                    };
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
            .unwrap();
        if valid {
            assert_eq!(result, StepResult::Jump(1));
        } else {
            assert!(matches!(result, StepResult::Error(_)));
        }
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    assert!(engine.stack.execution.call_state.native.is_empty());
                    assert_eq!(
                        engine.stack.execution.evaluation_stack.stack.len(),
                        usize::from(valid)
                    );
                    assert_eq!(
                        engine
                            .stack
                            .execution
                            .frame_stack
                            .current_frame()
                            .stack_height
                            .as_usize(),
                        usize::from(valid)
                    );
                })
            })
            .unwrap();
    }
}

fn native_test_forget_access(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        fx.yield_now().await?;
        std::mem::forget(fx.vm().await?);
        drop(source);
        Ok(())
    })
}

fn native_test_pending_without_effect(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        fx.yield_now().await?;
        pending::<()>().await;
        drop(source);
        Ok(())
    })
}

fn native_test_poll_panic(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        fx.yield_now().await?;
        let mut vm = fx.vm().await?;
        vm.with(|_| {
            let _keep_root_live = &source;
            panic!("native poll panic");
        })?;
        Ok(())
    })
}

fn start_native_with_weak_source(
    executor: &mut Executor,
    entry: fn(dotnet_vm_ops::effects::VmEffects) -> dotnet_vm_ops::effects::NativeFuture,
) -> StepResult {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let method = substring_method(executor, true);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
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
                    entry,
                )
            })
        })
        .unwrap()
}

fn assert_native_source_released(executor: &mut Executor) {
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
            })
        })
        .unwrap();
    collect(executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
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
}

#[test]
fn native_activation_forgotten_access_is_terminal() {
    let mut executor = executor();
    assert_eq!(
        start_native_with_weak_source(&mut executor, native_test_forget_access),
        StepResult::Yield
    );
    assert!(
        matches!(resume(&mut executor), StepResult::Error(VmError::Execution(
        ExecutionError::InternalError(ref message)
    )) if message.contains("invalid native poll result"))
    );
    assert_native_source_released(&mut executor);
}

#[test]
fn native_activation_unregistered_pending_is_terminal() {
    let mut executor = executor();
    assert_eq!(
        start_native_with_weak_source(&mut executor, native_test_pending_without_effect),
        StepResult::Yield
    );
    assert!(
        matches!(resume(&mut executor), StepResult::Error(VmError::Execution(
        ExecutionError::InternalError(ref message)
    )) if message.contains("invalid native poll result"))
    );
    assert_native_source_released(&mut executor);
}

#[test]
fn real_typed_callbacks_resume_after_the_access_grant_quantum() {
    let mut executor = executor();
    crate::stack::native_effects::reset_real_typed_callback_count();
    assert_eq!(
        start_native_with_weak_source(
            &mut executor,
            crate::stack::native_effects::test_typed_callback_quantum,
        ),
        StepResult::Yield
    );
    assert_eq!(
        crate::stack::native_effects::real_typed_callback_count(),
        dotnet_vm_ops::effects::VM_ACCESS_QUANTUM - 1,
        "the initial operand grant consumes one slot in the executor turn"
    );
    let mut complete = false;
    for _ in 0..4 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine.run(gc)
                })
            })
            .unwrap();
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        if result == StepResult::Yield {
            let used = executor
                .with_arena(|arena| {
                    arena.mutate(|_, engine| engine.stack.execution.call_state.driver_work_used)
                })
                .unwrap();
            assert!(used <= 32, "engine work exceeded its quantum: {used}");
        }
        if executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap()
        {
            complete = true;
            break;
        }
    }
    assert!(complete, "typed callback body did not finish");
    assert_eq!(
        crate::stack::native_effects::real_typed_callback_count(),
        33
    );
    assert_native_source_released(&mut executor);
}

#[test]
fn real_typed_callback_leaked_scope_is_rejected_at_poll_boundary() {
    let mut executor = executor();
    crate::stack::native_effects::reset_real_typed_callback_count();
    let result = start_native_with_weak_source(
        &mut executor,
        crate::stack::native_effects::test_typed_callback_leaked_scope,
    );
    assert!(
        matches!(result, StepResult::Error(VmError::Execution(
            ExecutionError::InternalError(ref message)
        )) if message.contains("invalid native poll result")),
        "{result:?}"
    );
    assert_eq!(crate::stack::native_effects::real_typed_callback_count(), 1);
    executor
        .with_arena(|arena| arena.mutate(|_, engine| engine.stack.local.active_borrows.set(0)))
        .unwrap();
    assert_native_source_released(&mut executor);
}

#[test]
fn native_activation_poll_panic_unwinds_and_releases_roots() {
    let mut executor = executor();
    assert_eq!(
        start_native_with_weak_source(&mut executor, native_test_poll_panic),
        StepResult::Yield
    );
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.step(gc)))
                        .is_err()
                );
                assert!(engine.stack.execution.call_state.native.is_empty());
            })
        })
        .unwrap();
    assert_native_source_released(&mut executor);
}

#[test]
fn native_activation_rejects_each_changed_caller_component() {
    for component in ["depth", "ip", "base", "identity"] {
        let mut executor = executor();
        assert_eq!(
            start_native_with_weak_source(&mut executor, native_test_body),
            StepResult::Yield
        );
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    match component {
                        "depth" => {
                            let frames = &mut engine.stack.execution.frame_stack;
                            let info = frames.current_frame().state.info_handle.clone();
                            frames.push_frame(
                                BasePointer::default(),
                                info,
                                Default::default(),
                                Default::default(),
                            );
                        }
                        "ip" => {
                            engine
                                .stack
                                .execution
                                .frame_stack
                                .current_frame_mut()
                                .state
                                .ip += 1
                        }
                        "base" => engine.ves_context(gc).push(StackValue::Int32(7)),
                        "identity" => {
                            let frames = &mut engine.stack.execution.frame_stack;
                            let old_identity = frames.current_frame().identity;
                            let old_depth = frames.len();
                            let info = frames.current_frame().state.info_handle.clone();
                            let replacement = frames.install_frame(
                                BasePointer::default(),
                                info,
                                Default::default(),
                                Default::default(),
                                None,
                            );
                            let recycled = frames.pop().unwrap();
                            drop(recycled);
                            assert_ne!(replacement, old_identity);
                            assert_eq!(frames.len(), old_depth);
                            frames.current_frame_mut().identity = replacement;
                            engine.ves_context(gc).push(StackValue::Int32(19));
                        }
                        _ => unreachable!(),
                    }
                    let result = engine.step(gc);
                    if component == "identity" {
                        assert_eq!(
                            engine
                                .stack
                                .execution
                                .frame_stack
                                .current_frame()
                                .stack_height
                                .as_usize(),
                            1
                        );
                        assert!(matches!(
                            engine.ves_context(gc).peek_stack_at(0),
                            StackValue::Int32(19)
                        ));
                    }
                    result
                })
            })
            .unwrap();
        assert!(
            matches!(result, StepResult::Error(VmError::Execution(
            ExecutionError::InternalError(ref message)
        )) if message.contains("native caller changed")),
            "{component}: {result:?}"
        );
        assert_native_source_released(&mut executor);
    }
}

thread_local! {
    static CALL_TARGET: std::cell::RefCell<Option<MethodDescription>> = const { std::cell::RefCell::new(None) };
}

thread_local! {
    static TYPED_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn native_typed_reference_calls(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let (_, arguments) = fx.vm().await?.prepare_multicast()?;
        for index in 0..2 {
            fx.call(dotnet_vm_ops::effects::NativeCall {
                method: method.clone(),
                generics: GenericLookup::default(),
                arguments: vec![arguments[0].clone()],
            })
            .await?;
            TYPED_CALLS.set(index + 1);
            if index == 0 {
                fx.yield_now().await?;
            }
        }
        let mut vm = fx.vm().await?;
        vm.with(|region| {
            let StackValue::TypedRef(slot) = region.fetch(&arguments[0])? else {
                panic!("expected typed reference");
            };
            assert_eq!(**slot.type_desc(), TypeDescription::NULL);
            let address = slot.value().observe_address().expect("live frame home");
            // SAFETY: F10.FrameHomeChecked — the caller's four-byte home remains live
            // throughout both child calls and has exactly this initialized range.
            unsafe { address.as_ptr().cast::<i32>().write_unaligned(42) };
            Ok::<_, VmError>(())
        })??;
        vm.push_new_string(vec![65])
    })
}

#[test]
fn native_typed_reference_local_survives_collection_between_calls() {
    use crate::stack::ops::LocalOps;
    use dotnet_value::{
        ManagedPtr, TypedReferenceSlot,
        layout::{FieldKey, FieldLayout, FieldLayoutManager, LayoutManager, Scalar},
    };
    use dotnet_vm_data::frame_homes::{FrameHomeLayout, FrameHomes, VariableHome};
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    TYPED_CALLS.set(0);
    let (start, serial) = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let frames = &mut engine.stack.execution.frame_stack;
                let parent = frames.current_frame().state.info_handle.source.parent;
                let index = parent
                    .definition()
                    .methods
                    .iter()
                    .position(|m| m.name == "AcceptTypedReference")
                    .unwrap();
                CALL_TARGET.with(|slot| {
                    *slot.borrow_mut() = Some(MethodDescription::new(
                        parent,
                        GenericLookup::default(),
                        MethodMemberIndex::Method(index),
                    ))
                });
                let serial = frames.issue_home_serial();
                let local_layout = Arc::new(LayoutManager::Scalar(Scalar::Int32));
                let field = FieldLayout {
                    position: 0usize.into(),
                    layout: local_layout.clone(),
                };
                let layout = FieldLayoutManager {
                    fields: [(
                        FieldKey {
                            owner: parent,
                            name: "local".into(),
                        },
                        field,
                    )]
                    .into_iter()
                    .collect(),
                    total_size: 4,
                    alignment: 4,
                    gc_desc: Default::default(),
                    has_ref_fields: false,
                };
                frames.current_frame_mut().homes = FrameHomes::allocate(
                    Arc::new(FrameHomeLayout::new(
                        layout,
                        Box::new([Some(VariableHome {
                            offset: 0,
                            layout: local_layout,
                            value_type: None,
                            scalar_type: None,
                        })]),
                        Box::new([]),
                    )),
                    serial,
                )
                .unwrap();
                let (address, _) = frames.home_block(serial).unwrap();
                let pointer = ManagedPtr::new_frame_home(
                    address,
                    TypeDescription::NULL,
                    serial,
                    ByteOffset::new(0),
                    false,
                );
                let mut ctx = engine.ves_context(gc);
                ctx.set_local(crate::LocalIndex::new(0), StackValue::Int32(2))
                    .unwrap();
                ctx.push(StackValue::null());
                ctx.push(StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
                    pointer.into(),
                    Arc::new(TypeDescription::NULL),
                ))));
                ctx.push(StackValue::Int32(0));
                (
                    ctx.start_native(
                        method,
                        NativeDispatchMode::Call,
                        &GenericLookup::default(),
                        None,
                        Some(native_test_fallback),
                        native_typed_reference_calls,
                    ),
                    serial,
                )
            })
        })
        .unwrap();
    assert!(matches!(
        start,
        StepResult::NativeSuspended(_) | StepResult::Yield
    ));
    let mut collected = false;
    for _ in 0..50 {
        if TYPED_CALLS.get() == 1 && !collected {
            collect(&mut executor);
            collected = true;
        }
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
    assert!(collected);
    assert_eq!(TYPED_CALLS.get(), 2);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .home_block(serial)
                        .is_some()
                );
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.ves_context(gc).get_local(crate::LocalIndex::new(0)),
                    StackValue::Int32(42)
                ));
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

fn native_managed_call_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        for _ in 0..2 {
            let dotnet_vm_ops::effects::NativeValue::Value(value) = fx
                .call(dotnet_vm_ops::effects::NativeCall {
                    method: method.clone(),
                    generics: GenericLookup::default(),
                    arguments: Vec::new(),
                })
                .await?
            else {
                panic!("expected return value")
            };
            let mut vm = fx.vm().await?;
            assert!(vm.with(|region| {
                region
                    .fetch(&value)
                    .map(|v| matches!(v, StackValue::Int32(0)))
            })??);
        }
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn native_activation_managed_calls_through_frames() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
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
    assert!(matches!(first, StepResult::NativeSuspended(_)));
    executor.perform_full_gc().unwrap();
    let mut generations = Vec::new();
    for turn in 0usize..24 {
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    if let Some(destination) = engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .return_destination
                        .and_then(|destination| match destination {
                            dotnet_vm_data::FrameReturnDestination::Native(destination) => {
                                Some(destination)
                            }
                            _ => None,
                        })
                        && generations.last() != Some(&destination.generation)
                    {
                        generations.push(destination.generation);
                    }
                })
            })
            .unwrap();
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let _ = turn;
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
    let state = executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                (
                    engine.stack.execution.frame_stack.len(),
                    (!engine.stack.execution.frame_stack.is_empty())
                        .then(|| engine.stack.execution.frame_stack.current_frame().state.ip),
                    engine
                        .stack
                        .execution
                        .call_state
                        .native
                        .iter()
                        .map(|work| {
                            (
                                work.id.0,
                                matches!(work.activity, NativeActivity::Calling(_)),
                                work.caller_depth,
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            })
        })
        .unwrap();
    assert_eq!(generations, [1, 2], "remaining execution: {state:?}");
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    1
                );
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
fn native_activation_nested_abort_retires_managed_children() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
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
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method.clone(),
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_managed_call_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)));
    let second = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("def")));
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
                    native_test_body,
                )
            })
        })
        .unwrap();
    assert_eq!(second, StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert_eq!(execution.call_state.native.len(), 2);
                assert!(execution.call_state.native[0].id.0 < execution.call_state.native[1].id.0);
                assert_eq!(execution.frame_stack.len(), 2);
            })
        })
        .unwrap();
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

fn native_echo_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        let dotnet_vm_ops::effects::NativeValue::Value(result) = fx
            .call(dotnet_vm_ops::effects::NativeCall {
                method,
                generics: GenericLookup::default(),
                arguments: vec![source],
            })
            .await?
        else {
            panic!("expected string")
        };
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&result).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn native_operation_destination_is_segment_bound_and_single_use() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};

    let mut executor = executor();
    let method = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source_method = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone();
                let index = source_method
                    .parent
                    .definition()
                    .methods
                    .iter()
                    .position(|candidate| candidate.name == "Echo")
                    .unwrap();
                let target = MethodDescription::new(
                    source_method.parent,
                    GenericLookup::default(),
                    MethodMemberIndex::Method(index),
                );
                CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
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
                    native_echo_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)));

    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .return_destination
                else {
                    panic!("expected installed native operation destination");
                };
                let stale = dotnet_vm_data::NativeReturnDestination {
                    segment: dotnet_vm_data::SegmentId(
                        std::num::NonZeroU64::new(u64::MAX).unwrap(),
                    ),
                    ..destination
                };
                let reply = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("reply")));
                {
                    let mut ctx = engine.ves_context(gc);
                    assert!(
                        ctx.deliver_native_return(stale, Some(StackValue::ObjectRef(reply)))
                            .is_err()
                    );
                    assert_eq!(ctx.call_state.native.len(), 1);
                    assert!(
                        ctx.deliver_native_return(destination, Some(StackValue::ObjectRef(reply)))
                            .is_err(),
                        "a live child has not returned to the destination's caller"
                    );
                    ctx.push(StackValue::ObjectRef(reply));
                    assert_eq!(
                        ctx.handle_return(),
                        StepResult::NativeSuspended(destination.id)
                    );
                    assert!(ctx.deliver_native_return(destination, None).is_err());
                    assert_eq!(ctx.call_state.native.len(), 1);
                    assert!(matches!(
                        ctx.call_state.native.last().unwrap().activity,
                        NativeActivity::Runnable
                    ));
                }
                engine.cleanup_native_execution();
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_activation_nested_return_is_copied() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost, NativeValue};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source_method = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone();
                let index = source_method
                    .parent
                    .definition()
                    .methods
                    .iter()
                    .position(|m| m.name == "Echo")
                    .unwrap();
                let target = MethodDescription::new(
                    source_method.parent,
                    GenericLookup::default(),
                    MethodMemberIndex::Method(index),
                );
                CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method.clone(),
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_echo_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                let Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) =
                    execution.frame_stack.current_frame().return_destination
                else {
                    panic!("expected native operation destination");
                };
                assert_eq!(destination.generation, 1);
                let control = &execution.call_state.native[0].owner.control;
                assert!(
                    control
                        .reply_call(destination.generation + 1, NativeValue::Void)
                        .is_err()
                );
            })
        })
        .unwrap();
    let inner = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("def")));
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
                    native_test_body,
                )
            })
        })
        .unwrap();
    assert_eq!(inner, StepResult::Yield);
    executor.perform_full_gc().unwrap();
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
                    panic!("expected string")
                };
                let inner = result.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("expected string")
                };
                assert_eq!(&chars[..], &[100, 101, 102]);
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

fn native_call_with_operands_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let _ = fx
            .call(dotnet_vm_ops::effects::NativeCall {
                method,
                generics: GenericLookup::default(),
                arguments: Vec::new(),
            })
            .await?;
        Ok(())
    })
}

#[test]
fn native_activation_rejects_call_with_unconsumed_operands() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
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
                    native_call_with_operands_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

fn native_nested_intrinsic_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let (source, start, length) = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            let source = vm.pop_string()?;
            let start = vm.with(|region| region.root(StackValue::Int32(0)))??;
            let length = vm.with(|region| region.root(StackValue::Int32(LENGTH as i32)))??;
            (source, start, length)
        };
        let dotnet_vm_ops::effects::NativeValue::Value(result) = fx
            .call(dotnet_vm_ops::effects::NativeCall {
                method,
                generics: GenericLookup::default(),
                arguments: vec![source, start, length],
            })
            .await?
        else {
            panic!("expected string")
        };
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&result).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

thread_local! {
    static NATIVE_CALLS_COMPLETED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn native_many_managed_calls_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let source = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            vm.pop_string()?
        };
        for _ in 0..40 {
            let dotnet_vm_ops::effects::NativeValue::Value(value) = fx
                .call(dotnet_vm_ops::effects::NativeCall {
                    method: method.clone(),
                    generics: GenericLookup::default(),
                    arguments: Vec::new(),
                })
                .await?
            else {
                panic!("expected scalar child result")
            };
            drop(value);
            NATIVE_CALLS_COMPLETED.with(|calls| calls.set(calls.get() + 1));
        }
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn bounded_driver_yields_with_a_traced_native_continuation() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    NATIVE_CALLS_COMPLETED.set(0);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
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
                    native_many_managed_calls_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)));

    let first_quantum = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.run(gc)
            })
        })
        .unwrap();
    assert_eq!(first_quantum, StepResult::Yield);
    let work_used = executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| engine.stack.execution.call_state.driver_work_used)
        })
        .unwrap();
    assert_eq!(work_used, 32, "a yielded quantum consumes its exact bound");
    let completed_at_yield = NATIVE_CALLS_COMPLETED.get();
    assert!(completed_at_yield > 0 && completed_at_yield < 40);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let native = &engine.stack.execution.call_state.native;
                assert!(!native.is_empty());
                assert!(native.iter().any(|work| work.owner.future.is_some()));
            })
        })
        .unwrap();

    let mut complete = false;
    for _ in 0..16 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine.run(gc)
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
            complete = true;
            break;
        }
    }
    assert!(complete, "native continuation did not resume");
    assert_eq!(NATIVE_CALLS_COMPLETED.get(), 40);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn bounded_driver_handles_managed_depth_past_legacy_limit_and_gc_safepoint() {
    const LEGACY_MANAGED_FRAME_LIMIT: i32 = 65_536;
    const SAFEPOINT_DEPTH: usize = 32_768;

    let mut executor = executor();
    let mut resolution = Resolution::new(Module::new("DeepManagedChain.dll"));
    resolution.assembly = Some(Assembly::new("DeepManagedChain"));
    let mut ty = TypeDefinition::new(None, "DeepManagedChain");
    ty.flags.before_field_init = true;
    let type_index = resolution.push_type_definition(ty);

    let int32 = ParameterType::Value(MethodType::Base(Box::new(BaseType::Int32)));
    let mut signature = parameterless_i32_signature();
    signature.parameters.push(Parameter(vec![], int32.clone()));
    signature.return_type = ReturnType(vec![], Some(int32));
    let recursive_index = resolution.push_method(
        type_index,
        Method::new(Accessibility::Public, signature, "Recurse", None),
    );
    resolution[recursive_index].body = Some(make_test_method!(
        max_stack: 2,
        instructions: vec![
            Instruction::LoadArgument(0),
            Instruction::LoadConstantInt32(0),
            Instruction::BranchEqual(8),
            Instruction::LoadArgument(0),
            Instruction::LoadConstantInt32(1),
            Instruction::Subtract,
            Instruction::Call {
                tail_call: false,
                param0: MethodSource::User(UserMethod::Definition(recursive_index)),
            },
            Instruction::Return,
            Instruction::LoadConstantInt32(0),
            Instruction::Return,
        ]
    ));
    let resolution = executor.shared.loader.register_owned_assembly(resolution);
    let ty = TypeDescription::new(resolution, type_index);
    let recursive =
        MethodDescription::new(ty, GenericLookup::default(), MethodMemberIndex::Method(0));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::Int32(LEGACY_MANAGED_FRAME_LIMIT + 1));
                assert_eq!(
                    ctx.dispatch_method(recursive, GenericLookup::default()),
                    StepResult::FramePushed
                );
            })
        })
        .unwrap();

    let mut maximum_depth = 0usize;
    loop {
        let (result, depth, work) = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let result = engine.run(gc);
                    (
                        result,
                        engine.stack.execution.frame_stack.len(),
                        engine.stack.execution.call_state.driver_work_used,
                    )
                })
            })
            .unwrap();
        maximum_depth = maximum_depth.max(depth);
        assert_eq!(
            result,
            StepResult::Yield,
            "deep chain ended before safepoint"
        );
        assert_eq!(
            work, 32,
            "each yielded quantum must debit exactly 32 transitions"
        );
        if depth >= SAFEPOINT_DEPTH {
            break;
        }
    }

    let depth_at_safepoint = executor
        .with_arena(|arena| arena.mutate(|_, engine| engine.stack.execution.frame_stack.len()))
        .unwrap();
    collect(&mut executor);
    assert_eq!(
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| engine.stack.execution.frame_stack.len())
            })
            .unwrap(),
        depth_at_safepoint,
        "a collection safepoint must retain the suspended call chain"
    );

    loop {
        let (result, depth, work) = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let result = engine.run(gc);
                    (
                        result,
                        engine.stack.execution.frame_stack.len(),
                        engine.stack.execution.call_state.driver_work_used,
                    )
                })
            })
            .unwrap();
        maximum_depth = maximum_depth.max(depth);
        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
        match result {
            StepResult::Yield => assert_eq!(work, 32),
            StepResult::Return => break,
            other => panic!("unexpected deep-chain result: {other:?}"),
        }
    }
    assert_eq!(
        executor
            .with_arena(|arena| arena.mutate(|_, engine| engine.stack.execution.frame_stack.len()))
            .unwrap(),
        0
    );
    assert!(
        maximum_depth > LEGACY_MANAGED_FRAME_LIMIT as usize,
        "observed managed chain depth {maximum_depth} did not exceed the legacy limit"
    );
}

#[test]
fn native_activation_calls_suspending_intrinsic() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method.clone()));
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::new(payload())));
                engine.stack.execution.call_state.native_driver_active = true;
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                let first = ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_nested_intrinsic_body,
                );
                drop(ctx);
                engine.stack.execution.call_state.native_driver_active = false;
                first
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(engine.stack.execution.call_state.native.len(), 1);
            })
        })
        .unwrap();
    executor.perform_full_gc().unwrap();
    let (first_quantum, child_used_its_first_poll_grant) = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let result = engine.run(gc);
                let state = &engine.stack.execution.call_state;
                let child_used_its_first_poll_grant = state.native.iter().any(|work| {
                    work.parent_destination.is_some()
                        && work.last_polled_turn == Some(state.driver_turn)
                        && work.operands.is_empty()
                });
                (result, child_used_its_first_poll_grant)
            })
        })
        .unwrap();
    assert!(
        !matches!(first_quantum, StepResult::Error(_)),
        "{first_quantum:?}"
    );
    assert!(
        child_used_its_first_poll_grant,
        "the native child must consume its operands during its first poll in the parent's run turn"
    );
    for _ in 0..8 {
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
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn native_activation_rejects_reply_from_wrong_root_set() {
    use dotnet_vm_ops::effects::{
        NativeBackend, NativeDispatchMode, NativeIntrinsicHost, NativeRegion, NativeValue,
    };
    struct EmptyBackend<'gc>(Vec<StackValue<'gc>>);
    impl<'gc> NativeBackend<'gc> for EmptyBackend<'gc> {
        fn stop_requested(&self) -> bool {
            false
        }
        fn active_scope_depth(&self) -> usize {
            0
        }
        fn operands(&mut self) -> &mut Vec<StackValue<'gc>> {
            &mut self.0
        }
        fn push_new_string(&mut self, _: Vec<u16>) -> Result<(), VmError> {
            unreachable!()
        }
    }
    let mut executor = executor();
    let method = substring_method(&executor, true);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let handle = unsafe { test_gc_handle(gc, engine) };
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
                let source = ObjectRef::new(handle, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(handle);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                let first = ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_managed_call_body,
                );
                assert!(matches!(first, StepResult::NativeSuspended(_)));
                let wrong_set = gc_arena::DynamicRootSet::new(gc);
                let foreign = ObjectRef::new(handle, HeapStorage::Str(CLRString::from("wrong")));
                let mut backend = EmptyBackend(Vec::new());
                let wrong = NativeRegion::new(gc, wrong_set, &mut backend)
                    .root(StackValue::ObjectRef(foreign))
                    .unwrap();
                let execution = &mut engine.stack.execution;
                let child = execution.frame_stack.pop().unwrap();
                let Some(dotnet_vm_data::FrameReturnDestination::Native(destination)) =
                    child.return_destination
                else {
                    panic!("expected native operation destination");
                };
                execution.evaluation_stack.truncate(child.base.arguments);
                drop(child);
                let work = execution.call_state.native.last_mut().unwrap();
                work.owner
                    .control
                    .reply_call(destination.generation, NativeValue::Value(wrong))
                    .unwrap();
                work.activity = NativeActivity::Runnable;
                engine.step(handle)
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::Error(_)));
    assert!(format!("{result:?}").contains("mismatched native root set"));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| assert!(engine.stack.execution.call_state.native.is_empty()))
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[cfg(feature = "multithreading")]
#[test]
fn native_activation_foreign_child_return_survives_collection() {
    use crate::{
        test_utils::{
            foreign_reference::{decode_reference, encode_reference},
            worker::Worker,
        },
        threading::ThreadManagerOps,
    };
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    use std::{sync::mpsc, thread, time::Duration};

    let mut executor = executor();
    let method = substring_method(&executor, true);
    let shared = executor.shared.clone();
    let owner_shared = shared.clone();
    let (send, receive) = mpsc::channel();
    let (command, commands) = mpsc::channel::<()>();
    let (witness, observations) = mpsc::channel();
    let worker = thread::spawn(move || {
        let mut owner = Executor::new(owner_shared.clone());
        let id = owner.thread_id;
        let encoded = owner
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
                    encode_reference(source)
                })
            })
            .unwrap();
        send.send(encoded).unwrap();
        loop {
            owner_shared
                .thread_manager
                .safe_point(id, &owner_shared.gc_coordinator);
            match commands.recv_timeout(Duration::from_millis(1)) {
                Ok(()) => {
                    let alive = owner
                        .with_arena(|arena| {
                            arena.mutate(|_, engine| {
                                // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                                unsafe { engine.stack.shared.gc_handles.get(0) }
                                    .unwrap()
                                    .0
                                    .0
                                    .is_some()
                            })
                        })
                        .unwrap();
                    witness.send(alive).unwrap();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    let owner = Worker::new(worker, command);
    let encoded = receive
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
        .unwrap();
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source_method = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone();
                let index = source_method
                    .parent
                    .definition()
                    .methods
                    .iter()
                    .position(|m| m.name == "Echo")
                    .unwrap();
                let target = MethodDescription::new(
                    source_method.parent,
                    GenericLookup::default(),
                    MethodMemberIndex::Method(index),
                );
                CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
                let source = decode_reference(encoded, gc);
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
                    native_echo_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)));
    for _ in 0..1 {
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
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(engine.stack.execution.frame_stack.len(), 2);
                let work = engine.stack.execution.call_state.native.last().unwrap();
                assert!(matches!(work.activity, NativeActivity::Calling(_)));
                assert!(work.operands.is_empty());
                assert!(work.outputs.is_empty());
            })
        })
        .unwrap();
    executor.perform_full_gc().unwrap();
    owner.resources().send(()).unwrap();
    assert!(
        observations
            .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
            .unwrap()
    );
    for _ in 0..8 {
        let active = executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| !engine.stack.execution.call_state.native.is_empty())
            })
            .unwrap();
        if !active {
            break;
        }
        let outcome = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine.step_outcome(gc)
                })
            })
            .unwrap();
        assert!(!matches!(
            outcome,
            crate::dispatch::DriverOutcome::HostFailure(_)
        ));
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                let [StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    engine.stack.execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected string")
                };
                let inner = result.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("expected string")
                };
                assert_eq!(&chars[..], &[97, 98, 99]);
            })
        })
        .unwrap();
    executor.perform_full_gc().unwrap();
    owner.resources().send(()).unwrap();
    assert!(
        !observations
            .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
            .unwrap()
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
    owner.finish().unwrap();
}

#[path = "../condition_wait_tests.rs"]
mod condition_wait_tests;

#[cfg(feature = "multithreading")]
#[test]
fn managed_join_returns_before_native_worker_exits() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    use std::time::{Duration, Instant};

    let mut executor = executor();
    let method = test_constructor_method(&executor);
    boundary_start(&mut executor);
    let shared = executor.shared.clone();
    let (release, held) = mpsc::channel();
    let (ready, published) = mpsc::channel();
    let completion = shared.workers.spawn_with_completion_hook(
        || ExecutorResult::Exited(0),
        move || {
            ready.send(()).unwrap();
            let _ = held.recv_timeout(Duration::from_secs(5));
        },
    );
    published
        .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(5)))
        .unwrap();
    let start = Instant::now();
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — this engine is the live root throughout the mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let thread = ObjectRef::new(gc, HeapStorage::Str(CLRString::new(vec![])));
                let ptr = thread.as_ptr().unwrap();
                engine.stack.shared.workers.register_managed_thread(
                    ptr,
                    crate::threading::workers::ManagedThreadMetadata {
                        id: 1,
                        started: true,
                        background: false,
                        completion_index: Some(completion.index()),
                        retained: StdArc::new(AtomicBool::new(true)),
                        control: Default::default(),
                    },
                );
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(thread));
                ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &Default::default(),
                    None,
                    None,
                    |fx| Box::pin(dotnet_intrinsics_threading::thread::thread_join(fx)),
                )
            })
        })
        .unwrap();
    let elapsed = start.elapsed();
    let released = release.send(()).is_ok();
    drop(executor);
    shared.shutdown_workers();
    assert!(matches!(result, StepResult::Jump(1)));
    assert!(released, "native worker exited before Join returned");
    assert!(
        elapsed < Duration::from_secs(4),
        "Join waited for the native worker"
    );
}

/// `Thread.Start` marks the thread started before publishing its worker completion. A Join
/// in that window must pick up the completion once it is published rather than wait forever.
#[cfg(feature = "multithreading")]
#[test]
fn managed_join_resolves_completion_published_after_start() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    use std::time::Duration;

    let mut executor = executor();
    let method = test_constructor_method(&executor);
    boundary_start(&mut executor);
    let shared = executor.shared.clone();
    let metadata = |completion_index| crate::threading::workers::ManagedThreadMetadata {
        id: 1,
        started: true,
        background: false,
        completion_index,
        retained: StdArc::new(AtomicBool::new(true)),
        control: Default::default(),
    };
    let (first, ptr) = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — this engine is the live root throughout the mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let thread = ObjectRef::new(gc, HeapStorage::Str(CLRString::new(vec![])));
                let ptr = thread.as_ptr().unwrap();
                engine
                    .stack
                    .shared
                    .workers
                    .register_managed_thread(ptr, metadata(None));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(thread));
                let result = ctx.start_native(
                    method,
                    NativeDispatchMode::Call,
                    &Default::default(),
                    None,
                    None,
                    |fx| Box::pin(dotnet_intrinsics_threading::thread::thread_join(fx)),
                );
                (result, ptr)
            })
        })
        .unwrap();
    assert_eq!(
        first,
        StepResult::Yield,
        "Join completed before the thread was published"
    );
    assert!(
        shared.workers.wake_subscriber_count() > 0,
        "Join registers before parking"
    );
    let wake = executor.test_wake_endpoint();
    let token_gap_sequence = wake.observe();
    let (release, held) = std::sync::mpsc::channel();
    let completion = shared.workers.spawn_managed_owner(ptr, move |running| {
        held.recv().unwrap();
        running.complete(ExecutorResult::Exited(0)).retire();
    });
    let deadline =
        std::time::Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(5));
    wake.wait(token_gap_sequence, Some(deadline));
    let published = shared
        .workers
        .managed_completion(ptr)
        .expect("worker token is published after Join subscribed");
    assert!(
        !published.is_finished(),
        "worker remains behind the completion gate"
    );
    let terminal_sequence = wake.observe();
    release.send(()).unwrap();
    wake.wait(terminal_sequence, Some(deadline));
    assert!(
        completion.is_finished(),
        "terminal completion wakes the Joiner"
    );
    assert_eq!(resume(&mut executor), StepResult::Continue);
    drop(executor);
    shared.shutdown_workers();
}

#[path = "../native_return_tests.rs"]
mod native_return_tests;

#[test]
fn native_error_retires_initializer_frame_before_future_drop() {
    use ByteOffset;
    use dotnet_value::{
        ManagedPtr,
        layout::{FieldLayoutManager, GcDesc},
        object::Object as ObjectInstance,
        storage::FieldStorage,
    };
    use std::{cell::Cell, rc::Rc};
    struct Witness {
        inner: dotnet_vm_ops::effects::NativeFuture,
        layout: Arc<FieldLayoutManager>,
        retired: Rc<Cell<Option<bool>>>,
    }
    impl Future for Witness {
        type Output = dotnet_vm_ops::effects::NativeResult;
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            self.inner.as_mut().poll(cx)
        }
    }
    impl Drop for Witness {
        fn drop(&mut self) {
            // The child's transient stack value holds the only other layout reference.
            self.retired.set(Some(Arc::strong_count(&self.layout) == 1));
        }
    }
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "RetireErrorSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
    let retired = Rc::new(Cell::new(None));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let execution = &mut engine.stack.execution;
                assert!(
                    execution
                        .frame_stack
                        .current_frame()
                        .state
                        .info_handle
                        .is_cctor
                );
                let layout = Arc::new(FieldLayoutManager {
                    fields: Default::default(),
                    total_size: 1,
                    alignment: 1,
                    gc_desc: GcDesc::default(),
                    has_ref_fields: false,
                });
                let obj = ObjectInstance::new(
                    TypeDescription::NULL,
                    GenericLookup::default(),
                    FieldStorage::new(layout.clone(), vec![0]),
                );
                let base =
                    obj.with_data(|data| std::ptr::NonNull::new(data.as_ptr().cast_mut()).unwrap());
                execution.evaluation_stack.push(StackValue::ManagedPtr(
                    ManagedPtr::new_transient(
                        Some(base),
                        TypeDescription::NULL,
                        obj,
                        ByteOffset::new(0),
                    )
                    .into(),
                ));
                let work = execution.call_state.native.last_mut().unwrap();
                let inner = work.owner.future.take().unwrap();
                work.owner.future = Some(Box::pin(Witness {
                    inner,
                    layout,
                    retired: retired.clone(),
                }));
                assert!(matches!(
                    engine.ves_context(gc).advance_native_effect(),
                    StepResult::Error(_)
                ));
                assert_eq!(
                    retired.get(),
                    Some(true),
                    "child-owned stack value must be released before future drop"
                );
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert!(engine.stack.execution.call_state.native.is_empty());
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
fn native_future_owner_revokes_control_before_drop() {
    use dotnet_vm_ops::effects::{NativeControl, NativeInvocation, VmEffects};
    use std::{
        cell::Cell,
        future::Future,
        rc::Rc,
        task::{Context, Poll, Waker},
    };
    struct Probe {
        effects: VmEffects,
        rejected: Rc<Cell<bool>>,
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            let request = self.effects.yield_now();
            let mut request = std::pin::pin!(request);
            let mut cx = Context::from_waker(Waker::noop());
            self.rejected.set(matches!(
                request.as_mut().poll(&mut cx),
                Poll::Ready(Err(_))
            ));
        }
    }
    let control = NativeControl::new();
    let rejected = Rc::new(Cell::new(false));
    let probe = Probe {
        effects: control
            .effects(NativeInvocation {
                start: 0,
                length: 0,
                parameter_count: 0,
            })
            .unwrap(),
        rejected: rejected.clone(),
    };
    let future = Box::pin(async move {
        let _probe = probe;
        pending::<()>().await;
        Ok(())
    });
    let owner = crate::stack::context::NativeFutureOwner {
        control,
        future: Some(future),
    };
    drop(owner);
    assert!(rejected.get(), "future destructor must see revoked control");
}

#[test]
fn real_typed_callback_control_is_revoked_before_abandoned_future_drop() {
    use dotnet_vm_ops::effects::{NativeControl, NativeFuture, NativeInvocation};
    use std::{cell::Cell, rc::Rc};

    struct Witness {
        inner: NativeFuture,
        control: Rc<NativeControl>,
        rejected: Rc<Cell<bool>>,
    }
    impl Future for Witness {
        type Output = dotnet_vm_ops::effects::NativeResult;
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            self.inner.as_mut().poll(cx)
        }
    }
    impl Drop for Witness {
        fn drop(&mut self) {
            self.rejected.set(
                self.control
                    .effects(NativeInvocation {
                        start: 0,
                        length: 0,
                        parameter_count: 0,
                    })
                    .is_err(),
            );
        }
    }

    let mut executor = executor();
    crate::stack::native_effects::reset_real_typed_callback_count();
    assert_eq!(
        start_native_with_weak_source(
            &mut executor,
            crate::stack::native_effects::test_typed_callback_then_yield,
        ),
        StepResult::Yield
    );
    assert_eq!(crate::stack::native_effects::real_typed_callback_count(), 1);
    let rejected = Rc::new(Cell::new(false));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                let execution = &mut engine.stack.execution;
                let work = execution.call_state.native.last_mut().unwrap();
                let inner = work.owner.future.take().unwrap();
                work.owner.future = Some(Box::pin(Witness {
                    inner,
                    control: work.owner.control.clone(),
                    rejected: rejected.clone(),
                }));
                engine.cleanup_native_execution();
            })
        })
        .unwrap();
    assert!(
        rejected.get(),
        "the real callback future must observe revoked access"
    );
    assert_native_source_released(&mut executor);
}

#[cfg(feature = "multithreading")]
#[test]
fn worker_teardown_cleans_native_before_retiring_caller() {
    use ByteOffset;
    use dotnet_value::{
        ManagedPtr,
        layout::{FieldLayoutManager, GcDesc},
        object::Object as ObjectInstance,
        storage::FieldStorage,
    };
    use std::{
        sync::{
            Arc as StdArc,
            atomic::{AtomicUsize, Ordering as AtomicOrdering},
        },
        time::Duration,
    };
    struct Witness {
        inner: dotnet_vm_ops::effects::NativeFuture,
        layout: Arc<FieldLayoutManager>,
        result: StdArc<AtomicUsize>,
    }
    impl Future for Witness {
        type Output = dotnet_vm_ops::effects::NativeResult;
        fn poll(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Self::Output> {
            self.inner.as_mut().poll(cx)
        }
    }
    impl Drop for Witness {
        fn drop(&mut self) {
            // The caller's transient stack value must outlive native cleanup.
            self.result.store(
                if Arc::strong_count(&self.layout) == 2 {
                    2
                } else {
                    1
                },
                AtomicOrdering::SeqCst,
            );
        }
    }
    let (executor, _) = boundary_executor_with_initializer(false, true);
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
    drop(executor);
    let result = StdArc::new(AtomicUsize::new(0));
    let worker_result = result.clone();
    let worker_state = state.clone();
    let completion = state.workers.spawn_owner(move |running| {
        WORKER_START_TEST_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |executor| {
                initializer_test_subject(executor, "WorkerTeardownSubject");
                let layout = Arc::new(FieldLayoutManager {
                    fields: Default::default(),
                    total_size: 1,
                    alignment: 1,
                    gc_desc: GcDesc::default(),
                    has_ref_fields: false,
                });
                executor
                    .with_arena(|arena| {
                        arena.mutate_root(|gc, engine| {
                            // SAFETY: F1.GcHandleRooted — the engine is rooted throughout this mutation.
                            let gc = unsafe { test_gc_handle(gc, engine) };
                            let obj = ObjectInstance::new(
                                TypeDescription::NULL,
                                GenericLookup::default(),
                                FieldStorage::new(layout.clone(), vec![0]),
                            );
                            let base = obj.with_data(|data| {
                                std::ptr::NonNull::new(data.as_ptr().cast_mut()).unwrap()
                            });
                            engine.ves_context(gc).push(StackValue::ManagedPtr(
                                ManagedPtr::new_transient(
                                    Some(base),
                                    TypeDescription::NULL,
                                    obj,
                                    ByteOffset::new(0),
                                )
                                .into(),
                            ));
                        })
                    })
                    .unwrap();
                assert!(matches!(
                    start_initializer_test(executor),
                    StepResult::NativeSuspended(_)
                ));
                executor
                    .with_arena(|arena| {
                        arena.mutate_root(|_, engine| {
                            let execution = &mut engine.stack.execution;
                            assert!(
                                execution
                                    .frame_stack
                                    .current_frame()
                                    .state
                                    .info_handle
                                    .is_cctor
                            );
                            let work = execution.call_state.native.last_mut().unwrap();
                            let inner = work.owner.future.take().unwrap();
                            work.owner.future = Some(Box::pin(Witness {
                                inner,
                                layout,
                                result: worker_result,
                            }));
                        })
                    })
                    .unwrap();
                ExecutorResult::Error(
                    ExecutionError::InternalError("injected worker failure".into()).into(),
                )
            }))
        });
        Executor::run_thread_start(worker_state, method, GenericLookup::default(), running);
    });
    let deadline =
        std::time::Instant::now() + crate::test_utils::reply_wait(Duration::from_secs(30));
    while !completion.is_finished() && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    let finished = completion.is_finished();
    let outcome = completion.take_outcome();
    state.shutdown_workers();
    assert!(finished, "worker did not finish");
    assert!(matches!(outcome, Some(Ok(ExecutorResult::Error(_)))));
    assert_eq!(
        result.load(AtomicOrdering::SeqCst),
        2,
        "caller roots must survive until native future cleanup"
    );
}

/// CoreLib layout sufficient to inspect exceptions created without constructors.
fn validation_executor() -> Executor {
    validation_executor_with_fields(true)
}

fn validation_executor_with_fields(fields: bool) -> Executor {
    let executor = executor();
    let mut core = Resolution::new(Module::new("System.Private.CoreLib.dll"));
    core.assembly = Some(Assembly::new("System.Private.CoreLib"));
    let mut ty = TypeDefinition::new(None, "Object");
    ty.namespace = Some("System".into());
    let object = core.push_type_definition(ty);
    let mut ty = TypeDefinition::new(None, "Exception");
    ty.namespace = Some("System".into());
    ty.extends = Some(object.into());
    let exception = core.push_type_definition(ty);
    if fields {
        core.push_field(
            exception,
            Field::instance(
                Accessibility::Private,
                "_message",
                MemberType::Base(Box::new(BaseType::String)),
            ),
        );
    }
    let mut ty = TypeDefinition::new(None, "ArgumentException");
    ty.namespace = Some("System".into());
    ty.extends = Some(exception.into());
    let argument = core.push_type_definition(ty);
    if fields {
        core.push_field(
            argument,
            Field::instance(
                Accessibility::Private,
                "_paramName",
                MemberType::Base(Box::new(BaseType::String)),
            ),
        );
    }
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
    executor.shared.loader.register_owned_assembly(core.clone());
    core.assembly = Some(Assembly::new("mscorlib"));
    executor.shared.loader.register_owned_assembly(core);
    executor
}

fn assert_validation_exception<'gc>(
    ctx: &mut crate::stack::VesContext<'_, 'gc>,
    result: StepResult,
    expected: &str,
    message: &str,
    parameter: Option<&str>,
) {
    assert_eq!(result, StepResult::Exception);
    let exception = match *ctx.exception_mode {
        ExceptionState::Filtering(state) => state.exception,
        ExceptionState::Throwing(exception, _) => exception,
        _ => panic!("expected managed exception"),
    };
    assert_eq!(
        exception.as_object(|obj| obj.description.type_name()),
        expected
    );
    let exception_type = ctx.shared.loader.corlib_type("System.Exception").unwrap();
    let text = exception.as_object(|obj| {
        let field = obj
            .instance_storage
            .field::<ObjectRef>(exception_type, "_message")
            .unwrap();
        // SAFETY: F1.GcHandleRooted — the exception is live in this mutation and its
        // traced string field retains the text being asserted.
        unsafe { field.read_reference() }
    });
    assert_eq!(
        {
            let handle = text.0.unwrap();
            let inner = handle.borrow();
            match &inner.storage {
                HeapStorage::Str(chars) => String::from_utf16_lossy(chars),
                _ => panic!("message is not a string"),
            }
        },
        message
    );
    if let Some(parameter) = parameter {
        let argument_type = ctx
            .shared
            .loader
            .corlib_type("System.ArgumentException")
            .unwrap();
        let text = exception.as_object(|obj| {
            let field = obj
                .instance_storage
                .field::<ObjectRef>(argument_type, "_paramName")
                .unwrap();
            // SAFETY: F1.GcHandleRooted — the exception is live in this mutation and its
            // traced string field retains the text being asserted.
            unsafe { field.read_reference() }
        });
        assert_eq!(
            {
                let handle = text.0.unwrap();
                let inner = handle.borrow();
                match &inner.storage {
                    HeapStorage::Str(chars) => String::from_utf16_lossy(chars),
                    _ => panic!("parameter is not a string"),
                }
            },
            parameter
        );
    }
    assert!(ctx.call_state.native.is_empty());
}

#[test]
fn synchronous_exception_fields_and_address_failures() {
    use crate::stack::ops::ExceptionOps;
    let mut executor = validation_executor();
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let result = ctx.throw_argument_out_of_range("index");
                assert_validation_exception(
                    &mut ctx,
                    result,
                    "System.ArgumentOutOfRangeException",
                    "index",
                    Some("index"),
                );
                for argument in [true, false] {
                    *ctx.exception_mode = ExceptionState::None;
                    let result = if argument {
                        crate::instructions::stack_ops::ldarga(&mut ctx, u16::MAX)
                    } else {
                        crate::instructions::stack_ops::ldloca(&mut ctx, u16::MAX)
                    };
                    assert_validation_exception(
                        &mut ctx,
                        result,
                        "System.InvalidProgramException",
                        "Common Language Runtime detected an invalid program.",
                        None,
                    );
                }
            });
        })
        .unwrap();
}

#[test]
fn exception_fields_are_optional_and_empty_message_stays_null() {
    use crate::stack::ops::{ExceptionOps, UnifiedDispatchTarget, VmCallOps};
    for native in [false, true] {
        let mut executor = validation_executor_with_fields(false);
        let method = substring_method(&executor, true);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let mut ctx = engine.ves_context(gc);
                    let result = if native {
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
                        ctx.push(StackValue::Int32(-1));
                        ctx.push(StackValue::Int32(0));
                        ctx.unified_dispatch(
                            UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                            None,
                        )
                    } else {
                        ctx.throw_argument_out_of_range("index")
                    };
                    assert_eq!(result, StepResult::Exception);
                    let exception = match *ctx.exception_mode {
                        ExceptionState::Filtering(state) => state.exception,
                        ExceptionState::Throwing(exception, _) => exception,
                        _ => panic!("expected managed exception"),
                    };
                    assert_eq!(
                        exception.as_object(|obj| obj.description.type_name()),
                        "System.ArgumentOutOfRangeException"
                    );
                    for (owner, name) in [
                        ("System.Exception", "_message"),
                        ("System.ArgumentException", "_paramName"),
                    ] {
                        let owner = ctx.shared.loader.corlib_type(owner).unwrap();
                        assert!(
                            !exception.as_object(|obj| obj.instance_storage.has_field(owner, name))
                        );
                    }
                })
            })
            .unwrap();
    }
    let mut executor = validation_executor();
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                assert_eq!(
                    ctx.throw_by_name_with_message("System.ArgumentException", ""),
                    StepResult::Exception
                );
                let ExceptionState::Throwing(exception, _) = *ctx.exception_mode else {
                    panic!("expected managed exception")
                };
                let owner = ctx.shared.loader.corlib_type("System.Exception").unwrap();
                let message = exception.as_object(|obj| {
                    let field = obj
                        .instance_storage
                        .field::<ObjectRef>(owner, "_message")
                        .unwrap();
                    // SAFETY: F1.GcHandleRooted — the exception is live in this mutation and its
                    // traced string field retains the text being asserted.
                    unsafe { field.read_reference() }
                });
                assert!(message.0.is_none());
            })
        })
        .unwrap();
}

#[test]
fn exception_fields_survive_collection_for_sync_and_native_dispatch() {
    use crate::stack::ops::{ExceptionOps, UnifiedDispatchTarget, VmCallOps};
    for native in [false, true] {
        let mut executor = validation_executor();
        let method = substring_method(&executor, true);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let mut ctx = engine.ves_context(gc);
                    let result = if native {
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
                        ctx.push(StackValue::Int32(-1));
                        ctx.push(StackValue::Int32(0));
                        ctx.unified_dispatch(
                            UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                            None,
                        )
                    } else {
                        ctx.throw_argument_out_of_range("startIndex")
                    };
                    assert_validation_exception(
                        &mut ctx,
                        result,
                        "System.ArgumentOutOfRangeException",
                        "startIndex",
                        Some("startIndex"),
                    );
                });
                arena.finish_cycle();
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let mut ctx = engine.ves_context(gc);
                    assert_validation_exception(
                        &mut ctx,
                        StepResult::Exception,
                        "System.ArgumentOutOfRangeException",
                        "startIndex",
                        Some("startIndex"),
                    );
                });
            })
            .unwrap();
    }
}

#[test]
fn deep_delegate_redirects_and_mixed_managed_calls_share_the_driver_quantum() {
    use dotnet_vm_ops::MemoryOps;
    use std::{path::Path, process::Command};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dotnet-cli");
    let output = std::env::temp_dir().join(format!(
        "dotnet-deep-redirect-{}-{}",
        std::process::id(),
        if cfg!(feature = "multithreading") {
            "mt"
        } else {
            "st"
        }
    ));
    std::fs::create_dir_all(&output).unwrap();
    let source = output.join("DeepRedirect.cs");
    std::fs::write(
        &source,
        r#"using System;
public static class Program {
    private delegate int Callback(int remaining);
    private static readonly Callback Next = Recurse;
    private static readonly Callback Throwing = Fail;
    private static int Recurse(int remaining) {
        if (remaining == 0) return 42;
        return ThroughManagedCall(remaining - 1);
    }
    private static int ThroughManagedCall(int remaining) => Next(remaining);
    private static int Fail(int _) => throw new InvalidOperationException();
    public static int Main() {
        int result = Next(600);
        string[] left = { "red", "green" };
        string[] right = { "red", "green" };
        if (!left.AsSpan().SequenceEqual(right.AsSpan())) return 3;
        try { throw new ApplicationException(); }
        catch (ApplicationException) when (Throwing(0) != 0) { return 1; }
        catch (ApplicationException) { return result == 42 ? 42 : 2; }
    }
}
public abstract class RedirectBase {
    public abstract int Recurse(int remaining);
}
public sealed class RedirectImplementation : RedirectBase {
    public override int Recurse(int remaining) {
        if (remaining == 0) return 17;
        return ((RedirectBase)this).Recurse(remaining - 1);
    }
}"#,
    )
    .unwrap();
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
    let resolution = loader
        .load_resolution_from_file(output.join("SingleFile.dll"))
        .unwrap();
    let EntryPoint::Method(entry) = resolution.entry_point.expect("entrypoint") else {
        panic!("method entrypoint expected")
    };
    let owner = TypeDescription::new(resolution, entry.parent_type());
    let index = owner
        .definition()
        .methods
        .iter()
        .position(|method| std::ptr::eq(method, &resolution.definition()[entry]))
        .unwrap();
    let entry = MethodDescription::new(
        owner,
        GenericLookup::default(),
        MethodMemberIndex::Method(index),
    );
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the executor owns its loader"
    )]
    let shared = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let mut executor = Executor::new(shared.clone());
    executor.entrypoint(entry).unwrap();

    crate::dispatch::MAX_EXECUTION_DRIVER_DEPTH.with(|depth| depth.set(0));
    crate::dispatch::DELEGATE_REDIRECTS.with(|count| count.set(0));
    crate::dispatch::SPAN_REDIRECTS.with(|count| count.set(0));
    crate::dispatch::ABSTRACT_REDIRECTS.with(|count| count.set(0));
    let mut maximum_frames = 0;
    let mut yielded_turns = 0;
    loop {
        let (result, work, frames) = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let result = engine.run(gc);
                    (
                        result,
                        engine.stack.execution.call_state.driver_work_used,
                        engine.stack.execution.frame_stack.len(),
                    )
                })
            })
            .unwrap();
        maximum_frames = maximum_frames.max(frames);
        match result {
            StepResult::Yield => {
                assert!(work <= 32, "a turn cannot exceed the shared work quantum");
                if work == 32 {
                    yielded_turns += 1;
                }
            }
            StepResult::Return => break,
            other => panic!("unexpected deep redirect result: {other:?}"),
        }
    }
    assert!(yielded_turns > 10, "the mixed chain must span driver turns");
    assert!(
        maximum_frames > 1_000,
        "deep managed frames were not observed"
    );
    assert_eq!(
        crate::dispatch::MAX_EXECUTION_DRIVER_DEPTH.with(std::cell::Cell::get),
        1,
        "redirect depth is guest-stack depth, not recursive Rust driver depth"
    );
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(
                    engine.stack.execution.evaluation_stack.stack.first(),
                    Some(&StackValue::Int32(42)),
                    "the filter exception is false and the original exception reaches its handler"
                );
            })
        })
        .unwrap();
    assert!(crate::dispatch::DELEGATE_REDIRECTS.with(std::cell::Cell::get) > 600);
    assert!(crate::dispatch::SPAN_REDIRECTS.with(std::cell::Cell::get) > 0);

    let find_type = |name: &str| {
        resolution
            .definition()
            .enumerate_type_definitions()
            .find(|(_, definition)| definition.type_name() == name)
            .map(|(index, _)| index)
            .unwrap_or_else(|| panic!("missing test type {name}"))
    };
    let base = TypeDescription::new(resolution, find_type("RedirectBase"));
    let concrete = TypeDescription::new(resolution, find_type("RedirectImplementation"));
    let abstract_method_index = base
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "Recurse")
        .unwrap();
    let concrete_method_index = concrete
        .definition()
        .methods
        .iter()
        .position(|method| method.name == "Recurse")
        .unwrap();
    let abstract_method = MethodDescription::new(
        base,
        GenericLookup::default(),
        MethodMemberIndex::Method(abstract_method_index),
    );
    assert!(abstract_method.method().abstract_member);
    let concrete_method = MethodDescription::new(
        concrete,
        GenericLookup::default(),
        MethodMemberIndex::Method(concrete_method_index),
    );
    let mut info = shared
        .caches
        .get_method_info(concrete_method, &GenericLookup::default(), shared.clone())
        .unwrap();
    let mut patched = info.instructions.to_vec();
    let mut redirected_calls = 0;
    for instruction in &mut patched {
        if let Instruction::CallVirtual { param0, .. } = instruction {
            *instruction = Instruction::Call {
                tail_call: false,
                param0: param0.clone(),
            };
            redirected_calls += 1;
        }
    }
    assert_eq!(
        redirected_calls, 1,
        "the fixture has one abstract-slot call"
    );
    info.instructions = Box::leak(patched.into_boxed_slice());
    const ABSTRACT_DEPTH: i32 = 400;
    let setup = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let ctx = engine.ves_context(gc);
                let instance = ctx.new_object(concrete).unwrap();
                let instance = ctx.alloc_obj_ref(gc, instance);
                drop(ctx);
                engine.ves_context(gc).entrypoint_frame(
                    info,
                    GenericLookup::default(),
                    vec![
                        StackValue::ObjectRef(instance),
                        StackValue::Int32(ABSTRACT_DEPTH),
                    ],
                )
            })
        })
        .unwrap();
    setup.unwrap();

    let mut abstract_turns = 0;
    let mut abstract_maximum_depth = 0;
    loop {
        let (result, work, depth) = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let result = engine.run(gc);
                    (
                        result,
                        engine.stack.execution.call_state.driver_work_used,
                        engine.stack.execution.frame_stack.len(),
                    )
                })
            })
            .unwrap();
        abstract_maximum_depth = abstract_maximum_depth.max(depth);
        match result {
            StepResult::Yield => {
                assert_eq!(
                    work, 32,
                    "abstract redirects share the same transition quantum"
                );
                abstract_turns += 1;
            }
            StepResult::Return => break,
            other => panic!("unexpected abstract redirect result: {other:?}"),
        }
    }
    assert!(abstract_turns > 10);
    assert!(abstract_maximum_depth >= ABSTRACT_DEPTH as usize);
    assert!(crate::dispatch::ABSTRACT_REDIRECTS.with(std::cell::Cell::get) > 0);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(
                    engine.stack.execution.evaluation_stack.stack.last(),
                    Some(&StackValue::Int32(17))
                );
            })
        })
        .unwrap();
    assert_eq!(
        crate::dispatch::MAX_EXECUTION_DRIVER_DEPTH.with(std::cell::Cell::get),
        1
    );

    drop(executor);
    shared.shutdown_workers();
    std::fs::remove_dir_all(output).unwrap();
}

fn test_constructor_method(executor: &Executor) -> MethodDescription {
    let (mut res, _, owner) =
        make_test_assembly!("NativeConstructor.dll", "NativeConstructor", "Owner");
    let mut signature = parameterless_i32_signature();
    signature.instance = true;
    signature.return_type = ReturnType(vec![], None);
    res.push_method(
        owner,
        Method::new(Accessibility::Public, signature, ".ctor", None),
    );
    let res = executor.shared.loader.register_owned_assembly(res);
    MethodDescription::new(
        TypeDescription::new(res, owner),
        GenericLookup::default(),
        MethodMemberIndex::Method(0),
    )
}

fn test_string_constructor(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        fx.yield_now().await?;
        fx.vm().await?.push_new_string(vec![65, 66])
    })
}

fn test_value_constructor(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let receiver = fx.vm().await?.prepare_multicast()?.0;
        fx.yield_now().await?;
        // SAFETY: F10.RawMemoryAccessValid — the receiver is a live, exclusive one-byte boolean home.
        unsafe { fx.vm().await?.write_monitor_flag(&receiver, true) }
    })
}

fn test_failing_value_constructor(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    Box::pin(async move {
        let _receiver = fx.vm().await?.prepare_multicast()?.0;
        fx.yield_now().await?;
        Err(dotnet_vm_ops::effects::NativeFailure::Host(
            ExecutionError::InternalError("constructor failure".into()).into(),
        ))
    })
}

#[test]
fn native_newobj_completes_string_and_value_receiver_after_gc() {
    use dotnet_value::{
        layout::{FieldLayoutManager, GcDesc},
        object::Object as ObjectInstance,
        storage::FieldStorage,
    };
    use dotnet_vm_ops::effects::{NativeConstructorKind, NativeDispatchMode, NativeIntrinsicHost};
    for (kind, fail) in [
        (NativeConstructorKind::String, false),
        (NativeConstructorKind::Object, false),
        (NativeConstructorKind::ValueType, false),
        (NativeConstructorKind::ValueType, true),
    ] {
        let value_type = kind == NativeConstructorKind::ValueType;
        let mut executor = executor();
        let method = test_constructor_method(&executor);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — engine is the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let mut ctx = engine.ves_context(gc);
                    let completion = if value_type {
                        let layout = Arc::new(FieldLayoutManager {
                            fields: Default::default(),
                            total_size: 1,
                            alignment: 1,
                            gc_desc: GcDesc::default(),
                            has_ref_fields: false,
                        });
                        let instance = ObjectInstance::new(
                            TypeDescription::NULL,
                            GenericLookup::default(),
                            FieldStorage::new(layout, vec![0]),
                        );
                        let (completion, pointer) =
                            ctx.allocate_constructor_home(instance).unwrap();
                        ctx.push(pointer);
                        Some(completion)
                    } else {
                        None
                    };
                    let entry: fn(_) -> _ = if fail {
                        test_failing_value_constructor
                    } else if value_type {
                        test_value_constructor
                    } else {
                        test_string_constructor
                    };
                    let argument_count = method.signature().parameters.len()
                        + usize::from(
                            method.signature().instance
                                && !matches!(
                                    kind,
                                    NativeConstructorKind::String | NativeConstructorKind::Object
                                ),
                        );
                    let destination = ctx
                        .invocation_destination_for_count(argument_count)
                        .unwrap();
                    let step = ctx.start_native(
                        method.clone(),
                        NativeDispatchMode::ConstructorWithInvocation {
                            kind,
                            destination,
                            constructor_result: completion,
                        },
                        &GenericLookup::default(),
                        None,
                        None,
                        entry,
                    );
                    assert_eq!(step, StepResult::Yield);
                    assert_eq!(ctx.advance_native_effect(), StepResult::Yield);
                })
            })
            .unwrap();
        collect(&mut executor);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — engine is the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let mut ctx = engine.ves_context(gc);
                    let result = ctx.advance_native_effect();
                    if fail {
                        assert!(matches!(result, StepResult::Error(_)));
                        assert_eq!(ctx.frame_stack.current_frame().stack_height.as_usize(), 0);
                        assert!(ctx.call_state.native.is_empty());
                        return;
                    }
                    assert!(matches!(result, StepResult::Jump(_)));
                    match ctx.pop() {
                        StackValue::ValueType(value) if value_type => {
                            value.with_data(|bytes| assert_eq!(bytes, &[1]))
                        }
                        StackValue::ObjectRef(ObjectRef(Some(value))) if !value_type => {
                            let value = value.borrow();
                            let HeapStorage::Str(value) = &value.storage else {
                                panic!("expected string")
                            };
                            assert_eq!(&value[..], &[65, 66]);
                        }
                        other => panic!("unexpected constructor result: {other:?}"),
                    }
                    assert!(ctx.call_state.native.is_empty());
                })
            })
            .unwrap();
    }
}

#[test]
fn stack_slot_value_type_writes_charge_once() {
    use crate::stack::ops::{ArgumentOps, LocalOps, VmStackOps};
    #[cfg(feature = "multithreading")]
    use dotnet_utils::sync::Ordering;
    use dotnet_value::{
        layout::{FieldKey, FieldLayout, FieldLayoutManager, GcDesc, LayoutManager},
        object::Object,
        storage::FieldStorage,
    };
    use dotnet_vm_data::frame_homes::{FrameHomeLayout, FrameHomes, HomeValueType, VariableHome};

    let mut executor = executor();
    let mut res = Resolution::new(Module::new("WriteAccounting.dll"));
    let index = res.push_type_definition(TypeDefinition::new(None, "Value"));
    let description =
        TypeDescription::new(executor.shared.loader.register_owned_assembly(res), index);
    let layout = Arc::new(FieldLayoutManager {
        fields: Default::default(),
        total_size: 16,
        alignment: 4,
        gc_desc: GcDesc::default(),
        has_ref_fields: false,
    });
    #[cfg(feature = "bench-instrumentation")]
    #[cfg_attr(
        not(feature = "multithreading"),
        allow(
            clippy::arc_with_non_send_sync,
            reason = "the metrics scope uses the production Arc on one thread"
        )
    )]
    let metrics = Arc::new(dotnet_metrics::RuntimeMetrics::new());
    #[cfg(feature = "bench-instrumentation")]
    let _scope = dotnet_metrics::ActiveRuntimeMetricsGuard::enter(&metrics);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root during mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                #[cfg(feature = "multithreading")]
                // SAFETY: F1.GcHandleRooted — the stack and its arena remain rooted during this mutation.
                let arena_inner = unsafe { engine.stack.arena_inner_gc() };
                #[cfg(feature = "multithreading")]
                let before = arena_inner.allocation_counter.load(Ordering::Relaxed);
                let mut ctx = engine.ves_context(gc);
                ctx.current_frame_mut().base.locals = crate::StackSlotIndex::new(1);
                for _ in 0..3 {
                    ctx.evaluation_stack.push(StackValue::Int32(0));
                }
                let value = StackValue::ValueType(Box::new(Object::new(
                    description,
                    Default::default(),
                    FieldStorage::new(layout.clone(), vec![7; 16]),
                )));
                let bytes = value.size_bytes();
                ctx.set_argument(crate::ArgumentIndex::new(0), value.clone())
                    .unwrap();
                #[cfg(feature = "multithreading")]
                assert_eq!(
                    arena_inner.allocation_counter.load(Ordering::Relaxed) - before,
                    bytes
                );
                ctx.set_local(crate::LocalIndex::new(0), value.clone())
                    .unwrap();
                #[cfg(feature = "multithreading")]
                assert_eq!(
                    arena_inner.allocation_counter.load(Ordering::Relaxed) - before,
                    2 * bytes
                );
                ctx.set_slot(crate::StackSlotIndex::new(2), value.clone());
                #[cfg(feature = "multithreading")]
                assert_eq!(
                    arena_inner.allocation_counter.load(Ordering::Relaxed) - before,
                    3 * bytes
                );
                ctx.set_argument(crate::ArgumentIndex::new(0), StackValue::Int32(1))
                    .unwrap();
                ctx.set_local(crate::LocalIndex::new(0), StackValue::Int32(2))
                    .unwrap();
                ctx.set_slot(crate::StackSlotIndex::new(2), StackValue::Int32(3));
                assert!(matches!(
                    ctx.get_slot(crate::StackSlotIndex::new(2)),
                    StackValue::Int32(3)
                ));
                // Homed writes use the frame block rather than creating stack-slot debt.
                let home_layout = Arc::new(LayoutManager::Field((*layout).clone()));
                let make_home = |offset| VariableHome {
                    offset,
                    layout: home_layout.clone(),
                    scalar_type: None,
                    value_type: Some(HomeValueType {
                        description,
                        generics: Default::default(),
                        fields: layout.clone(),
                    }),
                };
                let mut fields = layout.fields.clone();
                for (name, offset) in [("argument", 0usize), ("local", 16)] {
                    fields.insert(
                        FieldKey {
                            owner: description,
                            name: name.into(),
                        },
                        FieldLayout {
                            position: offset.into(),
                            layout: home_layout.clone(),
                        },
                    );
                }
                let block = FieldLayoutManager {
                    fields,
                    total_size: 32,
                    alignment: 4,
                    gc_desc: GcDesc::default(),
                    has_ref_fields: false,
                };
                let homes = FrameHomeLayout::new(
                    block,
                    Box::new([Some(make_home(16))]),
                    Box::new([Some(make_home(0))]),
                );
                let serial = ctx.frame_stack.issue_home_serial();
                ctx.current_frame_mut().homes =
                    FrameHomes::allocate(Arc::new(homes), serial).unwrap();
                ctx.set_argument(crate::ArgumentIndex::new(0), value.clone())
                    .unwrap();
                ctx.set_local(crate::LocalIndex::new(0), value).unwrap();
                for loaded in [
                    ctx.get_argument(crate::ArgumentIndex::new(0)),
                    ctx.get_local(crate::LocalIndex::new(0)),
                ] {
                    let StackValue::ValueType(object) = loaded else {
                        panic!("expected homed value")
                    };
                    object.with_data(|data| assert_eq!(data, &[7; 16]));
                }
                #[cfg(feature = "multithreading")]
                assert_eq!(
                    arena_inner.allocation_counter.load(Ordering::Relaxed) - before,
                    3 * bytes
                );
                #[cfg(not(feature = "multithreading"))]
                assert!(bytes > 0);
                #[cfg(all(feature = "multithreading", feature = "bench-instrumentation"))]
                assert_eq!(
                    metrics
                        .bench_snapshot(Default::default())
                        .allocation_pressure_by_source["value_type_write"],
                    dotnet_metrics::AllocationPressureSnapshot {
                        charge_count: 3,
                        charged_bytes: (3 * bytes) as u64
                    }
                );
                #[cfg(all(not(feature = "multithreading"), feature = "bench-instrumentation"))]
                assert_eq!(
                    metrics
                        .bench_snapshot(Default::default())
                        .allocation_pressure_by_source["value_type_write"],
                    dotnet_metrics::AllocationPressureSnapshot::default()
                );
            });
        })
        .unwrap();
}

fn native_surplus_lookup_after_child(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        fx.call(dotnet_vm_ops::effects::NativeCall {
            method,
            generics: GenericLookup::default(),
            arguments: Vec::new(),
        })
        .await?;
        fx.yield_now().await?;
        let result = fx.vm().await?.prepare_reflection();
        assert!(matches!(
            result,
            Err(dotnet_vm_ops::effects::NativeFailure::Host(
                VmError::TypeResolution(
                    dotnet_types::error::TypeResolutionError::GenericIndexOutOfBounds {
                        index: 0,
                        length: 0
                    }
                )
            ))
        ));
        let mut vm = fx.vm().await?;
        let value = vm.with(|region| region.root(StackValue::Int32(42)))??;
        vm.push_value(dotnet_vm_ops::effects::NativeValue::Value(value))?;
        Ok(())
    })
}

#[test]
fn resumed_native_reflection_rejects_surplus_lookup_after_child() {
    use dotnet_types::{generics::ConcreteType, resolution::ResolutionS};
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let method = engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .clone();
                CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method.clone()));
                let leaked = GenericLookup::from_arcs(
                    vec![ConcreteType::new(ResolutionS::NULL, BaseType::Int32)].into(),
                    vec![ConcreteType::new(ResolutionS::NULL, BaseType::Int64)].into(),
                );
                engine.ves_context(gc).start_native(
                    method,
                    NativeDispatchMode::Call,
                    &leaked,
                    None,
                    Some(native_test_fallback),
                    native_surplus_lookup_after_child,
                )
            })
        })
        .unwrap();
    assert!(matches!(result, StepResult::NativeSuspended(_)));
    executor.perform_full_gc().unwrap();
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
                assert!(matches!(
                    engine.stack.execution.evaluation_stack.stack.as_slice(),
                    [StackValue::Int32(42)]
                ));
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn managed_newobj_retains_receiver_until_publication() {
    managed_newobj_case(false, "success");
    managed_newobj_case(true, "success");
}

#[test]
fn managed_newobj_abort_after_receiver_mutation() {
    managed_newobj_case(false, "abort");
    managed_newobj_case(true, "abort");
}

#[test]
fn managed_newobj_throw_after_receiver_mutation() {
    managed_newobj_case(false, "throw");
    managed_newobj_case(true, "throw");
}

fn managed_newobj_case(is_value: bool, outcome: &str) {
    use crate::stack::ops::VmCallOps;

    {
        let (mut executor, _) = boundary_executor_with_initializer(false, true);
        let mut assembly = Resolution::new(Module::new("Construction.dll"));
        assembly.assembly = Some(Assembly::new("Construction"));
        let core = assembly.push_assembly_reference(ExternalAssemblyReference::new("mscorlib"));
        let base = assembly.push_type_reference(ExternalTypeReference::new(
            Some("System".into()),
            if is_value { "ValueType" } else { "Object" },
            ResolutionScope::Assembly(core),
        ));
        let mut subject = TypeDefinition::new(None, "Constructed");
        subject.extends = Some(base.into());
        let subject = assembly.push_type_definition(subject);
        let field = assembly.push_field(
            subject,
            Field::instance(
                Accessibility::Public,
                "payload",
                MemberType::Base(Box::new(BaseType::Int32)),
            ),
        );
        let mut signature = parameterless_i32_signature();
        signature.return_type = ReturnType(vec![], None);
        let mut cctor = Method::new(
            Accessibility::Private,
            signature.clone(),
            ".cctor",
            Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
        );
        cctor.runtime_special_name = true;
        assembly.push_method(subject, cctor);
        signature.instance = true;
        signature.parameters.push(Parameter(
            vec![],
            ParameterType::Value(MethodType::Base(Box::new(BaseType::Int32))),
        ));
        let mut instructions = vec![
            Instruction::LoadArgument(0),
            Instruction::LoadArgument(1),
            Instruction::StoreField {
                unaligned: None,
                volatile: false,
                param0: FieldSource::Definition(field),
            },
        ];
        if outcome == "throw" {
            instructions.extend([Instruction::LoadNull, Instruction::Throw]);
        } else {
            instructions.push(Instruction::Return);
        }
        let ctor = assembly.push_method(
            subject,
            Method::new(
                Accessibility::Public,
                signature,
                ".ctor",
                Some(make_test_method!(max_stack: 2, instructions: instructions)),
            ),
        );
        let caller = assembly.push_type_definition(TypeDefinition::new(None, "Caller"));
        assembly.push_method(
            caller,
            Method::new(
                Accessibility::Public,
                parameterless_i32_signature(),
                "Create",
                Some(make_test_method!(max_stack: 1, instructions: vec![
                    Instruction::LoadConstantInt32(42),
                    Instruction::NewObject(UserMethod::Definition(ctor)),
                    Instruction::Pop,
                    Instruction::LoadConstantInt32(43),
                    Instruction::NewObject(UserMethod::Definition(ctor)),
                    Instruction::Pop,
                    Instruction::LoadConstantInt32(0),
                    Instruction::Return,
                ])),
            ),
        );
        let assembly = executor.shared.loader.register_owned_assembly(assembly);
        let caller = MethodDescription::new(
            TypeDescription::new(assembly, caller),
            GenericLookup::default(),
            MethodMemberIndex::Method(0),
        );
        let caller = executor
            .shared
            .caches
            .get_method_info(caller, &GenericLookup::default(), executor.shared.clone())
            .unwrap();
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — engine is the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine
                        .ves_context(gc)
                        .call_frame(caller, GenericLookup::default())
                        .unwrap();
                    for _ in 0..64 {
                        let result = engine.step(gc);
                        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
                        let execution = &engine.stack.execution;
                        let frame = execution.frame_stack.current_frame();
                        if frame.state.info_handle.source.method().name == ".ctor"
                            && frame.state.ip == 3
                        {
                            assert!(
                                execution.frame_stack.frames.iter().any(|frame| frame
                                    .state
                                    .info_handle
                                    .source
                                    .method()
                                    .name
                                    == "Create"
                                    && frame.stack_height.as_usize() == 0)
                            );
                            return;
                        }
                    }
                    panic!("constructor did not reach its return");
                })
            })
            .unwrap();
        collect(&mut executor);
        if outcome != "success" {
            if outcome == "abort" {
                executor.shared.abort_signal().request_abort();
                assert!(matches!(executor.run(), ExecutorResult::Error(_)));
            } else {
                assert!(matches!(executor.run(), ExecutorResult::Threw(_)));
            }
            executor
                .with_arena(|arena| {
                    arena.mutate(|_, engine| {
                        let state = &engine.stack.execution;
                        assert!(state.call_state.native.is_empty());
                        assert!(
                            state.frame_stack.frames.iter().all(|f| f
                                .state
                                .info_handle
                                .source
                                .method()
                                .name
                                != ".ctor")
                        );
                        assert!(state.evaluation_stack.stack.is_empty());
                    })
                })
                .unwrap();
            return;
        }
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — engine is the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    for _ in 0..32 {
                        let result = engine.step(gc);
                        assert!(!matches!(result, StepResult::Error(_)), "{result:?}");
                        let execution = &engine.stack.execution;
                        let frame = execution.frame_stack.current_frame();
                        if frame.state.info_handle.source.method().name == "Create"
                            && frame.state.ip == 2
                        {
                            assert_eq!(frame.stack_height.as_usize(), 1);
                            assert!(execution.call_state.native.is_empty());
                            match engine.ves_context(gc).peek_stack_at(0) {
                                StackValue::ValueType(value) if is_value => {
                                    value.with_data(|bytes| assert_eq!(bytes, &42i32.to_ne_bytes()))
                                }
                                StackValue::ObjectRef(value) if !is_value => {
                                    value.as_object(|value| {
                                        value.with_data(|bytes| {
                                            assert_eq!(bytes, &42i32.to_ne_bytes())
                                        })
                                    })
                                }
                                other => panic!("unexpected construction result: {other:?}"),
                            }
                            for _ in 0..3 {
                                let step = engine.step(gc);
                                assert!(!matches!(step, StepResult::Error(_)), "{step:?}");
                            }
                            let execution = &engine.stack.execution;
                            assert!(execution.call_state.native.is_empty());
                            assert_eq!(
                                execution
                                    .frame_stack
                                    .current_frame()
                                    .state
                                    .info_handle
                                    .source
                                    .method()
                                    .name,
                                ".ctor"
                            );
                            assert_eq!(execution.frame_stack.current_frame().state.ip, 0);
                            return;
                        }
                    }
                    panic!("construction did not publish");
                })
            })
            .unwrap();
    }
}

#[test]
fn string_newobj_selects_sync_or_retained_result() {
    use crate::stack::native_effects::INVOCATION_ALLOCATIONS;
    use crate::stack::ops::VmCallOps;
    let mut executor = executor();
    let mut core = Resolution::new(Module::new("mscorlib.dll"));
    core.assembly = Some(Assembly::new("mscorlib"));
    for name in ["Object", "Enum", "ValueType"] {
        core.push_type_definition(TypeDefinition::new(Some("System".into()), name));
    }
    let string = core.push_type_definition(TypeDefinition::new(Some("System".into()), "String"));
    let mut signature = parameterless_i32_signature();
    signature.instance = true;
    signature.return_type = ReturnType(vec![], None);
    signature.parameters = [BaseType::Char, BaseType::Int32]
        .into_iter()
        .map(|ty| Parameter(vec![], ParameterType::Value(MethodType::Base(Box::new(ty)))))
        .collect();
    let ctor = core.push_method(
        string,
        Method::new(Accessibility::Public, signature, ".ctor", None),
    );
    let owner = core.push_type_definition(TypeDefinition::new(None, "StringCaller"));
    let large = (dotnet_vm_ops::effects::BULK_CHUNK_SIZE / 2 + 1) as i32;
    for count in [3, large] {
        core.push_method(
            owner,
            Method::new(
                Accessibility::Public,
                parameterless_i32_signature(),
                format!("Create{count}"),
                Some(make_test_method!(max_stack: 2, instructions: vec![
                    Instruction::LoadConstantInt32(65), Instruction::LoadConstantInt32(count),
                    Instruction::NewObject(UserMethod::Definition(ctor)), Instruction::Pop,
                    Instruction::LoadConstantInt32(0), Instruction::Return,
                ])),
            ),
        );
    }
    let core = executor.shared.loader.register_owned_assembly(core);
    for (index, count) in [3, large].into_iter().enumerate() {
        let caller = MethodDescription::new(
            TypeDescription::new(core, owner),
            GenericLookup::default(),
            MethodMemberIndex::Method(index),
        );
        let caller = executor
            .shared
            .caches
            .get_method_info(caller, &GenericLookup::default(), executor.shared.clone())
            .unwrap();
        INVOCATION_ALLOCATIONS.set((0, 0));
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — engine is the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    engine
                        .ves_context(gc)
                        .call_frame(caller, GenericLookup::default())
                        .unwrap();
                    for _ in 0..3 {
                        let step = engine.step(gc);
                        assert!(!matches!(step, StepResult::Error(_)), "{step:?}");
                    }
                    let execution = &engine.stack.execution;
                    assert_eq!(
                        execution.frame_stack.current_frame().state.ip,
                        if count == large { 2 } else { 3 }
                    );
                    assert_eq!(
                        execution
                            .frame_stack
                            .current_frame()
                            .stack_height
                            .as_usize(),
                        usize::from(count != large)
                    );
                })
            })
            .unwrap();
        assert_eq!(
            INVOCATION_ALLOCATIONS.get(),
            if count == large { (1, 1) } else { (0, 0) }
        );
        collect(&mut executor);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — engine is the live arena root.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    for _ in 0..8 {
                        if engine.stack.execution.frame_stack.current_frame().state.ip == 3 {
                            let ctx = engine.ves_context(gc);
                            assert!(ctx.call_state.native.is_empty());
                            assert_eq!(ctx.frame_stack.current_frame().stack_height.as_usize(), 1);
                            let StackValue::ObjectRef(value) = ctx.peek_stack_at(0) else {
                                panic!("expected string")
                            };
                            value.as_heap_storage(|storage| {
                                let HeapStorage::Str(chars) = storage else {
                                    panic!("expected string storage")
                                };
                                assert_eq!(chars.len(), count as usize);
                                assert_eq!(chars[0], 65);
                                assert_eq!(chars[chars.len() / 2], 65);
                                assert_eq!(chars[chars.len() - 1], 65);
                            });
                            return;
                        }
                        let step = engine.step(gc);
                        assert!(!matches!(step, StepResult::Error(_)), "{step:?}");
                    }
                    panic!("string constructor did not publish");
                })
            })
            .unwrap();
    }
}
