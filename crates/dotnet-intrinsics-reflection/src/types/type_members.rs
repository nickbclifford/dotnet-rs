use crate::{
    ReflectionIntrinsicHost,
    invoke_args::TypeFit,
    types::{
        build_generic_lookup_from_runtime_type, populate_reflection_array, string_from_heap_obj,
    },
};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    TypeDescription, WellKnown,
    error::VmError,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    resolution::ResolutionS,
    runtime::RuntimeType,
};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, ObjectRef},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::SupportSlotOps;
use dotnet_vm_ops::effects::{
    CanonicalKey, NativeInvocation, NativeOperandView, NativeResult, NativeSelection, VmEffects,
};
use dotnet_vm_ops::ops::{LoaderOps, MemoryOps, TypedStackOps};
use dotnetdll::prelude::{
    Accessibility, AlwaysFailsResolver, BaseType, FixedArg, IntegralParam, MemberAccessibility,
    MemberType, MethodMemberIndex, MethodReferenceParent, ParameterType, TypeSource, UserMethod,
};

#[dotnet_intrinsic(
    "System.Reflection.AssemblyName System.Reflection.RuntimeAssembly::GetName(bool)"
)]
pub fn intrinsic_runtime_assembly_get_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _copied_name = ctx.pop_i32();
    let runtime_assembly_obj = ctx.pop_obj();

    let Some(resolution) = ctx.reflection_runtime_assembly_resolution(runtime_assembly_obj) else {
        return ctx.throw_by_name_with_message(
            "System.InvalidOperationException",
            "RuntimeAssembly resolution is unavailable.",
        );
    };

    let assembly_name_value = resolution
        .definition()
        .assembly
        .as_ref()
        .map(|assembly| assembly.name.to_string())
        .unwrap_or_default();

    let assembly_name_type =
        dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::ReflectionAssemblyName));
    let assembly_name_instance = dotnet_vm_ops::vm_try!(ctx.new_object(assembly_name_type));

    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let assembly_name_obj = ObjectRef::new(gc, HeapStorage::Obj(Box::new(assembly_name_instance)));
    ctx.register_new_object(&assembly_name_obj);

    let name_obj = ObjectRef::new(gc, HeapStorage::Str(assembly_name_value.into()));
    ctx.register_new_object(&name_obj);

    assembly_name_obj.as_object_mut(gc, |instance| {
        // `AssemblyName._name` is private BCL layout, so it is looked up by name at run time.
        let field = instance
            .instance_storage
            .field::<ObjectRef<'gc>>(assembly_name_type, "_name")
            .expect("AssemblyName._name field must exist");
        // SAFETY: F1.GcHandleRooted — the name string is live in this mutation and the
        // new assembly name's traced field retains it.
        unsafe { field.write_reference(name_obj) };
    });

    ctx.push_obj(assembly_name_obj);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "object[] System.Reflection.RuntimeAssembly::GetCustomAttributes(System.Type, bool)"
)]
#[dotnet_intrinsic("object[] System.Reflection.RuntimeAssembly::GetCustomAttributes(bool)")]
#[dotnet_intrinsic(
    "static System.Attribute[] System.Attribute::GetCustomAttributes(System.Reflection.Assembly, System.Type, bool)"
)]
pub fn intrinsic_assembly_get_custom_attributes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let (assembly_obj, attribute_filter, element_type) = match method.signature().parameters.len() {
        1 => {
            let _inherit = ctx.pop_i32();
            let assembly_obj = ctx.pop_obj();
            let object_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Object));
            (
                assembly_obj,
                None,
                RuntimeType::Type(object_type).to_concrete(ctx.loader().as_ref()),
            )
        }
        _ => {
            let _inherit = ctx.pop_i32();
            let attribute_type_obj = ctx.pop_obj();
            let assembly_obj = ctx.pop_obj();

            if attribute_type_obj.0.is_some() {
                let attribute_runtime_type = dotnet_vm_ops::vm_try!(
                    crate::common::resolve_runtime_type(ctx, attribute_type_obj)
                );
                let attribute_filter = match &attribute_runtime_type {
                    RuntimeType::Type(td) | RuntimeType::Generic(td, _) => Some(*td),
                    _ => None,
                };

                (
                    assembly_obj,
                    attribute_filter,
                    attribute_runtime_type.to_concrete(ctx.loader().as_ref()),
                )
            } else {
                let attribute_type =
                    dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Attribute));
                (
                    assembly_obj,
                    None,
                    RuntimeType::Type(attribute_type).to_concrete(ctx.loader().as_ref()),
                )
            }
        }
    };

    if method.parent.has_type_name("System.Attribute") && assembly_obj.0.is_some() {
        let assembly_base =
            dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::ReflectionAssembly));
        let assembly_base_concrete =
            RuntimeType::Type(assembly_base).to_concrete(ctx.loader().as_ref());
        let argument_type = dotnet_vm_ops::vm_try!(ctx.get_heap_description(assembly_obj));
        let argument_concrete = RuntimeType::Type(argument_type).to_concrete(ctx.loader().as_ref());

        if !dotnet_vm_ops::vm_try!(
            ctx.loader()
                .comparer()
                .is_assignable_to(&argument_concrete, &assembly_base_concrete)
        ) {
            return populate_reflection_array(ctx, Vec::new(), element_type);
        }
    }

    let Some(resolution) = ctx.reflection_runtime_assembly_resolution(assembly_obj) else {
        return ctx.throw_by_name_with_message(
            "System.InvalidOperationException",
            "RuntimeAssembly resolution is unavailable.",
        );
    };

    let attrs = dotnet_vm_ops::vm_try!(collect_assembly_custom_attributes(
        ctx,
        resolution,
        attribute_filter
    ));
    populate_reflection_array(ctx, attrs, element_type)
}

#[dotnet_intrinsic(
    "static System.Attribute[] System.Attribute::GetCustomAttributes(System.Reflection.MemberInfo, System.Type, bool)"
)]
pub fn intrinsic_attribute_get_custom_attributes<
    'gc,
    T: TypedStackOps<'gc> + MemoryOps<'gc> + LoaderOps,
>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let num_args =
        method.signature().parameters.len() + if method.signature().instance { 1 } else { 0 };
    for _ in 0..num_args {
        let _ = ctx.pop();
    }

    let attribute_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Attribute));
    let array = dotnet_vm_ops::vm_try!(ctx.new_vector(attribute_type.into(), 0));
    let obj = ObjectRef::new(gc, HeapStorage::Vec(Box::new(array)));
    ctx.register_new_object(&obj);
    ctx.push_obj(obj);

    StepResult::Continue
}

pub fn assembly_select<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    _method: &MethodDescription,
    _generics: &GenericLookup,
) -> NativeSelection {
    let StackValue::ObjectRef(receiver) = operands.peek_at(0) else {
        return NativeSelection::Fallback;
    };
    let Ok(target) = crate::common::resolve_runtime_type(ctx, receiver) else {
        return NativeSelection::Fallback;
    };
    let resolution = target.resolution(ctx.loader().as_ref());
    if ctx.reflection_cached_runtime_assembly(resolution).is_some()
        || !ctx.reflection_assembly_requires_homing()
    {
        return NativeSelection::Fallback;
    }
    NativeSelection::Async(NativeInvocation {
        start: 0,
        length: 0,
        parameter_count: 0,
    })
}

pub fn assembly_fallback<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    handle_get_assembly(ctx, generics)
}

#[dotnet_intrinsic("System.Reflection.Assembly System.RuntimeType::get_Assembly()", select = assembly_select, fallback = assembly_fallback)]
pub async fn assembly_async(mut fx: VmEffects) -> NativeResult {
    let (receiver, resolution) = {
        let mut vm = fx.vm().await?;
        let receiver = vm.pop_object()?;
        let resolution = vm.with(|region| region.reflection_assembly_target(&receiver))??;
        (receiver, resolution)
    };
    let result = fx
        .await_canonical(CanonicalKey::Assembly(resolution))
        .await?;
    fx.vm()
        .await?
        .push_value(dotnet_vm_ops::effects::NativeValue::Value(result))?;
    drop(receiver);
    Ok(())
}

/// Materialize an assembly wrapper without running guest code. The caller owns the target arena.
pub fn materialize_runtime_assembly<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    resolution: ResolutionS,
) -> Result<ObjectRef<'gc>, VmError> {
    if let Some(object) = ctx.reflection_cached_runtime_assembly(resolution) {
        return Ok(object);
    }
    let runtime_assembly_type = ctx
        .loader()
        .corlib_wkt(WellKnown::ReflectionRuntimeAssembly)?;
    let asm_handle = ctx.new_object(runtime_assembly_type)?;
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let assembly_obj = ObjectRef::new(gc, HeapStorage::Obj(Box::new(asm_handle)));
    ctx.register_new_object(&assembly_obj);
    Ok(ctx.reflection_cache_runtime_assembly(resolution, assembly_obj))
}

pub fn handle_get_assembly<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let resolution = target_type.resolution(ctx.loader().as_ref());
    let object = dotnet_vm_ops::vm_try!(materialize_runtime_assembly(ctx, resolution));
    ctx.push_obj(object);
    StepResult::Continue
}

