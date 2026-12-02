//! Executor controls for the async, finite substring copy.

#[cfg(feature = "multithreading")]
use super::WAIT_TEST_HOOK;
use super::*;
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
    cell::RefCell,
    future::{Future, pending},
};

const CHUNK: usize = 64 * 1024;
const LENGTH: usize = CHUNK * 2 + 17;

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
    res.push_method(type_idx, Method::new(
        Accessibility::Public,
        echo_signature,
        "Echo",
        Some(make_test_method!(max_stack: 3, instructions: vec![Instruction::LoadArgument(0), Instruction::Return])),
    ));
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
    let ty = TypeDescription::new(res.clone(), type_idx);
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[method_idx]))
        .unwrap();
    let method = MethodDescription::new(
        ty,
        GenericLookup::default(),
        res,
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
                engine.stack.execution.frame_stack.push_frame(
                    BasePointer::default(),
                    info,
                    Default::default(),
                    Default::default(),
                );
            })
        })
        .unwrap();
    executor
}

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
fn unsupported_dispatch_preserves_operands_before_fallback() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    assert_eq!(offer_len(&mut executor, false, LENGTH), None);
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let mut ctx = engine.ves_context(gc);
                let before = ctx.evaluation_stack.stack.clone();
                let result = ctx.start_native(
                    method,
                    NativeDispatchMode::Other,
                    &GenericLookup::default(),
                    Some(native_test_reject_selector),
                    Some(native_test_fallback),
                    native_test_body,
                );
                assert_eq!(ctx.evaluation_stack.stack, before);
                result
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Continue);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(engine.stack.execution.call_state.native.is_empty());
                assert_eq!(engine.stack.execution.evaluation_stack.stack.len(), 3);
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
                assert_eq!(engine.step(gc), StepResult::Continue);
                assert!(engine.stack.parked_finalizer_caller.is_none());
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
    let ty = TypeDescription::new(res.clone(), ty_index);
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[method_index]))
        .unwrap();
    MethodDescription::new(
        ty,
        GenericLookup::default(),
        res,
        MethodMemberIndex::Method(index),
    )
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
fn substring_dispatch_admits_only_inline_calls() {
    use crate::stack::ops::{UnifiedDispatchTarget, VmCallOps};
    for explicit_length in [false, true] {
        for entry in ["inline", "tail"] {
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
                            "inline" => ctx.unified_dispatch(
                                UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                                None,
                                None,
                            ),
                            "tail" => ctx.unified_dispatch_tail(
                                UnifiedDispatchTarget::Resolved(method, GenericLookup::default()),
                                None,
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
    let (owner_id, storage) = receive.recv_timeout(Duration::from_secs(30)).unwrap();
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
        let cycle = GcCycleGuard::new(session, stop);
        cycle.collect_all_arenas(executor.thread_id);
        drop(cycle);
        owner.resources().send(()).unwrap();
        let alive = observations.recv_timeout(Duration::from_secs(30)).unwrap();
        if !alive {
            executor
                .with_arena(|arena| {
                    arena.mutate_root(|_, engine| {
                        if let Some(native) = engine.stack.execution.call_state.native.pop() {
                            native.cleanup();
                        }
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
    let (owner_id, storage) = receive.recv_timeout(Duration::from_secs(30)).unwrap();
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
                    .parent
                    .clone();
                let index = parent
                    .definition()
                    .methods
                    .iter()
                    .position(|method| method.name == "ReadByRef")
                    .unwrap();
                let target = MethodDescription::new(
                    parent.clone(),
                    GenericLookup::default(),
                    parent.resolution.clone(),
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
                    NativeDispatchMode::InlineCall,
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
    let cycle = GcCycleGuard::new(session, stop);
    cycle.collect_all_arenas(executor.thread_id);
    drop(cycle);
    owner.resources().send(()).unwrap();
    assert!(observations.recv_timeout(Duration::from_secs(30)).unwrap());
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
    _: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    assert_eq!(ctx.top_of_stack().as_usize(), 3);
    StepResult::Continue
}

fn native_test_reject_selector<'a, 'gc>(
    _: &crate::stack::VesContext<'a, 'gc>,
    _: dotnet_vm_ops::effects::NativeOperandView<'_, 'gc>,
    _: &MethodDescription,
    _: &GenericLookup,
) -> dotnet_vm_ops::effects::NativeSelection {
    panic!("unsupported modes must not run the selector")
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
                assert_eq!(
                    ctx.start_native(
                        method.clone(),
                        NativeDispatchMode::Other,
                        &GenericLookup::default(),
                        Some(native_test_reject_selector),
                        Some(native_test_fallback),
                        native_test_body
                    ),
                    StepResult::Continue
                );
                ctx.start_native(
                    method,
                    NativeDispatchMode::InlineCall,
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
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine is the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.run(gc)
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Continue);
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
                        NativeDispatchMode::InlineCall,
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
                        if case == "sync" || case == "reject" {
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
                    NativeDispatchMode::InlineCall,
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
                        NativeDispatchMode::InlineCall,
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
                    NativeDispatchMode::InlineCall,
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
                        NativeDispatchMode::InlineCall,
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
                    NativeDispatchMode::InlineCall,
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
        let result = resume(&mut executor);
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
    for component in ["depth", "ip", "base"] {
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
                        _ => unreachable!(),
                    }
                    engine.step(gc)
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
                let parent = frames
                    .current_frame()
                    .state
                    .info_handle
                    .source
                    .parent
                    .clone();
                let index = parent
                    .definition()
                    .methods
                    .iter()
                    .position(|m| m.name == "AcceptTypedReference")
                    .unwrap();
                CALL_TARGET.with(|slot| {
                    *slot.borrow_mut() = Some(MethodDescription::new(
                        parent.clone(),
                        GenericLookup::default(),
                        parent.resolution.clone(),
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
                            owner: parent.clone(),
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
                ctx.push(StackValue::TypedRef(TypedReferenceSlot::new(
                    pointer.into(),
                    Arc::new(TypeDescription::NULL),
                )));
                ctx.push(StackValue::Int32(0));
                (
                    ctx.start_native(
                        method,
                        NativeDispatchMode::InlineCall,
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
                    NativeDispatchMode::InlineCall,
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
    for turn in 0usize..12 {
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    if let Some(destination) = engine
                        .stack
                        .execution
                        .frame_stack
                        .current_frame()
                        .native_return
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
                    if turn.is_multiple_of(2) {
                        engine.run(gc)
                    } else {
                        engine.step(gc)
                    }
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
    assert_eq!(generations, [1, 2]);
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

thread_local! {
    static INLINE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn native_inline_calls_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    Box::pin(async move {
        let (source, start, length) = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            let source = vm.pop_string()?;
            let start = vm.with(|region| region.root(StackValue::Int32(0)))??;
            let length = vm.with(|region| region.root(StackValue::Int32(3)))??;
            (source, start, length)
        };
        for _ in 0..40 {
            let dotnet_vm_ops::effects::NativeValue::Value(value) = fx
                .call(dotnet_vm_ops::effects::NativeCall {
                    method: method.clone(),
                    generics: GenericLookup::default(),
                    arguments: vec![source.clone(), start.clone(), length.clone()],
                })
                .await?
            else {
                panic!("substring returns a string")
            };
            INLINE_CALLS.with(|count| count.set(count.get() + 1));
            drop(value);
        }
        let mut chars = Vec::new();
        let mut vm = fx.vm().await?;
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn native_activation_inline_call_budget() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method.clone()));
    INLINE_CALLS.set(0);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_inline_calls_body,
                )
            })
        })
        .unwrap();
    assert_eq!(first, StepResult::Yield);
    assert_eq!(INLINE_CALLS.get(), 31);
    let second = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.step(gc)
            })
        })
        .unwrap();
    assert_eq!(second, StepResult::Continue);
    assert_eq!(INLINE_CALLS.get(), 40);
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
                    NativeDispatchMode::InlineCall,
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
                    NativeDispatchMode::InlineCall,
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
                    source_method.parent.clone(),
                    GenericLookup::default(),
                    source_method.method_resolution.clone(),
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
                    NativeDispatchMode::InlineCall,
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
                let destination = execution.frame_stack.current_frame().native_return.unwrap();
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
                    NativeDispatchMode::InlineCall,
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
                    NativeDispatchMode::InlineCall,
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
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_nested_intrinsic_body,
                )
            })
        })
        .unwrap();
    assert_eq!(first, StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert_eq!(engine.stack.execution.call_state.native.len(), 2);
                assert!(
                    engine.stack.execution.call_state.native[0].id.0
                        < engine.stack.execution.call_state.native[1].id.0
                );
            })
        })
        .unwrap();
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
                assert_eq!(&chars[..], &[0, 1, 2]);
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

fn native_initialized_target_body(
    mut fx: dotnet_vm_ops::effects::VmEffects,
) -> dotnet_vm_ops::effects::NativeFuture {
    let method = CALL_TARGET.with(|slot| slot.borrow().as_ref().unwrap().clone());
    let initializer = method.parent.static_initializer().unwrap();
    let void_index = method
        .parent
        .definition()
        .methods
        .iter()
        .position(|m| m.name == "VoidTarget")
        .unwrap();
    let void_method = MethodDescription::new(
        method.parent.clone(),
        GenericLookup::default(),
        method.method_resolution.clone(),
        MethodMemberIndex::Method(void_index),
    );
    Box::pin(async move {
        let (source, arg) = {
            let mut vm = fx.vm().await?;
            vm.discard_scalars(2)?;
            let source = vm.pop_string()?;
            let arg = vm.with(|region| region.root(StackValue::Int32(42)))??;
            (source, arg)
        };
        let dotnet_vm_ops::effects::NativeValue::Value(value) = fx
            .call(dotnet_vm_ops::effects::NativeCall {
                method,
                generics: GenericLookup::default(),
                arguments: vec![arg],
            })
            .await?
        else {
            panic!("expected integer")
        };
        assert!(matches!(
            fx.call(dotnet_vm_ops::effects::NativeCall {
                method: void_method,
                generics: GenericLookup::default(),
                arguments: Vec::new(),
            })
            .await?,
            dotnet_vm_ops::effects::NativeValue::Void
        ));
        assert!(matches!(
            fx.call(dotnet_vm_ops::effects::NativeCall {
                method: initializer,
                generics: GenericLookup::default(),
                arguments: Vec::new(),
            })
            .await?,
            dotnet_vm_ops::effects::NativeValue::Void
        ));
        let mut vm = fx.vm().await?;
        assert!(vm.with(|region| {
            region
                .fetch(&value)
                .map(|v| matches!(v, StackValue::Int32(42)))
        })??);
        let mut chars = Vec::new();
        vm.string(&source).copy_chunk(0, 3, &mut chars)?;
        vm.push_new_string(chars)?;
        Ok(())
    })
}

#[test]
fn native_activation_retries_target_after_initializer() {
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
    let mut sig = parameterless_i32_signature();
    sig.return_type = ReturnType(vec![], None);
    let mut cctor = Method::new(
        Accessibility::Private,
        sig,
        ".cctor",
        Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
    );
    cctor.runtime_special_name = true;
    res.push_method(ty, cctor);
    let mut void_sig = parameterless_i32_signature();
    void_sig.return_type = ReturnType(vec![], None);
    res.push_method(
        ty,
        Method::new(
            Accessibility::Public,
            void_sig,
            "VoidTarget",
            Some(make_test_method!(max_stack: 0, instructions: vec![Instruction::Return])),
        ),
    );
    let mut sig = parameterless_i32_signature();
    sig.parameters.push(Parameter(
        vec![],
        ParameterType::Value(MethodType::Base(Box::new(BaseType::Int32))),
    ));
    res.push_method(ty, Method::new(Accessibility::Public, sig, "Target", Some(make_test_method!(max_stack: 1, instructions: vec![Instruction::LoadArgument(0), Instruction::Return]))));
    let res = loader.register_owned_assembly(res);
    let ty = TypeDescription::new(res.clone(), ty);
    let index = ty
        .definition()
        .methods
        .iter()
        .position(|m| m.name == "Target")
        .unwrap();
    let target = MethodDescription::new(
        ty,
        GenericLookup::default(),
        res,
        MethodMemberIndex::Method(index),
    );
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(target));
    let method = substring_method(&executor, true);
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::from("abc")));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_initialized_target_body,
                )
            })
        })
        .unwrap();
    assert!(
        matches!(first, StepResult::Yield | StepResult::NativeSuspended(_)),
        "{first:?}"
    );
    executor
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
                        .native_return
                        .is_some()
                );
                assert!(matches!(
                    &engine
                        .stack
                        .execution
                        .call_state
                        .native
                        .last()
                        .unwrap()
                        .completion,
                    crate::stack::context::NativeCompletion::ReturnToParent
                ));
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
                assert_eq!(engine.stack.execution.evaluation_stack.stack.len(), 1);
            })
        })
        .unwrap();
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
}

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
                assert!(frame.native_return.is_some());
                assert!(matches!(
                    engine
                        .stack
                        .shared
                        .statics
                        .get_init_state(subject.clone(), &GenericLookup::default()),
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

    let result = start_initializer_test(&mut executor);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
    assert_eq!(result, StepResult::Jump(1));
    assert_eq!(
        executor
            .shared
            .statics
            .get_init_state(subject, &GenericLookup::default()),
        crate::statics::InitState::Initialized
    );
}

#[test]
fn native_activation_defers_nested_entry_at_limit() {
    use dotnet_vm_ops::effects::{NativeDispatchMode, NativeIntrinsicHost};
    let mut executor = executor();
    let method = substring_method(&executor, true);
    CALL_TARGET.with(|slot| *slot.borrow_mut() = Some(method.clone()));
    let first = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.stack.execution.call_state.native_entry_depth =
                    Some(std::rc::Rc::new(std::cell::Cell::new(32)));
                let source = ObjectRef::new(gc, HeapStorage::Str(CLRString::new(payload())));
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(source));
                ctx.push(StackValue::Int32(0));
                ctx.push(StackValue::Int32(3));
                ctx.start_native(
                    method,
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_nested_intrinsic_body,
                )
            })
        })
        .unwrap();
    assert_eq!(first, StepResult::Yield);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                let work = &engine.stack.execution.call_state;
                assert_eq!(work.native.len(), 2);
                assert_eq!(work.native.last().unwrap().operands.len(), 3);
                work.native_entry_depth.as_ref().unwrap().set(0);
            })
        })
        .unwrap();
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| assert!(engine.stack.execution.call_state.native.is_empty()))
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
                    NativeDispatchMode::InlineCall,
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
                let destination = child.native_return.unwrap();
                execution.evaluation_stack.truncate(child.base.arguments);
                execution.frame_stack.recycle_frame(child);
                let work = execution.call_state.native.last_mut().unwrap();
                work.owner
                    .control
                    .reply_call(destination.generation, NativeValue::Value(wrong))
                    .unwrap();
                work.pending = None;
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
    let encoded = receive.recv_timeout(Duration::from_secs(30)).unwrap();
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
                    source_method.parent.clone(),
                    GenericLookup::default(),
                    source_method.method_resolution.clone(),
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
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_echo_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)));
    for _ in 0..2 {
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
                assert_eq!(engine.stack.execution.frame_stack.len(), 1);
                let work = engine.stack.execution.call_state.native.last().unwrap();
                assert!(work.operands.is_empty());
                assert!(work.pending.is_none());
                assert!(work.outputs.is_empty());
                assert!(engine.stack.execution.evaluation_stack.stack.is_empty());
            })
        })
        .unwrap();
    executor.perform_full_gc().unwrap();
    owner.resources().send(()).unwrap();
    assert!(observations.recv_timeout(Duration::from_secs(30)).unwrap());
    let result = executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root for this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                engine.step(gc)
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Continue);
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
    assert!(!observations.recv_timeout(Duration::from_secs(30)).unwrap());
    CALL_TARGET.with(|slot| *slot.borrow_mut() = None);
    owner.finish().unwrap();
}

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

