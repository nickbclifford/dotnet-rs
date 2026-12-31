use super::*;

#[test]
fn rooted_progress_survives_real_collections_and_completes_once() {
    let mut executor = executor();
    assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Yield);
    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(execution.call_state.native.is_empty());
                assert_eq!(execution.frame_stack.current_frame().state.ip, 1);
                assert_eq!(execution.evaluation_stack.stack.len(), 1);
                let StackValue::ObjectRef(result) = &execution.evaluation_stack.stack[0] else {
                    panic!("expected string")
                };
                let handle = result.0.unwrap();
                let inner = handle.borrow();
                let HeapStorage::Str(result) = &inner.storage else {
                    panic!("expected string")
                };
                assert_eq!(&result[..], &payload()[2..2 + LENGTH]);
            })
        })
        .unwrap();
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let handles = &engine.stack.shared.gc_handles;
                assert!(
                    // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                    unsafe { handles.get(0) }.unwrap().0.0.is_none(),
                    "source should no longer be rooted"
                );
            })
        })
        .unwrap();
}

#[test]
fn changed_call_site_clears_activation() {
    let mut executor = executor();
    assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                engine
                    .stack
                    .execution
                    .frame_stack
                    .current_frame_mut()
                    .state
                    .ip += 1
            })
        })
        .unwrap();
    assert!(matches!(resume(&mut executor), StepResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| assert!(engine.stack.execution.call_state.native.is_empty()))
        })
        .unwrap();
}

#[test]
fn abort_clears_parked_activation_without_more_copying() {
    let mut executor = executor();
    assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    0
                );
            })
        })
        .unwrap();
    // The executor skips collection once aborted; drive its collection primitives directly.
    executor
        .with_arena(|arena| {
            if let Some(marked) = arena.finish_marking() {
                crate::gc::finalize_arena(marked);
            }
            arena.finish_cycle();
            arena.mutate(|_, engine| {
                assert!(
                    // SAFETY: F1.GcHandleRooted — the active arena mutation confines the witness to this operation.
                    unsafe { engine.stack.shared.gc_handles.get(0) }
                        .unwrap()
                        .0
                        .0
                        .is_none()
                );
            });
        })
        .unwrap();
}

#[cfg(feature = "fuzzing")]
#[test]
fn exhausted_budget_clears_parked_activation() {
    let mut executor = executor();
    assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
    executor.instruction_budget = Some(0);
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    0
                );
            })
        })
        .unwrap();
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
                        .is_none()
                );
            })
        })
        .unwrap();
}

#[test]
fn incomplete_chunks_yield_without_collection_pressure() {
    let mut executor = executor();
    assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
    assert_eq!(resume(&mut executor), StepResult::Yield);
    assert_eq!(resume(&mut executor), StepResult::Continue);
}

/// Small real-arena control shared by the pinned Miri configurations.
#[test]
pub(crate) fn native_substring_gc_control() {
    let mut executor = executor();
    let result = offer_len(&mut executor, true, CHUNK + 1);
    {
        assert_eq!(result, Some(StepResult::Yield));
        collect(&mut executor);
        assert_eq!(resume(&mut executor), StepResult::Continue);
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let values = &engine.stack.execution.evaluation_stack.stack;
                    assert_eq!(values.len(), 1);
                    let StackValue::ObjectRef(result) = &values[0] else {
                        panic!("expected string")
                    };
                    let handle = result.0.unwrap();
                    let inner = handle.borrow();
                    let HeapStorage::Str(result) = &inner.storage else {
                        panic!("expected string")
                    };
                    assert_eq!(&result[..], &payload_len(CHUNK + 1)[2..CHUNK + 3]);
                })
            })
            .unwrap();
    }
}

