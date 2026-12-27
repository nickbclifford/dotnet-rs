//! Reflection intrinsic handlers and runtime reflection host interfaces.
//!
//! This crate provides `#[dotnet_intrinsic]` handlers for reflection-heavy
//! runtime surfaces (`System.Type`, `System.RuntimeType`,
//! `System.Reflection.MethodInfo`, and related metadata helpers), along with
//! shared conversion/caching utilities used by those handlers.
//!
//! [`RuntimeTypeContext`] is the signature-resolution seam used by
//! `common::make_runtime_type`: callers provide type lookup and generic-owner
//! context (`reflection_locate_type`, `reflection_type_owner`,
//! `reflection_method_owner`) so metadata signatures can be converted into
//! concrete [`RuntimeType`] values.
//!
//! ## Host Trait
//!
//! VM contexts integrating this crate implement [`ReflectionIntrinsicHost`],
//! which combines the baseline VM contract
//! (`dotnet_vm_ops::ops::ReflectionBaseOps<'gc>`) with this crate's
//! [`ResolutionContextHost`] and [`ReflectionRegistryHost`] extension traits.
//! Together, these traits provide stack/exception operations, reflection type
//! construction, invocation hooks, and runtime-object caching/index registries
//! needed by reflection intrinsics.
//!
//! See `docs/BUILD_TIME_CODE_GENERATION.md` for how `#[dotnet_intrinsic]`
//! handlers in this crate are discovered and wired into generated intrinsic
//! dispatch tables.

use dotnet_types::{
    TypeDescription,
    error::TypeResolutionError,
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    resolution::ResolutionS,
    runtime::RuntimeType,
};
use dotnet_value::{
    StackValue,
    layout::LayoutManager,
    object::{Object, ObjectRef},
};
use dotnet_vm_data::MethodInfo;
use dotnet_vm_ops::{
    NULL_REF_MSG,
    ops::{ReflectionBaseOps, TypeLayoutOps},
};
use dotnetdll::prelude::{MethodType, UserType};
use std::sync::Arc;

pub mod attribute_data;
pub mod common;
pub mod dynamic_method;
pub mod fields;
mod invoke_args;
pub mod method_body;
pub mod methods;
pub mod parameters;
pub mod pseudo_attributes;
pub mod resources;
mod serialized_type;
pub mod types;

pub trait RuntimeTypeContext {
    fn reflection_locate_type(
        &self,
        handle: UserType,
    ) -> Result<TypeDescription, TypeResolutionError>;

    fn reflection_type_owner(&self) -> Option<TypeDescription>;

    fn reflection_method_owner(&self) -> Option<MethodDescription>;
}

pub trait ResolutionContextHost<'gc>: TypeLayoutOps {
    fn reflection_make_runtime_type_with_lookup(
        &self,
        source: &MethodType,
        lookup: &GenericLookup,
    ) -> RuntimeType;

    fn reflection_make_runtime_type_for_method(
        &self,
        method: MethodDescription,
        lookup: &GenericLookup,
        source: &MethodType,
    ) -> RuntimeType;

    fn reflection_is_value_type_with_lookup(
        &self,
        td: TypeDescription,
        lookup: &GenericLookup,
    ) -> Result<bool, TypeResolutionError>;

    fn reflection_new_object_with_lookup(
        &self,
        td: TypeDescription,
        lookup: &GenericLookup,
    ) -> Result<Object<'gc>, TypeResolutionError>;

    fn reflection_method_info(
        &self,
        method: MethodDescription,
        lookup: &GenericLookup,
    ) -> Result<MethodInfo<'static>, TypeResolutionError>;

    fn reflection_empty_generics(&self) -> GenericLookup;

    /// The assembly of the managed method that called the running intrinsic.
    fn reflection_calling_assembly(&self) -> ResolutionS;

    fn reflection_constructor_frame(
        &mut self,
        instance: Object<'gc>,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
    ) -> Result<(), dotnet_types::error::VmError>;

    fn reflection_type_layout(
        &self,
        t: ConcreteType,
    ) -> Result<Arc<LayoutManager>, TypeResolutionError> {
        self.type_layout(t)
    }
}

