//! Span and `ReadOnlySpan` intrinsic handlers plus span host abstractions.
//!
//! This crate provides `#[dotnet_intrinsic]` handlers for span construction,
//! slicing/conversion, pointer-based accessors, and equality/length/indexer
//! operations used by `System.Span<T>`, `System.ReadOnlySpan<T>`, and
//! `System.MemoryExtensions` call paths.
//!
//! ## Host Trait
//!
//! VM contexts integrating this crate implement [`SpanIntrinsicHost<'gc>`], a
//! composed trait alias that extends
//! `dotnet_vm_ops::ops::SpanBaseOps<'gc>` with span-specific host seams.
//! In particular:
//!
//! - [`LayoutQueryHost`] supplies `span_type_layout`, allowing handlers to
//!   query element layout for generic `T` and compute span lengths/offsets.
//! - [`SpanPointerIntrospectionHost`] supplies `span_ptr_info`, allowing
//!   handlers to recover pointer origin plus byte offset from stack values when
//!   materializing byref-based span operations.
//!
//! Additional extension traits in this crate (`SpanObjectFactoryHost` and
//! `SpanRuntimeHost`) provide runtime object construction and dynamic dispatch
//! hooks used by conversion and helper routines.
//!
//! See `docs/BUILD_TIME_CODE_GENERATION.md` for how `#[dotnet_intrinsic]`
//! handlers are discovered and wired into generated intrinsic dispatch tables.

use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, TypeResolutionError},
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    runtime::RuntimeType,
};
use dotnet_utils::ByteOffset;
use dotnet_value::{
    StackValue,
    layout::LayoutManager,
    object::{Object, ObjectRef},
    pointer::{ManagedPtrResolver, PointerOrigin},
};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::ops::{SpanBaseOps, TypeLayoutOps};
use std::sync::Arc;

pub mod conversions;
pub mod ctor;
pub mod equality;
pub mod helpers;
pub mod search;

pub trait LayoutQueryHost: TypeLayoutOps {
    #[inline]
    fn span_type_layout(&self, t: ConcreteType) -> Result<Arc<LayoutManager>, TypeResolutionError> {
        self.type_layout(t)
    }
}

pub trait SpanPointerIntrospectionHost<'gc> {
    fn span_ptr_info(
        &mut self,
        val: &StackValue<'gc>,
    ) -> Result<(PointerOrigin<'gc>, ByteOffset), StepResult>;
}

pub trait SpanObjectFactoryHost<'gc> {
    fn span_new_object_with_type_generics(
        &self,
        td: TypeDescription,
        type_generics: Vec<ConcreteType>,
    ) -> Result<Object<'gc>, TypeResolutionError>;
}

pub trait SpanRuntimeHost<'gc> {
    fn span_resolve_runtime_field(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<(FieldDescription, GenericLookup), ExecutionError>;

    fn span_resolve_runtime_type(&self, obj: ObjectRef<'gc>)
    -> Result<RuntimeType, ExecutionError>;

    fn span_dispatch_method(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult;
}

dotnet_vm_ops::trait_alias! {
    pub trait SpanIntrinsicHost<'gc> =
        SpanBaseOps<'gc>
        + LayoutQueryHost
        + SpanPointerIntrospectionHost<'gc>
        + ManagedPtrResolver<'gc>
        + SpanObjectFactoryHost<'gc>
        + SpanRuntimeHost<'gc>;
}
