use crate::ReflectionIntrinsicHost;
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    TypeDescription, WellKnown,
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    runtime::{RuntimeType, runtime_type_from_concrete},
};
use dotnet_value::{
    CLRString, StackValue,
    object::{CTSValue, HeapStorage, ObjectRef},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::SupportSlotOps;
use dotnet_vm_ops::effects::{
    NativeFailure, NativeInvocation, NativeOperandView, NativeResult, NativeSelection, VmEffects,
};
use dotnetdll::prelude::Constant;

#[dotnet_intrinsic("void System.RuntimeFieldHandle::.ctor(IntPtr)")]
pub fn intrinsic_runtime_field_handle_from_int_ptr<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_isize();
    let handle_type =
        dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeFieldHandle));
    let pointer = match ctx.pop() {
        StackValue::ManagedPtr(pointer) => pointer,
        value => {
            let message = format!("Invalid RuntimeFieldHandle receiver on stack: {value:?}.");
            return ctx.throw_by_name_with_message("System.InvalidCastException", &message);
        }
    };
    if value == 0 {
        return ctx.throw_by_name_with_message(
            "System.ArgumentNullException",
            "Value cannot be null. (Parameter 'Invalid handle.')",
        );
    }
    let Some(index) = usize::try_from(value)
        .ok()
        .and_then(|value| value.checked_sub(1))
    else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "The RuntimeFieldHandle value is not valid in this runtime.",
        );
    };
    let Some((field, lookup)) = ctx.reflection_runtime_field_try_by_index(index) else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "The RuntimeFieldHandle value is not valid in this runtime.",
        );
    };
    let field_object = crate::common::get_runtime_field_obj(ctx, field, lookup);
    let handle = dotnet_vm_ops::vm_try!(ctx.new_object(handle_type));
    let field = ctx
        .loader()
        .rfh_value_field(&handle.instance_storage, handle_type)
        .expect("validated RuntimeFieldHandle support slot");
    // SAFETY: F1.GcHandleRooted — The reflected field object is live in the current mutation, and
    // the new RuntimeFieldHandle is traced when placed on the evaluation stack.
    unsafe { field.write_reference(field_object) };
    let layout = dotnet_vm_ops::vm_try!(ctx.type_layout(ConcreteType::from(handle_type)));
    // SAFETY: F2.DescriptorMatchesEcmaLayout; F10.RawMemoryAccessValid — `pointer` is the
    // by-reference `this` argument for RuntimeFieldHandle::.ctor, and the complete value is written
    // with the resolved layout of that exact support type.
    unsafe {
        dotnet_vm_ops::vm_try!(ctx.write_unaligned(
            pointer.origin().clone(),
            dotnet_vm_ops::vm_try!(pointer.byte_offset()),
            StackValue::ValueType(Box::new(handle)),
            &layout,
        ));
    }
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static System.IntPtr System.RuntimeFieldHandle::ToIntPtr(System.RuntimeFieldHandle)"
)]
pub fn intrinsic_runtime_field_handle_to_int_ptr<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let handle = ctx.pop_value_type();
    let handle_type =
        dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeFieldHandle));
    let field = ctx
        .loader()
        .rfh_value_field(&handle.instance_storage, handle_type)
        .expect("validated RuntimeFieldHandle support slot");
    // SAFETY: F1.GcHandleRooted — The field handle comes from the current execution context, and
    // its traced ObjectRef slot retains the reflected field.
    let field_object = unsafe { field.read_reference() };
    if field_object.0.is_none() {
        ctx.push_isize(0);
    } else {
        let (field, lookup) =
            dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, field_object));
        let token = ctx
            .reflection_runtime_field_index_get_or_insert(field, lookup)
            .checked_add(1)
            .expect("runtime field handle token space exhausted");
        ctx.push_isize(token as isize);
    }
    StepResult::Continue
}

#[dotnet_intrinsic("bool DotnetRs.FieldInfo::IsMetadataDefined(System.Type, bool)")]
pub fn intrinsic_field_info_is_defined<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _inherit = ctx.pop_i32();
    let attribute_type_obj = ctx.pop_obj();
    let this = ctx.pop_obj();
    let attribute_filter = dotnet_vm_ops::vm_try!(crate::common::resolve_attribute_filter(
        ctx,
        attribute_type_obj
    ));
    let (field, _) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, this));
    let attrs = dotnet_vm_ops::vm_try!(crate::types::collect_field_custom_attributes(
        ctx,
        field,
        attribute_filter
    ));
    ctx.push_i32(if attrs.is_empty() { 0 } else { 1 });
    StepResult::Continue
}

