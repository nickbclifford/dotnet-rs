//! The runtime type test shared by casts and array stores.
use crate::{
    array_assignability::array_matches_type,
    ops::{LoaderOps, ReflectionOps, ResolutionOps},
};
use dotnet_types::generics::ConcreteType;
use dotnet_value::object::{HeapStorage, Object, ObjectRef};
use dotnet_vm_data::StepResult;
use dotnetdll::prelude::*;

/// Whether the non-null `target_obj` is an instance of `target_ct`, as `castclass` and `isinst`
/// decide it.
pub fn object_is_instance_of<'gc, T: ResolutionOps<'gc> + ReflectionOps<'gc> + LoaderOps>(
    ctx: &T,
    target_obj: ObjectRef<'gc>,
    target_ct: ConcreteType,
) -> Result<bool, StepResult> {
    let array_type_match = target_obj
        .try_as_heap_storage(|storage| match storage {
            HeapStorage::Vec(v) => array_matches_type(
                ctx.loader().as_ref(),
                v.shape().kind(),
                &v.element,
                &target_ct,
            ),
            _ => Ok(false),
        })
        .map_err(|e| StepResult::Error(e.into()))?
        .map_err(|e| StepResult::Error(e.into()))?;
    if array_type_match {
        return Ok(true);
    }
    let source_ct = if let Some(source_ct) = target_obj
        .try_as_heap_storage(heap_runtime_concrete_type)
        .map_err(|e| StepResult::Error(e.into()))?
    {
        source_ct
    } else {
        ctx.get_heap_description(target_obj)
            .map_err(|e| StepResult::Error(e.into()))?
            .into()
    };
    ctx.is_a(source_ct, target_ct)
        .map_err(|e| StepResult::Error(e.into()))
}

fn object_runtime_concrete_type(object: &Object<'_>) -> ConcreteType {
    let type_arity = object.description.definition().generic_parameters.len();
    if type_arity == 0 {
        return object.description.into();
    }

    let type_args: Vec<_> = object
        .generics
        .type_generics
        .iter()
        .take(type_arity)
        .cloned()
        .collect();

    if type_args.len() != type_arity {
        return object.description.into();
    }

    ConcreteType::new(
        object.description.resolution,
        BaseType::Type {
            source: TypeSource::Generic {
                base: UserType::Definition(object.description.index),
                parameters: type_args,
            },
            value_kind: None,
        },
    )
}

fn heap_runtime_concrete_type(storage: &HeapStorage<'_>) -> Option<ConcreteType> {
    match storage {
        HeapStorage::Obj(o) => Some(object_runtime_concrete_type(o)),
        HeapStorage::Boxed(o) => Some(object_runtime_concrete_type(o)),
        _ => None,
    }
}