fn boundary_executor(with_trace: bool) -> (Executor, TypeDescription) {
    boundary_executor_with_initializer(with_trace, false)
}

fn boundary_executor_with_initializer(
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
                    nested_filter: None,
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

fn boundary_start(executor: &mut Executor) {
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
                    NativeDispatchMode::InlineCall,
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

fn boundary_throw(
    executor: &mut Executor,
    exception_type: TypeDescription,
    child: Vec<ProtectedSection>,
    parent: Vec<ProtectedSection>,
) -> StepResult {
    boundary_throw_inner(executor, exception_type, child, parent, false)
}

fn boundary_throw_inner(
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

fn boundary_section(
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

fn boundary_handle(executor: &mut Executor, endfinally: bool) -> StepResult {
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
                StepResult::Exception
            } else {
                StepResult::Yield
            }
        );
    }
    executor.perform_full_gc().unwrap();
    assert_eq!(resume(&mut executor), StepResult::Yield);
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
    executor.perform_full_gc().unwrap();
    assert_eq!(resume(&mut executor), StepResult::Exception);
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

fn initializer_test_subject(executor: &Executor, name: &str) -> TypeDescription {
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

fn start_initializer_test(executor: &mut Executor) -> StepResult {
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
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_ensure_initialized_body,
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
    use crate::stack::ops::{StaticFieldAction, StaticFieldKind, VmStaticsOps};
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
    let subject = TypeDescription::new(assembly.clone(), index);
    let field = FieldDescription::new(subject, assembly, 1);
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
                ctx.start_static_field(StaticFieldAction {
                    field: field.clone(),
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
            StepResult::FramePushed | StepResult::NativeSuspended(_)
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
                    .get(field.parent.clone(), &GenericLookup::default());
                let layout = storage.layout();
                let value_layout = layout.get_field(field.parent.clone(), "Value").unwrap();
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
                    let execution = &mut engine.stack.execution;
                    execution.call_state.cleanup_native(
                        &mut execution.frame_stack,
                        &mut execution.evaluation_stack,
                    );
                })
            })
            .unwrap();
        collect(&mut executor);
        executor
            .with_arena(|arena| {
                arena.mutate(|_, engine| {
                    let statics = &engine.stack.shared.statics;
                    assert_eq!(
                        statics.get_init_state(field.parent.clone(), &GenericLookup::default()),
                        crate::statics::InitState::Failed
                    );
                    let storage = statics.get(field.parent.clone(), &GenericLookup::default());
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
                    ctx.start_static_field(StaticFieldAction {
                        field: field.clone(),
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
                    ctx.start_static_field(StaticFieldAction {
                        field: field.clone(),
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
        RawMemoryOps, StaticFieldAction, StaticFieldKind, ThreadOps, VmResolutionOps, VmStaticsOps,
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
    let source = TypeDescription::new(assembly.clone(), source_index);
    let subject = TypeDescription::new(assembly.clone(), index);
    let field = FieldDescription::new(subject.clone(), assembly, 0);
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
                                .for_type_with_generics(source.clone(), &generics);
                            let statics = &ctx.shared.statics;
                            assert!(matches!(
                                statics.init(source.clone(), &resolution, ctx.thread_id()),
                                Ok(crate::statics::StaticInitResult::Initialized)
                            ));
                            let (base, _) = statics
                                .get(source.clone(), &generics)
                                .storage
                                .observe_data_block();
                            let pointer = ManagedPtr::new_static(
                                std::ptr::NonNull::new(base.cast_mut()),
                                TypeDescription::NULL,
                                source.clone(),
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
                ctx.start_static_field(StaticFieldAction {
                    field: field.clone(),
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
            assert_eq!(ctx.shared.statics.get_init_state(subject.clone(), &GenericLookup::default()), crate::statics::InitState::Initialized);
            match kind {
                StaticFieldKind::Load { .. } => assert!(matches!(ctx.pop(), StackValue::Int32(0))),
                StaticFieldKind::Store { .. } => {
                    let storage = ctx.shared.statics.get(subject.clone(), &GenericLookup::default());
                    let expected = if pointer_field {
                        expected_pointer.to_ne_bytes().to_vec()
                    } else {
                        vec![if failure.is_some() { 0 } else { 42 }]
                    };
                    assert_eq!(storage.storage.get_field_atomic(subject.clone(), "Value", std::sync::atomic::Ordering::Acquire), expected);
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
                    let storage = ctx.shared.statics.get(subject.clone(), &GenericLookup::default());
                    assert_eq!(storage.storage.get_field_atomic(subject.clone(), "Value", std::sync::atomic::Ordering::Acquire), vec![42]);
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
            .get_init_state(subject.clone(), &GenericLookup::default()),
        crate::statics::InitState::Initializing(_)
    ));
    assert_eq!(
        boundary_throw_inner(&mut executor, exception_type.clone(), vec![], vec![], true),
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
                    .failed_exception(subject.clone(), &GenericLookup::default(), gc)
                    .expect("cached failure");
                let inner = cached.as_object(|object| {
                    object
                        .instance_storage
                        .field::<ObjectRef>(exception_type, "_innerException")
                        .unwrap()
                        .read()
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
                let execution = &mut engine.stack.execution;
                execution
                    .call_state
                    .cleanup_native(&mut execution.frame_stack, &mut execution.evaluation_stack);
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
    use crate::stack::context::NativeCompletion;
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
        let subject = TypeDescription::new(assembly.clone(), index);
        let field = FieldDescription::new(subject.clone(), assembly, 0);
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
                            subject.clone(),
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
                                subject.clone(),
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
                        ctx.initialize_type_then(
                            subject,
                            &GenericLookup::default(),
                            NativeCompletion::Retry,
                        )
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
                frames.recycle_frame(child);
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
    use crate::stack::ops::ExceptionOps;
    let (mut executor, exception_type) = boundary_executor_with_initializer(false, true);
    let subject = initializer_test_subject(&executor, "FilterSubject");
    assert!(matches!(
        start_initializer_test(&mut executor),
        StepResult::NativeSuspended(_)
    ));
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
                        .get_init_state(subject.clone(), &GenericLookup::default()),
                    crate::statics::InitState::Initializing(_)
                ));
            })
        })
        .unwrap();
    assert_eq!(boundary_handle(&mut executor, true), StepResult::Yield);
    assert_eq!(resume(&mut executor), StepResult::Exception);
    executor
        .with_arena(|arena| {
            arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — the engine remains the live arena root during this mutation.
                let gc = unsafe { test_gc_handle(gc, engine) };
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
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

#[cfg(feature = "multithreading")]
#[test]
fn native_initializer_wait_rechecks_cycle_after_real_collection() {
    let (mut executor, _) = boundary_executor_with_initializer(false, true);
    let first = initializer_test_subject(&executor, "FirstSubject");
    let second = initializer_test_subject(&executor, "SecondSubject");
    CALL_TARGET.with(|slot| *slot.borrow_mut() = first.static_initializer());
    let owner = ArenaId::new(9999);
    let thread = executor.thread_id;
    let claim_1 = claim_initializer_for(&mut executor, first.clone(), owner);
    assert!(matches!(
        claim_1,
        crate::statics::StaticInitResult::Execute(..)
    ));
    let claim_2 = claim_initializer_for(&mut executor, second.clone(), thread);
    assert!(matches!(
        claim_2,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    executor.perform_full_gc().unwrap();
    let reverse = claim_initializer_for(&mut executor, second.clone(), owner);
    assert!(
        matches!(reverse, crate::statics::StaticInitResult::Waiting(_)),
        "{reverse:?}"
    );
    assert_eq!(resume(&mut executor), StepResult::Continue);
    assert!(matches!(
        executor
            .shared
            .statics
            .get_init_state(first.clone(), &GenericLookup::default()),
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
    let claim = claim_initializer_for(&mut executor, subject.clone(), owner);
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
    let claim_3 = claim_initializer_for(&mut executor, subject.clone(), owner);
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
    let claim_4 = claim_initializer_for(&mut executor, first.clone(), owner);
    assert!(matches!(
        claim_4,
        crate::statics::StaticInitResult::Execute(..)
    ));
    let claim_5 = claim_initializer_for(&mut executor, second.clone(), thread);
    assert!(matches!(
        claim_5,
        crate::statics::StaticInitResult::Execute(..)
    ));
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    assert!(matches!(
        claim_initializer_for(&mut executor, second.clone(), owner),
        crate::statics::StaticInitResult::Recursive
    ));
    executor.shared.abort_signal().request_abort();
    assert!(matches!(executor.run(), ExecutorResult::Error(_)));
    let reverse = claim_initializer_for(&mut executor, second.clone(), owner);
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
    let claim_6 = claim_initializer_for(&mut executor, subject.clone(), owner);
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
            if receive.recv_timeout(Duration::from_secs(10)).is_ok() {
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
    let (initial, exception_type) = boundary_executor_with_initializer(false, true);
    let shared = initial.shared.clone();
    let _shutdown = Shutdown(shared.clone());
    let mut executor = initial;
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
    let owner_subject = subject.clone();
    let owner_exception = exception_type.clone();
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
                                let execution = &mut engine.stack.execution;
                                execution.call_state.cleanup_native(
                                    &mut execution.frame_stack,
                                    &mut execution.evaluation_stack,
                                );
                                *execution = crate::stack::context::ThreadContext::default();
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
                    let execution = &mut engine.stack.execution;
                    execution.call_state.cleanup_native(
                        &mut execution.frame_stack,
                        &mut execution.evaluation_stack,
                    );
                    *execution = crate::stack::context::ThreadContext::default();
                })
            })
            .unwrap();
        owner.serve_retired(running.complete(ExecutorResult::Exited(0)));
    });
    started.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(start_initializer_test(&mut executor), StepResult::Yield);
    release.send(()).unwrap();
    let reference = receive.recv_timeout(Duration::from_secs(30)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while completion.phase() != "retired" {
        assert!(Instant::now() < deadline, "worker failed to retire");
        std::thread::yield_now();
    }
    executor.perform_full_gc().unwrap();
    executor.perform_full_gc().unwrap();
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
                    .failed_exception(subject.clone(), &GenericLookup::default(), gc)
                    .unwrap();
                let inner = cached.as_object(|object| {
                    object
                        .instance_storage
                        .field::<ObjectRef>(exception_type, "_innerException")
                        .unwrap()
                        .read()
                });
                assert_eq!(inner, original);
            })
        })
        .unwrap();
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
    let child = vec![boundary_section(
        HandlerKind::Catch(ty.clone().into()),
        0..1,
        1..2,
    )];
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
                assert_eq!(ctx.handle_return(), StepResult::Yield);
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
            nested_filter: None,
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
    let child = vec![boundary_section(
        HandlerKind::Catch(ty.clone().into()),
        0..1,
        1..2,
    )];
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
                assert_eq!(ctx.handle_return(), StepResult::Yield);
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
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    capturing_synchronous_body,
                )
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Yield);
    assert_eq!(BoundaryObservation::snapshot().resumes, 0);
    executor.perform_full_gc().unwrap();
    assert_eq!(resume(&mut executor), StepResult::Exception);
    assert_eq!(BoundaryObservation::snapshot().resumes, 1);
    executor
        .with_arena(|arena| {
            arena.mutate(|_, engine| {
                assert!(matches!(
                    engine.stack.execution.exception_mode,
                    ExceptionState::Filtering(_)
                ));
            })
        })
        .unwrap();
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
        boundary_throw(&mut executor, ty.clone(), vec![], parent),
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
                    NativeDispatchMode::InlineCall,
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
            assert_eq!(result, StepResult::Exception);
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
    let parent = vec![boundary_section(
        HandlerKind::Catch(ty.clone().into()),
        0..1,
        1..2,
    )];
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
        assert_eq!(boundary_handle(&mut executor, true), StepResult::Exception);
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
    let child = vec![boundary_section(
        HandlerKind::Catch(ty.clone().into()),
        0..1,
        1..2,
    )];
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
                assert_eq!(ctx.handle_return(), StepResult::Yield);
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
    assert_eq!(boundary_handle(&mut executor, true), StepResult::Exception);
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
                    NativeDispatchMode::InlineCall,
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
                kind: HandlerKind::Catch(ty.clone().into()),
            },
        ],
    }];
    assert_eq!(
        boundary_throw(&mut executor, ty.clone(), vec![], parent),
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
    let parent = vec![boundary_section(
        HandlerKind::Catch(ty.clone().into()),
        0..1,
        1..2,
    )];
    assert_eq!(
        boundary_throw(&mut executor, ty, child, parent),
        StepResult::Exception
    );
    assert_eq!(boundary_handle(&mut executor, false), StepResult::Exception);
    executor.perform_full_gc().unwrap();
    assert_eq!(BoundaryObservation::snapshot().drops, 0);
    assert_eq!(boundary_handle(&mut executor, true), StepResult::Exception);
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
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    boundary_synchronous_throw_body,
                )
            })
        })
        .unwrap();
    assert_eq!(result, StepResult::Exception);
    for _ in 0..4 {
        let result = resume(&mut executor);
        assert_eq!(result, StepResult::Exception);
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
                    NativeDispatchMode::InlineCall,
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
    let desc = TypeDescription::new(res.clone(), ty);
    let index = desc
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[method]))
        .unwrap();
    MethodDescription::new(
        desc,
        GenericLookup::default(),
        res,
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
                    NativeDispatchMode::InlineCall,
                    &GenericLookup::default(),
                    None,
                    Some(native_test_fallback),
                    native_managed_call_body,
                )
            })
        })
        .unwrap();
    assert!(matches!(first, StepResult::NativeSuspended(_)), "{first:?}");
    for _ in 0..24 {
        let result = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    // SAFETY: F1.GcHandleRooted — the engine remains rooted for this mutation.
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
fn native_child_tail_call_returns_to_native() {
    native_replacement_check(true);
}
#[test]
fn native_child_jmp_returns_to_native() {
    native_replacement_check(false);
}

fn enqueue_test_finalizer(executor: &mut Executor) {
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
    let (b_id, b_thread, storage) = ptr_rx.recv_timeout(Duration::from_secs(30)).unwrap();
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
                let deadline = Instant::now() + Duration::from_secs(30);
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
    let cycle = GcCycleGuard::new(session, stw);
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
        boundary_throw(&mut executor, ty.clone(), child, vec![]),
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
                    NativeDispatchMode::InlineCall,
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
        boundary_throw(&mut executor, ty.clone(), vec![], outer),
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
                    NativeDispatchMode::InlineCall,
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
                    NativeDispatchMode::InlineCall,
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
                assert!(execution.frame_stack.suspended_frames.is_empty());
                assert!(execution.frame_stack.active_filters.is_empty());
                assert!(execution.evaluation_stack.suspended_stack.is_empty());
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
                        NativeDispatchMode::InlineCall,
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
        boundary_throw(&mut executor, ty.clone(), vec![], parent),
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
                assert_eq!(engine.stack.execution.frame_stack.suspended_frames.len(), 1);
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
                    NativeDispatchMode::InlineCall,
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

#[path = "condition_wait_tests.rs"]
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
    published.recv_timeout(Duration::from_secs(5)).unwrap();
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
                        delegate: None,
                        parameterized: false,
                        started: true,
                        background: false,
                        completion_index: Some(completion.index()),
                        retained: StdArc::new(AtomicBool::new(true)),
                    },
                );
                let mut ctx = engine.ves_context(gc);
                ctx.push(StackValue::ObjectRef(thread));
                ctx.start_native(
                    method,
                    NativeDispatchMode::InlineCall,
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
        delegate: None,
        parameterized: false,
        started: true,
        background: false,
        completion_index,
        retained: StdArc::new(AtomicBool::new(true)),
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
                    NativeDispatchMode::InlineCall,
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
    let completion = shared.workers.spawn_owner(|running| {
        running.complete(ExecutorResult::Exited(0)).retire();
    });
    shared
        .workers
        .register_managed_thread(ptr, metadata(Some(completion.index())));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !completion.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "worker did not finish"
        );
        std::thread::yield_now();
    }
    assert_eq!(resume(&mut executor), StepResult::Continue);
    drop(executor);
    shared.shutdown_workers();
}

