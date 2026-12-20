//! Metadata behind the pseudo-custom attributes that stock .NET reports for fields, methods,
//! parameters and return parameters: field offsets, marshalling descriptors and P/Invoke
//! import information. The managed support code builds the attribute data from these facts.

use crate::{ReflectionIntrinsicHost, common};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    error::{ExecutionError, VmError},
    generics::GenericLookup,
    members::MethodDescription,
    resolution::{AttributeOwner, ResolutionS},
    runtime::RuntimeType,
};
#[cfg(feature = "multithreading")]
use dotnet_value::StackValue;
use dotnet_value::object::ObjectRef;
use dotnet_vm_data::StepResult;

fn metadata_error(error: impl std::fmt::Display) -> VmError {
    ExecutionError::InternalError(format!("pseudo attribute metadata: {error}").into()).into()
}

/// The metadata owner and resolution of a field, method, constructor or parameter wrapper.
/// `is_return` selects the return parameter of a method wrapper. The final flag tells whether
/// the owner has marshalling metadata, without having to read the original descriptor.
#[cold]
fn interop_owner<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    receiver: ObjectRef<'gc>,
    is_return: bool,
) -> Result<Option<(ResolutionS, AttributeOwner, bool)>, VmError> {
    let desc = ctx.get_heap_description(receiver)?;
    let name = desc.type_name();
    Ok(match ctx.loader().canonical_type_name(&name) {
        "DotnetRs.FieldInfo" => {
            let (field, _) = common::resolve_runtime_field(ctx, receiver)?;
            Some((
                field.resolution(),
                AttributeOwner::Field(field.parent.index, field.index),
                field.field().marshal.is_some(),
            ))
        }
        "DotnetRs.MethodInfo" | "DotnetRs.ConstructorInfo" => {
            let (method, _) = common::resolve_runtime_method(ctx, receiver)?;
            let owner = if is_return {
                AttributeOwner::Parameter(method.parent.index, method.method_member_index, None)
            } else {
                AttributeOwner::Method(method.parent.index, method.method_member_index)
            };
            let has_marshal = is_return
                && method
                    .method()
                    .return_type_metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.marshal.is_some());
            Some((method.resolution(), owner, has_marshal))
        }
        "DotnetRs.ParameterInfo" => {
            let (method, _, position) =
                crate::parameters::resolve_runtime_parameter(ctx, receiver)?;
            Some((
                method.resolution(),
                AttributeOwner::Parameter(
                    method.parent.index,
                    method.method_member_index,
                    Some(position),
                ),
                method
                    .method()
                    .parameter_metadata
                    .get(position)
                    .and_then(Option::as_ref)
                    .is_some_and(|metadata| metadata.marshal.is_some()),
            ))
        }
        _ => None,
    })
}

#[dotnet_intrinsic("static int DotnetRs.AttributeDataReader::FieldOffset(object)")]
pub fn field_offset<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let receiver = ctx.pop_obj();
    let (field, _) = dotnet_vm_ops::vm_try!(common::resolve_runtime_field(ctx, receiver));
    let offset = field
        .field()
        .offset
        .and_then(|offset| i32::try_from(offset).ok());
    ctx.push_i32(offset.unwrap_or(-1));
    StepResult::Continue
}

#[dotnet_intrinsic("static byte[] DotnetRs.AttributeDataReader::MarshalDescriptor(object, bool)")]
pub fn marshal_descriptor<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let is_return = ctx.pop_i32() != 0;
    let receiver = ctx.pop_obj();
    let owner = dotnet_vm_ops::vm_try!(interop_owner(ctx, receiver, is_return));
    let descriptor = match owner.and_then(|(resolution, owner, has_marshal)| {
        if has_marshal {
            resolution.raw_marshal_descriptor(owner)
        } else {
            None
        }
    }) {
        Some(Ok(descriptor)) => descriptor,
        Some(Err(error)) => return StepResult::Error(metadata_error(error)),
        None => None,
    };
    let Some(descriptor) = descriptor else {
        ctx.push_obj(ObjectRef(None));
        return StepResult::Continue;
    };
    let element = RuntimeType::UInt8.to_concrete(ctx.loader().as_ref());
    let mut vector = dotnet_vm_ops::vm_try!(ctx.new_vector(element, descriptor.len()));
    vector.get_mut().copy_from_slice(&descriptor);
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let array = ctx.alloc_vec_ref(gc, vector);
    ctx.push_obj(array);
    StepResult::Continue
}

/// The ImplMap mapping flags of a P/Invoke method, or -1 for any other method.
#[dotnet_intrinsic("static int DotnetRs.AttributeDataReader::PInvokeFlags(object)")]
pub fn pinvoke_flags<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let receiver = ctx.pop_obj();
    let (method, _) = dotnet_vm_ops::vm_try!(common::resolve_runtime_method(ctx, receiver));
    let flags = if method.method().pinvoke.is_some() {
        match method
            .resolution()
            .raw_pinvoke_flags(method.parent.index, method.method_member_index)
        {
            Some(Ok(flags)) => flags.map_or(-1, i32::from),
            Some(Err(error)) => return StepResult::Error(metadata_error(error)),
            None => -1,
        }
    } else {
        -1
    };
    ctx.push_i32(flags);
    StepResult::Continue
}

/// The import library (`module == true`) or entry point name of a P/Invoke method.
#[dotnet_intrinsic("static string DotnetRs.AttributeDataReader::PInvokeName(object, bool)")]
pub fn pinvoke_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let module = ctx.pop_i32() != 0;
    let receiver = ctx.pop_obj();
    let (method, _) = dotnet_vm_ops::vm_try!(common::resolve_runtime_method(ctx, receiver));
    let Some(import) = method.method().pinvoke.as_ref() else {
        return StepResult::Error(metadata_error("method is not a P/Invoke"));
    };
    let name = if module {
        let scope = &method.resolution().definition()[import.import_scope];
        scope.name.to_string()
    } else {
        import.import_name.to_string()
    };
    ctx.push_string(name.as_str().into());
    StepResult::Continue
}

#[cold]
fn pseudo_named_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    owner: ObjectRef<'gc>,
    name: ObjectRef<'gc>,
) -> Result<Option<RuntimeType>, VmError> {
    let name = crate::types::string_from_heap_obj(name)?;
    let Some((resolution, _, _)) = interop_owner(ctx, owner, false)? else {
        return Ok(None);
    };
    Ok(super::serialized_type::resolve(ctx.loader().as_ref(), resolution, &name).ok())
}

/// Resolves a type name stored in marshalling metadata against the owner's assembly. A name that
/// does not resolve yields null, as stock .NET does for an unloadable marshaller type.
#[dotnet_intrinsic(
    "static System.Type DotnetRs.AttributeDataReader::TryResolveType(object, string)"
)]
pub fn try_resolve_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    if let (StackValue::ObjectRef(name), StackValue::ObjectRef(owner)) =
        (ctx.peek_stack_at(0), ctx.peek_stack_at(1))
        && let Ok(Some(ty)) = pseudo_named_type(ctx, owner, name)
        && let Some(step) =
            ctx.reflection_push_canonical_on_miss(dotnet_vm_ops::effects::CanonicalKey::Type(ty), 2)
    {
        return step;
    }
    let name = ctx.pop_obj();
    let owner = ctx.pop_obj();
    match dotnet_vm_ops::vm_try!(pseudo_named_type(ctx, owner, name)) {
        Some(ty) => {
            let result = common::get_runtime_type(ctx, ty);
            ctx.push_obj(result);
        }
        None => ctx.push_obj(ObjectRef(None)),
    }
    StepResult::Continue
}
