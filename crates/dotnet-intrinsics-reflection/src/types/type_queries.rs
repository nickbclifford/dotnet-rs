use crate::{
    ReflectionIntrinsicHost,
    types::{
        build_generic_lookup_from_runtime_type, populate_reflection_array, string_from_heap_obj,
    },
};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    TypeDescription, TypeResolver, WellKnown,
    generics::{ConcreteType, GenericLookup, member_to_method_type},
    members::MethodDescription,
    runtime::{RuntimeType, runtime_type_from_concrete, runtime_type_from_method_type},
};
use dotnet_value::{
    StackValue,
    layout::HasLayout,
    object::{HeapStorage, ObjectRef},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::SupportSlotOps;
use dotnet_vm_ops::ops::{LoaderOps, MemoryOps, TypedStackOps};
use dotnetdll::{
    prelude::{BaseType, Kind, MemberType, MethodType, TypeSource},
    resolved::types::Accessibility as TypeAccessibility,
};
use std::collections::{HashSet, VecDeque};

pub(super) fn resolve_base_runtime_type(
    loader: &impl TypeResolver,
    curr_td: &TypeDescription,
    curr_lookup: &GenericLookup,
) -> Option<RuntimeType> {
    let base_source = curr_td.definition().extends.as_ref()?;
    let method_type = member_to_method_type(base_source);
    runtime_type_from_method_type(
        loader,
        curr_td.resolution.clone(),
        &method_type,
        curr_lookup,
    )
}

fn enqueue_runtime_type<T: LoaderOps>(
    ctx: &mut T,
    queue: &mut VecDeque<(TypeDescription, GenericLookup)>,
    runtime_type: &RuntimeType,
) {
    if let RuntimeType::Type(td) | RuntimeType::Generic(td, _) = runtime_type {
        let lookup = build_generic_lookup_from_runtime_type(ctx, runtime_type);
        queue.push_back((td.clone(), lookup));
    }
}

fn is_generic_type_definition(runtime_type: &RuntimeType) -> bool {
    match runtime_type {
        RuntimeType::Generic(_, args) => {
            !args.is_empty()
                && args
                    .iter()
                    .all(|arg| matches!(arg, RuntimeType::TypeParameter { .. }))
        }
        _ => false,
    }
}

enum InterfaceTraversalControl {
    Continue,
    QueueResolvedInterface,
    Stop,
}

#[allow(
    clippy::mutable_key_type,
    reason = "ConcreteType reaches Arc<MetadataArena> which has Mutex fields, but \
              its Hash/Eq never inspect arena state; ResolutionS identifies metadata \
              by pointer. Copy-id interning would close this lint but is deferred to \
              preserve descriptor-owned arena lifetimes."
)]
fn traverse_interfaces_and_base_types<'gc, T, F>(
    ctx: &mut T,
    rt: RuntimeType,
    mut on_interface: F,
) -> Option<RuntimeType>
where
    T: ReflectionIntrinsicHost<'gc>,
    F: FnMut(&mut T, &RuntimeType) -> InterfaceTraversalControl,
{
    let mut seen = HashSet::new();

    let target_type = match rt {
        RuntimeType::Type(_) | RuntimeType::Generic(_, _) => rt,
        _ => {
            let ct = rt.to_concrete(ctx.loader().as_ref());
            match ctx.loader().find_concrete_type(ct) {
                Ok(td) => RuntimeType::Type(td),
                Err(_) => return None,
            }
        }
    };

    let (RuntimeType::Type(td) | RuntimeType::Generic(td, _)) = &target_type else {
        return None;
    };

    let mut queue = VecDeque::new();
    let lookup = build_generic_lookup_from_runtime_type(ctx, &target_type);
    queue.push_back((td.clone(), lookup));

    while let Some((curr_td, curr_lookup)) = queue.pop_front() {
        for (_, interface_source) in &curr_td.definition().implements {
            let method_type = member_to_method_type(interface_source);
            let Some(resolved_interface) = runtime_type_from_method_type(
                ctx.loader().as_ref(),
                curr_td.resolution.clone(),
                &method_type,
                &curr_lookup,
            ) else {
                continue;
            };

            if seen.insert(resolved_interface.clone()) {
                match on_interface(ctx, &resolved_interface) {
                    InterfaceTraversalControl::Continue => {}
                    InterfaceTraversalControl::QueueResolvedInterface => {
                        enqueue_runtime_type(ctx, &mut queue, &resolved_interface);
                    }
                    InterfaceTraversalControl::Stop => return Some(resolved_interface),
                }
            }
        }

        let Some(base_rt) =
            resolve_base_runtime_type(ctx.loader().as_ref(), &curr_td, &curr_lookup)
        else {
            continue;
        };
        enqueue_runtime_type(ctx, &mut queue, &base_rt);
    }

    None
}

fn push_optional_runtime_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    runtime_type: Option<RuntimeType>,
) -> StepResult {
    if let Some(runtime_type) = runtime_type {
        let rt_obj = crate::common::get_runtime_type(ctx, runtime_type);
        ctx.push_obj(rt_obj);
    } else {
        ctx.push(StackValue::null());
    }
    StepResult::Continue
}

