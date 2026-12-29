//! Argument binding rules for reflection invocation.
//!
//! These follow what `MethodBase.Invoke` and the default binder accept in the CLR: exact types,
//! reference conversions, primitive and enum widening, `null` as `default(T)` for value types, and
//! `Nullable<T>` accepting `null` or a boxed `T`. The classification is shared by invocation,
//! `Type.GetConstructor`.

use crate::ReflectionIntrinsicHost;
use dotnet_types::{
    TypeDescription,
    comparer::decompose_type_source,
    error::{TypeResolutionError, VmError},
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    runtime::{RuntimeType, runtime_type_from_concrete},
};
use dotnet_value::{
    StackValue,
    layout::HasLayout,
    object::{HeapStorage, ObjectRef},
};
use dotnet_vm_data::StepResult;
pub(crate) use dotnet_vm_ops::primitive_widening::{Prim, widen_boxed};
use dotnetdll::prelude::{BaseType, MethodType, ParameterType, TypeSource, UserType};

/// A parameter type resolved far enough to classify arguments against it.
#[derive(Clone)]
pub(crate) struct ParamShape {
    pub concrete: ConcreteType,
    pub td: TypeDescription,
    pub value_type: bool,
}

impl ParamShape {
    /// The type whose representation a converted argument has. A pointer is passed as an `IntPtr`.
    pub fn representation(&self) -> ConcreteType {
        match self.concrete.get() {
            BaseType::ValuePointer(..) | BaseType::FunctionPointer(_) => self.td.into(),
            _ => self.concrete.clone(),
        }
    }
}

/// How one argument is converted to its parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgPlan {
    /// A reference argument that is assignable to a reference parameter.
    Reference,
    /// A boxed value of exactly the parameter type.
    Exact,
    /// A primitive or enum converted by CLR widening.
    Widen {
        from: Prim,
        to: Prim,
    },
    /// `null` for a value-type parameter: `default(T)`.
    Default,
    /// A boxed `T` for a `Nullable<T>` parameter.
    NullableSome,
    Reject,
}

pub(crate) fn param_shape<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    method: &MethodDescription,
    lookup: &GenericLookup,
    ty: &MethodType,
) -> Result<ParamShape, dotnet_types::error::TypeResolutionError> {
    let concrete = lookup.make_concrete(method.resolution(), ty.clone(), ctx.loader().as_ref())?;
    type_shape(ctx, concrete, lookup)
}

pub(crate) fn type_shape<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    concrete: ConcreteType,
    lookup: &GenericLookup,
) -> Result<ParamShape, TypeResolutionError> {
    let td = ctx.loader().find_concrete_type(concrete.clone())?;
    let value_type = ctx.reflection_is_value_type_with_lookup(td, lookup)?;
    Ok(ParamShape {
        concrete,
        td,
        value_type,
    })
}

const IS_BYREF_LIKE_ATTRIBUTE: &str = "System.Runtime.CompilerServices.IsByRefLikeAttribute";

/// Whether `td` is byref-like: a C# `ref struct`, or a CoreLib type such as `Span<T>` or
/// `TypedReference`. ECMA-335 has no byref-like flag; compilers and CoreLib mark these types with
/// `IsByRefLikeAttribute`. Reflection cannot box their values, so the CLR rejects them as
/// invocation arguments, returns and `Activator` targets with `NotSupportedException`.
///
/// The loader parses attributes lazily, so they are read through `type_attributes`, not
/// `TypeDefinition::attributes`, which stays empty.
pub(crate) fn is_byref_like<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    td: &TypeDescription,
) -> bool {
    td.resolution
        .definition()
        .type_attributes(td.index)
        .unwrap_or_default()
        .iter()
        .any(|attribute| {
            ctx.loader()
                .locate_attribute(td.resolution, attribute)
                .is_ok_and(|ctor| ctor.parent.type_name() == IS_BYREF_LIKE_ATTRIBUTE)
        })
}

