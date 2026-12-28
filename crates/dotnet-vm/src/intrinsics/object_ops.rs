use crate::{
    StepResult,
    error::ExecutionError,
    stack::ops::{
        EvalStackOps, ExceptionOps, LoaderOps, ReflectionLookupOps, ReflectionOps, TypedStackOps,
        VmReflectionOps,
    },
};
use dotnet_assemblies::AssemblyLoader;
use dotnet_macros::dotnet_intrinsic;
use dotnet_runtime_memory::ops::HeapOps;
use dotnet_types::{
    TypeDescription,
    generics::{ArrayKind, ConcreteType, GenericLookup},
    members::MethodDescription,
    runtime::{RuntimeType, runtime_type_from_concrete},
};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, Object, ObjectRef},
    string::CLRString,
};
use dotnet_vm_ops::NULL_REF_MSG;
use dotnetdll::prelude::{BaseType, MethodType, TypeSource, UserType};

#[dotnet_intrinsic("object System.Object::MemberwiseClone()")]
pub fn object_memberwise_clone<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc> + HeapOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _lookup: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    if obj.0.is_none() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    let clone = ctx.clone_object(obj);
    ctx.push_obj(clone);
    StepResult::Continue
}

/// RuntimeHelpers::GetHashCode(object): the identity hash, never zero for an object and zero for
/// null.
///
/// `TryGetHashCode` is the lookup half that `ConditionalWeakTable` calls to skip a key that was
/// never hashed, which it learns from a zero. Every object has its hash here, so it is the same
/// function.
#[dotnet_intrinsic(
    "static int System.Runtime.CompilerServices.RuntimeHelpers::GetHashCode(object)"
)]
#[dotnet_intrinsic(
    "static int System.Runtime.CompilerServices.RuntimeHelpers::TryGetHashCode(object)"
)]
pub fn runtime_helpers_get_hash_code<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _lookup: &GenericLookup,
) -> StepResult {
    let obj = ctx.pop_obj();
    // Like CoreCLR's, a hash has 26 bits, so it is never negative: callers index buckets with it.
    let hash = obj.as_ptr().map_or(0, |ptr| {
        let addr = ptr.as_ptr().addr() >> 4;
        (((addr ^ (addr >> 26)) & 0x03ff_ffff) as i32).max(1)
    });
    ctx.push_i32(hash);
    StepResult::Continue
}

#[dotnet_intrinsic("string System.Object::ToString()")]
pub(super) fn object_to_string<
    'gc,
    T: EvalStackOps<'gc> + TypedStackOps<'gc> + HeapOps<'gc> + ExceptionOps<'gc> + LoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let this = ctx.pop();

    let type_name = if let StackValue::ObjectRef(obj_ref) = this {
        if obj_ref.0.is_some() {
            runtime_type_from_heap(ctx.loader().as_ref(), obj_ref)
                .display_name(ctx.loader().as_ref())
        } else {
            return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
        }
    } else {
        "System.Object".to_string()
    };

    let str_val = CLRString::from(type_name);
    let storage = HeapStorage::Str(str_val);
    let obj_ref = ObjectRef::new(ctx.gc_with_token(&ctx.no_active_borrows_token()), storage);
    ctx.push_obj(obj_ref);
    StepResult::Continue
}

