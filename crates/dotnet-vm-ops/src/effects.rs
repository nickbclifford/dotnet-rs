//! Thread-local native effects and their synchronous, branded VM access.
use std::{
    cell::{Cell, RefCell},
    future::Future,
    pin::Pin,
    ptr::{self, NonNull},
    rc::Rc,
    task::{Context, Poll, Waker},
};

use dotnet_types::error::{ExecutionError, VmError};
#[cfg(test)]
use dotnet_utils::ByteOffset;
use dotnet_value::{
    ManagedPtr, StackManagedPtr, StackValue, TypedReferenceSlot,
    object::{HeapStorage, ObjectRef},
    pointer::{FrameHomeSerial, ManagedPtrInfo, PointerOffset, PointerOrigin},
};
use gc_arena::{Collect, DynamicRoot, DynamicRootSet, Gc, Mutation, Rootable};

fn internal(message: &'static str) -> VmError {
    ExecutionError::InternalError(message.into()).into()
}

/// Failure of a native body, either a rooted guest exception or a host error.
#[derive(Debug)]
pub enum NativeFailure {
    Managed(RootedValue),
    Host(VmError),
}
impl From<VmError> for NativeFailure {
    fn from(value: VmError) -> Self {
        Self::Host(value)
    }
}
pub type NativeResult = Result<(), NativeFailure>;
pub type NativeFuture = Pin<Box<dyn Future<Output = NativeResult>>>;

#[derive(Collect)]
#[collect(no_drop)]
struct RootCell<'gc> {
    value: RootCellValue<'gc>,
}

#[derive(Collect)]
#[collect(no_drop)]
enum RootCellValue<'gc> {
    Value(StackValue<'gc>),
    Pointer(PointerDescriptor<'gc>),
    TypedReference {
        pointer: PointerDescriptor<'gc>,
        #[collect(require_static)]
        type_desc: std::sync::Arc<dotnet_types::TypeDescription>,
    },
}

#[derive(Collect)]
#[collect(no_drop)]
struct PointerDescriptor<'gc> {
    origin: PointerOrigin<'gc>,
    #[collect(require_static)]
    inner_type: dotnet_types::TypeDescription,
    #[collect(require_static)]
    offset: PointerOffset,
    pinned: bool,
    #[collect(require_static)]
    unmanaged_address: Option<NonNull<u8>>,
}

// INVARIANT: F6.NativePointerDescriptor — managed origins retain their owner or
// re-resolvable identity, never a cached address. Guest unmanaged memory remains
// subject to F10.RawMemoryAccessValid across the call.
fn pointer_descriptor<'gc>(
    pointer: &StackManagedPtr<'gc>,
) -> Result<PointerDescriptor<'gc>, VmError> {
    let supported = match pointer.origin() {
        PointerOrigin::Heap(ObjectRef(Some(_)))
        | PointerOrigin::FrameHome(_)
        | PointerOrigin::Static(_)
        | PointerOrigin::Unmanaged => true,
        #[cfg(feature = "multithreading")]
        PointerOrigin::CrossArenaObjectRef(_) => true,
        _ => false,
    };
    if !supported {
        return Err(internal("unsupported native pointer origin"));
    }
    Ok(PointerDescriptor {
        origin: pointer.origin().clone(),
        inner_type: pointer.inner_type(),
        offset: pointer.pointer_offset(),
        pinned: pointer.is_pinned(),
        unmanaged_address: matches!(pointer.origin(), PointerOrigin::Unmanaged)
            .then(|| pointer.observe_address())
            .flatten(),
    })
}

impl<'gc> PointerDescriptor<'gc> {
    fn fetch(&self, backend: &dyn NativeBackend<'gc>) -> Result<StackManagedPtr<'gc>, VmError> {
        let Self {
            origin,
            inner_type,
            offset,
            pinned,
            unmanaged_address,
        } = self;
        // INVARIANT: F6.NativePointerDescriptor — a traced heap origin keeps its
        // owner live; a cross-arena origin is retained by its recorded reference
        // and validated against the owner's lease on use. Frame homes are resolved
        // anew and retired homes fail. Static storage remains addressless and is
        // resolved on access; unmanaged addresses retain their original provenance.
        let address = if matches!(origin, PointerOrigin::Unmanaged) {
            *unmanaged_address
        } else if let PointerOrigin::FrameHome(serial) = origin {
            let (base, _length) = backend
                .frame_home_block(*serial)
                .ok_or_else(|| internal("native frame home is no longer live"))?;
            let PointerOffset::Managed(displacement) = offset else {
                return Err(internal("invalid frame home displacement"));
            };
            NonNull::new(base.as_ptr().wrapping_offset(*displacement as isize))
        } else {
            ManagedPtr::from_info_full(
                ManagedPtrInfo {
                    address: None,
                    origin: origin.clone(),
                    offset: *offset,
                },
                *inner_type,
                *pinned,
            )
            .observe_address()
        };
        if address.is_none()
            && !matches!(origin, PointerOrigin::Static(_) | PointerOrigin::Unmanaged)
        {
            return Err(internal("native pointer owner unavailable"));
        }
        Ok(ManagedPtr::from_info_full(
            ManagedPtrInfo {
                address,
                origin: origin.clone(),
                offset: *offset,
            },
            *inner_type,
            *pinned,
        )
        .into())
    }
}

/// An activation-owned value. Reference roots are private and set-checked on fetch.
#[derive(Clone)]
pub struct RootedValue(RootedValueInner);
#[derive(Clone)]
enum RootedValueInner {
    Int32(i32),
    Int64(i64),
    NativeInt(isize),
    NativeFloat(f64),
    Null,
    Object(DynamicRoot<Rootable![RootCell<'_>]>),
}
impl std::fmt::Debug for RootedValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RootedValue(..)")
    }
}
/// Result of a transparent call, including a distinct void result.
#[derive(Clone, Debug)]
pub enum NativeValue {
    Void,
    Value(RootedValue),
}

impl RootedValue {
    fn stash<'gc>(
        mc: &Mutation<'gc>,
        roots: DynamicRootSet<'gc>,
        value: StackValue<'gc>,
    ) -> Result<Self, VmError> {
        let value = match value {
            StackValue::Int32(v) => RootedValueInner::Int32(v),
            StackValue::Int64(v) => RootedValueInner::Int64(v),
            StackValue::NativeInt(v) => RootedValueInner::NativeInt(v),
            StackValue::NativeFloat(v) => RootedValueInner::NativeFloat(v),
            StackValue::ObjectRef(ObjectRef(None)) => RootedValueInner::Null,
            // INVARIANT: F5.TracesEveryGcRef; F10.RawMemoryAccessValid — value layouts trace
            // nested origins; unmanaged addresses retain provenance and remain guest-trusted.
            v @ (StackValue::ObjectRef(ObjectRef(Some(_)))
            | StackValue::ValueType(_)
            | StackValue::UnmanagedPtr(_)) => RootedValueInner::Object(roots.stash(
                mc,
                Gc::new(
                    mc,
                    RootCell {
                        value: RootCellValue::Value(v),
                    },
                ),
            )),
            StackValue::ManagedPtr(pointer) => {
                let value = RootCellValue::Pointer(pointer_descriptor(&pointer)?);
                RootedValueInner::Object(roots.stash(mc, Gc::new(mc, RootCell { value })))
            }
            StackValue::TypedRef(slot) => {
                let (pointer, type_desc) = slot.into_parts();
                let value = RootCellValue::TypedReference {
                    pointer: pointer_descriptor(&pointer)?,
                    type_desc,
                };
                RootedValueInner::Object(roots.stash(mc, Gc::new(mc, RootCell { value })))
            }
            _ => return Err(internal("unsupported native operand")),
        };
        Ok(Self(value))
    }
    fn fetch<'gc>(
        &self,
        roots: DynamicRootSet<'gc>,
        backend: &dyn NativeBackend<'gc>,
    ) -> Result<StackValue<'gc>, VmError> {
        Ok(match &self.0 {
            RootedValueInner::Int32(v) => StackValue::Int32(*v),
            RootedValueInner::Int64(v) => StackValue::Int64(*v),
            RootedValueInner::NativeInt(v) => StackValue::NativeInt(*v),
            RootedValueInner::NativeFloat(v) => StackValue::NativeFloat(*v),
            RootedValueInner::Null => StackValue::ObjectRef(ObjectRef(None)),
            RootedValueInner::Object(v) => match &roots
                .try_fetch(v)
                .map_err(|_| internal("mismatched native root set"))?
                .value
            {
                RootCellValue::Value(value) => value.clone(),
                RootCellValue::Pointer(pointer) => StackValue::ManagedPtr(pointer.fetch(backend)?),
                RootCellValue::TypedReference { pointer, type_desc } => {
                    StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
                        pointer.fetch(backend)?,
                        type_desc.clone(),
                    )))
                }
            },
        })
    }
}

/// Owned selector data interpreted by the selected native body.
#[derive(Clone, Copy, Debug)]
pub struct NativeInvocation {
    pub start: usize,
    pub length: usize,
    pub parameter_count: usize,
}

/// An initializer claim publishes failure when abandoned without invoking managed code.
pub trait NativeInitClaim {
    fn succeed(&mut self);
    fn fail(&mut self, exception: ObjectRef<'_>);
}

/// An owned host registration retained for as long as its native wait is pending.
pub trait NativeInitRegistration {}

impl<T: 'static> NativeInitRegistration for T {}

/// A wait registration. Initializer registrations own their wait-graph edge until dropped;
/// thread joins reuse this stop-aware protocol and recheck completion after every wake.
pub trait NativeInitWait {
    fn ready(&self) -> bool;
    /// Subscribe a host-only notifier before rechecking `ready`. The returned registration is
    /// retained by the VM while parked; it contains no guest or arena-branded references.
    fn subscribe(
        &self,
        notify: dotnet_utils::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn NativeInitRegistration>;
    fn deadline(&self) -> Option<std::time::Instant> {
        None
    }
    /// What the wait is for, in a few words, for diagnostics such as profiler wait names.
    fn kind(&self) -> &'static str {
        "native wait"
    }
    /// Whether this is a wait of the guest's own: `ThreadState` reports it and
    /// `Thread.Interrupt` ends it. An initializer or canonicalization wait is the VM's.
    fn is_guest_wait(&self) -> bool {
        false
    }
}

/// A thread completion token contains no arena-branded references.
pub trait NativeThreadCompletion {
    fn finished(&self) -> bool;
    fn outcome(&self) -> Result<(), String>;
    fn subscribe(
        &self,
        notify: dotnet_utils::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn NativeInitRegistration>;
}

pub enum NativeThreadJoin {
    Unstarted,
    Waiting(Box<dyn NativeThreadCompletion>),
}

struct ThreadJoinWait {
    completion: Rc<dyn NativeThreadCompletion>,
    deadline: Option<std::time::Instant>,
}
impl NativeInitWait for ThreadJoinWait {
    fn kind(&self) -> &'static str {
        "thread join"
    }
    fn is_guest_wait(&self) -> bool {
        true
    }
    fn ready(&self) -> bool {
        self.completion.finished()
            || self
                .deadline
                .is_some_and(|d| std::time::Instant::now() >= d)
    }
    fn subscribe(
        &self,
        notify: dotnet_utils::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Box<dyn NativeInitRegistration> {
        self.completion.subscribe(notify)
    }

    fn deadline(&self) -> Option<std::time::Instant> {
        self.deadline
    }
}

/// Logical key of a shared canonical object. Each key's object is homed in the
/// canonical service's long-lived arena; the key owns its data and never a worker `Gc` handle.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CanonicalKey {
    /// A literal or `String.Empty` UTF-16 payload.
    String(Vec<u16>),
    /// Runtime type wrapper for a resolved type.
    #[cfg(feature = "multithreading")]
    Type(dotnet_types::runtime::RuntimeType),
    /// Runtime method or constructor wrapper.
    #[cfg(feature = "multithreading")]
    Method(
        dotnet_types::members::MethodDescription,
        dotnet_types::generics::GenericLookup,
    ),
    /// Runtime field wrapper.
    #[cfg(feature = "multithreading")]
    Field(
        dotnet_types::members::FieldDescription,
        dotnet_types::generics::GenericLookup,
    ),
    /// Runtime property or event wrapper, identified by its accessor and generic lookup.
    #[cfg(feature = "multithreading")]
    AccessorMember(
        dotnet_types::members::MethodDescription,
        dotnet_types::generics::GenericLookup,
    ),
    /// The runtime assembly wrapper for a metadata resolution.
    Assembly(dotnet_types::resolution::ResolutionS),
}

/// Result of probing the canonical table during a branded access.
pub enum NativeCanonicalProbe<'gc> {
    /// The authoritative object, published or materialized locally.
    Ready(ObjectRef<'gc>),
    /// The canonical service owns materialization; park until completion, then probe again.
    Waiting(Box<dyn NativeInitWait>),
}

/// Result of probing the shared initializer state during a branded access.
pub enum NativeInitProbe<'gc> {
    Complete,
    Failed(Option<ObjectRef<'gc>>),
    Execute(NativeCall, Box<dyn NativeInitClaim>),
    Waiting(Box<dyn NativeInitWait>),
}

enum RootedInitProbe {
    Complete,
    Failed(Option<RootedValue>),
    Execute(NativeCall, Box<dyn NativeInitClaim>),
    Waiting(Box<dyn NativeInitWait>),
}

/// CoreLib methods used for VM-owned event handles.
pub struct NativeEventMethods {
    pub constructor: dotnet_types::members::MethodDescription,
    pub setter: dotnet_types::members::MethodDescription,
    pub getter: dotnet_types::members::MethodDescription,
    pub is_closed: dotnet_types::members::MethodDescription,
    pub get_handle: dotnet_types::members::MethodDescription,
}

/// A VM-owned wait object to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitObjectSpec {
    Event {
        manual: bool,
        signaled: bool,
    },
    /// `owned` makes the creating thread the initial owner.
    Mutex {
        owned: bool,
    },
    Semaphore {
        initial: i32,
        maximum: i32,
    },
}

/// A state change applied to a wait object by the current thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitSignal {
    SetEvent,
    ResetEvent,
    ReleaseMutex,
    ReleaseSemaphore(i32),
    /// What `WaitHandle.SignalAndWait` does to its first handle: set an event, release a
    /// mutex, or release a semaphore once.
    ForSignalAndWait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitSignalError {
    /// The handle names an object the signal does not apply to.
    WrongKind,
    /// The current thread does not own the mutex.
    NotOwner,
    /// The release would exceed the semaphore's maximum count.
    SemaphoreFull,
}

/// The wait objects one blocking request names.
pub enum NativeWaitTarget {
    /// Complete when any one object is acquired; the reply is its index.
    Any(Vec<isize>),
    /// Complete when every object has been acquired together.
    All(Vec<isize>),
}

/// Bytes a bulk memory intrinsic moves between GC safepoint polls.
pub const BULK_CHUNK_SIZE: usize = 1024 * 1024;