/// Throw the CLR's `NotSupportedException` for a byref-like value reflection would have to box.
pub(crate) fn throw_byref_like_value<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
) -> StepResult {
    ctx.throw_by_name_with_message(
        "System.NotSupportedException",
        "Cannot create boxed ByRef-like values.",
    )
}

pub(crate) fn is_nullable(td: &TypeDescription) -> bool {
    let definition = td.definition();
    definition.name == "Nullable`1" && definition.namespace.as_deref() == Some("System")
}

/// The generic argument of a closed `Nullable<T>`.
pub(crate) fn nullable_inner(concrete: &ConcreteType) -> Option<ConcreteType> {
    let BaseType::Type { source, .. } = concrete.get() else {
        return None;
    };
    decompose_type_source::<ConcreteType>(source)
        .1
        .into_iter()
        .next()
}

/// The runtime type of an object, with its generic arguments, when it is a class instance, string
/// or box. Arrays are handled separately by the shared array assignability rules.
fn heap_concrete<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    object: ObjectRef<'gc>,
) -> Result<Option<ConcreteType>, TypeResolutionError> {
    if object.0.is_none() {
        return Ok(None);
    }
    let Some(described) = object.as_heap_storage(|storage| match storage {
        HeapStorage::Obj(o) | HeapStorage::Boxed(o) => {
            let arity = o.description.definition().generic_parameters.len();
            let args: Vec<_> = o
                .generics
                .type_generics
                .iter()
                .take(arity)
                .cloned()
                .collect();
            Some(Some(if arity == 0 || args.len() != arity {
                o.description.into()
            } else {
                ConcreteType::new(
                    o.description.resolution,
                    BaseType::Type {
                        source: TypeSource::Generic {
                            base: UserType::Definition(o.description.index),
                            parameters: args,
                        },
                        value_kind: None,
                    },
                )
            }))
        }
        // Strings carry no generics, so the heap description is the whole type.
        HeapStorage::Str(_) | HeapStorage::Opaque(_) => Some(None),
        HeapStorage::Vec(_) => None,
    }) else {
        return Ok(None);
    };
    match described {
        Some(concrete) => Ok(Some(concrete)),
        None => Ok(Some(ctx.get_heap_description(object)?.into())),
    }
}

/// The name `Type.ToString()` gives `ty`.
pub(crate) fn type_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    ty: &ConcreteType,
) -> String {
    let loader = ctx.loader().as_ref();
    runtime_type_from_concrete(loader, ty)
        .map(|ty| ty.display_name(loader))
        .unwrap_or_else(|| format!("{ty:?}"))
}

/// [`type_name`] of an object's type.
pub(crate) fn heap_type_name<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    object: ObjectRef<'gc>,
) -> String {
    if object.0.is_none() {
        return "null".to_string();
    }
    let array = object.as_heap_storage(|storage| match storage {
        HeapStorage::Vec(v) => Some(format!(
            "{}{}",
            type_name(ctx, &v.element),
            v.shape().kind()
        )),
        _ => None,
    });
    match array {
        Some(name) => name,
        None => match heap_concrete(ctx, object) {
            Ok(Some(ty)) => type_name(ctx, &ty),
            _ => "object".to_string(),
        },
    }
}

/// The declaring type of `method`, with the generic arguments of `lookup`.
fn declaring_concrete(method: &MethodDescription, lookup: &GenericLookup) -> ConcreteType {
    let parent = &method.parent;
    let arity = parent.definition().generic_parameters.len();
    let args: Vec<_> = lookup.type_generics.iter().take(arity).cloned().collect();
    if arity == 0 || args.len() != arity {
        return (*parent).into();
    }
    ConcreteType::new(
        parent.resolution,
        BaseType::Type {
            source: TypeSource::Generic {
                base: UserType::Definition(parent.index),
                parameters: args,
            },
            value_kind: None,
        },
    )
}

