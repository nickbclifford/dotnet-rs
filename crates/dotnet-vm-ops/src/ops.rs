//! Core VES operation traits.
//!
//! This module defines the primitive trait hierarchy used by instruction handlers
//! and intrinsics. They use shared runtime types without depending on the VM implementation.

use dotnet_assemblies::AssemblyLoader;
use dotnet_tracer::Tracer;
use dotnet_types::{
    TypeDescription,
    error::{CompareExchangeError, MemoryAccessError, TypeResolutionError, VmError},
    members::MethodDescription,
};
use dotnet_utils::{
    ArenaId, ArgumentIndex, BorrowScopeOps, ByteOffset, LocalIndex, StackSlotIndex,
    atomic::AccessKind,
};
use dotnet_value::{
    CLRString, StackValue,
    layout::{ArrayLayoutManager, LayoutManager},
    object::{CTSValue, HeapStorage, Object, ObjectRef, ValueType, Vector},
    pointer::{ManagedPtr, PointerOrigin, RetainedPtr},
};
use dotnet_vm_data::{MethodState, StepResult, stack::EvaluationStack};
use std::sync::Arc;

pub use dotnet_assemblies::support_contract::SupportSlotOps;

pub trait EvalStackOps<'gc> {
    /// Pushes `value` onto the evaluation stack.
    fn push(&mut self, value: StackValue<'gc>);

    /// Removes and returns the top stack value.
    ///
    /// # Panics
    ///
    /// Panics if the evaluation stack is empty. Use this only in handlers that
    /// have already validated stack depth.
    fn pop(&mut self) -> StackValue<'gc>;

    /// Removes and returns the top stack value.
    ///
    /// Returns `Err(VmError)` if the evaluation stack is empty. Prefer this in
    /// handlers where underflow should be reported as bytecode/runtime error
    /// instead of panicking.
    fn pop_safe(&mut self) -> Result<StackValue<'gc>, VmError>;

    /// Removes and discards `count` values from the top of the evaluation stack.
    ///
    /// # Panics
    ///
    /// Panics if fewer than `count` values are available. Values are removed one
    /// at a time, so values already removed before an underflow are not restored.
    fn drop_top(&mut self, count: usize) {
        for _ in 0..count {
            self.pop();
        }
    }

    /// Removes `count` values from the stack and returns them in stack order.
    ///
    /// Implementations must call `pop()` per element rather than bulk-draining to
    /// propagate `on_pop_safe` frame-height accounting and `trace_pop` tracer events.
    ///
    /// # Panics
    ///
    /// Panics if fewer than `count` values are available. Values are removed one
    /// at a time, so values already removed before an underflow are not restored.
    #[must_use = "use drop_top to discard; pop_multiple is for consuming sites"]
    fn pop_multiple(&mut self, count: usize) -> Vec<StackValue<'gc>>;

    /// Returns the top value if present, or `None` if the stack is empty.
    fn peek(&self) -> Option<StackValue<'gc>>;

    /// Returns the top stack value without removing it.
    ///
    /// # Panics
    ///
    /// Panics if the evaluation stack is empty. Use [`Self::peek`] for a
    /// non-panicking alternative.
    fn peek_stack(&self) -> StackValue<'gc>;

    /// Returns the value at `offset` from the top (`0` is the current top).
    ///
    /// # Panics
    ///
    /// Panics if the stack is empty or `offset` is out of bounds.
    fn peek_stack_at(&self, offset: usize) -> StackValue<'gc>;

    /// Returns the current stack height as a slot index.
    fn top_of_stack(&self) -> StackSlotIndex;
}

// A standalone stack has no frame window or tracer. The live VM supplies its own implementation.
impl<'gc> EvalStackOps<'gc> for EvaluationStack<'gc> {
    fn push(&mut self, value: StackValue<'gc>) {
        EvaluationStack::push(self, value);
    }

    fn pop(&mut self) -> StackValue<'gc> {
        EvaluationStack::pop(self)
    }

    fn pop_safe(&mut self) -> Result<StackValue<'gc>, VmError> {
        EvaluationStack::pop_safe(self)
    }

    fn pop_multiple(&mut self, count: usize) -> Vec<StackValue<'gc>> {
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.pop());
        }
        values.reverse();
        values
    }

    fn peek(&self) -> Option<StackValue<'gc>> {
        self.stack.last().cloned()
    }

    fn peek_stack(&self) -> StackValue<'gc> {
        EvaluationStack::peek_stack(self)
    }

    fn peek_stack_at(&self, offset: usize) -> StackValue<'gc> {
        EvaluationStack::peek_stack_at(self, offset)
    }

    fn top_of_stack(&self) -> StackSlotIndex {
        EvaluationStack::top_of_stack(self)
    }
}