#[dotnet_intrinsic("object[] DotnetRs.FieldInfo::GetMetadataAttributes(bool)")]
pub fn intrinsic_field_info_get_custom_attributes_bool<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _inherit = ctx.pop_i32();
    let this = ctx.pop_obj();
    let (field, _) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, this));
    let attrs = dotnet_vm_ops::vm_try!(crate::types::collect_field_custom_attributes(
        ctx, field, None
    ));
    let object_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Object));
    crate::types::populate_reflection_array(ctx, attrs, ConcreteType::from(object_type))
}

#[dotnet_intrinsic("object[] DotnetRs.FieldInfo::GetMetadataAttributes(System.Type, bool)")]
pub fn intrinsic_field_info_get_custom_attributes_typed<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _inherit = ctx.pop_i32();
    let attribute_type_obj = ctx.pop_obj();
    let this = ctx.pop_obj();
    let attribute_filter = dotnet_vm_ops::vm_try!(crate::common::resolve_attribute_filter(
        ctx,
        attribute_type_obj
    ));
    let (field, _) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, this));
    let attrs = dotnet_vm_ops::vm_try!(crate::types::collect_field_custom_attributes(
        ctx,
        field,
        attribute_filter
    ));
    let object_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Object));
    crate::types::populate_reflection_array(ctx, attrs, ConcreteType::from(object_type))
}

#[dotnet_intrinsic("string DotnetRs.FieldInfo::GetName()")]
pub fn intrinsic_field_info_get_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let obj_ref = ctx.pop_obj();
    let (field, _) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, obj_ref));
    ctx.push_string(field.field().name.clone().into());
    StepResult::Continue
}

/// Resolve the type represented by a field accessor without consuming its receiver.
pub fn runtime_field_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    receiver: ObjectRef<'gc>,
    declaring: bool,
) -> Result<RuntimeType, dotnet_types::error::VmError> {
    let (field, lookup) = crate::common::resolve_runtime_field(ctx, receiver)?;
    if declaring {
        let arity = field.parent.definition().generic_parameters.len();
        if arity != 0
            && lookup.type_generics.len() >= arity
            && let Some(args) = lookup.type_generics[..arity]
                .iter()
                .map(|arg| runtime_type_from_concrete(ctx.loader().as_ref(), arg))
                .collect::<Option<Vec<_>>>()
        {
            return Ok(RuntimeType::Generic(field.parent, args));
        }
        return Ok(crate::common::declaring_type_for_definition(
            ctx,
            field.parent,
        ));
    }
    let field_type: dotnetdll::prelude::MethodType = field.field().return_type.clone().into();
    Ok(lookup
        .make_concrete(
            field.resolution(),
            field_type.clone(),
            ctx.loader().as_ref(),
        )
        .ok()
        .and_then(|concrete| runtime_type_from_concrete(ctx.loader().as_ref(), &concrete))
        .unwrap_or_else(|| {
            ctx.reflection_make_runtime_type_for_member(field.parent, &field_type, &lookup)
        }))
}

fn field_type_select<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    declaring: bool,
) -> NativeSelection {
    if !ctx.reflection_type_requires_homing() {
        return NativeSelection::Fallback;
    }
    let StackValue::ObjectRef(receiver) = operands.peek_at(0) else {
        return NativeSelection::Fallback;
    };
    let Ok(target) = runtime_field_type(ctx, receiver, declaring) else {
        return NativeSelection::Fallback;
    };
    if ctx.reflection_cached_runtime_type(&target).is_some() {
        return NativeSelection::Fallback;
    }
    NativeSelection::Async(NativeInvocation {
        start: 0,
        length: 0,
        parameter_count: 0,
    })
}

pub fn declaring_type_select<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    _: &MethodDescription,
    _: &GenericLookup,
) -> NativeSelection {
    field_type_select(ctx, operands, true)
}
pub fn field_type_selector<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    _: &MethodDescription,
    _: &GenericLookup,
) -> NativeSelection {
    field_type_select(ctx, operands, false)
}

