//! Virtual Execution System (VES) operations and trait definitions.
//!
//! This module defines the trait hierarchy used by instruction handlers and intrinsics
//! to interact with the VM state. This abstraction layer decouples the execution logic
//! from the concrete `VesContext` implementation.
//!
//! # Trait Hierarchy
//!
//! - [`VesOps`]: The unified trait that combines all other operational traits.
//! - [`VmStackOps`]: VM-local stack operations (frame and slot access helpers).
//! - [`VmCallOps`]: VM-local frame management and method dispatch operations.
//! - [`ExceptionOps`]: Exception throwing and flow control (leave, endfinally).
//! - [`VmResolutionOps`]: VM-local type and method resolution services.
//! - [`RawMemoryOps`]: Low-level, unsafe memory access for unaligned reads/writes.
//! - [`VmReflectionOps`]: VM-local reflection and runtime type lookup operations.
//!
//! # Usage
//!
//! Handlers and intrinsics bound their context parameter by the narrowest traits they use
//! (for example `T: EvalStackOps<'gc>` or `T: TypedStackOps<'gc>`); `VesOps` is for code
//! that genuinely needs the whole VM surface.
//!
use crate::{
    ByteOffset, MethodInfo, ResolutionContext, StackSlotIndex, StepResult,
    resolver::VmResolverService,
    stack::StackFrame,
    state::{ReflectionRegistry, SharedGlobalState, StaticStorageManager},
    sync::Arc,
};
use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, MemoryAccessError, PointerDeserializationError, TypeResolutionError},
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    runtime::RuntimeType,
};
use dotnet_value::{
    StackValue,
    object::{Object as ObjectInstance, ObjectRef},
    pointer::{ManagedPtrInfo, PointerOrigin},
};
use dotnet_vm_data::frame_alloc::FrameAllocationError;
use dotnetdll::prelude::{FieldSource, MethodSource, MethodType};
use gc_arena::Mutation;

pub use dotnet_runtime_memory::ops::MemoryOps;
pub use dotnet_vm_ops::ops::{
    ArgumentOps, CallArgumentBufferOps, EvalStackOps, ExceptionContext, ExceptionOps, LoaderOps,
    LocalOps, PInvokeContext, RawMemoryOps, ReflectionOps, ResolutionOps, SimdCapabilityOps,
    SimdIntrinsicHost as VmSimdIntrinsicHost, StackOps, StaticsOps, ThreadOps, TypedStackOps,
    VariableOps, VesBaseOps, VesInternals,
};

pub trait VmStackOps<'gc>: StackOps<'gc> {
    fn current_frame(&self) -> &StackFrame<'gc>;
    fn current_frame_mut(&mut self) -> &mut StackFrame<'gc>;

    fn get_slot(&self, index: StackSlotIndex) -> StackValue<'gc>;
    fn get_slot_ref(&self, index: StackSlotIndex) -> &StackValue<'gc>;
    fn set_slot(&mut self, index: StackSlotIndex, value: StackValue<'gc>);
    /// A byref to local `index`: into its stable frame home. Unsupported address-taking
    /// returns an error.
    fn local_address(
        &self,
        index: crate::LocalIndex,
    ) -> Result<StackValue<'gc>, TypeResolutionError>;
    /// A byref to argument `index`: into its stable frame home. Unsupported address-taking
    /// returns an error.
    fn argument_address(
        &self,
        index: crate::ArgumentIndex,
    ) -> Result<StackValue<'gc>, TypeResolutionError>;
}

pub trait VmRawMemoryOps<'gc>: RawMemoryOps<'gc> {
    /// Observes an address without retaining an owner or access guard.
    /// Callers must separately ensure the requirements for any subsequent access.
    fn resolve_address(
        &self,
        origin: &PointerOrigin<'gc>,
        offset: ByteOffset,
    ) -> Result<std::ptr::NonNull<u8>, MemoryAccessError>;

    fn localloc(&mut self, size: usize) -> Result<std::ptr::NonNull<u8>, FrameAllocationError>;
}

/// Decodes serialized managed pointers through the CallStack-owned Heap cache.
pub trait VmManagedPtrDecodeCacheOps<'gc> {
    /// Reads one complete serialized pointer using a caller-owned, traced cache.
    ///
    /// The mutation token brands decoded Heap handles with the active arena
    /// lifetime. FrameHome and Static bases are still resolved by the VM context.
    fn read_managed_ptr_with_heap_cache(
        &mut self,
        source: &[u8],
        gc: &Mutation<'gc>,
    ) -> Result<ManagedPtrInfo<'gc>, PointerDeserializationError>;
}