#[test]
fn pending_finalizer_runs_in_separate_segment_during_copy() {
    let mut executor = executor();
    let mut caller_segment = None;
    // A minimal corlib type lets the production virtual-finalizer resolver run.
    let mut res = Resolution::new(Module::new("mscorlib.dll"));
    res.assembly = Some(Assembly::new("mscorlib"));
    let mut object = TypeDefinition::new(None, "Object");
    object.namespace = Some("System".into());
    let ty_index = res.push_type_definition(object);
    for name in ["Enum", "ValueType"] {
        let mut stub = TypeDefinition::new(None, name);
        stub.namespace = Some("System".into());
        res.push_type_definition(stub);
    }
    let mut signature = parameterless_i32_signature();
    signature.instance = true;
    signature.return_type = ReturnType(vec![], None);
    let mut finalizer = Method::new(
        Accessibility::Public,
        signature,
        "Finalize",
        Some(make_test_method!(max_stack: 1, instructions: vec![
            Instruction::LoadConstantInt32(42), Instruction::Pop, Instruction::Return
        ])),
    );
    finalizer.virtual_member = true;
    res.push_method(ty_index, finalizer);
    let res = executor.shared.loader.register_owned_assembly(res);
    let finalizable_type = TypeDescription::new(res, ty_index);
    assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                caller_segment = Some(engine.stack.execution.frame_stack.segment_id());
                let layout = dotnet_value::layout::FieldLayoutManager {
                    fields: Default::default(),
                    total_size: 0,
                    alignment: 1,
                    gc_desc: Default::default(),
                    has_ref_fields: false,
                };
                let queued = ObjectRef::new(
                    gc,
                    HeapStorage::Obj(Box::new(dotnet_value::object::Object::new(
                        finalizable_type,
                        GenericLookup::default(),
                        dotnet_value::storage::FieldStorage::new(Arc::new(layout), vec![]),
                    ))),
                );
                engine
                    .stack
                    .local
                    .heap
                    .pending_finalization
                    .borrow_mut()
                    .push(queued);
                assert_eq!(
                    engine.process_pending_finalizers(gc),
                    StepResult::FramePushed
                );
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .is_finalizer
                );
                let caller = engine.stack.parked_finalizer_caller.as_ref().unwrap();
                let finalizer_segment = engine.stack.execution.frame_stack.segment_id();
                assert_ne!(finalizer_segment, caller.frame_stack.segment_id());
                assert_eq!(caller.frame_stack.segment_id(), caller_segment.unwrap());
                assert_eq!(
                    engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .return_destination,
                    Some(dotnet_vm_data::FrameReturnDestination::SegmentRoot(
                        finalizer_segment
                    )),
                );
                assert_eq!(caller.frame_stack.len(), 1);
                assert_eq!(caller.frame_stack.current_frame().state.ip, 0);
                assert_eq!(caller.call_state.native.len(), 1);
            })
        })
        .unwrap();
    collect(&mut executor);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert_eq!(engine.step(gc), StepResult::Continue);
                assert!(matches!(
                    engine.stack.execution.evaluation_stack.stack.last(),
                    Some(StackValue::Int32(42))
                ));
                assert_eq!(engine.step(gc), StepResult::Continue);
                assert!(matches!(
                    engine.step_outcome(gc),
                    crate::dispatch::DriverOutcome::Runnable
                ));
                assert!(engine.stack.parked_finalizer_caller.is_none());
                assert_eq!(
                    engine.stack.execution.frame_stack.segment_id(),
                    caller_segment.unwrap()
                );
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                assert_eq!(
                    engine.stack.execution.frame_stack.current_frame().state.ip,
                    0
                );
                assert!(!engine.stack.local.heap.processing_finalizer.get());
            })
        })
        .unwrap();
    assert_eq!(resume(&mut executor), StepResult::Yield);
    collect(&mut executor);
    assert_eq!(resume(&mut executor), StepResult::Continue);
}