fn resolve_attribute_declaring_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    owner: &TypeDescription,
    attribute: &dotnetdll::prelude::Attribute<'_>,
) -> Option<TypeDescription> {
    match attribute.constructor {
        UserMethod::Definition(method_index) => Some(TypeDescription::new(
            owner.resolution,
            method_index.parent_type(),
        )),
        UserMethod::Reference(method_ref_index) => {
            let method_ref = &owner.resolution.definition()[method_ref_index];
            match &method_ref.parent {
                MethodReferenceParent::Type(method_type) => {
                    let dotnetdll::prelude::MethodType::Base(base_type) = method_type else {
                        return None;
                    };

                    let BaseType::Type {
                        source: TypeSource::User(user_type),
                        ..
                    } = base_type.as_ref()
                    else {
                        return None;
                    };

                    ctx.loader().locate_type(owner.resolution, *user_type).ok()
                }
                _ => None,
            }
        }
    }
}

fn write_constructor_arg_to_field<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    instance: &dotnet_value::object::Object<'gc>,
    owner: &TypeDescription,
    field_name: &str,
    field_type: &MemberType,
    arg: &FixedArg<'_>,
) -> bool {
    match (field_type, arg) {
        (MemberType::Base(base), FixedArg::Boolean(value))
            if matches!(&**base, BaseType::Boolean) =>
        {
            if let Some(field) = instance.instance_storage.field::<u8>(*owner, field_name) {
                field.write(u8::from(*value));
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Char(value)) if matches!(&**base, BaseType::Char) => {
            if let Some(field) = instance.instance_storage.field::<u16>(*owner, field_name) {
                field.write(*value as u16);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Float32(value))
            if matches!(&**base, BaseType::Float32) =>
        {
            if let Some(field) = instance.instance_storage.field::<f32>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Float64(value))
            if matches!(&**base, BaseType::Float64) =>
        {
            if let Some(field) = instance.instance_storage.field::<f64>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::String(value))
            if matches!(&**base, BaseType::String) =>
        {
            if let Some(field) = instance
                .instance_storage
                .field::<ObjectRef<'gc>>(*owner, field_name)
            {
                let value = match value {
                    Some(value) => {
                        let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
                        let value_obj =
                            ObjectRef::new(gc, HeapStorage::Str(value.to_string().into()));
                        ctx.register_new_object(&value_obj);
                        value_obj
                    }
                    None => ObjectRef(None),
                };
                // SAFETY: F1.GcHandleRooted — this initializer writes a new string from
                // this mutation, or null, to the attribute's traced reference field.
                unsafe { field.write_reference(value) };
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::Int8(value)))
            if matches!(&**base, BaseType::Int8) =>
        {
            if let Some(field) = instance.instance_storage.field::<i8>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::UInt8(value)))
            if matches!(&**base, BaseType::UInt8) =>
        {
            if let Some(field) = instance.instance_storage.field::<u8>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::Int16(value)))
            if matches!(&**base, BaseType::Int16) =>
        {
            if let Some(field) = instance.instance_storage.field::<i16>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::UInt16(value)))
            if matches!(&**base, BaseType::UInt16) =>
        {
            if let Some(field) = instance.instance_storage.field::<u16>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::Int32(value)))
            if matches!(&**base, BaseType::Int32) =>
        {
            if let Some(field) = instance.instance_storage.field::<i32>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::UInt32(value)))
            if matches!(&**base, BaseType::UInt32) =>
        {
            if let Some(field) = instance.instance_storage.field::<u32>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::Int64(value)))
            if matches!(&**base, BaseType::Int64) =>
        {
            if let Some(field) = instance.instance_storage.field::<i64>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        (MemberType::Base(base), FixedArg::Integral(IntegralParam::UInt64(value)))
            if matches!(&**base, BaseType::UInt64) =>
        {
            if let Some(field) = instance.instance_storage.field::<u64>(*owner, field_name) {
                field.write(*value);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Materialize a single decoded custom attribute into a managed object, applying the optional
/// `attribute_filter`. Returns `Ok(None)` when the attribute should be skipped (declaring type
/// unresolvable, filtered out, blob decode failed, or the constructor args do not map onto the
/// attribute's instance fields). `owner` supplies the resolution context used to resolve the
/// attribute's declaring type and to decode its instantiation blob; for a method/field attribute
/// pass the declaring type, since members share their declaring type's resolution.
fn materialize_custom_attribute<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    owner: &TypeDescription,
    attribute: &dotnetdll::prelude::Attribute<'_>,
    attribute_filter: &Option<TypeDescription>,
) -> Result<Option<ObjectRef<'gc>>, VmError> {
    let owner_resolution = owner.resolution.definition();

    let Some(attribute_type) = resolve_attribute_declaring_type(ctx, owner, attribute) else {
        return Ok(None);
    };

    if let Some(filter_type) = attribute_filter {
        let is_match = attribute_type == *filter_type
            || ctx.is_a(attribute_type.into(), (*filter_type).into())?;
        if !is_match {
            return Ok(None);
        }
    }

    let data = match attribute.instantiation_data(&AlwaysFailsResolver, owner_resolution) {
        Ok(data) => data,
        Err(_) => return Ok(None),
    };

    let instance = ctx.new_object(attribute_type)?;

    let instance_fields = attribute_type
        .definition()
        .fields
        .iter()
        .filter(|field| !field.static_member)
        .collect::<Vec<_>>();

    if data.constructor_args.len() > instance_fields.len() {
        return Ok(None);
    }

    let can_materialize = data
        .constructor_args
        .iter()
        .zip(instance_fields.iter())
        .all(|(arg, field)| {
            write_constructor_arg_to_field(
                ctx,
                &instance,
                &attribute_type,
                field.name.as_ref(),
                &field.return_type,
                arg,
            )
        });

    if !can_materialize {
        return Ok(None);
    }

    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let attr_obj = ObjectRef::new(gc, HeapStorage::Obj(Box::new(instance)));
    ctx.register_new_object(&attr_obj);
    Ok(Some(attr_obj))
}

fn collect_type_custom_attributes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    target_runtime_type: RuntimeType,
    attribute_filter: Option<TypeDescription>,
) -> Result<Vec<ObjectRef<'gc>>, VmError> {
    let owner_type = match target_runtime_type {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => td,
        _ => return Ok(Vec::new()),
    };

    let mut attributes = Vec::new();

    let type_attributes = owner_type
        .resolution
        .definition()
        .type_attributes(owner_type.index)
        .unwrap_or_default();

    for attribute in &type_attributes {
        if let Some(attr_obj) =
            materialize_custom_attribute(ctx, &owner_type, attribute, &attribute_filter)?
        {
            attributes.push(attr_obj);
        }
    }

    Ok(attributes)
}

/// Collects the materialized custom attributes declared directly on `method`, mirroring
/// [`collect_type_custom_attributes`] for the method-level metadata table. The attributes share
/// the resolution of the method's declaring type (`method.parent`).
pub(crate) fn collect_method_custom_attributes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    attribute_filter: Option<TypeDescription>,
) -> Result<Vec<ObjectRef<'gc>>, VmError> {
    let mut attributes = Vec::new();

    let owner_type = method.parent;
    let method_attributes = method
        .resolution()
        .definition()
        .method_attributes(method.method_index())
        .unwrap_or_default();

    for attribute in &method_attributes {
        if let Some(attr_obj) =
            materialize_custom_attribute(ctx, &owner_type, attribute, &attribute_filter)?
        {
            attributes.push(attr_obj);
        }
    }

    Ok(attributes)
}

/// Collects the materialized custom attributes declared on the return parameter of `method`.
/// They resolve against the declaring type's metadata like the method's own attributes.
pub(crate) fn collect_return_parameter_custom_attributes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    attribute_filter: Option<TypeDescription>,
) -> Result<Vec<ObjectRef<'gc>>, VmError> {
    let owner_type = method.parent;
    let return_attributes = method
        .resolution()
        .return_parameter_attributes(method.method_index())
        .map_err(|error| {
            dotnet_types::error::ExecutionError::InternalError(
                format!("failed to read return parameter attributes: {error}").into(),
            )
        })?;

    let mut attributes = Vec::new();
    for attribute in &return_attributes {
        if let Some(attr_obj) =
            materialize_custom_attribute(ctx, &owner_type, attribute, &attribute_filter)?
        {
            attributes.push(attr_obj);
        }
    }
    Ok(attributes)
}

/// Collects the materialized custom attributes declared directly on `field`,
/// mirroring [`collect_method_custom_attributes`] for the field-level metadata
/// table.
pub(crate) fn collect_field_custom_attributes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    field: dotnet_types::members::FieldDescription,
    attribute_filter: Option<TypeDescription>,
) -> Result<Vec<ObjectRef<'gc>>, VmError> {
    let owner_type = field.parent;
    // `field()` dereferences directly into the type definition's field list;
    // for lazy assemblies the attributes may not be loaded yet so we fall back
    // to an empty list (same behaviour as collect_method_custom_attributes when
    // the method has no attributes).
    let field_attrs = field.field().attributes.clone();
    let mut attributes = Vec::new();
    for attribute in &field_attrs {
        if let Some(attr_obj) =
            materialize_custom_attribute(ctx, &owner_type, attribute, &attribute_filter)?
        {
            attributes.push(attr_obj);
        }
    }
    Ok(attributes)
}

