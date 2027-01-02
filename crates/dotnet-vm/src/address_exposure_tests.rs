//! Conversions that store an address, and field loads that read array bytes, outside the
//! instruction sequences `shared_transfer_tests` covers.
// Release builds keep no transfer count, so the test that reads it and its imports are
// compiled only in debug builds.
#![cfg_attr(not(debug_assertions), allow(unused_imports))]
use crate::{
    StepResult,
    pointer_provenance_tests::{
        Observe, get_mock_loader, local, new_static_field, run_entrypoint_observed,
    },
    state::SharedGlobalState,
    sync::Arc,
    test_utils::{new_test_arena, parameterless_i32_signature, test_gc_handle},
};
use dotnet_types::{
    TypeDescription,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    resolution::ResolutionS,
};
use dotnet_utils::{ByteOffset, sync::Exposure};
use dotnet_value::{
    StackValue,
    layout::{ArrayLayoutManager, LayoutManager, Scalar},
    object::{HeapStorage, ObjectRef, Vector},
    pointer::ManagedPtr,
};
use dotnet_vm_ops::MemoryOps;
use dotnetdll::{prelude::*, resolved::members::Method};

/// The mock CoreLib's `IntPtr` has no fields, so the box itself fails. The flag must be set
/// before the address is formed, which comes first.
#[test]
#[allow(clippy::arc_with_non_send_sync)]
fn a_managed_pointer_converted_to_a_native_int_exposes_its_storage() {
    let shared = Arc::new(SharedGlobalState::new(get_mock_loader()));
    let mut arena = new_test_arena(&shared);
    arena.mutate_root(|gc, engine| {
        // SAFETY: F1.GcHandleRooted — the arena root stays live throughout this mutation.
        let gc_handle = unsafe { test_gc_handle(gc, engine) };
        let ctx = engine.ves_context(gc_handle);
        let native_int = ConcreteType::new(ResolutionS::NULL, BaseType::IntPtr);
        for boxes in [false, true] {
            let vector = Vector::new(
                ConcreteType::new(ResolutionS::NULL, BaseType::UInt8),
                ArrayLayoutManager {
                    element_layout: Arc::new(LayoutManager::Scalar(Scalar::UInt8)),
                    length: 2,
                },
                vec![0; 2],
            );
            let owner = ObjectRef::new(gc_handle, HeapStorage::Vec(Box::new(vector)));
            let exposure = || owner.0.unwrap().borrow().exposure();
            let pointer = StackValue::ManagedPtr(
                ManagedPtr::new(
                    owner.pointer(),
                    TypeDescription::NULL,
                    Some(owner),
                    false,
                    Some(ByteOffset::new(0)),
                )
                .into(),
            );
            assert_eq!(exposure(), Exposure::Unexposed);
            if boxes {
                let _ = ctx.box_value(&native_int, pointer);
            } else {
                ctx.new_value_type(&native_int, pointer).unwrap();
            }
            assert_eq!(exposure(), Exposure::Exposed, "boxes: {boxes}");
        }
    });
}

/// Loads `RawArrayData.Data` from an array whose first byte is 7, and returns the value and
/// the guards the method acquired for exposed storage. The VM recognises the type by name.
#[cfg(debug_assertions)]
#[allow(clippy::arc_with_non_send_sync)]
fn load_raw_array_data(assembly: &str, expose: bool) -> (i32, u64) {
    use dotnet_utils::sync::transfer::exposed_transfers_on_this_thread;

    let loader = get_mock_loader();
    let shared = Arc::new(SharedGlobalState::new(loader.clone()));
    let (mut res, _, program) = make_test_assembly!(
        format!("{assembly}.dll"),
        assembly.to_string(),
        "Program".to_string()
    );
    let mut raw = TypeDefinition::new(
        Some("System.Runtime.CompilerServices".into()),
        "RawArrayData",
    );
    raw.extends = res[program].extends.clone();
    let raw = res.push_type_definition(raw);
    let data = res.push_field(
        raw,
        Field {
            static_member: false,
            ..new_static_field("Data", BaseType::<MemberType>::UInt8)
        },
    );

    let int32 = MethodType::Base(Box::new(BaseType::Int32));
    let mut code = vec![
        Instruction::LoadConstantInt32(2),
        Instruction::NewArray(int32.clone()),
        Instruction::StoreLocal(0),
        Instruction::LoadLocal(0),
        Instruction::LoadConstantInt32(0),
        Instruction::LoadElementAddress {
            skip_type_check: false,
            skip_range_check: false,
            skip_null_check: false,
            param0: int32,
        },
        Instruction::Duplicate,
        Instruction::LoadConstantInt32(7),
        crate::pointer_provenance_tests::stind(StoreType::Int32),
    ];
    if expose {
        code.push(Instruction::Convert(ConversionType::UIntPtr));
    }
    code.extend([
        Instruction::Pop,
        Instruction::LoadLocal(0),
        Instruction::LoadField {
            param0: FieldSource::Definition(data),
            unaligned: None,
            volatile: false,
        },
        Instruction::Return,
    ]);
    let body = make_test_method!(
        max_stack: 3,
        instructions: code,
        locals: vec![local(BaseType::Object)]
    );
    res.push_method(
        program,
        Method::new(
            Accessibility::Public,
            parameterless_i32_signature(),
            "Run",
            Some(body),
        ),
    );
    let method = MethodDescription::new(
        TypeDescription::new(loader.register_owned_assembly(res), program),
        GenericLookup::default(),
        MethodMemberIndex::Method(0),
    );

    let before = exposed_transfers_on_this_thread();
    let mut result = None;
    run_entrypoint_observed(shared, method, |engine, step| {
        if matches!(step, StepResult::Return) {
            result = Some(engine.stack.execution.evaluation_stack.pop().as_i32());
        }
        Observe::Continue
    });
    (
        result.expect("the method returned"),
        exposed_transfers_on_this_thread() - before,
    )
}

#[test]
#[cfg(debug_assertions)]
fn raw_array_data_load_takes_the_guard_of_an_exposed_array() {
    assert_eq!(load_raw_array_data("RawDataUnexposed", false), (7, 0));
    assert_eq!(load_raw_array_data("RawDataExposed", true), (7, 1));
}