/// Whether `object` can be stored in a reference-typed location of type `target`.
///
/// Array compatibility uses the same rules as cast instructions.
fn reference_fits<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    object: ObjectRef<'gc>,
    target: &ConcreteType,
) -> Result<bool, TypeResolutionError> {
    if object.0.is_none() || matches!(target.get(), BaseType::Object) {
        return Ok(true);
    }
    if let Some(result) = object.as_heap_storage(|storage| match storage {
        HeapStorage::Vec(v) => Some(dotnet_vm_ops::array_assignability::array_matches_type(
            ctx.loader().as_ref(),
            v.shape().kind(),
            &v.element,
            target,
        )),
        _ => None,
    }) {
        if result? {
            return Ok(true);
        }
        let td = ctx.get_heap_description(object)?;
        return ctx.is_a(td.into(), target.clone());
    }
    let Some(source) = heap_concrete(ctx, object)? else {
        return Ok(true);
    };
    ctx.is_a(source, target.clone())
}

/// Whether objects or boxed values can have the type `ty`: none has a pointer or byref type.
fn has_instances(ty: &RuntimeType) -> bool {
    !matches!(
        ty,
        RuntimeType::ByRef(_)
            | RuntimeType::Pointer(_)
            | RuntimeType::ValuePointer(..)
            | RuntimeType::FunctionPointer(_)
    )
}

/// Whether `object` is an instance of `target` (`Type.IsInstanceOfType`). A boxed `T` is an instance
/// of `Nullable<T>`, and nothing is one of an open, pointer or byref type.
pub(crate) fn is_instance_of<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    object: ObjectRef<'gc>,
    target: &RuntimeType,
) -> Result<bool, TypeResolutionError> {
    if object.0.is_none()
        || !has_instances(target)
        || crate::types::contains_generic_parameters(target)
    {
        return Ok(false);
    }
    let target = target.to_concrete(ctx.loader().as_ref());
    match nullable_inner(&target) {
        Some(inner) if target.is_nullable(ctx.loader().as_ref()) => {
            reference_fits(ctx, object, &inner)
        }
        _ => reference_fits(ctx, object, &target),
    }
}

/// Whether an instance of `source` is one of `target`, by the rules of the cast instructions. A
/// pointer or byref type converts to nothing but itself.
pub(crate) fn can_cast<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    source: &RuntimeType,
    target: &RuntimeType,
) -> Result<bool, TypeResolutionError> {
    if source == target {
        return Ok(true);
    }
    if !has_instances(source) || !has_instances(target) {
        return Ok(false);
    }
    let loader = ctx.loader();
    let source = source.to_concrete(loader.as_ref());
    let target = target.to_concrete(loader.as_ref());
    if let Some((kind, element)) = source.as_array()
        && dotnet_vm_ops::array_assignability::array_matches_type(
            loader.as_ref(),
            kind,
            element,
            &target,
        )?
    {
        return Ok(true);
    }
    ctx.is_a(source, target)
}

/// Whether `receiver` is an acceptable `this` for an instance `method`.
pub(crate) fn receiver_fits<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    method: &MethodDescription,
    lookup: &GenericLookup,
    receiver: ObjectRef<'gc>,
) -> Result<bool, TypeResolutionError> {
    reference_fits(ctx, receiver, &declaring_concrete(method, lookup))
}

pub(crate) fn plan_argument<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    arg: ObjectRef<'gc>,
    shape: &ParamShape,
    byref: bool,
) -> Result<ArgPlan, TypeResolutionError> {
    if !shape.value_type {
        return Ok(if reference_fits(ctx, arg, &shape.concrete)? {
            ArgPlan::Reference
        } else {
            ArgPlan::Reject
        });
    }
    if arg.0.is_none() {
        return Ok(ArgPlan::Default);
    }
    let Some(boxed) = arg.as_heap_storage(|storage| match storage {
        HeapStorage::Boxed(o) => Some(o.description),
        _ => None,
    }) else {
        return Ok(ArgPlan::Reject);
    };
    if boxed == shape.td {
        return Ok(ArgPlan::Exact);
    }
    if byref {
        return Ok(ArgPlan::Reject);
    }
    if is_nullable(&shape.td) {
        let fits = nullable_inner(&shape.concrete)
            .and_then(|inner| ctx.loader().find_concrete_type(inner).ok())
            .is_some_and(|inner| inner == boxed);
        return Ok(if fits {
            ArgPlan::NullableSome
        } else {
            ArgPlan::Reject
        });
    }
    Ok(match (Prim::of_type(&boxed), Prim::of_type(&shape.td)) {
        (Some(from), Some(to)) if from.can_widen_to(to) => ArgPlan::Widen { from, to },
        _ => ArgPlan::Reject,
    })
}

