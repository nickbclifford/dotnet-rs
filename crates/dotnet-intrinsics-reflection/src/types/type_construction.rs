use crate::ReflectionIntrinsicHost;
use dotnet_macros::dotnet_intrinsic;
#[cfg(feature = "generic-constraint-validation")]
use dotnet_types::error::TypeResolutionError;
#[cfg(feature = "generic-constraint-validation")]
use dotnet_types::generics::ConcreteType;
use dotnet_types::{
    error::ExecutionError, generics::GenericLookup, members::MethodDescription,
    runtime::RuntimeType,
};
use dotnet_value::{
    StackValue,
    object::{ArrayShape, HeapStorage, ObjectRef, Vector},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::array_allocation::new_array;
use dotnet_vm_ops::effects::{
    NativeInvocation, NativeOperandView, NativeResult, NativeSelection, VmEffects,
};
use dotnet_vm_ops::ops::TypedStackOps;

#[dotnet_intrinsic(
    "static void System.Runtime.CompilerServices.RuntimeHelpers::RunClassConstructor(System.RuntimeTypeHandle)"
)]
pub async fn intrinsic_runtime_helpers_run_class_constructor(mut fx: VmEffects) -> NativeResult {
    let (description, generics) = {
        let mut vm = fx.vm().await?;
        vm.with(|region| region.class_constructor_target())??
    };
    fx.ensure_initialized(description, generics).await
}

/// Why the CLR refuses to make an array of `element`, as the message of its `NotSupportedException`.
fn unsupported_element<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &T,
    element: &RuntimeType,
) -> Option<&'static str> {
    let byref_like = match element {
        RuntimeType::ByRef(_)
        | RuntimeType::TypeParameter { .. }
        | RuntimeType::MethodParameter { .. } => return Some("Type is not supported."),
        RuntimeType::Void => return Some("Arrays of System.Void are not supported."),
        // An array of pointers is allowed whatever they point to.
        RuntimeType::Pointer(_)
        | RuntimeType::ValuePointer(..)
        | RuntimeType::FunctionPointer(_) => return None,
        RuntimeType::TypedReference => true,
        RuntimeType::Type(td) | RuntimeType::Generic(td, _) => {
            crate::invoke_args::is_byref_like(ctx, td)
        }
        // Arrays, primitives, `object` and `string`.
        _ => false,
    };
    if byref_like {
        Some("Cannot create arrays of ByRef-like values.")
    } else {
        contains_generic_parameters(element).then_some("Cannot create arrays of open type.")
    }
}

/// The CLR's `TypeLoadException` for an array type with more than [`ArrayShape::MAX_RANK`]
/// dimensions.
fn throw_rank_too_large<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    element: RuntimeType,
    rank: usize,
) -> StepResult {
    let array = RuntimeType::Array(Box::new(element), rank as u32);
    let loader = ctx.loader().as_ref();
    let message = format!(
        "'{}' from assembly '{}' has too many dimensions.",
        array.display_name(loader),
        array.assembly_display_name(loader).unwrap_or_default(),
    );
    ctx.throw_by_name_with_message("System.TypeLoadException", &message)
}

/// Every `Array.CreateInstance` and `Array.CreateInstanceFromArrayType` overload ends here. The
/// support library checks the arguments first; what depends on the type is checked here, before
/// the dimensions, as in the CLR.
#[dotnet_intrinsic("static System.Array DotnetRs.ArrayOps::Create(System.Type, int[], int[])")]
pub fn intrinsic_array_create<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let int32s = |array: ObjectRef<'gc>| {
        array.try_as_vector(|v: &Vector<'gc>| v.int32_elements().collect::<Vec<_>>())
    };
    let lower_bounds = ctx.pop_obj();
    let lengths = ctx.pop_obj();
    let element = ctx.pop_obj();
    let lengths = dotnet_vm_ops::vm_try!(int32s(lengths));
    let lower_bounds = if lower_bounds.0.is_some() {
        dotnet_vm_ops::vm_try!(int32s(lower_bounds))
    } else {
        vec![0; lengths.len()]
    };
    if lengths.is_empty() || lengths.len() != lower_bounds.len() {
        return StepResult::internal_error("ArrayOps.Create needs one length per dimension");
    }

    let element = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, element));
    if let Some(message) = unsupported_element(ctx, &element) {
        return ctx.throw_by_name_with_message("System.NotSupportedException", message);
    }
    if lengths.len() > ArrayShape::MAX_RANK {
        return throw_rank_too_large(ctx, element, lengths.len());
    }
    let bounds: Vec<_> = lower_bounds.into_iter().zip(lengths).collect();
    let element = element.to_concrete(ctx.loader().as_ref());
    let array = dotnet_vm_ops::step_try!(new_array(ctx, element, ArrayShape::from_bounds(&bounds)));
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let array = ctx.alloc_vec_ref(gc, array);
    ctx.push_obj(array);
    StepResult::Continue
}