fn field_type_fallback<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    declaring: bool,
) -> StepResult {
    let receiver = ctx.pop_obj();
    let target = dotnet_vm_ops::vm_try!(runtime_field_type(ctx, receiver, declaring));
    let object = crate::common::get_runtime_type(ctx, target);
    ctx.push_obj(object);
    StepResult::Continue
}
pub fn declaring_type_fallback<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    field_type_fallback(ctx, true)
}
pub fn field_type_fallback_handler<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _: MethodDescription,
    _: &GenericLookup,
) -> StepResult {
    field_type_fallback(ctx, false)
}

#[cfg(feature = "multithreading")]
async fn field_type_async(mut fx: VmEffects, declaring: bool) -> NativeResult {
    let (receiver, target) = {
        let mut vm = fx.vm().await?;
        let receiver = vm.pop_object()?;
        let target =
            vm.with(|region| region.reflection_field_type_target(&receiver, declaring))??;
        (receiver, target)
    };
    let result = fx
        .await_canonical(dotnet_vm_ops::effects::CanonicalKey::Type(target))
        .await?;
    fx.vm()
        .await?
        .push_value(dotnet_vm_ops::effects::NativeValue::Value(result))?;
    drop(receiver);
    Ok(())
}

#[dotnet_intrinsic("System.Type DotnetRs.FieldInfo::GetDeclaringType()", select = declaring_type_select, fallback = declaring_type_fallback)]
pub async fn declaring_type_async(fx: VmEffects) -> NativeResult {
    #[cfg(feature = "multithreading")]
    {
        field_type_async(fx, true).await
    }
    #[cfg(not(feature = "multithreading"))]
    {
        let _ = fx;
        unreachable!("single-threaded field accessor does not suspend")
    }
}

#[dotnet_intrinsic("System.Type DotnetRs.FieldInfo::GetFieldType()", select = field_type_selector, fallback = field_type_fallback_handler)]
pub async fn field_type_access_async(fx: VmEffects) -> NativeResult {
    #[cfg(feature = "multithreading")]
    {
        field_type_async(fx, false).await
    }
    #[cfg(not(feature = "multithreading"))]
    {
        let _ = fx;
        unreachable!("single-threaded field accessor does not suspend")
    }
}

fn push_boxed_constant<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    type_handle: WellKnown,
    value: StackValue<'gc>,
) -> StepResult {
    let t = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(type_handle));
    let boxed = dotnet_vm_ops::vm_try!(ctx.box_value(&ConcreteType::from(t), value));
    ctx.push_obj(boxed);
    StepResult::Continue
}

#[dotnet_intrinsic("object DotnetRs.FieldInfo::GetRawConstantValue()")]
pub fn intrinsic_field_info_get_raw_constant_value<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    const INVALID_OPERATION_MESSAGE: &str =
        "Operation is not valid due to the current state of the object.";

    let obj_ref = ctx.pop_obj();
    let (field, _) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, obj_ref));
    let field_def = field.field();

    if !field_def.literal {
        return ctx.throw_by_name_with_message(
            "System.InvalidOperationException",
            INVALID_OPERATION_MESSAGE,
        );
    }

    let Some(constant) = field_def.default.as_ref() else {
        return ctx.throw_by_name_with_message(
            "System.InvalidOperationException",
            INVALID_OPERATION_MESSAGE,
        );
    };

    push_raw_constant(ctx, constant)
}

pub(crate) fn push_raw_constant<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    constant: &Constant,
) -> StepResult {
    match constant {
        Constant::Boolean(v) => {
            push_boxed_constant(ctx, WellKnown::Boolean, StackValue::Int32(i32::from(*v)))
        }
        Constant::Char(v) => {
            push_boxed_constant(ctx, WellKnown::Char, StackValue::Int32(*v as i32))
        }
        Constant::Int8(v) => {
            push_boxed_constant(ctx, WellKnown::SByte, StackValue::Int32(*v as i32))
        }
        Constant::UInt8(v) => {
            push_boxed_constant(ctx, WellKnown::Byte, StackValue::Int32(*v as i32))
        }
        Constant::Int16(v) => {
            push_boxed_constant(ctx, WellKnown::Int16, StackValue::Int32(*v as i32))
        }
        Constant::UInt16(v) => {
            push_boxed_constant(ctx, WellKnown::UInt16, StackValue::Int32(*v as i32))
        }
        Constant::Int32(v) => push_boxed_constant(ctx, WellKnown::Int32, StackValue::Int32(*v)),
        Constant::UInt32(v) => {
            push_boxed_constant(ctx, WellKnown::UInt32, StackValue::NativeInt(*v as isize))
        }
        Constant::Int64(v) => push_boxed_constant(ctx, WellKnown::Int64, StackValue::Int64(*v)),
        Constant::UInt64(v) => {
            push_boxed_constant(ctx, WellKnown::UInt64, StackValue::Int64(*v as i64))
        }
        Constant::Float32(v) => {
            push_boxed_constant(ctx, WellKnown::Single, StackValue::NativeFloat((*v).into()))
        }
        Constant::Float64(v) => {
            push_boxed_constant(ctx, WellKnown::Double, StackValue::NativeFloat(*v))
        }
        Constant::String(chars) => {
            ctx.push_string(CLRString::new(chars.clone()));
            StepResult::Continue
        }
        Constant::Null => {
            ctx.push(StackValue::null());
            StepResult::Continue
        }
    }
}