fn collect_assembly_custom_attributes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    resolution: dotnet_types::resolution::ResolutionS,
    attribute_filter: Option<TypeDescription>,
) -> Result<Vec<ObjectRef<'gc>>, VmError> {
    let Some(module_type_index) = resolution.definition().type_definition_index(0) else {
        return Ok(Vec::new());
    };

    let owner_type = TypeDescription::new(resolution, module_type_index);
    let mut attributes = Vec::new();
    let assembly_attrs = owner_type
        .resolution
        .definition()
        .assembly_attributes()
        .unwrap_or_default();

    for attribute in &assembly_attrs {
        if let Some(attr_obj) =
            materialize_custom_attribute(ctx, &owner_type, attribute, &attribute_filter)?
        {
            attributes.push(attr_obj);
        }
    }

    Ok(attributes)
}

pub fn handle_get_custom_attributes_bool<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let _inherit = ctx.pop_i32();
    let obj = ctx.pop_obj();

    let target_runtime_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let custom_attributes = dotnet_vm_ops::vm_try!(collect_type_custom_attributes(
        ctx,
        target_runtime_type,
        None
    ));

    let object_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Object));
    populate_reflection_array(ctx, custom_attributes, ConcreteType::from(object_type))
}

pub fn handle_get_custom_attributes_typed<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let _inherit = ctx.pop_i32();
    let attribute_type_obj = ctx.pop_obj();
    let obj = ctx.pop_obj();

    let attribute_filter = dotnet_vm_ops::vm_try!(crate::common::resolve_attribute_filter(
        ctx,
        attribute_type_obj
    ));

    let target_runtime_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let custom_attributes = dotnet_vm_ops::vm_try!(collect_type_custom_attributes(
        ctx,
        target_runtime_type,
        attribute_filter,
    ));

    let object_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Object));
    populate_reflection_array(ctx, custom_attributes, ConcreteType::from(object_type))
}

pub fn handle_is_defined<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let _inherit = ctx.pop_i32();
    let attribute_type_obj = ctx.pop_obj();
    let obj = ctx.pop_obj();

    let attribute_filter = dotnet_vm_ops::vm_try!(crate::common::resolve_attribute_filter(
        ctx,
        attribute_type_obj
    ));

    let target_runtime_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let custom_attributes = dotnet_vm_ops::vm_try!(collect_type_custom_attributes(
        ctx,
        target_runtime_type,
        attribute_filter,
    ));

    ctx.push_i32(if custom_attributes.is_empty() { 0 } else { 1 });
    StepResult::Continue
}

fn get_runtime_method_metadata<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    td: &TypeDescription,
    lookup: &GenericLookup,
    idx: usize,
) -> ObjectRef<'gc> {
    let desc = MethodDescription::new(*td, lookup.clone(), MethodMemberIndex::Method(idx));
    crate::common::get_runtime_method_obj(ctx, desc, lookup.clone())
}

fn member_lookup_target<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    runtime_type: &RuntimeType,
) -> Option<(TypeDescription, GenericLookup)> {
    match runtime_type {
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => Some((
            *td,
            build_generic_lookup_from_runtime_type(ctx, runtime_type),
        )),
        _ => {
            let concrete = runtime_type.to_concrete(ctx.loader().as_ref());
            ctx.loader()
                .find_concrete_type(concrete)
                .ok()
                .map(|td| (td, GenericLookup::default()))
        }
    }
}

/// Preflight every shared member wrapper `GetEvents` or `GetNestedTypes` may produce while all call
/// operands are still on the evaluation stack. A miss hands the whole ordered key set to one
/// operation, which consumes the operands, awaits each key while retaining the rooted results and
/// publishes the array once; a fully ready set stays on the synchronous handler.
/// [`handle_member_query`] does the same for the other queries.
#[cfg(feature = "multithreading")]
pub(crate) fn preflight_type_member_objects<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: &MethodDescription,
) -> Option<StepResult> {
    let name = method.method().name.as_ref();
    if !matches!(name, "GetEvents" | "GetNestedTypes") {
        return None;
    }
    let (StackValue::ObjectRef(receiver), StackValue::Int32(flags)) =
        (ctx.peek_stack_at(1), ctx.peek_stack_at(0))
    else {
        return None;
    };
    let target_type = crate::common::resolve_runtime_type(ctx, receiver).ok()?;
    let (keys, element) = if name == "GetEvents" {
        let keys = select_events(ctx, &target_type, flags, &NameFilter::Any)
            .into_iter()
            .map(|(accessor, lookup)| CanonicalKey::AccessorMember(accessor, lookup))
            .collect();
        (keys, WellKnown::ReflectionEventInfo)
    } else {
        let (td, _) = member_lookup_target(ctx, &target_type)?;
        let keys = nested_type_descriptions(&td, flags, &NameFilter::Any)
            .into_iter()
            .map(|nested| CanonicalKey::Type(RuntimeType::Type(nested)))
            .collect();
        (keys, WellKnown::Type)
    };
    ctx.reflection_push_canonical_array_on_miss(keys, 2, element)
}