/// Adapter supplied for one poll. It owns no native future and must not dispatch recursively.
pub trait NativeBackend<'gc> {
    fn stop_requested(&self) -> bool;
    fn request_full_collection(&mut self) -> Result<(), VmError> {
        Err(internal("native collection unavailable"))
    }
    fn thread_join(&mut self, _thread: ObjectRef<'gc>) -> Result<NativeThreadJoin, VmError> {
        Err(internal("native thread join unavailable"))
    }
    fn event_methods(&mut self) -> Result<NativeEventMethods, VmError> {
        Err(internal("native events unavailable"))
    }
    fn event_create(
        &mut self,
        _manual: bool,
        _signaled: bool,
    ) -> Result<(ObjectRef<'gc>, isize), VmError> {
        Err(internal("native events unavailable"))
    }
    fn wait_object_create(&mut self, _spec: WaitObjectSpec) -> Result<isize, VmError> {
        Err(internal("native wait objects unavailable"))
    }
    /// `Ok(None)` means the handle names no wait object.
    fn wait_object_signal(
        &mut self,
        _id: isize,
        _signal: WaitSignal,
    ) -> Result<Option<Result<i32, WaitSignalError>>, VmError> {
        Err(internal("native wait objects unavailable"))
    }
    /// Pop a `ReadOnlySpan<nint>` operand and copy its elements.
    fn pop_native_int_span(&mut self) -> Result<Vec<isize>, VmError> {
        Err(internal("native span operands unavailable"))
    }

    fn active_scope_depth(&self) -> usize;
    fn class_constructor_target(
        &mut self,
    ) -> Result<
        (
            dotnet_types::TypeDescription,
            dotnet_types::generics::GenericLookup,
        ),
        VmError,
    > {
        Err(internal("native class constructor target unavailable"))
    }
    fn probe_initializer(
        &mut self,
        _description: dotnet_types::TypeDescription,
        _generics: &dotnet_types::generics::GenericLookup,
    ) -> Result<NativeInitProbe<'gc>, VmError> {
        Err(internal("native initialization unavailable"))
    }
    fn wrap_initializer_failure(
        &mut self,
        _description: &dotnet_types::TypeDescription,
        _inner: Option<ObjectRef<'gc>>,
    ) -> Result<ObjectRef<'gc>, VmError> {
        Err(internal("native initialization unavailable"))
    }
    fn canonical_probe(
        &mut self,
        _key: &CanonicalKey,
    ) -> Result<NativeCanonicalProbe<'gc>, VmError> {
        Err(internal("native canonical service unavailable"))
    }
    /// Resolve the declaring or field type corresponding to a runtime field.
    #[cfg(feature = "multithreading")]
    fn reflection_field_type_target(
        &mut self,
        _object: ObjectRef<'gc>,
        _declaring: bool,
    ) -> Result<dotnet_types::runtime::RuntimeType, VmError> {
        Err(internal("native field type lookup unavailable"))
    }
    /// Resolve the assembly corresponding to a runtime type.
    fn reflection_assembly_target(
        &mut self,
        _object: ObjectRef<'gc>,
    ) -> Result<dotnet_types::resolution::ResolutionS, VmError> {
        Err(internal("native assembly lookup unavailable"))
    }
    fn wrap_reflection_failure(
        &mut self,
        _inner: ObjectRef<'gc>,
    ) -> Result<ObjectRef<'gc>, VmError> {
        Err(internal("native reflection wrapping unavailable"))
    }
    /// Allocate an exception without invoking a managed constructor.
    fn exception(
        &mut self,
        _name: &str,
        _message: &str,
        _parameter: Option<&str>,
    ) -> Result<ObjectRef<'gc>, VmError> {
        Err(internal("native exception construction unavailable"))
    }
    fn monitor_owned(&self, _object: ObjectRef<'gc>) -> Result<bool, VmError> {
        Err(internal("native monitor ownership unavailable"))
    }
    fn processing_finalizer(&self) -> Result<bool, VmError> {
        Err(internal("native finalizer state unavailable"))
    }
    /// # Safety
    /// The pointer must designate synchronized, initialized boolean storage without overlapping
    /// reference slots. The backend checks the complete range and live owner.
    unsafe fn read_monitor_flag(&mut self, _pointer: StackValue<'gc>) -> Result<bool, VmError> {
        Err(internal("native monitor flag unavailable"))
    }
    fn operands(&mut self) -> &mut Vec<StackValue<'gc>>;
    fn push_new_string(&mut self, chars: Vec<u16>) -> Result<(), VmError>;
    fn frame_home_block(&self, _serial: FrameHomeSerial) -> Option<(NonNull<u8>, usize)> {
        None
    }
    fn multicast_target(
        &mut self,
        _receiver: StackValue<'gc>,
        _index: usize,
    ) -> Result<Option<NativeTarget<'gc>>, VmError> {
        Err(internal("native multicast unavailable"))
    }
    fn reflection_static_target(
        &mut self,
    ) -> Result<
        (
            dotnet_types::members::FieldDescription,
            dotnet_types::generics::GenericLookup,
        ),
        VmError,
    > {
        Err(internal("native static reflection unavailable"))
    }
    fn reflection_static_pointer_type_target(
        &mut self,
        _field: &dotnet_types::members::FieldDescription,
        _lookup: &dotnet_types::generics::GenericLookup,
    ) -> Result<Option<dotnet_types::runtime::RuntimeType>, VmError> {
        Ok(None)
    }
    fn reflection_compile_recorded_target(
        &mut self,
    ) -> Result<
        (
            dotnet_types::members::MethodDescription,
            dotnet_types::generics::GenericLookup,
        ),
        NativePrepareError<'gc>,
    > {
        Err(NativePrepareError::Host(internal(
            "native recorded reflection unavailable",
        )))
    }
    fn reflection_static_complete(
        &mut self,
        _field: &dotnet_types::members::FieldDescription,
        _lookup: &dotnet_types::generics::GenericLookup,
        _value: Option<StackValue<'gc>>,
        _pointer_wrapper: Option<ObjectRef<'gc>>,
    ) -> Result<Option<StackValue<'gc>>, NativePrepareError<'gc>> {
        Err(internal("native static reflection unavailable").into())
    }
    fn reflection_call(&mut self) -> Result<NativeReflectionPlan<'gc>, NativePrepareError<'gc>> {
        Err(NativePrepareError::Host(internal(
            "native reflection unavailable",
        )))
    }
    fn reflection_copyback(
        &mut self,
        _original: ObjectRef<'gc>,
        _scratch: ObjectRef<'gc>,
        _indices: &[usize],
    ) -> Result<(), VmError> {
        Err(internal("native reflection copyback unavailable"))
    }
    fn reflection_result(
        &mut self,
        _method: &dotnet_types::members::MethodDescription,
        _generics: &dotnet_types::generics::GenericLookup,
        _value: Option<StackValue<'gc>>,
    ) -> Result<StackValue<'gc>, NativePrepareError<'gc>> {
        Err(internal("native reflection result unavailable").into())
    }
    fn reflection_constructor_result(
        &mut self,
        _method: &dotnet_types::members::MethodDescription,
        _generics: &dotnet_types::generics::GenericLookup,
        _value: StackValue<'gc>,
    ) -> Result<StackValue<'gc>, VmError> {
        Err(internal("native reflection constructor result unavailable"))
    }
    /// Write a boolean through a freshly resolved managed pointer.
    ///
    /// # Safety
    /// Any in-range byte must be writable boolean storage, with synchronized access and no
    /// overlapping reference slot. The backend checks the complete range and live owner.
    unsafe fn write_monitor_flag(
        &mut self,
        _pointer: StackValue<'gc>,
        _value: bool,
    ) -> Result<(), VmError> {
        Err(internal("native monitor flag unavailable"))
    }
    fn push_output(&mut self, _value: StackValue<'gc>) -> Result<(), VmError> {
        Err(internal("native output unavailable"))
    }
    /// Copy the next chunk of a `total`-byte memmove, `done` bytes of which are complete in
    /// iteration order, and return the number of bytes copied. Both ranges are resolved afresh
    /// from the pointers, so no raw address survives a suspension.
    ///
    /// # Safety
    /// Unmanaged ranges must remain valid for `total` bytes with synchronized access; managed
    /// ranges are checked by the backend.
    unsafe fn bulk_copy_chunk(
        &mut self,
        _source: StackValue<'gc>,
        _destination: StackValue<'gc>,
        _total: usize,
        _done: usize,
    ) -> Result<usize, VmError> {
        Err(internal("native bulk copy unavailable"))
    }
    /// Fill the next chunk of a `total`-byte range with `value` and return its length.
    ///
    /// # Safety
    /// As for [`NativeBackend::bulk_copy_chunk`].
    unsafe fn bulk_fill_chunk(
        &mut self,
        _destination: StackValue<'gc>,
        _total: usize,
        _done: usize,
        _value: u8,
    ) -> Result<usize, VmError> {
        Err(internal("native bulk fill unavailable"))
    }
}

/// A delegate target resolved for the duration of one branded access.
pub struct NativeTarget<'gc> {
    pub method: dotnet_types::members::MethodDescription,
    pub generics: dotnet_types::generics::GenericLookup,
    pub receiver: Option<StackValue<'gc>>,
}

/// What a reflection invocation does once its operands are validated.
pub enum NativeReflectionPlan<'gc> {
    /// Call the target with marshalled arguments.
    Call(Box<NativeReflectionArguments<'gc>>),
    /// Return this value without calling anything (`Activator` creating a default struct).
    Value(StackValue<'gc>),
}

/// A prepared reflection invocation whose values are rooted for the activation.
pub enum NativeReflectionStep {
    Call(Box<NativeReflectionCall>),
    Value(RootedValue),
}

/// A rooted reflection call and what to do once the target returns.
pub struct NativeReflectionCall {
    pub call: NativeCall,
    /// The allocated instance a constructor call returns instead of its void result.
    pub constructor_result: Option<RootedValue>,
    /// `BindingFlags.DoNotWrapExceptions`: propagate target exceptions unwrapped.
    pub do_not_wrap: bool,
    /// Caller's argument array, the scratch array the call used, and the byref slots to copy
    /// back after the target succeeds.
    pub copyback: Option<(RootedValue, RootedValue, Vec<usize>)>,
}

/// Arguments produced during one synchronous reflection marshalling operation.
pub struct NativeReflectionArguments<'gc> {
    pub method: dotnet_types::members::MethodDescription,
    pub generics: dotnet_types::generics::GenericLookup,
    pub arguments: Vec<StackValue<'gc>>,
    pub constructor_result: Option<StackValue<'gc>>,
    pub do_not_wrap: bool,
    pub copyback: Option<(ObjectRef<'gc>, ObjectRef<'gc>, Vec<usize>)>,
}

/// Failure while preparing a native call, before its operands are committed.
pub enum NativePrepareError<'gc> {
    /// A guest exception object in the current mutation; the native region roots it before return.
    Managed(ObjectRef<'gc>),
    Host(VmError),
}

impl<'gc> From<VmError> for NativePrepareError<'gc> {
    fn from(error: VmError) -> Self {
        Self::Host(error)
    }
}
impl<'gc> From<ExecutionError> for NativePrepareError<'gc> {
    fn from(error: ExecutionError) -> Self {
        Self::Host(error.into())
    }
}
impl<'gc> From<dotnet_types::error::TypeResolutionError> for NativePrepareError<'gc> {
    fn from(error: dotnet_types::error::TypeResolutionError) -> Self {
        Self::Host(error.into())
    }
}

/// Host-only registration of a lifetime-indexed backend family.
///
/// # Safety
/// Every instantiation must be the same concrete type modulo lifetimes, not
/// merely layout-compatible. The parameters must account for the backend's
/// borrows and arena brand, in the order shown; no hidden borrow or brand may
/// depend on them. An exclusive borrow of an instantiation, paired with roots
/// from its arena, must be valid as the argument of a callback universally
/// quantified over those actual lifetimes, with only the declared outlives
/// bounds. In particular, registration does not permit extending a borrow,
/// changing the arena, or assuming either backing lifetime equals another.
///
/// Implementations are trusted host code, not intrinsic author extension points.
#[doc(hidden)]
pub unsafe trait NativeBackendFamily: 'static {
    type Backend<'a, 'b, 'gc>: NativeBackend<'gc>
    where
        'gc: 'b,
        'b: 'a;
}

/// A scoped operation over the registered family's existential lifetimes.
///
/// The operation cannot return a value carrying the live arena brand:
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::{NativeBackend, NativeBackendFamily, NativeFamilyOperation, NativeOperationRoots};
/// use dotnet_value::StackValue;
/// struct Escape;
/// impl<F: NativeBackendFamily> NativeFamilyOperation<F> for Escape {
///     type Output = StackValue<'static>;
///     fn run<'a, 'b, 'gc>(
///         self, backend: &mut F::Backend<'a, 'b, 'gc>, _: NativeOperationRoots<'_, 'gc>,
///     ) -> Self::Output where 'gc: 'b, 'b: 'a {
///         backend.operands().pop().unwrap()
///     }
/// }
/// ```
///
/// Neither a loan of the backend nor a future carrying scoped roots can escape:
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::{NativeBackendFamily, NativeFamilyOperation, NativeOperationRoots};
/// struct Escape;
/// impl<F: NativeBackendFamily> NativeFamilyOperation<F> for Escape {
///     type Output = &'static mut F::Backend<'static, 'static, 'static>;
///     fn run<'a, 'b, 'gc>(
///         self, backend: &mut F::Backend<'a, 'b, 'gc>, _: NativeOperationRoots<'_, 'gc>,
///     ) -> Self::Output where 'gc: 'b, 'b: 'a {
///         backend
///     }
/// }
/// ```
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::{NativeBackendFamily, NativeFamilyOperation, NativeOperationRoots, NativeFuture};
/// use dotnet_value::StackValue;
/// struct Escape;
/// impl<F: NativeBackendFamily> NativeFamilyOperation<F> for Escape {
///     type Output = NativeFuture;
///     fn run<'a, 'b, 'gc>(
///         self, _: &mut F::Backend<'a, 'b, 'gc>, roots: NativeOperationRoots<'_, 'gc>,
///     ) -> Self::Output where 'gc: 'b, 'b: 'a {
///         Box::pin(async move {
///             std::future::ready(()).await;
///             roots.root(StackValue::Int32(0))?;
///             Ok(())
///         })
///     }
/// }
/// ```
///
/// Nor can the callback equate the two backing borrows:
///
/// ```compile_fail,E0623
/// use dotnet_vm_ops::effects::{NativeBackendFamily, NativeFamilyOperation, NativeOperationRoots};
/// struct Equal;
/// impl<F: NativeBackendFamily> NativeFamilyOperation<F> for Equal {
///     type Output = ();
///     fn run<'a, 'b, 'gc>(
///         self, backend: &mut F::Backend<'a, 'b, 'gc>, _: NativeOperationRoots<'_, 'gc>,
///     ) where 'gc: 'b, 'b: 'a, 'a: 'b {}
/// }
/// ```
///
/// The backing borrow also cannot be equated with the arena brand:
///
/// ```compile_fail,E0623
/// use dotnet_vm_ops::effects::{NativeBackendFamily, NativeFamilyOperation, NativeOperationRoots};
/// struct Equal;
/// impl<F: NativeBackendFamily> NativeFamilyOperation<F> for Equal {
///     type Output = ();
///     fn run<'a, 'b, 'gc>(
///         self, _: &mut F::Backend<'a, 'b, 'gc>, _: NativeOperationRoots<'_, 'gc>,
///     ) where 'gc: 'b, 'b: 'a, 'b: 'gc {}
/// }
/// ```
#[doc(hidden)]
pub trait NativeFamilyOperation<F: NativeBackendFamily> {
    type Output;
    fn run<'x, 'b, 'gc>(
        self,
        backend: &mut F::Backend<'x, 'b, 'gc>,
        roots: NativeOperationRoots<'_, 'gc>,
    ) -> Self::Output
    where
        'gc: 'b,
        'b: 'x;
}

/// Root access split from the exclusive backend borrow.
#[doc(hidden)]
pub struct NativeOperationRoots<'a, 'gc> {
    mc: &'a Mutation<'gc>,
    roots: DynamicRootSet<'gc>,
}
impl<'gc> NativeOperationRoots<'_, 'gc> {
    pub fn root(&self, value: StackValue<'gc>) -> Result<RootedValue, VmError> {
        RootedValue::stash(self.mc, self.roots, value)
    }
    pub fn fetch(
        &self,
        value: &RootedValue,
        backend: &dyn NativeBackend<'gc>,
    ) -> Result<StackValue<'gc>, VmError> {
        value.fetch(self.roots, backend)
    }
}

/// Branded synchronous access, never retained across a poll.
pub struct NativeRegion<'gc, 'a> {
    mc: &'a Mutation<'gc>,
    roots: DynamicRootSet<'gc>,
    backend: &'a mut dyn NativeBackend<'gc>,
    family: Option<std::any::TypeId>,
}
impl<'gc, 'a> NativeRegion<'gc, 'a> {
    pub fn class_constructor_target(
        &mut self,
    ) -> Result<
        (
            dotnet_types::TypeDescription,
            dotnet_types::generics::GenericLookup,
        ),
        VmError,
    > {
        self.backend.class_constructor_target()
    }
    pub fn new(
        mc: &'a Mutation<'gc>,
        roots: DynamicRootSet<'gc>,
        backend: &'a mut dyn NativeBackend<'gc>,
    ) -> Self {
        Self {
            mc,
            roots,
            backend,
            family: None,
        }
    }
    #[doc(hidden)]
    pub fn new_family<'x, 'b, F: NativeBackendFamily>(
        mc: &'a Mutation<'gc>,
        roots: DynamicRootSet<'gc>,
        backend: &'a mut F::Backend<'x, 'b, 'gc>,
    ) -> Self
    where
        'gc: 'b,
        'b: 'x,
        'x: 'a,
    {
        Self {
            mc,
            roots,
            backend,
            family: Some(std::any::TypeId::of::<F>()),
        }
    }