pub(super) fn read_enum_bits(obj: &Object<'_>) -> Option<(TypeDescription, u128)> {
    let enum_type = obj.description;
    let underlying = enum_type.is_enum()?;
    let method_type: MethodType = underlying.clone().into();
    let MethodType::Base(base) = method_type else {
        return None;
    };

    let bits = match &*base {
        BaseType::Int8 => u128::from(
            obj.instance_storage
                .field::<i8>(enum_type, "value__")?
                .read() as u8,
        ),
        BaseType::UInt8 => u128::from(
            obj.instance_storage
                .field::<u8>(enum_type, "value__")?
                .read(),
        ),
        BaseType::Int16 => u128::from(
            obj.instance_storage
                .field::<i16>(enum_type, "value__")?
                .read() as u16,
        ),
        BaseType::UInt16 => u128::from(
            obj.instance_storage
                .field::<u16>(enum_type, "value__")?
                .read(),
        ),
        BaseType::Int32 => u128::from(
            obj.instance_storage
                .field::<i32>(enum_type, "value__")?
                .read() as u32,
        ),
        BaseType::UInt32 => u128::from(
            obj.instance_storage
                .field::<u32>(enum_type, "value__")?
                .read(),
        ),
        BaseType::Int64 => u128::from(
            obj.instance_storage
                .field::<i64>(enum_type, "value__")?
                .read() as u64,
        ),
        BaseType::UInt64 => u128::from(
            obj.instance_storage
                .field::<u64>(enum_type, "value__")?
                .read(),
        ),
        BaseType::IntPtr => obj
            .instance_storage
            .field::<isize>(enum_type, "value__")?
            .read() as usize as u128,
        BaseType::UIntPtr => obj
            .instance_storage
            .field::<usize>(enum_type, "value__")?
            .read() as u128,
        _ => return None,
    };

    Some((enum_type, bits))
}

fn object_from_heap_storage<'gc>(storage: &HeapStorage<'gc>) -> Option<Object<'gc>> {
    match storage {
        HeapStorage::Boxed(obj) | HeapStorage::Obj(obj) => Some((**obj).clone()),
        HeapStorage::Str(_) | HeapStorage::Vec(_) | HeapStorage::Opaque(_) => None,
    }
}

pub(super) fn enum_object_from_stack<'gc, T: ExceptionOps<'gc>>(
    ctx: &mut T,
    value: StackValue<'gc>,
) -> Result<Object<'gc>, StepResult> {
    let enum_obj = match value {
        StackValue::ObjectRef(obj_ref) => {
            if obj_ref.0.is_none() {
                return Err(
                    ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG)
                );
            }

            obj_ref.as_heap_storage(object_from_heap_storage)
        }
        StackValue::ManagedPtr(ptr) => {
            if ptr.is_null() {
                return Err(
                    ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG)
                );
            }

            ptr.owner()
                .and_then(|owner| owner.as_heap_storage(object_from_heap_storage))
        }
        StackValue::ValueType(vt) => Some(*vt),
        _ => None,
    };

    enum_obj.ok_or_else(|| {
        ctx.throw_by_name_with_message(
            "System.InvalidCastException",
            "Specified cast is not valid.",
        )
    })
}

#[dotnet_intrinsic("bool System.Enum::HasFlag(System.Enum)")]
pub(super) fn enum_has_flag<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let flag = ctx.pop();
    let this = ctx.pop();

    let flag_obj = match enum_object_from_stack(ctx, flag) {
        Ok(v) => v,
        Err(step) => return step,
    };
    let this_obj = match enum_object_from_stack(ctx, this) {
        Ok(v) => v,
        Err(step) => return step,
    };

    let Some((flag_type, flag_bits)) = read_enum_bits(&flag_obj) else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "Object must be an enum type.",
        );
    };
    let Some((this_type, this_bits)) = read_enum_bits(&this_obj) else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "Object must be an enum type.",
        );
    };

    if this_type != flag_type {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "The argument type must be the same as the enum type.",
        );
    }

    ctx.push_i32(i32::from((this_bits & flag_bits) == flag_bits));
    StepResult::Continue
}

fn runtime_type_from_desc(td: TypeDescription) -> RuntimeType {
    match td.type_name().as_str() {
        "System.Boolean" => RuntimeType::Boolean,
        "System.Char" => RuntimeType::Char,
        "System.SByte" => RuntimeType::Int8,
        "System.Byte" => RuntimeType::UInt8,
        "System.Int16" => RuntimeType::Int16,
        "System.UInt16" => RuntimeType::UInt16,
        "System.Int32" => RuntimeType::Int32,
        "System.UInt32" => RuntimeType::UInt32,
        "System.Int64" => RuntimeType::Int64,
        "System.UInt64" => RuntimeType::UInt64,
        "System.Single" => RuntimeType::Float32,
        "System.Double" => RuntimeType::Float64,
        "System.IntPtr" => RuntimeType::IntPtr,
        "System.UIntPtr" => RuntimeType::UIntPtr,
        _ => RuntimeType::Type(td),
    }
}