pub fn field_access_select<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    method: &MethodDescription,
    _generics: &GenericLookup,
) -> NativeSelection {
    let count = method.signature().parameters.len();
    let StackValue::ObjectRef(this) = operands.peek_at(count) else {
        return NativeSelection::Fallback;
    };
    match crate::common::resolve_runtime_field(ctx, this) {
        Ok((field, _)) if field.field().static_member && !field.field().literal => {
            NativeSelection::Async(NativeInvocation {
                start: 0,
                length: 0,
                parameter_count: count,
            })
        }
        _ => NativeSelection::Fallback,
    }
}

#[dotnet_intrinsic("object DotnetRs.FieldInfo::GetValue(object)", select = field_access_select, fallback = intrinsic_field_info_get_value)]
pub async fn static_field_get(fx: VmEffects) -> NativeResult {
    static_field_access(fx).await
}

#[dotnet_intrinsic("void DotnetRs.FieldInfo::SetValue(object, object, System.Reflection.BindingFlags, System.Reflection.Binder, System.Globalization.CultureInfo)", select = field_access_select, fallback = intrinsic_field_info_set_value)]
pub async fn static_field_set(fx: VmEffects) -> NativeResult {
    static_field_access(fx).await
}

async fn static_field_access(mut fx: VmEffects) -> NativeResult {
    let (field, lookup, _pointer_type, value) = fx
        .vm()
        .await?
        .with(|region| region.reflection_static_target())??;
    match fx.ensure_initialized(field.parent, lookup.clone()).await {
        Ok(()) => {}
        Err(NativeFailure::Managed(inner)) => {
            let wrapper = fx
                .vm()
                .await?
                .with(|region| region.wrap_reflection_failure(&inner))??;
            return Err(NativeFailure::Managed(wrapper));
        }
        Err(error) => return Err(error),
    }
    let pointer_wrapper = if value.is_none() {
        match _pointer_type {
            #[cfg(feature = "multithreading")]
            Some(pointer_type) => Some(
                fx.await_canonical(dotnet_vm_ops::effects::CanonicalKey::Type(pointer_type))
                    .await?,
            ),
            _ => None,
        }
    } else {
        None
    };
    fx.vm().await?.reflection_static_complete(
        &field,
        &lookup,
        value.as_ref(),
        pointer_wrapper.as_ref(),
    )
}