    fn with_family<F: NativeBackendFamily, O: NativeFamilyOperation<F>>(
        &mut self,
        f: O,
    ) -> Result<O::Output, VmError> {
        if self.family != Some(std::any::TypeId::of::<F>()) {
            return Err(internal("native backend family mismatch"));
        }
        let p = ptr::from_mut(&mut *self.backend).cast::<()>();
        // SAFETY: F6.NativeBackendFamily — new_family is the only way to set the
        // private marker, and its argument is the exact associated backend. The
        // marker check occurs inside NativeControl::enter. The data pointer comes
        // from the current exclusive trait-object reborrow (no saved alias).
        // NativeFamilyOperation::run is generic over the adapter's two borrow
        // lifetimes and arena brand, with only their original outlives relations.
        // Treat those lifetimes as existential: the operation cannot assume they
        // are equal, extend any borrow, or put a shorter borrow into the backend.
        // Its output is independent of all three and the callback borrow, so no
        // branded value or backend reference can survive the entered guard.
        // The root view uses the same mutation and set, disjoint from the backend.
        Ok(f.run(
            unsafe { &mut *p.cast::<F::Backend<'_, '_, 'gc>>() },
            NativeOperationRoots {
                mc: self.mc,
                roots: self.roots,
            },
        ))
    }
    pub fn request_full_collection(&mut self) -> Result<(), VmError> {
        self.backend.request_full_collection()
    }
    pub fn thread_join(&mut self, thread: &RootedValue) -> Result<NativeThreadJoin, VmError> {
        let StackValue::ObjectRef(thread) = self.fetch(thread)? else {
            return Err(internal("invalid thread receiver"));
        };
        self.backend.thread_join(thread)
    }
    pub fn event_methods(&mut self) -> Result<NativeEventMethods, VmError> {
        self.backend.event_methods()
    }
    pub fn event_create(
        &mut self,
        manual: bool,
        signaled: bool,
    ) -> Result<(RootedValue, RootedValue), VmError> {
        let (object, id) = self.backend.event_create(manual, signaled)?;
        // INVARIANT: F6.NativeRootTransfer — the new object is stashed in this activation
        // within its allocation mutation; child calls bridge it through rooted stack slots.
        Ok((
            self.root(StackValue::ObjectRef(object))?,
            self.root(StackValue::NativeInt(id))?,
        ))
    }
    pub fn event_update(&mut self, id: isize, set: bool) -> Result<(), VmError> {
        let signal = if set {
            WaitSignal::SetEvent
        } else {
            WaitSignal::ResetEvent
        };
        match self.backend.wait_object_signal(id, signal)? {
            Some(Ok(_)) => Ok(()),
            _ => Err(internal("unsupported event handle")),
        }
    }
    pub fn wait_object_create(&mut self, spec: WaitObjectSpec) -> Result<isize, VmError> {
        self.backend.wait_object_create(spec)
    }
    /// `Ok(None)` means the handle names no wait object.
    pub fn wait_object_signal(
        &mut self,
        id: isize,
        signal: WaitSignal,
    ) -> Result<Option<Result<i32, WaitSignalError>>, VmError> {
        self.backend.wait_object_signal(id, signal)
    }
    /// Pop a `ReadOnlySpan<nint>` operand and copy its elements.
    pub fn pop_native_int_span(&mut self) -> Result<Vec<isize>, VmError> {
        self.backend.pop_native_int_span()
    }
    pub fn push_int(&mut self, value: i32) -> Result<(), VmError> {
        self.backend.push_output(StackValue::Int32(value))
    }
    pub fn push_native_int(&mut self, value: isize) -> Result<(), VmError> {
        self.backend.push_output(StackValue::NativeInt(value))
    }
    /// Return a value only while this region's brand is live.
    pub fn fetch(&self, value: &RootedValue) -> Result<StackValue<'gc>, VmError> {
        value.fetch(self.roots, self.backend)
    }
    /// Resolve a type from a rooted field receiver.
    #[cfg(feature = "multithreading")]
    pub fn reflection_field_type_target(
        &mut self,
        receiver: &RootedValue,
        declaring: bool,
    ) -> Result<dotnet_types::runtime::RuntimeType, VmError> {
        let StackValue::ObjectRef(receiver) = self.fetch(receiver)? else {
            return Err(internal("invalid runtime field receiver"));
        };
        self.backend
            .reflection_field_type_target(receiver, declaring)
    }
    /// Resolve an assembly from a rooted type receiver.
    pub fn reflection_assembly_target(
        &mut self,
        receiver: &RootedValue,
    ) -> Result<dotnet_types::resolution::ResolutionS, VmError> {
        let StackValue::ObjectRef(receiver) = self.fetch(receiver)? else {
            return Err(internal("invalid runtime type receiver"));
        };
        self.backend.reflection_assembly_target(receiver)
    }
    /// Copy a traced value into this activation's root set.
    pub fn root(&self, value: StackValue<'gc>) -> Result<RootedValue, VmError> {
        RootedValue::stash(self.mc, self.roots, value)
    }
    fn prepare_multicast(&mut self) -> Result<(RootedValue, Vec<RootedValue>), VmError> {
        let values = self.backend.operands().clone();
        let (receiver, arguments) = values
            .split_first()
            .ok_or_else(|| internal("missing delegate receiver"))?;
        let receiver = self.root(receiver.clone())?;
        let arguments = arguments
            .iter()
            .cloned()
            .map(|value| self.root(value))
            .collect::<Result<Vec<_>, _>>()?;
        self.backend.operands().clear();
        Ok((receiver, arguments))
    }
    pub fn reflection_static_target(
        &mut self,
    ) -> Result<
        (
            dotnet_types::members::FieldDescription,
            dotnet_types::generics::GenericLookup,
            Option<dotnet_types::runtime::RuntimeType>,
            Option<RootedValue>,
        ),
        VmError,
    > {
        let (field, lookup) = self.backend.reflection_static_target()?;
        let pointer_type = self
            .backend
            .reflection_static_pointer_type_target(&field, &lookup)?;
        let operands = self.backend.operands();
        let value = if operands.len() == 6 {
            Some(operands[2].clone())
        } else {
            None
        };
        // INVARIANT: F6.NativeRootTransfer — the stored value stays rooted while the initializer runs.
        let value = value.map(|value| self.root(value)).transpose()?;
        self.backend.operands().clear();
        Ok((field, lookup, pointer_type, value))
    }
    pub fn reflection_compile_recorded_target(
        &mut self,
    ) -> Result<
        (
            dotnet_types::members::MethodDescription,
            dotnet_types::generics::GenericLookup,
        ),
        NativeFailure,
    > {
        match self.backend.reflection_compile_recorded_target() {
            Ok(target) => Ok(target),
            Err(NativePrepareError::Host(error)) => Err(error.into()),
            Err(NativePrepareError::Managed(exception)) => {
                let rooted = self.root(StackValue::ObjectRef(exception))?;
                Err(NativeFailure::Managed(rooted))
            }
        }
    }
    fn reflection_static_complete(
        &mut self,
        field: &dotnet_types::members::FieldDescription,
        lookup: &dotnet_types::generics::GenericLookup,
        value: Option<&RootedValue>,
        pointer_wrapper: Option<&RootedValue>,
    ) -> NativeResult {
        let value = value.map(|value| self.fetch(value)).transpose()?;
        let pointer_wrapper = pointer_wrapper
            .map(|root| match self.fetch(root)? {
                StackValue::ObjectRef(object) => Ok(object),
                _ => Err(internal("invalid pointer type wrapper")),
            })
            .transpose()?;
        match self
            .backend
            .reflection_static_complete(field, lookup, value, pointer_wrapper)
        {
            Ok(value) => {
                if let Some(value) = value {
                    self.backend.push_output(value)?;
                }
                Ok(())
            }
            Err(NativePrepareError::Host(error)) => Err(error.into()),
            Err(NativePrepareError::Managed(exception)) => Err(NativeFailure::Managed(
                self.root(StackValue::ObjectRef(exception))?,
            )),
        }
    }
    fn prepare_reflection(&mut self) -> Result<NativeReflectionStep, NativeFailure> {
        let prepared = match self.backend.reflection_call() {
            Ok(NativeReflectionPlan::Call(prepared)) => prepared,
            Ok(NativeReflectionPlan::Value(value)) => {
                let value = self.root(value)?;
                self.backend.operands().clear();
                return Ok(NativeReflectionStep::Value(value));
            }
            Err(NativePrepareError::Host(error)) => return Err(error.into()),
            Err(NativePrepareError::Managed(exception)) => {
                return Err(NativeFailure::Managed(
                    self.root(StackValue::ObjectRef(exception))?,
                ));
            }
        };
        let copyback = prepared
            .copyback
            .map(|(original, scratch, indices)| {
                Ok::<_, VmError>((
                    self.root(StackValue::ObjectRef(original))?,
                    self.root(StackValue::ObjectRef(scratch))?,
                    indices,
                ))
            })
            .transpose()?;
        let constructor_result = prepared
            .constructor_result
            .map(|value| self.root(value))
            .transpose()?;
        // INVARIANT: F6.NativePointerDescriptor — marshalling values are converted to
        // traced descriptors in this region before the call can suspend.
        let arguments = prepared
            .arguments
            .into_iter()
            .map(|value| self.root(value))
            .collect::<Result<Vec<_>, _>>()?;
        self.backend.operands().clear();
        Ok(NativeReflectionStep::Call(Box::new(NativeReflectionCall {
            call: NativeCall {
                method: prepared.method,
                generics: prepared.generics,
                arguments,
            },
            constructor_result,
            do_not_wrap: prepared.do_not_wrap,
            copyback,
        })))
    }
    fn probe_initializer(
        &mut self,
        description: dotnet_types::TypeDescription,
        generics: &dotnet_types::generics::GenericLookup,
    ) -> Result<RootedInitProbe, VmError> {
        Ok(
            match self.backend.probe_initializer(description, generics)? {
                NativeInitProbe::Complete => RootedInitProbe::Complete,
                NativeInitProbe::Failed(exception) => RootedInitProbe::Failed(
                    exception
                        .map(|exception| self.root(StackValue::ObjectRef(exception)))
                        .transpose()?,
                ),
                NativeInitProbe::Execute(call, claim) => RootedInitProbe::Execute(call, claim),
                NativeInitProbe::Waiting(wait) => RootedInitProbe::Waiting(wait),
            },
        )
    }

    fn canonical_probe(
        &mut self,
        key: &CanonicalKey,
    ) -> Result<Result<RootedValue, Box<dyn NativeInitWait>>, VmError> {
        match self.backend.canonical_probe(key)? {
            NativeCanonicalProbe::Ready(object) => {
                Ok(Ok(self.root(StackValue::ObjectRef(object))?))
            }
            NativeCanonicalProbe::Waiting(wait) => Ok(Err(wait)),
        }
    }

    fn wrap_initializer_failure(
        &mut self,
        description: &dotnet_types::TypeDescription,
        inner: Option<&RootedValue>,
        claim: Option<&mut dyn NativeInitClaim>,
    ) -> Result<RootedValue, VmError> {
        let inner = match inner {
            Some(root) => match self.fetch(root)? {
                StackValue::ObjectRef(exception) => Some(exception),
                _ => return Err(internal("initializer failure is not an exception")),
            },
            None => None,
        };
        let exception = self.backend.wrap_initializer_failure(description, inner)?;
        let root = self.root(StackValue::ObjectRef(exception))?;
        if let Some(claim) = claim {
            claim.fail(exception);
        }
        Ok(root)
    }

    pub fn wrap_reflection_failure(&mut self, inner: &RootedValue) -> Result<RootedValue, VmError> {
        let StackValue::ObjectRef(inner) = self.fetch(inner)? else {
            return Err(internal("reflection failure is not an exception"));
        };
        let exception = self.backend.wrap_reflection_failure(inner)?;
        self.root(StackValue::ObjectRef(exception))
    }

    pub fn reflection_copyback(
        &mut self,
        original: &RootedValue,
        scratch: &RootedValue,
        indices: &[usize],
    ) -> Result<(), VmError> {
        let StackValue::ObjectRef(original) = self.fetch(original)? else {
            return Err(internal("invalid reflection argument array"));
        };
        let StackValue::ObjectRef(scratch) = self.fetch(scratch)? else {
            return Err(internal("invalid reflection scratch array"));
        };
        self.backend.reflection_copyback(original, scratch, indices)
    }

    /// Transform a successful reflected return while its value is rooted.
    pub fn reflection_result(
        &mut self,
        method: &dotnet_types::members::MethodDescription,
        generics: &dotnet_types::generics::GenericLookup,
        value: NativeValue,
    ) -> Result<RootedValue, NativeFailure> {
        let fetched = match &value {
            NativeValue::Void => None,
            NativeValue::Value(root) => Some(self.fetch(root)?),
        };
        let result = match self.backend.reflection_result(method, generics, fetched) {
            Ok(result) => result,
            Err(NativePrepareError::Host(error)) => return Err(error.into()),
            Err(NativePrepareError::Managed(exception)) => {
                return Err(NativeFailure::Managed(
                    self.root(StackValue::ObjectRef(exception))?,
                ));
            }
        };
        Ok(self.root(result)?)
    }
    /// Normalize a constructed value while its owner remains rooted.
    pub fn reflection_constructor_result(
        &mut self,
        method: &dotnet_types::members::MethodDescription,
        generics: &dotnet_types::generics::GenericLookup,
        value: &RootedValue,
    ) -> Result<RootedValue, VmError> {
        let fetched = self.fetch(value)?;
        let result = self
            .backend
            .reflection_constructor_result(method, generics, fetched)?;
        self.root(result)
    }
    fn multicast_call(
        &mut self,
        receiver: &RootedValue,
        arguments: &[RootedValue],
        index: usize,
    ) -> Result<Option<NativeCall>, VmError> {
        let receiver = self.fetch(receiver)?;
        let Some(target) = self.backend.multicast_target(receiver, index)? else {
            return Ok(None);
        };
        let mut call_arguments =
            Vec::with_capacity(arguments.len() + usize::from(target.receiver.is_some()));
        if let Some(receiver) = target.receiver {
            call_arguments.push(self.root(receiver)?);
        }
        call_arguments.extend(arguments.iter().cloned());
        Ok(Some(NativeCall {
            method: target.method,
            generics: target.generics,
            arguments: call_arguments,
        }))
    }
    fn push_value(&mut self, value: NativeValue) -> Result<(), VmError> {
        if let NativeValue::Value(value) = value {
            let value = self.fetch(&value)?;
            self.backend.push_output(value)?;
        }
        Ok(())
    }
    fn pop_object(&mut self) -> Result<RootedValue, VmError> {
        self.pop_reference("native object operand invalid")
    }
    fn pop_string(&mut self) -> Result<RootedValue, VmError> {
        self.pop_reference("native string operand invalid")
    }
    fn pop_string_candidate(&mut self) -> Result<Option<RootedValue>, VmError> {
        let value = self
            .backend
            .operands()
            .last()
            .ok_or_else(|| internal("native operand underflow"))?
            .clone();
        let root = if matches!(value, StackValue::ObjectRef(_)) {
            Some(self.root(value)?)
        } else {
            None
        };
        self.backend.operands().pop();
        Ok(root)
    }
    fn pop_reference(&mut self, invalid: &'static str) -> Result<RootedValue, VmError> {
        let value = self
            .backend
            .operands()
            .last()
            .ok_or_else(|| internal("native operand underflow"))?
            .clone();
        if !matches!(value, StackValue::ObjectRef(ObjectRef(Some(_)))) {
            return Err(internal(invalid));
        }
        let root = RootedValue::stash(self.mc, self.roots, value)?;
        self.backend.operands().pop();
        Ok(root)
    }
    fn prepare_monitor(
        &mut self,
        timed: bool,
        byref: bool,
    ) -> Result<(RootedValue, Option<RootedValue>, Option<i32>), VmError> {
        let operands = self.backend.operands().clone();
        let expected = 1 + usize::from(timed) + usize::from(byref);
        if operands.len() != expected || !matches!(operands[0], StackValue::ObjectRef(_)) {
            return Err(internal("invalid native monitor operands"));
        }
        let object = self.root(operands[0].clone())?;
        let timeout = if timed {
            match operands[1] {
                StackValue::Int32(value) => Some(value),
                _ => return Err(internal("invalid monitor timeout")),
            }
        } else {
            None
        };
        let flag = if byref {
            Some(self.root(operands[expected - 1].clone())?)
        } else {
            None
        };
        self.backend.operands().clear();
        Ok((object, flag, timeout))
    }
    fn exception(
        &mut self,
        name: &str,
        message: &str,
        parameter: Option<&str>,
    ) -> Result<NativeFailure, VmError> {
        let exception = self.backend.exception(name, message, parameter)?;
        Ok(NativeFailure::Managed(
            self.root(StackValue::ObjectRef(exception))?,
        ))
    }
    fn monitor_owned(&self, object: &RootedValue) -> Result<bool, VmError> {
        let StackValue::ObjectRef(object) = self.fetch(object)? else {
            return Err(internal("invalid monitor object"));
        };
        self.backend.monitor_owned(object)
    }
    unsafe fn read_monitor_flag(&mut self, pointer: &RootedValue) -> Result<bool, VmError> {
        let pointer = self.fetch(pointer)?;
        // SAFETY: F10.RawMemoryAccessValid — the caller supplies the boolean storage contract.
        unsafe { self.backend.read_monitor_flag(pointer) }
    }
    /// # Safety
    /// Any in-range byte must be writable boolean storage, with synchronized access and no
    /// overlapping reference slot. The backend checks the complete range and live owner.
    unsafe fn write_monitor_flag(
        &mut self,
        pointer: &RootedValue,
        value: bool,
    ) -> Result<(), VmError> {
        let pointer = self.fetch(pointer)?;
        // SAFETY: F10.RawMemoryAccessValid — the caller supplies a writable bool; the backend checks the live range.
        unsafe { self.backend.write_monitor_flag(pointer, value) }
    }
    fn push_bool(&mut self, value: bool) -> Result<(), VmError> {
        self.backend
            .push_output(StackValue::Int32(i32::from(value)))
    }
    /// Pop a pointer-like operand. Raw addresses are kept as native integers; managed pointers
    /// are rooted as descriptors, so only their owner (never an address) survives a poll.
    fn pop_pointer(&mut self) -> Result<RootedValue, VmError> {
        let value = self
            .backend
            .operands()
            .last()
            .ok_or_else(|| internal("native operand underflow"))?
            .clone();
        let value = match value {
            StackValue::UnmanagedPtr(pointer) => {
                StackValue::NativeInt(pointer.0.as_ptr().expose_provenance() as isize)
            }
            value @ (StackValue::NativeInt(_) | StackValue::ManagedPtr(_)) => value,
            _ => return Err(internal("native bulk pointer operand invalid")),
        };
        let root = self.root(value)?;
        self.backend.operands().pop();
        Ok(root)
    }
    unsafe fn bulk_copy_chunk(
        &mut self,
        source: &RootedValue,
        destination: &RootedValue,
        total: usize,
        done: usize,
    ) -> Result<usize, VmError> {
        let source = self.fetch(source)?;
        let destination = self.fetch(destination)?;
        // SAFETY: F10.RawMemoryAccessValid — forwarded caller contract.
        unsafe {
            self.backend
                .bulk_copy_chunk(source, destination, total, done)
        }
    }
    unsafe fn bulk_fill_chunk(
        &mut self,
        destination: &RootedValue,
        total: usize,
        done: usize,
        value: u8,
    ) -> Result<usize, VmError> {
        let destination = self.fetch(destination)?;
        // SAFETY: F10.RawMemoryAccessValid — forwarded caller contract.
        unsafe {
            self.backend
                .bulk_fill_chunk(destination, total, done, value)
        }
    }
    fn discard_scalars(&mut self, count: usize) -> Result<(), VmError> {
        let operands = self.backend.operands();
        let start = operands
            .len()
            .checked_sub(count)
            .ok_or_else(|| internal("native operand underflow"))?;
        if !operands[start..].iter().all(|v| {
            matches!(
                v,
                StackValue::Int32(_)
                    | StackValue::Int64(_)
                    | StackValue::NativeInt(_)
                    | StackValue::NativeFloat(_)
            )
        }) {
            return Err(internal("native operand is not scalar"));
        }
        operands.truncate(start);
        Ok(())
    }
    fn pop_int(&mut self) -> Result<i32, VmError> {
        match self.backend.operands().pop() {
            Some(StackValue::Int32(value)) => Ok(value),
            Some(_) => Err(internal("native operand is not an int32")),
            None => Err(internal("native operand underflow")),
        }
    }
    fn pop_native_int(&mut self) -> Result<isize, VmError> {
        match self.backend.operands().pop() {
            Some(StackValue::NativeInt(value)) => Ok(value),
            Some(_) => Err(internal("native operand is not a native int")),
            None => Err(internal("native operand underflow")),
        }
    }
}

