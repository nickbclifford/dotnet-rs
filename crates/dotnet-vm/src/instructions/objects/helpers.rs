use crate::{
    StepResult,
    stack::ops::{LoaderOps, ReflectionOps, ResolutionOps},
};
use dotnet_value::object::ObjectRef;
use dotnet_vm_ops::instance_of::object_is_instance_of;
use dotnetdll::prelude::*;

pub(super) fn check_object_assignability<
    'gc,
    T: ResolutionOps<'gc> + ReflectionOps<'gc> + LoaderOps,
>(
    ctx: &mut T,
    target_obj: ObjectRef<'gc>,
    param0: &MethodType,
) -> Result<bool, StepResult> {
    let target_ct = ctx
        .make_concrete(param0)
        .map_err(|e| StepResult::Error(e.into()))?;
    object_is_instance_of(ctx, target_obj, target_ct)
}
