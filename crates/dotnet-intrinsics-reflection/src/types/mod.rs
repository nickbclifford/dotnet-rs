use crate::{NULL_REF_MSG, ReflectionIntrinsicHost};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, VmError},
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    runtime::RuntimeType,
};
use dotnet_value::{
    StackValue,
    layout::{LayoutManager, Scalar},
    object::{HeapStorage, ObjectRef},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::SupportSlotOps;
use dotnet_vm_ops::ops::{LoaderOps, MemoryOps, TypedStackOps};
use dotnetdll::prelude::{BaseType, MemberType};

pub mod type_construction;
pub mod type_members;
pub mod type_queries;

pub use type_construction::*;
pub use type_members::*;
pub use type_queries::*;

#[dotnet_intrinsic("static System.Type System.Type::GetType(string)")]
pub fn intrinsic_type_get_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    if let StackValue::ObjectRef(name_obj) = ctx.peek_stack_at(0)
        && name_obj.0.is_some()
        && let Ok(name) = string_from_heap_obj(name_obj)
        && let Ok(ty) = ctx.loader().corlib_type(&name)
        && let Some(step) = ctx.reflection_push_canonical_on_miss(
            dotnet_vm_ops::effects::CanonicalKey::Type(RuntimeType::Type(ty)),
            1,
        )
    {
        return step;
    }
    let name_obj = ctx.pop_obj();
    if name_obj.0.is_none() {
        ctx.push(StackValue::null());
        return StepResult::Continue;
    }

    let ObjectRef(Some(name_handle)) = name_obj else {
        ctx.push(StackValue::null());
        return StepResult::Continue;
    };
    let name = {
        let name_storage = name_handle.borrow();
        let HeapStorage::Str(s) = &name_storage.storage else {
            return ctx.throw_by_name_with_message(
                "System.InvalidCastException",
                "Type.GetType requires a string argument.",
            );
        };
        s.as_string()
    };

    match ctx.loader().corlib_type(&name) {
        Ok(td) => {
            let rt_obj = crate::common::get_runtime_type(ctx, RuntimeType::Type(td));
            ctx.push_obj(rt_obj);
        }
        Err(_) => ctx.push(StackValue::null()),
    }

    StepResult::Continue
}

