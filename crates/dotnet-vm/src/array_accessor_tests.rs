//! `Get`, `Set`, `Address` and the constructors of array types, run as IL on the VM.
use crate::{
    StepResult,
    error::{ExecutionError, VmError},
    pointer_provenance_tests::{
        Observe, build_program, ldind, local, run_entrypoint_observed, run_expecting_error,
        run_program, stind,
    },
};
use dotnetdll::{
    binary::signature::encoded::ArrayShape, prelude::*, resolved::signature::ManagedMethod,
};

fn base(ty: BaseType<MethodType>) -> MethodType {
    MethodType::Base(Box::new(ty))
}

fn general(element: BaseType<MethodType>, rank: usize) -> MethodType {
    base(BaseType::Array(
        base(element),
        ArrayShape {
            rank,
            sizes: vec![],
            lower_bounds: vec![],
        },
    ))
}

/// A reference to an accessor of `array` with `int32s` leading `int32` parameters.
fn accessor(
    res: &mut Resolution<'static>,
    array: &MethodType,
    name: &'static str,
    int32s: usize,
    value: Option<BaseType<MethodType>>,
    returns: ReturnType<MethodType>,
) -> UserMethod {
    let parameters = std::iter::repeat_n(BaseType::Int32, int32s)
        .chain(value)
        .map(|ty| Parameter::value(base(ty)))
        .collect();
    UserMethod::Reference(res.push_method_reference(ExternalMethodReference {
        parent: MethodReferenceParent::Type(array.clone()),
        name: name.into(),
        signature: ManagedMethod::instance(returns, parameters),
        attributes: vec![],
    }))
}

fn call(method: UserMethod) -> Instruction {
    Instruction::Call {
        tail_call: false,
        param0: MethodSource::User(method),
    }
}

fn constants(values: &[i32]) -> Vec<Instruction> {
    values
        .iter()
        .map(|&value| Instruction::LoadConstantInt32(value))
        .collect()
}

/// Writes an object reference through `Address`, collecting while the pointer is on the stack and
/// again after the store, and reads it back through `Get`. Run under Miri, this
/// covers the pointer `Address` derives from the array's storage.
#[test]
fn reference_written_through_address_reads_back_through_get() {
    let (shared, entrypoint) = build_program("AccessorAddress", |res, _| {
        let array = general(BaseType::Object, 2);
        let object = || base(BaseType::Object);
        let new_array = accessor(res, &array, ".ctor", 4, None, ReturnType::VOID);
        let address = ReturnType::reference(object());
        let address = accessor(res, &array, "Address", 2, None, address);
        let get = accessor(res, &array, "Get", 2, None, ReturnType::value(object()));

        // object[5..6, -1..1]
        let mut code = constants(&[5, 2, -1, 3]);
        code.extend([
            Instruction::NewObject(new_array),
            Instruction::StoreLocal(0),
        ]);
        // An array serves as the object to store: it needs no constructor.
        code.extend([
            Instruction::LoadConstantInt32(3),
            Instruction::NewArray(base(BaseType::Int32)),
            Instruction::StoreLocal(1),
            Instruction::LoadLocal(0),
        ]);
        code.extend(constants(&[6, 0]));
        code.push(call(address));
        code.extend([
            Instruction::LoadLocal(1),
            stind(StoreType::Object),
            // Only the array still refers to the stored object.
            Instruction::LoadNull,
            Instruction::StoreLocal(1),
            Instruction::LoadLocal(0),
        ]);
        code.extend(constants(&[6, 0]));
        code.extend([
            call(get),
            Instruction::LoadLength,
            Instruction::Convert(ConversionType::Int32),
            Instruction::Return,
        ]);
        let locals = vec![local(BaseType::Object), local(BaseType::Object)];
        (5, locals, code)
    });
    let after_address = 13;
    let after_clearing_the_local = 17;
    let mut last_collected = None;
    let mut collections = 0;
    let mut result = None;
    run_entrypoint_observed(shared, entrypoint, |engine, step| {
        if matches!(step, StepResult::Return) {
            result = Some(engine.stack.execution.evaluation_stack.pop().as_i32());
            return Observe::Stop;
        }
        let ip = engine.stack.execution.frame_stack.current_frame().state.ip;
        if [after_address, after_clearing_the_local].contains(&ip) && last_collected != Some(ip) {
            last_collected = Some(ip);
            collections += 1;
            return Observe::Collect;
        }
        Observe::Continue
    });
    assert_eq!(collections, 2);
    assert_eq!(result, Some(3));
}