/// Preflight type wrappers returned by type-query intrinsics without committing their receiver
/// or auxiliary arguments. Enumeration metadata remains owned by this instruction until every
/// dependency is published, so retries never rebuild a partially committed result.
#[cfg(feature = "multithreading")]
pub(crate) fn preflight_runtime_type_query<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: &MethodDescription,
) -> Option<StepResult> {
    use dotnet_vm_ops::effects::CanonicalKey;

    let name = method.method().name.as_ref();
    let count = method.signature().parameters.len();
    if !matches!(
        name,
        "GetBaseType"
            | "get_BaseType"
            | "GetGenericTypeDefinition"
            | "get_GenericTypeDefinition"
            | "GetGenericArguments"
            | "get_GenericArguments"
            | "GetInterfaces"
            | "GetInterface"
            | "GetElementType"
            | "GetEnumUnderlyingType"
    ) {
        return None;
    }
    let StackValue::ObjectRef(receiver) = ctx.peek_stack_at(count) else {
        return None;
    };
    let Ok(target) = crate::common::resolve_runtime_type(ctx, receiver) else {
        return None;
    };
    let mut outputs = Vec::new();
    match name {
        "GetBaseType" | "get_BaseType" => {
            let (td, lookup) = match &target {
                RuntimeType::Type(td) | RuntimeType::Generic(td, _) => (
                    td.clone(),
                    build_generic_lookup_from_runtime_type(ctx, &target),
                ),
                _ => {
                    let concrete = target.to_concrete(ctx.loader().as_ref());
                    let td = ctx.loader().find_concrete_type(concrete.clone()).ok()?;
                    (td, concrete.make_lookup())
                }
            };
            if let Some(base) = &td.definition().extends {
                let method_type = member_to_method_type(base);
                if let Some(base_type) = runtime_type_from_method_type(
                    ctx.loader().as_ref(),
                    td.resolution.clone(),
                    &method_type,
                    &lookup,
                ) {
                    outputs.push(base_type);
                }
            }
        }
        "GetGenericTypeDefinition" | "get_GenericTypeDefinition" => {
            if let RuntimeType::Generic(td, _) = target {
                let params = (0..td.definition().generic_parameters.len() as u16)
                    .map(|index| RuntimeType::TypeParameter {
                        owner: td.clone(),
                        index,
                    })
                    .collect();
                outputs.push(RuntimeType::Generic(td, params));
            }
        }
        "GetGenericArguments" | "get_GenericArguments" => {
            if let RuntimeType::Generic(_, args) = target {
                outputs.extend(args);
            }
        }
        "GetInterfaces" => {
            let _ = traverse_interfaces_and_base_types(ctx, target, |_ctx, interface| {
                outputs.push(interface.clone());
                InterfaceTraversalControl::Continue
            });
        }
        "GetInterface" => {
            if count != 2 {
                return None;
            }
            let StackValue::ObjectRef(name_object) = ctx.peek_stack_at(1) else {
                return None;
            };
            let name = string_from_heap_obj(name_object).ok()?;
            let ignore_case =
                matches!(ctx.peek_stack_at(0), StackValue::Int32(value) if value != 0);
            let found = traverse_interfaces_and_base_types(ctx, target, |_ctx, interface| {
                let interface_name = interface.get_name();
                let matched = if ignore_case {
                    interface_name.eq_ignore_ascii_case(&name)
                } else {
                    interface_name == name
                };
                if matched {
                    InterfaceTraversalControl::Stop
                } else {
                    InterfaceTraversalControl::QueueResolvedInterface
                }
            });
            outputs.extend(found);
        }
        "GetElementType" => outputs.extend(match target {
            RuntimeType::Vector(ty)
            | RuntimeType::Array(ty, _)
            | RuntimeType::Pointer(ty)
            | RuntimeType::ByRef(ty)
            | RuntimeType::ValuePointer(ty, _) => Some(*ty),
            _ => None,
        }),
        "GetEnumUnderlyingType" => {
            let (td, member) = match resolve_enum_td(ctx, &target) {
                Ok(value) => value,
                Err(_) => return None,
            };
            let method_type: MethodType = member.into();
            if let Some(underlying) = runtime_type_from_method_type(
                ctx.loader().as_ref(),
                td.resolution.clone(),
                &method_type,
                &ctx.reflection_empty_generics(),
            ) {
                outputs.push(underlying);
            }
        }
        _ => unreachable!(),
    }
    if matches!(
        name,
        "GetGenericArguments" | "get_GenericArguments" | "GetInterfaces"
    ) {
        ctx.reflection_push_canonical_array_on_miss(
            outputs.into_iter().map(CanonicalKey::Type).collect(),
            count + 1,
            WellKnown::Type,
        )
    } else {
        ctx.reflection_push_canonical_on_miss(CanonicalKey::Type(outputs.pop()?), count + 1)
    }
}

#[dotnet_intrinsic("static System.Type System.Type::GetTypeFromHandle(System.RuntimeTypeHandle)")]
pub fn intrinsic_get_from_handle<'gc, T: TypedStackOps<'gc> + MemoryOps<'gc> + LoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let handle = ctx.pop_value_type();
    let target = ctx
        .loader()
        .rth_value_field(&handle.instance_storage, handle.description)
        .expect("validated RuntimeTypeHandle support slot")
        .read();
    ctx.push_obj(target);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static System.IntPtr System.RuntimeTypeHandle::ToIntPtr(System.RuntimeTypeHandle)"
)]
pub fn intrinsic_type_handle_to_int_ptr<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let handle = ctx.pop_value_type();
    let target = ctx
        .loader()
        .rth_value_field(&handle.instance_storage, handle.description)
        .expect("validated RuntimeTypeHandle support slot")
        .read();
    if target.0.is_none() {
        ctx.push_isize(0);
    } else {
        let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target));
        let token = ctx
            .reflection_runtime_type_index_get_or_insert(target)
            .checked_add(1)
            .expect("runtime type handle token space exhausted");
        ctx.push_isize(token as isize);
    }
    StepResult::Continue
}