fn runtime_type_from_object(loader: &AssemblyLoader, object: &Object<'_>) -> RuntimeType {
    let type_arity = object.description.definition().generic_parameters.len();
    if type_arity == 0 {
        return runtime_type_from_desc(object.description);
    }

    let type_args: Vec<_> = object
        .generics
        .type_generics
        .iter()
        .take(type_arity)
        .cloned()
        .collect();

    if type_args.len() != type_arity {
        return RuntimeType::Type(object.description);
    }

    let concrete = ConcreteType::new(
        object.description.resolution,
        BaseType::Type {
            source: TypeSource::Generic {
                base: UserType::Definition(object.description.index),
                parameters: type_args,
            },
            value_kind: None,
        },
    );

    runtime_type_from_concrete(loader, &concrete).unwrap_or(RuntimeType::Type(object.description))
}

pub(crate) fn runtime_type_from_heap(
    loader: &AssemblyLoader,
    object_ref: ObjectRef<'_>,
) -> RuntimeType {
    object_ref.as_heap_storage(|storage| match storage {
        HeapStorage::Obj(o) => runtime_type_from_object(loader, o),
        HeapStorage::Str(_) => RuntimeType::String,
        HeapStorage::Opaque(_) => RuntimeType::Object,
        HeapStorage::Vec(v) => {
            let element_rt =
                runtime_type_from_concrete(loader, &v.element).unwrap_or(RuntimeType::Object);
            match v.shape().kind() {
                ArrayKind::Vector => RuntimeType::Vector(Box::new(element_rt)),
                ArrayKind::General { rank } => {
                    RuntimeType::Array(Box::new(element_rt), rank as u32)
                }
            }
        }
        HeapStorage::Boxed(o) => runtime_type_from_object(loader, o),
    })
}

#[dotnet_intrinsic("System.Type System.Object::GetType()")]
pub(super) fn object_get_type<
    'gc,
    T: TypedStackOps<'gc>
        + ExceptionOps<'gc>
        + ReflectionOps<'gc>
        + ReflectionLookupOps<'gc>
        + VmReflectionOps<'gc>
        + LoaderOps,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    {
        let candidate = match ctx.peek_stack_at(0) {
            StackValue::ObjectRef(object) if object.0.is_some() => {
                Some(runtime_type_from_heap(ctx.loader().as_ref(), object))
            }
            StackValue::ManagedPtr(pointer) if !pointer.is_null() => Some(
                pointer
                    .owner()
                    .map(|owner| runtime_type_from_heap(ctx.loader().as_ref(), owner))
                    .unwrap_or_else(|| runtime_type_from_desc(pointer.inner_type())),
            ),
            StackValue::ValueType(value) => Some(runtime_type_from_desc(value.description)),
            _ => None,
        };
        if let Some(target) = candidate
            && let Some(step) = ctx.push_reflection_object_on_miss(
                crate::stack::ops::ReflectionObjectKey::Type(&target),
                1,
            )
        {
            return step;
        }
    }
    let this = ctx.pop();
    let rt = match this {
        StackValue::ObjectRef(this_ref) => {
            if this_ref.0.is_none() {
                return ctx
                    .throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
            }
            runtime_type_from_heap(ctx.loader().as_ref(), this_ref)
        }
        StackValue::ManagedPtr(this_ptr) => {
            if this_ptr.is_null() {
                return ctx
                    .throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
            }

            if let Some(owner) = this_ptr.owner() {
                runtime_type_from_heap(ctx.loader().as_ref(), owner)
            } else {
                runtime_type_from_desc(this_ptr.inner_type())
            }
        }
        StackValue::ValueType(value) => runtime_type_from_desc(value.description),
        other => {
            return StepResult::Error(
                ExecutionError::TypeMismatch {
                    expected: "ObjectRef/ManagedPtr/ValueType",
                    actual: format!("{other:?}").into(),
                }
                .into(),
            );
        }
    };

    let typ_obj = ctx.get_runtime_type(rt);
    ctx.push_obj(typ_obj);
    StepResult::Continue
}
