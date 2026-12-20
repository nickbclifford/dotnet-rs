use crate::{ReflectionIntrinsicHost, common};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    error::{ExecutionError, VmError},
    generics::GenericLookup,
    members::MethodDescription,
    resolution::RawMethodBody,
    runtime::RuntimeType,
};
#[cfg(feature = "multithreading")]
use dotnet_value::StackValue;
use dotnet_value::object::ObjectRef;
use dotnet_vm_data::StepResult;
use dotnetdll::{
    prelude::LocalVariable,
    resolved::body::{DataSection, ExceptionKind},
};
use std::sync::Arc;

fn metadata_error(error: impl std::fmt::Display) -> VmError {
    ExecutionError::InternalError(format!("method body metadata: {error}").into()).into()
}

type ReflectedBody = (
    Arc<RawMethodBody>,
    &'static dotnetdll::resolved::body::Method,
);

fn body(method: &MethodDescription) -> Result<Option<ReflectedBody>, VmError> {
    let raw = method
        .resolution()
        .raw_method_body(method.parent.index, method.method_member_index)
        .ok_or_else(|| metadata_error("source image is unavailable"))?
        .map_err(metadata_error)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let decoded = method
        .resolution()
        .definition()
        .method_body(method.method_index())
        .map_err(metadata_error)?;
    Ok(Some((raw, decoded)))
}

fn body_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    method: &MethodDescription,
    lookup: &GenericLookup,
    index: usize,
    clause: bool,
) -> Result<RuntimeType, VmError> {
    let (_, decoded) = body(method)?.ok_or_else(|| metadata_error("method has no body"))?;
    if clause {
        let exception = decoded
            .data_sections
            .iter()
            .flat_map(|section| match section {
                DataSection::ExceptionHandlers(clauses) => clauses.as_slice(),
                _ => &[],
            })
            .nth(index)
            .ok_or_else(|| metadata_error("invalid clause index"))?;
        let ExceptionKind::TypedException(ty) = &exception.kind else {
            return Err(metadata_error("clause is not a catch"));
        };
        Ok(ctx.reflection_make_runtime_type_for_method(method.clone(), lookup, ty))
    } else {
        match decoded
            .header
            .local_variables
            .get(index)
            .ok_or_else(|| metadata_error("invalid local index"))?
        {
            LocalVariable::TypedReference => Ok(RuntimeType::TypedReference),
            LocalVariable::Variable {
                var_type, by_ref, ..
            } => {
                let ty =
                    ctx.reflection_make_runtime_type_for_method(method.clone(), lookup, var_type);
                Ok(if *by_ref {
                    RuntimeType::ByRef(Box::new(ty))
                } else {
                    ty
                })
            }
        }
    }
}

#[dotnet_intrinsic(
    "static int DotnetRs.MethodBodyReader::ReadInt(System.Reflection.MethodBase, int, int)"
)]
pub fn read_int<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    let kind = ctx.pop_i32();
    let index = ctx.pop_i32() as usize;
    let obj = ctx.pop_obj();
    let (method, _) = dotnet_vm_ops::vm_try!(common::resolve_runtime_method(ctx, obj));
    let data = dotnet_vm_ops::vm_try!(body(&method));
    if kind == 0 {
        ctx.push_i32(i32::from(data.is_some()));
        return StepResult::Continue;
    }
    let Some((raw, decoded)) = data else {
        return StepResult::Error(metadata_error("method has no body"));
    };
    let result = match kind {
        1 => raw.local_signature_token as i32,
        2 => decoded.header.maximum_stack_size as i32,
        3 => i32::from(decoded.header.initialize_locals),
        4 => decoded.header.local_variables.len() as i32,
        5 => raw.clauses.len() as i32,
        6 => match decoded.header.local_variables.get(index) {
            Some(LocalVariable::Variable { pinned, .. }) => i32::from(*pinned),
            Some(LocalVariable::TypedReference) => 0,
            None => return StepResult::Error(metadata_error("invalid local index")),
        },
        7..=12 => {
            let Some(clause) = raw.clauses.get(index) else {
                return StepResult::Error(metadata_error("invalid clause index"));
            };
            (match kind {
                7 => clause.flags,
                8 => clause.try_offset,
                9 => clause.try_length,
                10 => clause.handler_offset,
                11 => clause.handler_length,
                _ => clause.class_token_or_filter,
            }) as i32
        }
        _ => return StepResult::Error(metadata_error("invalid body property")),
    };
    ctx.push_i32(result);
    StepResult::Continue
}

#[dotnet_intrinsic("static byte[] DotnetRs.MethodBodyReader::ReadIL(System.Reflection.MethodBase)")]
pub fn read_il<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let (method, _) = dotnet_vm_ops::vm_try!(common::resolve_runtime_method(ctx, obj));
    let Some((raw, _)) = dotnet_vm_ops::vm_try!(body(&method)) else {
        return StepResult::Error(metadata_error("method has no body"));
    };
    let element = RuntimeType::UInt8.to_concrete(ctx.loader().as_ref());
    let mut vector = dotnet_vm_ops::vm_try!(ctx.new_vector(element, raw.il.len()));
    vector.get_mut().copy_from_slice(&raw.il);
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let array = ctx.alloc_vec_ref(gc, vector);
    ctx.push_obj(array);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static System.Type DotnetRs.MethodBodyReader::ReadType(System.Reflection.MethodBase, int, bool)"
)]
pub fn read_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    if let (StackValue::ObjectRef(obj), StackValue::Int32(index), StackValue::Int32(clause)) = (
        ctx.peek_stack_at(2),
        ctx.peek_stack_at(1),
        ctx.peek_stack_at(0),
    ) && let Ok((method, lookup)) = common::resolve_runtime_method(ctx, obj)
        && let Ok(ty) = body_type(ctx, &method, &lookup, index as usize, clause != 0)
        && let Some(step) =
            ctx.reflection_push_canonical_on_miss(dotnet_vm_ops::effects::CanonicalKey::Type(ty), 3)
    {
        return step;
    }
    let clause = ctx.pop_i32() != 0;
    let index = ctx.pop_i32() as usize;
    let obj: ObjectRef<'gc> = ctx.pop_obj();
    let (method, lookup) = dotnet_vm_ops::vm_try!(common::resolve_runtime_method(ctx, obj));
    let ty = dotnet_vm_ops::vm_try!(body_type(ctx, &method, &lookup, index, clause));
    let result = common::get_runtime_type(ctx, ty);
    ctx.push_obj(result);
    StepResult::Continue
}