#[dotnet_intrinsic("System.Type System.Text.Json.Serialization.JsonConverter::get_Type()")]
#[dotnet_intrinsic("System.Type System.Text.Json.Serialization.JsonConverter<T>::get_Type()")]
pub fn intrinsic_json_converter_get_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    {
        use dotnet_vm_ops::effects::CanonicalKey;
        let target = (|| -> Option<RuntimeType> {
            if !method.parent.definition().generic_parameters.is_empty() {
                method
                    .own_type_arg(generics, 0)
                    .or_else(|_| method.own_type_arg(&method.parent_generics, 0))
                    .ok()
                    .and_then(|concrete| {
                        runtime_type_from_concrete(ctx.loader().as_ref(), concrete)
                    })
            } else if let StackValue::ObjectRef(receiver) = ctx.peek_stack_at(0) {
                let this_td = receiver
                    .try_as_object(|instance| instance.description.clone())
                    .ok()?;
                let this_rt = RuntimeType::Type(this_td.clone());
                let this_lookup = build_generic_lookup_from_runtime_type(ctx, &this_rt);
                let immediate = this_td
                    .definition()
                    .extends
                    .as_ref()
                    .and_then(|base_source| {
                        let base_method_type = member_to_method_type(base_source);
                        if let MethodType::Base(base_ty) = &base_method_type
                            && let BaseType::Type {
                                source: TypeSource::Generic { parameters, .. },
                                ..
                            } = &**base_ty
                            && let Some(first_parameter) = parameters.first()
                        {
                            runtime_type_from_method_type(
                                ctx.loader().as_ref(),
                                this_td.resolution.clone(),
                                first_parameter,
                                &this_lookup,
                            )
                        } else {
                            None
                        }
                    });
                immediate.or_else(|| {
                    let mut current_rt = this_rt;
                    while let RuntimeType::Type(td) | RuntimeType::Generic(td, _) = &current_rt {
                        if td.type_name() == "System.Text.Json.Serialization.JsonConverter`1" {
                            if let RuntimeType::Generic(_, args) = &current_rt {
                                return args.first().cloned();
                            }
                            break;
                        }
                        let Some(base_source) = &td.definition().extends else {
                            break;
                        };
                        let lookup = build_generic_lookup_from_runtime_type(ctx, &current_rt);
                        let method_type = member_to_method_type(base_source);
                        let Some(next_rt) = runtime_type_from_method_type(
                            ctx.loader().as_ref(),
                            td.resolution.clone(),
                            &method_type,
                            &lookup,
                        ) else {
                            break;
                        };
                        current_rt = next_rt;
                    }
                    None
                })
            } else {
                None
            }
        })();
        if let Some(target) = target
            && let Some(step) = ctx.reflection_push_canonical_on_miss(CanonicalKey::Type(target), 1)
        {
            return step;
        }
    }
    let this_obj = ctx.pop_obj();

    if !method.parent.definition().generic_parameters.is_empty() {
        let target_type = dotnet_vm_ops::vm_try!(
            method
                .own_type_arg(generics, 0)
                .or_else(|_| method.own_type_arg(&method.parent_generics, 0))
        );
        let runtime_type = runtime_type_from_concrete(ctx.loader().as_ref(), target_type);
        if let Some(runtime_type) = runtime_type {
            let runtime_type_obj = crate::common::get_runtime_type(ctx, runtime_type);
            ctx.push_obj(runtime_type_obj);
            return StepResult::Continue;
        }
    }

    // Fast path: for converter implementations, the immediate generic base carries T.
    let this_td =
        dotnet_vm_ops::vm_try!(this_obj.try_as_object(|instance| instance.description.clone()));
    let this_rt = RuntimeType::Type(this_td.clone());
    let this_lookup = build_generic_lookup_from_runtime_type(ctx, &this_rt);
    if let Some(base_source) = &this_td.definition().extends {
        let base_method_type = member_to_method_type(base_source);
        if let MethodType::Base(base_ty) = &base_method_type
            && let BaseType::Type {
                source: TypeSource::Generic { parameters, .. },
                ..
            } = &**base_ty
            && let Some(first_param) = parameters.first()
        {
            let runtime_type = runtime_type_from_method_type(
                ctx.loader().as_ref(),
                this_td.resolution.clone(),
                first_param,
                &this_lookup,
            );
            if let Some(runtime_type) = runtime_type {
                let runtime_type_obj = crate::common::get_runtime_type(ctx, runtime_type);
                ctx.push_obj(runtime_type_obj);
                return StepResult::Continue;
            }
        }
    }

    // Fallback: infer T by walking this instance's base chain until JsonConverter`1.
    let mut current_rt = this_rt;
    while let RuntimeType::Type(td) | RuntimeType::Generic(td, _) = &current_rt {
        let (current_td, current_lookup) = (
            td.clone(),
            build_generic_lookup_from_runtime_type(ctx, &current_rt),
        );

        if current_td.type_name() == "System.Text.Json.Serialization.JsonConverter`1" {
            if let RuntimeType::Generic(_, args) = &current_rt
                && let Some(arg) = args.first()
            {
                let runtime_type_obj = crate::common::get_runtime_type(ctx, arg.clone());
                ctx.push_obj(runtime_type_obj);
                return StepResult::Continue;
            }
            break;
        }

        let Some(base_source) = &current_td.definition().extends else {
            break;
        };
        let method_type = member_to_method_type(base_source);
        let Some(next_rt) = runtime_type_from_method_type(
            ctx.loader().as_ref(),
            current_td.resolution.clone(),
            &method_type,
            &current_lookup,
        ) else {
            break;
        };
        current_rt = next_rt;
    }
    ctx.push(StackValue::null());
    StepResult::Continue
}