#[test]
fn teardown_releases_parked_arena() {
    use gc_arena::{Collect, Gc};
    use std::sync::{
        Arc as StdArc,
        atomic::{AtomicUsize, Ordering},
    };
    #[derive(Collect)]
    #[collect(require_static)]
    struct DropWitness(StdArc<AtomicUsize>);
    impl Drop for DropWitness {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let drops = StdArc::new(AtomicUsize::new(0));
    let mut executor = executor();
    executor
        .with_arena(|arena| {
            arena.mutate(|gc, _| {
                let _ = Gc::new(gc, DropWitness(drops.clone()));
            })
        })
        .unwrap();
    assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
    drop(executor);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn substring_selector_preserves_operands_and_admits_invalid_ranges() {
    use crate::stack::VesContext;
    use dotnet_intrinsics_string::search::substring_select;
    use dotnet_vm_ops::effects::{NativeOperandView, NativeSelection};

    for explicit_length in [false, true] {
        let mut executor = executor();
        let method = substring_method(&executor, explicit_length);
        let cases = if explicit_length {
            vec![
                (0, Some(0), None),
                (0, Some(CHUNK as i32), None),
                (1, Some((CHUNK + 1) as i32), Some((1, CHUNK + 1))),
                (-1, Some(-1), Some((u32::MAX as usize, u32::MAX as usize))),
                (0, Some(-1), Some((0, u32::MAX as usize))),
                (2, Some(i32::MAX), Some((2, i32::MAX as usize))),
                (
                    i32::MAX,
                    Some(i32::MAX),
                    Some((i32::MAX as usize, i32::MAX as usize)),
                ),
            ]
        } else {
            vec![
                ((CHUNK + 2) as i32, None, None),
                (2, None, None),
                (1, None, Some((1, 0))),
                (-1, None, Some((u32::MAX as usize, 0))),
                (i32::MAX, None, Some((i32::MAX as usize, 0))),
            ]
        };
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let source =
                        ObjectRef::new(gc, HeapStorage::Str(CLRString::new(vec![0x61; CHUNK + 2])));
                    let mut ctx = engine.ves_context(gc);
                    for (start, length, expected) in cases {
                        ctx.push(StackValue::ObjectRef(source));
                        ctx.push(StackValue::Int32(start));
                        if let Some(length) = length {
                            ctx.push(StackValue::Int32(length));
                        }
                        let before = ctx.evaluation_stack.stack.clone();
                        let selected = substring_select::<VesContext<'_, '_>>(
                            &ctx,
                            NativeOperandView::new(&ctx),
                            &method,
                            &GenericLookup::default(),
                        );
                        match (selected, expected) {
                            (NativeSelection::Async(invocation), Some((start, length))) => {
                                assert_eq!((invocation.start, invocation.length), (start, length));
                                assert_eq!(
                                    invocation.parameter_count,
                                    if explicit_length { 2 } else { 1 }
                                );
                            }
                            (NativeSelection::Fallback, None) => {}
                            _ => panic!("unexpected substring selection"),
                        }
                        assert_eq!(ctx.evaluation_stack.stack, before);
                        ctx.drop_top(if explicit_length { 3 } else { 2 });
                    }
                    for receiver in [StackValue::ObjectRef(ObjectRef(None)), StackValue::Int32(9)] {
                        ctx.push(receiver);
                        ctx.push(StackValue::Int32(0));
                        if explicit_length {
                            ctx.push(StackValue::Int32((CHUNK + 1) as i32));
                        }
                        let before = ctx.evaluation_stack.stack.clone();
                        assert!(matches!(
                            substring_select::<VesContext<'_, '_>>(
                                &ctx,
                                NativeOperandView::new(&ctx),
                                &method,
                                &GenericLookup::default(),
                            ),
                            NativeSelection::Async(_)
                        ));
                        assert_eq!(ctx.evaluation_stack.stack, before);
                        ctx.drop_top(if explicit_length { 3 } else { 2 });
                    }
                })
            })
            .unwrap();
    }
}

#[test]
fn substring_selector_rejects_malformed_scalar_operands() {
    use crate::stack::VesContext;
    use dotnet_intrinsics_string::search::substring_select;
    use dotnet_vm_ops::effects::{NativeOperandView, NativeSelection};
    for malformed_length in [false, true] {
        let mut executor = executor();
        let method = substring_method(&executor, true);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let mut ctx = engine.ves_context(gc);
                    ctx.push(StackValue::ObjectRef(ObjectRef(None)));
                    ctx.push(if malformed_length {
                        StackValue::Int32(0)
                    } else {
                        StackValue::ObjectRef(ObjectRef(None))
                    });
                    ctx.push(if malformed_length {
                        StackValue::ObjectRef(ObjectRef(None))
                    } else {
                        StackValue::Int32(0)
                    });
                    let before = ctx.evaluation_stack.stack.clone();
                    assert!(matches!(
                        substring_select::<VesContext<'_, '_>>(
                            &ctx,
                            NativeOperandView::new(&ctx),
                            &method,
                            &Default::default()
                        ),
                        NativeSelection::Reject(_)
                    ));
                    assert_eq!(ctx.evaluation_stack.stack, before);
                })
            })
            .unwrap();
    }
}