pub trait ReflectionRegistryHost<'gc> {
    /// Verify a newly allocated canonical candidate before publishing it.
    #[cfg(all(feature = "multithreading", debug_assertions))]
    fn reflection_assert_canonical_owner(&self, object: ObjectRef<'gc>);

    /// Whether a newly materialized assembly must be requested from another arena.
    fn reflection_assembly_requires_homing(&self) -> bool {
        false
    }

    /// Whether a newly materialized runtime type must be requested from another arena.
    fn reflection_type_requires_homing(&self) -> bool {
        false
    }

    /// Whether a newly materialized runtime method must be requested from another arena.
    fn reflection_method_requires_homing(&self) -> bool {
        false
    }

    fn reflection_cached_runtime_assembly(&self, resolution: ResolutionS)
    -> Option<ObjectRef<'gc>>;

    fn reflection_cache_runtime_assembly(
        &self,
        resolution: ResolutionS,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc>;

    fn reflection_runtime_assembly_resolution(&self, object: ObjectRef<'gc>)
    -> Option<ResolutionS>;

    fn reflection_cached_runtime_type(&self, target: &RuntimeType) -> Option<ObjectRef<'gc>>;

    /// Publish a candidate and cache the canonical object in this arena.
    fn reflection_cache_runtime_type(
        &self,
        target: RuntimeType,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc>;

    fn reflection_heap_object_type(&self, object: ObjectRef<'gc>) -> RuntimeType;

    fn reflection_runtime_type_index_get_or_insert(&self, target: RuntimeType) -> usize;

    fn reflection_runtime_type_by_index(&self, index: usize) -> RuntimeType;

    fn reflection_runtime_type_try_by_index(&self, index: usize) -> Option<RuntimeType>;

    fn reflection_runtime_method_index_get_or_insert(
        &self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> usize;

    fn reflection_runtime_method_by_index(
        &self,
        index: usize,
    ) -> (MethodDescription, GenericLookup);

    fn reflection_runtime_field_index_get_or_insert(
        &self,
        field: FieldDescription,
        lookup: GenericLookup,
    ) -> usize;

    fn reflection_runtime_field_by_index(&self, index: usize) -> (FieldDescription, GenericLookup);

    fn reflection_runtime_field_try_by_index(
        &self,
        index: usize,
    ) -> Option<(FieldDescription, GenericLookup)>;

    fn reflection_cached_runtime_method_obj(
        &self,
        method: &MethodDescription,
        lookup: &GenericLookup,
    ) -> Option<ObjectRef<'gc>>;

    fn reflection_cache_runtime_method_obj(
        &self,
        method: MethodDescription,
        lookup: GenericLookup,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc>;

    fn reflection_cached_runtime_field_obj(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
    ) -> Option<ObjectRef<'gc>>;

    fn reflection_cache_runtime_field_obj(
        &self,
        field: FieldDescription,
        lookup: GenericLookup,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc>;

    fn reflection_cached_accessor_member_obj(
        &self,
        accessor: &MethodDescription,
        lookup: &GenericLookup,
    ) -> Option<ObjectRef<'gc>>;

    fn reflection_cache_accessor_member_obj(
        &self,
        accessor: MethodDescription,
        lookup: GenericLookup,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc>;

    #[cfg(feature = "multithreading")]
    fn reflection_push_canonical_array_on_miss(
        &mut self,
        keys: Vec<dotnet_vm_ops::effects::CanonicalKey>,
        count: usize,
        element: dotnet_types::WellKnown,
    ) -> Option<dotnet_vm_data::StepResult>;

    /// Replace the operand window with the canonical object on a service miss.
    #[cfg(feature = "multithreading")]
    fn reflection_push_canonical_on_miss(
        &mut self,
        key: dotnet_vm_ops::effects::CanonicalKey,
        count: usize,
    ) -> Option<dotnet_vm_data::StepResult>;

    #[cfg(feature = "multithreading")]
    fn reflection_box_pointer_on_miss(
        &mut self,
        target: RuntimeType,
        bytes: &[u8],
    ) -> Option<dotnet_vm_data::StepResult>;
}

/// Access to the same static slots used by field instructions.
pub trait ReflectionStaticFieldHost<'gc> {
    fn reflection_static_initialized(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
    ) -> bool;
    fn reflection_static_read(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
    ) -> Result<StackValue<'gc>, dotnet_types::error::VmError>;
    fn reflection_static_write(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
        value: Option<StackValue<'gc>>,
    ) -> Result<(), dotnet_types::error::VmError>;
}

dotnet_vm_ops::trait_alias! {
    pub trait ReflectionIntrinsicHost<'gc> =
        ReflectionBaseOps<'gc>
        + ResolutionContextHost<'gc>
        + ReflectionRegistryHost<'gc>
        + ReflectionStaticFieldHost<'gc>;
}