/// A resolved managed call and its activation-owned arguments, in stack order.
pub struct NativeCall {
    pub method: dotnet_types::members::MethodDescription,
    pub generics: dotnet_types::generics::GenericLookup,
    pub arguments: Vec<RootedValue>,
}

/// What a monitor request does with the object's monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorOperation {
    /// Acquire it. `Thread.Interrupt` ends the wait for a contended one.
    Enter,
    /// Acquire it for CoreLib's `LowLevelLock`, which `Thread.Interrupt` does not affect.
    EnterUninterruptible,
    /// Release it, wait for a pulse, and acquire it again.
    Wait,
}

enum Request {
    Yield,
    Call(NativeCall, bool),
    Monitor(RootedValue, Option<std::time::Instant>, MonitorOperation),
    Event(NativeWaitTarget, Option<std::time::Instant>),
    Finalizers,
    Sleep(Option<std::time::Instant>),
    Initializer(Box<dyn NativeInitWait>),
}
impl Request {
    fn effect(&self, generation: u64) -> NativeEffect {
        match self {
            Self::Yield => NativeEffect::Yield,
            Self::Call(..) => NativeEffect::Call(generation),
            Self::Monitor(..) => NativeEffect::Monitor(generation),
            Self::Event(..) => NativeEffect::Event(generation),
            Self::Finalizers => NativeEffect::Finalizers(generation),
            Self::Sleep(..) => NativeEffect::Sleep(generation),
            Self::Initializer(..) => NativeEffect::Initializer(generation),
        }
    }
}
enum Reply {
    Call(Result<NativeValue, RootedValue>),
    Monitor(bool),
    Event(Option<usize>),
    Finalizers,
    Sleep,
    Initializer,
    /// `Thread.Interrupt` ended the wait for this effect.
    Interrupted(NativeEffect),
}
impl Reply {
    fn effect(&self, generation: u64) -> NativeEffect {
        match self {
            Self::Interrupted(effect) => *effect,
            Self::Call(..) => NativeEffect::Call(generation),
            Self::Monitor(..) => NativeEffect::Monitor(generation),
            Self::Event(..) => NativeEffect::Event(generation),
            Self::Finalizers => NativeEffect::Finalizers(generation),
            Self::Sleep => NativeEffect::Sleep(generation),
            Self::Initializer => NativeEffect::Initializer(generation),
        }
    }
}
enum ControlState {
    Unissued,
    Idle(u64),
    Registered { generation: u64, request: Request },
    Awaiting(NativeEffect),
    ReplyReady { generation: u64, reply: Reply },
    Disabled,
}
enum ControlEvent {
    Issue,
    Access,
    Register(Request),
    Reply(u64, Reply),
    Interrupt(u64),
    Consume(NativeEffect),
    BeforePoll,
    AfterPoll(bool),
    Disable,
}
enum Transition {
    Unit,
    Generation(u64),
    Request(u64, Request),
    Reply(Reply),
}

/// Effects registered by the body for the executor to service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativeEffect {
    Yield,
    Call(u64),
    Monitor(u64),
    Event(u64),
    Finalizers(u64),
    Sleep(u64),
    Initializer(u64),
}
/// A request transferred from a validated native poll to the VM driver.
pub enum NativeRequest {
    Yield,
    Call(u64, NativeCall, bool),
    Monitor(
        u64,
        RootedValue,
        Option<std::time::Instant>,
        MonitorOperation,
    ),
    Event(u64, NativeWaitTarget, Option<std::time::Instant>),
    Finalizers(u64),
    Sleep(u64, Option<std::time::Instant>),
    Initializer(u64, Box<dyn NativeInitWait>),
}

impl NativeRequest {
    fn from_request(generation: u64, request: Request) -> Self {
        match request {
            Request::Yield => Self::Yield,
            Request::Call(call, capture) => Self::Call(generation, call, capture),
            Request::Monitor(object, deadline, operation) => {
                Self::Monitor(generation, object, deadline, operation)
            }
            Request::Event(target, deadline) => Self::Event(generation, target, deadline),
            Request::Finalizers => Self::Finalizers(generation),
            Request::Sleep(deadline) => Self::Sleep(generation, deadline),
            Request::Initializer(wait) => Self::Initializer(generation, wait),
        }
    }
}

/// Result of a validated native poll, with the request owned by the driver.
pub enum NativePoll {
    Pending(NativeRequest),
    Ready(NativeResult),
}

/// One executor turn's maximum number of VM access grants.
pub const VM_ACCESS_QUANTUM: usize = 32;

/// Shared control is thread-affine and never contains a branded reference.
pub struct NativeControl {
    adapter: Cell<*mut ()>,
    entered: Cell<bool>,
    accesses: Cell<usize>,
    grants: Cell<usize>,
    state: RefCell<ControlState>,
}
impl NativeControl {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            adapter: Cell::new(ptr::null_mut()),
            entered: Cell::new(false),
            accesses: Cell::new(0),
            grants: Cell::new(0),
            state: RefCell::new(ControlState::Unissued),
        })
    }
    // INVARIANT: F6.NativeEffectProtocol — the state admits only one request or reply;
    // transferring a request simultaneously reserves its matching reply slot.
    fn transition(&self, event: ControlEvent) -> Result<Transition, VmError> {
        use ControlEvent as E;
        use ControlState as S;
        let mut slot = self.state.borrow_mut();
        let state = std::mem::replace(&mut *slot, S::Disabled);
        let (next, result) = match (state, event) {
            (_, E::Disable) => (S::Disabled, Transition::Unit),
            (S::Unissued, E::Issue) => (S::Idle(0), Transition::Unit),
            (s @ S::Idle(_), E::Access | E::BeforePoll | E::AfterPoll(false)) => {
                (s, Transition::Unit)
            }
            (s @ S::ReplyReady { .. }, E::BeforePoll) => (s, Transition::Unit),
            (S::Idle(generation), E::Register(request)) if generation != u64::MAX => {
                let generation = generation + 1;
                (
                    S::Registered {
                        generation,
                        request,
                    },
                    Transition::Generation(generation),
                )
            }
            (
                S::Registered {
                    generation,
                    request,
                },
                E::AfterPoll(true),
            ) => {
                let effect = request.effect(generation);
                let next = if effect == NativeEffect::Yield {
                    S::Idle(generation)
                } else {
                    S::Awaiting(effect)
                };
                (next, Transition::Request(generation, request))
            }
            (S::Awaiting(effect), E::Reply(generation, reply))
                if reply.effect(generation) == effect =>
            {
                (S::ReplyReady { generation, reply }, Transition::Unit)
            }
            (S::Awaiting(effect), E::Interrupt(generation))
                if effect == NativeEffect::Monitor(generation)
                    || effect == NativeEffect::Event(generation)
                    || effect == NativeEffect::Sleep(generation)
                    || effect == NativeEffect::Initializer(generation) =>
            {
                let reply = Reply::Interrupted(effect);
                (S::ReplyReady { generation, reply }, Transition::Unit)
            }
            (S::ReplyReady { generation, reply }, E::Consume(effect))
                if reply.effect(generation) == effect =>
            {
                (S::Idle(generation), Transition::Reply(reply))
            }
            (state, _) => {
                *slot = state;
                return Err(internal("invalid native control transition"));
            }
        };
        *slot = next;
        Ok(result)
    }
    pub fn effects(self: &Rc<Self>, invocation: NativeInvocation) -> Result<VmEffects, VmError> {
        self.transition(ControlEvent::Issue)?;
        Ok(VmEffects {
            control: self.clone(),
            invocation,
        })
    }
    pub fn reply_call(&self, generation: u64, value: NativeValue) -> Result<(), VmError> {
        self.transition(ControlEvent::Reply(generation, Reply::Call(Ok(value))))?;
        Ok(())
    }
    pub fn reply_exception(&self, generation: u64, exception: RootedValue) -> Result<(), VmError> {
        self.transition(ControlEvent::Reply(generation, Reply::Call(Err(exception))))?;
        Ok(())
    }
    pub fn reply_monitor(&self, generation: u64, acquired: bool) -> Result<(), VmError> {
        self.transition(ControlEvent::Reply(generation, Reply::Monitor(acquired)))?;
        Ok(())
    }
    /// `acquired` is the index of the object a wait-any acquired, zero for a wait-all, and
    /// `None` on timeout.
    pub fn reply_event(&self, generation: u64, acquired: Option<usize>) -> Result<(), VmError> {
        self.transition(ControlEvent::Reply(generation, Reply::Event(acquired)))?;
        Ok(())
    }
    pub fn reply_finalizers(&self, generation: u64) -> Result<(), VmError> {
        self.transition(ControlEvent::Reply(generation, Reply::Finalizers))?;
        Ok(())
    }
    pub fn reply_sleep(&self, generation: u64) -> Result<(), VmError> {
        self.transition(ControlEvent::Reply(generation, Reply::Sleep))?;
        Ok(())
    }
    pub fn reply_initializer(&self, generation: u64) -> Result<(), VmError> {
        self.transition(ControlEvent::Reply(generation, Reply::Initializer))?;
        Ok(())
    }
    /// End the awaited wait with a `ThreadInterruptedException` instead of its reply.
    pub fn interrupt(&self, generation: u64) -> Result<(), VmError> {
        self.transition(ControlEvent::Interrupt(generation))?;
        Ok(())
    }
    /// Permanently revoke this activation's access before dropping its future.
    pub fn disable(&self) {
        self.transition(ControlEvent::Disable)
            .expect("disable is unconditional");
    }
    fn register(&self, request: Request) -> Result<u64, VmError> {
        match self.transition(ControlEvent::Register(request))? {
            Transition::Generation(generation) => Ok(generation),
            _ => unreachable!(),
        }
    }
    fn enter<R>(
        &self,
        f: impl for<'gc> FnOnce(&mut NativeRegion<'gc, 'gc>) -> R,
    ) -> Result<R, VmError> {
        let p = self.adapter.get();
        if p.is_null()
            || self.transition(ControlEvent::Access).is_err()
            || self.entered.replace(true)
        {
            return Err(internal("native adapter unavailable or already entered"));
        }
        struct Exit<'a>(&'a Cell<bool>);
        impl Drop for Exit<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _exit = Exit(&self.entered);
        // SAFETY: F6.NativePollAdapter — The erased pointer and reborrowed region have identical
        // types apart from lifetimes; the entered flag ensures unique access; the poll's install/reset
        // guard keeps the pointer valid; on panic the entry guard resets before the install guard.
        Ok(f(unsafe { &mut *p.cast::<NativeRegion<'_, '_>>() }))
    }
}

/// Thread-affine capability moved into the static native future.
///
/// It must remain local to the VM driver rather than crossing threads:
///
/// ```compile_fail,E0277
/// use dotnet_vm_ops::effects::VmEffects;
/// fn assert_send<T: Send>() {}
/// fn require_send() { assert_send::<VmEffects>(); }
/// ```
///
/// The future polled by the driver is likewise not `Send`:
///
/// ```compile_fail,E0277
/// use dotnet_vm_ops::effects::NativeFuture;
/// fn assert_send<T: Send>() {}
/// fn require_send() { assert_send::<NativeFuture>(); }
/// ```
pub struct VmEffects {
    control: Rc<NativeControl>,
    invocation: NativeInvocation,
}
impl VmEffects {
    pub fn invocation(&self) -> NativeInvocation {
        self.invocation
    }
    /// Request a full collection and resume after one executor turn. If another thread holds
    /// the collection coordinator the request stays pending, so the collection may not have run
    /// when this returns.
    pub async fn collect(&mut self, operand_count: usize) -> NativeResult {
        {
            let mut vm = self.vm().await?;
            vm.discard_scalars(operand_count)?;
            vm.with(|region| region.request_full_collection())??;
        }
        self.yield_now().await?;
        drop(self.vm().await?);
        Ok(())
    }
    /// Call managed code transparently.
    pub async fn call(&mut self, call: NativeCall) -> Result<NativeValue, NativeFailure> {
        self.call_inner(call, false).await
    }

    /// Call managed code, capturing an escaping exception after its cleanup has run.
    /// A guest exception is returned as `NativeFailure::Managed` with an activation-owned
    /// root; host failures remain `NativeFailure::Host`.
    pub async fn try_call(&mut self, call: NativeCall) -> Result<NativeValue, NativeFailure> {
        self.call_inner(call, true).await
    }