#[dotnet_intrinsic("string System.Type::get_Name()")]
#[dotnet_intrinsic("string System.Type::get_Namespace()")]
#[dotnet_intrinsic("System.Type System.Type::get_BaseType()")]
#[dotnet_intrinsic("bool System.Type::get_IsGenericType()")]
#[dotnet_intrinsic("bool System.Type::get_IsConstructedGenericType()")]
#[dotnet_intrinsic("System.Type System.Type::GetGenericTypeDefinition()")]
#[dotnet_intrinsic("System.Type[] System.Type::GetGenericArguments()")]
#[dotnet_intrinsic("System.Type System.Type::GetNullableUnderlyingType()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::GetNullableUnderlyingType()")]
#[dotnet_intrinsic("System.RuntimeTypeHandle System.Type::get_TypeHandle()")]
#[dotnet_intrinsic("System.Type System.Type::MakeGenericType(System.Type[])")]
#[dotnet_intrinsic("System.Type System.Type::MakeByRefType()")]
#[dotnet_intrinsic("System.Type System.Type::MakeArrayType()")]
#[dotnet_intrinsic("string System.RuntimeType::ToString()")]
#[dotnet_intrinsic("string DotnetRs.RuntimeType::ToString()")]
#[dotnet_intrinsic("string System.RuntimeType::get_FullName()")]
#[dotnet_intrinsic("string DotnetRs.RuntimeType::get_FullName()")]
#[dotnet_intrinsic("string System.RuntimeType::get_Name()")]
#[dotnet_intrinsic("string System.RuntimeType::GetName()")]
#[dotnet_intrinsic("string System.RuntimeType::get_Namespace()")]
#[dotnet_intrinsic("string System.RuntimeType::GetNamespace()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::get_BaseType()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::GetBaseType()")]
#[dotnet_intrinsic("bool System.RuntimeType::get_IsGenericType()")]
#[dotnet_intrinsic("bool System.RuntimeType::GetIsGenericType()")]
#[dotnet_intrinsic("bool System.RuntimeType::get_IsConstructedGenericType()")]
#[dotnet_intrinsic("bool System.RuntimeType::GetIsConstructedGenericType()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::get_GenericTypeDefinition()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::GetGenericTypeDefinition()")]
#[dotnet_intrinsic("System.Type[] System.RuntimeType::GetGenericArguments()")]
#[dotnet_intrinsic("System.RuntimeTypeHandle System.RuntimeType::get_TypeHandle()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::MakeGenericType(System.Type[])")]
#[dotnet_intrinsic("System.Type System.RuntimeType::MakeByRefType()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::MakeArrayType()")]
#[dotnet_intrinsic("System.Type DotnetRs.RuntimeType::MakeByRefType()")]
#[dotnet_intrinsic("System.Type DotnetRs.RuntimeType::MakeArrayType()")]
#[dotnet_intrinsic(
    "System.Reflection.MethodInfo[] System.RuntimeType::GetMethods(System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.MemberInfo[] System.Type::GetMember(string, System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.MemberInfo[] System.RuntimeType::GetMember(string, System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.MemberInfo[] DotnetRs.RuntimeType::GetMember(string, System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.MemberInfo[] System.Type::GetMember(string, System.Reflection.MemberTypes, System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.MemberInfo[] System.RuntimeType::GetMember(string, System.Reflection.MemberTypes, System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.MemberInfo[] DotnetRs.RuntimeType::GetMember(string, System.Reflection.MemberTypes, System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.MethodInfo System.RuntimeType::GetMethodImpl(string, System.Reflection.BindingFlags, System.Reflection.Binder, System.Reflection.CallingConventions, System.Type[], System.Reflection.ParameterModifier[])"
)]
#[dotnet_intrinsic(
    "System.Reflection.MethodInfo System.Type::GetMethodImpl(string, int, System.Reflection.BindingFlags, System.Reflection.Binder, System.Reflection.CallingConventions, System.Type[], System.Reflection.ParameterModifier[])"
)]
#[dotnet_intrinsic(
    "System.Reflection.MethodInfo System.RuntimeType::GetMethodImpl(string, int, System.Reflection.BindingFlags, System.Reflection.Binder, System.Reflection.CallingConventions, System.Type[], System.Reflection.ParameterModifier[])"
)]
#[dotnet_intrinsic(
    "System.Reflection.ConstructorInfo[] System.RuntimeType::GetConstructors(System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.ConstructorInfo System.RuntimeType::GetConstructorImpl(System.Reflection.BindingFlags, System.Reflection.Binder, System.Reflection.CallingConventions, System.Type[], System.Reflection.ParameterModifier[])"
)]
#[dotnet_intrinsic(
    "System.Reflection.FieldInfo[] System.RuntimeType::GetFields(System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.FieldInfo System.RuntimeType::GetField(string, System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.PropertyInfo[] System.RuntimeType::GetProperties(System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.PropertyInfo[] DotnetRs.RuntimeType::GetProperties(System.Reflection.BindingFlags)"
)]
#[dotnet_intrinsic(
    "System.Reflection.PropertyInfo System.RuntimeType::GetPropertyImpl(string, System.Reflection.BindingFlags, System.Reflection.Binder, System.Type, System.Type[], System.Reflection.ParameterModifier[])"
)]
#[dotnet_intrinsic(
    "System.Reflection.PropertyInfo DotnetRs.RuntimeType::GetPropertyImpl(string, System.Reflection.BindingFlags, System.Reflection.Binder, System.Type, System.Type[], System.Reflection.ParameterModifier[])"
)]
#[dotnet_intrinsic("bool System.RuntimeType::IsPrimitiveImpl()")]
#[dotnet_intrinsic("bool System.RuntimeType::IsArrayImpl()")]
#[dotnet_intrinsic("bool System.RuntimeType::IsByRefImpl()")]
#[dotnet_intrinsic("bool System.RuntimeType::IsPointerImpl()")]
#[dotnet_intrinsic("bool System.RuntimeType::HasElementTypeImpl()")]
#[dotnet_intrinsic("object[] System.RuntimeType::GetCustomAttributes(bool)")]
#[dotnet_intrinsic("object[] System.RuntimeType::GetCustomAttributes(System.Type, bool)")]
#[dotnet_intrinsic("object[] DotnetRs.RuntimeType::GetCustomAttributes(bool)")]
#[dotnet_intrinsic("object[] DotnetRs.RuntimeType::GetCustomAttributes(System.Type, bool)")]
#[dotnet_intrinsic("bool DotnetRs.RuntimeType::IsDefined(System.Type, bool)")]
#[dotnet_intrinsic("bool System.RuntimeType::IsDefined(System.Type, bool)")]
#[dotnet_intrinsic("bool System.RuntimeType::get_IsGenericTypeDefinition()")]
#[dotnet_intrinsic("bool System.RuntimeType::GetIsGenericTypeDefinition()")]
#[dotnet_intrinsic("bool DotnetRs.RuntimeType::get_IsGenericTypeDefinition()")]
#[dotnet_intrinsic("bool System.RuntimeType::get_IsGenericParameter()")]
#[dotnet_intrinsic("bool DotnetRs.RuntimeType::get_IsGenericParameter()")]
#[dotnet_intrinsic("System.Type[] System.RuntimeType::GetInterfaces()")]
#[dotnet_intrinsic("System.Type System.RuntimeType::GetInterface(string, bool)")]
#[dotnet_intrinsic("System.Type System.RuntimeType::GetElementType()")]
#[dotnet_intrinsic("System.Reflection.TypeAttributes System.RuntimeType::GetAttributeFlagsImpl()")]
pub fn runtime_type_intrinsic_call<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    {
        if let Some(step) = type_members::preflight_type_member_objects(ctx, &method) {
            return step;
        }
        if let Some(step) = type_queries::preflight_runtime_type_query(ctx, &method) {
            return step;
        }
    }
    let method_name = &*method.method().name;
    let param_count = method.signature().parameters.len();

    match (method_name, param_count) {
        ("CreateInstanceCheckThis", 0) => handle_create_instance_check_this(ctx, generics),
        ("GetNamespace" | "get_Namespace", 0) => handle_get_namespace(ctx, generics),
        ("GetMethods", 1) => handle_get_methods(ctx, generics),
        ("GetMethodImpl", 6) => handle_get_method_impl(ctx, generics, false),
        ("GetMethodImpl", 7) => handle_get_method_impl(ctx, generics, true),
        ("GetConstructors", 1) => handle_get_constructors(ctx, generics),
        ("GetConstructorImpl", 5) => handle_get_constructor_impl(ctx, generics),
        ("GetMembers", 1) => handle_get_members(ctx, generics),
        ("GetMember", 2) => handle_get_member(ctx, generics, false),
        ("GetMember", 3) => handle_get_member(ctx, generics, true),
        ("GetNestedTypes", 1) => handle_get_nested_types(ctx, generics),
        ("InvokeMember", 8) => handle_invoke_member(ctx, generics),
        ("GetName" | "get_Name", 0) => handle_get_name(ctx, generics),
        ("get_FullName", 0) => handle_get_full_name(ctx, generics),
        ("ToString", 0) => handle_type_to_string(ctx, generics),
        ("GetBaseType" | "get_BaseType", 0) => handle_get_base_type(ctx, generics),
        ("GetIsGenericType" | "get_IsGenericType", 0) => handle_get_is_generic_type(ctx, generics),
        ("get_IsGenericParameter", 0) => handle_get_is_generic_parameter(ctx, generics),
        ("GetIsGenericTypeDefinition" | "get_IsGenericTypeDefinition", 0) => {
            handle_get_is_generic_type_definition(ctx, generics)
        }
        ("GetIsConstructedGenericType" | "get_IsConstructedGenericType", 0) => {
            handle_get_is_constructed_generic_type(ctx, generics)
        }
        ("GetGenericTypeDefinition" | "get_GenericTypeDefinition", 0) => {
            handle_get_generic_type_definition(ctx, generics)
        }
        ("GetGenericArguments" | "get_GenericArguments", 0) => {
            handle_get_generic_arguments(ctx, generics)
        }
        ("GetNullableUnderlyingType", 0) => handle_get_nullable_underlying_type(ctx, generics),
        ("GetTypeHandle" | "get_TypeHandle", 0) => handle_get_type_handle(ctx, generics),
        ("MakeGenericType", 1) => handle_make_generic_type(ctx, generics),
        ("MakeByRefType", 0) => handle_make_by_ref_type(ctx, generics),
        ("MakeArrayType", 0) => handle_make_array_type(ctx, generics),
        ("GetFields", 1) => handle_get_fields(ctx, generics),
        ("GetField", 2) => handle_get_field(ctx, generics),
        ("GetProperties", 1) => handle_get_properties(ctx, generics),
        ("GetPropertyImpl", 6) => handle_get_property_impl(ctx, generics),
        ("IsPrimitiveImpl", 0) => handle_is_primitive_impl(ctx, generics),
        ("IsArrayImpl", 0) => handle_is_array_impl(ctx, generics),
        ("IsByRefImpl", 0) => handle_is_by_ref_impl(ctx, generics),
        ("IsPointerImpl", 0) => handle_is_pointer_impl(ctx, generics),
        ("HasElementTypeImpl", 0) => handle_has_element_type_impl(ctx, generics),
        ("GetCustomAttributes", 1) => handle_get_custom_attributes_bool(ctx, generics),
        ("GetCustomAttributes", 2) => handle_get_custom_attributes_typed(ctx, generics),
        ("IsDefined", 2) => handle_is_defined(ctx, generics),
        ("GetInterfaces", 0) => handle_get_interfaces(ctx, generics),
        ("GetInterface", 2) => handle_get_interface(ctx, generics),
        ("GetElementType", 0) => handle_get_element_type(ctx, generics),
        ("GetAttributeFlagsImpl", 0) => handle_get_attribute_flags_impl(ctx, generics),
        _ => {
            let message = format!(
                "Unsupported System.RuntimeType intrinsic call: {}.{} with {} parameter(s).",
                method.parent.type_name(),
                method_name,
                param_count
            );
            ctx.throw_by_name_with_message("System.MissingMethodException", &message)
        }
    }
}