#[path = "native_return_tests.rs"]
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
                execution
                    .call_state
                    .cleanup_native(&mut execution.frame_stack, &mut execution.evaluation_stack);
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
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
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

#[cfg(feature = "multithreading")]
#[test]
fn trigger_initializer_host_error_releases_waiter() {
    use dotnet_vm_ops::StaticsOps;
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
                            let result = engine.ves_context(gc).initialize_static_storage(
                                subject.clone(),
                                GenericLookup::default(),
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
                released.recv_timeout(Duration::from_secs(30)).unwrap();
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
    let subject = receive.recv_timeout(Duration::from_secs(30));
    let waiting = subject.as_ref().ok().map(|subject| {
        CALL_TARGET.with(|slot| *slot.borrow_mut() = subject.static_initializer());
        start_initializer_test(&mut executor)
    });
    // Always release and join the owner before asserting, including setup failure paths.
    let _ = owner_cleanup.release.take().unwrap().send(());
    let deadline = Instant::now() + Duration::from_secs(30);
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
    assert!(
        matches!(resume(&mut executor), StepResult::MethodThrew(ref exception) if exception.type_name == "System.TypeInitializationException")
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
    use crate::stack::ops::{StaticFieldAction, StaticFieldKind, VmResolutionOps, VmStaticsOps};
    use crate::statics::StaticInitResult;
    use dotnet_types::members::FieldDescription;
    use dotnet_vm_data::stack::InitializerClaim;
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
    let subject = TypeDescription::new(assembly.clone(), index);
    let field = FieldDescription::new(subject.clone(), assembly, 0);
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
                        subject.clone(),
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
                            ctx.start_static_field(StaticFieldAction {
                                field: field.clone(),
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
        obj.instance_storage
            .field::<ObjectRef>(exception_type, "_message")
            .unwrap()
            .read()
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
            obj.instance_storage
                .field::<ObjectRef>(argument_type, "_paramName")
                .unwrap()
                .read()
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
                    obj.instance_storage
                        .field::<ObjectRef>(owner, "_message")
                        .unwrap()
                        .read()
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
    let ty = TypeDescription::new(res.clone(), entry.parent_type());
    let idx = ty
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &res.definition()[entry]))
        .unwrap();
    let method = MethodDescription::new(
        ty,
        GenericLookup::default(),
        res,
        MethodMemberIndex::Method(idx),
    );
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
        TypeDescription::new(res.clone(), owner),
        GenericLookup::default(),
        res,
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
    use crate::stack::ops::VmCallOps;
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
                            ctx.prepare_constructor_receiver(instance).unwrap();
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
                    assert_eq!(
                        ctx.start_native(
                            method.clone(),
                            NativeDispatchMode::Constructor(kind),
                            &GenericLookup::default(),
                            None,
                            None,
                            entry
                        ),
                        StepResult::Yield
                    );
                    if let Some(completion) = completion {
                        assert!(ctx.defer_native_constructor_receiver(&method, completion));
                    }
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
                        assert!(matches!(ctx.pop(), StackValue::ObjectRef(ObjectRef(None))));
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
                let value = StackValue::ValueType(Object::new(
                    description.clone(),
                    Default::default(),
                    FieldStorage::new(layout.clone(), vec![7; 16]),
                ));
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
                        description: description.clone(),
                        generics: Default::default(),
                        fields: layout.clone(),
                    }),
                };
                let mut fields = layout.fields.clone();
                for (name, offset) in [("argument", 0usize), ("local", 16)] {
                    fields.insert(
                        FieldKey {
                            owner: description.clone(),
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
                    NativeDispatchMode::InlineCall,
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

#[cfg(feature = "multithreading")]
#[test]
fn operation_thread_static_byref_rejects_retired_owner_and_lease() {
    use crate::stack::ops::{StaticFieldAction, StaticFieldKind, VmStaticsOps};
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
    let subject = TypeDescription::new(assembly.clone(), subject_index);
    let field = FieldDescription::new(subject.clone(), assembly, 0);
    let worker_field = field.clone();
    let worker_state = shared.clone();
    let worker_subject = subject.clone();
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
                                .start_static_field(StaticFieldAction {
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
                    .recv_timeout(Duration::from_secs(30))
                    .expect("main thread releases static byref owner");
                ExecutorResult::Exited(0)
            }));
        });
        Executor::run_thread_start(worker_state, caller, GenericLookup::default(), running);
    });

    let (owner_id, encoded) = receive.recv_timeout(Duration::from_secs(30)).unwrap();
    let live_lease = dotnet_utils::gc::try_acquire_lease(owner_id.into())
        .expect("operation byref owner remains lease-registered while running");
    drop(live_lease);
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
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
    executor.start_finalizer_thread();
    collect(&mut executor);
    let deadline = Instant::now() + Duration::from_secs(30);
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
    let worker_subject = subject.clone();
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
                                    worker_subject.clone(),
                                    &ctx.with_generics(&generics),
                                    ctx.thread_id(),
                                )
                                .unwrap();
                            let storage = ctx
                                .shared
                                .statics
                                .get_for_thread(worker_subject.clone(), &generics, id, id)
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
                                type_desc: worker_subject.clone(),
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
    let id = ready_rx.recv_timeout(Duration::from_secs(60)).unwrap();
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
    let deadline = Instant::now() + Duration::from_secs(60);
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
    executor.start_finalizer_thread();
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
    let deadline = Instant::now() + Duration::from_secs(60);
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
        let ty = subject.clone();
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
                                    .init(ty.clone(), &ctx.with_generics(&lookup), ctx.thread_id())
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
        let id = receive.recv_timeout(Duration::from_secs(30)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !completion.is_finished() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(completion.is_finished());
        let metadata = dotnet_value::pointer::StaticMetadata {
            type_desc: subject.clone(),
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
