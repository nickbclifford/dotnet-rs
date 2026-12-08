#[cfg(test)]
mod tests {
    use crate::{
        StepResult,
        stack::ops::VmCallOps,
        state::SharedGlobalState,
        sync::Arc,
        test_utils::{new_test_arena, should_break_after_step, test_gc_handle},
    };
    use dotnet_assemblies::AssemblyLoader;
    use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
    use dotnetdll::{
        binary::signature::kinds::CallingConvention,
        prelude::*,
        resolved::{
            members::{Method, MethodSource, UserMethod},
            signature::ReturnType,
            types::TypeDefinition,
        },
    };
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the mock AssemblyLoader is confined to this thread-local test fixture"
    )]
    fn get_mock_loader() -> Arc<AssemblyLoader> {
        thread_local! {
            static MOCK_LOADER : Arc < AssemblyLoader > = { let loader =
            AssemblyLoader::new_bare("mock_root_jmp".to_string())
            .expect("Failed to create mock AssemblyLoader"); let mut mscorlib =
            Resolution::new(Module::new("mscorlib.dll")); mscorlib.assembly =
            Some(Assembly::new("mscorlib")); let mut obj = TypeDefinition::new(None,
            "Object"); obj.namespace = Some("System".into()); mscorlib
            .push_type_definition(obj); loader.register_owned_assembly(mscorlib); let mut
            system_runtime = Resolution::new(Module::new("System.Runtime.dll"));
            system_runtime.assembly = Some(Assembly::new("System.Runtime")); let mut obj2
            = TypeDefinition::new(None, "Object"); obj2.namespace = Some("System"
            .into()); system_runtime.push_type_definition(obj2); loader
            .register_owned_assembly(system_runtime); Arc::new(loader) };
        }
        MOCK_LOADER.with(|l| l.clone())
    }

    fn i32_to_i32_signature() -> MethodSignature<CallingConvention, MethodType> {
        MethodSignature {
            instance: false,
            explicit_this: false,
            calling_convention: CallingConvention::Default,
            parameters: vec![Parameter(
                vec![],
                ParameterType::Value(MethodType::Base(Box::new(BaseType::Int32))),
            )],
            return_type: ReturnType(
                vec![],
                Some(ParameterType::Value(MethodType::Base(Box::new(
                    BaseType::Int32,
                )))),
            ),
            varargs: None,
        }
    }

    fn run_jmp_until_error(
        shared: &Arc<SharedGlobalState>,
        entrypoint: MethodDescription,
    ) -> StepResult {
        let mut arena = new_test_arena(shared);
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — engine is the live arena root and the handle stays within this mutation.
            let gc_handle = unsafe { test_gc_handle(gc, engine) };
            let info = shared
                .caches
                .get_method_info(entrypoint, &Default::default(), shared.clone())
                .expect("Failed to resolve entrypoint");
            engine
                .ves_context(gc_handle)
                .entrypoint_frame(info, Default::default(), vec![])
                .unwrap();
        });
        let mut step_res = StepResult::Continue;
        for _ in 0..10 {
            step_res = arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — engine is the live arena root and the handle stays within this mutation.
                let gc_handle = unsafe { test_gc_handle(gc, engine) };
                engine.step(gc_handle)
            });
            if matches!(step_res, StepResult::Error(_)) {
                break;
            }
        }
        step_res
    }

    #[test]
    fn evaluation_stack_frame_and_physical_underflow_are_distinct() {
        use crate::stack::ops::EvalStackOps;
        use dotnet_types::error::{ExecutionError, VmError};
        use dotnet_value::StackValue;
        let loader = get_mock_loader();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the test arena is executor-confined"
        )]
        let shared = Arc::new(SharedGlobalState::new(loader.clone()));
        let (mut res, _, type_idx) =
            make_test_assembly!("StackAccounting.dll", "StackAccounting", "Entry");
        let sig = MethodSignature {
            instance: false,
            explicit_this: false,
            calling_convention: CallingConvention::Default,
            parameters: vec![],
            return_type: ReturnType(vec![], None),
            varargs: None,
        };
        let method_idx = res.push_method(type_idx, Method::new(Accessibility::Public, sig, "Run", Some(make_test_method!(max_stack: 2, instructions: vec![Instruction::Pop, Instruction::Return]))));
        let res_s = loader.register_owned_assembly(res);
        let method_def = &res_s.definition()[method_idx];
        let td = TypeDescription::new(res_s.clone(), type_idx);
        let method_index = td
            .definition()
            .methods
            .iter()
            .position(|m| std::ptr::eq(m, method_def))
            .unwrap();
        let entrypoint = MethodDescription::new(
            td,
            GenericLookup::default(),
            res_s,
            MethodMemberIndex::Method(method_index),
        );
        let mut arena = new_test_arena(&shared);
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the arena retains this engine throughout the mutation.
            let gc_handle = unsafe { test_gc_handle(gc, engine) };
            let mut ctx = engine.ves_context(gc_handle);
            assert!(matches!(
                ctx.pop_safe(),
                Err(VmError::Execution(ExecutionError::StackUnderflow))
            ));
            for i in 0..64 {
                ctx.push(StackValue::Int32(i));
            }
            for i in (0..64).rev() {
                assert_eq!(ctx.pop_safe().unwrap().as_i32(), i);
            }
            assert!(matches!(
                ctx.pop_safe(),
                Err(VmError::Execution(ExecutionError::StackUnderflow))
            ));
            let info = shared
                .caches
                .get_method_info(entrypoint.clone(), &Default::default(), shared.clone())
                .unwrap();
            ctx.entrypoint_frame(info, Default::default(), vec![])
                .unwrap();
            ctx.evaluation_stack.stack.push(StackValue::Int32(123));
            assert!(matches!(
                ctx.pop_safe(),
                Err(VmError::Execution(ExecutionError::StackUnderflow))
            ));
            assert_eq!(ctx.evaluation_stack.stack.len(), 1);
            ctx.push(StackValue::Int32(456));
            assert_eq!(ctx.frame_stack.current_frame().stack_height.as_usize(), 1);
            assert_eq!(ctx.pop_safe().unwrap().as_i32(), 456);
            assert_eq!(ctx.evaluation_stack.stack.len(), 1);
            assert_eq!(ctx.frame_stack.current_frame().stack_height.as_usize(), 0);
            ctx.evaluation_stack.stack.clear();
            ctx.frame_stack.current_frame_mut().stack_height = crate::StackSlotIndex::new(1);
            assert!(matches!(
                ctx.pop_safe(),
                Err(VmError::Execution(ExecutionError::StackUnderflow))
            ));
            assert_eq!(ctx.frame_stack.current_frame().stack_height.as_usize(), 0);
        });

        let mut arena = new_test_arena(&shared);
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — the arena retains this engine throughout the mutation.
            let gc_handle = unsafe { test_gc_handle(gc, engine) };
            let info = shared
                .caches
                .get_method_info(entrypoint, &Default::default(), shared.clone())
                .unwrap();
            engine
                .ves_context(gc_handle)
                .entrypoint_frame(info, Default::default(), vec![])
                .unwrap();
            assert!(matches!(
                engine.step(gc_handle),
                StepResult::Error(VmError::Execution(ExecutionError::StackUnderflow))
            ));
        });
    }

    #[test]
    fn test_jmp_instruction() {
        let loader = get_mock_loader();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT jmp test keeps shared state on its sole executor"
        )]
        let shared = Arc::new(SharedGlobalState::new(loader.clone()));
        let (mut res, _, type_idx) =
            make_test_assembly!("JmpTest.dll", "JmpTestAssembly", "JmpType");
        let sig = i32_to_i32_signature();
        let target_body = make_test_method!(
            max_stack: 2,
            instructions: vec![
                Instruction::LoadArgument(0),
                Instruction::LoadConstantInt32(10),
                Instruction::Add,
                Instruction::Return,
            ],
        );
        let target_idx = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                sig.clone(),
                "Target",
                Some(target_body),
            ),
        );
        let jumper_body = make_test_method!(
            max_stack: 0,
            instructions: vec![Instruction::Jump(MethodSource::User(
                UserMethod::Definition(target_idx),
            ))],
        );
        let jumper_idx = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                sig.clone(),
                "Jumper",
                Some(jumper_body),
            ),
        );
        let res_s = loader.register_owned_assembly(res);
        let _typedef = &res_s.definition()[type_idx];
        let method_def = &res_s.definition()[jumper_idx];
        let td = TypeDescription::new(res_s.clone(), type_idx);
        let method_index = td
            .definition()
            .methods
            .iter()
            .position(|m| std::ptr::eq(m, method_def))
            .unwrap();
        let entrypoint = MethodDescription::new(
            td,
            GenericLookup::default(),
            res_s,
            MethodMemberIndex::Method(method_index),
        );
        let mut arena = new_test_arena(&shared);
        arena.mutate_root(|gc, engine| {
            // SAFETY: F1.GcHandleRooted — engine is the live arena root and the handle stays within this mutation.
            let gc_handle = unsafe { test_gc_handle(gc, engine) };
            let info = shared
                .caches
                .get_method_info(entrypoint, &Default::default(), shared.clone())
                .expect("Failed to resolve entrypoint");
            engine
                .ves_context(gc_handle)
                .entrypoint_frame(
                    info,
                    Default::default(),
                    vec![dotnet_value::StackValue::Int32(42)],
                )
                .expect("Failed to set up entrypoint frame");
        });
        let mut max_depth = 0usize;
        let mut final_int = None;
        let mut inherited_root_destination = false;
        for _ in 0..1000 {
            let step_res = arena.mutate_root(|gc, engine| {
                // SAFETY: F1.GcHandleRooted — engine is the live arena root and the handle stays within this mutation.
                let gc_handle = unsafe { test_gc_handle(gc, engine) };
                max_depth = max_depth.max(engine.stack.execution.frame_stack.len());
                let res = engine.step(gc_handle);
                if matches!(res, StepResult::FramePushed)
                    && engine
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
                    let frame = engine.stack.execution.frame_stack.current_frame();
                    let segment = engine.stack.execution.frame_stack.segment_id();
                    assert_eq!(
                        frame.return_destination,
                        Some(dotnet_vm_data::FrameReturnDestination::SegmentRoot(segment)),
                    );
                    inherited_root_destination = true;
                }
                if let StepResult::Return = res {
                    let val = engine.stack.execution.evaluation_stack.pop();
                    if let dotnet_value::StackValue::Int32(v) = val {
                        final_int = Some(v);
                    }
                }
                res
            });
            if should_break_after_step(step_res) {
                break;
            }
        }
        assert_eq!(final_int, Some(52));
        assert_eq!(max_depth, 1);
        assert!(inherited_root_destination);
    }
    #[test]
    fn test_jmp_invalid_stack() {
        let loader = get_mock_loader();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT jmp test keeps shared state on its sole executor"
        )]
        let shared = Arc::new(SharedGlobalState::new(loader.clone()));
        let (mut res, _, type_idx) =
            make_test_assembly!("JmpInvalid.dll", "JmpInvalidAssembly", "JmpInvalidType");
        let sig = MethodSignature {
            instance: false,
            explicit_this: false,
            calling_convention: CallingConvention::Default,
            parameters: vec![],
            return_type: ReturnType(vec![], None),
            varargs: None,
        };
        let target_idx = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                sig.clone(),
                "Target",
                Some(make_test_method!(
                    max_stack: 1,
                    instructions: vec![Instruction::Return],
                )),
            ),
        );
        let jumper_body = make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::LoadConstantInt32(42),
                Instruction::Jump(MethodSource::User(UserMethod::Definition(target_idx))),
            ],
        );
        let jumper_idx = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                sig.clone(),
                "Jumper",
                Some(jumper_body),
            ),
        );
        let res_s = loader.register_owned_assembly(res);
        let _typedef = &res_s.definition()[type_idx];
        let method_def = &res_s.definition()[jumper_idx];
        let td = TypeDescription::new(res_s.clone(), type_idx);
        let method_index = td
            .definition()
            .methods
            .iter()
            .position(|m| std::ptr::eq(m, method_def))
            .unwrap();
        let entrypoint = MethodDescription::new(
            td,
            GenericLookup::default(),
            res_s,
            MethodMemberIndex::Method(method_index),
        );
        let step_res = run_jmp_until_error(&shared, entrypoint);
        match step_res {
            StepResult::Error(crate::error::VmError::Execution(
                crate::error::ExecutionError::Aborted(msg),
            )) => {
                assert!(msg.contains("jmp requires empty evaluation stack"));
            }
            _ => panic!("Expected stack height mismatch error, got {:?}", step_res),
        }
    }
    #[test]
    fn test_jmp_inside_try() {
        let loader = get_mock_loader();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT jmp test keeps shared state on its sole executor"
        )]
        let shared = Arc::new(SharedGlobalState::new(loader.clone()));
        let (mut res, _, type_idx) =
            make_test_assembly!("JmpTry.dll", "JmpTryAssembly", "JmpTryType");
        let sig = MethodSignature {
            instance: false,
            explicit_this: false,
            calling_convention: CallingConvention::Default,
            parameters: vec![],
            return_type: ReturnType(vec![], None),
            varargs: None,
        };
        let target_idx = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                sig.clone(),
                "Target",
                Some(make_test_method!(
                    max_stack: 1,
                    instructions: vec![Instruction::Return],
                )),
            ),
        );
        let jumper_body = make_test_method!(
            max_stack: 1,
            instructions: vec![
                Instruction::Jump(MethodSource::User(UserMethod::Definition(target_idx))),
                Instruction::Return,
                Instruction::Return,
            ],
            data_sections: vec![body::DataSection::ExceptionHandlers(vec![body::Exception {
                kind: body::ExceptionKind::Finally,
                try_offset: 0,
                try_length: 1,
                handler_offset: 2,
                handler_length: 1,
            }])],
        );
        let jumper_idx = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                sig.clone(),
                "Jumper",
                Some(jumper_body),
            ),
        );
        let res_s = loader.register_owned_assembly(res);
        let _typedef = &res_s.definition()[type_idx];
        let method_def = &res_s.definition()[jumper_idx];
        let td = TypeDescription::new(res_s.clone(), type_idx);
        let method_index = td
            .definition()
            .methods
            .iter()
            .position(|m| std::ptr::eq(m, method_def))
            .unwrap();
        let entrypoint = MethodDescription::new(
            td,
            GenericLookup::default(),
            res_s,
            MethodMemberIndex::Method(method_index),
        );
        let step_res = run_jmp_until_error(&shared, entrypoint);
        match step_res {
            StepResult::Error(crate::error::VmError::Execution(
                crate::error::ExecutionError::Aborted(msg),
            )) => {
                assert!(msg.contains("jmp out of try/catch/finally block"));
            }
            _ => panic!(
                "Expected invalid control transfer error, got {:?}",
                step_res
            ),
        }
    }
    #[test]
    fn test_jmp_signature_mismatch() {
        let loader = get_mock_loader();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT jmp test keeps shared state on its sole executor"
        )]
        let shared = Arc::new(SharedGlobalState::new(loader.clone()));
        let (mut res, _, type_idx) =
            make_test_assembly!("JmpSig.dll", "JmpSigAssembly", "JmpSigType");
        let sig_void = MethodSignature {
            instance: false,
            explicit_this: false,
            calling_convention: CallingConvention::Default,
            parameters: vec![],
            return_type: ReturnType(vec![], None),
            varargs: None,
        };
        let sig_int = i32_to_i32_signature();
        let target_idx = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                sig_int,
                "Target",
                Some(make_test_method!(
                    max_stack: 1,
                    instructions: vec![Instruction::LoadConstantInt32(1), Instruction::Return],
                )),
            ),
        );
        let jumper_body = make_test_method!(
            max_stack: 0,
            instructions: vec![Instruction::Jump(MethodSource::User(
                UserMethod::Definition(target_idx),
            ))],
        );
        let jumper_idx = res.push_method(
            type_idx,
            Method::new(Accessibility::Public, sig_void, "Jumper", Some(jumper_body)),
        );
        let res_s = loader.register_owned_assembly(res);
        let _typedef = &res_s.definition()[type_idx];
        let method_def = &res_s.definition()[jumper_idx];
        let td = TypeDescription::new(res_s.clone(), type_idx);
        let method_index = td
            .definition()
            .methods
            .iter()
            .position(|m| std::ptr::eq(m, method_def))
            .unwrap();
        let entrypoint = MethodDescription::new(
            td,
            GenericLookup::default(),
            res_s,
            MethodMemberIndex::Method(method_index),
        );
        let step_res = run_jmp_until_error(&shared, entrypoint);
        match step_res {
            StepResult::Error(crate::error::VmError::Execution(
                crate::error::ExecutionError::Aborted(msg),
            )) => {
                assert!(msg.contains("jmp signature mismatch"));
            }
            _ => panic!("Expected signature mismatch error, got {:?}", step_res),
        }
    }
}