pub(crate) fn build_generic_lookup_from_runtime_type<T: LoaderOps>(
    ctx: &mut T,
    target_type: &RuntimeType,
) -> GenericLookup {
    let mut lookup = GenericLookup::default();
    if let RuntimeType::Generic(_, args) = target_type {
        lookup.set_type_generics(
            args.iter()
                .map(|a| a.to_concrete(ctx.loader().as_ref()))
                .collect::<Vec<_>>()
                .into(),
        );
    }
    lookup
}

pub(crate) fn string_from_heap_obj(name_obj: ObjectRef<'_>) -> Result<String, VmError> {
    let name = name_obj
        .try_as_heap_storage(|s| match s {
            HeapStorage::Str(s) => Ok(s.as_string()),
            other => Err(format!("{other:?}")),
        })
        .map_err(VmError::from)?;

    name.map_err(|actual| {
        VmError::Execution(ExecutionError::TypeMismatch {
            expected: "String",
            actual: actual.into(),
        })
    })
}

pub(crate) fn populate_reflection_array<'gc, T: MemoryOps<'gc> + TypedStackOps<'gc>>(
    ctx: &mut T,
    items: Vec<ObjectRef<'gc>>,
    item_type: ConcreteType,
) -> StepResult {
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let mut vector = match ctx.new_vector(item_type, items.len()) {
        Ok(v) => v,
        Err(e) => return StepResult::Error(e.into()),
    };
    vector.write_object_ref_elements_mut(&items);
    ctx.push_obj(ctx.alloc_vec_ref(gc, vector));
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static void System.RuntimeTypeHandle::GetActivationInfo(System.RuntimeTypeHandle, System.IntPtr&, System.IntPtr&, System.IntPtr&, bool&)"
)]
pub fn runtime_type_handle_intrinsic_call<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let _gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let method_name = &*method.method().name;
    let param_count = method.signature().parameters.len();

    match (method_name, param_count) {
        ("GetActivationInfo", 5) => {
            let ctor_is_public = ctx.pop_managed_ptr();
            let pfn_ctor = ctx.pop_managed_ptr();
            let allocator_first_arg = ctx.pop_managed_ptr();
            let pfn_allocator = ctx.pop_managed_ptr();

            let rt_obj = match ctx.pop() {
                StackValue::ValueType(rth_handle) => ctx
                    .loader()
                    .rth_value_field(&rth_handle.instance_storage, rth_handle.description)
                    .expect("validated RuntimeTypeHandle support slot")
                    .read(),
                StackValue::ObjectRef(rt_obj) => rt_obj,
                v => {
                    let message = format!(
                        "Invalid type on stack ({:?}); expected RuntimeTypeHandle or RuntimeType.",
                        v
                    );
                    return ctx.throw_by_name_with_message("System.InvalidCastException", &message);
                }
            };

            let rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, rt_obj));
            let td = match &rt {
                RuntimeType::Type(td) => td.clone(),
                RuntimeType::Generic(td, _) => td.clone(),
                _ => {
                    return ctx.throw_by_name_with_message(
                        "System.ArgumentException",
                        "GetActivationInfo requires a RuntimeType that represents a type.",
                    );
                }
            };

            let val = StackValue::NativeInt(0);
            let layout = LayoutManager::Scalar(Scalar::NativeInt);
            // SAFETY: F2.DescriptorMatchesEcmaLayout; F10.RawMemoryAccessValid — `pfn_allocator` is the bound signature's first `IntPtr&` argument, so its target is one `nint`, exactly this `NativeInt` write.
            unsafe {
                dotnet_vm_ops::vm_try!(ctx.write_unaligned(
                    pfn_allocator.origin().clone(),
                    dotnet_vm_ops::vm_try!(pfn_allocator.byte_offset()),
                    val,
                    &layout,
                ));
            }

            let val = StackValue::NativeInt(0);
            // SAFETY: F2.DescriptorMatchesEcmaLayout; F10.RawMemoryAccessValid — `allocator_first_arg` is the bound signature's second `IntPtr&` argument, so its target is one `nint`, exactly this `NativeInt` write.
            unsafe {
                dotnet_vm_ops::vm_try!(ctx.write_unaligned(
                    allocator_first_arg.origin().clone(),
                    dotnet_vm_ops::vm_try!(allocator_first_arg.byte_offset()),
                    val,
                    &layout,
                ));
            }

            let lookup = if let RuntimeType::Generic(_, type_generics) = &rt {
                GenericLookup::new(
                    type_generics
                        .iter()
                        .map(|t| t.to_concrete(ctx.loader().as_ref()))
                        .collect(),
                )
            } else {
                ctx.reflection_empty_generics()
            };
            let ctor_desc = crate::common::find_parameterless_ctor(&td, &lookup);

            let Some(ctor_desc) = ctor_desc else {
                let message = format!(
                    "Could not find parameterless constructor for {}.",
                    td.type_name()
                );
                return ctx.throw_by_name_with_message("System.MissingMethodException", &message);
            };

            let method_idx = crate::common::get_runtime_method_index(ctx, ctor_desc, lookup);

            let method_val = StackValue::NativeInt(method_idx as isize);
            let layout = LayoutManager::Scalar(Scalar::NativeInt);
            // SAFETY: F2.DescriptorMatchesEcmaLayout; F10.RawMemoryAccessValid — `pfn_ctor` is the bound signature's third `IntPtr&` argument, so its target is one `nint`, exactly this `NativeInt` write.
            unsafe {
                dotnet_vm_ops::vm_try!(ctx.write_unaligned(
                    pfn_ctor.origin().clone(),
                    dotnet_vm_ops::vm_try!(pfn_ctor.byte_offset()),
                    method_val,
                    &layout,
                ));
            }

            let public_val = StackValue::Int32(1);
            let byte_layout = LayoutManager::Scalar(Scalar::Int8);
            // SAFETY: F2.DescriptorMatchesEcmaLayout; F10.RawMemoryAccessValid — `ctor_is_public` is the bound signature's `bool&` argument, so its target is one byte, exactly this `Int8` write.
            unsafe {
                dotnet_vm_ops::vm_try!(ctx.write_unaligned(
                    ctor_is_public.origin().clone(),
                    dotnet_vm_ops::vm_try!(ctor_is_public.byte_offset()),
                    public_val,
                    &byte_layout,
                ));
            }

            StepResult::Continue
        }
        _ => {
            let message = format!(
                "Unsupported System.RuntimeTypeHandle intrinsic call: {}.{} with {} parameter(s).",
                method.parent.type_name(),
                method_name,
                param_count
            );
            ctx.throw_by_name_with_message("System.MissingMethodException", &message)
        }
    }
}