#[dotnet_intrinsic("bool System.Type::get_IsValueType()")]
pub fn intrinsic_type_get_is_value_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, o));
    let target_ct = target.to_concrete(ctx.loader().as_ref());
    let target_desc = ctx
        .loader()
        .find_concrete_type(target_ct)
        .expect("Type must exist for get_IsValueType");
    let empty_lookup = ctx.reflection_empty_generics();
    let value = dotnet_vm_ops::vm_try!(
        ctx.reflection_is_value_type_with_lookup(target_desc, &empty_lookup)
    );
    ctx.push_i32(value as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("bool System.Type::get_IsGenericTypeDefinition()")]
pub fn intrinsic_type_get_is_generic_type_definition<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, o));
    let is_def = is_generic_type_definition(&target_type);
    ctx.push_i32(if is_def { 1 } else { 0 });
    StepResult::Continue
}

#[dotnet_intrinsic("bool System.Type::get_IsEnum()")]
#[dotnet_intrinsic("bool System.RuntimeType::get_IsEnum()")]
pub fn intrinsic_type_get_is_enum<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, o));
    let value = match target {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => td.is_enum().is_some(),
        _ => false,
    };
    ctx.push_i32(value as i32);
    StepResult::Continue
}

fn resolve_enum_td<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    target: &RuntimeType,
) -> Result<(TypeDescription, MemberType), StepResult> {
    let td = match target {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => td.clone(),
        _ => {
            return Err(ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "Type provided must be an Enum.",
            ));
        }
    };
    let Some(member) = td.is_enum().cloned() else {
        return Err(ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "Type provided must be an Enum.",
        ));
    };
    Ok((td, member))
}

#[dotnet_intrinsic("System.Type System.Type::GetEnumUnderlyingType()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::GetEnumUnderlyingType()")]
pub fn intrinsic_type_get_enum_underlying_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, o));
    let (td, member) = match resolve_enum_td(ctx, &target) {
        Ok(enum_info) => enum_info,
        Err(result) => return result,
    };
    // The enum's underlying type (e.g. `Int32`) is a non-generic primitive, so an
    // empty generic lookup is sufficient to resolve it.
    let method_type: MethodType = member.into();
    let lookup = ctx.reflection_empty_generics();
    let Some(underlying_rt) = runtime_type_from_method_type(
        ctx.loader().as_ref(),
        td.resolution.clone(),
        &method_type,
        &lookup,
    ) else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "Type provided must be an Enum.",
        );
    };
    let rt_obj = crate::common::get_runtime_type(ctx, underlying_rt);
    ctx.push_obj(rt_obj);
    StepResult::Continue
}

#[dotnet_intrinsic("System.Array System.Type::GetEnumValuesAsUnderlyingType()")]
#[dotnet_intrinsic("System.Array System.RuntimeType::GetEnumValuesAsUnderlyingType()")]
pub fn intrinsic_type_get_enum_values_as_underlying_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, o));
    let (td, member) = match resolve_enum_td(ctx, &target) {
        Ok(enum_info) => enum_info,
        Err(result) => return result,
    };

    let method_type: MethodType = member.into();
    let lookup = ctx.reflection_empty_generics();
    let underlying = dotnet_vm_ops::vm_try!(lookup.make_concrete(
        td.resolution.clone(),
        method_type,
        ctx.loader().as_ref(),
    ));
    let values = td
        .definition()
        .fields
        .iter()
        .filter(|field| field.literal && field.static_member)
        .filter_map(|field| field.default.as_ref())
        .filter_map(crate::common::constant_to_stack_value)
        .collect::<Vec<_>>();

    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let mut vector = dotnet_vm_ops::vm_try!(ctx.new_vector(underlying.clone(), values.len()));
    let element_size = vector.layout.element_layout.size().as_usize();
    for (index, value) in values.into_iter().enumerate() {
        let cts_value = dotnet_vm_ops::vm_try!(ctx.new_cts_value(&underlying, value));
        let start = element_size * index;
        let end = start + element_size;
        cts_value.write(&mut vector.get_mut()[start..end]);
    }

    let obj = ObjectRef::new(gc, HeapStorage::Vec(Box::new(vector)));
    ctx.register_new_object(&obj);
    ctx.push_obj(obj);
    StepResult::Continue
}

#[dotnet_intrinsic("bool System.Type::get_IsInterface()")]
pub fn intrinsic_type_get_is_interface<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, o));
    let value = match target {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => {
            matches!(td.definition().flags.kind, Kind::Interface)
        }
        _ => false,
    };
    ctx.push_i32(value as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("bool System.Type::get_IsPrimitive()")]
pub fn intrinsic_type_get_is_primitive<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    handle_is_primitive_impl(ctx, generics)
}

#[dotnet_intrinsic("bool System.Type::get_IsByRefLike()")]
#[dotnet_intrinsic("bool System.RuntimeType::get_IsByRefLike()")]
pub fn intrinsic_type_get_is_by_ref_like<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, o));
    let value = match target {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => {
            crate::invoke_args::is_byref_like(ctx, &td)
        }
        RuntimeType::TypedReference => true,
        _ => false,
    };
    ctx.push_i32(value as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("static bool System.Type::op_Equality(System.Type, System.Type)")]
