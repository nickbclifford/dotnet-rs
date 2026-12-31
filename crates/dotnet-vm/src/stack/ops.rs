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
//! - [`RuntimeAsyncOps`]: Suspending and resuming the frames of runtime-async methods.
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

pub use dotnet_runtime_memory::ops::HeapOps;
pub use dotnet_vm_ops::ops::{
    ArgumentOps, CallArgumentBufferOps, EvalStackOps, ExceptionContext, ExceptionOps, LoaderOps,
    LocalOps, PInvokeContext, RawMemoryOps, ReflectionOps, ResolutionOps, SimdCapabilityOps,
    SimdIntrinsicHost as VmSimdIntrinsicHost, StackOps, StringStackOps, ThreadOps, TypedStackOps,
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

/// A cached enum-format result; named values reuse the name object held by `EnumInfo.Names`.
pub enum CachedEnumFormat<'gc> {
    Name(ObjectRef<'gc>),
    Text(String),
}

/// Per-arena enum metadata retained for `Enum.GetEnumInfo<TStorage>` and `Enum.ToString()`.
///
/// `values` and `name_objects` mirror the `Values` and `Names` arrays of `info`, in the same
/// unsigned-storage order.
#[derive(Clone)]
pub struct EnumInfoCacheEntry<'gc> {
    pub info: ObjectRef<'gc>,
    pub names_cached: bool,
    pub has_flags_attribute: bool,
    pub values_are_sequential_from_zero: bool,
    pub storage_width: usize,
    pub values: Vec<(u128, String)>,
    pub name_objects: Vec<ObjectRef<'gc>>,
}

/// CoreLib's `Enum.FindDefinedIndex` switches from `IndexOf` to a binary search above this many
/// values, which changes the member chosen among duplicate values.
const ENUM_LINEAR_SEARCH_LIMIT: usize = 32;

impl<'gc> EnumInfoCacheEntry<'gc> {
    /// Formats `value` the way CoreLib's `Enum.ToString()` does through `ToStringInlined`:
    /// `FormatFlagNames` for `[Flags]` enums, otherwise `GetNameInlined`, falling back to the
    /// shared CoreLib decimal formatting for an unnamed value.
    pub fn format_value(&self, value: u128) -> Option<CachedEnumFormat<'gc>> {
        if !self.names_cached {
            return None;
        }
        let value = value & self.storage_mask();
        if self.has_flags_attribute {
            self.format_flag_names(value)
        } else {
            self.defined_index(value)
                .map(|index| CachedEnumFormat::Name(self.name_objects[index]))
        }
    }

    fn storage_mask(&self) -> u128 {
        (1u128 << self.storage_width) - 1
    }

    /// `Enum.GetNameInlined`: direct indexing for sequential values, otherwise
    /// `Enum.FindDefinedIndex`.
    fn defined_index(&self, value: u128) -> Option<usize> {
        if self.values_are_sequential_from_zero {
            return usize::try_from(value)
                .ok()
                .filter(|index| *index < self.name_objects.len());
        }
        if self.values.len() > ENUM_LINEAR_SEARCH_LIMIT {
            // `SpanHelpers.BinarySearch`; the probe order decides which duplicate is found.
            let (mut low, mut high) = (0isize, self.values.len() as isize - 1);
            while low <= high {
                let middle = ((low as usize + high as usize) >> 1) as isize;
                match value.cmp(&self.values[middle as usize].0) {
                    std::cmp::Ordering::Equal => return Some(middle as usize),
                    std::cmp::Ordering::Greater => low = middle + 1,
                    std::cmp::Ordering::Less => high = middle - 1,
                }
            }
            None
        } else {
            self.values.iter().position(|(bits, _)| *bits == value)
        }
    }

    /// `Enum.FormatFlagNames`, combining `GetSingleFlagsEnumNameForValue` and
    /// `TryFindFlagsNames`.
    fn format_flag_names(&self, value: u128) -> Option<CachedEnumFormat<'gc>> {
        if value == 0 {
            return match self.values.first() {
                Some((0, _)) => Some(CachedEnumFormat::Name(self.name_objects[0])),
                _ => Some(CachedEnumFormat::Text("0".to_string())),
            };
        }

        // Scan down to the highest value not above `value`; an exact match is the single name.
        let mut index = self.values.len() as isize - 1;
        while index >= 0 {
            let bits = self.values[index as usize].0;
            if bits <= value {
                if bits == value {
                    return Some(CachedEnumFormat::Name(self.name_objects[index as usize]));
                }
                break;
            }
            index -= 1;
        }

        let mut remaining = value;
        let mut found = Vec::new();
        while index >= 0 {
            let (bits, name) = &self.values[index as usize];
            if index == 0 && *bits == 0 {
                break;
            }
            if remaining & bits == *bits {
                remaining &= !bits;
                found.push(name.as_str());
                if remaining == 0 {
                    break;
                }
            }
            index -= 1;
        }
        if remaining != 0 {
            return None;
        }
        // Names were found from the highest value down and are written lowest first.
        found.reverse();
        Some(CachedEnumFormat::Text(found.join(", ")))
    }
}