#[test]
fn substring_dispatch_and_tail_calls_use_common_driver() {
    use crate::stack::ops::{UnifiedDispatchTarget, VmCallOps};
    for explicit_length in [false, true] {
        for entry in ["call", "tail"] {
            let mut executor = executor();
            let method = substring_method(&executor, explicit_length);
            let result = executor
                .with_arena(|arena| {
                    arena.mutate_root(|gc, engine| {
                        // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                        let gc = unsafe { test_gc_handle(gc, engine) };
                        let source = ObjectRef::new(
                            gc,
                            HeapStorage::Str(CLRString::new(payload()[..LENGTH + 2].to_vec())),
                        );
                        let mut ctx = engine.ves_context(gc);
                        ctx.push(StackValue::ObjectRef(source));
                        ctx.push(StackValue::Int32(2));
                        if explicit_length {
                            ctx.push(StackValue::Int32(LENGTH as i32));
                        }
                        match entry {
                            "call" => ctx.unified_dispatch(
                                UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                                None,
                            ),
                            "tail" => ctx.unified_dispatch_tail(
                                UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                                None,
                            ),
                            _ => unreachable!(),
                        }
                    })
                })
                .unwrap();
            assert_eq!(result, StepResult::Yield);
            assert_eq!(resume(&mut executor), StepResult::Yield);
            assert_eq!(resume(&mut executor), StepResult::Continue);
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
                        assert_eq!(&chars[..], &payload()[2..2 + LENGTH]);
                    })
                })
                .unwrap();
        }
    }
}

/// An invalid `calli` target must be rejected without consuming any operands.
#[test]
fn indirect_opcode_refuses_invalid_target_without_consuming_operands() {
    use dotnetdll::binary::signature::kinds::StandAloneCallingConvention;
    for tail_call in [false, true] {
        let mut executor = executor();
        assert_eq!(offer_len(&mut executor, false, CHUNK + 1), None);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let signature = MethodSignature {
                        instance: true,
                        explicit_this: false,
                        calling_convention: StandAloneCallingConvention::DefaultManaged,
                        parameters: vec![],
                        return_type: ReturnType(vec![], None),
                        varargs: None,
                    };
                    let instruction = Instruction::CallIndirect {
                        param0: signature,
                        tail_call,
                    };
                    let result = crate::dispatch::InstructionRegistry::dispatch(
                        &mut engine.ves_context(gc),
                        &instruction,
                    );
                    assert!(matches!(
                        result,
                        StepResult::Error(VmError::Execution(ExecutionError::NotImplemented(_)))
                    ));
                    assert!(engine.stack.execution.call_state.native.is_empty());
                    assert_eq!(engine.stack.execution.evaluation_stack.stack.len(), 3);
                    assert_eq!(
                        engine.stack.execution.frame_stack.current_frame().state.ip,
                        0
                    );
                })
            })
            .unwrap();
    }
}

#[cfg(feature = "bench-instrumentation")]
#[test]
fn measured_copy_work_survives_collection_and_stops_on_abort() {
    use dotnet_intrinsics_string::search::substring_metrics;
    for abort in [false, true] {
        let mut executor = executor();
        substring_metrics::reset();
        assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
        assert_eq!(substring_metrics::snapshot().copied_units, CHUNK);
        collect(&mut executor);
        if abort {
            executor.shared.abort_signal().request_abort();
            assert!(matches!(executor.run(), ExecutorResult::Error(_)));
        } else {
            assert_eq!(resume(&mut executor), StepResult::Yield);
            assert_eq!(substring_metrics::snapshot().copied_units, CHUNK * 2);
            collect(&mut executor);
            assert_eq!(resume(&mut executor), StepResult::Continue);
        }
        let measured = substring_metrics::snapshot();
        assert_eq!(measured.copied_units, if abort { CHUNK } else { LENGTH });
        assert_eq!(measured.buffer_allocations, 1);
        assert_eq!(measured.buffer_reallocations, 0);
        eprintln!("substring forced_gc abort={abort} {measured:?}");
    }
}

