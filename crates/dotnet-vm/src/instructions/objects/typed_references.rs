use crate::{
    StepResult,
    stack::ops::{EvalStackOps, ExceptionOps, LoaderOps, ResolutionOps},
};

const INVALID_PROGRAM_MSG: &str = "Common Language Runtime detected an invalid program.";
const INVALID_CAST_MSG: &str = "Specified cast is not valid.";
use dotnet_macros::dotnet_instruction;
use dotnet_value::{StackValue, TypedReferenceSlot};
use dotnetdll::prelude::*;
use std::sync::Arc;

#[dotnet_instruction(MakeTypedReference(class))]
pub fn mkrefany<'gc, T: ResolutionOps<'gc> + LoaderOps + ExceptionOps<'gc> + EvalStackOps<'gc>>(
    ctx: &mut T,
    class: &MethodType,
) -> StepResult {
    let ptr = vm_pop!(ctx);
    let StackValue::ManagedPtr(m) = ptr else {
        return ctx
            .throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG);
    };
    let target_type = dotnet_vm_ops::vm_try!(ctx.make_concrete(class));
    let target_td = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target_type));
    ctx.push(StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
        m,
        Arc::new(target_td),
    ))));
    StepResult::Continue
}

#[dotnet_instruction(ReadTypedReferenceType)]
pub fn refanytype<'gc, T: ExceptionOps<'gc> + EvalStackOps<'gc>>(ctx: &mut T) -> StepResult {
    let tr = vm_pop!(ctx);
    let StackValue::TypedRef(slot) = tr else {
        return ctx
            .throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG);
    };
    // refanytype pushes a RuntimeTypeHandle (which is a pointer to the type)
    ctx.push(StackValue::NativeInt(
        Arc::as_ptr(slot.type_desc()).expose_provenance() as isize,
    ));
    StepResult::Continue
}

#[dotnet_instruction(ReadTypedReferenceValue(class))]
pub fn refanyval<'gc, T: ResolutionOps<'gc> + LoaderOps + ExceptionOps<'gc> + EvalStackOps<'gc>>(
    ctx: &mut T,
    class: &MethodType,
) -> StepResult {
    let tr = vm_pop!(ctx);
    let StackValue::TypedRef(slot) = tr else {
        return ctx
            .throw_by_name_with_message("System.InvalidProgramException", INVALID_PROGRAM_MSG);
    };
    let (m, td) = slot.into_parts();
    let target_type = dotnet_vm_ops::vm_try!(ctx.make_concrete(class));
    let target_td = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(target_type));

    if *td != target_td {
        return ctx.throw_by_name_with_message("System.InvalidCastException", INVALID_CAST_MSG);
    }

    ctx.push(StackValue::ManagedPtr(m));
    StepResult::Continue
}
