//! The `DotnetRs.ArrayOps` primitives behind `System.Array`, called from IL.
use crate::{
    StepResult,
    pointer_provenance_tests::{Observe, build_program, local, run_entrypoint_observed},
};
use dotnetdll::{prelude::*, resolved::signature::ManagedMethod};

fn base(ty: BaseType<MethodType>) -> MethodType {
    MethodType::Base(Box::new(ty))
}

fn array_op(
    res: &mut Resolution<'static>,
    array_ops: TypeRefIndex,
    name: &'static str,
    parameters: &[BaseType<MethodType>],
    returns: ReturnType<MethodType>,
) -> Instruction {
    let parameters = parameters
        .iter()
        .map(|ty| Parameter::value(base(ty.clone())))
        .collect();
    let method = res.push_method_reference(ExternalMethodReference {
        parent: MethodReferenceParent::Type(BaseType::class(array_ops).into()),
        name: name.into(),
        signature: ManagedMethod::static_member(returns, parameters),
        attributes: vec![],
    });
    Instruction::Call {
        tail_call: false,
        param0: MethodSource::User(UserMethod::Reference(method)),
    }
}

/// An object that only an array element refers to survives a collection after `SetFlat` stored it
/// and after `CopyFlat` copied it, and `GetFlat` returns it.
#[test]
fn references_written_by_set_flat_and_copy_flat_are_traced() {
    use BaseType::{Int32, Object};

    let (shared, entrypoint) = build_program("ArrayOpsReferences", |res, _| {
        let support = res.push_assembly_reference(ExternalAssemblyReference::new(
            dotnet_assemblies::SUPPORT_ASSEMBLY,
        ));
        let array_ops = res.push_type_reference(ExternalTypeReference::new(
            Some("DotnetRs".into()),
            "ArrayOps",
            ResolutionScope::Assembly(support),
        ));
        let set = array_op(
            res,
            array_ops,
            "SetFlat",
            &[Object, Int32, Object],
            ReturnType::VOID,
        );
        let copy = [Object, Int32, Object, Int32, Int32];
        let copy = array_op(res, array_ops, "CopyFlat", &copy, ReturnType::VOID);
        let get = ReturnType::value(base(Object));
        let get = array_op(res, array_ops, "GetFlat", &[Object, Int32], get);

        let int32 = Instruction::LoadConstantInt32;
        let code = vec![
            int32(2),
            Instruction::NewArray(base(Object)),
            Instruction::StoreLocal(0),
            int32(3),
            Instruction::NewArray(base(Object)),
            Instruction::StoreLocal(1),
            // source[1] = new int[5]: an array needs no constructor to call.
            Instruction::LoadLocal(0),
            int32(1),
            int32(5),
            Instruction::NewArray(base(Int32)),
            set,
            // 11: only the source refers to the object.
            Instruction::LoadLocal(0),
            int32(0),
            Instruction::LoadLocal(1),
            int32(1),
            int32(2),
            copy,
            Instruction::LoadNull,
            Instruction::StoreLocal(0),
            // 19: only the destination does.
            Instruction::LoadLocal(1),
            int32(2),
            get,
            Instruction::LoadLength,
            Instruction::Convert(ConversionType::Int32),
            Instruction::Return,
        ];
        (5, vec![local(Object), local(Object)], code)
    });

    let mut pending = vec![19, 11];
    let mut result = None;
    run_entrypoint_observed(shared, entrypoint, |engine, step| {
        if matches!(step, StepResult::Return) {
            result = Some(engine.stack.execution.evaluation_stack.pop().as_i32());
            return Observe::Stop;
        }
        let ip = engine.stack.execution.frame_stack.current_frame().state.ip;
        if pending.last() == Some(&ip) {
            pending.pop();
            return Observe::Collect;
        }
        Observe::Continue
    });
    assert!(pending.is_empty(), "no collection at {pending:?}");
    assert_eq!(result, Some(5));
}