#[dotnet_intrinsic(
    "static System.RuntimeTypeHandle System.Runtime.CompilerServices.RuntimeHelpers::GetMethodTable(System.RuntimeTypeHandle)"
)]
pub fn intrinsic_runtime_helpers_get_method_table<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop();
    let object_type = match obj {
        StackValue::ObjectRef(o @ ObjectRef(Some(_))) => ctx.get_heap_description(o),
        StackValue::ObjectRef(ObjectRef(None)) => {
            return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
        }
        StackValue::ManagedPtr(ptr) => {
            if let Some(o @ ObjectRef(Some(_))) = ptr.owner() {
                ctx.get_heap_description(o)
            } else {
                let message = format!(
                    "Invalid type on stack ({:?}); expected object reference.",
                    StackValue::ManagedPtr(ptr)
                );
                return ctx.throw_by_name_with_message("System.InvalidCastException", &message);
            }
        }
        value => {
            let message = format!(
                "Invalid type on stack ({:?}); expected object reference.",
                value
            );
            return ctx.throw_by_name_with_message("System.InvalidCastException", &message);
        }
    };

    let mt_ptr = std::ptr::from_ref(dotnet_vm_ops::vm_try!(object_type).definition());
    ctx.push_isize(mt_ptr.expose_provenance() as isize);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static object System.Runtime.CompilerServices.RuntimeHelpers::GetUninitializedObject(System.Type)"
)]
pub fn intrinsic_runtime_helpers_get_uninitialized_object<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let target_type_obj = ctx.pop_obj();
    if target_type_obj.0.is_none() {
        return ctx.throw_by_name_with_message(
            "System.ArgumentNullException",
            "Value cannot be null. (Parameter 'type')",
        );
    }

    let runtime_type = match crate::common::resolve_runtime_type(ctx, target_type_obj) {
        Ok(runtime_type) => runtime_type,
        Err(_) => {
            return ctx.throw_by_name_with_message(
                "System.Runtime.Serialization.SerializationException",
                "Serialization_InvalidType",
            );
        }
    };

    if matches!(
        runtime_type,
        RuntimeType::Void
            | RuntimeType::TypedReference
            | RuntimeType::String
            | RuntimeType::Vector(_)
            | RuntimeType::Array(_, _)
            | RuntimeType::Pointer(_)
            | RuntimeType::ByRef(_)
            | RuntimeType::ValuePointer(_, _)
            | RuntimeType::FunctionPointer(_)
            | RuntimeType::TypeParameter { .. }
            | RuntimeType::MethodParameter { .. }
    ) {
        return ctx.throw_by_name_with_message(
            "System.Runtime.Serialization.SerializationException",
            "Serialization_InvalidType",
        );
    }

    let concrete = runtime_type.to_concrete(ctx.loader().as_ref());
    let target_td = match ctx.loader().find_concrete_type(concrete.clone()) {
        Ok(td) => td,
        Err(_) => {
            return ctx.throw_by_name_with_message(
                "System.Runtime.Serialization.SerializationException",
                "Serialization_InvalidType",
            );
        }
    };

    let lookup = concrete.make_lookup();
    let instance = dotnet_vm_ops::vm_try!(ctx.new_object_with_lookup(target_td, &lookup));
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let result = ObjectRef::new(gc, HeapStorage::Obj(Box::new(instance)));
    ctx.register_new_object(&result);
    ctx.push_obj(result);
    StepResult::Continue
}

