use crate::{ReflectionIntrinsicHost, common};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    WellKnown,
    error::{ExecutionError, VmError},
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    resolution::{AttributeOwner, ResolutionS},
    runtime::RuntimeType,
};
#[cfg(feature = "multithreading")]
use dotnet_value::StackValue;
use dotnet_value::object::ObjectRef;
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::SupportSlotOps;
use dotnetdll::prelude::{Attribute, MethodMemberIndex};

fn metadata_error(error: impl std::fmt::Display) -> VmError {
    ExecutionError::InternalError(format!("custom attribute metadata: {error}").into()).into()
}

#[cold]
fn owner_metadata<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    receiver: ObjectRef<'gc>,
    is_return: bool,
) -> Result<Option<(ResolutionS, AttributeOwner, Vec<Attribute<'static>>)>, VmError> {
    let desc = ctx.get_heap_description(receiver)?;
    let name = desc.type_name();
    let owner_name = ctx.loader().canonical_type_name(&name);
    let result = match owner_name {
        "System.RuntimeType" => {
            let target = common::resolve_runtime_type(ctx, receiver)?;
            let td = match target {
                RuntimeType::TypeParameter { owner, index } => {
                    let res = owner.resolution;
                    let attrs = res
                        .type_generic_attributes(owner.index, usize::from(index))
                        .map_err(metadata_error)?;
                    return Ok(Some((
                        res,
                        AttributeOwner::TypeGeneric(owner.index, usize::from(index)),
                        attrs,
                    )));
                }
                RuntimeType::MethodParameter { owner, index } => {
                    let res = owner.resolution();
                    let attrs = res
                        .method_generic_attributes(owner.method_index(), usize::from(index))
                        .map_err(metadata_error)?;
                    return Ok(Some((
                        res,
                        AttributeOwner::MethodGeneric(
                            owner.parent.index,
                            owner.method_member_index,
                            usize::from(index),
                        ),
                        attrs,
                    )));
                }
                RuntimeType::Type(td) | RuntimeType::Generic(td, _) => td,
                RuntimeType::Vector(_)
                | RuntimeType::Array(..)
                | RuntimeType::Pointer(_)
                | RuntimeType::ByRef(_)
                | RuntimeType::ValuePointer(..)
                | RuntimeType::FunctionPointer(_) => return Ok(None),
                primitive => ctx
                    .loader()
                    .find_concrete_type(primitive.to_concrete(ctx.loader().as_ref()))?,
            };
            let res = td.resolution;
            let attrs = res
                .definition()
                .type_attributes(td.index)
                .map_err(metadata_error)?;
            (res, AttributeOwner::Type(td.index), attrs)
        }
        "DotnetRs.MethodInfo" | "DotnetRs.ConstructorInfo" => {
            let (method, _) = common::resolve_runtime_method(ctx, receiver)?;
            let res = method.resolution();
            let owner = if is_return {
                AttributeOwner::Parameter(method.parent.index, method.method_member_index, None)
            } else {
                AttributeOwner::Method(method.parent.index, method.method_member_index)
            };
            let attrs = if is_return {
                res.parameter_attributes(method.method_index(), None)
            } else {
                res.definition().method_attributes(method.method_index())
            }
            .map_err(metadata_error)?;
            (res, owner, attrs)
        }
        "DotnetRs.ParameterInfo" => {
            let (method, _, position) =
                crate::parameters::resolve_runtime_parameter(ctx, receiver)?;
            let res = method.resolution();
            let attrs = res
                .parameter_attributes(method.method_index(), Some(position))
                .map_err(metadata_error)?;
            (
                res,
                AttributeOwner::Parameter(
                    method.parent.index,
                    method.method_member_index,
                    Some(position),
                ),
                attrs,
            )
        }
        "DotnetRs.FieldInfo" => {
            let (field, _) = common::resolve_runtime_field(ctx, receiver)?;
            let res = field.resolution();
            let index = res
                .definition()
                .field_index(field.parent.index, field.index)
                .ok_or_else(|| metadata_error("invalid field index"))?;
            let attrs = res
                .definition()
                .field_attributes(index)
                .map_err(metadata_error)?;
            (
                res,
                AttributeOwner::Field(field.parent.index, field.index),
                attrs,
            )
        }
        "DotnetRs.PropertyInfo" | "DotnetRs.EventInfo" => {
            let accessor = receiver.try_as_object(|instance| {
                let storage = &instance.instance_storage;
                if owner_name == "DotnetRs.EventInfo" {
                    let field = ctx
                        .loader()
                        .event_info_add_field(storage, desc)
                        .expect("event add slot");
                    // SAFETY: F1.GcHandleRooted — The live event wrapper traces its add accessor in this slot.
                    unsafe { field.read_reference() }
                } else {
                    let field = ctx
                        .loader()
                        .property_info_getter_field(storage, desc)
                        .expect("property getter slot");
                    // SAFETY: F1.GcHandleRooted — The live property wrapper retains its getter through this slot.
                    let getter = unsafe { field.read_reference() };
                    if getter.0.is_some() {
                        getter
                    } else {
                        let field = ctx
                            .loader()
                            .property_info_setter_field(storage, desc)
                            .expect("property setter slot");
                        // SAFETY: F1.GcHandleRooted — The live property wrapper retains its setter through this slot.
                        unsafe { field.read_reference() }
                    }
                }
            })?;
            let (method, _) = common::resolve_runtime_method(ctx, accessor)?;
            let res = method.resolution();
            let ty = method.parent.index;
            let (owner, attrs) = match method.method_member_index {
                MethodMemberIndex::PropertyGetter(index)
                | MethodMemberIndex::PropertySetter(index) => {
                    let id = res
                        .definition()
                        .property_index(ty, index)
                        .ok_or_else(|| metadata_error("invalid property index"))?;
                    (
                        AttributeOwner::Property(ty, index),
                        res.property_attributes(id).map_err(metadata_error)?,
                    )
                }
                MethodMemberIndex::EventAdd(index) => {
                    let id = res
                        .definition()
                        .event_index(ty, index)
                        .ok_or_else(|| metadata_error("invalid event index"))?;
                    (
                        AttributeOwner::Event(ty, index),
                        res.event_attributes(id).map_err(metadata_error)?,
                    )
                }
                _ => return Err(metadata_error("invalid accessor")),
            };
            (res, owner, attrs)
        }
        _ => {
            let Some(res) = ctx.reflection_runtime_assembly_resolution(receiver) else {
                return Ok(None);
            };
            let attrs = res
                .definition()
                .assembly_attributes()
                .map_err(metadata_error)?;
            (res, AttributeOwner::Assembly, attrs)
        }
    };
    Ok(Some(result))
}

