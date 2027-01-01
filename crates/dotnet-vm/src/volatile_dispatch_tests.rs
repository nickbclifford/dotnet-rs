//! Checks that the `volatile.` prefix on an instruction reaches the memory transfer as
//! [`AccessKind::Volatile`], and that its absence reaches it as [`AccessKind::Plain`].
//!
//! Each program runs the six prefixed instance instructions and the static pair once, in a
//! fixed order, and the test compares the transfers the run recorded against that order.

use crate::{
    pointer_provenance_tests::{local, new_static_field, push_test_value_type, run_program},
    stack::raw_memory_ops_impl::access_log::{self, Transfer},
};
use dotnet_utils::atomic::AccessKind;
use dotnetdll::prelude::*;

/// Runs every prefixed instruction once with the given prefix state and returns the
/// transfers recorded during the run. The program returns the sum of the four loads.
fn run_all(asm: &str, volatile: bool) -> (i32, Vec<(Transfer, AccessKind)>) {
    let int32 = MethodType::Base(Box::new(BaseType::Int32));
    access_log::take();
    let result = run_program(asm, |res, type_idx| {
        let (_, struct_ty, field) = push_test_value_type(res, "Holder", false, false);
        let static_field = FieldSource::Definition(res.push_field(
            type_idx,
            new_static_field("Slot", BaseType::<MemberType>::Int32),
        ));
        (
            3,
            vec![local(struct_ty), local(BaseType::Int32)],
            vec![
                // stfld / ldfld on the struct local.
                Instruction::LoadLocalAddress(0),
                Instruction::LoadConstantInt32(1),
                Instruction::StoreField {
                    param0: field,
                    unaligned: None,
                    volatile,
                },
                Instruction::LoadLocalAddress(0),
                Instruction::LoadField {
                    param0: field,
                    unaligned: None,
                    volatile,
                },
                // stind / ldind on the int local.
                Instruction::LoadLocalAddress(1),
                Instruction::LoadConstantInt32(2),
                Instruction::StoreIndirect {
                    param0: StoreType::Int32,
                    unaligned: None,
                    volatile,
                },
                Instruction::LoadLocalAddress(1),
                Instruction::LoadIndirect {
                    param0: LoadType::Int32,
                    unaligned: None,
                    volatile,
                },
                Instruction::Add,
                // stobj / ldobj on the int local.
                Instruction::LoadLocalAddress(1),
                Instruction::LoadConstantInt32(4),
                Instruction::StoreObject {
                    param0: int32.clone(),
                    unaligned: None,
                    volatile,
                },
                Instruction::LoadLocalAddress(1),
                Instruction::LoadObject {
                    param0: int32.clone(),
                    unaligned: None,
                    volatile,
                },
                Instruction::Add,
                // stsfld / ldsfld.
                Instruction::LoadConstantInt32(8),
                Instruction::StoreStaticField {
                    param0: static_field,
                    volatile,
                },
                Instruction::LoadStaticField {
                    param0: static_field,
                    volatile,
                },
                Instruction::Add,
                Instruction::Return,
            ],
        )
    });
    (result, access_log::take())
}

fn expected(kind: AccessKind) -> Vec<(Transfer, AccessKind)> {
    [
        Transfer::WriteValue,  // stfld
        Transfer::ReadValue,   // ldfld
        Transfer::WriteValue,  // stind
        Transfer::ReadValue,   // ldind
        Transfer::WriteBytes,  // stobj of a reference-free type
        Transfer::ReadBytes,   // ldobj
        Transfer::StaticStore, // stsfld
        Transfer::StaticLoad,  // ldsfld
    ]
    .into_iter()
    .map(|transfer| (transfer, kind))
    .collect()
}

#[test]
fn volatile_prefix_reaches_every_transfer() {
    let (result, log) = run_all("VolatileDispatch", true);
    assert_eq!(result, 15);
    assert_eq!(log, expected(AccessKind::Volatile));
}

#[test]
fn unprefixed_instructions_transfer_as_plain() {
    let (result, log) = run_all("PlainDispatch", false);
    assert_eq!(result, 15);
    assert_eq!(log, expected(AccessKind::Plain));
}