pub fn activator_default_select<'gc, T: ReflectionIntrinsicHost<'gc>>(
    _ctx: &T,
    _operands: NativeOperandView<'_, 'gc>,
    method: &MethodDescription,
    _generics: &GenericLookup,
) -> NativeSelection {
    tracing::debug!(reflection_invoke_path = "async");
    NativeSelection::Async(NativeInvocation {
        start: 0,
        length: 0,
        parameter_count: method.signature().parameters.len(),
    })
}

#[dotnet_intrinsic("static object System.Activator::CreateInstance()", select = activator_default_select)]
#[dotnet_intrinsic("object System.RuntimeType::CreateInstanceDefaultCtor(bool, bool)", select = activator_default_select)]
pub async fn activator_default_async(fx: VmEffects) -> NativeResult {
    crate::methods::run_reflection_call(fx).await
}

/// What `Activator.CreateInstance(Type, object[])` creates once its operands are validated.
pub enum ActivatorTarget<'gc> {
    /// Run the constructor using the regular or intrinsic-constructor allocation path.
    Constructor(MethodDescription, GenericLookup),
    /// A value type with no matching constructor and no arguments: its boxed default value.
    Default(ObjectRef<'gc>),
}

/// Resolve `Activator.CreateInstance(Type, object[])` the way the CLR does, raising its managed
/// exceptions: `ArgumentNullException` for a null type, `ArgumentException` for an open generic,
/// `NotSupportedException` for a byref-like type, and `MissingMethodException` when no public
/// constructor binds or the type is abstract. With no arguments, a value type without a matching
/// constructor produces its default value. Among several binding constructors the one needing the
/// fewest conversions wins, with equally ranked candidates reported as ambiguous.
pub fn activator_target<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    target: ObjectRef<'gc>,
    parameters: ObjectRef<'gc>,
) -> Result<ActivatorTarget<'gc>, StepResult> {
    if target.0.is_none() {
        return Err(ctx.throw_by_name_with_message(
            "System.ArgumentNullException",
            "Value cannot be null. (Parameter 'type')",
        ));
    }
    let runtime = crate::common::resolve_runtime_type(ctx, target).map_err(|_| {
        ctx.throw_by_name_with_message("System.ArgumentException", "Arg_MustBeType")
    })?;
    if contains_generic_parameters(&runtime) {
        let message = format!(
            "Cannot create an instance of {} because Type.ContainsGenericParameters is true.",
            runtime.get_name()
        );
        return Err(ctx.throw_by_name_with_message("System.ArgumentException", &message));
    }
    let (td, lookup) = match &runtime {
        RuntimeType::Type(td) => (*td, GenericLookup::default()),
        RuntimeType::Generic(td, args) => (
            *td,
            GenericLookup::new(
                args.iter()
                    .map(|arg| arg.to_concrete(ctx.loader().as_ref()))
                    .collect(),
            ),
        ),
        // Arrays declare no constructors that `Activator` binds.
        RuntimeType::Vector(_) | RuntimeType::Array(..) => {
            return Err(missing_constructor(ctx, &runtime.get_name()));
        }
        // Pointers, byrefs and `void` are not creatable.
        RuntimeType::Void
        | RuntimeType::Pointer(_)
        | RuntimeType::ByRef(_)
        | RuntimeType::ValuePointer(..)
        | RuntimeType::FunctionPointer(_) => {
            return Err(
                ctx.throw_by_name_with_message("System.ArgumentException", "Arg_MustBeType")
            );
        }
        // Primitives, `object` and `TypedReference` are ordinary CoreLib type definitions.
        other => {
            let td = ctx
                .loader()
                .find_concrete_type(other.to_concrete(ctx.loader().as_ref()))
                .map_err(|error| StepResult::Error(error.into()))?;
            (td, GenericLookup::default())
        }
    };
    if crate::invoke_args::is_byref_like(ctx, &td) {
        return Err(crate::invoke_args::throw_byref_like_value(ctx));
    }
    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let args = if parameters.0.is_none() {
        Vec::new()
    } else {
        parameters
            .try_as_vector(|vector: &dotnet_value::object::Vector<'gc>| {
                vector.object_ref_elements(&gc).collect::<Vec<_>>()
            })
            .map_err(|error| StepResult::Error(error.into()))?
    };
    let selected =
        crate::invoke_args::select_constructor(ctx, &td, &lookup, &args).map_err(|error| {
            match error {
                crate::invoke_args::ConstructorSelectionError::Ambiguous => ctx
                    .throw_by_name_with_message(
                        "System.Reflection.AmbiguousMatchException",
                        "Ambiguous match found.",
                    ),
                crate::invoke_args::ConstructorSelectionError::Resolution(error) => {
                    StepResult::Error(error)
                }
            }
        })?;
    if let Some(method) = selected {
        if td.definition().flags.abstract_type {
            let message = format!(
                "Cannot dynamically create an instance of type '{}'. Reason: Cannot create an abstract class.",
                td.type_name()
            );
            return Err(ctx.throw_by_name_with_message("System.MissingMethodException", &message));
        }
        return Ok(ActivatorTarget::Constructor(method, lookup));
    }
    let value_type = ctx
        .reflection_is_value_type_with_lookup(td, &lookup)
        .map_err(|error| StepResult::Error(error.into()))?;
    if args.is_empty() && value_type {
        let instance = ctx
            .reflection_new_object_with_lookup(td, &lookup)
            .map_err(|error| StepResult::Error(error.into()))?;
        let boxed = ObjectRef::new(gc, HeapStorage::Boxed(Box::new(instance)));
        ctx.register_new_object(&boxed);
        return Ok(ActivatorTarget::Default(boxed));
    }
    Err(missing_constructor(ctx, &td.type_name()))
}

