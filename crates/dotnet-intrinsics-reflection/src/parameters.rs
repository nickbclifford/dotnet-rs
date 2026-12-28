use crate::ReflectionIntrinsicHost;
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    error::ExecutionError, generics::GenericLookup, members::MethodDescription,
    runtime::RuntimeType,
};
#[cfg(feature = "multithreading")]
use dotnet_value::StackValue;
use dotnet_value::object::ObjectRef;
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::SupportSlotOps;
use dotnet_vm_ops::ops::{LoaderOps, TypedStackOps};
use dotnetdll::resolved::signature::ParameterType;

#[dotnet_intrinsic("string DotnetRs.ParameterInfo::GetName()")]
#[dotnet_intrinsic("System.Type DotnetRs.ParameterInfo::GetParameterType()")]
#[dotnet_intrinsic("System.Reflection.MemberInfo DotnetRs.ParameterInfo::GetMember()")]
pub fn runtime_parameter_info_intrinsic_call<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    {
        use dotnet_vm_ops::effects::CanonicalKey;
        match method.method().name.as_ref() {
            "GetParameterType" | "GetMember" => {
                if let StackValue::ObjectRef(receiver) = ctx.peek_stack_at(0)
                    && let Ok((member, lookup, position)) = resolve_runtime_parameter(ctx, receiver)
                {
                    let key = if method.method().name == "GetMember" {
                        CanonicalKey::Method(member, lookup)
                    } else {
                        let parameter = &member.signature().parameters[position].1;
                        let runtime_type = match parameter {
                            ParameterType::Value(ty) => ctx
                                .reflection_make_runtime_type_for_method(
                                    member.clone(),
                                    &lookup,
                                    ty,
                                ),
                            ParameterType::Ref(ty) => RuntimeType::ByRef(Box::new(
                                ctx.reflection_make_runtime_type_for_method(
                                    member.clone(),
                                    &lookup,
                                    ty,
                                ),
                            )),
                            ParameterType::TypedReference => RuntimeType::TypedReference,
                        };
                        CanonicalKey::Type(runtime_type)
                    };
                    if let Some(step) = ctx.reflection_push_canonical_on_miss(key, 1) {
                        return step;
                    }
                }
            }
            _ => {}
        }
    }
    let method_name = &*method.method().name;

    match method_name {
        "GetName" => {
            let obj = ctx.pop_obj();
            let (m_desc, _lookup, position) =
                dotnet_vm_ops::vm_try!(resolve_runtime_parameter(ctx, obj));
            // Null if the metadata names no parameter there, as for a delegate built at run time.
            match m_desc
                .method()
                .parameter_metadata
                .get(position)
                .and_then(|metadata| metadata.as_ref()?.name.as_deref())
            {
                Some(name) => ctx.push_string(name.into()),
                None => ctx.push_obj(dotnet_value::object::ObjectRef(None)),
            }
            StepResult::Continue
        }
        "GetParameterType" => {
            let obj = ctx.pop_obj();
            let (m_desc, lookup, position) =
                dotnet_vm_ops::vm_try!(resolve_runtime_parameter(ctx, obj));
            let param_type = &m_desc.signature().parameters[position].1;

            let rt = match param_type {
                ParameterType::Value(t) => {
                    ctx.reflection_make_runtime_type_for_method(m_desc.clone(), &lookup, t)
                }
                ParameterType::Ref(t) => RuntimeType::ByRef(Box::new(
                    ctx.reflection_make_runtime_type_for_method(m_desc.clone(), &lookup, t),
                )),
                ParameterType::TypedReference => RuntimeType::TypedReference,
            };
            let rt_obj = crate::common::get_runtime_type(ctx, rt);
            ctx.push_obj(rt_obj);
            StepResult::Continue
        }
        "GetMember" => {
            let obj = ctx.pop_obj();
            let (m_desc, lookup, _) = dotnet_vm_ops::vm_try!(resolve_runtime_parameter(ctx, obj));
            let member_obj = crate::common::get_runtime_method_obj(ctx, m_desc, lookup);
            ctx.push_obj(member_obj);
            StepResult::Continue
        }
        _ => unreachable!("unhandled ParameterInfo intrinsic: {}", method_name),
    }
}

pub(crate) fn resolve_runtime_parameter<'gc>(
    ctx: &(impl TypedStackOps<'gc> + LoaderOps + crate::ReflectionRegistryHost<'gc>),
    obj: ObjectRef<'gc>,
) -> Result<(MethodDescription, GenericLookup, usize), ExecutionError> {
    obj.try_as_object(|instance| {
        let method_index = ctx
            .loader()
            .parameter_info_method_index_field(&instance.instance_storage, instance.description)
            .expect("validated ParameterInfo method-index support slot")
            .read();
        let position = ctx
            .loader()
            .parameter_info_position_field(&instance.instance_storage, instance.description)
            .expect("validated ParameterInfo position support slot")
            .read();
        let (m_desc, lookup) = ctx.reflection_runtime_method_by_index(method_index);
        (m_desc, lookup, position as usize)
    })
}

#[dotnet_intrinsic(
    "System.Reflection.ParameterAttributes DotnetRs.ParameterInfo::GetParameterAttributes()"
)]
#[dotnet_intrinsic("object DotnetRs.ParameterInfo::GetDefaultConstant()")]
pub fn runtime_parameter_metadata<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    intrinsic: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let receiver = ctx.pop_obj();
    let (method, _, position) = dotnet_vm_ops::vm_try!(resolve_runtime_parameter(ctx, receiver));
    let metadata = method
        .method()
        .parameter_metadata
        .get(position)
        .and_then(Option::as_ref);
    if intrinsic.method().name == "GetParameterAttributes" {
        ctx.push_i32(parameter_attributes(metadata));
        StepResult::Continue
    } else if let Some(value) = metadata.and_then(|metadata| metadata.default.as_ref()) {
        crate::fields::push_raw_constant(ctx, value)
    } else {
        ctx.push_obj(ObjectRef(None));
        StepResult::Continue
    }
}

pub(crate) fn parameter_attributes(
    metadata: Option<&dotnetdll::prelude::ParameterMetadata<'_>>,
) -> i32 {
    metadata.map_or(0, |metadata| {
        i32::from(metadata.is_in)
            | (i32::from(metadata.is_out) << 1)
            | (i32::from(metadata.optional) << 4)
            | (i32::from(metadata.default.is_some()) << 12)
            | (i32::from(metadata.marshal.is_some()) << 13)
    })
}