#[dotnet_intrinsic(
    "static System.Reflection.CustomAttributeData[] DotnetRs.AttributeDataReader::Read(object, bool)"
)]
#[dotnet_intrinsic(
    "System.Collections.Generic.IList<System.Reflection.CustomAttributeData> System.Reflection.RuntimeAssembly::GetCustomAttributesData()"
)]
pub fn read_attribute_data<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let is_return = if method.signature().instance {
        false
    } else {
        ctx.pop_i32() != 0
    };
    let receiver = ctx.pop_obj();
    let data = dotnet_vm_ops::vm_try!(owner_metadata(ctx, receiver, is_return));
    let data_type = dotnet_vm_ops::vm_try!(
        ctx.loader()
            .corlib_wkt(WellKnown::ReflectionCustomAttributeData)
    );
    let mut items = Vec::new();
    if let Some((res, owner, attrs)) = data
        && !attrs.is_empty()
    {
        let blobs = match res.raw_attribute_blobs(owner) {
            Some(Ok(blobs)) => blobs,
            Some(Err(error)) => return StepResult::Error(metadata_error(error)),
            None => Vec::new(),
        };
        if attrs.len() != blobs.len() {
            return StepResult::Error(metadata_error("attribute and blob counts differ"));
        }
        let data_class = dotnet_vm_ops::vm_try!(
            ctx.loader()
                .corlib_wkt(WellKnown::SupportCustomAttributeData)
        );
        let byte_class = RuntimeType::UInt8.to_concrete(ctx.loader().as_ref());
        let module_index = match res.definition().type_definition_index(0) {
            Some(index) => index,
            None => return StepResult::Error(metadata_error("module type unavailable")),
        };
        let owner_index = ctx.reflection_runtime_type_index_get_or_insert(RuntimeType::Type(
            dotnet_types::TypeDescription::new(res, module_index),
        ));
        for (attribute, bytes) in attrs.iter().zip(blobs) {
            let lookup = GenericLookup::default();
            let constructor = dotnet_vm_ops::vm_try!(ctx.loader().locate_method(
                res,
                attribute.constructor,
                &lookup,
                None
            ));
            let lookup = constructor.parent_generics.clone();
            let index = ctx.reflection_runtime_method_index_get_or_insert(constructor, lookup);
            let mut vector =
                dotnet_vm_ops::vm_try!(ctx.new_vector(byte_class.clone(), bytes.len()));
            vector.get_mut().copy_from_slice(&bytes);
            let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
            let blob = ctx.alloc_vec_ref(gc, vector);
            let instance = dotnet_vm_ops::vm_try!(ctx.new_object(data_class));
            ctx.loader()
                .custom_attribute_data_constructor_index_field(
                    &instance.instance_storage,
                    data_class,
                )
                .expect("attribute constructor slot")
                .write(index);
            let field = ctx
                .loader()
                .custom_attribute_data_blob_field(&instance.instance_storage, data_class)
                .expect("attribute blob slot");
            // SAFETY: F1.GcHandleRooted — The blob vector was allocated in this mutation, and
            // the new attribute data object will trace it once published.
            unsafe { field.write_reference(blob) };
            ctx.loader()
                .custom_attribute_data_owner_index_field(&instance.instance_storage, data_class)
                .expect("attribute owner slot")
                .write(owner_index);
            items.push(ctx.alloc_obj_ref(gc, instance));
        }
    }
    crate::types::populate_reflection_array(ctx, items, ConcreteType::from(data_type))
}