const ELEMENT_TYPE_END: i32 = 0;
const ELEMENT_TYPE_BOOLEAN: i32 = 2;
const ELEMENT_TYPE_CHAR: i32 = 3;
const ELEMENT_TYPE_I1: i32 = 4;
const ELEMENT_TYPE_U1: i32 = 5;
const ELEMENT_TYPE_I2: i32 = 6;
const ELEMENT_TYPE_U2: i32 = 7;
const ELEMENT_TYPE_I4: i32 = 8;
const ELEMENT_TYPE_U4: i32 = 9;
const ELEMENT_TYPE_I8: i32 = 10;
const ELEMENT_TYPE_U8: i32 = 11;
const ELEMENT_TYPE_R4: i32 = 12;
const ELEMENT_TYPE_R8: i32 = 13;
const ELEMENT_TYPE_I: i32 = 24;
const ELEMENT_TYPE_U: i32 = 25;

fn cor_element_type_from_member_type(member: &MemberType) -> Option<i32> {
    let MemberType::Base(base) = member else {
        return None;
    };

    Some(match &**base {
        BaseType::Boolean => ELEMENT_TYPE_BOOLEAN,
        BaseType::Char => ELEMENT_TYPE_CHAR,
        BaseType::Int8 => ELEMENT_TYPE_I1,
        BaseType::UInt8 => ELEMENT_TYPE_U1,
        BaseType::Int16 => ELEMENT_TYPE_I2,
        BaseType::UInt16 => ELEMENT_TYPE_U2,
        BaseType::Int32 => ELEMENT_TYPE_I4,
        BaseType::UInt32 => ELEMENT_TYPE_U4,
        BaseType::Int64 => ELEMENT_TYPE_I8,
        BaseType::UInt64 => ELEMENT_TYPE_U8,
        BaseType::Float32 => ELEMENT_TYPE_R4,
        BaseType::Float64 => ELEMENT_TYPE_R8,
        BaseType::IntPtr => ELEMENT_TYPE_I,
        BaseType::UIntPtr => ELEMENT_TYPE_U,
        _ => return None,
    })
}