/// Whole native copy latency, from admission through result publication. Input and
/// caller construction are excluded equally; collection time is included when requested.
#[test]
#[ignore = "manual timing"]
fn measure_whole_copy_with_and_without_collection() {
    for forced_gc in [false, true] {
        for sample in 0..30 {
            let mut executor = executor();
            let (result, initial) = timed_offer_len(&mut executor, true, LENGTH);
            assert_eq!(result, Some(StepResult::Yield));
            let start = std::time::Instant::now();
            if forced_gc {
                collect(&mut executor);
            }
            assert_eq!(resume(&mut executor), StepResult::Yield);
            if forced_gc {
                collect(&mut executor);
            }
            assert_eq!(resume(&mut executor), StepResult::Continue);
            let elapsed = initial + start.elapsed();
            eprintln!(
                "whole_native_copy forced_gc={forced_gc} sample={sample} ns={} units={LENGTH}",
                elapsed.as_nanos()
            );
        }
    }
}

// Manual timing excludes setup and the first copy chunk.
#[test]
#[ignore = "manual timing"]
fn measure_forced_collection_copy() {
    for sample in 0..30 {
        let mut executor = executor();
        assert_eq!(offer(&mut executor, true), Some(StepResult::Yield));
        let start = std::time::Instant::now();
        collect(&mut executor);
        assert_eq!(resume(&mut executor), StepResult::Yield);
        collect(&mut executor);
        assert_eq!(resume(&mut executor), StepResult::Continue);
        eprintln!(
            "forced_gc_parked_suffix sample={sample} ns={}",
            start.elapsed().as_nanos()
        );
    }
}

#[cfg(feature = "multithreading")]
#[test]
fn foreign_source_survives_coordinated_collections_between_chunks() {
    use crate::{
        gc::coordinator::GcCycleGuard,
        stack::ops::{UnifiedDispatchTarget, VmCallOps},
        test_utils::{
            foreign_reference::{decode_reference, encode_reference},
            worker::Worker,
        },
        threading::ThreadManagerOps,
    };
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
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                    let gc = unsafe { test_gc_handle(gc, engine) };
                    let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::new(payload())));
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
    assert_ne!(owner_id, executor.thread_id);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = decode_reference(storage, gc);
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(2));
                ctx.push(StackValue::Int32(LENGTH as i32));
                ctx.unified_dispatch(
                    UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                    None,
                )
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let work = engine.stack.execution.call_state.native.last().unwrap();
                assert!(work.operands.is_empty());
                assert!(work.outputs.is_empty());
                assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
            })
        })
        .unwrap();
    for turn in 0..2 {
        let coordinator = state.gc_coordinator.clone();
        let session = coordinator.begin_collection().expect("idle coordinator");
        let stop = state.thread_manager.request_stop_the_world();
        let mut cycle = GcCycleGuard::new(session, stop);
        cycle.collect_all_arenas(executor.thread_id);
        drop(cycle);
        owner.resources().send(()).unwrap();
        let alive = observations
            .recv_timeout(crate::test_utils::reply_wait(Duration::from_secs(30)))
            .unwrap();
        if !alive {
            executor
                .with_arena(|arena| {
                    arena.mutate_root(|_, engine| {
                        drop(engine.stack.execution.call_state.native.pop());
                    })
                })
                .unwrap();
            panic!("foreign source was not traced");
        }
        assert_eq!(
            resume(&mut executor),
            if turn == 0 {
                StepResult::Yield
            } else {
                StepResult::Continue
            }
        );
    }
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let [StackValue::ObjectRef(ObjectRef(Some(result)))] =
                    engine.stack.execution.evaluation_stack.stack.as_slice()
                else {
                    panic!("expected string")
                };
                let inner = result.borrow();
                let HeapStorage::Str(chars) = &inner.storage else {
                    panic!("expected string")
                };
                assert_eq!(&chars[..], &payload()[2..2 + LENGTH]);
            })
        })
        .unwrap();
    owner.finish().unwrap();
}