    async fn call_inner(
        &mut self,
        call: NativeCall,
        capture: bool,
    ) -> Result<NativeValue, NativeFailure> {
        let mut call = Some(call);
        let mut generation = None;
        std::future::poll_fn(|_| {
            if let Some(expected) = generation {
                let value = match self
                    .control
                    .transition(ControlEvent::Consume(NativeEffect::Call(expected)))
                {
                    Ok(Transition::Reply(Reply::Call(value))) => value,
                    Ok(_) => unreachable!(),
                    Err(error) => return Poll::Ready(Err(error.into())),
                };
                let value = match value {
                    Ok(value) => value,
                    Err(exception) if capture => {
                        return Poll::Ready(
                            match self
                                .control
                                .enter(|region| region.fetch(&exception).map(|_| ()))
                            {
                                Ok(Ok(())) => Err(NativeFailure::Managed(exception)),
                                Ok(Err(error)) | Err(error) => Err(error.into()),
                            },
                        );
                    }
                    Err(_) => {
                        return Poll::Ready(Err(
                            internal("unexpected native exception reply").into()
                        ));
                    }
                };
                if let NativeValue::Value(root) = &value {
                    match self.control.enter(|region| region.fetch(root).map(|_| ())) {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) | Err(error) => return Poll::Ready(Err(error.into())),
                    }
                }
                return Poll::Ready(Ok(value));
            }
            let next = match self.control.register(Request::Call(
                call.take().expect("call requested once"),
                capture,
            )) {
                Ok(next) => next,
                Err(error) => return Poll::Ready(Err(error.into())),
            };
            generation = Some(next);
            Poll::Pending
        })
        .await
    }
    /// Park until the canonical service has published `key`, retrying the probe after every
    /// wake so a GC stop or released wait never loses the request.
    pub async fn await_canonical(
        &mut self,
        key: CanonicalKey,
    ) -> Result<RootedValue, NativeFailure> {
        loop {
            let probe = {
                let mut vm = self.vm().await?;
                vm.with(|region| region.canonical_probe(&key))??
            };
            match probe {
                Ok(value) => return Ok(value),
                Err(wait) => self.wait_initializer(wait).await?,
            }
        }
    }
    /// Ensure a type's static constructor has completed before continuing.
    pub async fn ensure_initialized(
        &mut self,
        description: dotnet_types::TypeDescription,
        generics: dotnet_types::generics::GenericLookup,
    ) -> NativeResult {
        loop {
            let probe = {
                let mut vm = self.vm().await?;
                vm.with(|region| region.probe_initializer(description, &generics))??
            };
            match probe {
                RootedInitProbe::Complete => return Ok(()),
                RootedInitProbe::Failed(Some(exception)) => {
                    return Err(NativeFailure::Managed(exception));
                }
                RootedInitProbe::Failed(None) => {
                    let exception = {
                        let mut vm = self.vm().await?;
                        vm.with(|region| {
                            region.wrap_initializer_failure(&description, None, None)
                        })??
                    };
                    return Err(NativeFailure::Managed(exception));
                }
                RootedInitProbe::Execute(call, mut claim) => {
                    return match self.try_call(call).await {
                        Ok(NativeValue::Void) => {
                            claim.succeed();
                            Ok(())
                        }
                        Ok(_) => Err(internal("initializer returned a value").into()),
                        Err(NativeFailure::Host(error)) => Err(error.into()),
                        Err(NativeFailure::Managed(inner)) => {
                            let mut vm = self.vm().await?;
                            let exception = vm.with(|region| {
                                region.wrap_initializer_failure(
                                    &description,
                                    Some(&inner),
                                    Some(claim.as_mut()),
                                )
                            })??;
                            Err(NativeFailure::Managed(exception))
                        }
                    };
                }
                RootedInitProbe::Waiting(wait) => self.wait_initializer(wait).await?,
            }
        }
    }

    async fn request(&mut self, request: Request) -> Result<Reply, NativeFailure> {
        let mut request = Some(request);
        let mut effect = None;
        let reply = std::future::poll_fn(|_| {
            if let Some(effect) = effect {
                return Poll::Ready(
                    match self.control.transition(ControlEvent::Consume(effect)) {
                        Ok(Transition::Reply(reply)) => Ok(reply),
                        Ok(_) => unreachable!(),
                        Err(error) => Err(error.into()),
                    },
                );
            }
            let request = request.take().expect("effect requested once");
            let kind = request.effect(0);
            match self.control.register(request) {
                Ok(generation) => {
                    effect = Some(match kind {
                        NativeEffect::Monitor(_) => NativeEffect::Monitor(generation),
                        NativeEffect::Event(_) => NativeEffect::Event(generation),
                        NativeEffect::Finalizers(_) => NativeEffect::Finalizers(generation),
                        NativeEffect::Sleep(_) => NativeEffect::Sleep(generation),
                        NativeEffect::Initializer(_) => NativeEffect::Initializer(generation),
                        _ => unreachable!(),
                    });
                    Poll::Pending
                }
                Err(error) => Poll::Ready(Err(NativeFailure::from(error))),
            }
        })
        .await?;
        if let Reply::Interrupted(_) = reply {
            return Err(self.vm().await?.exception(
                "System.Threading.ThreadInterruptedException",
                "Thread was interrupted from a waiting state.",
            )?);
        }
        Ok(reply)
    }
    async fn wait_initializer(&mut self, wait: Box<dyn NativeInitWait>) -> NativeResult {
        self.request(Request::Initializer(wait)).await?;
        Ok(())
    }
    /// Wait for a managed thread, retaining the same deadline across GC stops.
    pub async fn join_thread(
        &mut self,
        completion: Box<dyn NativeThreadCompletion>,
        deadline: Option<std::time::Instant>,
    ) -> Result<Option<Result<(), String>>, NativeFailure> {
        let completion: Rc<dyn NativeThreadCompletion> = Rc::from(completion);
        loop {
            if completion.finished() {
                return Ok(Some(completion.outcome()));
            }
            if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                return Ok(None);
            }
            self.wait_initializer(Box::new(ThreadJoinWait {
                completion: completion.clone(),
                deadline,
            }))
            .await?;
        }
    }
    /// Wait until no arena, live or retired, has queued or running finalizers.
    pub async fn wait_finalizers(&mut self) -> NativeResult {
        self.request(Request::Finalizers).await?;
        Ok(())
    }
    /// Park until the absolute deadline, or indefinitely when it is absent.
    pub async fn sleep_until(&mut self, deadline: Option<std::time::Instant>) -> NativeResult {
        self.request(Request::Sleep(deadline)).await?;
        Ok(())
    }
    /// Wait for monitor ownership. A deadline is absolute and remains in force across stops.
    pub async fn monitor_enter(
        &mut self,
        object: RootedValue,
        deadline: Option<std::time::Instant>,
    ) -> Result<bool, NativeFailure> {
        match self
            .request(Request::Monitor(object, deadline, MonitorOperation::Enter))
            .await?
        {
            Reply::Monitor(acquired) => Ok(acquired),
            _ => unreachable!(),
        }
    }
    /// Wait for monitor ownership on behalf of `LowLevelLock`.
    pub async fn monitor_enter_uninterruptible(&mut self, object: RootedValue) -> NativeResult {
        self.request(Request::Monitor(
            object,
            None,
            MonitorOperation::EnterUninterruptible,
        ))
        .await?;
        Ok(())
    }
    /// Release an owned monitor, wait for a pulse or deadline, and restore ownership.
    pub async fn monitor_wait(
        &mut self,
        object: RootedValue,
        deadline: Option<std::time::Instant>,
    ) -> Result<bool, NativeFailure> {
        match self
            .request(Request::Monitor(object, deadline, MonitorOperation::Wait))
            .await?
        {
            Reply::Monitor(pulsed) => Ok(pulsed),
            _ => unreachable!(),
        }
    }
    /// Wait on one VM-owned wait object until it is acquired or the absolute deadline expires.
    pub async fn event_wait(
        &mut self,
        id: isize,
        deadline: Option<std::time::Instant>,
    ) -> Result<bool, NativeFailure> {
        Ok(self
            .wait_objects(NativeWaitTarget::Any(vec![id]), deadline)
            .await?
            .is_some())
    }
    /// Wait on VM-owned wait objects. Returns the index a wait-any acquired, zero for a
    /// wait-all, and `None` once the absolute deadline expires.
    pub async fn wait_objects(
        &mut self,
        target: NativeWaitTarget,
        deadline: Option<std::time::Instant>,
    ) -> Result<Option<usize>, NativeFailure> {
        match self.request(Request::Event(target, deadline)).await? {
            Reply::Event(acquired) => Ok(acquired),
            _ => unreachable!(),
        }
    }
    /// Explicitly return to the executor once.
    pub async fn yield_now(&mut self) -> Result<(), NativeFailure> {
        let mut first = true;
        std::future::poll_fn(|_| {
            if first {
                first = false;
                if let Err(error) = self.control.register(Request::Yield) {
                    return Poll::Ready(Err(error.into()));
                }
                Poll::Pending
            } else {
                Poll::Ready(
                    self.control
                        .transition(ControlEvent::Access)
                        .map(|_| ())
                        .map_err(Into::into),
                )
            }
        })
        .await
    }
    /// Grant synchronous access only after honoring stops and the fairness quantum.
    pub async fn vm(&mut self) -> Result<VmAccess<'_>, NativeFailure> {
        loop {
            let stop = self
                .control
                .enter(|region| region.backend.stop_requested())?;
            if !stop && self.control.grants.get() != 0 {
                break;
            }
            self.yield_now().await?;
        }
        let remaining = self.control.grants.get();
        if remaining == 0 {
            return Err(internal("native access resumed without a fresh turn").into());
        }
        self.control.grants.set(remaining - 1);
        self.control.accesses.set(self.control.accesses.get() + 1);
        Ok(VmAccess { fx: self })
    }
}
/// Exclusive access to the VM; holds no heap borrow.
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::{RootedValue, VmEffects};
/// async fn escape(mut fx: VmEffects, root: RootedValue) {
///     let mut vm = fx.vm().await.unwrap();
///     let value = vm.with(|region| region.fetch(&root).unwrap()).unwrap();
///     drop(value);
/// }
/// ```
///
/// The callback cannot return the region itself, or a future holding it:
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::VmEffects;
/// async fn escape(mut fx: VmEffects) {
///     let mut vm = fx.vm().await.unwrap();
///     let region = vm.with(|region| region).unwrap();
///     drop(region);
/// }
/// ```
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::{RootedValue, VmEffects};
/// async fn escape(mut fx: VmEffects, root: RootedValue) {
///     let mut vm = fx.vm().await.unwrap();
///     let future = vm.with(|region| async move { region.fetch(&root) }).unwrap();
///     drop(future);
/// }
/// ```
///
/// An access or its view cannot remain live while another effect borrows the capability:
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::VmEffects;
/// async fn escape(mut fx: VmEffects) {
///     let vm = fx.vm().await.unwrap();
///     fx.yield_now().await.unwrap();
///     drop(vm);
/// }
/// ```
///
/// ```compile_fail
/// use dotnet_vm_ops::effects::{RootedValue, VmEffects};
/// async fn escape(mut fx: VmEffects, root: RootedValue) {
///     let mut vm = fx.vm().await.unwrap();
///     let view = vm.string(&root);
///     fx.yield_now().await.unwrap();
///     drop(view);
/// }
/// ```
///
/// A branded stack value cannot be captured in the static native future:
///
/// ```compile_fail
/// use dotnet_value::StackValue;
/// use dotnet_vm_ops::effects::NativeFuture;
/// fn escape<'gc>(value: StackValue<'gc>) -> NativeFuture {
///     Box::pin(async move { drop(value); Ok(()) })
/// }
/// ```
pub struct VmAccess<'fx> {
    fx: &'fx mut VmEffects,
}
impl Drop for VmAccess<'_> {
    fn drop(&mut self) {
        self.fx
            .control
            .accesses
            .set(self.fx.control.accesses.get() - 1);
    }
}
impl<'fx> VmAccess<'fx> {
    pub fn with<R>(
        &mut self,
        f: impl for<'gc> FnOnce(&mut NativeRegion<'gc, 'gc>) -> R,
    ) -> Result<R, VmError> {
        self.fx.control.enter(f)
    }
    #[doc(hidden)]
    pub fn with_family<F: NativeBackendFamily, O: NativeFamilyOperation<F>>(
        &mut self,
        f: O,
    ) -> Result<O::Output, VmError> {
        self.with(|region| region.with_family::<F, O>(f))?
    }
    pub fn prepare_multicast(&mut self) -> Result<(RootedValue, Vec<RootedValue>), NativeFailure> {
        Ok(self.with(|region| region.prepare_multicast())??)
    }
    pub fn reflection_static_complete(
        &mut self,
        field: &dotnet_types::members::FieldDescription,
        lookup: &dotnet_types::generics::GenericLookup,
        value: Option<&RootedValue>,
        pointer_wrapper: Option<&RootedValue>,
    ) -> NativeResult {
        self.with(|region| {
            region.reflection_static_complete(field, lookup, value, pointer_wrapper)
        })?
    }
    pub fn prepare_reflection(&mut self) -> Result<NativeReflectionStep, NativeFailure> {
        self.with(|region| region.prepare_reflection())?
    }
    pub fn multicast_call(
        &mut self,
        receiver: &RootedValue,
        arguments: &[RootedValue],
        index: usize,
    ) -> Result<Option<NativeCall>, NativeFailure> {
        Ok(self.with(|region| region.multicast_call(receiver, arguments, index))??)
    }
    pub fn push_value(&mut self, value: NativeValue) -> NativeResult {
        Ok(self.with(|region| region.push_value(value))??)
    }
    pub fn prepare_monitor(
        &mut self,
        timed: bool,
        byref: bool,
    ) -> Result<(RootedValue, Option<RootedValue>, Option<i32>), NativeFailure> {
        Ok(self.with(|region| region.prepare_monitor(timed, byref))??)
    }
    pub fn exception(&mut self, name: &str, message: &str) -> Result<NativeFailure, VmError> {
        self.with(|region| region.exception(name, message, None))?
    }
    pub fn argument_out_of_range(&mut self, parameter: &str) -> Result<NativeFailure, VmError> {
        self.with(|region| {
            region.exception(
                "System.ArgumentOutOfRangeException",
                parameter,
                Some(parameter),
            )
        })?
    }
    pub fn is_null(&mut self, object: &RootedValue) -> Result<bool, VmError> {
        self.with(|region| {
            Ok(matches!(
                region.fetch(object)?,
                StackValue::ObjectRef(ObjectRef(None))
            ))
        })?
    }
    pub fn monitor_owned(&mut self, object: &RootedValue) -> Result<bool, VmError> {
        self.with(|region| region.monitor_owned(object))?
    }
    pub fn processing_finalizer(&mut self) -> Result<bool, VmError> {
        self.with(|region| region.backend.processing_finalizer())?
    }
    /// # Safety
    /// The pointer must designate synchronized, initialized boolean storage without overlapping
    /// reference slots. The backend checks the complete range and live owner.
    pub unsafe fn read_monitor_flag(&mut self, pointer: &RootedValue) -> Result<bool, VmError> {
        self.with(|region| {
            // SAFETY: F10.RawMemoryAccessValid — the caller supplies the boolean storage contract.
            unsafe { region.read_monitor_flag(pointer) }
        })?
    }
    /// # Safety
    /// Any in-range byte must be writable boolean storage, with synchronized access and no
    /// overlapping reference slot. The backend checks the complete range and live owner.
    pub unsafe fn write_monitor_flag(
        &mut self,
        pointer: &RootedValue,
        value: bool,
    ) -> NativeResult {
        Ok(self.with(|region| {
            // SAFETY: F10.RawMemoryAccessValid — this method's caller supplies the bool storage contract.
            unsafe { region.write_monitor_flag(pointer, value) }
        })??)
    }
    pub fn push_bool(&mut self, value: bool) -> NativeResult {
        Ok(self.with(|region| region.push_bool(value))??)
    }
    pub fn pop_object(&mut self) -> Result<RootedValue, NativeFailure> {
        Ok(self.with(|region| region.pop_object())??)
    }
    pub fn pop_string(&mut self) -> Result<RootedValue, NativeFailure> {
        Ok(self.with(|region| region.pop_string())??)
    }
    /// Pop a string receiver, returning `None` for a non-reference operand. A null reference
    /// is returned as a rooted value so the body can distinguish it from a wrong type.
    pub fn pop_string_candidate(&mut self) -> Result<Option<RootedValue>, NativeFailure> {
        Ok(self.with(|region| region.pop_string_candidate())??)
    }
    pub fn discard_scalars(&mut self, count: usize) -> NativeResult {
        Ok(self.with(|region| region.discard_scalars(count))??)
    }
    pub fn pop_pointer(&mut self) -> Result<RootedValue, NativeFailure> {
        Ok(self.with(|region| region.pop_pointer())??)
    }
    pub fn pop_int(&mut self) -> Result<i32, NativeFailure> {
        Ok(self.with(|region| region.pop_int())??)
    }
    pub fn pop_native_int(&mut self) -> Result<isize, NativeFailure> {
        Ok(self.with(|region| region.pop_native_int())??)
    }
    /// Copy one bounded chunk of a memmove and return its length.
    ///
    /// # Safety
    /// Unmanaged ranges must stay valid for `total` bytes, with synchronized access. Managed
    /// ranges are resolved and checked on every call.
    pub unsafe fn bulk_copy_chunk(
        &mut self,
        source: &RootedValue,
        destination: &RootedValue,
        total: usize,
        done: usize,
    ) -> Result<usize, NativeFailure> {
        Ok(self.with(|region| {
            // SAFETY: F10.RawMemoryAccessValid — this method's caller supplies the contract.
            unsafe { region.bulk_copy_chunk(source, destination, total, done) }
        })??)
    }
    /// Fill one bounded chunk and return its length.
    ///
    /// # Safety
    /// As for [`VmAccess::bulk_copy_chunk`].
    pub unsafe fn bulk_fill_chunk(
        &mut self,
        destination: &RootedValue,
        total: usize,
        done: usize,
        value: u8,
    ) -> Result<usize, NativeFailure> {
        Ok(self.with(|region| {
            // SAFETY: F10.RawMemoryAccessValid — this method's caller supplies the contract.
            unsafe { region.bulk_fill_chunk(destination, total, done, value) }
        })??)
    }
    pub fn push_new_string(&mut self, chars: Vec<u16>) -> NativeResult {
        Ok(self.with(|region| region.backend.push_new_string(chars))??)
    }
    pub fn string<'view>(&'view mut self, source: &'view RootedValue) -> VmString<'view, 'fx> {
        VmString {
            access: self,
            source,
        }
    }
}
/// A bounded proxy, never a heap slice or lock.
pub struct VmString<'view, 'fx> {
    access: &'view mut VmAccess<'fx>,
    source: &'view RootedValue,
}
impl VmString<'_, '_> {
    pub fn copy_chunk(
        &mut self,
        start: usize,
        length: usize,
        output: &mut Vec<u16>,
    ) -> NativeResult {
        self.access.with(|region| {
            let StackValue::ObjectRef(ObjectRef(Some(handle))) = region.fetch(self.source)? else {
                return Err(internal("native string root invalid"));
            };
            let inner = handle.borrow();
            let HeapStorage::Str(chars) = &inner.storage else {
                return Err(internal("native string root invalid"));
            };
            let offset = output.len();
            if offset > length {
                return Err(internal("native string output exceeds range"));
            }
            let end = offset
                .checked_add(length.saturating_sub(offset).min(64 * 1024))
                .and_then(|n| start.checked_add(n))
                .ok_or_else(|| internal("native string range overflow"))?;
            let from = start
                .checked_add(offset)
                .ok_or_else(|| internal("native string range overflow"))?;
            let chunk = chars
                .get(from..end)
                .ok_or_else(|| internal("native string range invalid"))?;
            output.extend_from_slice(chunk);
            Ok(())
        })??;
        Ok(())
    }
}