/// Build `Nullable<T>` holding the value boxed in `arg`.
pub(crate) fn nullable_with_value<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    shape: &ParamShape,
    arg: ObjectRef<'gc>,
) -> Result<StackValue<'gc>, StepResult> {
    let lookup = shape.concrete.make_lookup();
    let instance = ctx
        .reflection_new_object_with_lookup(shape.td, &lookup)
        .map_err(|e| StepResult::Error(e.into()))?;
    let layout = instance.instance_storage.layout().clone();
    // `Nullable<T>`'s fields are private BCL layout, so they are found by name.
    let field = |names: [&str; 2]| {
        layout
            .fields
            .iter()
            .find(|(key, _)| names.contains(&key.name.as_ref()))
            .map(|(_, value)| value)
    };
    let (Some(has_value), Some(value)) =
        (field(["hasValue", "_hasValue"]), field(["value", "_value"]))
    else {
        return Err(StepResult::internal_error(
            "Nullable<T> layout has no hasValue/value fields",
        ));
    };
    let (value_position, value_size) = (value.position.as_usize(), value.layout.size().as_usize());
    let copied = arg.as_heap_storage(|storage| match storage {
        HeapStorage::Boxed(boxed) => boxed.instance_storage.with_data(|source| {
            instance.instance_storage.with_data_mut(|target| {
                target[has_value.position.as_usize()] = 1;
                target[value_position..value_position + value_size]
                    .copy_from_slice(&source[..value_size]);
            });
            true
        }),
        _ => false,
    });
    if !copied {
        return Err(StepResult::internal_error(
            "Nullable<T> argument is not boxed",
        ));
    }
    Ok(StackValue::ValueType(Box::new(instance)))
}

/// How well a requested parameter type matches a declared one in `Type.GetConstructor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TypeFit {
    Exact,
    Convertible,
    No,
}

/// Compare `wanted` against a declared parameter type the way the default binder does: identical
/// types first, then reference conversions and primitive or enum widening.
pub(crate) fn type_fit<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    wanted: &dotnet_types::runtime::RuntimeType,
    declared: &dotnet_types::runtime::RuntimeType,
) -> Result<TypeFit, VmError> {
    if wanted == declared {
        return Ok(TypeFit::Exact);
    }
    let loader = ctx.loader();
    let (wanted, declared) = (
        wanted.to_concrete(loader.as_ref()),
        declared.to_concrete(loader.as_ref()),
    );
    if let (Ok(from), Ok(to)) = (
        loader.find_concrete_type(wanted.clone()),
        loader.find_concrete_type(declared.clone()),
    ) && let (Some(from), Some(to)) = (Prim::of_type(&from), Prim::of_type(&to))
    {
        return Ok(if from.can_widen_to(to) {
            TypeFit::Convertible
        } else {
            TypeFit::No
        });
    }
    reference_type_fit(wanted, declared, |wanted, declared| {
        ctx.is_a(wanted, declared)
    })
}

/// Classify the reference-conversion part of `type_fit`, preserving metadata failures as host VM
/// errors so constructor selection cannot mistake an unresolved type for an ordinary mismatch.
fn reference_type_fit(
    wanted: ConcreteType,
    declared: ConcreteType,
    is_a: impl FnOnce(ConcreteType, ConcreteType) -> Result<bool, TypeResolutionError>,
) -> Result<TypeFit, VmError> {
    if is_a(wanted, declared)? {
        Ok(TypeFit::Convertible)
    } else {
        Ok(TypeFit::No)
    }
}