/// Complete a static access only after the initializer effect has returned.
pub fn complete_static_field<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    field: &FieldDescription,
    lookup: &GenericLookup,
    value: Option<StackValue<'gc>>,
    pointer_wrapper: Option<ObjectRef<'gc>>,
) -> StepResult {
    let field_type: dotnetdll::prelude::MethodType = field.field().return_type.clone().into();
    let concrete = dotnet_vm_ops::vm_try!(lookup.make_concrete(
        field.resolution(),
        field_type,
        ctx.loader().as_ref()
    ));
    if let Some(value) = value {
        if field.field().init_only && ctx.reflection_static_initialized(field, lookup) {
            return ctx.throw_by_name_with_message(
                "System.FieldAccessException",
                "Cannot set a static init-only field after initialization.",
            );
        }
        let value_type = concrete.is_value_type(ctx.loader().as_ref());
        let is_pointer = matches!(
            concrete.get(),
            dotnetdll::prelude::BaseType::ValuePointer(..)
        );
        let value = if (value_type || is_pointer)
            && matches!(value, StackValue::ObjectRef(ObjectRef(None)))
        {
            None
        } else if is_pointer {
            Some(dotnet_vm_ops::vm_try!(unbox_reflection_pointer(value)))
        } else if value_type {
            Some(dotnet_vm_ops::vm_try!(coerce_field_set_value_argument(
                ctx, value, &concrete
            )))
        } else {
            Some(value)
        };
        dotnet_vm_ops::vm_try!(ctx.reflection_static_write(field, lookup, value));
    } else {
        // String.Empty is supplied by the same canonical-string seam as ldsfld, not by
        // CoreLib's static storage.
        if field.field().name == "Empty"
            && ctx.loader().corlib_wkt(WellKnown::String).ok().as_ref() == Some(&field.parent)
        {
            ctx.push_empty_string();
            return StepResult::Continue;
        }
        let value = dotnet_vm_ops::vm_try!(ctx.reflection_static_read(field, lookup));
        if matches!(
            concrete.get(),
            dotnetdll::prelude::BaseType::ValuePointer(..)
        ) {
            let StackValue::NativeInt(word) = value else {
                return StepResult::internal_error("invalid static pointer value");
            };
            let boxed = dotnet_vm_ops::vm_try!(match pointer_wrapper {
                Some(ty) => box_pointer_with_type(ctx, ty, &word.to_ne_bytes()),
                None => box_reflection_pointer(ctx, &concrete, &word.to_ne_bytes()),
            });
            ctx.push_obj(boxed);
        } else if let StackValue::ObjectRef(obj) = value {
            ctx.push_obj(obj);
        } else {
            let boxed = dotnet_vm_ops::vm_try!(ctx.box_value(&concrete, value));
            ctx.push_obj(boxed);
        }
    }
    StepResult::Continue
}

/// `FieldInfo.GetValue(obj)` boxes literal constants and instance fields.
/// Unlike `GetRawConstantValue`, which returns the boxed underlying primitive,
/// `GetValue` boxes constants as the field's declared type, so an enum member
/// yields a boxed value of the enum type.
pub fn intrinsic_field_info_get_value<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    // Argument layout: `this` (FieldInfo), then `obj`. Pop in reverse order.
    let obj = ctx.pop();
    let this = ctx.pop_obj();
    let (field, lookup) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, this));
    let field_def = field.field();

    if !field_def.literal {
        if field_def.static_member {
            return ctx.throw_by_name_with_message(
                "System.NotImplementedException",
                "Static reflection requires native dispatch.",
            );
        }
        let StackValue::ObjectRef(target_obj) = obj else {
            return ctx.throw_by_name_with_message(
                "System.ArgumentException",
                "FieldInfo.GetValue requires an object instance for instance fields.",
            );
        };

        let field_type: dotnetdll::prelude::MethodType = field_def.return_type.clone().into();
        let concrete_field_type = dotnet_vm_ops::vm_try!(lookup.make_concrete(
            field.resolution(),
            field_type,
            ctx.loader().as_ref(),
        ));
        let field_bytes = dotnet_vm_ops::vm_try!(read_instance_field_bytes(
            target_obj,
            field.parent,
            field_def.name.as_ref(),
        ));
        if matches!(
            concrete_field_type.get(),
            dotnetdll::prelude::BaseType::ValuePointer(..)
        ) {
            #[cfg(feature = "multithreading")]
            if let Some(target) =
                runtime_type_from_concrete(ctx.loader().as_ref(), &concrete_field_type)
                && let Some(step) = ctx.reflection_box_pointer_on_miss(target, &field_bytes)
            {
                return step;
            }
            let boxed = dotnet_vm_ops::vm_try!(box_reflection_pointer(
                ctx,
                &concrete_field_type,
                &field_bytes
            ));
            ctx.push_obj(boxed);
            return StepResult::Continue;
        }
        let value = dotnet_vm_ops::vm_try!(
            ctx.read_cts_value(&concrete_field_type, &field_bytes)
                .map(|value| value.into_stack())
        );

        if let StackValue::ObjectRef(obj) = value {
            ctx.push_obj(obj);
        } else {
            let boxed = dotnet_vm_ops::vm_try!(ctx.box_value(&concrete_field_type, value));
            ctx.push_obj(boxed);
        }
        return StepResult::Continue;
    }

    let Some(constant) = field_def.default.as_ref() else {
        return ctx.throw_by_name_with_message(
            "System.InvalidOperationException",
            "Operation is not valid due to the current state of the object.",
        );
    };

    match constant {
        Constant::String(chars) => {
            ctx.push_string(CLRString::new(chars.clone()));
            StepResult::Continue
        }
        Constant::Null => {
            ctx.push(StackValue::null());
            StepResult::Continue
        }
        _ => {
            let value = crate::common::constant_to_stack_value(constant)
                .expect("non-string/null constant must produce a stack value");
            // Box as the field's declared type (the enum type for enum members).
            let field_type: dotnetdll::prelude::MethodType = field_def.return_type.clone().into();
            let field_ct = dotnet_vm_ops::vm_try!(ctx.make_concrete(&field_type));
            let boxed = dotnet_vm_ops::vm_try!(ctx.box_value(&field_ct, value));
            ctx.push_obj(boxed);
            StepResult::Continue
        }
    }
}