pub fn handle_get_constructor_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let types = ctx.pop_obj();
    let flags = ctx.pop_i32();
    let obj = ctx.pop_obj();

    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));

    // A null array means "any signature"; otherwise the constructor must accept these types.
    let wanted = if types.0.is_none() {
        None
    } else {
        let elements = dotnet_vm_ops::vm_try!(types.try_as_vector(
            |v: &dotnet_value::object::Vector<'gc>| v.object_ref_elements(&gc).collect::<Vec<_>>()
        ));
        let mut wanted = Vec::with_capacity(elements.len());
        for element in elements {
            if element.0.is_none() {
                return ctx.throw_by_name_with_message(
                    "System.ArgumentNullException",
                    "Value cannot be null. (Parameter 'types')",
                );
            }
            wanted.push(dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(
                ctx, element
            )));
        }
        Some(wanted)
    };

    const BINDING_FLAGS_INSTANCE: i32 = 4;
    const BINDING_FLAGS_STATIC: i32 = 8;
    const BINDING_FLAGS_PUBLIC: i32 = 16;
    const BINDING_FLAGS_NON_PUBLIC: i32 = 32;

    // Exact matches beat convertible ones; equally ranked matches are ambiguous.
    let mut found_constructor: Option<(TypeFit, usize)> = None;
    let mut ambiguous = false;
    // Built-in aliases such as `object` and `string` are not `Type` variants but still have
    // constructors.
    if let Some((td, lookup)) = member_lookup_target(ctx, &target_type) {
        let td = &td;
        for (idx, m) in td.definition().methods.iter().enumerate() {
            if m.name != ".ctor" {
                continue;
            }
            let is_public = m.accessibility == MemberAccessibility::Access(Accessibility::Public);
            let desc = MethodDescription::new(*td, lookup.clone(), MethodMemberIndex::Method(idx));
            let is_static = !desc.signature().instance;

            let match_public = if is_public {
                (flags & BINDING_FLAGS_PUBLIC) != 0
            } else {
                (flags & BINDING_FLAGS_NON_PUBLIC) != 0
            };
            let match_static = if is_static {
                (flags & BINDING_FLAGS_STATIC) != 0
            } else {
                (flags & BINDING_FLAGS_INSTANCE) != 0
            };

            if !(match_public && match_static) {
                continue;
            }
            let fit = match &wanted {
                None => TypeFit::Exact,
                Some(wanted) => {
                    let candidate =
                        MethodDescription::new(*td, lookup.clone(), MethodMemberIndex::Method(idx));
                    match constructor_type_fit(ctx, &candidate, &lookup, wanted) {
                        Ok(fit) => fit,
                        Err(error) => return StepResult::Error(error),
                    }
                }
            };
            if fit != TypeFit::No && (flags & 0x10000 == 0 || fit == TypeFit::Exact) {
                match found_constructor {
                    None => found_constructor = Some((fit, idx)),
                    Some((best, _)) if fit < best => {
                        found_constructor = Some((fit, idx));
                        ambiguous = false;
                    }
                    Some((best, current)) if fit == best => {
                        let candidate = MethodDescription::new(
                            *td,
                            lookup.clone(),
                            MethodMemberIndex::Method(idx),
                        );
                        let previous = MethodDescription::new(
                            *td,
                            lookup.clone(),
                            MethodMemberIndex::Method(current),
                        );
                        let candidate_more_specific =
                            match crate::invoke_args::constructor_more_specific(
                                ctx, &candidate, &previous, &lookup,
                            ) {
                                Ok(result) => result,
                                Err(error) => return StepResult::Error(error),
                            };
                        if candidate_more_specific {
                            found_constructor = Some((fit, idx));
                            ambiguous = false;
                        } else {
                            let previous_more_specific =
                                match crate::invoke_args::constructor_more_specific(
                                    ctx, &previous, &candidate, &lookup,
                                ) {
                                    Ok(result) => result,
                                    Err(error) => return StepResult::Error(error),
                                };
                            if !previous_more_specific {
                                ambiguous = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if ambiguous {
            return ctx.throw_by_name_with_message(
                "System.Reflection.AmbiguousMatchException",
                "Ambiguous match found.",
            );
        }
        if let Some((_, idx)) = found_constructor {
            #[cfg(feature = "multithreading")]
            {
                let desc =
                    MethodDescription::new(*td, lookup.clone(), MethodMemberIndex::Method(idx));
                if let Some(step) = ctx.reflection_push_canonical_on_miss(
                    dotnet_vm_ops::effects::CanonicalKey::Method(desc, lookup.clone()),
                    0,
                ) {
                    return step;
                }
            }
            let m = get_runtime_method_metadata(ctx, td, &lookup, idx);
            ctx.push_obj(m);
            return StepResult::Continue;
        }
    }

    ctx.push(StackValue::null());
    StepResult::Continue
}

/// How `wanted` matches the declared parameter types of `constructor`.
fn constructor_type_fit<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    constructor: &MethodDescription,
    lookup: &GenericLookup,
    wanted: &[RuntimeType],
) -> Result<TypeFit, VmError> {
    let parameters = &constructor.signature().parameters;
    if parameters.len() != wanted.len() {
        return Ok(TypeFit::No);
    }
    let mut overall = TypeFit::Exact;
    for (parameter, wanted) in parameters.iter().zip(wanted) {
        let declared = match &parameter.1 {
            ParameterType::Value(t) => {
                ctx.reflection_make_runtime_type_for_method(constructor.clone(), lookup, t)
            }
            ParameterType::Ref(t) => RuntimeType::ByRef(Box::new(
                ctx.reflection_make_runtime_type_for_method(constructor.clone(), lookup, t),
            )),
            _ => return Ok(TypeFit::No),
        };
        match crate::invoke_args::type_fit(ctx, wanted, &declared)? {
            TypeFit::No => return Ok(TypeFit::No),
            fit => overall = overall.max(fit),
        }
    }
    Ok(overall)
}

fn member_matches_binding_flags(is_public: bool, is_static: bool, flags: i32) -> bool {
    let match_public = if is_public {
        (flags & BINDING_FLAGS_PUBLIC) != 0
    } else {
        (flags & BINDING_FLAGS_NON_PUBLIC) != 0
    };
    let match_static = if is_static {
        (flags & BINDING_FLAGS_STATIC) != 0
    } else {
        (flags & BINDING_FLAGS_INSTANCE) != 0
    };

    match_public && match_static
}

fn declared_method_descriptions(
    td: &TypeDescription,
    lookup: &GenericLookup,
) -> Vec<MethodDescription> {
    let mut methods = (0..td.definition().methods.len())
        .map(|index| MethodDescription::new(*td, lookup.clone(), MethodMemberIndex::Method(index)))
        .collect::<Vec<_>>();
    for (property, definition) in td.definition().properties.iter().enumerate() {
        if definition.getter.is_some() {
            methods.push(MethodDescription::new(
                *td,
                lookup.clone(),
                MethodMemberIndex::PropertyGetter(property),
            ));
        }
        if definition.setter.is_some() {
            methods.push(MethodDescription::new(
                *td,
                lookup.clone(),
                MethodMemberIndex::PropertySetter(property),
            ));
        }
        for other in 0..definition.other.len() {
            methods.push(MethodDescription::new(
                *td,
                lookup.clone(),
                MethodMemberIndex::PropertyOther { property, other },
            ));
        }
    }
    for (event, definition) in td.definition().events.iter().enumerate() {
        methods.push(MethodDescription::new(
            *td,
            lookup.clone(),
            MethodMemberIndex::EventAdd(event),
        ));
        methods.push(MethodDescription::new(
            *td,
            lookup.clone(),
            MethodMemberIndex::EventRemove(event),
        ));
        if definition.raise_event.is_some() {
            methods.push(MethodDescription::new(
                *td,
                lookup.clone(),
                MethodMemberIndex::EventRaise(event),
            ));
        }
        for other in 0..definition.other.len() {
            methods.push(MethodDescription::new(
                *td,
                lookup.clone(),
                MethodMemberIndex::EventOther { event, other },
            ));
        }
    }
    methods
}

fn nested_type_matches_flags(td: &TypeDescription, flags: i32) -> bool {
    use dotnetdll::resolved::types::Accessibility as TypeAccessibility;

    let public = matches!(
        td.definition().flags.accessibility,
        TypeAccessibility::Nested(dotnetdll::prelude::Accessibility::Public)
    );
    if public {
        (flags & BINDING_FLAGS_PUBLIC) != 0
    } else {
        (flags & BINDING_FLAGS_NON_PUBLIC) != 0
    }
}

fn nested_type_descriptions(
    td: &TypeDescription,
    flags: i32,
    name: &NameFilter,
) -> Vec<TypeDescription> {
    td.resolution
        .definition()
        .enumerate_type_definitions()
        .filter_map(|(index, _)| {
            let nested = TypeDescription::new(td.resolution, index);
            let definition = nested.definition();
            (definition.encloser == Some(td.index)
                && nested_type_matches_flags(&nested, flags)
                && name.accepts(&definition.name))
            .then_some(nested)
        })
        .collect()
}

fn event_matches_binding_flags(
    td: &TypeDescription,
    lookup: &GenericLookup,
    index: usize,
    flags: i32,
) -> bool {
    let event = &td.definition().events[index];
    use dotnetdll::prelude::{Accessibility, MemberAccessibility};

    let accessors = [&event.add_listener, &event.remove_listener];
    let public = accessors
        .iter()
        .any(|method| method.accessibility == MemberAccessibility::Access(Accessibility::Public));
    let non_public = !public;
    let signatures = [
        MethodMemberIndex::EventAdd(index),
        MethodMemberIndex::EventRemove(index),
    ]
    .map(|member| MethodDescription::new(*td, lookup.clone(), member));
    let instance = signatures.iter().any(|method| method.signature().instance);
    let static_member = signatures.iter().any(|method| !method.signature().instance);
    ((public && flags & BINDING_FLAGS_PUBLIC != 0)
        || (non_public && flags & BINDING_FLAGS_NON_PUBLIC != 0))
        && ((instance && flags & BINDING_FLAGS_INSTANCE != 0)
            || (static_member && flags & BINDING_FLAGS_STATIC != 0))
}

/// Which names a member query accepts.
enum NameFilter {
    Any,
    Exact {
        name: String,
        ignore_case: bool,
    },
    /// `Type.GetMember` with a name that ends in `*`.
    Prefix {
        prefix: String,
        ignore_case: bool,
    },
}

impl NameFilter {
    fn exact(name: String, flags: i32) -> Self {
        Self::Exact {
            name,
            ignore_case: flags & BINDING_FLAGS_IGNORE_CASE != 0,
        }
    }

    fn exact_or_prefix(name: String, flags: i32) -> Self {
        match name.strip_suffix('*') {
            Some(prefix) => Self::Prefix {
                prefix: prefix.to_owned(),
                ignore_case: flags & BINDING_FLAGS_IGNORE_CASE != 0,
            },
            None => Self::exact(name, flags),
        }
    }

    fn accepts(&self, candidate: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Exact { name, ignore_case } => {
                strip_name_prefix(candidate, name, *ignore_case).is_some_and(str::is_empty)
            }
            Self::Prefix {
                prefix,
                ignore_case,
            } => strip_name_prefix(candidate, prefix, *ignore_case).is_some(),
        }
    }
}

/// What follows `prefix` in `candidate`. CoreLib's ordinal ignore-case comparison never folds a
/// non-ASCII character into ASCII.
fn strip_name_prefix<'a>(candidate: &'a str, prefix: &str, ignore_case: bool) -> Option<&'a str> {
    if !ignore_case {
        return candidate.strip_prefix(prefix);
    }
    let mut candidate = candidate.chars();
    for expected in prefix.chars() {
        let actual = candidate.next()?;
        if actual == expected {
            continue;
        }
        if actual.is_ascii() || expected.is_ascii() {
            if !actual.eq_ignore_ascii_case(&expected) {
                return None;
            }
            continue;
        }
        let mut left = actual.to_uppercase();
        let mut right = expected.to_uppercase();
        if left.next() != right.next() || left.next().is_some() || right.next().is_some() {
            return None;
        }
    }
    Some(candidate.as_str())
}

fn select_events<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    target: &RuntimeType,
    flags: i32,
    name: &NameFilter,
) -> Vec<(MethodDescription, GenericLookup)> {
    let mut events = Vec::new();
    let mut seen_names = Vec::<String>::new();
    let mut current = Some(target.clone());
    let mut inherited = false;
    while let Some(ty) = current {
        let Some((td, lookup)) = member_lookup_target(ctx, &ty) else {
            break;
        };
        let level_flags = if inherited && flags & BINDING_FLAGS_FLATTEN_HIERARCHY == 0 {
            flags & !BINDING_FLAGS_STATIC
        } else {
            flags
        };
        for (index, event) in td.definition().events.iter().enumerate() {
            if inherited
                && (!inherited_member_accessible(event.add_listener.accessibility)
                    && !inherited_member_accessible(event.remove_listener.accessibility))
            {
                continue;
            }
            if inherited && seen_names.iter().any(|seen| seen == event.name.as_ref()) {
                continue;
            }
            seen_names.push(event.name.to_string());
            if !event_matches_binding_flags(&td, &lookup, index, level_flags) {
                continue;
            }
            if !name.accepts(&event.name) {
                continue;
            }
            let accessor =
                MethodDescription::new(td, lookup.clone(), MethodMemberIndex::EventAdd(index));
            events.push((accessor, lookup.clone()));
        }
        if flags & BINDING_FLAGS_DECLARED_ONLY != 0 {
            break;
        }
        current =
            super::type_queries::resolve_base_runtime_type(ctx.loader().as_ref(), &td, &lookup);
        inherited = true;
    }
    events
}