pub fn intrinsic_type_op_equality<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o2 = ctx.pop_obj();
    let o1 = ctx.pop_obj();
    ctx.push_i32((o1 == o2) as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("static bool System.Type::op_Inequality(System.Type, System.Type)")]
pub fn intrinsic_type_op_inequality<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let o2 = ctx.pop_obj();
    let o1 = ctx.pop_obj();
    ctx.push_i32((o1 != o2) as i32);
    StepResult::Continue
}

#[dotnet_intrinsic("static System.RuntimeTypeHandle System.Type::GetTypeHandle(object)")]
pub fn intrinsic_type_get_type_handle<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    if obj.0.is_none() {
        return ctx.throw_by_name_with_message(
            "System.ArgumentNullException",
            "Value cannot be null. (Parameter 'o')",
        );
    }
    let target = ctx.reflection_heap_object_type(obj);
    let type_object = crate::common::get_runtime_type(ctx, target);

    let rth = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeTypeHandle));
    let instance = dotnet_vm_ops::vm_try!(ctx.new_object(rth.clone()));
    ctx.loader()
        .rth_value_field(&instance.instance_storage, rth)
        .expect("validated RuntimeTypeHandle support slot")
        .write(type_object);

    ctx.push_value_type(instance);
    StepResult::Continue
}

#[dotnet_intrinsic("void System.RuntimeTypeHandle::.ctor(IntPtr)")]
pub fn intrinsic_runtime_type_handle_from_int_ptr<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_isize();
    let handle_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeTypeHandle));
    let pointer = match ctx.pop() {
        StackValue::ManagedPtr(pointer) => pointer,
        value => {
            let message = format!("Invalid RuntimeTypeHandle receiver on stack: {value:?}.");
            return ctx.throw_by_name_with_message("System.InvalidCastException", &message);
        }
    };
    let type_object = if value == 0 {
        ObjectRef(None)
    } else {
        let Some(index) = usize::try_from(value)
            .ok()
            .and_then(|value| value.checked_sub(1))
        else {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The RuntimeTypeHandle value is not valid in this runtime.",
            );
        };
        let Some(target) = ctx.reflection_runtime_type_try_by_index(index) else {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The RuntimeTypeHandle value is not valid in this runtime.",
            );
        };
        crate::common::get_runtime_type(ctx, target)
    };

    let handle = dotnet_vm_ops::vm_try!(ctx.new_object(handle_type.clone()));
    ctx.loader()
        .rth_value_field(&handle.instance_storage, handle_type.clone())
        .expect("validated RuntimeTypeHandle support slot")
        .write(type_object);
    let layout =
        dotnet_vm_ops::vm_try!(ctx.reflection_type_layout(ConcreteType::from(handle_type)));
    // SAFETY: F2.DescriptorMatchesEcmaLayout; F10.RawMemoryAccessValid — `pointer` is the
    // by-reference `this` argument for RuntimeTypeHandle::.ctor, and the complete value is written
    // with the resolved layout of that exact support type.
    unsafe {
        dotnet_vm_ops::vm_try!(ctx.write_unaligned(
            pointer.origin().clone(),
            dotnet_vm_ops::vm_try!(pointer.byte_offset()),
            StackValue::ValueType(handle),
            &layout,
        ));
    }
    StepResult::Continue
}

pub fn handle_get_qualified_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    match target.assembly_qualified_name(ctx.loader().as_ref()) {
        Some(name) => ctx.push_string(name.into()),
        None => ctx.push(StackValue::null()),
    }
    StepResult::Continue
}

pub fn handle_get_guid<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    use dotnetdll::prelude::{AlwaysFailsResolver, FixedArg};

    let obj = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let td = match target {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => td,
        RuntimeType::Array(..)
        | RuntimeType::Vector(_)
        | RuntimeType::Pointer(_)
        | RuntimeType::ByRef(_)
        | RuntimeType::ValuePointer(..)
        | RuntimeType::FunctionPointer(_)
        | RuntimeType::TypeParameter { .. }
        | RuntimeType::MethodParameter { .. } => return push_guid_bytes(ctx, [0; 16]),
        primitive => dotnet_vm_ops::vm_try!(
            ctx.loader()
                .find_concrete_type(primitive.to_concrete(ctx.loader().as_ref()))
        ),
    };

    let attributes = td
        .resolution
        .definition()
        .type_attributes(td.index)
        .unwrap_or_default();
    let mut guid = None;
    for attribute in &attributes {
        let Ok(ctor) = ctx
            .loader()
            .locate_attribute(td.resolution.clone(), attribute)
        else {
            continue;
        };
        if ctor.parent.type_name() != "System.Runtime.InteropServices.GuidAttribute" {
            continue;
        }
        let Ok(data) =
            attribute.instantiation_data(&AlwaysFailsResolver, td.resolution.definition())
        else {
            continue;
        };
        if let Some(FixedArg::String(Some(value))) = data.constructor_args.first() {
            guid = Some(value.to_string());
            break;
        }
    }

    let explicit = if let Some(guid) = guid {
        let Some(bytes) = parse_guid_bytes(&guid) else {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "The GuidAttribute value is invalid.",
            );
        };
        (bytes != [0; 16]).then_some(bytes)
    } else {
        None
    };
    let bytes = if let Some(bytes) = explicit {
        bytes
    } else {
        let Some(bytes) = generated_type_guid(&td, ctx.loader().as_ref()) else {
            return ctx.throw_by_name_with_message(
                "System.NotSupportedException",
                "A GUID could not be generated for this runtime type.",
            );
        };
        bytes
    };

    push_guid_bytes(ctx, bytes)
}