pub fn intrinsic_field_info_set_value<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    // Argument layout: `this` (FieldInfo), then `obj`, `value`, `invokeAttr`, `binder`, `culture`.
    // Pop in reverse order.
    let _culture = ctx.pop();
    let _binder = ctx.pop();
    let _invoke_attr = ctx.pop_i32();
    let value = ctx.pop();
    let obj = ctx.pop();
    let this = ctx.pop_obj();

    let (field, lookup) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, this));
    let field_def = field.field();

    if field_def.literal {
        return ctx.throw_by_name_with_message(
            "System.FieldAccessException",
            "Cannot set a literal field.",
        );
    }

    if field_def.static_member {
        return ctx.throw_by_name_with_message(
            "System.NotImplementedException",
            "Static reflection requires native dispatch.",
        );
    }

    let StackValue::ObjectRef(target_obj) = obj else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "FieldInfo.SetValue requires an object instance for instance fields.",
        );
    };

    if target_obj.0.is_none() {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "FieldInfo.SetValue requires a non-null object instance for instance fields.",
        );
    }

    let field_type: dotnetdll::prelude::MethodType = field_def.return_type.clone().into();
    let concrete_field_type = dotnet_vm_ops::vm_try!(lookup.make_concrete(
        field.resolution(),
        field_type,
        ctx.loader().as_ref(),
    ));

    let field_is_value_type = concrete_field_type.is_value_type(ctx.loader().as_ref());
    let writes_default_zero =
        field_is_value_type && matches!(value, StackValue::ObjectRef(ObjectRef(None)));

    if writes_default_zero {
        dotnet_vm_ops::vm_try!(write_instance_field_value(
            target_obj,
            field.parent,
            field_def.name.as_ref(),
            None,
        ));
        return StepResult::Continue;
    }

    let value = if matches!(
        concrete_field_type.get(),
        dotnetdll::prelude::BaseType::ValuePointer(..)
    ) {
        dotnet_vm_ops::vm_try!(unbox_reflection_pointer(value))
    } else if field_is_value_type {
        dotnet_vm_ops::vm_try!(coerce_field_set_value_argument(
            ctx,
            value,
            &concrete_field_type,
        ))
    } else {
        value
    };

    let cts_value = dotnet_vm_ops::vm_try!(ctx.new_cts_value(&concrete_field_type, value));
    dotnet_vm_ops::vm_try!(write_instance_field_value(
        target_obj,
        field.parent,
        field_def.name.as_ref(),
        Some(&cts_value),
    ));

    StepResult::Continue
}

/// Build a `System.Reflection.Pointer` box (`_ptr`, `_ptrType`) for a pointer-typed field,
/// as `Pointer.Box` would.
fn box_reflection_pointer<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    field_type: &ConcreteType,
    word: &[u8],
) -> Result<ObjectRef<'gc>, dotnet_types::error::VmError> {
    let runtime_type =
        runtime_type_from_concrete(ctx.loader().as_ref(), field_type).ok_or_else(|| {
            dotnet_types::error::ExecutionError::InternalError("unresolvable pointer type".into())
        })?;
    let type_obj = crate::common::get_runtime_type(ctx, runtime_type);
    box_pointer_with_type(ctx, type_obj, word)
}