fn create_runtime_event_obj<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    accessor: &MethodDescription,
    lookup: &GenericLookup,
    owner_materialization: bool,
) -> Result<ObjectRef<'gc>, VmError> {
    #[cfg(not(feature = "multithreading"))]
    let _ = owner_materialization;
    if let Some(obj) = ctx.reflection_cached_accessor_member_obj(accessor, lookup) {
        return Ok(obj);
    }
    let MethodMemberIndex::EventAdd(index) = accessor.method_member_index else {
        return Err(dotnet_types::error::ExecutionError::InternalError(
            "invalid event accessor".into(),
        )
        .into());
    };
    let td = &accessor.parent;
    let event = &td.definition().events[index];
    let method_obj = |ctx: &mut T, index| -> Result<ObjectRef<'gc>, VmError> {
        let desc = MethodDescription::new(*td, lookup.clone(), index);
        #[cfg(feature = "multithreading")]
        if owner_materialization {
            return crate::common::materialize_runtime_method_obj(ctx, desc, lookup.clone())
                .map_err(VmError::from);
        }
        Ok(crate::common::get_runtime_method_obj(
            ctx,
            desc,
            lookup.clone(),
        ))
    };
    let add = method_obj(ctx, MethodMemberIndex::EventAdd(index))?;
    let remove = method_obj(ctx, MethodMemberIndex::EventRemove(index))?;
    let raise = if event.raise_event.is_some() {
        method_obj(ctx, MethodMemberIndex::EventRaise(index))?
    } else {
        ObjectRef(None)
    };
    let others = (0..event.other.len())
        .map(|other| {
            method_obj(
                ctx,
                MethodMemberIndex::EventOther {
                    event: index,
                    other,
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let element = ctx.loader().corlib_wkt(WellKnown::ReflectionMethodInfo)?;
    let mut vector = ctx.new_vector(element.into(), others.len())?;
    vector.write_object_ref_elements_mut(&others);
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let others = ctx.alloc_vec_ref(gc, vector);
    let ty = ctx.loader().corlib_wkt(WellKnown::SupportEventInfo)?;
    let instance = ctx.new_object(ty)?;
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let obj = ObjectRef::new(gc, HeapStorage::Obj(Box::new(instance)));
    ctx.register_new_object(&obj);
    #[cfg(all(feature = "multithreading", debug_assertions))]
    if owner_materialization {
        ctx.reflection_assert_canonical_owner(obj);
    }
    let name = ObjectRef::new(gc, HeapStorage::Str(event.name.to_string().into()));
    ctx.register_new_object(&name);
    let attributes = (if event.special_name { 0x200 } else { 0 })
        | (if event.runtime_special_name { 0x400 } else { 0 });
    obj.as_object_mut(gc, |instance| {
        let storage = &instance.instance_storage;
        for (field, value) in [
            (
                ctx.loader()
                    .event_info_name_field(storage, ty)
                    .expect("validated event name slot"),
                name,
            ),
            (
                ctx.loader()
                    .event_info_add_field(storage, ty)
                    .expect("validated event add slot"),
                add,
            ),
            (
                ctx.loader()
                    .event_info_remove_field(storage, ty)
                    .expect("validated event remove slot"),
                remove,
            ),
            (
                ctx.loader()
                    .event_info_raise_field(storage, ty)
                    .expect("validated event raise slot"),
                raise,
            ),
            (
                ctx.loader()
                    .event_info_other_field(storage, ty)
                    .expect("validated event other slot"),
                others,
            ),
        ] {
            // SAFETY: F1.GcHandleRooted — the event name and accessor array were allocated in this mutation,
            // and the reflection cache retains the other accessors. The new event wrapper traces all slots.
            unsafe { field.write_reference(value) };
        }
        ctx.loader()
            .event_info_attributes_field(storage, ty)
            .expect("validated event attributes slot")
            .write(attributes);
    });
    Ok(ctx.reflection_cache_accessor_member_obj(accessor.clone(), lookup.clone(), obj))
}

/// The members that `Type.GetMethods`, `GetMembers` or a similar method asks for.
struct MemberQuery {
    /// `System.Reflection.MemberTypes` flags.
    types: i32,
    /// `System.Reflection.BindingFlags`.
    flags: i32,
    name: NameFilter,
    /// The number of generic parameters a method must have.
    generic_parameters: Option<i32>,
    /// The number of parameters a method must have.
    parameters: Option<i32>,
}

impl MemberQuery {
    fn all(types: i32, flags: i32) -> Self {
        Self {
            types,
            flags,
            name: NameFilter::Any,
            generic_parameters: None,
            parameters: None,
        }
    }

    /// The query a `RuntimeType` method makes, from its operands on the evaluation stack.
    fn peek<'gc, T: ReflectionIntrinsicHost<'gc>>(
        ctx: &T,
        method: &MethodDescription,
    ) -> Result<Self, VmError> {
        let int32 = |depth| match ctx.peek_stack_at(depth) {
            StackValue::Int32(value) => Ok(value),
            other => Err(VmError::from(
                dotnet_types::error::ExecutionError::TypeMismatch {
                    expected: "Int32",
                    actual: format!("{other:?}").into(),
                },
            )),
        };
        let name = |depth| match ctx.peek_stack_at(depth) {
            StackValue::ObjectRef(name) => string_from_heap_obj(name),
            other => Err(dotnet_types::error::ExecutionError::TypeMismatch {
                expected: "String",
                actual: format!("{other:?}").into(),
            }
            .into()),
        };
        let any = |count: i32| (count >= 0).then_some(count);
        let parameters = method.signature().parameters.len();
        Ok(match (method.method().name.as_ref(), parameters) {
            ("GetMetadataMethods", _) => Self::all(MEMBER_TYPES_METHOD, int32(0)?),
            ("GetFields", _) => Self::all(MEMBER_TYPES_FIELD, int32(0)?),
            ("GetProperties", _) => Self::all(MEMBER_TYPES_PROPERTY, int32(0)?),
            ("GetMetadataConstructors", _) => Self::all(MEMBER_TYPES_CONSTRUCTOR, int32(0)?),
            ("GetMetadataMembers", 3) => {
                let flags = int32(0)?;
                Self {
                    name: NameFilter::exact_or_prefix(name(2)?, flags),
                    ..Self::all(int32(1)?, flags)
                }
            }
            ("GetMethodCandidates", _) => {
                let flags = int32(2)?;
                Self {
                    name: NameFilter::exact(name(3)?, flags),
                    generic_parameters: any(int32(1)?),
                    parameters: any(int32(0)?),
                    ..Self::all(MEMBER_TYPES_METHOD, flags)
                }
            }
            _ => Self::all(MEMBER_TYPES_ALL, int32(0)?),
        })
    }

    fn wants(&self, types: i32) -> bool {
        self.types & types != 0
    }

    fn accepts_method(&self, method: &MethodDescription) -> bool {
        let count_is = |wanted: Option<i32>, actual: usize| {
            wanted.is_none_or(|wanted| usize::try_from(wanted) == Ok(actual))
        };
        count_is(
            self.generic_parameters,
            method.method().generic_parameters.len(),
        ) && count_is(self.parameters, method.signature().parameters.len())
    }

    /// The element type of the array the CLR returns.
    fn element_type(&self) -> WellKnown {
        match self.types {
            MEMBER_TYPES_METHOD => WellKnown::ReflectionMethodInfo,
            MEMBER_TYPES_CONSTRUCTOR => WellKnown::ReflectionConstructorInfo,
            MEMBER_TYPES_PROPERTY => WellKnown::ReflectionPropertyInfo,
            MEMBER_TYPES_EVENT => WellKnown::ReflectionEventInfo,
            MEMBER_TYPES_FIELD => WellKnown::ReflectionFieldInfo,
            MEMBER_TYPES_TYPE_INFO | MEMBER_TYPES_NESTED_TYPE => WellKnown::Type,
            _ => WellKnown::ReflectionMemberInfo,
        }
    }
}

enum SelectedMember {
    Method(MethodDescription, GenericLookup),
    Field(dotnet_types::members::FieldDescription, GenericLookup),
    Nested(RuntimeType),
    Property(RuntimeType, Box<PropertyCandidate>, GenericLookup),
    Event(MethodDescription, GenericLookup),
}

impl SelectedMember {
    #[cfg(feature = "multithreading")]
    fn canonical_key(&self) -> CanonicalKey {
        match self {
            Self::Method(desc, lookup) => CanonicalKey::Method(desc.clone(), lookup.clone()),
            Self::Field(desc, lookup) => CanonicalKey::Field(*desc, lookup.clone()),
            Self::Nested(ty) => CanonicalKey::Type(ty.clone()),
            Self::Event(accessor, lookup) => {
                CanonicalKey::AccessorMember(accessor.clone(), lookup.clone())
            }
            Self::Property(_, property, lookup) => CanonicalKey::AccessorMember(
                property
                    .getter
                    .clone()
                    .or_else(|| property.setter.clone())
                    .expect("selected property has an accessor"),
                lookup.clone(),
            ),
        }
    }

    fn object<'gc, T: ReflectionIntrinsicHost<'gc>>(
        self,
        ctx: &mut T,
    ) -> Result<ObjectRef<'gc>, VmError> {
        Ok(match self {
            Self::Method(desc, lookup) => crate::common::get_runtime_method_obj(ctx, desc, lookup),
            Self::Field(desc, lookup) => crate::common::get_runtime_field_obj(ctx, desc, lookup),
            Self::Nested(ty) => crate::common::get_runtime_type(ctx, ty),
            Self::Event(accessor, lookup) => {
                create_runtime_event_obj(ctx, &accessor, &lookup, false)?
            }
            Self::Property(ty, property, lookup) => {
                create_runtime_property_obj(ctx, &ty, &property, &lookup, false)?
            }
        })
    }
}

fn inherited_member_accessible(access: MemberAccessibility) -> bool {
    !matches!(
        access,
        MemberAccessibility::CompilerControlled
            | MemberAccessibility::Access(Accessibility::Private)
    )
}

/// A type whose metadata a member query reads: the queried type, or one of its base types.
struct MemberLevel {
    ty: RuntimeType,
    td: TypeDescription,
    lookup: GenericLookup,
    inherited: bool,
    /// The query's binding flags, without `Static` where statics are not inherited.
    flags: i32,
}

/// The types that members of `target` come from, the most derived first.
///
/// An array type has no metadata of its own, so its levels start at `System.Array`; the support
/// library adds the members the VES supplies. A generic parameter inherits the members of `Object`;
/// those of its constraints are missing. Pointer and byref types have no members.
fn member_levels<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    target: &RuntimeType,
    flags: i32,
) -> Vec<MemberLevel> {
    let declared_only = flags & BINDING_FLAGS_DECLARED_ONLY != 0;
    let (mut current, mut inherited) = match target {
        RuntimeType::Pointer(_)
        | RuntimeType::ByRef(_)
        | RuntimeType::ValuePointer(..)
        | RuntimeType::FunctionPointer(_) => return Vec::new(),
        RuntimeType::Vector(_) | RuntimeType::Array(..) => {
            if declared_only {
                return Vec::new();
            }
            (Some(metadata_type(ctx, target)), true)
        }
        RuntimeType::TypeParameter { .. } | RuntimeType::MethodParameter { .. } => {
            if declared_only {
                return Vec::new();
            }
            (Some(RuntimeType::Object), true)
        }
        _ => (Some(target.clone()), false),
    };
    let mut levels = Vec::new();
    while let Some(ty) = current {
        let Some((td, lookup)) = member_lookup_target(ctx, &ty) else {
            break;
        };
        // Inherited statics require FlattenHierarchy.
        let level_flags = if inherited && flags & BINDING_FLAGS_FLATTEN_HIERARCHY == 0 {
            flags & !BINDING_FLAGS_STATIC
        } else {
            flags
        };
        current = if declared_only {
            None
        } else {
            super::type_queries::resolve_base_runtime_type(ctx.loader().as_ref(), &td, &lookup)
        };
        levels.push(MemberLevel {
            ty,
            td,
            lookup,
            inherited,
            flags: level_flags,
        });
        inherited = true;
    }
    levels
}

/// The type that declares the metadata members of `target`: `System.Array` for an array type.
fn metadata_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    target: &RuntimeType,
) -> RuntimeType {
    match target {
        RuntimeType::Vector(_) | RuntimeType::Array(..) => member_lookup_target(ctx, target)
            .map_or_else(|| target.clone(), |(td, _)| RuntimeType::Type(td)),
        _ => target.clone(),
    }
}