/// Access to the reusable, VM-owned argument vector used while preparing calls.
///
/// A call site takes the buffer only while it is moving its arguments back to the evaluation
/// stack, then returns the now-empty vector so subsequent calls retain its allocation.
pub trait CallArgumentBufferOps<'gc> {
    fn pop_call_args_into_buffer(&mut self, count: usize);
    fn call_args_buffer_mut(&mut self) -> &mut Vec<StackValue<'gc>>;
}

pub trait TypedStackOps<'gc>: EvalStackOps<'gc> {
    fn push_i32(&mut self, value: i32) {
        self.push(StackValue::Int32(value));
    }
    fn push_i64(&mut self, value: i64) {
        self.push(StackValue::Int64(value));
    }
    fn push_f64(&mut self, value: f64) {
        self.push(StackValue::NativeFloat(value));
    }
    fn push_obj(&mut self, value: ObjectRef<'gc>) {
        self.push(StackValue::ObjectRef(value));
    }
    fn push_ptr(
        &mut self,
        ptr: *mut u8,
        t: TypeDescription,
        is_pinned: bool,
        owner: Option<ObjectRef<'gc>>,
        offset: Option<ByteOffset>,
    ) {
        self.push(StackValue::managed_ptr_with_owner(
            ptr, t, owner, is_pinned, offset,
        ));
    }
    fn push_isize(&mut self, value: isize) {
        self.push(StackValue::NativeInt(value));
    }
    fn push_value_type(&mut self, value: Object<'gc>) {
        self.push(StackValue::ValueType(Box::new(value)));
    }
    fn push_managed_ptr(&mut self, value: ManagedPtr<'gc>) {
        self.push(StackValue::ManagedPtr(value.into()));
    }

    #[must_use]
    fn pop_i32(&mut self) -> i32 {
        self.pop().as_i32()
    }
    #[must_use]
    fn pop_i64(&mut self) -> i64 {
        self.pop().as_i64()
    }
    #[must_use]
    fn pop_f64(&mut self) -> f64 {
        self.pop().as_f64()
    }
    #[must_use]
    fn pop_isize(&mut self) -> isize {
        self.pop().as_isize()
    }
    #[must_use]
    fn pop_obj(&mut self) -> ObjectRef<'gc> {
        self.pop().as_object_ref()
    }
    /// Pops a pointer-like value and retains its owner in the result.
    ///
    /// # Panics
    /// Panics on stack underflow, a non-pointer operand, or an unavailable
    /// cross-arena owner.
    #[must_use]
    fn pop_retained_ptr(&mut self) -> RetainedPtr<'gc> {
        RetainedPtr::try_from_stack_value(self.pop()).expect("expected pointer on stack")
    }
    /// Observes a popped pointer's address without exposing provenance or retaining an owner.
    /// The address does not authorize access.
    ///
    /// # Panics
    /// Panics on stack underflow or a non-pointer operand.
    #[must_use]
    fn pop_address(&mut self) -> usize {
        self.pop().as_ptr().addr()
    }
    #[must_use]
    fn pop_value_type(&mut self) -> Object<'gc> {
        self.pop().as_value_type()
    }
    #[must_use]
    fn pop_managed_ptr(&mut self) -> ManagedPtr<'gc> {
        self.pop().as_managed_ptr()
    }
    /// Pops a `ref T` argument as the location it addresses. IL may pass an unmanaged pointer or a
    /// native int where a byref parameter is declared (C#'s `ref *p`), and the location is then
    /// that unmanaged address.
    fn pop_byref_location(&mut self) -> Result<(PointerOrigin<'gc>, ByteOffset), VmError> {
        match self.pop() {
            StackValue::ManagedPtr(pointer) => {
                Ok((pointer.origin().clone(), pointer.byte_offset()?))
            }
            StackValue::UnmanagedPtr(pointer) => Ok((
                PointerOrigin::Unmanaged,
                ByteOffset::new(pointer.0.as_ptr().expose_provenance()),
            )),
            StackValue::NativeInt(address) => {
                Ok((PointerOrigin::Unmanaged, ByteOffset::new(address as usize)))
            }
            other => Err(dotnet_types::error::ExecutionError::TypeMismatch {
                expected: "byref",
                actual: dotnet_value::stack_value::stack_value_kind(&other).into(),
            }
            .into()),
        }
    }
}