pub trait VmResolutionOps<'gc>: ResolutionOps<'gc> {
    fn current_context(&self) -> ResolutionContext<'_>;
    fn with_generics<'b>(&self, lookup: &'b GenericLookup) -> ResolutionContext<'b>;
}

/// The input to unified method dispatch.
///
/// Most instruction handlers begin with a metadata [`MethodSource`] and let unified dispatch
/// resolve it in the current context. `callvirt` already needs that resolution to locate its
/// receiver, so it passes the result through this variant rather than resolving the same source
/// a second time.
pub enum UnifiedDispatchTarget<'a> {
    Source(&'a MethodSource),
    Resolved(MethodDescription, GenericLookup),
}

pub trait IntrinsicDispatchOps<'gc> {
    fn is_intrinsic_field_cached(&self, field: FieldDescription) -> bool;
    fn is_intrinsic_cached(&self, method: MethodDescription) -> bool;
    fn execute_intrinsic_field(
        &mut self,
        field: FieldDescription,
        type_generics: Arc<[ConcreteType]>,
        is_address: bool,
    ) -> StepResult;
    fn dispatch_intrinsic_constructor(
        &mut self,
        method: MethodDescription,
        lookup: &GenericLookup,
        kind: dotnet_vm_ops::effects::NativeConstructorKind,
        constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
    ) -> StepResult;
}

/// Borrowed reflection lookup key; owned transport is created only for a miss.
#[cfg(feature = "multithreading")]
pub enum ReflectionObjectKey<'a> {
    Type(&'a RuntimeType),
    Method(&'a MethodDescription, &'a GenericLookup),
    Field(&'a FieldDescription, &'a GenericLookup),
    Property(&'a MethodDescription, &'a GenericLookup),
}