/// The methods and constructors a query selects, without those a more derived type overrides.
fn select_methods<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    levels: &[MemberLevel],
    query: &MemberQuery,
    result: &mut Vec<SelectedMember>,
) {
    use dotnetdll::resolved::members::VtableLayout;
    let loader = ctx.loader();
    let comparer = loader.comparer();
    let mut overriding: Vec<MethodDescription> = Vec::new();
    for level in levels {
        for desc in declared_method_descriptions(&level.td, &level.lookup) {
            let method = desc.method();
            let constructor = method.name == ".ctor" || method.name == ".cctor";
            let wanted = if constructor {
                MEMBER_TYPES_CONSTRUCTOR
            } else {
                MEMBER_TYPES_METHOD
            };
            if !query.wants(wanted) || !query.name.accepts(&method.name) {
                continue;
            }
            if level.inherited
                && (constructor
                    || (!method.virtual_member
                        && !inherited_member_accessible(method.accessibility)))
            {
                continue;
            }
            if !constructor && method.virtual_member {
                let signature = desc.signature();
                let overridden = overriding.iter().position(|derived| {
                    let candidate = derived.signature();
                    derived.parent != desc.parent
                        && derived.method().name == method.name
                        && derived.method().generic_parameters.len()
                            == method.generic_parameters.len()
                        && candidate.instance == signature.instance
                        && candidate.parameters.len() == signature.parameters.len()
                        && candidate.parameters.iter().zip(&signature.parameters).all(
                            |(left, right)| {
                                comparer.param_types_equal(
                                    &derived.resolution(),
                                    &left.1,
                                    Some(&derived.parent_generics),
                                    &desc.resolution(),
                                    &right.1,
                                    Some(&level.lookup),
                                )
                            },
                        )
                });
                if let Some(index) = overridden {
                    // The override chain ends at the introduction of the slot. A still older
                    // slot with the same signature can be visible alongside the override.
                    if matches!(method.vtable_layout, VtableLayout::NewSlot) {
                        overriding.remove(index);
                    }
                    continue;
                }
                if matches!(method.vtable_layout, VtableLayout::ReuseSlot) {
                    overriding.push(desc.clone());
                }
            }
            let is_public =
                method.accessibility == MemberAccessibility::Access(Accessibility::Public);
            if member_matches_binding_flags(is_public, !desc.signature().instance, level.flags)
                && query.accepts_method(&desc)
            {
                result.push(SelectedMember::Method(desc, level.lookup.clone()));
            }
        }
    }
}

fn select_fields(levels: &[MemberLevel], query: &MemberQuery, result: &mut Vec<SelectedMember>) {
    for level in levels {
        for (index, field) in level.td.definition().fields.iter().enumerate() {
            let is_public =
                field.accessibility == MemberAccessibility::Access(Accessibility::Public);
            if query.name.accepts(&field.name)
                && (!level.inherited || inherited_member_accessible(field.accessibility))
                && member_matches_binding_flags(is_public, field.static_member, level.flags)
            {
                result.push(SelectedMember::Field(
                    dotnet_types::members::FieldDescription::new(level.td, index),
                    level.lookup.clone(),
                ));
            }
        }
    }
}

fn select_properties<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    levels: &[MemberLevel],
    query: &MemberQuery,
    result: &mut Vec<SelectedMember>,
) {
    let mut seen: Vec<(String, RuntimeType, Vec<RuntimeType>)> = Vec::new();
    for level in levels {
        for property in collect_property_candidates(&level.td, &level.lookup) {
            if !query.name.accepts(&property.name) {
                continue;
            }
            let accessors: Vec<_> = [&property.getter, &property.setter]
                .into_iter()
                .flatten()
                .collect();
            let Some(first_accessor) = accessors.first() else {
                continue;
            };
            if level.inherited
                && !accessors
                    .iter()
                    .any(|accessor| inherited_member_accessible(accessor.method().accessibility))
            {
                continue;
            }
            let is_public = accessors.iter().any(|accessor| {
                accessor.method().accessibility
                    == MemberAccessibility::Access(Accessibility::Public)
            });
            let is_static = !first_accessor.signature().instance;
            if let Some((property_type, index_types)) = property_signature_runtime_types(
                ctx,
                property.getter.as_ref(),
                property.setter.as_ref(),
                &level.lookup,
            ) {
                let signature = (property.name.clone(), property_type, index_types);
                if level.inherited && seen.contains(&signature) {
                    continue;
                }
                seen.push(signature);
            }
            if member_matches_binding_flags(is_public, is_static, level.flags) {
                result.push(SelectedMember::Property(
                    level.ty.clone(),
                    Box::new(property),
                    level.lookup.clone(),
                ));
            }
        }
    }
}

/// The members a query selects, in the order CoreLib concatenates the kinds.
fn select_members<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    target: &RuntimeType,
    query: &MemberQuery,
) -> Vec<SelectedMember> {
    let levels = member_levels(ctx, target, query.flags);
    let mut result = Vec::new();
    if query.wants(MEMBER_TYPES_METHOD | MEMBER_TYPES_CONSTRUCTOR) {
        select_methods(ctx, &levels, query, &mut result);
        result.sort_by_key(|member| {
            matches!(member, SelectedMember::Method(desc, _)
                if matches!(desc.method().name.as_ref(), ".ctor" | ".cctor"))
        });
    }
    if query.wants(MEMBER_TYPES_PROPERTY) {
        select_properties(ctx, &levels, query, &mut result);
    }
    if query.wants(MEMBER_TYPES_EVENT) {
        result.extend(
            select_events(ctx, target, query.flags, &query.name)
                .into_iter()
                .map(|(accessor, lookup)| SelectedMember::Event(accessor, lookup)),
        );
    }
    if query.wants(MEMBER_TYPES_FIELD) {
        select_fields(&levels, query, &mut result);
    }
    if query.wants(MEMBER_TYPES_TYPE_INFO | MEMBER_TYPES_NESTED_TYPE)
        && let Some(declared) = levels.first().filter(|level| !level.inherited)
    {
        result.extend(
            nested_type_descriptions(&declared.td, query.flags, &query.name)
                .into_iter()
                .map(|nested| SelectedMember::Nested(RuntimeType::Type(nested))),
        );
    }
    result
}