/// Whether every differing parameter of `a` is more specific than `b`.
pub(crate) fn constructor_more_specific<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    a: &MethodDescription,
    b: &MethodDescription,
    lookup: &GenericLookup,
) -> Result<bool, VmError> {
    let mut better = false;
    for (a_param, b_param) in a
        .signature()
        .parameters
        .iter()
        .zip(&b.signature().parameters)
    {
        let (ParameterType::Value(a_ty), ParameterType::Value(b_ty)) = (&a_param.1, &b_param.1)
        else {
            return Ok(false);
        };
        let a_ty = ctx.reflection_make_runtime_type_for_method(a.clone(), lookup, a_ty);
        let b_ty = ctx.reflection_make_runtime_type_for_method(b.clone(), lookup, b_ty);
        match type_fit(ctx, &a_ty, &b_ty)? {
            TypeFit::Exact => {}
            TypeFit::Convertible => better = true,
            TypeFit::No => return Ok(false),
        }
    }
    Ok(better)
}

#[cfg(test)]
mod type_fit_error_tests {
    use super::*;
    use dotnet_types::{
        TypeResolver, comparer::TypeComparer, error::TypeResolutionError, resolution::ResolutionS,
    };
    use dotnetdll::prelude::{Module, Resolution, TypeDefinition};

    struct ResolutionFailingResolver;

    impl TypeResolver for ResolutionFailingResolver {
        fn corlib_type(&self, name: &str) -> Result<TypeDescription, TypeResolutionError> {
            Err(TypeResolutionError::TypeNotFound(name.into()))
        }

        fn locate_type(
            &self,
            _resolution: ResolutionS,
            _handle: UserType,
        ) -> Result<TypeDescription, TypeResolutionError> {
            Err(TypeResolutionError::TypeNotFound(
                "synthetic missing comparison type".into(),
            ))
        }

        fn find_concrete_type(
            &self,
            _ty: ConcreteType,
        ) -> Result<TypeDescription, TypeResolutionError> {
            Err(TypeResolutionError::TypeNotFound(
                "synthetic missing comparison type".into(),
            ))
        }
    }

    #[test]
    fn reference_type_fit_preserves_resolution_errors_as_host_vm_errors() {
        let resolver = ResolutionFailingResolver;
        let comparer = TypeComparer::new(&resolver);

        assert_eq!(
            reference_type_fit(
                ConcreteType::new(ResolutionS::NULL, BaseType::String),
                ConcreteType::new(ResolutionS::NULL, BaseType::Object),
                |wanted, declared| comparer.is_assignable_to(&wanted, &declared),
            ),
            Ok(TypeFit::Convertible),
            "a successful reference assignment remains a conversion"
        );
        assert_eq!(
            reference_type_fit(
                ConcreteType::new(ResolutionS::NULL, BaseType::Int32),
                ConcreteType::new(ResolutionS::NULL, BaseType::Int64),
                |wanted, declared| comparer.is_assignable_to(&wanted, &declared),
            ),
            Ok(TypeFit::No),
            "an ordinary type mismatch remains a no-match result"
        );

        // Distinct metadata references force the comparer to resolve both definitions. The
        // synthetic resolver fails there, exercising the production comparison error path.
        let mut resolution = Resolution::new(Module::new("reflection-fit-errors.dll"));
        let wanted_index =
            resolution.push_type_definition(TypeDefinition::new(None, "MissingWanted"));
        let declared_index =
            resolution.push_type_definition(TypeDefinition::new(None, "MissingDeclared"));
        let user_type = |index| {
            ConcreteType::new(
                ResolutionS::NULL,
                BaseType::Type {
                    source: TypeSource::User(UserType::Definition(index)),
                    value_kind: None,
                },
            )
        };
        assert_eq!(
            reference_type_fit(
                user_type(wanted_index),
                user_type(declared_index),
                |wanted, declared| { comparer.is_assignable_to(&wanted, &declared) }
            ),
            Err(VmError::TypeResolution(TypeResolutionError::TypeNotFound(
                "synthetic missing comparison type".into(),
            ))),
            "a comparer resolution failure must cross the constructor-selection helper as a host VmError"
        );
    }
}