fn missing_constructor<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    name: &str,
) -> StepResult {
    ctx.throw_by_name_with_message(
        "System.MissingMethodException",
        &format!("Constructor on type '{name}' not found."),
    )
}

/// Whether `runtime` mentions an unbound type or method generic parameter (`List<>`, or `T[]`
/// inside a generic method), which `Type.ContainsGenericParameters` reports.
fn contains_generic_parameters(runtime: &RuntimeType) -> bool {
    match runtime {
        RuntimeType::TypeParameter { .. } | RuntimeType::MethodParameter { .. } => true,
        RuntimeType::Generic(_, args) => args.iter().any(contains_generic_parameters),
        RuntimeType::Vector(inner)
        | RuntimeType::Array(inner, _)
        | RuntimeType::Pointer(inner)
        | RuntimeType::ByRef(inner)
        | RuntimeType::ValuePointer(inner, _) => contains_generic_parameters(inner),
        _ => false,
    }
}

/// Every `Activator.CreateInstance(Type, object[])` runs in the native body; validation there
/// raises the CLR's managed exceptions.
pub fn activator_select<'gc, T: ReflectionIntrinsicHost<'gc>>(
    _ctx: &T,
    operands: NativeOperandView<'_, 'gc>,
    _method: &MethodDescription,
    _generics: &GenericLookup,
) -> NativeSelection {
    if !matches!(
        (operands.peek_at(1), operands.peek_at(0)),
        (
            StackValue::ObjectRef(_),
            StackValue::ObjectRef(_) | StackValue::Int32(_)
        )
    ) {
        return NativeSelection::Reject(
            ExecutionError::InternalError(
                "Activator.CreateInstance operands are not objects".into(),
            )
            .into(),
        );
    }
    tracing::debug!(reflection_invoke_path = "async");
    NativeSelection::Async(NativeInvocation {
        start: 0,
        length: 0,
        parameter_count: 2,
    })
}