pub trait ReflectionLookupOps<'gc> {
    #[cfg(feature = "multithreading")]
    fn await_token_object(&mut self, key: ReflectionObjectKey<'_>) -> Option<StepResult>;

    #[cfg(feature = "multithreading")]
    fn push_reflection_object_on_miss(
        &mut self,
        key: ReflectionObjectKey<'_>,
        count: usize,
    ) -> Option<StepResult>;

    fn get_runtime_method_index(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> usize;
    fn get_runtime_type(&mut self, target: RuntimeType) -> ObjectRef<'gc>;
    fn get_runtime_method_obj(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> ObjectRef<'gc>;
    fn get_runtime_field_obj(
        &mut self,
        field: FieldDescription,
        lookup: GenericLookup,
    ) -> ObjectRef<'gc>;
}

pub trait VmReflectionOps<'gc>:
    ReflectionOps<'gc> + IntrinsicDispatchOps<'gc> + ReflectionLookupOps<'gc> + MemoryOps<'gc>
{
    fn pre_initialize_reflection(&mut self);
    fn make_runtime_type(&self, ctx: &ResolutionContext<'_>, source: &MethodType) -> RuntimeType;
    fn locate_field(
        &self,
        handle: FieldSource,
    ) -> Result<(FieldDescription, GenericLookup), TypeResolutionError>;
    fn resolve_runtime_type(&self, obj: ObjectRef<'gc>) -> Result<RuntimeType, ExecutionError>;
    fn resolve_runtime_method(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<(MethodDescription, GenericLookup), ExecutionError>;
    fn resolve_runtime_field(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<(FieldDescription, GenericLookup), ExecutionError>;
    fn lookup_method_by_index(&self, index: usize) -> (MethodDescription, GenericLookup);
    fn reflection(&self) -> ReflectionRegistry<'_, 'gc>;
}

pub trait VmLoaderOps: LoaderOps {
    fn resolver(&self) -> VmResolverService;
    fn shared(&self) -> &Arc<SharedGlobalState>;
}

#[derive(Clone)]
pub enum StaticFieldKind {
    Load { volatile: bool },
    Store { volatile: bool },
    Address,
}

#[derive(Clone)]
pub struct StaticFieldAction {
    pub field: FieldDescription,
    pub generics: GenericLookup,
    pub kind: StaticFieldKind,
}

pub trait VmStaticsOps<'gc>: StaticsOps<'gc> {
    fn statics(&self) -> &StaticStorageManager;
    fn start_static_field(&mut self, action: StaticFieldAction) -> StepResult;
}

pub trait VmCallOps<'gc>: CallArgumentBufferOps<'gc> {
    fn return_frame(&mut self) -> StepResult;

    fn construct_intrinsic_value(
        &mut self,
        method: MethodDescription,
        lookup: &GenericLookup,
    ) -> StepResult;

    fn publish_constructor_home(
        &mut self,
        home: dotnet_vm_data::frame_homes::ConstructorResult,
    ) -> Result<(), TypeResolutionError>;

    fn construct_managed(
        &mut self,
        object_type: TypeDescription,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult;

    fn constructor_frame(
        &mut self,
        instance: ObjectInstance<'gc>,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
    ) -> Result<(), TypeResolutionError>;

    fn call_frame(
        &mut self,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
    ) -> Result<(), TypeResolutionError>;

    fn invocation_destination_for_count(
        &self,
        argument_count: usize,
    ) -> Result<dotnet_vm_data::FrameReturnDestination, crate::error::VmError>;

    fn redirect_destination_for_count(
        &self,
        argument_count: usize,
    ) -> Result<dotnet_vm_data::FrameReturnDestination, crate::error::VmError>;

    fn entrypoint_frame(
        &mut self,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        args: Vec<StackValue<'gc>>,
    ) -> Result<(), TypeResolutionError>;

    fn dispatch_method(&mut self, method: MethodDescription, lookup: GenericLookup) -> StepResult;

    /// Forward the current invocation, retaining its original return destination.
    fn redirect_method(&mut self, method: MethodDescription, lookup: GenericLookup) -> StepResult;

    fn unified_dispatch(
        &mut self,
        target: UnifiedDispatchTarget<'_>,
        this_type: Option<TypeDescription>,
        ctx: Option<&ResolutionContext<'_>>,
    ) -> StepResult;

    fn unified_dispatch_tail(
        &mut self,
        target: UnifiedDispatchTarget<'_>,
        this_type: Option<TypeDescription>,
        ctx: Option<&ResolutionContext<'_>>,
    ) -> StepResult;

    fn unified_dispatch_jmp(
        &mut self,
        source: &MethodSource,
        ctx: Option<&ResolutionContext<'_>>,
    ) -> StepResult;

    /// After virtual resolution in `ldvirtftn`, enrich the lookup from the receiver object's
    /// type generics (parallel to `merge_receiver_lookup_for_virtual_dispatch`) and rebind it
    /// to the resolved method's declaring-type arity (parallel to `rebind_lookup_to_resolved_method`).
    /// This ensures that when the stored delegate is later invoked, its frame has the full
    /// generic context of the declaring type rather than the (potentially narrower) reference type.
    fn rebind_lookup_for_ldftn(
        &self,
        lookup: &mut GenericLookup,
        receiver: &ObjectRef<'gc>,
        resolved: &MethodDescription,
    );
}

pub trait VmExceptionContext<'gc>:
    ExceptionContext<'gc>
    + TypedStackOps<'gc>
    + VmResolutionOps<'gc>
    + VmReflectionOps<'gc>
    + VmLoaderOps
    + MemoryOps<'gc>
    + VesInternals<'gc>
    + VesBaseOps
{
}

pub trait VmPInvokeContext<'gc>:
    PInvokeContext<'gc>
    + VmStackOps<'gc>
    + VmRawMemoryOps<'gc>
    + ExceptionOps<'gc>
    + VmResolutionOps<'gc>
    + VesInternals<'gc>
    + VmLoaderOps
    + MemoryOps<'gc>
    + VesBaseOps
{
}

pub trait VesOps<'gc>:
    dotnet_vm_ops::effects::NativeIntrinsicHost<'gc>
    + PInvokeContext<'gc>
    + VmStackOps<'gc>
    + VmRawMemoryOps<'gc>
    + VmManagedPtrDecodeCacheOps<'gc>
    + VmResolutionOps<'gc>
    + VmReflectionOps<'gc>
    + VmLoaderOps
    + VmStaticsOps<'gc>
    + ThreadOps
    + VmCallOps<'gc>
    + VmSimdIntrinsicHost<'gc>
    + dotnet_intrinsics_string::IntrinsicStringHost<'gc>
    + dotnet_intrinsics_delegates::DelegateInvokeHost<'gc>
    + dotnet_intrinsics_reflection::ReflectionIntrinsicHost<'gc>
    + dotnet_intrinsics_span::SpanIntrinsicHost<'gc>
    + dotnet_intrinsics_threading::ThreadingIntrinsicHost<'gc>
    + dotnet_intrinsics_unsafe::UnsafeIntrinsicHost<'gc>
{
    #[cfg(test)]
    fn run(&mut self) -> crate::dispatch::DriverOutcome;
    fn handle_return(&mut self) -> StepResult;
    fn handle_exception(&mut self) -> StepResult;
}