/// Poll a future with a temporary adapter and validate its effect discipline.
pub fn poll_native(
    control: &NativeControl,
    future: Pin<&mut dyn Future<Output = NativeResult>>,
    region: &mut NativeRegion<'_, '_>,
) -> Result<NativePoll, VmError> {
    poll_native_impl(control, future, region, true)
}

/// Continue a native effect without replenishing the turn's access grants.
pub fn poll_native_continuation(
    control: &NativeControl,
    future: Pin<&mut dyn Future<Output = NativeResult>>,
    region: &mut NativeRegion<'_, '_>,
) -> Result<NativePoll, VmError> {
    poll_native_impl(control, future, region, false)
}

fn poll_native_impl(
    control: &NativeControl,
    future: Pin<&mut dyn Future<Output = NativeResult>>,
    region: &mut NativeRegion<'_, '_>,
    new_turn: bool,
) -> Result<NativePoll, VmError> {
    if control.transition(ControlEvent::BeforePoll).is_err()
        || !control.adapter.get().is_null()
        || control.accesses.get() != 0
        || control.entered.get()
        || region.backend.active_scope_depth() != 0
    {
        control.disable();
        return Err(internal("invalid native poll entry"));
    }
    if new_turn {
        control.grants.set(VM_ACCESS_QUANTUM);
    }
    control.adapter.set(ptr::from_mut(region).cast());
    struct Reset<'a> {
        control: &'a NativeControl,
        completed: bool,
    }
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.control.adapter.set(ptr::null_mut());
            if !self.completed {
                self.control.disable();
            }
        }
    }
    let mut reset = Reset {
        control,
        completed: false,
    };
    let poll = future.poll(&mut Context::from_waker(Waker::noop()));
    reset.completed = true;
    drop(reset);
    if control.accesses.get() != 0
        || control.entered.get()
        || region.backend.active_scope_depth() != 0
    {
        control.disable();
        return Err(internal("invalid native poll result"));
    }
    let transition = control.transition(ControlEvent::AfterPoll(poll.is_pending()));
    match (poll, transition) {
        (Poll::Pending, Ok(Transition::Request(generation, request))) => Ok(NativePoll::Pending(
            NativeRequest::from_request(generation, request),
        )),
        (Poll::Ready(result), Ok(Transition::Unit)) => Ok(NativePoll::Ready(result)),
        _ => {
            control.disable();
            Err(internal("invalid native poll result"))
        }
    }
}

/// Read-only evaluation-stack access while choosing an intrinsic path.
pub struct NativeOperandView<'a, 'gc> {
    stack: &'a dyn crate::EvalStackOps<'gc>,
    length: Option<usize>,
}
impl<'a, 'gc> NativeOperandView<'a, 'gc> {
    pub fn new(stack: &'a dyn crate::EvalStackOps<'gc>) -> Self {
        Self {
            stack,
            length: None,
        }
    }

    /// Construct a view restricted to an operand window already checked by the VM dispatcher.
    pub fn checked_window(stack: &'a dyn crate::EvalStackOps<'gc>, length: usize) -> Self {
        Self {
            stack,
            length: Some(length),
        }
    }

    pub fn peek_at(&self, offset: usize) -> StackValue<'gc> {
        assert!(
            self.length.is_none_or(|length| offset < length),
            "native selector read outside its checked operand window"
        );
        self.stack.peek_stack_at(offset)
    }
}

/// Selector outcome before any operands are consumed.
///
/// `Fallback` runs the `fallback` handler registered on the same `#[dotnet_intrinsic]`, so a
/// selector never names it and the two cannot drift apart. Requesting an absent handler is a
/// driver invariant error. Threading selectors capture timeout
/// values and reject Transient byref origins; their bodies validate committed
/// operands; Monitor.Wait has no fallback. Threading and Substring selectors reject malformed
/// captured operand shapes. Substring selects a measured synchronous fast path only for valid
/// copies of at most one chunk; invalid ranges and larger copies reach the body. Reflection
/// retains its separate validation and transport exclusions.
pub enum NativeSelection {
    Async(NativeInvocation),
    Fallback,
    Reject(VmError),
    InvalidProgram,
}
pub type NativeSyncHandler<T> = fn(
    &mut T,
    dotnet_types::members::MethodDescription,
    &dotnet_types::generics::GenericLookup,
) -> dotnet_vm_data::StepResult;
pub type NativeSelector<'gc, T> = fn(
    &T,
    NativeOperandView<'_, 'gc>,
    &dotnet_types::members::MethodDescription,
    &dotnet_types::generics::GenericLookup,
) -> NativeSelection;

/// Connects a generated dispatch arm to its selector without constraining the body.
pub trait NativeSelectorProvider<'gc, T> {
    fn selector() -> Option<NativeSelector<'gc, T>>;
    fn fallback() -> Option<NativeSyncHandler<T>>;
}

/// Intrinsic calls and intrinsic `newobj` can suspend through the common invocation driver.
#[derive(Debug)]
pub enum NativeDispatchMode {
    /// An ordinary call; managed, intrinsic and redirected paths share one driver.
    Call,
    /// An ordinary call with its return obligation transferred to the selected callee.
    CallWithDestination(dotnet_vm_data::FrameReturnDestination),
    /// A `newobj` intrinsic, with the result shape determined by its receiver.
    Constructor(NativeConstructorKind),
    /// A `newobj` intrinsic with its caller destination and optional value receiver home.
    ConstructorWithInvocation {
        kind: NativeConstructorKind,
        destination: dotnet_vm_data::FrameReturnDestination,
        constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
    },
}

/// Operand and result convention for intrinsic `newobj`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeConstructorKind {
    ValueType,
    String,
    Object,
}