impl<'gc, T: EvalStackOps<'gc> + ?Sized> TypedStackOps<'gc> for T {}

/// Stack operations that allocate strings or use the VM's canonical string table.
pub trait StringStackOps<'gc>: TypedStackOps<'gc> {
    fn push_string(&mut self, value: CLRString);
    /// Push the canonical literal object for these UTF-16 code units.
    ///
    /// A multithreaded miss is homed by the canonical service: the call
    /// starts a wait and returns a non-`Continue` result with the instruction unchanged and
    /// nothing pushed, so the caller must return it untouched and the instruction retries.
    fn push_interned_string(&mut self, chars: &[u16]) -> StepResult;
    /// Push the canonical empty string. The service installs it before accepting requests,
    /// so this never suspends and is safe after operands were consumed.
    fn push_empty_string(&mut self);
    /// Intern an existing string object and push the canonical object.
    fn push_interned_string_object(&mut self, chars: &[u16], object: ObjectRef<'gc>);
    /// Return the canonical object for these code units, or null if none exists.
    fn find_interned_string(&self, chars: &[u16]) -> ObjectRef<'gc>;
}

pub trait LocalOps<'gc> {
    fn get_local(&self, index: LocalIndex) -> StackValue<'gc>;
    /// Fails when `value` cannot be stored in the local's home encoding (invalid IL).
    fn set_local(&mut self, index: LocalIndex, value: StackValue<'gc>) -> Result<(), VmError>;
}

pub trait ArgumentOps<'gc> {
    fn get_argument(&self, index: ArgumentIndex) -> StackValue<'gc>;
    /// Fails when `value` cannot be stored in the argument's home encoding (invalid IL).
    fn set_argument(&mut self, index: ArgumentIndex, value: StackValue<'gc>)
    -> Result<(), VmError>;
}

crate::trait_alias! {
    /// A combination trait for operations on local variables and arguments.
    pub trait VariableOps<'gc> = LocalOps<'gc> + ArgumentOps<'gc>;
}

pub trait ExceptionOps<'gc> {
    fn throw_by_name_with_message(&mut self, name: &str, message: &str) -> StepResult;
    fn throw_argument_out_of_range(&mut self, param_name: &str) -> StepResult;
    fn throw_argument_null(&mut self, param_name: Option<&str>) -> StepResult;
    /// Throws `name`, a subclass of `ArgumentException` or that class itself, with its `ParamName`
    /// set.
    fn throw_argument_exception(
        &mut self,
        name: &str,
        message: &str,
        param_name: Option<&str>,
    ) -> StepResult;
    fn throw_by_name_with_inner(
        &mut self,
        name: &str,
        message: &str,
        inner: ObjectRef<'gc>,
    ) -> StepResult;
    fn throw(&mut self, exception: ObjectRef<'gc>) -> StepResult;

    /// Re-throws the currently active exception.
    ///
    /// Preserves the original exception context and stack trace rather than
    /// resetting `_stackTraceString` as a fresh throw would.
    fn rethrow(&mut self) -> StepResult;

    /// Exits the current protected region and transfers control to `target_ip`.
    ///
    /// Used by the CIL `leave` instruction. This queues any intervening
    /// `finally`/`fault` handlers and forces the exception-unwind path even when
    /// no active exception object is being propagated.
    fn leave(&mut self, target_ip: usize) -> StepResult;

    /// Marks the end of a `finally` or `fault` handler.
    ///
    /// Resumes any pending unwind or continues control flow toward a `leave`
    /// target once cleanup work is complete.
    fn endfinally(&mut self) -> StepResult;

    /// Marks the end of a `filter` clause.
    ///
    /// A `result` of `1` selects the associated handler for execution.
    /// A `result` of `0` continues the handler search.
    fn endfilter(&mut self, result: i32) -> StepResult;
    fn ret(&mut self) -> StepResult;
}

pub trait RawMemoryOps<'gc>: BorrowScopeOps {
    /// Records that an address into the storage `origin` names is about to leave
    /// managed-pointer form, as an integer the guest can keep or as a pointer handed to
    /// native code. From then on every transfer on that storage takes the transfer lock,
    /// because a later access through the issued address holds no owner guard.
    ///
    /// Call it before forming the address. Unmanaged origins always take the lock and
    /// transient storage has no address to issue, so both are left alone.
    fn expose_origin(&self, origin: &PointerOrigin<'gc>) -> Result<(), MemoryAccessError>;

    /// Exposes the storage behind `value` when it is a managed pointer about to be
    /// stored or converted as an integer.
    fn expose_value(&self, value: &StackValue<'gc>) -> Result<(), MemoryAccessError> {
        match value {
            StackValue::ManagedPtr(pointer) => self.expose_origin(pointer.origin()),
            _ => Ok(()),
        }
    }

    /// Exposes the managed operands of `lhs - rhs` when the subtraction reads their
    /// addresses (see [`StackValue::pointer_difference_observes_address`]).
    fn expose_difference_operands(
        &self,
        lhs: &StackValue<'gc>,
        rhs: &StackValue<'gc>,
    ) -> Result<(), MemoryAccessError> {
        if lhs.pointer_difference_observes_address(rhs) {
            self.expose_value(lhs)?;
            self.expose_value(rhs)?;
        }
        Ok(())
    }

    /// Exposes `pointer`'s storage and returns its address as an integer, zero for null.
    /// A transient pointer has no address that can outlive its value.
    fn issue_address(&self, pointer: &ManagedPtr<'gc>) -> Result<usize, MemoryAccessError> {
        self.expose_origin(pointer.origin())?;
        let address = pointer
            .try_observe_address()
            .map_err(|_| MemoryAccessError::InvalidOrigin)?;
        Ok(address.map_or(0, |address| address.as_ptr().expose_provenance()))
    }

    /// Resolves and bounds-checks a retained operand's complete range before raw block access
    /// (see [`RetainedPtr::checked_range`]). The default resolver rejects static and frame-home
    /// ranges; the VM's implementation resolves them.
    fn retained_range(
        &self,
        pointer: &RetainedPtr<'gc>,
        size: usize,
    ) -> Result<*mut u8, MemoryAccessError> {
        pointer.checked_range(&dotnet_value::pointer::NoManagedPtrResolver, size)
    }

    /// Copy the next portion of a retained range in memmove order. Copies into traced
    /// slots validate and publish the destination references before returning.
    ///
    /// # Safety
    /// The addresses must come from `retained_range` for the corresponding operands and `total`.
    /// The source must be readable and initialized, the destination writable, and both
    /// accesses synchronized. Any reference encodings copied into traced slots must be
    /// valid, and unmanaged aliases must handle any destination owner barrier.
    /// `done` must count bytes already copied by this operation and `limit` must be positive.
    unsafe fn copy_retained_block(
        &self,
        source: (&RetainedPtr<'gc>, *const u8),
        destination: (&RetainedPtr<'gc>, *mut u8),
        total: usize,
        done: usize,
        limit: usize,
    ) -> Result<usize, MemoryAccessError>;

    fn as_borrow_scope(&self) -> &dyn BorrowScopeOps;

    /// # Safety
    ///
    /// Heap, Static, Transient, CrossArenaObjectRef and FrameHome origins check
    /// the full range and return `BoundsCheck` for invalid offsets. For Unmanaged,
    /// `offset` is an absolute live address valid for the complete access. The
    /// caller must ensure synchronization and valid initialized representations.
    /// The `layout` must match the expected type of `value`.
    unsafe fn write_unaligned_as(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        value: StackValue<'gc>,
        layout: &LayoutManager,
        kind: AccessKind,
    ) -> Result<(), MemoryAccessError>;

    /// A plain (non-`volatile.`) [`Self::write_unaligned_as`].
    ///
    /// # Safety
    ///
    /// Same as [`Self::write_unaligned_as`].
    #[inline]
    unsafe fn write_unaligned(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        value: StackValue<'gc>,
        layout: &LayoutManager,
    ) -> Result<(), MemoryAccessError> {
        // SAFETY: F10.RawMemoryAccessValid — this method's `# Safety` contract is `write_unaligned_as`'s.
        unsafe { self.write_unaligned_as(origin, offset, value, layout, AccessKind::Plain) }
    }

    /// # Safety
    ///
    /// Heap, Static, Transient, CrossArenaObjectRef and FrameHome origins check
    /// the full range and return `BoundsCheck` for invalid offsets. For Unmanaged,
    /// `offset` is an absolute live address valid for the complete access. The
    /// caller must ensure synchronization and valid initialized representations.
    /// The `layout` must match the expected type stored at the location.
    unsafe fn read_unaligned_as(
        &self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        layout: &LayoutManager,
        type_desc: Option<TypeDescription>,
        kind: AccessKind,
    ) -> Result<StackValue<'gc>, MemoryAccessError>;

    /// A plain (non-`volatile.`) [`Self::read_unaligned_as`].
    ///
    /// # Safety
    ///
    /// Same as [`Self::read_unaligned_as`].
    #[inline]
    unsafe fn read_unaligned(
        &self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        layout: &LayoutManager,
        type_desc: Option<TypeDescription>,
    ) -> Result<StackValue<'gc>, MemoryAccessError> {
        // SAFETY: F10.RawMemoryAccessValid — this method's `# Safety` contract is `read_unaligned_as`'s.
        unsafe { self.read_unaligned_as(origin, offset, layout, type_desc, AccessKind::Plain) }
    }

    /// Safely writes raw bytes to a memory location.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `offset` represents a valid memory location relative to `origin`.
    unsafe fn write_bytes_as(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        data: &[u8],
        kind: AccessKind,
    ) -> Result<(), MemoryAccessError>;

    /// A plain (non-`volatile.`) [`Self::write_bytes_as`].
    ///
    /// # Safety
    ///
    /// Same as [`Self::write_bytes_as`].
    #[inline]
    unsafe fn write_bytes(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        data: &[u8],
    ) -> Result<(), MemoryAccessError> {
        // SAFETY: F10.RawMemoryAccessValid — this method's `# Safety` contract is `write_bytes_as`'s.
        unsafe { self.write_bytes_as(origin, offset, data, AccessKind::Plain) }
    }

    /// Safely reads raw bytes from a memory location.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `offset` represents a valid memory location relative to `origin`.
    unsafe fn read_bytes_as(
        &self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        dest: &mut [u8],
        kind: AccessKind,
    ) -> Result<(), MemoryAccessError>;

    /// A plain (non-`volatile.`) [`Self::read_bytes_as`].
    ///
    /// # Safety
    ///
    /// Same as [`Self::read_bytes_as`].
    #[inline]
    unsafe fn read_bytes(
        &self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        dest: &mut [u8],
    ) -> Result<(), MemoryAccessError> {
        // SAFETY: F10.RawMemoryAccessValid — this method's `# Safety` contract is `read_bytes_as`'s.
        unsafe { self.read_bytes_as(origin, offset, dest, AccessKind::Plain) }
    }

    /// Atomically compares and exchanges a value in memory.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `offset` represents a valid memory location relative to `origin`.
    #[allow(clippy::too_many_arguments)]
    unsafe fn compare_exchange_atomic(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        expected: u64,
        new: u64,
        size: usize,
        success: dotnet_utils::sync::Ordering,
        failure: dotnet_utils::sync::Ordering,
    ) -> Result<u64, CompareExchangeError>;

    /// Atomically exchanges a value in memory.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `offset` represents a valid memory location relative to `origin`.
    unsafe fn exchange_atomic(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError>;

    /// Atomically adds a value to a memory location.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `offset` represents a valid memory location relative to `origin`.
    unsafe fn exchange_add_atomic(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError>;

    /// Atomically loads a value from memory.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `offset` represents a valid memory location relative to `origin`.
    unsafe fn load_atomic(
        &self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError>;

    /// Atomically stores a value to memory.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `offset` represents a valid memory location relative to `origin`.
    unsafe fn store_atomic(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<(), MemoryAccessError>;

    /// Performs an atomic operation on a pointer-valued object-reference slot.
    /// Compare-exchange returns the previous pointer on success or mismatch.
    ///
    /// # Safety
    /// `origin` and `offset` must identify a valid, initialized object slot;
    /// referenced objects must remain rooted for the duration of the operation.
    unsafe fn object_atomic(
        &mut self,
        origin: PointerOrigin<'gc>,
        offset: ByteOffset,
        op: dotnet_utils::atomic::PointerAtomicOp,
    ) -> Result<*mut u8, MemoryAccessError>;

    #[must_use]
    fn check_gc_safe_point(&self) -> bool;
}

pub trait ThreadOps {
    /// Logical execution owner for monitors, initializer claims and thread-static storage.
    /// This is not an allocation-arena identity: an ST finalizer has a distinct owner key.
    fn thread_id(&self) -> ArenaId;
    fn managed_thread_id(&self) -> i32;
}

pub trait SimdCapabilityOps {
    fn simd_vector128_is_hardware_accelerated(&self) -> bool;
    fn simd_vector256_is_hardware_accelerated(&self) -> bool;
}

pub trait VesBaseOps {
    fn tracer_enabled(&self) -> bool;
    fn tracer(&self) -> &Tracer;
    fn indent(&self) -> usize;
}

pub trait LoaderOps {
    fn loader(&self) -> &Arc<AssemblyLoader>;

    fn loader_arc(&self) -> Arc<AssemblyLoader> {
        Arc::clone(self.loader())
    }
}

pub trait MemoryOps<'gc> {
    fn no_active_borrows_token(&self) -> dotnet_utils::GcReadyToken<'_>;

    fn gc_with_token(
        &self,
        _token: &dotnet_utils::GcReadyToken<'_>,
    ) -> dotnet_utils::gc::GCHandle<'gc>;
    fn new_vector(
        &self,
        element: dotnet_types::generics::ConcreteType,
        size: usize,
    ) -> Result<Vector<'gc>, TypeResolutionError>;
    fn new_object(&self, td: TypeDescription) -> Result<Object<'gc>, TypeResolutionError>;
    fn new_object_with_lookup(
        &self,
        td: TypeDescription,
        _lookup: &dotnet_types::generics::GenericLookup,
    ) -> Result<Object<'gc>, TypeResolutionError> {
        self.new_object(td)
    }
    fn new_value_type(
        &self,
        t: &dotnet_types::generics::ConcreteType,
        data: StackValue<'gc>,
    ) -> Result<ValueType<'gc>, TypeResolutionError>;
    fn new_cts_value(
        &self,
        t: &dotnet_types::generics::ConcreteType,
        data: StackValue<'gc>,
    ) -> Result<CTSValue<'gc>, TypeResolutionError>;
    fn read_cts_value(
        &self,
        t: &dotnet_types::generics::ConcreteType,
        data: &[u8],
    ) -> Result<CTSValue<'gc>, TypeResolutionError>;
    fn box_value(
        &self,
        t: &dotnet_types::generics::ConcreteType,
        data: StackValue<'gc>,
    ) -> Result<ObjectRef<'gc>, TypeResolutionError>;
    #[must_use]
    fn clone_object(&self, obj: ObjectRef<'gc>) -> ObjectRef<'gc>;
    fn register_new_object(&self, instance: &ObjectRef<'gc>);

    fn alloc_obj_ref(
        &self,
        gc: dotnet_utils::gc::GCHandle<'gc>,
        obj: Object<'gc>,
    ) -> ObjectRef<'gc> {
        let o = ObjectRef::new(gc, HeapStorage::Obj(Box::new(obj)));
        self.register_new_object(&o);
        o
    }

    fn alloc_vec_ref(
        &self,
        gc: dotnet_utils::gc::GCHandle<'gc>,
        vec: Vector<'gc>,
    ) -> ObjectRef<'gc> {
        let o = ObjectRef::new(gc, HeapStorage::Vec(Box::new(vec)));
        self.register_new_object(&o);
        o
    }
}

pub trait ExceptionContext<'gc>:
    TypedStackOps<'gc>
    + ResolutionOps<'gc>
    + ReflectionOps<'gc>
    + LoaderOps
    + MemoryOps<'gc>
    + RawMemoryOps<'gc>
    + VesInternals<'gc>
    + VesBaseOps
{
}

pub trait PInvokeContext<'gc>:
    EvalStackOps<'gc>
    + RawMemoryOps<'gc>
    + ExceptionOps<'gc>
    + ResolutionOps<'gc>
    + LoaderOps
    + MemoryOps<'gc>
    + VesBaseOps
{
    fn pin_object(&mut self, object: ObjectRef<'gc>);
    fn unpin_object(&mut self, object: ObjectRef<'gc>);
}

pub trait ResolutionOps<'gc> {
    fn stack_value_type(
        &self,
        val: &StackValue<'gc>,
    ) -> Result<TypeDescription, TypeResolutionError>;
    fn make_concrete(
        &self,
        t: &dotnetdll::prelude::MethodType,
    ) -> Result<dotnet_types::generics::ConcreteType, TypeResolutionError>;
    fn is_a(
        &self,
        value: dotnet_types::generics::ConcreteType,
        ancestor: dotnet_types::generics::ConcreteType,
    ) -> Result<bool, TypeResolutionError>;
    fn instance_field_layout(
        &self,
        td: TypeDescription,
    ) -> Result<dotnet_value::layout::FieldLayoutManager, TypeResolutionError>;
}

pub trait ReflectionOps<'gc>: MemoryOps<'gc> {
    fn get_heap_description(
        &self,
        object: ObjectRef<'gc>,
    ) -> Result<TypeDescription, TypeResolutionError>;

    /// Replace the call with an operation that awaits the canonical method wrapper and pushes
    /// it as the result, when the shared wrapper is not yet published. `None` means the wrapper
    /// is ready (or the lookup is synchronous) and the caller continues without suspending.
    #[cfg(feature = "multithreading")]
    fn await_runtime_method_object(
        &mut self,
        _method: &dotnet_types::members::MethodDescription,
        _lookup: &dotnet_types::generics::GenericLookup,
    ) -> Option<dotnet_vm_data::StepResult> {
        None
    }
}

pub trait TypeLayoutOps {
    fn type_layout(
        &self,
        t: dotnet_types::generics::ConcreteType,
    ) -> Result<Arc<LayoutManager>, TypeResolutionError>;

    /// The storage layout of an array of `length` elements, counted over all dimensions. Fails
    /// with `MassiveAllocation` for more elements than the VM allocates.
    fn array_layout(
        &self,
        element: dotnet_types::generics::ConcreteType,
        length: usize,
    ) -> Result<ArrayLayoutManager, TypeResolutionError>;
}

pub trait VesInternals<'gc> {
    fn branch(&mut self, target: usize);
    fn conditional_branch(&mut self, condition: bool, target: usize) -> bool;
    fn increment_ip(&mut self);
    fn state(&self) -> &MethodState;
    fn state_mut(&mut self) -> &mut MethodState;

    fn exception_mode(&self) -> &dotnet_vm_data::ExceptionState<'gc>;
    fn exception_mode_mut(&mut self) -> &mut dotnet_vm_data::ExceptionState<'gc>;

    fn current_intrinsic(&self) -> Option<MethodDescription>;
    fn set_current_intrinsic(&mut self, method: Option<MethodDescription>);

    /// Live native calls, ordered from oldest to newest, with exact caller identity and call-site IP.
    fn native_boundaries(
        &self,
    ) -> Vec<(
        dotnet_vm_data::FrameAddress,
        dotnet_vm_data::NativeId,
        MethodDescription,
        usize,
    )>;
    /// Find the innermost capturing call installed at this exact active caller frame.
    fn native_capture_at(
        &self,
        caller: dotnet_vm_data::FrameAddress,
    ) -> Option<dotnet_vm_data::NativeReturnDestination>;
    /// Deliver an escaping child exception after its frames have unwound.
    fn capture_native_exception(
        &mut self,
        destination: dotnet_vm_data::NativeReturnDestination,
        exception: ObjectRef<'gc>,
    ) -> Result<(), VmError>;
    /// Retire native calls whose call site is in the specified active frame.
    fn unwind_native_at(&mut self, caller: dotnet_vm_data::FrameAddress);
    /// Remove the top frame. Returns the contexts to restore if it was the body of a runtime-async
    /// method and the thread's contexts are no longer those of the call.
    fn unwind_frame(&mut self) -> Option<dotnet_vm_data::ThreadContexts<'gc>>;
    /// Replace the top frame, a runtime-async body whose receiver is
    /// [`dotnet_vm_data::AsyncReceiver::Task`], by a call that returns a task `exception` ended.
    fn fault_task(&mut self, exception: ObjectRef<'gc>) -> Result<(), VmError>;
    /// Install a frame that makes `contexts` current. Its return continues the unwind saved in
    /// the [`dotnet_vm_data::ExceptionState::ExecutingHandler`] state the caller has set.
    fn restore_contexts_for_unwind(
        &mut self,
        contexts: dotnet_vm_data::ThreadContexts<'gc>,
    ) -> Result<(), VmError>;
    /// Install a frame that raises `AppDomain.UnhandledException` for `exception`, on top of the
    /// frames it was thrown in. Its return continues the unwind saved in the
    /// [`dotnet_vm_data::ExceptionState::ExecutingHandler`] state the caller has set. False, with
    /// no frame installed, if the core library has no `System.AppContext` to raise it.
    fn notify_unhandled(&mut self, exception: ObjectRef<'gc>) -> Result<bool, VmError>;
    /// Detach the frames, operands and native calls above the frame that owns `filter`, and all
    /// saved handler unwinds, so its filter block runs as the top of the stack.
    fn suspend_for_filter(&mut self, filter: dotnet_vm_data::FilterState<'gc>);
    /// Reattach what the innermost running filter detached and return that filter.
    fn resume_from_filter(&mut self) -> dotnet_vm_data::FilterState<'gc>;

    fn evaluation_stack_mut(&mut self) -> &mut dotnet_vm_data::EvaluationStack<'gc>;
    fn frame_stack(&self) -> &dotnet_vm_data::FrameStack<'gc>;
    fn frame_stack_mut(&mut self) -> &mut dotnet_vm_data::FrameStack<'gc>;
    fn discard_handler_unwinds_from(&mut self, frame_index: usize);
    fn resume_handler_unwind(
        &mut self,
        destination: Option<(usize, usize)>,
    ) -> Option<dotnet_vm_data::UnwindState<'gc>>;
}

crate::trait_alias! {
    #[no_blanket_impl]
    pub trait StackOps<'gc> = TypedStackOps<'gc> + LocalOps<'gc> + ArgumentOps<'gc>;
    /// Host contract for `System.Runtime.Intrinsics` capability probe handlers.
    pub trait SimdIntrinsicHost<'gc> =
        TypedStackOps<'gc>
        + SimdCapabilityOps;
    /// Host contract for delegate intrinsic handlers.
    pub trait DelegateIntrinsicHost<'gc> =
        EvalStackOps<'gc>
        + CallArgumentBufferOps<'gc>
        + ExceptionOps<'gc>
        + LoaderOps
        + MemoryOps<'gc>
        + ResolutionOps<'gc>;
    /// Host contract for span intrinsic handlers.
    pub trait SpanBaseOps<'gc> =
        TypedStackOps<'gc>
        + ExceptionOps<'gc>
        + LoaderOps
        + MemoryOps<'gc>
        + RawMemoryOps<'gc>
        + ResolutionOps<'gc>;
    /// Host contract for unsafe intrinsic handlers.
    pub trait UnsafeBaseOps<'gc> =
        TypedStackOps<'gc>
        + ExceptionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + ResolutionOps<'gc>;

    /// Host contract for threading intrinsic handlers.
    pub trait ThreadingBaseOps<'gc> =
        TypedStackOps<'gc>
        + ExceptionOps<'gc>
        + LoaderOps
        + MemoryOps<'gc>
        + RawMemoryOps<'gc>
        + ThreadOps;
    /// Host contract for reflection intrinsic handlers.
    pub trait ReflectionBaseOps<'gc> =
        TypedStackOps<'gc>
        + ExceptionOps<'gc>
        + LoaderOps
        + RawMemoryOps<'gc>
        + ReflectionOps<'gc>
        + ResolutionOps<'gc>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_vm_data::stack::EvaluationStack;

    struct CountingStack {
        stack: EvaluationStack<'static>,
        pops: usize,
    }

    impl EvalStackOps<'static> for CountingStack {
        fn push(&mut self, value: StackValue<'static>) {
            self.stack.push(value);
        }
        fn pop(&mut self) -> StackValue<'static> {
            self.pops += 1;
            self.stack.pop()
        }
        fn pop_safe(&mut self) -> Result<StackValue<'static>, VmError> {
            self.stack.pop_safe()
        }
        fn pop_multiple(&mut self, count: usize) -> Vec<StackValue<'static>> {
            let mut values: Vec<_> = (0..count).map(|_| self.pop()).collect();
            values.reverse();
            values
        }
        fn peek(&self) -> Option<StackValue<'static>> {
            (self.stack.top_of_stack().as_usize() != 0).then(|| self.stack.peek_stack())
        }
        fn peek_stack(&self) -> StackValue<'static> {
            self.stack.peek_stack()
        }
        fn peek_stack_at(&self, offset: usize) -> StackValue<'static> {
            self.stack.peek_stack_at(offset)
        }
        fn top_of_stack(&self) -> StackSlotIndex {
            self.stack.top_of_stack()
        }
    }

    #[test]
    fn owner_retention_pointer_pops_use_trait_pop_and_reject_non_pointers() {
        let mut stack = CountingStack {
            stack: EvaluationStack::new(),
            pops: 0,
        };
        let mut byte = 0xA5u8;
        let ptr = &raw mut byte;
        stack.push(StackValue::unmanaged_ptr(ptr));
        let retained = stack.pop_retained_ptr();
        assert_eq!(retained.as_ptr(), ptr);
        assert_eq!(stack.pops, 1);
        stack.push(StackValue::unmanaged_ptr(ptr));
        assert_eq!(stack.pop_address(), ptr.addr());
        assert_eq!(stack.pops, 2);
        stack.push_i32(1);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stack.pop_retained_ptr()))
                .is_err()
        );
        stack.push_i32(1);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stack.pop_address())).is_err()
        );
        assert_eq!(stack.pops, 4);
    }
}