fn push_guid_bytes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    bytes: [u8; 16],
) -> StepResult {
    let byte_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Byte));
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let mut vector =
        dotnet_vm_ops::vm_try!(ctx.new_vector(ConcreteType::from(byte_type), bytes.len()));
    vector.get_mut().copy_from_slice(&bytes);
    ctx.push_obj(ctx.alloc_vec_ref(gc, vector));
    StepResult::Continue
}

fn parse_guid_bytes(value: &str) -> Option<[u8; 16]> {
    let mut hex = value.bytes().filter(|byte| *byte != b'-');
    let mut canonical = [0u8; 16];
    for byte in &mut canonical {
        let high = char::from(hex.next()?).to_digit(16)? as u8;
        let low = char::from(hex.next()?).to_digit(16)? as u8;
        *byte = (high << 4) | low;
    }
    if hex.next().is_some() {
        return None;
    }
    Some(guid_bytes_for_array(canonical))
}

fn generated_type_guid(
    td: &TypeDescription,
    loader: &dotnet_assemblies::AssemblyLoader,
) -> Option<[u8; 16]> {
    let name = RuntimeType::Type(td.clone()).full_name(loader)?;
    let mut stringized = name
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    if matches!(td.definition().flags.kind, Kind::Interface) {
        super::interface_guid::append_members(&mut stringized, td, loader)?;
    } else {
        let assembly = td.resolution.definition().assembly.as_ref()?;
        let assembly_name = assembly
            .name
            .chars()
            .flat_map(char::to_lowercase)
            .map(|character| match character {
                '.' | ' ' => '_',
                character => character,
            })
            .collect::<String>();
        for character in assembly_name.encode_utf16() {
            stringized.extend_from_slice(&character.to_le_bytes());
        }
        stringized.extend_from_slice(b"TypeLib");

        // CoreCLR preserves this historical version layout when generating a type-library identity.
        let version = assembly.version;
        for part in [
            version.major,
            version.major,
            version.build,
            version.revision,
        ] {
            stringized.extend_from_slice(&part.to_le_bytes());
        }
        if version.minor != 0 {
            stringized.extend_from_slice(&version.minor.to_le_bytes());
        }
        if let Some(public_key) = &assembly.public_key {
            stringized.extend_from_slice(public_key);
        }
    }
    if stringized.len() % 2 != 0 {
        stringized.push(0);
    }

    let namespace = [
        0x69, 0xf9, 0xcb, 0xc9, 0xda, 0x05, 0x11, 0xd1, 0x94, 0x08, 0x00, 0x00, 0xf8, 0x08, 0x34,
        0x60,
    ];
    let mut hash_input = Vec::with_capacity(namespace.len() + stringized.len());
    hash_input.extend_from_slice(&namespace);
    hash_input.extend_from_slice(&stringized);
    let mut guid = md5_digest(&hash_input);
    guid[6] = (guid[6] & 0x0f) | 0x30;
    guid[8] = (guid[8] & 0x3f) | 0x80;
    Some(guid_bytes_for_array(guid))
}

fn guid_bytes_for_array(mut guid: [u8; 16]) -> [u8; 16] {
    guid[..4].reverse();
    guid[4..6].reverse();
    guid[6..8].reverse();
    guid
}

fn md5_digest(input: &[u8]) -> [u8; 16] {
    const SHIFT: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_length = (input.len() as u64).wrapping_mul(8);
    let mut padded = input.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_length.to_le_bytes());

    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in padded.chunks_exact(64) {
        let mut words = [0u32; 16];
        for (word, bytes) in words.iter_mut().zip(chunk.chunks_exact(4)) {
            *word = u32::from_le_bytes(bytes.try_into().expect("four-byte MD5 word"));
        }
        let [mut a, mut b, mut c, mut d] = state;
        for index in 0..64 {
            let (round, word_index) = match index {
                0..=15 => ((b & c) | (!b & d), index),
                16..=31 => ((d & b) | (!d & c), (5 * index + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * index + 5) % 16),
                _ => (c ^ (b | !d), (7 * index) % 16),
            };
            let sum = a
                .wrapping_add(round)
                .wrapping_add(K[index])
                .wrapping_add(words[word_index]);
            let rotated = sum.rotate_left(SHIFT[index]);
            (a, b, c, d) = (d, b.wrapping_add(rotated), b, c);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    for (bytes, value) in digest.chunks_exact_mut(4).zip(state) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
    digest
}

pub fn handle_is_com_object_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let _obj = ctx.pop_obj();
    ctx.push_i32(0);
    StepResult::Continue
}

pub fn handle_get_full_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    match target.full_name(ctx.loader().as_ref()) {
        Some(name) => ctx.push_string(name.into()),
        None => ctx.push(StackValue::null()),
    }
    StepResult::Continue
}

pub fn handle_type_to_string<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let name = target.display_name(ctx.loader().as_ref());
    ctx.push_string(name.into());
    StepResult::Continue
}

pub fn handle_get_namespace<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    match target_type {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => {
            match td.definition().namespace.as_ref() {
                None => ctx.push(StackValue::null()),
                Some(n) => ctx.push_string(n.clone().into()),
            }
        }
        _ => ctx.push_string("System".into()),
    }
    StepResult::Continue
}