/// Host entry hook for one native implementation; the VM driver owns selection, commitment and resumption.
pub trait NativeIntrinsicHost<'gc> {
    fn start_native(
        &mut self,
        _method: dotnet_types::members::MethodDescription,
        _mode: NativeDispatchMode,
        _generics: &dotnet_types::generics::GenericLookup,
        _selector: Option<NativeSelector<'gc, Self>>,
        _fallback: Option<NativeSyncHandler<Self>>,
        _entry: fn(VmEffects) -> NativeFuture,
    ) -> dotnet_vm_data::StepResult
    where
        Self: Sized,
    {
        dotnet_vm_data::StepResult::internal_error("native effects driver unavailable")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_utils::{ArenaId, gc::ThreadSafeLock};
    use dotnet_value::{CLRString, object::ObjectInner};
    use gc_arena::{Arena, GcWeak};

    struct Mock<'gc> {
        operands: Vec<StackValue<'gc>>,
        output: Vec<Vec<u16>>,
        stop: bool,
        depth: Rc<Cell<usize>>,
    }
    impl<'gc> NativeBackend<'gc> for Mock<'gc> {
        fn stop_requested(&self) -> bool {
            self.stop
        }
        fn active_scope_depth(&self) -> usize {
            self.depth.get()
        }
        fn operands(&mut self) -> &mut Vec<StackValue<'gc>> {
            &mut self.operands
        }
        fn push_new_string(&mut self, chars: Vec<u16>) -> Result<(), VmError> {
            self.output.push(chars);
            Ok(())
        }
    }
    struct MockFamily;
    struct OtherFamily;

    // SAFETY: F6.NativeBackendFamily — the mock has only the arena brand.
    unsafe impl NativeBackendFamily for MockFamily {
        type Backend<'a, 'b, 'gc>
            = Mock<'gc>
        where
            'gc: 'b,
            'b: 'a;
    }
    // SAFETY: F6.NativeBackendFamily — same concrete mock, distinct family marker.
    unsafe impl NativeBackendFamily for OtherFamily {
        type Backend<'a, 'b, 'gc>
            = Mock<'gc>
        where
            'gc: 'b,
            'b: 'a;
    }
    struct Probe;
    impl<F: NativeBackendFamily> NativeFamilyOperation<F> for Probe {
        type Output = ();
        fn run<'a, 'b, 'gc>(
            self,
            backend: &mut F::Backend<'a, 'b, 'gc>,
            _: NativeOperationRoots<'_, 'gc>,
        ) where
            'gc: 'b,
            'b: 'a,
        {
            backend.operands().push(StackValue::Int32(42));
        }
    }

    #[test]
    fn typed_family_requires_exact_registration() {
        arena().mutate(|mc, roots| {
            for registered in [false, true] {
                let control = NativeControl::new();
                let mut fx = control.effects(invocation()).unwrap();
                let mut future = Box::pin(async move {
                    let mut vm = fx.vm().await?;
                    assert!(vm.with_family::<OtherFamily, _>(Probe).is_err());
                    assert_eq!(vm.with_family::<MockFamily, _>(Probe).is_ok(), registered);
                    Ok(())
                });
                let mut backend = mock();
                let mut region = if registered {
                    NativeRegion::new_family::<MockFamily>(mc, *roots, &mut backend)
                } else {
                    NativeRegion::new(mc, *roots, &mut backend)
                };
                assert!(matches!(
                    poll_native(&control, future.as_mut(), &mut region),
                    Ok(NativePoll::Ready(Ok(())))
                ));
                assert_eq!(backend.operands.len(), usize::from(registered));
            }
        });
    }

    struct PanicProbe(Rc<NativeControl>);
    impl NativeFamilyOperation<MockFamily> for PanicProbe {
        type Output = ();
        fn run<'a, 'b, 'gc>(self, _: &mut Mock<'gc>, _: NativeOperationRoots<'_, 'gc>)
        where
            'gc: 'b,
            'b: 'a,
        {
            assert!(
                self.0.enter(|_| ()).is_err(),
                "typed entry remains exclusive"
            );
            panic!("typed callback panic");
        }
    }

    #[test]
    fn typed_family_panic_revokes_access() {
        arena().mutate(|mc, roots| {
            let control = NativeControl::new();
            let nested = control.clone();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                fx.vm()
                    .await?
                    .with_family::<MockFamily, _>(PanicProbe(nested))?;
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new_family::<MockFamily>(mc, *roots, &mut backend);
            let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                poll_native(&control, future.as_mut(), &mut region)
            })) else {
                panic!("poll must panic");
            };
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"typed callback panic"));
            assert!(control.adapter.get().is_null());
            assert!(!control.entered.get());
            assert_eq!(control.accesses.get(), 0);
            assert!(matches!(*control.state.borrow(), ControlState::Disabled));
            assert!(control.enter(|_| ()).is_err());
        });
    }

    fn invocation() -> NativeInvocation {
        NativeInvocation {
            start: 0,
            length: 0,
            parameter_count: 0,
        }
    }
    fn mock<'gc>() -> Mock<'gc> {
        Mock {
            operands: vec![],
            output: vec![],
            stop: false,
            depth: Rc::new(Cell::new(0)),
        }
    }
    fn arena() -> Arena<Rootable![DynamicRootSet<'_>]> {
        Arena::new(|mc| DynamicRootSet::new(mc))
    }

    fn test_call() -> NativeCall {
        NativeCall {
            method: dotnet_types::members::MethodDescription::new(
                dotnet_types::TypeDescription::NULL,
                dotnet_types::generics::GenericLookup::default(),
                dotnetdll::prelude::MethodMemberIndex::Method(0),
            ),
            generics: Default::default(),
            arguments: vec![],
        }
    }

    #[test]
    fn abandoned_call_cannot_yield_or_access_vm() {
        for replied in [false, true] {
            arena().mutate(|mc, roots| {
                let control = NativeControl::new();
                let mut fx = control.effects(invocation()).unwrap();
                let mut backend = mock();
                let mut region = NativeRegion::new(mc, *roots, &mut backend);
                let mut call = Box::pin(async { fx.call(test_call()).await.map(|_| ()) });
                assert!(matches!(
                    poll_native(&control, call.as_mut(), &mut region),
                    Ok(NativePoll::Pending(NativeRequest::Call(1, _, false)))
                ));
                drop(call);
                if replied {
                    control.reply_call(1, NativeValue::Void).unwrap();
                }
                let mut yield_future = Box::pin(fx.yield_now());
                assert!(matches!(
                    yield_future
                        .as_mut()
                        .poll(&mut Context::from_waker(Waker::noop())),
                    Poll::Ready(Err(_))
                ));
                drop(yield_future);
                if replied {
                    let mut future = Box::pin(async {
                        assert!(matches!(fx.vm().await, Err(NativeFailure::Host(_))));
                        Ok(())
                    });
                    assert!(poll_native(&control, future.as_mut(), &mut region).is_err());
                } else {
                    let mut access = Box::pin(fx.vm());
                    assert!(matches!(
                        access
                            .as_mut()
                            .poll(&mut Context::from_waker(Waker::noop())),
                        Poll::Ready(Err(_))
                    ));
                }
            });
        }
    }

    #[test]
    fn control_transition_table() {
        struct Wait;
        impl NativeInitWait for Wait {
            fn ready(&self) -> bool {
                false
            }
            fn subscribe(
                &self,
                _: dotnet_utils::sync::Arc<dyn Fn() + Send + Sync>,
            ) -> Box<dyn NativeInitRegistration> {
                unreachable!()
            }
        }
        fn request(kind: usize) -> Request {
            match kind {
                0 => Request::Yield,
                1 => Request::Call(test_call(), true),
                2 => Request::Monitor(
                    RootedValue(RootedValueInner::Null),
                    None,
                    MonitorOperation::Wait,
                ),
                3 => Request::Event(NativeWaitTarget::Any(vec![42]), None),
                4 => Request::Finalizers,
                5 => Request::Sleep(None),
                6 => Request::Initializer(Box::new(Wait)),
                _ => unreachable!(),
            }
        }
        fn reply(kind: usize) -> Reply {
            match kind {
                1 => Reply::Call(Ok(NativeValue::Void)),
                2 => Reply::Monitor(true),
                3 => Reply::Event(Some(0)),
                4 => Reply::Finalizers,
                5 => Reply::Sleep,
                6 => Reply::Initializer,
                _ => unreachable!(),
            }
        }
        for kind in 0..=6 {
            let control = NativeControl::new();
            assert!(control.transition(ControlEvent::AfterPoll(true)).is_err());
            control.transition(ControlEvent::Issue).unwrap();
            assert!(control.transition(ControlEvent::AfterPoll(true)).is_err());
            assert!(matches!(
                control.transition(ControlEvent::Register(request(kind))),
                Ok(Transition::Generation(1))
            ));
            assert!(control.transition(ControlEvent::AfterPoll(false)).is_err());
            assert!(
                control
                    .transition(ControlEvent::Reply(1, Reply::Finalizers))
                    .is_err()
            );
            let Ok(Transition::Request(generation, payload)) =
                control.transition(ControlEvent::AfterPoll(true))
            else {
                panic!("request not transferred")
            };
            assert_eq!(generation, 1);
            assert_eq!(payload.effect(generation), request(kind).effect(1));
            assert!(control.transition(ControlEvent::AfterPoll(true)).is_err());
            if kind == 0 {
                assert!(matches!(*control.state.borrow(), ControlState::Idle(1)));
                assert!(
                    control
                        .transition(ControlEvent::Reply(1, Reply::Finalizers))
                        .is_err()
                );
            } else {
                assert!(
                    control
                        .transition(ControlEvent::Register(request(0)))
                        .is_err()
                );
                for other in 1..=6 {
                    if other != kind {
                        assert!(
                            control
                                .transition(ControlEvent::Reply(1, reply(other)))
                                .is_err()
                        );
                    }
                }
                assert!(
                    control
                        .transition(ControlEvent::Reply(0, reply(kind)))
                        .is_err()
                );
                assert!(
                    matches!(*control.state.borrow(), ControlState::Awaiting(effect) if effect == request(kind).effect(1))
                );
                control
                    .transition(ControlEvent::Reply(1, reply(kind)))
                    .unwrap();
                assert!(
                    control
                        .transition(ControlEvent::Reply(1, reply(kind)))
                        .is_err()
                );
                assert!(
                    control
                        .transition(ControlEvent::Consume(request(kind).effect(0)))
                        .is_err()
                );
                assert!(matches!(
                    control.transition(ControlEvent::Consume(request(kind).effect(1))),
                    Ok(Transition::Reply(_))
                ));
                assert!(matches!(*control.state.borrow(), ControlState::Idle(1)));
            }
            control.disable();
            assert!(matches!(*control.state.borrow(), ControlState::Disabled));
            assert!(
                control
                    .transition(ControlEvent::Register(request(kind)))
                    .is_err()
            );
        }
        // Check every state against each event, including stale and wrong-kind replies.
        fn state_key(state: &ControlState) -> (usize, u64) {
            match state {
                ControlState::Unissued => (0, 0),
                ControlState::Idle(g) => (1, *g),
                ControlState::Registered {
                    generation,
                    request,
                } => (3 + kind_of(request.effect(*generation)), *generation),
                ControlState::Awaiting(effect) => (9 + kind_of(*effect), generation_of(*effect)),
                ControlState::ReplyReady { generation, reply } => {
                    (15 + kind_of(reply.effect(*generation)), *generation)
                }
                ControlState::Disabled => (22, 0),
            }
        }
        fn kind_of(effect: NativeEffect) -> usize {
            match effect {
                NativeEffect::Yield => 0,
                NativeEffect::Call(_) => 1,
                NativeEffect::Monitor(_) => 2,
                NativeEffect::Event(_) => 3,
                NativeEffect::Finalizers(_) => 4,
                NativeEffect::Sleep(_) => 5,
                NativeEffect::Initializer(_) => 6,
            }
        }
        fn generation_of(effect: NativeEffect) -> u64 {
            match effect {
                NativeEffect::Yield => unreachable!(),
                NativeEffect::Call(g)
                | NativeEffect::Monitor(g)
                | NativeEffect::Event(g)
                | NativeEffect::Finalizers(g)
                | NativeEffect::Sleep(g)
                | NativeEffect::Initializer(g) => g,
            }
        }
        for state in 0..=22 {
            for event in 0..=37 {
                let control = NativeControl::new();
                *control.state.borrow_mut() = match state {
                    0 => ControlState::Unissued,
                    1 => ControlState::Idle(7),
                    2 => ControlState::Idle(u64::MAX),
                    3..=9 => ControlState::Registered {
                        generation: 7,
                        request: request(state - 3),
                    },
                    10..=15 => ControlState::Awaiting(request(state - 9).effect(7)),
                    16..=21 => ControlState::ReplyReady {
                        generation: 7,
                        reply: reply(state - 15),
                    },
                    _ => ControlState::Disabled,
                };
                let input =
                    match event {
                        0 => ControlEvent::Issue,
                        1 => ControlEvent::Access,
                        2 => ControlEvent::BeforePoll,
                        3 => ControlEvent::AfterPoll(false),
                        4 => ControlEvent::AfterPoll(true),
                        5 => ControlEvent::Disable,
                        6..=12 => ControlEvent::Register(request(event - 6)),
                        13..=24 => ControlEvent::Reply(
                            if event < 19 { 7 } else { 6 },
                            reply((event - 13) % 6 + 1),
                        ),
                        25..=36 => ControlEvent::Consume(
                            request((event - 25) % 6 + 1).effect(if event < 31 { 7 } else { 6 }),
                        ),
                        _ => ControlEvent::Consume(NativeEffect::Yield),
                    };
                let expected = match event {
                    0 => state == 0,
                    1 | 3 => state == 1 || state == 2,
                    2 => state == 1 || state == 2 || (16..=21).contains(&state),
                    4 => (3..=9).contains(&state),
                    5 => true,
                    6..=12 => state == 1,
                    13..=18 => state == event - 3,
                    25..=30 => state == event - 9,
                    _ => false,
                };
                let before = state_key(&control.state.borrow());
                assert_eq!(
                    control.transition(input).is_ok(),
                    expected,
                    "state {state}, event {event}"
                );
                let after = match (expected, event, state) {
                    (false, _, _) => before,
                    (_, 0, _) => (1, 0),
                    (_, 4, 3) => (1, 7),
                    (_, 4, 4..=9) => (state + 6, 7),
                    (_, 5, _) => (22, 0),
                    (_, 6..=12, _) => (event - 3, 8),
                    (_, 13..=18, _) => (event + 3, 7),
                    (_, 25..=30, _) => (1, 7),
                    _ => before,
                };
                assert_eq!(
                    state_key(&control.state.borrow()),
                    after,
                    "state {state}, event {event}"
                );
            }
        }
        let control = NativeControl::new();
        *control.state.borrow_mut() = ControlState::Idle(u64::MAX);
        assert!(
            control
                .transition(ControlEvent::Register(request(0)))
                .is_err()
        );
        assert!(matches!(
            *control.state.borrow(),
            ControlState::Idle(u64::MAX)
        ));
    }

    #[test]
    fn terminal_control_cleanup_preserves_transferred_request_ownership() {
        struct Wait(Rc<Cell<usize>>);
        impl Drop for Wait {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        impl NativeInitWait for Wait {
            fn ready(&self) -> bool {
                false
            }
            fn subscribe(
                &self,
                _: dotnet_utils::sync::Arc<dyn Fn() + Send + Sync>,
            ) -> Box<dyn NativeInitRegistration> {
                unreachable!()
            }
        }
        for transferred in [false, true] {
            let drops = Rc::new(Cell::new(0));
            let control = NativeControl::new();
            control.transition(ControlEvent::Issue).unwrap();
            control
                .register(Request::Initializer(Box::new(Wait(drops.clone()))))
                .unwrap();
            let payload = if transferred {
                let Ok(Transition::Request(_, request)) =
                    control.transition(ControlEvent::AfterPoll(true))
                else {
                    panic!("missing request")
                };
                Some(request)
            } else {
                None
            };
            control.disable();
            assert_eq!(drops.get(), usize::from(!transferred));
            assert!(control.reply_initializer(1).is_err());
            drop(payload);
            assert_eq!(drops.get(), 1);
        }
    }

    #[test]
    fn storage_scopes_are_rejected_at_poll_boundaries() {
        for leak_during_poll in [false, true] {
            arena().mutate(|mc, roots| {
                let control = NativeControl::new();
                let _fx = control.effects(invocation()).unwrap();
                let mut backend = mock();
                let depth = backend.depth.clone();
                if !leak_during_poll {
                    depth.set(1);
                }
                let polled = Rc::new(Cell::new(false));
                let witness = polled.clone();
                let mut future = Box::pin(async move {
                    witness.set(true);
                    depth.set(1);
                    Ok(())
                });
                let mut region = NativeRegion::new(mc, *roots, &mut backend);
                assert!(poll_native(&control, future.as_mut(), &mut region).is_err());
                assert_eq!(polled.get(), leak_during_poll);
                assert!(matches!(*control.state.borrow(), ControlState::Disabled));
            });
        }
    }

    #[derive(Default)]
    struct MinimalHost {
        fallback_calls: usize,
    }

    impl NativeIntrinsicHost<'static> for MinimalHost {}

    fn unused_native_entry(_: VmEffects) -> NativeFuture {
        Box::pin(async { Ok(()) })
    }

    #[test]
    fn default_native_host_requires_the_vm_driver() {
        use dotnetdll::prelude::MethodMemberIndex;

        let mut host = MinimalHost::default();
        let method = dotnet_types::members::MethodDescription::new(
            dotnet_types::TypeDescription::NULL,
            dotnet_types::generics::GenericLookup::default(),
            MethodMemberIndex::Method(0),
        );
        let result = host.start_native(
            method,
            NativeDispatchMode::Call,
            &dotnet_types::generics::GenericLookup::default(),
            None,
            None,
            unused_native_entry,
        );
        assert!(matches!(result, dotnet_vm_data::StepResult::Error(_)));
        assert_eq!(host.fallback_calls, 0);
    }

    #[test]
    fn condition_replies_require_matching_effect_and_generation() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                fx.wait_finalizers().await?;
                fx.wait_finalizers().await
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Finalizers(1)))
            ));

            assert!(control.reply_finalizers(2).is_err());
            assert!(control.reply_monitor(1, true).is_err());
            control.reply_finalizers(1).unwrap();
            assert!(control.reply_finalizers(1).is_err());
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Finalizers(2)))
            ));

            assert!(control.reply_finalizers(1).is_err());
            control.reply_finalizers(2).unwrap();
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
        });
    }

    #[test]
    fn monitor_requests_transfer_payload_and_preserve_reply_identity() {
        arena().mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut future = Box::pin(async move {
                assert!(fx.monitor_enter(RootedValue(RootedValueInner::Null), Some(deadline)).await?);
                assert!(!fx.monitor_wait(RootedValue(RootedValueInner::Null), Some(deadline)).await?);
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Monitor(1, RootedValue(RootedValueInner::Null), Some(d), MonitorOperation::Enter))) if d == deadline));
            assert!(control.reply_event(1, Some(0)).is_err());
            assert!(control.reply_monitor(2, true).is_err());
            control.reply_monitor(1, true).unwrap();
            assert!(control.reply_monitor(1, true).is_err());
            assert!(matches!(poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Monitor(2, RootedValue(RootedValueInner::Null), Some(d), MonitorOperation::Wait))) if d == deadline));
            assert!(control.reply_monitor(1, false).is_err());
            control.reply_monitor(2, false).unwrap();
            assert!(matches!(poll_native(&control, future.as_mut(), &mut region), Ok(NativePoll::Ready(Ok(())))));
        });
    }

    #[test]
    fn event_replies_require_matching_effect_and_generation() {
        arena().mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                assert!(fx.event_wait(3, None).await?);
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Event(
                    1,
                    NativeWaitTarget::Any(ids),
                    None
                ))) if ids == [3]
            ));

            assert!(control.reply_monitor(1, true).is_err());
            assert!(control.reply_event(2, Some(0)).is_err());
            control.reply_event(1, Some(0)).unwrap();
            assert!(control.reply_event(1, Some(0)).is_err());
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
        });
    }

    #[test]
    fn sleep_replies_require_matching_effect_and_generation() {
        arena().mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                fx.sleep_until(None).await?;
                fx.sleep_until(None).await
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Sleep(1, None)))
            ));

            assert!(control.reply_sleep(2).is_err());
            assert!(control.reply_finalizers(1).is_err());
            control.reply_sleep(1).unwrap();
            assert!(control.reply_sleep(1).is_err());
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Sleep(2, None)))
            ));

            assert!(control.reply_sleep(1).is_err());
            control.reply_sleep(2).unwrap();
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
        });
    }

    #[test]
    fn initializer_replies_require_matching_effect_and_generation() {
        struct Wait(Rc<Cell<bool>>);
        impl Drop for Wait {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        impl NativeInitWait for Wait {
            fn ready(&self) -> bool {
                false
            }
            fn subscribe(
                &self,
                _: dotnet_utils::sync::Arc<dyn Fn() + Send + Sync>,
            ) -> Box<dyn NativeInitRegistration> {
                Box::new(())
            }
        }
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let dropped = Rc::new(Cell::new(false));
            let witness = dropped.clone();
            let mut future =
                Box::pin(async move { fx.wait_initializer(Box::new(Wait(witness))).await });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            let Ok(NativePoll::Pending(NativeRequest::Initializer(1, wait))) =
                poll_native(&control, future.as_mut(), &mut region)
            else {
                panic!("missing initializer request")
            };
            assert!(control.reply_finalizers(1).is_err());
            assert!(control.reply_initializer(2).is_err());
            assert!(!dropped.get());
            drop(wait);
            assert!(dropped.get());
            control.reply_initializer(1).unwrap();
            assert!(control.reply_initializer(1).is_err());
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
        });
    }

    #[test]
    fn nested_entry_rejected() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let nested = control.clone();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                let mut vm = fx.vm().await?;
                vm.with(|_| assert!(nested.enter(|_| ()).is_err()))?;
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
        });
    }

    #[test]
    fn panic_resets_entry_and_installation() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                let mut vm = fx.vm().await?;
                vm.with(|_| panic!("poll panic"))?;
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| poll_native(
                    &control,
                    future.as_mut(),
                    &mut region
                )))
                .is_err()
            );
            assert!(control.adapter.get().is_null());
            assert!(matches!(*control.state.borrow(), ControlState::Disabled));
            assert!(!control.entered.get());
            assert_eq!(control.accesses.get(), 0);
            assert!(control.enter(|_| ()).is_err());
        });
    }

    #[test]
    fn grant_budget_yields_before_grant_33() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let count = Rc::new(Cell::new(0));
            let c = count.clone();
            let mut future = Box::pin(async move {
                for _ in 0..33 {
                    let _vm = fx.vm().await?;
                    c.set(c.get() + 1);
                }
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Yield))
            ));
            assert_eq!(count.get(), 32);

            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
            assert_eq!(count.get(), 33);
        });
    }

    #[test]
    fn continuation_polls_share_one_turn_grant_budget() {
        arena().mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let count = Rc::new(Cell::new(0));
            let c = count.clone();
            let mut future = Box::pin(async move {
                for _ in 0..33 {
                    drop(fx.vm().await?);
                    c.set(c.get() + 1);
                    fx.call(test_call()).await?;
                }
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            let mut poll = poll_native(&control, future.as_mut(), &mut region);
            for generation in 1..=32 {
                assert_eq!(count.get(), generation as usize);
                assert!(matches!(poll, Ok(NativePoll::Pending(NativeRequest::Call(g, _, false))) if g == generation));
                control.reply_call(generation, NativeValue::Void).unwrap();
                poll = poll_native_continuation(&control, future.as_mut(), &mut region);
            }
            assert_eq!(count.get(), 32);
            assert!(matches!(poll, Ok(NativePoll::Pending(NativeRequest::Yield))));
            assert!(matches!(poll_native(&control, future.as_mut(), &mut region), Ok(NativePoll::Pending(NativeRequest::Call(34, _, false)))));
            assert_eq!(count.get(), 33);
            control.reply_call(34, NativeValue::Void).unwrap();
            assert!(matches!(poll_native_continuation(&control, future.as_mut(), &mut region), Ok(NativePoll::Ready(Ok(())))));
        });
    }

    #[test]
    fn stop_and_explicit_yield_return_to_executor() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let granted = Rc::new(Cell::new(false));
            let body_granted = granted.clone();
            let mut future = Box::pin(async move {
                drop(fx.vm().await?);
                body_granted.set(true);
                fx.yield_now().await?;
                Ok(())
            });
            let mut backend = mock();
            backend.stop = true;
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Yield))
            ));

            assert!(!granted.get());
            // A stop can still be pending when the executor next polls the body.
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Yield))
            ));

            assert!(!granted.get());
            backend.stop = false;
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Yield))
            ));

            assert!(granted.get());
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
        });
    }

    #[test]
    fn pending_without_effect_is_rejected() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let _fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(std::future::pending::<NativeResult>());
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(poll_native(&control, future.as_mut(), &mut region).is_err());
            assert!(matches!(*control.state.borrow(), ControlState::Disabled));
        });
    }

    #[test]
    fn ready_with_registered_effect_is_rejected() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                let mut request = Box::pin(fx.yield_now());
                std::future::poll_fn(|cx| {
                    assert!(request.as_mut().poll(cx).is_pending());
                    Poll::Ready(Ok(()))
                })
                .await
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(poll_native(&control, future.as_mut(), &mut region).is_err());
            assert!(matches!(*control.state.borrow(), ControlState::Disabled));
        });
    }

    #[test]
    fn forgotten_access_is_rejected() {
        let arena = arena();
        arena.mutate(|mc, roots| {
            let control = NativeControl::new();
            let mut fx = control.effects(invocation()).unwrap();
            let mut future = Box::pin(async move {
                std::mem::forget(fx.vm().await?);
                Ok(())
            });
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(poll_native(&control, future.as_mut(), &mut region).is_err());
        });
    }

    #[test]
    fn substring_operands_and_root_survive_collection() {
        let mut arena = arena();
        let control = NativeControl::new();
        let mut fx = control.effects(invocation()).unwrap();
        let mut future = Box::pin(async move {
            let source = {
                let mut vm = fx.vm().await?;
                vm.discard_scalars(2)?;
                vm.pop_string()?
            };
            let mut output = Vec::new();
            {
                let mut vm = fx.vm().await?;
                vm.string(&source).copy_chunk(1, 65538, &mut output)?;
            }
            assert_eq!(output.len(), 65536);
            fx.yield_now().await?;
            let mut vm = fx.vm().await?;
            vm.string(&source).copy_chunk(1, 65538, &mut output)?;
            vm.push_new_string(output)?;
            Ok(())
        });
        arena.mutate(|mc, roots| {
            let source = Gc::new(
                mc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::new(vec![0x61; 65540])),
                    ArenaId::new(1),
                )),
            );
            let mut backend = mock();
            backend.operands = vec![
                StackValue::ObjectRef(ObjectRef(Some(source))),
                StackValue::Int32(1),
                StackValue::Int32(65538),
            ];
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Pending(NativeRequest::Yield))
            ));
            assert!(backend.operands.is_empty());
        });

        arena.finish_cycle();
        arena.mutate(|mc, roots| {
            let mut backend = mock();
            let mut region = NativeRegion::new(mc, *roots, &mut backend);
            assert!(matches!(
                poll_native(&control, future.as_mut(), &mut region),
                Ok(NativePoll::Ready(Ok(())))
            ));
            assert_eq!(backend.output, vec![vec![0x61; 65538]]);
        });
    }

    #[cfg(feature = "multithreading")]
    #[test]
    fn raw_gc_trace_bypasses_foreign_object_recording() {
        use dotnet_utils::{
            gc::{
                register_arena, set_currently_tracing, take_found_cross_arena_refs,
                unregister_arena,
            },
            sync::{Arc, AtomicBool},
        };
        use gc_arena::{GcWeak, collect::Trace};
        struct Counter(usize);
        impl<'gc> Trace<'gc> for Counter {
            fn trace_gc(&mut self, _: Gc<'gc, ()>) {
                self.0 += 1;
            }
            fn trace_gc_weak(&mut self, _: GcWeak<'gc, ()>) {}
        }
        let owner = ArenaId::new(789445);
        register_arena(owner, Arc::new(AtomicBool::new(true)));
        let arena = Arena::<Rootable![()]>::new(|_| ());
        arena.mutate(|mc, _| {
            let object = Gc::new(
                mc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("trace")),
                    owner,
                )),
            );
            let cell = RootCell {
                value: RootCellValue::Value(StackValue::ObjectRef(ObjectRef(Some(object)))),
            };
            let mut counter = Counter(0);
            // INVARIANT: F1.StwParked — This single-threaded tracing probe owns the object and
            // registration exclusively throughout both trace calls.
            set_currently_tracing(Some(ArenaId::new(789446)));
            object.trace(&mut counter);
            assert_eq!(counter.0, 1);
            assert!(take_found_cross_arena_refs().is_empty());
            cell.trace(&mut counter);
            assert_eq!(counter.0, 1);
            assert_eq!(take_found_cross_arena_refs().len(), 1);
            set_currently_tracing(None);
        });
        unregister_arena(owner);
    }

    #[derive(Collect)]
    #[collect(no_drop)]
    struct TestRoots<'gc> {
        roots: DynamicRootSet<'gc>,
        weak: GcWeak<'gc, ThreadSafeLock<ObjectInner<'gc>>>,
    }
    #[test]
    fn rooted_frame_home_descriptor_preserves_aliases_and_rejects_retired_home() {
        struct HomeBackend<'gc> {
            mock: Mock<'gc>,
            serial: FrameHomeSerial,
            block: Option<(NonNull<u8>, usize)>,
        }
        impl<'gc> NativeBackend<'gc> for HomeBackend<'gc> {
            fn stop_requested(&self) -> bool {
                false
            }
            fn active_scope_depth(&self) -> usize {
                0
            }
            fn operands(&mut self) -> &mut Vec<StackValue<'gc>> {
                &mut self.mock.operands
            }
            fn push_new_string(&mut self, _: Vec<u16>) -> Result<(), VmError> {
                unreachable!()
            }
            fn frame_home_block(&self, serial: FrameHomeSerial) -> Option<(NonNull<u8>, usize)> {
                (serial == self.serial).then_some(self.block).flatten()
            }
        }
        let arena = Arena::<Rootable![()]>::new(|_| ());
        arena.mutate(|mc, _| {
            let mut bytes = [0u8; 8];
            let serial = FrameHomeSerial::new(7);
            let base = NonNull::from(&mut bytes[0]);
            let address = NonNull::from(&mut bytes[2]);
            let pointer = ManagedPtr::new_frame_home(
                address,
                dotnet_types::TypeDescription::NULL,
                serial,
                ByteOffset::new(2),
                false,
            );
            let roots = DynamicRootSet::new(mc);
            let type_desc = std::sync::Arc::new(dotnet_types::TypeDescription::NULL);
            let typed = RootedValue::stash(
                mc,
                roots,
                StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
                    pointer.clone().into(),
                    type_desc.clone(),
                ))),
            )
            .unwrap();
            let value =
                RootedValue::stash(mc, roots, StackValue::ManagedPtr(pointer.into())).unwrap();
            let mut backend = HomeBackend {
                mock: mock(),
                serial,
                block: Some((base, bytes.len())),
            };
            let first = value.fetch(roots, &backend).unwrap();
            let second = value.clone().fetch(roots, &backend).unwrap();
            let (StackValue::ManagedPtr(first), StackValue::ManagedPtr(second)) = (first, second)
            else {
                panic!("expected byrefs")
            };
            assert_eq!(first.origin(), &PointerOrigin::FrameHome(serial));
            assert_eq!(first.byte_offset().unwrap(), ByteOffset::new(2));
            assert_eq!(first.observe_address(), second.observe_address());
            backend.block = Some((base, 1));
            // Fetching forms an address; the later access must validate the range.
            assert!(value.fetch(roots, &backend).is_ok());
            backend.block = Some((base, bytes.len()));
            let negative = first.clone().into_inner().checked_offset(-3).unwrap();
            let negative_root =
                RootedValue::stash(mc, roots, StackValue::ManagedPtr(negative.into())).unwrap();
            let StackValue::ManagedPtr(negative) = negative_root.fetch(roots, &backend).unwrap()
            else {
                panic!("expected byref")
            };
            assert_eq!(negative.pointer_offset(), PointerOffset::Managed(-1));
            assert!(negative.byte_offset().is_err());
            assert_eq!(
                negative.observe_address(),
                NonNull::new(base.as_ptr().wrapping_sub(1))
            );
            let StackValue::TypedRef(slot) = typed.fetch(roots, &backend).unwrap() else {
                panic!("expected typed reference")
            };
            assert!(std::sync::Arc::ptr_eq(slot.type_desc(), &type_desc));
            assert_eq!(slot.value().origin(), &PointerOrigin::FrameHome(serial));
            assert_eq!(slot.value().byte_offset().unwrap(), ByteOffset::new(2));
            assert!(typed.fetch(DynamicRootSet::new(mc), &backend).is_err());
            backend.block = None;
            assert!(typed.fetch(roots, &backend).is_err());
            assert!(value.fetch(roots, &backend).is_err());
            assert!(negative_root.fetch(roots, &backend).is_err());
            let static_pointer = ManagedPtr::new_static(
                Some(address),
                dotnet_types::TypeDescription::NULL,
                dotnet_types::TypeDescription::NULL,
                Default::default(),
                false,
                ByteOffset::new(2),
            );
            let static_root =
                RootedValue::stash(mc, roots, StackValue::ManagedPtr(static_pointer.into()))
                    .unwrap();
            let StackValue::ManagedPtr(fetched) = static_root.fetch(roots, &backend).unwrap()
            else {
                panic!("expected static pointer")
            };
            assert!(matches!(fetched.origin(), PointerOrigin::Static(_)));
            assert_eq!(fetched.byte_offset().unwrap(), ByteOffset::new(2));
            assert!(fetched.observe_address().is_none());
            let unmanaged = ManagedPtr::new(
                Some(address),
                dotnet_types::TypeDescription::NULL,
                None,
                false,
                None,
            );
            let unmanaged_root =
                RootedValue::stash(mc, roots, StackValue::ManagedPtr(unmanaged.into())).unwrap();
            let StackValue::ManagedPtr(fetched) = unmanaged_root.fetch(roots, &backend).unwrap()
            else {
                panic!("expected unmanaged pointer")
            };
            assert_eq!(fetched.observe_address(), Some(address));
            assert_eq!(
                fetched.byte_offset().unwrap().as_usize(),
                address.as_ptr().addr()
            );
            let layout = dotnet_value::layout::FieldLayoutManager {
                fields: Default::default(),
                total_size: 0,
                alignment: 1,
                gc_desc: Default::default(),
                has_ref_fields: false,
            };
            let transient = dotnet_value::object::Object::new(
                dotnet_types::TypeDescription::NULL,
                Default::default(),
                dotnet_value::storage::FieldStorage::new(std::sync::Arc::new(layout), Vec::new()),
            );
            let transient = ManagedPtr::new_transient(
                Some(address),
                dotnet_types::TypeDescription::NULL,
                transient,
                ByteOffset::new(0),
            );
            assert!(
                RootedValue::stash(
                    mc,
                    roots,
                    StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
                        transient.clone().into(),
                        type_desc,
                    )))
                )
                .is_err()
            );
            assert!(
                RootedValue::stash(mc, roots, StackValue::ManagedPtr(transient.into())).is_err()
            );
        });
    }

    #[test]
    fn rooted_unmanaged_pointer_preserves_provenance() {
        use dotnet_value::pointer::UnmanagedPtr;
        let arena = Arena::<Rootable![()]>::new(|_| ());
        arena.mutate(|mc, _| {
            let mut byte = 41u8;
            let address = NonNull::from(&mut byte);
            let roots = DynamicRootSet::new(mc);
            let value =
                RootedValue::stash(mc, roots, StackValue::UnmanagedPtr(UnmanagedPtr(address)))
                    .unwrap();
            let StackValue::UnmanagedPtr(fetched) = value.fetch(roots, &mock()).unwrap() else {
                panic!("expected unmanaged pointer")
            };
            // SAFETY: F10.RawMemoryAccessValid — byte is live, exclusively borrowed and in range.
            unsafe {
                *fetched.0.as_ptr() += 1;
            }
            assert_eq!(byte, 42);
            assert!(value.fetch(DynamicRootSet::new(mc), &mock()).is_err());
        });
    }

    #[test]
    fn rooted_nested_pointer_value_keeps_owner_alive() {
        use dotnet_value::layout::{
            FieldKey, FieldLayout, FieldLayoutManager, GcDesc, LayoutManager, Scalar,
        };
        use dotnet_value::{object::Object, storage::FieldStorage};
        use std::sync::Arc;

        let mut saved = None;
        let mut arena = Arena::<Rootable![TestRoots<'_>]>::new(|mc| {
            let roots = DynamicRootSet::new(mc);
            let owner = Gc::new(
                mc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("owner")),
                    ArenaId::new(1),
                )),
            );
            let address =
                ObjectRef(Some(owner)).with_data(|data| NonNull::new(data.as_ptr().cast_mut()));
            let pointer = ManagedPtr::new(
                address,
                dotnet_types::TypeDescription::NULL,
                Some(ObjectRef(Some(owner))),
                false,
                Some(ByteOffset::new(0)),
            );
            let key = |name: &str| FieldKey {
                owner: dotnet_types::TypeDescription::NULL,
                name: name.into(),
            };
            let inner = FieldLayoutManager {
                fields: [(
                    key("pointer"),
                    FieldLayout {
                        position: ByteOffset::new(0),
                        layout: Arc::new(LayoutManager::Scalar(Scalar::ManagedPtr)),
                    },
                )]
                .into_iter()
                .collect(),
                total_size: ManagedPtr::SIZE,
                alignment: 8,
                gc_desc: GcDesc::default(),
                has_ref_fields: true,
            };
            let layout = Arc::new(FieldLayoutManager {
                fields: [(
                    key("inner"),
                    FieldLayout {
                        position: ByteOffset::new(8),
                        layout: Arc::new(LayoutManager::Field(inner)),
                    },
                )]
                .into_iter()
                .collect(),
                total_size: 8 + ManagedPtr::SIZE,
                alignment: 8,
                gc_desc: GcDesc::default(),
                has_ref_fields: true,
            });
            let mut bytes = vec![0; 8 + ManagedPtr::SIZE];
            pointer.write(&mut bytes[8..]);
            let value = StackValue::ValueType(Box::new(Object::new(
                dotnet_types::TypeDescription::NULL,
                Default::default(),
                FieldStorage::new(layout, bytes),
            )));
            saved = Some(RootedValue::stash(mc, roots, value).unwrap());
            TestRoots {
                roots,
                weak: Gc::downgrade(owner),
            }
        });
        let value = saved.take().unwrap();
        arena.finish_cycle();
        arena.mutate(|mc, roots| {
            assert!(roots.weak.upgrade(mc).is_some());
            assert!(matches!(
                value.fetch(roots.roots, &mock()).unwrap(),
                StackValue::ValueType(_)
            ));
        });
        drop(value);
        arena.finish_cycle();
        arena.mutate(|mc, roots| assert!(roots.weak.upgrade(mc).is_none()));
    }

    #[test]
    fn rooted_heap_pointer_descriptor_keeps_owner_alive() {
        let mut saved = None;
        let mut arena = Arena::<Rootable![TestRoots<'_>]>::new(|mc| {
            let roots = DynamicRootSet::new(mc);
            let obj = Gc::new(
                mc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("owner")),
                    ArenaId::new(1),
                )),
            );
            let pointer = ManagedPtr::new(
                None,
                dotnet_types::TypeDescription::NULL,
                Some(ObjectRef(Some(obj))),
                false,
                Some(ByteOffset::new(0)),
            );
            saved = Some(
                RootedValue::stash(mc, roots, StackValue::ManagedPtr(pointer.into())).unwrap(),
            );
            TestRoots {
                roots,
                weak: Gc::downgrade(obj),
            }
        });
        let value = saved.take().unwrap();
        arena.finish_cycle();
        arena.mutate(|mc, roots| {
            assert!(roots.weak.upgrade(mc).is_some());
            let StackValue::ManagedPtr(pointer) = value.fetch(roots.roots, &mock()).unwrap() else {
                panic!("expected byref")
            };
            assert!(matches!(
                pointer.origin(),
                PointerOrigin::Heap(ObjectRef(Some(_)))
            ));
            assert_eq!(pointer.byte_offset().unwrap(), ByteOffset::new(0));
            assert!(value.fetch(DynamicRootSet::new(mc), &mock()).is_err());
        });
        drop(value);
        arena.finish_cycle();
        arena.mutate(|mc, roots| assert!(roots.weak.upgrade(mc).is_none()));
    }

    #[test]
    fn rooted_typed_reference_descriptor_keeps_owner_alive() {
        let mut saved = None;
        let mut arena = Arena::<Rootable![TestRoots<'_>]>::new(|mc| {
            let roots = DynamicRootSet::new(mc);
            let obj = Gc::new(
                mc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("owner")),
                    ArenaId::new(1),
                )),
            );
            let pointer = ManagedPtr::new(
                None,
                dotnet_types::TypeDescription::NULL,
                Some(ObjectRef(Some(obj))),
                false,
                Some(ByteOffset::new(0)),
            );
            saved = Some(
                RootedValue::stash(
                    mc,
                    roots,
                    StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
                        pointer.into(),
                        std::sync::Arc::new(dotnet_types::TypeDescription::NULL),
                    ))),
                )
                .unwrap(),
            );
            TestRoots {
                roots,
                weak: Gc::downgrade(obj),
            }
        });
        let value = saved.take().unwrap();
        arena.finish_cycle();
        arena.mutate(|mc, roots| {
            assert!(roots.weak.upgrade(mc).is_some());
            let StackValue::TypedRef(slot) = value.fetch(roots.roots, &mock()).unwrap() else {
                panic!("expected typed reference")
            };
            assert!(matches!(
                slot.value().origin(),
                PointerOrigin::Heap(ObjectRef(Some(_)))
            ));
            assert_eq!(slot.value().byte_offset().unwrap(), ByteOffset::new(0));
            assert_eq!(**slot.type_desc(), dotnet_types::TypeDescription::NULL);
            assert!(value.fetch(DynamicRootSet::new(mc), &mock()).is_err());
        });
        drop(value);
        arena.finish_cycle();
        arena.mutate(|mc, roots| assert!(roots.weak.upgrade(mc).is_none()));
    }

    #[test]
    fn rooted_clone_retains_then_releases_and_mismatch_is_error() {
        let mut saved = None;
        let mut arena = Arena::<Rootable![TestRoots<'_>]>::new(|mc| {
            let roots = DynamicRootSet::new(mc);
            let obj = Gc::new(
                mc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("rooted")),
                    ArenaId::new(1),
                )),
            );
            saved = Some(
                RootedValue::stash(mc, roots, StackValue::ObjectRef(ObjectRef(Some(obj)))).unwrap(),
            );
            TestRoots {
                roots,
                weak: Gc::downgrade(obj),
            }
        });
        let original = saved.take().unwrap();
        let clone = original.clone();
        drop(original);
        arena.finish_cycle();
        arena.mutate(|mc, root| {
            assert!(root.weak.upgrade(mc).is_some());
            let backend = mock();
            assert!(matches!(
                clone.fetch(root.roots, &backend),
                Ok(StackValue::ObjectRef(ObjectRef(Some(_))))
            ));
            assert!(clone.fetch(DynamicRootSet::new(mc), &backend).is_err());
        });
        drop(clone);
        arena.finish_cycle();
        arena.mutate(|mc, root| assert!(root.weak.upgrade(mc).is_none()));
    }
}