fn primitive_cor_element_type(td: &TypeDescription) -> i32 {
    if let Some(enum_underlying) = td.is_enum()
        && let Some(cor_type) = cor_element_type_from_member_type(enum_underlying)
    {
        return cor_type;
    }

    match td.type_name().as_str() {
        "System.Boolean" => ELEMENT_TYPE_BOOLEAN,
        "System.Char" => ELEMENT_TYPE_CHAR,
        "System.SByte" => ELEMENT_TYPE_I1,
        "System.Byte" => ELEMENT_TYPE_U1,
        "System.Int16" => ELEMENT_TYPE_I2,
        "System.UInt16" => ELEMENT_TYPE_U2,
        "System.Int32" => ELEMENT_TYPE_I4,
        "System.UInt32" => ELEMENT_TYPE_U4,
        "System.Int64" => ELEMENT_TYPE_I8,
        "System.UInt64" => ELEMENT_TYPE_U8,
        "System.Single" => ELEMENT_TYPE_R4,
        "System.Double" => ELEMENT_TYPE_R8,
        "System.IntPtr" => ELEMENT_TYPE_I,
        "System.UIntPtr" => ELEMENT_TYPE_U,
        _ => ELEMENT_TYPE_END,
    }
}

fn resolve_method_table_type<T: LoaderOps>(
    ctx: &T,
    method_table_ptr: usize,
) -> Option<TypeDescription> {
    if method_table_ptr == 0 {
        return None;
    }

    for resolution in ctx.loader().assemblies() {
        for (idx, _) in resolution.definition().type_definitions.iter().enumerate() {
            let Some(type_index) = resolution.definition().type_definition_index(idx) else {
                continue;
            };
            let td = TypeDescription::new(resolution.clone(), type_index);
            let td_ptr = std::ptr::from_ref(td.definition()).addr();
            if td_ptr == method_table_ptr {
                return Some(td);
            }
        }
    }

    None
}