pub fn handle_is_primitive_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let is_primitive = matches!(
        rt,
        RuntimeType::Boolean
            | RuntimeType::Char
            | RuntimeType::Int8
            | RuntimeType::UInt8
            | RuntimeType::Int16
            | RuntimeType::UInt16
            | RuntimeType::Int32
            | RuntimeType::UInt32
            | RuntimeType::Int64
            | RuntimeType::UInt64
            | RuntimeType::Float32
            | RuntimeType::Float64
            | RuntimeType::IntPtr
            | RuntimeType::UIntPtr
    );
    ctx.push_i32(if is_primitive { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_is_array_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let is_array = matches!(rt, RuntimeType::Vector(_) | RuntimeType::Array(_, _));
    ctx.push_i32(if is_array { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_is_by_ref_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let is_by_ref = matches!(rt, RuntimeType::ByRef(_));
    ctx.push_i32(if is_by_ref { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_is_pointer_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let is_pointer = matches!(
        rt,
        RuntimeType::Pointer(_) | RuntimeType::ValuePointer(_, _)
    );
    ctx.push_i32(if is_pointer { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_has_element_type_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let has_element_type = matches!(
        rt,
        RuntimeType::Vector(_)
            | RuntimeType::Array(_, _)
            | RuntimeType::ByRef(_)
            | RuntimeType::Pointer(_)
            | RuntimeType::ValuePointer(_, _)
    );
    ctx.push_i32(if has_element_type { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_get_interfaces<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));

    let mut interfaces = vec![];
    let _ = traverse_interfaces_and_base_types(ctx, rt, |ctx, resolved_interface| {
        interfaces.push(crate::common::get_runtime_type(
            ctx,
            resolved_interface.clone(),
        ));
        InterfaceTraversalControl::Continue
    });

    let type_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Type));
    populate_reflection_array(ctx, interfaces, type_type.into())
}

pub fn handle_get_interface<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let ignore_case = ctx.pop_i32() != 0;
    let name_obj = ctx.pop_obj();
    let obj = ctx.pop_obj();

    let name = dotnet_vm_ops::vm_try!(string_from_heap_obj(name_obj));

    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let found = traverse_interfaces_and_base_types(ctx, rt, |_ctx, resolved_interface| {
        let itf_name = resolved_interface.get_name();
        let matches = if ignore_case {
            itf_name.eq_ignore_ascii_case(&name)
        } else {
            itf_name == name
        };

        if matches {
            InterfaceTraversalControl::Stop
        } else {
            InterfaceTraversalControl::QueueResolvedInterface
        }
    });

    push_optional_runtime_type(ctx, found)
}

pub fn handle_get_element_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let element_type = match rt {
        RuntimeType::Vector(t)
        | RuntimeType::Array(t, _)
        | RuntimeType::Pointer(t)
        | RuntimeType::ByRef(t)
        | RuntimeType::ValuePointer(t, _) => Some(*t),
        _ => None,
    };
    push_optional_runtime_type(ctx, element_type)
}

pub fn handle_get_attribute_flags_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));

    let target_type = match rt {
        RuntimeType::Type(_) | RuntimeType::Generic(_, _) => rt,
        _ => {
            let ct = rt.to_concrete(ctx.loader().as_ref());
            match ctx.loader().find_concrete_type(ct) {
                Ok(td) => RuntimeType::Type(td),
                Err(_) => {
                    ctx.push_i32(0);
                    return StepResult::Continue;
                }
            }
        }
    };

    let mut attrs = 0u32;
    if let RuntimeType::Type(td) | RuntimeType::Generic(td, _) = target_type {
        let flags = td.definition().flags;

        attrs |= match flags.accessibility {
            TypeAccessibility::NotPublic => 0,
            TypeAccessibility::Public => 1,
            TypeAccessibility::Nested(acc) => match acc {
                dotnetdll::prelude::Accessibility::Public => 2,
                dotnetdll::prelude::Accessibility::Private => 3,
                dotnetdll::prelude::Accessibility::Family => 4,
                dotnetdll::prelude::Accessibility::Assembly => 5,
                dotnetdll::prelude::Accessibility::FamilyANDAssembly => 6,
                dotnetdll::prelude::Accessibility::FamilyORAssembly => 7,
            },
        };

        attrs |= match flags.layout {
            dotnetdll::prelude::Layout::Automatic => 0x00,
            dotnetdll::prelude::Layout::Sequential(_) => 0x08,
            dotnetdll::prelude::Layout::Explicit(_) => 0x10,
        };

        attrs |= match flags.kind {
            Kind::Class => 0x00,
            Kind::Interface => 0x20,
        };

        if flags.abstract_type {
            attrs |= 0x80;
        }
        if flags.sealed {
            attrs |= 0x100;
        }
        if flags.special_name {
            attrs |= 0x400;
        }
        if flags.imported {
            attrs |= 0x1000;
        }
        if flags.serializable {
            attrs |= 0x2000;
        }

        attrs |= match flags.string_formatting {
            dotnetdll::prelude::StringFormatting::ANSI => 0x00000,
            dotnetdll::prelude::StringFormatting::Unicode => 0x10000,
            dotnetdll::prelude::StringFormatting::Automatic => 0x20000,
            dotnetdll::prelude::StringFormatting::Custom(_) => 0x30000,
        };

        if td.definition().security.is_some() {
            attrs |= 0x40000;
        }
        if flags.before_field_init {
            attrs |= 0x100000;
        }
        if flags.runtime_special_name {
            attrs |= 0x800;
        }
    }

    ctx.push_i32(attrs as i32);
    StepResult::Continue
}

pub fn handle_get_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    ctx.push_string(target_type.get_name().into());
    StepResult::Continue
}