/// Every `RuntimeType` method that returns an array of the members a [`MemberQuery`] selects.
pub fn handle_member_query<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: &MethodDescription,
) -> StepResult {
    let operands = method.signature().parameters.len() + 1;
    let query = dotnet_vm_ops::vm_try!(MemberQuery::peek(ctx, method));
    let StackValue::ObjectRef(receiver) = ctx.peek_stack_at(operands - 1) else {
        return StepResult::internal_error("a member query needs a RuntimeType receiver");
    };
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, receiver));
    let members = select_members(ctx, &target, &query);
    // A miss hands the whole ordered key set to one operation, which consumes the operands.
    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.reflection_push_canonical_array_on_miss(
        members.iter().map(SelectedMember::canonical_key).collect(),
        operands,
        query.element_type(),
    ) {
        return step;
    }
    for _ in 0..operands {
        ctx.pop();
    }
    let objects = dotnet_vm_ops::vm_try!(
        members
            .into_iter()
            .map(|member| member.object(ctx))
            .collect::<Result<Vec<_>, _>>()
    );
    let element = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(query.element_type()));
    populate_reflection_array(ctx, objects, ConcreteType::from(element))
}

pub fn handle_get_nested_types<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let flags = ctx.pop_i32();
    let obj = ctx.pop_obj();
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let nested = member_lookup_target(ctx, &target_type)
        .map(|(td, _)| nested_type_descriptions(&td, flags, &NameFilter::Any))
        .unwrap_or_default()
        .into_iter()
        .map(|td| crate::common::get_runtime_type(ctx, RuntimeType::Type(td)))
        .collect();
    let type_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Type));
    populate_reflection_array(ctx, nested, type_type.into())
}

pub fn handle_get_nested_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let flags = ctx.pop_i32();
    let name_obj = ctx.pop_obj();
    let obj = ctx.pop_obj();
    let name = NameFilter::exact(
        dotnet_vm_ops::vm_try!(string_from_heap_obj(name_obj)),
        flags,
    );
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let found = member_lookup_target(ctx, &target_type).and_then(|(td, _)| {
        nested_type_descriptions(&td, flags, &name)
            .into_iter()
            .next()
    });
    if let Some(td) = found {
        let type_obj = crate::common::get_runtime_type(ctx, RuntimeType::Type(td));
        ctx.push_obj(type_obj);
    } else {
        ctx.push(StackValue::null());
    }
    StepResult::Continue
}

pub fn handle_get_event<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let flags = ctx.pop_i32();
    let name_obj = ctx.pop_obj();
    let obj = ctx.pop_obj();
    if name_obj.0.is_none() {
        return ctx.throw_by_name_with_message(
            "System.ArgumentNullException",
            "Value cannot be null. (Parameter 'name')",
        );
    }
    let name = dotnet_vm_ops::vm_try!(string_from_heap_obj(name_obj));
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let events = select_events(ctx, &target, flags, &NameFilter::exact(name, flags));
    if events.len() > 1 {
        return ctx.throw_by_name_with_message(
            "System.Reflection.AmbiguousMatchException",
            "Ambiguous match found.",
        );
    }
    if let Some((accessor, lookup)) = events.into_iter().next() {
        #[cfg(feature = "multithreading")]
        if let Some(step) = ctx.reflection_push_canonical_on_miss(
            CanonicalKey::AccessorMember(accessor.clone(), lookup.clone()),
            0,
        ) {
            return step;
        }
        let obj = dotnet_vm_ops::vm_try!(create_runtime_event_obj(ctx, &accessor, &lookup, false));
        ctx.push_obj(obj);
    } else {
        ctx.push(StackValue::null());
    }
    StepResult::Continue
}

pub fn handle_get_events<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let flags = ctx.pop_i32();
    let obj = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let mut objects = Vec::new();
    for (accessor, lookup) in select_events(ctx, &target, flags, &NameFilter::Any) {
        objects.push(dotnet_vm_ops::vm_try!(create_runtime_event_obj(
            ctx, &accessor, &lookup, false
        )));
    }
    let element = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::ReflectionEventInfo));
    populate_reflection_array(ctx, objects, element.into())
}

pub fn handle_get_field<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let flags = ctx.pop_i32();
    let name_obj = ctx.pop_obj();
    let obj = ctx.pop_obj();

    let query = MemberQuery {
        name: NameFilter::exact(
            dotnet_vm_ops::vm_try!(string_from_heap_obj(name_obj)),
            flags,
        ),
        ..MemberQuery::all(MEMBER_TYPES_FIELD, flags)
    };
    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    // A field hides those of base types with the same name.
    let found = select_members(ctx, &target_type, &query).into_iter().next();
    push_member(ctx, found)
}

/// Pushes the wrapper of the only member a lookup by name found, or null.
fn push_member<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    member: Option<SelectedMember>,
) -> StepResult {
    let Some(member) = member else {
        ctx.push(StackValue::null());
        return StepResult::Continue;
    };
    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.reflection_push_canonical_on_miss(member.canonical_key(), 0) {
        return step;
    }
    let object = dotnet_vm_ops::vm_try!(member.object(ctx));
    ctx.push_obj(object);
    StepResult::Continue
}

const BINDING_FLAGS_IGNORE_CASE: i32 = 1;
const BINDING_FLAGS_DECLARED_ONLY: i32 = 2;
const BINDING_FLAGS_FLATTEN_HIERARCHY: i32 = 64;
const BINDING_FLAGS_INSTANCE: i32 = 4;
const BINDING_FLAGS_STATIC: i32 = 8;
const BINDING_FLAGS_PUBLIC: i32 = 16;
const BINDING_FLAGS_NON_PUBLIC: i32 = 32;

const MEMBER_TYPES_CONSTRUCTOR: i32 = 0x01;
const MEMBER_TYPES_EVENT: i32 = 0x02;
const MEMBER_TYPES_FIELD: i32 = 0x04;
const MEMBER_TYPES_METHOD: i32 = 0x08;
const MEMBER_TYPES_PROPERTY: i32 = 0x10;
const MEMBER_TYPES_TYPE_INFO: i32 = 0x20;
const MEMBER_TYPES_NESTED_TYPE: i32 = 0x80;
const MEMBER_TYPES_ALL: i32 = 0xBF;

#[derive(Clone)]
struct PropertyCandidate {
    name: String,
    getter: Option<MethodDescription>,
    setter: Option<MethodDescription>,
}

fn runtime_type_from_parameter<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    method: &MethodDescription,
    lookup: &GenericLookup,
    parameter: &ParameterType<dotnetdll::prelude::MethodType>,
) -> RuntimeType {
    match parameter {
        ParameterType::Value(t) => {
            ctx.reflection_make_runtime_type_for_method(method.clone(), lookup, t)
        }
        ParameterType::Ref(t) => RuntimeType::ByRef(Box::new(
            ctx.reflection_make_runtime_type_for_method(method.clone(), lookup, t),
        )),
        ParameterType::TypedReference => RuntimeType::TypedReference,
    }
}

fn property_accessor_descriptions(
    td: &TypeDescription,
    lookup: &GenericLookup,
    index: usize,
) -> (Option<MethodDescription>, Option<MethodDescription>) {
    let property = &td.definition().properties[index];

    let fallback_accessor = |prefix: &str| {
        let accessor_name = format!("{prefix}{}", property.name);
        td.definition()
            .methods
            .iter()
            .enumerate()
            .find_map(|(i, m)| {
                (m.name == accessor_name).then_some(MethodDescription::new(
                    *td,
                    lookup.clone(),
                    MethodMemberIndex::Method(i),
                ))
            })
    };

    let getter = if property.getter.is_some() {
        Some(MethodDescription::new(
            *td,
            lookup.clone(),
            MethodMemberIndex::PropertyGetter(index),
        ))
    } else {
        fallback_accessor("get_")
    };

    let setter = if property.setter.is_some() {
        Some(MethodDescription::new(
            *td,
            lookup.clone(),
            MethodMemberIndex::PropertySetter(index),
        ))
    } else {
        fallback_accessor("set_")
    };

    (getter, setter)
}

fn collect_property_candidates(
    td: &TypeDescription,
    lookup: &GenericLookup,
) -> Vec<PropertyCandidate> {
    if !td.definition().properties.is_empty() {
        return td
            .definition()
            .properties
            .iter()
            .enumerate()
            .map(|(index, property)| {
                let (getter, setter) = property_accessor_descriptions(td, lookup, index);
                PropertyCandidate {
                    name: property.name.to_string(),
                    getter,
                    setter,
                }
            })
            .collect();
    }

    let mut synthetic = std::collections::BTreeMap::<String, (Option<usize>, Option<usize>)>::new();
    for (index, method) in td.definition().methods.iter().enumerate() {
        if let Some(property_name) = method.name.strip_prefix("get_") {
            synthetic.entry(property_name.to_string()).or_default().0 = Some(index);
        } else if let Some(property_name) = method.name.strip_prefix("set_") {
            synthetic.entry(property_name.to_string()).or_default().1 = Some(index);
        }
    }

    synthetic
        .into_iter()
        .map(|(name, (getter_index, setter_index))| PropertyCandidate {
            name,
            getter: getter_index.map(|method_index| {
                MethodDescription::new(*td, lookup.clone(), MethodMemberIndex::Method(method_index))
            }),
            setter: setter_index.map(|method_index| {
                MethodDescription::new(*td, lookup.clone(), MethodMemberIndex::Method(method_index))
            }),
        })
        .collect()
}