#[dotnet_intrinsic(
    "System.Reflection.CorElementType System.Runtime.CompilerServices.MethodTable::GetPrimitiveCorElementType()"
)]
pub fn intrinsic_method_table_get_primitive_cor_element_type<
    'gc,
    T: ReflectionIntrinsicHost<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let method_table_value = ctx.pop();
    let method_table_ptr = match method_table_value {
        StackValue::NativeInt(v) => v as usize,
        StackValue::UnmanagedPtr(v) => v.0.as_ptr().addr(),
        value => {
            let message = format!(
                "Invalid type on stack ({:?}); expected method table pointer.",
                value
            );
            return ctx.throw_by_name_with_message("System.InvalidCastException", &message);
        }
    };

    let Some(td) = resolve_method_table_type(ctx, method_table_ptr) else {
        let message = format!("Unknown method table pointer: 0x{method_table_ptr:X}");
        return ctx.throw_by_name_with_message("System.InvalidCastException", &message);
    };

    ctx.push_i32(primitive_cor_element_type(&td));
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static bool System.Runtime.CompilerServices.RuntimeHelpers::IsBitwiseEquatable<T>()"
)]
pub fn intrinsic_runtime_helpers_is_bitwise_equatable<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.reflection_type_layout(target.clone()));
    let value = match &*layout {
        LayoutManager::Scalar(Scalar::ObjectRef) => false,
        LayoutManager::Scalar(_) => true,
        _ => false,
    };
    ctx.push_i32(value as i32);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static bool System.Runtime.CompilerServices.RuntimeHelpers::IsReferenceOrContainsReferences()"
)]
pub fn intrinsic_runtime_helpers_is_reference_or_contains_references<
    'gc,
    T: ReflectionIntrinsicHost<'gc>,
>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.own_method_arg(generics, 0));
    let layout = dotnet_vm_ops::vm_try!(ctx.reflection_type_layout(target.clone()));
    let res = layout.is_or_contains_refs();

    ctx.push_i32(res as i32);
    StepResult::Continue
}