/// Every accessor takes its indices in order and leaves what is under them on the stack.
#[test]
fn accessors_consume_exactly_their_arguments() {
    let result = run_program("AccessorStack", |res, _| {
        let array = general(BaseType::Int32, 3);
        let int32 = || base(BaseType::Int32);
        let new_array = accessor(res, &array, ".ctor", 3, None, ReturnType::VOID);
        let set = Some(BaseType::Int32);
        let set = accessor(res, &array, "Set", 3, set, ReturnType::VOID);
        let get = accessor(res, &array, "Get", 3, None, ReturnType::value(int32()));
        let address = ReturnType::reference(int32());
        let address = accessor(res, &array, "Address", 3, None, address);

        // 100 stays at the bottom throughout. The dimensions differ, so swapped indices fail.
        let mut code = constants(&[100, 1, 2, 3]);
        code.extend([
            Instruction::NewObject(new_array),
            Instruction::StoreLocal(0),
        ]);
        code.push(Instruction::LoadLocal(0));
        code.extend(constants(&[0, 1, 2, 7]));
        code.push(call(set));
        code.push(Instruction::LoadLocal(0));
        code.extend(constants(&[0, 1, 2]));
        code.push(Instruction::CallVirtual {
            skip_null_check: false,
            param0: MethodSource::User(get),
        });
        code.extend([Instruction::Add, Instruction::LoadLocal(0)]);
        code.extend(constants(&[0, 1, 2]));
        code.extend([call(address), ldind(LoadType::Int32)]);
        code.extend([Instruction::Add, Instruction::Return]);
        (6, vec![local(BaseType::Object)], code)
    });
    assert_eq!(result, 100 + 7 + 7);
}

/// One token site resolves once per kind of target: the second pass of this loop takes both the
/// accessor and the method from the token cache.
#[test]
fn accessor_and_method_tokens_share_the_cache() {
    let result = run_program("AccessorCache", |res, type_idx| {
        let array = general(BaseType::Int32, 1);
        let new_array = accessor(res, &array, ".ctor", 2, None, ReturnType::VOID);
        let int32 = ReturnType::value(base(BaseType::Int32));
        let get = accessor(res, &array, "Get", 1, None, int32.clone());
        let helper = res.push_method(
            type_idx,
            Method::new(
                Accessibility::Public,
                ManagedMethod::static_member(int32, vec![]),
                "Four",
                Some(make_test_method!(
                    max_stack: 1,
                    instructions: vec![Instruction::LoadConstantInt32(4), Instruction::Return],
                )),
            ),
        );
        let mut code = constants(&[4, 1]);
        code.extend([
            Instruction::NewObject(new_array),
            Instruction::StoreLocal(0),
        ]);
        let start = code.len();
        code.extend([
            Instruction::LoadLocal(0),
            call(UserMethod::Definition(helper)),
            call(get),
            call(UserMethod::Definition(helper)),
            Instruction::Add,
            Instruction::LoadLocal(1),
            Instruction::Add,
            Instruction::StoreLocal(1),
            Instruction::LoadLocal(1),
            Instruction::LoadConstantInt32(12),
            Instruction::BranchLess(NumberSign::Signed, start),
            Instruction::LoadLocal(1),
            Instruction::Return,
        ]);
        let locals = vec![local(BaseType::Object), local(BaseType::Int32)];
        (3, locals, code)
    });
    assert_eq!(result, 12);
}

/// Instructions that need a method with a body or a function pointer name the accessor they were
/// given.
#[test]
fn function_pointers_and_tokens_of_accessors_are_named_errors() {
    for (instruction, name) in [("ldftn", "Get"), ("ldtoken", "Set"), ("call", ".ctor")] {
        let error = run_expecting_error("AccessorUnsupported", |res, _| {
            let array = general(BaseType::Int32, 2);
            let method = match name {
                "Get" => {
                    let int32 = ReturnType::value(base(BaseType::Int32));
                    accessor(res, &array, name, 2, None, int32)
                }
                "Set" => {
                    let value = Some(BaseType::Int32);
                    accessor(res, &array, name, 2, value, ReturnType::VOID)
                }
                _ => accessor(res, &array, name, 2, None, ReturnType::VOID),
            };
            let source = MethodSource::User(method);
            let code = vec![
                match instruction {
                    "ldftn" => Instruction::LoadMethodPointer(source),
                    "ldtoken" => Instruction::LoadTokenMethod(source),
                    _ => call(method),
                },
                Instruction::Return,
            ];
            (3, vec![], code)
        });
        let VmError::Execution(ExecutionError::NotImplemented(message)) = error else {
            panic!("{instruction}: expected NotImplemented, got {error:?}");
        };
        assert_eq!(
            &*message,
            format!("{instruction} of the array accessor int[,]::{name}")
        );
    }
}