pub fn handle_get_base_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));

    let (td, lookup) = match &target_type {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => (
            td.clone(),
            build_generic_lookup_from_runtime_type(ctx, &target_type),
        ),
        _ => {
            let concrete = target_type.to_concrete(ctx.loader().as_ref());
            let td = match ctx.loader().find_concrete_type(concrete.clone()) {
                Ok(td) => td,
                Err(_) => {
                    ctx.push(StackValue::null());
                    return StepResult::Continue;
                }
            };
            (td, concrete.make_lookup())
        }
    };

    if let Some(base) = &td.definition().extends {
        let method_type = member_to_method_type(base);
        let Some(base_rt) = runtime_type_from_method_type(
            ctx.loader().as_ref(),
            td.resolution.clone(),
            &method_type,
            &lookup,
        ) else {
            ctx.push(StackValue::null());
            return StepResult::Continue;
        };
        let rt_obj = crate::common::get_runtime_type(ctx, base_rt);
        ctx.push_obj(rt_obj);
    } else {
        ctx.push(StackValue::null());
    }

    StepResult::Continue
}

pub fn handle_get_is_generic_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let is_generic = matches!(target_type, RuntimeType::Generic(_, _));
    ctx.push_i32(if is_generic { 1 } else { 0 });
    StepResult::Continue
}

/// `Type.IsGenericParameter`: true for a type or method generic parameter, such as the `T` that
/// `typeof(List<>).GetGenericArguments()` returns.
pub fn handle_get_is_generic_parameter<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let is_parameter = matches!(
        target_type,
        RuntimeType::TypeParameter { .. } | RuntimeType::MethodParameter { .. }
    );
    ctx.push_i32(if is_parameter { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_get_is_generic_type_definition<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    // A generic type definition is a Generic with all open (TypeParameter) type args.
    // Non-generic types are never generic type definitions.
    let is_def = is_generic_type_definition(&target_type);
    ctx.push_i32(if is_def { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_get_is_constructed_generic_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    // BCL semantics: IsConstructedGenericType == IsGenericType && !IsGenericTypeDefinition.
    // A generic type definition (e.g. `List<>`) is modelled here as a `Generic` whose
    // arguments are all open `TypeParameter`s (see `handle_get_generic_type_definition`),
    // whereas a constructed type (`List<int>`) has at least one concrete argument.
    let is_constructed = match target_type {
        RuntimeType::Generic(_, ref args) => !args
            .iter()
            .all(|a| matches!(a, RuntimeType::TypeParameter { .. })),
        _ => false,
    };
    ctx.push_i32(if is_constructed { 1 } else { 0 });
    StepResult::Continue
}

pub fn handle_get_generic_type_definition<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    match target_type {
        RuntimeType::Generic(td, _) => {
            let n_params = td.definition().generic_parameters.len();
            let params = (0..n_params as u16)
                .map(|index| RuntimeType::TypeParameter {
                    owner: td.clone(),
                    index,
                })
                .collect();
            let def_rt = RuntimeType::Generic(td, params);
            let rt_obj = crate::common::get_runtime_type(ctx, def_rt);
            ctx.push_obj(rt_obj);
            StepResult::Continue
        }
        _ => ctx.throw_by_name_with_message(
            "System.InvalidOperationException",
            "This operation is only valid on generic types.",
        ),
    }
}

pub fn handle_get_generic_arguments<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    // Wrapper lookups can publish a canonical object even before the array is visible.
    // Honor GC pressure only before consuming the receiver or materializing any wrapper.
    if ctx.check_gc_safe_point() {
        return StepResult::Yield;
    }
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let args = match target_type {
        RuntimeType::Generic(_, args) => args,
        _ => vec![],
    };

    let type_type_td = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Type));
    let type_type = ConcreteType::from(type_type_td);
    let mut vector = dotnet_vm_ops::vm_try!(ctx.new_vector(type_type, args.len()));
    for (arg, chunk) in args
        .into_iter()
        .zip(vector.get_mut().chunks_exact_mut(ObjectRef::SIZE))
    {
        let arg_obj = crate::common::get_runtime_type(ctx, arg);
        arg_obj.write(chunk);
    }
    let obj = ObjectRef::new(gc, HeapStorage::Vec(Box::new(vector)));
    ctx.register_new_object(&obj);
    ctx.push_obj(obj);
    StepResult::Continue
}

/// `Type.GetNullableUnderlyingType`, added in .NET 11 and called by `Nullable.GetUnderlyingType`.
/// The base method throws for types that do not override it, and CoreLib's `RuntimeType` override
/// reads the CLR method table, so both are answered here for the VM's runtime types.
pub fn handle_get_nullable_underlying_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let Ok(target_type) = crate::common::resolve_runtime_type(ctx, obj) else {
        return ctx.throw_by_name_with_message(
            "System.NotSupportedException",
            "Derived classes must provide an implementation.",
        );
    };
    match target_type {
        RuntimeType::Generic(td, mut args) if crate::invoke_args::is_nullable(&td) => {
            let underlying = crate::common::get_runtime_type(ctx, args.swap_remove(0));
            ctx.push_obj(underlying);
        }
        _ => ctx.push(StackValue::null()),
    }
    StepResult::Continue
}

pub fn handle_get_type_handle<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let rth = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeTypeHandle));
    let instance = dotnet_vm_ops::vm_try!(ctx.new_object(rth.clone()));
    ctx.loader()
        .rth_value_field(&instance.instance_storage, rth)
        .expect("validated RuntimeTypeHandle support slot")
        .write(obj);

    ctx.push(StackValue::ValueType(instance));
    StepResult::Continue
}