#[test]
fn substring_body_validates_invalid_ranges_and_null_receiver() {
    use crate::stack::ops::{UnifiedDispatchTarget, VmCallOps};
    for (source, start, length, expected, parameter) in [
        (false, -1, Some(-1), "System.NullReferenceException", None),
        (false, -1, None, "System.NullReferenceException", None),
        (
            true,
            -1,
            Some(-1),
            "System.ArgumentOutOfRangeException",
            Some("startIndex"),
        ),
        (
            true,
            4,
            Some(0),
            "System.ArgumentOutOfRangeException",
            Some("startIndex"),
        ),
        (
            true,
            -1,
            None,
            "System.ArgumentOutOfRangeException",
            Some("startIndex"),
        ),
        (
            true,
            4,
            None,
            "System.ArgumentOutOfRangeException",
            Some("startIndex"),
        ),
        (
            true,
            0,
            Some(-1),
            "System.ArgumentOutOfRangeException",
            Some("length"),
        ),
        (
            true,
            2,
            Some(2),
            "System.ArgumentOutOfRangeException",
            Some("length"),
        ),
    ] {
        let mut executor = validation_executor();
        let method = substring_method(&executor, length.is_some());
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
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
                    let object = if source {
                        ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")))
                    } else {
                        ObjectRef(None)
                    };
                    ctx.push(StackValue::ObjectRef(object));
                    ctx.push(StackValue::Int32(start));
                    if let Some(length) = length {
                        ctx.push(StackValue::Int32(length));
                    }
                    let result = ctx.unified_dispatch(
                        UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                        None,
                    );
                    let message = parameter
                        .unwrap_or("Object reference not set to an instance of an object.");
                    assert_validation_exception(&mut ctx, result, expected, message, parameter);
                })
            })
            .unwrap();
    }
}

#[test]
fn substring_body_rejects_non_string_receivers() {
    use crate::stack::ops::{UnifiedDispatchTarget, VmCallOps};
    use dotnet_vm_ops::MemoryOps;
    for is_object in [false, true] {
        let mut executor = validation_executor();
        let method = substring_method(&executor, true);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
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
                    let receiver = if is_object {
                        let ty = ctx.shared.loader.corlib_type("System.Object").unwrap();
                        let object = ctx.new_object(ty).unwrap();
                        StackValue::ObjectRef(ctx.alloc_obj_ref(gc, object))
                    } else {
                        StackValue::Int32(9)
                    };
                    ctx.push(receiver);
                    ctx.push(StackValue::Int32(0));
                    ctx.push(StackValue::Int32(1));
                    let result = ctx.unified_dispatch(
                        UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                        None,
                    );
                    assert_validation_exception(
                        &mut ctx,
                        result,
                        "System.ArgumentException",
                        "The argument must be a string.",
                        None,
                    );
                })
            })
            .unwrap();
    }
}