#[cfg(test)]
mod enum_format_tests {
    use super::*;

    #[test]
    fn duplicate_lookup_switches_above_32_values() {
        let mut entry = EnumInfoCacheEntry {
            info: ObjectRef(None),
            names_cached: true,
            has_flags_attribute: false,
            values_are_sequential_from_zero: false,
            storage_width: 32,
            values: (0..32).map(|i| (1, format!("Alias{i}"))).collect(),
            name_objects: Vec::new(),
        };
        assert_eq!(entry.defined_index(1), Some(0));
        entry.values.push((1, "Alias32".into()));
        assert_eq!(entry.defined_index(1), Some(16));
        assert_eq!(entry.defined_index(0), None);
        assert_eq!(entry.defined_index(2), None);
    }
}

/// Per-arena roots for the CoreLib enum metadata objects built by `Enum.GetEnumInfo`.
pub trait EnumInfoCacheOps<'gc> {
    fn cached_enum_info(
        &self,
        enum_type: &TypeDescription,
        storage_type: &ConcreteType,
    ) -> Option<(ObjectRef<'gc>, bool)>;
    fn cache_enum_info(
        &mut self,
        enum_type: TypeDescription,
        storage_type: ConcreteType,
        entry: EnumInfoCacheEntry<'gc>,
    );
    fn format_cached_enum_type(
        &self,
        enum_type: &TypeDescription,
        storage_type: &ConcreteType,
        value: u128,
    ) -> Option<CachedEnumFormat<'gc>>;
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
        type_generics: dotnet_types::generics::GenericArgs,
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
    AccessorMember(&'a MethodDescription, &'a GenericLookup),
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
    ReflectionOps<'gc> + IntrinsicDispatchOps<'gc> + ReflectionLookupOps<'gc> + HeapOps<'gc>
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
    fn resolver(&self) -> &VmResolverService;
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

pub trait VmStaticsOps<'gc> {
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
    ) -> Result<(), crate::error::VmError>;

    fn call_frame(
        &mut self,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
    ) -> Result<(), crate::error::VmError>;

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
    ) -> Result<(), crate::error::VmError>;

    /// Call an unmanaged function pointer with the arguments on the evaluation stack.
    ///
    /// # Safety
    /// `target` must identify a native function with the ABI and signature in `signature` that
    /// stays loaded until the call has returned.
    unsafe fn call_unmanaged_pointer(
        &mut self,
        signature: &dotnetdll::resolved::signature::MaybeUnmanagedMethod<MethodType>,
        target: std::ptr::NonNull<u8>,
    ) -> StepResult;

    fn dispatch_method(&mut self, method: MethodDescription, lookup: GenericLookup) -> StepResult;

    /// Forward the current invocation, retaining its original return destination.
    fn redirect_method(&mut self, method: MethodDescription, lookup: GenericLookup) -> StepResult;

    fn unified_dispatch(
        &mut self,
        target: UnifiedDispatchTarget<'_>,
        this_type: Option<TypeDescription>,
    ) -> StepResult;

    fn unified_dispatch_tail(
        &mut self,
        target: UnifiedDispatchTarget<'_>,
        this_type: Option<TypeDescription>,
    ) -> StepResult;

    fn unified_dispatch_jmp(&mut self, source: &MethodSource) -> StepResult;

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