#[dotnet_intrinsic("static object System.Activator::CreateInstance(System.Type, object[])", select = activator_select)]
#[dotnet_intrinsic("static object System.Activator::CreateInstance(System.Type, bool)", select = activator_select)]
pub async fn activator_async(fx: VmEffects) -> NativeResult {
    crate::methods::run_reflection_call(fx).await
}

pub fn handle_create_instance_check_this<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let _obj = ctx.pop_obj();
    StepResult::Continue
}

pub fn handle_make_generic_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    // This check precedes operand reads, allocation and mutation, so Yield leaves the committed
    // operand window unchanged for a synchronous retry.
    if ctx.check_gc_safe_point() {
        return StepResult::Yield;
    }

    let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
    let parameters = ctx.pop_obj();
    let target = ctx.pop_obj();
    let target_rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target));

    if let RuntimeType::Type(td) | RuntimeType::Generic(td, _) = target_rt {
        let param_objs = dotnet_vm_ops::vm_try!(parameters.try_as_vector(
            |v: &dotnet_value::object::Vector<'gc>| {
                v.object_ref_elements(&gc).collect::<Vec<_>>()
            }
        ));
        let mut new_generics = Vec::with_capacity(param_objs.len());
        for p_obj in param_objs {
            new_generics.push(dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(
                ctx, p_obj
            )));
        }

        #[cfg(feature = "generic-constraint-validation")]
        {
            let loader = ctx.loader().clone();
            let new_generics_concrete: Vec<ConcreteType> = new_generics
                .iter()
                .map(|rt| rt.to_concrete(loader.as_ref()))
                .collect();
            let lookup = GenericLookup::new(new_generics_concrete);
            if let Err(error) = lookup.validate_constraints(
                td.resolution,
                loader.as_ref(),
                &td.definition().generic_parameters,
                false,
            ) {
                return match error {
                    // Type.MakeGenericType reports rejected type arguments as ArgumentException.
                    TypeResolutionError::GenericConstraintViolation(_) => ctx
                        .throw_by_name_with_message(
                            "System.ArgumentException",
                            "Generic constraint violation.",
                        ),
                    // Metadata lookup/comparison failures are host errors, not an argument mismatch.
                    error => StepResult::Error(error.into()),
                };
            }
        }

        let new_rt = RuntimeType::Generic(td, new_generics);

        #[cfg(feature = "multithreading")]
        if let Some(step) = ctx.reflection_push_canonical_on_miss(
            dotnet_vm_ops::effects::CanonicalKey::Type(new_rt.clone()),
            0,
        ) {
            return step;
        }
        let rt_obj = crate::common::get_runtime_type(ctx, new_rt);
        ctx.push_obj(rt_obj);
        StepResult::Continue
    } else {
        ctx.throw_by_name_with_message(
            "System.InvalidOperationException",
            "MakeGenericType may only be called on a type for which IsGenericTypeDefinition is true.",
        )
    }
}

pub fn handle_make_by_ref_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let target = ctx.pop_obj();

    if target.0.is_none() {
        return ctx.throw_by_name_with_message(
            "System.NullReferenceException",
            "Object reference not set to an instance of an object.",
        );
    }

    let target_rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target));
    let by_ref_rt = RuntimeType::ByRef(Box::new(target_rt));
    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.reflection_push_canonical_on_miss(
        dotnet_vm_ops::effects::CanonicalKey::Type(by_ref_rt.clone()),
        0,
    ) {
        return step;
    }
    let rt_obj = crate::common::get_runtime_type(ctx, by_ref_rt);
    ctx.push_obj(rt_obj);
    StepResult::Continue
}

pub fn handle_make_array_type<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let target = ctx.pop_obj();

    if target.0.is_none() {
        return ctx.throw_by_name_with_message(
            "System.NullReferenceException",
            "Object reference not set to an instance of an object.",
        );
    }

    let target_rt = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target));
    let array_rt = RuntimeType::Vector(Box::new(target_rt));
    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.reflection_push_canonical_on_miss(
        dotnet_vm_ops::effects::CanonicalKey::Type(array_rt.clone()),
        0,
    ) {
        return step;
    }
    let rt_obj = crate::common::get_runtime_type(ctx, array_rt);
    ctx.push_obj(rt_obj);
    StepResult::Continue
}