#[test]
fn single_cast_substring_activation_completes_at_invoke_instruction() {
    use std::{path::Path, process::Command};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dotnet-cli");
    let output =
        std::env::temp_dir().join(format!("dotnet-delegate-substring-{}", std::process::id()));
    std::fs::create_dir_all(&output).unwrap();
    let source = output.join("Delegate.cs");
    std::fs::write(
        &source,
        r#"using System;
public static class Program {
    public static int Main() {
        string source = new string(new char[131080]);
        Func<int, int, string> slice = source.Substring;
        string result = slice(3, 131073);
        return result.Length == 131073 ? 42 : 1;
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
    let res = loader
        .load_resolution_from_file(output.join("SingleFile.dll"))
        .unwrap();
    let EntryPoint::Method(entry) = res.entry_point.expect("entrypoint") else {
        panic!("method entrypoint expected")
    };
    let ty = TypeDescription::new(res, entry.parent_type());
    let idx = ty
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[entry]))
        .unwrap();
    let method =
        MethodDescription::new(ty, GenericLookup::default(), MethodMemberIndex::Method(idx));
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the executor owns its loader"
    )]
    let shared = Arc::new(SharedGlobalState::new(Arc::new(loader)));
    let mut executor = Executor::new(shared.clone());
    executor.entrypoint(method).unwrap();
    let mut suspended = None;
    for _ in 0..1_000_000 {
        let before = executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let execution = &engine.stack.execution;
                    let frame = execution.frame_stack.current_frame();
                    let ip = frame.state.ip;
                    let invoke = matches!(
                        frame.state.info_handle.instructions.get(ip),
                        Some(Instruction::CallVirtual { .. })
                    );
                    let stack = &execution.evaluation_stack.stack;
                    let arguments = stack.len() >= 3
                        && matches!(
                            stack[stack.len() - 3..],
                            [
                                StackValue::ObjectRef(ObjectRef(Some(_))),
                                StackValue::Int32(3),
                                StackValue::Int32(131073)
                            ]
                        );
                    (
                        execution.frame_stack.len(),
                        ip,
                        execution.evaluation_stack.top_of_stack(),
                        invoke && arguments,
                    )
                })
            })
            .unwrap();
        let result = resume(&mut executor);
        if matches!(
            result,
            StepResult::Error(_) | StepResult::MethodThrew(_) | StepResult::Return
        ) {
            executor
                .with_arena(|arena| {
                    arena.mutate(|_, engine| {
                        for frame in &engine.stack.execution.frame_stack.frames {
                            eprintln!(
                                "frame {:?} ip {}",
                                frame.state.info_handle.source, frame.state.ip
                            );
                        }
                    })
                })
                .unwrap();
            panic!("before delegate activation: {result:?}");
        }
        let snapshot = executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let execution = &engine.stack.execution;
                    execution.call_state.native.last().and_then(|native| {
                        if native.method.0.method().name != "Substring" {
                            return None;
                        }
                        assert!(before.3, "target must be reached by callvirt with the delegate receiver and both arguments");
                        assert_eq!((before.0, before.1), (native.caller_depth, native.caller_ip));
                        assert_eq!(before.2, native.stack_height + 3);
                        assert!(native.method.0.signature().instance);
                        assert_eq!(native.method.0.signature().parameters.len(), 2);
                        assert_eq!(execution.frame_stack.len(), native.caller_depth);
                        assert_eq!(
                            execution.frame_stack.current_frame().state.ip,
                            native.caller_ip
                        );
                        assert_eq!(
                            execution.evaluation_stack.top_of_stack(),
                            native.stack_height
                        );
                        Some((
                            native.id,
                            native.caller_depth,
                            native.caller_ip,
                            native.stack_height,
                        ))
                    })
                })
            })
            .unwrap();
        if let Some(snapshot) = snapshot {
            assert_eq!(result, StepResult::Yield);
            suspended = Some(snapshot);
            break;
        }
    }
    let (id, depth, ip, base) = suspended.expect("delegate target must enter its async body");
    let mut completed = false;
    for _ in 0..10 {
        let result = resume(&mut executor);
        assert!(
            !matches!(result, StepResult::Error(_) | StepResult::MethodThrew(_)),
            "{result:?}"
        );
        completed = executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let execution = &engine.stack.execution;
                    if execution
                        .call_state
                        .native
                        .iter()
                        .any(|native| native.id == id)
                    {
                        assert_eq!(execution.frame_stack.len(), depth);
                        assert_eq!(execution.frame_stack.current_frame().state.ip, ip);
                        assert_eq!(execution.evaluation_stack.top_of_stack(), base);
                        return false;
                    }
                    assert_eq!(execution.frame_stack.len(), depth);
                    assert_eq!(execution.frame_stack.current_frame().state.ip, ip + 1);
                    assert_eq!(execution.evaluation_stack.top_of_stack(), base + 1);
                    assert!(matches!(
                        execution.evaluation_stack.stack.last(),
                        Some(StackValue::ObjectRef(ObjectRef(Some(_))))
                    ));
                    true
                })
            })
            .unwrap();
        if completed {
            break;
        }
    }
    assert!(completed, "delegate target must complete once");
    assert_eq!(resume(&mut executor), StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let execution = &engine.stack.execution;
                assert!(
                    execution
                        .call_state
                        .native
                        .iter()
                        .all(|native| native.id != id)
                );
                assert_eq!(execution.frame_stack.current_frame().state.ip, ip + 2);
            })
        })
        .unwrap();
    drop(executor);
    shared.shutdown_workers();
    std::fs::remove_dir_all(output).unwrap();
}