pub fn box_pointer_with_type<'gc>(
    ctx: &mut impl ReflectionIntrinsicHost<'gc>,
    type_obj: ObjectRef<'gc>,
    word: &[u8],
) -> Result<ObjectRef<'gc>, dotnet_types::error::VmError> {
    let pointer_td = ctx.loader().corlib_type("System.Reflection.Pointer")?;
    let object = ctx.new_object(pointer_td)?;
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let obj_ref = ctx.alloc_obj_ref(gc, object);
    obj_ref.as_object_mut(gc, |instance| {
        instance
            .instance_storage
            .get_field_mut_local(pointer_td, "_ptr")
            .copy_from_slice(word);
        type_obj.write(
            &mut instance
                .instance_storage
                .get_field_mut_local(pointer_td, "_ptrType"),
        );
    });
    Ok(obj_ref)
}

/// `FieldInfo.SetValue` passes a `System.Reflection.Pointer` box for pointer-typed fields;
/// replace it with the native word it carries (its `_ptr` field).
fn unbox_reflection_pointer<'gc>(
    value: StackValue<'gc>,
) -> Result<StackValue<'gc>, dotnet_types::error::ExecutionError> {
    let StackValue::ObjectRef(obj) = value else {
        return Ok(value);
    };
    if obj.0.is_none() {
        return Ok(value);
    }
    let description = obj.as_heap_storage(|storage| match storage {
        HeapStorage::Obj(o) => Some(o.description),
        _ => None,
    });
    let Some(description) = description else {
        return Ok(value);
    };
    if !description.has_type_name("System.Reflection.Pointer") {
        return Ok(value);
    }
    let bytes = read_instance_field_bytes(obj, description, "_ptr")?;
    let word: [u8; size_of::<usize>()] = bytes.as_slice().try_into().map_err(|_| {
        dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "pointer-sized _ptr field",
            actual: "other size".into(),
        }
    })?;
    Ok(StackValue::NativeInt(usize::from_ne_bytes(word) as isize))
}

fn coerce_field_set_value_argument<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    value: StackValue<'gc>,
    field_type: &ConcreteType,
) -> Result<StackValue<'gc>, dotnet_types::error::VmError> {
    let StackValue::ObjectRef(value_obj) = value else {
        return Ok(value);
    };

    let Some(_) = value_obj.0 else {
        return Ok(value);
    };

    let boxed_value = value_obj.as_heap_storage(|storage| match storage {
        HeapStorage::Boxed(obj) => Ok(obj
            .instance_storage
            .with_data(|data| ctx.read_cts_value(field_type, data))),
        HeapStorage::Obj(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "boxed value type",
            actual: "object".into(),
        }),
        HeapStorage::Vec(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "boxed value type",
            actual: "vector".into(),
        }),
        HeapStorage::Str(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "boxed value type",
            actual: "string".into(),
        }),
        HeapStorage::Opaque(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "boxed value type",
            actual: "VM state".into(),
        }),
    });

    match boxed_value {
        Ok(Ok(v)) => Ok(v.into_stack()),
        Ok(Err(e)) => Err(e.into()),
        Err(e) => Err(e.into()),
    }
}

fn read_instance_field_bytes(
    target_obj: ObjectRef<'_>,
    field_parent: TypeDescription,
    field_name: &str,
) -> Result<Vec<u8>, dotnet_types::error::ExecutionError> {
    target_obj.try_as_heap_storage(|storage| match storage {
        HeapStorage::Obj(instance) | HeapStorage::Boxed(instance) => Ok(instance
            .instance_storage
            .get_field_local(field_parent, field_name)
            .to_vec()),
        HeapStorage::Vec(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "object with fields",
            actual: "Vector".into(),
        }),
        HeapStorage::Str(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "object with fields",
            actual: "String".into(),
        }),
        HeapStorage::Opaque(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "object with fields",
            actual: "VM state".into(),
        }),
    })?
}

fn write_instance_field_value<'gc>(
    target_obj: ObjectRef<'gc>,
    field_parent: TypeDescription,
    field_name: &str,
    value: Option<&CTSValue<'gc>>,
) -> Result<(), dotnet_types::error::ExecutionError> {
    target_obj.try_as_heap_storage(|storage| match storage {
        HeapStorage::Obj(instance) | HeapStorage::Boxed(instance) => {
            let mut field_data = instance
                .instance_storage
                .get_field_mut_local(field_parent, field_name);

            if let Some(value) = value {
                value.write(&mut field_data);
            } else {
                field_data.fill(0);
            }

            Ok(())
        }
        HeapStorage::Vec(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "object with fields",
            actual: "Vector".into(),
        }),
        HeapStorage::Str(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "object with fields",
            actual: "String".into(),
        }),
        HeapStorage::Opaque(_) => Err(dotnet_types::error::ExecutionError::TypeMismatch {
            expected: "object with fields",
            actual: "VM state".into(),
        }),
    })?
}