fn property_signature_runtime_types<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    getter: Option<&MethodDescription>,
    setter: Option<&MethodDescription>,
    lookup: &GenericLookup,
) -> Option<(RuntimeType, Vec<RuntimeType>)> {
    if let Some(getter) = getter {
        let getter_sig = getter.signature();
        let return_type = getter_sig
            .return_type
            .1
            .as_ref()
            .map(|parameter| runtime_type_from_parameter(ctx, getter, lookup, parameter))
            .unwrap_or(RuntimeType::Void);
        let index_params = getter_sig
            .parameters
            .iter()
            .map(|parameter| runtime_type_from_parameter(ctx, getter, lookup, &parameter.1))
            .collect();
        return Some((return_type, index_params));
    }

    if let Some(setter) = setter {
        let setter_sig = setter.signature();
        let (value_parameter, index_parameters) = setter_sig.parameters.split_last()?;
        let return_type = runtime_type_from_parameter(ctx, setter, lookup, &value_parameter.1);
        let index_params = index_parameters
            .iter()
            .map(|parameter| runtime_type_from_parameter(ctx, setter, lookup, &parameter.1))
            .collect();
        return Some((return_type, index_params));
    }

    None
}

fn parse_runtime_type_array<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    types_obj: ObjectRef<'gc>,
) -> Result<Vec<RuntimeType>, VmError> {
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let type_objs = types_obj
        .try_as_vector(|v: &dotnet_value::object::Vector<'gc>| {
            v.object_ref_elements(&gc).collect::<Vec<_>>()
        })
        .map_err(VmError::from)?;

    let mut runtime_types = Vec::with_capacity(type_objs.len());
    for type_obj in type_objs {
        runtime_types.push(crate::common::resolve_runtime_type(ctx, type_obj)?);
    }

    Ok(runtime_types)
}

fn create_runtime_property_obj<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    declaring_runtime_type: &RuntimeType,
    property: &PropertyCandidate,
    lookup: &GenericLookup,
    owner_materialization: bool,
) -> Result<ObjectRef<'gc>, VmError> {
    #[cfg(not(feature = "multithreading"))]
    let _ = owner_materialization;
    let accessor = property.getter.clone().or_else(|| property.setter.clone());
    if let Some(accessor) = accessor.as_ref()
        && let Some(obj) = ctx.reflection_cached_accessor_member_obj(accessor, lookup)
    {
        return Ok(obj);
    }

    let property_type_runtime = property_signature_runtime_types(
        ctx,
        property.getter.as_ref(),
        property.setter.as_ref(),
        lookup,
    )
    .map(|(property_type, _)| property_type)
    .unwrap_or(RuntimeType::Object);

    let method_object = |ctx: &mut T, desc: MethodDescription| -> Result<ObjectRef<'gc>, VmError> {
        #[cfg(feature = "multithreading")]
        if owner_materialization {
            return crate::common::materialize_runtime_method_obj(ctx, desc, lookup.clone())
                .map_err(VmError::from);
        }
        Ok(crate::common::get_runtime_method_obj(
            ctx,
            desc,
            lookup.clone(),
        ))
    };
    let getter_obj = property
        .getter
        .clone()
        .map(|desc| method_object(ctx, desc))
        .transpose()?
        .unwrap_or(ObjectRef(None));
    let setter_obj = property
        .setter
        .clone()
        .map(|desc| method_object(ctx, desc))
        .transpose()?
        .unwrap_or(ObjectRef(None));

    let type_object = |ctx: &mut T, target: RuntimeType| -> Result<ObjectRef<'gc>, VmError> {
        #[cfg(feature = "multithreading")]
        if owner_materialization {
            return crate::common::materialize_runtime_type(ctx, target).map_err(VmError::from);
        }
        Ok(crate::common::get_runtime_type(ctx, target))
    };
    let declaring_type_obj = type_object(ctx, declaring_runtime_type.clone())?;
    let property_type_obj = type_object(ctx, property_type_runtime)?;

    let property_info_type = ctx.loader().corlib_wkt(WellKnown::SupportPropertyInfo)?;
    let property_info_instance = ctx.new_object(property_info_type)?;

    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let property_info_obj = ObjectRef::new(gc, HeapStorage::Obj(Box::new(property_info_instance)));
    ctx.register_new_object(&property_info_obj);
    #[cfg(all(feature = "multithreading", debug_assertions))]
    if owner_materialization {
        ctx.reflection_assert_canonical_owner(property_info_obj);
    }

    let name_obj = ObjectRef::new(gc, HeapStorage::Str(property.name.clone().into()));
    ctx.register_new_object(&name_obj);

    property_info_obj.as_object_mut(gc, |instance| {
        for (field, value) in [
            (
                ctx.loader()
                    .property_info_name_field(&instance.instance_storage, property_info_type)
                    .expect("validated DotnetRs.PropertyInfo name support slot"),
                name_obj,
            ),
            (
                ctx.loader()
                    .property_info_getter_field(&instance.instance_storage, property_info_type)
                    .expect("validated DotnetRs.PropertyInfo getter support slot"),
                getter_obj,
            ),
            (
                ctx.loader()
                    .property_info_setter_field(&instance.instance_storage, property_info_type)
                    .expect("validated DotnetRs.PropertyInfo setter support slot"),
                setter_obj,
            ),
            (
                ctx.loader()
                    .property_info_declaring_type_field(
                        &instance.instance_storage,
                        property_info_type,
                    )
                    .expect("validated DotnetRs.PropertyInfo declaring-type support slot"),
                declaring_type_obj,
            ),
            (
                ctx.loader()
                    .property_info_property_type_field(
                        &instance.instance_storage,
                        property_info_type,
                    )
                    .expect("validated DotnetRs.PropertyInfo property-type support slot"),
                property_type_obj,
            ),
        ] {
            // SAFETY: F1.GcHandleRooted — this mutation allocated the name and obtained the accessors and
            // type objects from the reflection cache. The new property wrapper traces each slot.
            unsafe { field.write_reference(value) };
        }
    });

    Ok(if let Some(accessor) = accessor {
        ctx.reflection_cache_accessor_member_obj(accessor, lookup.clone(), property_info_obj)
    } else {
        property_info_obj
    })
}

/// Materialize a complete property wrapper and its reflection-object dependencies in the
/// canonical service arena, without managed execution or recursive service requests.
#[cfg(feature = "multithreading")]
fn materialize_runtime_property_obj<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    accessor: MethodDescription,
    lookup: GenericLookup,
) -> Result<ObjectRef<'gc>, VmError> {
    if let Some(object) = ctx.reflection_cached_accessor_member_obj(&accessor, &lookup) {
        return Ok(object);
    }
    let declaring_type = accessor.parent;
    let declaring_runtime_type = if lookup.type_generics.is_empty() {
        crate::common::declaring_type_for_definition(ctx, declaring_type)
    } else {
        let arguments = lookup
            .type_generics
            .iter()
            .map(|argument| {
                dotnet_types::runtime::runtime_type_from_concrete(ctx.loader().as_ref(), argument)
                    .ok_or_else(|| {
                        dotnet_types::error::ExecutionError::InternalError(
                            "unresolvable property declaring type argument".into(),
                        )
                        .into()
                    })
            })
            .collect::<Result<Vec<_>, VmError>>()?;
        RuntimeType::Generic(declaring_type, arguments)
    };
    let Some(property) = collect_property_candidates(&declaring_type, &lookup)
        .into_iter()
        .find(|property| {
            property.getter.as_ref() == Some(&accessor)
                || property.setter.as_ref() == Some(&accessor)
        })
    else {
        return Err(dotnet_types::error::ExecutionError::InternalError(
            "property accessor is absent from its declaring type".into(),
        )
        .into());
    };
    create_runtime_property_obj(ctx, &declaring_runtime_type, &property, &lookup, true)
}

#[cfg(feature = "multithreading")]
pub fn materialize_runtime_accessor_member_obj<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    accessor: MethodDescription,
    lookup: GenericLookup,
) -> Result<ObjectRef<'gc>, VmError> {
    if matches!(accessor.method_member_index, MethodMemberIndex::EventAdd(_)) {
        create_runtime_event_obj(ctx, &accessor, &lookup, true)
    } else {
        materialize_runtime_property_obj(ctx, accessor, lookup)
    }
}

pub fn handle_get_property_impl<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let _modifiers = ctx.pop();
    let types_obj = ctx.pop_obj();
    let return_type_obj = ctx.pop_obj();
    let _binder = ctx.pop();
    let flags = ctx.pop_i32();
    let name_obj = ctx.pop_obj();
    let obj = ctx.pop_obj();

    let query = MemberQuery {
        name: NameFilter::exact(
            dotnet_vm_ops::vm_try!(string_from_heap_obj(name_obj)),
            flags,
        ),
        ..MemberQuery::all(MEMBER_TYPES_PROPERTY, flags)
    };

    let expected_return_type = if return_type_obj.0.is_some() {
        Some(dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(
            ctx,
            return_type_obj,
        )))
    } else {
        None
    };

    let expected_index_types = if types_obj.0.is_some() {
        Some(dotnet_vm_ops::vm_try!(parse_runtime_type_array(
            ctx, types_obj
        )))
    } else {
        None
    };

    let target_type = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, obj));
    let found = select_members(ctx, &target_type, &query)
        .into_iter()
        .find(|member| {
            let SelectedMember::Property(_, property, lookup) = member else {
                return false;
            };
            property_signature_runtime_types(
                ctx,
                property.getter.as_ref(),
                property.setter.as_ref(),
                lookup,
            )
            .is_some_and(|(property_type, index_types)| {
                expected_return_type
                    .as_ref()
                    .is_none_or(|expected| *expected == property_type)
                    && expected_index_types
                        .as_ref()
                        .is_none_or(|expected| *expected == index_types)
            })
        });
    push_member(ctx, found)
}