/// `RuntimeTypeHandle.CreateInstanceForAnotherGenericParameter`: instantiates the generic
/// definition of `type` over the given type arguments. CoreLib calls it from `ComparerHelpers`
/// (one argument) and from `ArraySortHelper<TKey, TValue>` (two) to pick a default comparer or
/// sort helper; the classes it names have empty constructors, so the object is allocated without
/// running one.
#[dotnet_intrinsic(
    "static object System.RuntimeTypeHandle::CreateInstanceForAnotherGenericParameter(System.RuntimeType, System.RuntimeType)"
)]
pub fn intrinsic_create_instance_for_another_generic_parameter<
    'gc,
    T: ReflectionIntrinsicHost<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    create_instance_for_other_generic_parameters::<_, 1>(ctx)
}

#[dotnet_intrinsic(
    "static object System.RuntimeTypeHandle::CreateInstanceForAnotherGenericParameter(System.RuntimeType, System.RuntimeType, System.RuntimeType)"
)]
pub fn intrinsic_create_instance_for_two_other_generic_parameters<
    'gc,
    T: ReflectionIntrinsicHost<'gc>,
>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    create_instance_for_other_generic_parameters::<_, 2>(ctx)
}

/// Pops `N` type arguments and the template type beneath them.
fn create_instance_for_other_generic_parameters<
    'gc,
    T: ReflectionIntrinsicHost<'gc>,
    const N: usize,
>(
    ctx: &mut T,
) -> StepResult {
    let mut arguments = Vec::with_capacity(N);
    for _ in 0..N {
        let argument = ctx.pop_obj();
        let argument = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, argument));
        arguments.push(argument.to_concrete(ctx.loader().as_ref()));
    }
    arguments.reverse();
    let template = ctx.pop_obj();
    let template = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, template));
    let (RuntimeType::Type(definition) | RuntimeType::Generic(definition, _)) = template else {
        return ctx.throw_by_name_with_message(
            "System.ArgumentException",
            "The template type must be a generic class.",
        );
    };
    let lookup = GenericLookup::new(arguments);
    let instance = dotnet_vm_ops::vm_try!(ctx.new_object_with_lookup(definition, &lookup));
    let instance = ObjectRef::new(
        ctx.gc_with_token(&ctx.no_active_borrows_token()),
        HeapStorage::Obj(Box::new(instance)),
    );
    ctx.push_obj(instance);
    StepResult::Continue
}

/// `MakeArrayType(1)` is the general one-dimensional array `T[*]`, not the vector `T[]`.
pub fn handle_make_array_type_with_rank<'gc, T: ReflectionIntrinsicHost<'gc>>(
    ctx: &mut T,
    _generics: &GenericLookup,
) -> StepResult {
    let StackValue::Int32(rank) = ctx.peek_stack_at(0) else {
        return ctx.throw_by_name_with_message(
            "System.InvalidCastException",
            "MakeArrayType requires an Int32 rank.",
        );
    };
    let StackValue::ObjectRef(target) = ctx.peek_stack_at(1) else {
        return ctx
            .throw_by_name_with_message("System.NullReferenceException", crate::NULL_REF_MSG);
    };
    if !(1..=32).contains(&rank) {
        return ctx.throw_by_name_with_message(
            "System.IndexOutOfRangeException",
            "Index was outside the bounds of the array.",
        );
    }
    let element = dotnet_vm_ops::vm_try!(crate::common::resolve_runtime_type(ctx, target));
    let array = RuntimeType::Array(Box::new(element), rank as u32);
    #[cfg(feature = "multithreading")]
    if let Some(step) = ctx.reflection_push_canonical_on_miss(
        dotnet_vm_ops::effects::CanonicalKey::Type(array.clone()),
        2,
    ) {
        return step;
    }
    ctx.pop();
    ctx.pop();
    let result = crate::common::get_runtime_type(ctx, array);
    ctx.push_obj(result);
    StepResult::Continue
}