#[dotnet_intrinsic(
    "static System.Reflection.FieldInfo System.Reflection.FieldInfo::GetFieldFromHandle(System.RuntimeFieldHandle)"
)]
#[dotnet_intrinsic(
    "static System.Reflection.FieldInfo System.Reflection.FieldInfo::GetFieldFromHandle(System.RuntimeFieldHandle, System.RuntimeTypeHandle)"
)]
pub fn intrinsic_field_info_get_field_from_handle<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    // The handle already holds the field object, which carries its own generic instantiation,
    // so the declaring-type overload has nothing left to resolve.
    if method.signature().parameters.len() == 2 {
        let _declaring_type = ctx.pop_value_type();
    }
    let handle = ctx.pop_value_type();

    let handle_type =
        dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeFieldHandle));
    let field = ctx
        .loader()
        .rfh_value_field(&handle.instance_storage, handle_type)
        .expect("validated RuntimeFieldHandle support slot");
    // SAFETY: F1.GcHandleRooted — The field handle comes from the current execution context, and
    // its traced ObjectRef slot retains the reflected field.
    let field_obj = unsafe { field.read_reference() };
    if field_obj.0.is_none() {
        return ctx.throw_by_name_with_message("System.ArgumentException", "Invalid handle.");
    }

    ctx.push_obj(field_obj);
    StepResult::Continue
}

#[dotnet_intrinsic("System.RuntimeFieldHandle DotnetRs.FieldInfo::GetFieldHandle()")]
pub fn intrinsic_field_info_get_field_handle<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let obj_ref = ctx.pop_obj();

    let rfh = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::RuntimeFieldHandle));
    let instance = dotnet_vm_ops::vm_try!(ctx.new_object(rfh));
    let field = ctx
        .loader()
        .rfh_value_field(&instance.instance_storage, rfh)
        .expect("validated RuntimeFieldHandle support slot");
    // SAFETY: F1.GcHandleRooted — The reflected field object is live in the current mutation, and
    // the new RuntimeFieldHandle is traced when placed on the evaluation stack.
    unsafe { field.write_reference(obj_ref) };

    ctx.push(StackValue::ValueType(Box::new(instance)));
    StepResult::Continue
}

/// `DotnetRs.FieldInfo.GetFieldAttributes()` — returns the `System.Reflection.FieldAttributes`
/// flags value for the field. These flags are defined in ECMA-335 §II.23.1.5.
#[dotnet_intrinsic(
    "valuetype System.Reflection.FieldAttributes DotnetRs.FieldInfo::GetFieldAttributes()"
)]
pub fn intrinsic_field_info_get_field_attributes<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let obj_ref = ctx.pop_obj();
    let (field, _) = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_field(ctx, obj_ref));
    let field_def = field.field();

    // Reconstruct FieldAttributes flags from the field's metadata bits.
    // Accessibility bits occupy positions 0–2 (field-access mask = 0x07).
    let mut flags = field_def.accessibility.to_mask() as i32;

    if field_def.static_member {
        flags |= 0x10; // FieldAttributes.Static
    }
    if field_def.init_only {
        flags |= 0x20; // FieldAttributes.InitOnly
    }
    if field_def.literal {
        flags |= 0x40; // FieldAttributes.Literal
        flags |= 0x8000; // FieldAttributes.HasDefault (literals always have a default value)
    }
    if field_def.default.is_some() && !field_def.literal {
        flags |= 0x8000; // FieldAttributes.HasDefault
    }
    if field_def.runtime_special_name {
        flags |= 0x0400; // FieldAttributes.RTSpecialName
    }
    if field_def.special_name {
        flags |= 0x0200; // FieldAttributes.SpecialName
    }
    if field_def.not_serialized {
        flags |= 0x0080; // FieldAttributes.NotSerialized
    }

    ctx.push_i32(flags);
    StepResult::Continue
}