/// What `DotnetRs.RuntimeAsync` asks of the VM. An *invocation* is an object that holds a
/// runtime-async method which is not on any stack; a query about anything else returns `None`.
pub trait RuntimeAsyncOps<'gc> {
    /// Run `invocation`, which a task was made for, in place of the current call, which receives
    /// what the method's IL returns. If a suspended caller awaits the method, run nothing and make
    /// the current frame return `invocation`.
    fn resume_async_frames(&mut self, invocation: ObjectRef<'gc>) -> StepResult;

    /// Run `invocation`, which a suspended caller awaits, in place of the current call, which
    /// receives that caller, ready to continue with the result.
    fn resume_async_callee(&mut self, invocation: ObjectRef<'gc>) -> StepResult;

    /// Detach the calling `AsyncHelpers` frame, the runtime-async method below it and the methods
    /// that called that one directly, and make the method that called `Resume` return the
    /// innermost, which waits for `awaiting`.
    fn suspend_async_frames(&mut self, awaiting: ObjectRef<'gc>) -> StepResult;

    /// The operation that a suspended invocation waits for.
    fn awaiting_of(&self, invocation: ObjectRef<'gc>) -> Option<ObjectRef<'gc>>;

    /// The suspended method that awaits the one in `invocation`. Null if a task receives its
    /// result.
    fn caller_of(&self, invocation: ObjectRef<'gc>) -> Option<ObjectRef<'gc>>;

    /// The innermost of `caller` and the methods that await it whose await is in a protected
    /// region, ready to continue with `exception`. Null if there is none. The methods left out
    /// are added to the exception's stack trace.
    fn throw_into_caller(
        &mut self,
        caller: ObjectRef<'gc>,
        exception: ObjectRef<'gc>,
    ) -> Result<ObjectRef<'gc>, crate::error::VmError>;

    /// The contexts that a caller about to continue had when it was suspended.
    fn contexts_of(&self, ready: ObjectRef<'gc>) -> Option<dotnet_vm_data::ThreadContexts<'gc>>;

    /// What `set_scheduler_return` stored for a caller about to continue or, if nothing, its
    /// `SynchronizationContext`. Null if it can continue on any context.
    fn captured_context_of(&self, ready: ObjectRef<'gc>) -> Option<ObjectRef<'gc>>;

    /// Whether the suspended `caller` asked to continue on the context it had.
    fn continues_on_captured_context(&self, caller: ObjectRef<'gc>) -> Option<bool>;

    /// Records how the suspended `caller` gets back to the task scheduler it was running on.
    /// `false` if `caller` is not a suspended caller.
    fn set_scheduler_return(&mut self, caller: ObjectRef<'gc>, value: ObjectRef<'gc>) -> bool;

    /// Whether `context` differs from the current thread's `ExecutionContext` and its flow is not
    /// suppressed, so that a method which had it must get it back.
    fn must_restore(&self, context: ObjectRef<'gc>) -> bool;

    /// Whether the flow of the current thread's `ExecutionContext` is suppressed.
    fn is_flow_suppressed(&self) -> bool;

    /// Makes `context` the `ExecutionContext` of `thread` without telling `AsyncLocal` handlers.
    /// Returns the one it replaces.
    fn exchange_execution_context(
        &mut self,
        thread: ObjectRef<'gc>,
        context: ObjectRef<'gc>,
    ) -> Result<ObjectRef<'gc>, crate::error::VmError>;
}

pub trait VesOps<'gc>:
    dotnet_vm_ops::effects::NativeIntrinsicHost<'gc>
    + PInvokeContext<'gc>
    + VesInternals<'gc>
    + VmStackOps<'gc>
    + VmRawMemoryOps<'gc>
    + VmManagedPtrDecodeCacheOps<'gc>
    + VmResolutionOps<'gc>
    + VmReflectionOps<'gc>
    + EnumInfoCacheOps<'gc>
    + VmLoaderOps
    + VmStaticsOps<'gc>
    + ThreadOps
    + VmCallOps<'gc>
    + RuntimeAsyncOps<'gc>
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