#[dotnet_intrinsic(
    "System.Reflection.ConstructorInfo DotnetRs.RuntimeCustomAttributeData::GetRuntimeConstructor()"
)]
pub fn attribute_constructor<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let read = |ctx: &T, receiver: ObjectRef<'gc>| {
        receiver.try_as_object(|instance| {
            ctx.loader()
                .custom_attribute_data_constructor_index_field(
                    &instance.instance_storage,
                    instance.description,
                )
                .expect("attribute constructor slot")
                .read()
        })
    };
    #[cfg(feature = "multithreading")]
    if let StackValue::ObjectRef(receiver) = ctx.peek_stack_at(0)
        && let Ok(index) = read(ctx, receiver)
    {
        let (method, lookup) = ctx.reflection_runtime_method_by_index(index);
        if let Some(step) = ctx.reflection_push_canonical_on_miss(
            dotnet_vm_ops::effects::CanonicalKey::Method(method, lookup),
            1,
        ) {
            return step;
        }
    }
    let receiver = ctx.pop_obj();
    let index = dotnet_vm_ops::vm_try!(read(ctx, receiver));
    let (method, lookup) = ctx.reflection_runtime_method_by_index(index);
    let object = common::get_runtime_method_obj(ctx, method, lookup);
    ctx.push_obj(object);
    StepResult::Continue
}

#[cold]
fn attribute_named_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    owner: ObjectRef<'gc>,
    name: ObjectRef<'gc>,
) -> Result<RuntimeType, VmError> {
    let name = crate::types::string_from_heap_obj(name)?;
    let index = owner.try_as_object(|instance| {
        ctx.loader()
            .custom_attribute_data_owner_index_field(
                &instance.instance_storage,
                instance.description,
            )
            .expect("attribute owner slot")
            .read()
    })?;
    let resolution = ctx
        .reflection_runtime_type_by_index(index)
        .resolution(ctx.loader().as_ref());
    super::serialized_type::resolve(ctx.loader().as_ref(), resolution, &name)
        .map_err(metadata_error)
}

#[dotnet_intrinsic("System.Type DotnetRs.RuntimeCustomAttributeData::ResolveType(string)")]
pub fn attribute_resolve_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    if let (StackValue::ObjectRef(name), StackValue::ObjectRef(owner)) =
        (ctx.peek_stack_at(0), ctx.peek_stack_at(1))
        && let Ok(ty) = attribute_named_type(ctx, owner, name)
        && let Some(step) =
            ctx.reflection_push_canonical_on_miss(dotnet_vm_ops::effects::CanonicalKey::Type(ty), 2)
    {
        return step;
    }
    let name = ctx.pop_obj();
    let owner = ctx.pop_obj();
    let ty = dotnet_vm_ops::vm_try!(attribute_named_type(ctx, owner, name));
    let result = common::get_runtime_type(ctx, ty);
    ctx.push_obj(result);
    StepResult::Continue
}
