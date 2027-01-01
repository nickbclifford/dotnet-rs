use crate::{MethodInfo, MethodState, frame_homes::FrameHomes};
use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, VmError},
    generics::GenericLookup,
    resolution::ResolutionS,
};
use dotnet_utils::{ByteOffset, StackSlotIndex, sync::Exposure};
use dotnet_value::pointer::FrameHomeSerial;
use dotnet_value::{
    StackValue,
    object::{Object as ObjectInstance, ObjectRef},
    pointer::{ManagedPtr, RetainedPtr},
};
use gc_arena::{Collect, collect::Trace};
use smallvec::SmallVec;
use std::{
    ptr::NonNull,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_SEGMENT_ID: AtomicU64 = AtomicU64::new(0);

// INVARIANT: F6.InvocationDestinationIdentity — checked atomic issuance never wraps or reuses a
// nonzero segment identity, including after a segment and all of its frames are dropped.
fn issue_identity(counter: &AtomicU64, kind: &str) -> std::num::NonZeroU64 {
    let previous = counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .unwrap_or_else(|_| panic!("{kind} identity space exhausted"));
    std::num::NonZeroU64::new(previous + 1).expect("identity sequence starts above zero")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect, Default)]
#[collect(require_static)]
pub struct BasePointer {
    pub arguments: StackSlotIndex,
    pub locals: StackSlotIndex,
    pub stack: StackSlotIndex,
}

pub const STACKFRAME_EXCEPTION_INLINE_CAPACITY: usize = 2;
pub const STACKFRAME_PINNED_LOCALS_INLINE_CAPACITY: usize = 8;
pub type ExceptionStack<'gc> = SmallVec<[ObjectRef<'gc>; STACKFRAME_EXCEPTION_INLINE_CAPACITY]>;
pub type PinnedLocals = SmallVec<[bool; STACKFRAME_PINNED_LOCALS_INLINE_CAPACITY]>;

/// Stable identity of a managed frame within its execution segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Collect)]
#[collect(require_static)]
pub struct FrameId(pub std::num::NonZeroU64);

/// Stable identity of one independently executing stack segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Collect)]
#[collect(require_static)]
pub struct SegmentId(pub std::num::NonZeroU64);

impl SegmentId {
    fn issue() -> Self {
        Self(issue_identity(&NEXT_SEGMENT_ID, "stack segment"))
    }
}

/// Address of one live frame within its owning execution segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub struct FrameAddress {
    pub segment: SegmentId,
    pub frame: FrameId,
}

/// Stable identity of a native activation within one thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub struct NativeId(pub std::num::NonZeroU64);

/// Address of the effect to receive a managed frame's return value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub struct NativeReturnDestination {
    pub segment: SegmentId,
    pub id: NativeId,
    pub generation: u64,
}

/// The destination installed with a managed activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub enum FrameReturnDestination {
    /// Resume the precise caller frame and its call-site stack window.
    Caller {
        address: FrameAddress,
        instruction: usize,
        stack_height: StackSlotIndex,
        stack_base: StackSlotIndex,
    },
    /// Complete the root activation of an isolated segment.
    SegmentRoot(SegmentId),
    /// Deliver the completed result to a native operation activation.
    Native(NativeReturnDestination),
    /// Continue the exception unwind that called the frame. The frame returns nothing.
    /// `caller` is the frame the unwind has reached, which sits directly below.
    Unwind { caller: FrameAddress },
}

/// Identity and completion obligation installed with one managed frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Collect)]
#[collect(require_static)]
pub struct FrameInstallation {
    pub identity: FrameId,
    pub segment: SegmentId,
    pub return_destination: Option<FrameReturnDestination>,
}

#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub enum FrameConstruction<'gc> {
    Reference(ObjectRef<'gc>),
    Value(#[collect(require_static)] Box<crate::frame_homes::ConstructorResult>),
}

/// The `ExecutionContext` and `SynchronizationContext` that CoreLib's `Thread` holds. Null is
/// the default context.
#[derive(Clone, Copy, PartialEq, Collect)]
#[collect(no_drop)]
pub struct ThreadContexts<'gc> {
    pub execution: ObjectRef<'gc>,
    pub synchronization: ObjectRef<'gc>,
}

/// Whether the VM owes someone what the body of a runtime-async method produces. The receiver is
/// boxed so that every other frame grows by one word only.
#[derive(Collect, Default)]
#[collect(no_drop)]
pub enum AsyncEntry<'gc> {
    /// No. The frame is not the body of a runtime-async method, or it is the outermost one of an
    /// activation, whose method builder receives the result and restores the contexts.
    #[default]
    None,
    Body(Box<AsyncReceiver<'gc>>),
}

/// Who receives what the body of a runtime-async method produces.
#[derive(Collect)]
#[collect(no_drop)]
pub enum AsyncReceiver<'gc> {
    /// The frame below, which awaits the body and called it with these contexts current. They are
    /// restored when the frame returns or unwinds.
    Caller(ThreadContexts<'gc>),
    /// This object holds the method that awaits the body and was detached at an earlier
    /// suspension. The body runs for `RuntimeAsync.ResumeCallee`, which receives the caller
    /// together with the result.
    SuspendedCaller(ObjectRef<'gc>),
    /// The frame's return destination, which expects the task that the method's signature names.
    /// The task is made when the body returns, throws or suspends. These contexts were current at
    /// the call and are restored then.
    Task(ThreadContexts<'gc>),
}

#[derive(Collect, Default)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub enum SynchronizedEntryState<'gc> {
    #[default]
    NotEntered,
    Pending(ObjectRef<'gc>),
    Entered(ObjectRef<'gc>),
    Failed,
}

pub struct StackFrame<'gc> {
    pub identity: FrameId,
    pub segment: SegmentId,
    pub return_destination: Option<FrameReturnDestination>,
    pub stack_height: StackSlotIndex,
    pub base: BasePointer,
    pub state: MethodState,
    pub generic_inst: GenericLookup,
    pub source_resolution: ResolutionS,
    /// The exceptions currently being handled by catch blocks in this frame (required for rethrow).
    pub exception_stack: ExceptionStack<'gc>,
    pub pinned_locals: PinnedLocals,
    pub is_finalizer: bool,
    /// Homes of the locals and arguments this frame's method addresses with `ldloca` and
    /// `ldarga`.
    pub homes: FrameHomes,
    pub constructor_result: Option<FrameConstruction<'gc>>,
    /// Ownership progress for synchronized method entry. A pending frame owns no monitor level;
    /// successful acquisition publishes `Entered` before the monitor service can suspend again.
    pub sync_entry: SynchronizedEntryState<'gc>,
    pub async_entry: AsyncEntry<'gc>,
}

impl<'gc> StackFrame<'gc> {
    pub fn new(
        base_pointer: BasePointer,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        pinned_locals: PinnedLocals,
        installation: FrameInstallation,
    ) -> Self {
        Self {
            identity: installation.identity,
            segment: installation.segment,
            return_destination: installation.return_destination,
            stack_height: StackSlotIndex::new(0),
            base: base_pointer,
            source_resolution: method.source.resolution(),
            state: MethodState::new(method),
            generic_inst,
            exception_stack: SmallVec::new(),
            pinned_locals,
            is_finalizer: false,
            homes: FrameHomes::default(),
            constructor_result: None,
            sync_entry: SynchronizedEntryState::NotEntered,
            async_entry: AsyncEntry::None,
        }
    }
}

// SAFETY: F5.TracesEveryGcRef — `StackFrame` traces all GC-managed fields it can contain:
// `exception_stack` entries, the synchronized-method and async entry states, and references
// serialized in local `homes`. Frame identities and return destinations contain only static IDs
// and stack coordinates. Construction traces the reference directly or the value through its caller home.
unsafe impl<'gc> Collect<'gc> for StackFrame<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        for exception in &self.exception_stack {
            exception.trace(cc);
        }
        self.sync_entry.trace(cc);
        self.async_entry.trace(cc);
        self.constructor_result.trace(cc);
        self.homes.trace(cc);
    }
}

pub struct EvaluationStack<'gc> {
    pub stack: Vec<StackValue<'gc>>,
}

// SAFETY: F5.TracesEveryGcRef — `EvaluationStack` traces its only field, `stack`. Operands
// detached while a filter runs are owned and traced by `FrameStack`'s `SuspendedFilter`s.
unsafe impl<'gc> Collect<'gc> for EvaluationStack<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.stack.trace(cc);
    }
}

impl<'gc> Default for EvaluationStack<'gc> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'gc> EvaluationStack<'gc> {
    pub fn new() -> Self {
        Self { stack: vec![] }
    }

    /// Ensures the active evaluation stack has capacity for `total_slots` entries.
    /// Frame-home addresses are independent of this vector's allocation.
    pub fn reserve_slots(&mut self, total_slots: usize) {
        if total_slots <= self.stack.capacity() {
            return;
        }

        let additional = total_slots.saturating_sub(self.stack.len());
        self.stack.reserve(additional);
    }

    #[inline(always)]
    pub fn push(&mut self, value: StackValue<'gc>) {
        self.stack.push(value);
    }

    pub fn pop(&mut self) -> StackValue<'gc> {
        self.stack.pop().expect("Evaluation stack underflow")
    }

    #[inline(always)]
    pub fn pop_safe(&mut self) -> Result<StackValue<'gc>, VmError> {
        // A match, not `ok_or`: `ok_or` builds the `VmError` before the test and drops it on
        // the success path, and that drop is an out-of-line call on every pop.
        match self.stack.pop() {
            Some(value) => Ok(value),
            None => Err(VmError::Execution(ExecutionError::StackUnderflow)),
        }
    }

    pub fn pop_i32(&mut self) -> i32 {
        self.pop().as_i32()
    }

    pub fn pop_i64(&mut self) -> i64 {
        self.pop().as_i64()
    }

    pub fn pop_f64(&mut self) -> f64 {
        self.pop().as_f64()
    }

    pub fn pop_isize(&mut self) -> isize {
        self.pop().as_isize()
    }

    pub fn pop_obj(&mut self) -> ObjectRef<'gc> {
        self.pop().as_object_ref()
    }

    /// Pops a pointer-like value, retaining its owner for the lifetime of the result.
    ///
    /// # Panics
    /// Panics on stack underflow, a non-pointer operand, or an unavailable
    /// cross-arena owner.
    pub fn pop_retained_ptr(&mut self) -> RetainedPtr<'gc> {
        RetainedPtr::try_from_stack_value(self.pop()).expect("expected pointer on stack")
    }

    /// Pops a pointer-like value and observes its address without exposing provenance.
    /// The address does not retain an owner or authorize access.
    ///
    /// # Panics
    /// Panics on stack underflow or a non-pointer operand.
    pub fn pop_address(&mut self) -> usize {
        self.pop().as_ptr().addr()
    }

    pub fn pop_managed_ptr(&mut self) -> ManagedPtr<'gc> {
        self.pop().as_managed_ptr()
    }

    pub fn pop_value_type(&mut self) -> ObjectInstance<'gc> {
        self.pop().as_value_type()
    }

    pub fn push_i32(&mut self, value: i32) {
        self.push(StackValue::Int32(value));
    }

    pub fn push_i64(&mut self, value: i64) {
        self.push(StackValue::Int64(value));
    }

    pub fn push_f64(&mut self, value: f64) {
        self.push(StackValue::NativeFloat(value));
    }

    pub fn push_isize(&mut self, value: isize) {
        self.push(StackValue::NativeInt(value));
    }

    pub fn push_obj(&mut self, value: ObjectRef<'gc>) {
        self.push(StackValue::ObjectRef(value));
    }

    pub fn push_value_type(&mut self, value: ObjectInstance<'gc>) {
        self.push(StackValue::ValueType(Box::new(value)));
    }

    pub fn push_managed_ptr(&mut self, value: ManagedPtr<'gc>) {
        self.push(StackValue::ManagedPtr(value.into()));
    }

    pub fn push_ptr(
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

    pub fn copy_slots_into(
        &self,
        start: StackSlotIndex,
        count: usize,
        out: &mut Vec<StackValue<'gc>>,
    ) {
        out.clear();
        let start = start.as_usize();
        let end = start.checked_add(count).expect("Stack slot range overflow");
        let slice = self
            .stack
            .get(start..end)
            .expect("Stack slot range out of bounds");
        out.reserve(count);
        out.extend_from_slice(slice);
    }

    pub fn peek_stack(&self) -> StackValue<'gc> {
        self.stack
            .last()
            .expect("Evaluation stack is empty")
            .clone()
    }

    pub fn peek_stack_at(&self, offset: usize) -> StackValue<'gc> {
        self.stack[self.stack.len() - 1 - offset].clone()
    }

    pub fn top_of_stack(&self) -> StackSlotIndex {
        StackSlotIndex::new(self.stack.len())
    }

    pub fn get_slot(&self, index: StackSlotIndex) -> StackValue<'gc> {
        self.stack[index.as_usize()].clone()
    }

    pub fn get_slot_ref(&self, index: StackSlotIndex) -> &StackValue<'gc> {
        &self.stack[index.as_usize()]
    }

    pub fn set_slot(&mut self, index: StackSlotIndex, value: StackValue<'gc>) {
        self.stack[index.as_usize()] = value;
    }

    pub fn truncate(&mut self, len: StackSlotIndex) {
        self.stack.truncate(len.as_usize());
    }

    pub fn set_slot_at(&mut self, index: StackSlotIndex, value: StackValue<'gc>) {
        let idx = index.as_usize();
        if idx < self.stack.len() {
            self.set_slot(index, value);
        } else {
            for _ in self.stack.len()..idx {
                self.push(StackValue::null());
            }
            self.push(value);
        }
    }

    pub fn clear(&mut self) {
        self.stack.clear();
    }
}

/// Execution detached while an exception filter runs: the filter, the frames and operands that
/// were above the frame owning it, and every handler unwind that was in progress. They stay
/// live, and return when the filter ends.
#[derive(Collect)]
#[collect(no_drop)]
pub struct SuspendedFilter<'gc> {
    pub filter: crate::FilterState<'gc>,
    frames: Vec<StackFrame<'gc>>,
    operands: Vec<StackValue<'gc>>,
    /// Also those of the filter's frame and the frames below it. They stay on the frame stack,
    /// but control only returns to their handlers after the filter has ended.
    handler_unwinds: Vec<crate::SavedHandlerUnwind<'gc>>,
}

impl<'gc> SuspendedFilter<'gc> {
    pub fn frames(&self) -> &[StackFrame<'gc>] {
        &self.frames
    }

    pub fn operands(&self) -> &[StackValue<'gc>] {
        &self.operands
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner_retention_transient_stack() -> (
        EvaluationStack<'static>,
        dotnet_utils::sync::Arc<dotnet_value::layout::FieldLayoutManager>,
    ) {
        use dotnet_utils::sync::Arc;
        use dotnet_value::{
            layout::{FieldLayoutManager, GcDesc},
            storage::FieldStorage,
        };
        use hashbrown::HashMap;

        let layout = Arc::new(FieldLayoutManager {
            fields: HashMap::new(),
            total_size: 1,
            alignment: 1,
            gc_desc: GcDesc::default(),
            has_ref_fields: false,
        });
        let probe = Arc::clone(&layout);
        let obj = ObjectInstance::new(
            TypeDescription::NULL,
            GenericLookup::default(),
            FieldStorage::new(layout, vec![0xA5]),
        );
        let base = obj.with_data(|data| NonNull::new(data.as_ptr().cast_mut()).unwrap());
        let mut stack = EvaluationStack::new();
        stack.push_managed_ptr(ManagedPtr::new_transient(
            Some(base),
            TypeDescription::NULL,
            obj,
            ByteOffset::new(0),
        ));
        (stack, probe)
    }

    #[test]
    fn owner_retention_pop_retained_ptr_keeps_transient_owner_alive() {
        let (mut stack, probe) = owner_retention_transient_stack();
        assert_eq!(dotnet_utils::sync::Arc::strong_count(&probe), 2);
        let pointer = stack.pop_retained_ptr();
        assert_eq!(dotnet_utils::sync::Arc::strong_count(&probe), 2);
        // SAFETY: F10.RawMemoryAccessValid — The retained transient owner contains
        // the initialized byte, and remains alive throughout this in-range read.
        assert_eq!(unsafe { pointer.as_ptr().read() }, 0xA5);
        drop(pointer);
        assert_eq!(dotnet_utils::sync::Arc::strong_count(&probe), 1);
    }

    #[test]
    fn owner_retention_pop_address_matches_stack_value_pointer() {
        let (mut stack, probe) = owner_retention_transient_stack();
        let expected = stack.stack.last().unwrap().as_ptr().addr();
        assert_eq!(stack.pop_address(), expected);
        assert_eq!(dotnet_utils::sync::Arc::strong_count(&probe), 1);
    }

    #[test]
    fn owner_retention_pointer_pops_reject_non_pointers() {
        let mut stack = EvaluationStack::new();
        stack.push_i32(1);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                stack.pop_retained_ptr()
            }))
            .is_err()
        );
        stack.push_i32(1);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| { stack.pop_address() }))
                .is_err()
        );
    }

    #[test]
    fn owner_retention_pop_ptr_retains_transient_owner() {
        let (mut stack, probe) = owner_retention_transient_stack();
        assert_eq!(dotnet_utils::sync::Arc::strong_count(&probe), 2);
        let _pointer = stack.pop_retained_ptr();
        assert_eq!(dotnet_utils::sync::Arc::strong_count(&probe), 2);
    }

    #[test]
    fn owner_retention_pop_ptr_access_after_pop() {
        let (mut stack, _probe) = owner_retention_transient_stack();
        let pointer = stack.pop_retained_ptr();
        // SAFETY: F10.RawMemoryAccessValid — The retained owner contains the
        // initialized byte and remains alive throughout this in-range read.
        let byte = unsafe { pointer.as_ptr().read() };
        assert_eq!(byte, 0xA5);
    }

    /// The P/Invoke non-ref marshalling shape (`dotnet-pinvoke` `call.rs`): a
    /// `peek_stack_at` clone derives a raw address, is dropped, and the address
    /// is then used while the original stack slot is still alive.
    #[test]
    fn owner_retention_peek_clone_drop_keeps_transient_address_valid() {
        use dotnet_utils::sync::Arc;
        let (stack, probe) = owner_retention_transient_stack();
        assert_eq!(Arc::strong_count(&probe), 2);
        let peeked = stack.peek_stack_at(0);
        // The clone shares the owner rather than forking the buffer.
        assert_eq!(Arc::strong_count(&probe), 2);
        let StackValue::ManagedPtr(p) = &peeked else {
            panic!("expected managed pointer");
        };
        // SAFETY: F10.RawMemoryAccessValid — in-range transient access, as in
        // the non-ref P/Invoke arm.
        let ptr = unsafe { p.with_data(0, |data| data.as_ptr().cast_mut()) };
        drop(peeked);
        assert_eq!(Arc::strong_count(&probe), 2);
        // SAFETY: F10.RawMemoryAccessValid — the original stack slot still
        // retains the shared Transient owner, so the byte is live.
        assert_eq!(unsafe { ptr.read() }, 0xA5);
        assert_eq!(
            ptr.addr(),
            stack.stack.last().unwrap().as_ptr().addr(),
            "peek clone and original slot must agree on the address"
        );
    }

    /// Ref write-back clones the origin; it must retain the same owner
    /// and stay valid after the argument slots are popped.
    #[test]
    fn owner_retention_write_back_origin_clone_retains_transient_owner() {
        use dotnet_utils::sync::Arc;
        let (mut stack, probe) = owner_retention_transient_stack();
        let peeked = stack.peek_stack_at(0);
        let StackValue::ManagedPtr(p) = &peeked else {
            panic!("expected managed pointer");
        };
        let origin = p.origin().clone();
        let offset = p.byte_offset().unwrap();
        drop(peeked);
        drop(stack.pop_retained_ptr());
        assert_eq!(
            Arc::strong_count(&probe),
            2,
            "write-back origin is sole owner"
        );
        let dotnet_value::pointer::PointerOrigin::Transient(obj) = &origin else {
            panic!("origin must stay Transient");
        };
        assert_eq!(offset.as_usize(), 0);
        assert_eq!(obj.with_data(|data| data[0]), 0xA5);
    }

    /// A TypedRef slot clones with the stack value and keeps the owner.
    #[test]
    fn owner_retention_typed_ref_clone_retains_transient_owner() {
        use dotnet_utils::sync::Arc;
        use dotnet_value::TypedReferenceSlot;
        let (mut stack, probe) = owner_retention_transient_stack();
        let StackValue::ManagedPtr(p) = stack.pop() else {
            panic!("expected managed pointer");
        };
        let slot = TypedReferenceSlot::new(p, Arc::new(TypeDescription::NULL));
        stack.push(StackValue::TypedRef(Box::new(slot)));
        assert_eq!(Arc::strong_count(&probe), 2);
        let peeked = stack.peek_stack_at(0);
        assert_eq!(Arc::strong_count(&probe), 2);
        let StackValue::TypedRef(s) = &peeked else {
            panic!("expected typedref");
        };
        // SAFETY: F10.RawMemoryAccessValid — in-range transient access, as in
        // the typedref P/Invoke fallback arm.
        let ptr = unsafe { s.value().with_data(0, |data| data.as_ptr().cast_mut()) };
        drop(peeked);
        // SAFETY: F10.RawMemoryAccessValid — the original slot retains the owner.
        assert_eq!(unsafe { ptr.read() }, 0xA5);
    }

    fn int_stack(values: &[i32]) -> EvaluationStack<'static> {
        let mut stack = EvaluationStack::new();
        for value in values {
            stack.push_i32(*value);
        }
        stack
    }

    fn as_i32_values(values: &[StackValue<'static>]) -> Vec<i32> {
        values.iter().map(StackValue::as_i32).collect()
    }

    #[test]
    fn copy_slots_into_copies_requested_slice() {
        let stack = int_stack(&[10, 20, 30, 40, 50]);
        let mut out = Vec::new();

        stack.copy_slots_into(StackSlotIndex::new(1), 3, &mut out);

        assert_eq!(as_i32_values(&out), vec![20, 30, 40]);
    }
}

/// Deepest managed call chain one execution segment may hold.
///
/// The CLR bounds recursion by the thread's native stack (8 MiB for the main thread on Linux,
/// which is a few hundred thousand small frames) and terminates the process when it runs out.
/// Frames here live on the heap, so without a limit runaway recursion grows until the host's
/// memory is exhausted.
pub const MAX_CALL_DEPTH: usize = 100_000;

#[derive(Collect)]
#[collect(no_drop)]
pub struct FrameStack<'gc> {
    pub frames: Vec<StackFrame<'gc>>,
    /// One entry per filter that is running, outermost first. An enclosing filter's state is
    /// retained here while its callees replace the current exception mode.
    suspended: Vec<SuspendedFilter<'gc>>,
    /// Identity of this execution segment, unchanged while frames are suspended and restored.
    segment: SegmentId,
    /// Last frame number issued in this segment; zero before the first.
    last_frame_id: u64,
    /// The last home-block serial issued on this thread; zero before the first.
    last_home_serial: u64,
}

impl Default for FrameStack<'_> {
    fn default() -> Self {
        Self {
            frames: Vec::new(),
            suspended: Vec::new(),
            segment: SegmentId::issue(),
            last_frame_id: 0,
            last_home_serial: 0,
        }
    }
}

impl<'gc> FrameStack<'gc> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, frame: StackFrame<'gc>) {
        self.frames.push(frame);
    }

    pub fn push_frame(
        &mut self,
        base_pointer: BasePointer,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        pinned_locals: PinnedLocals,
    ) {
        self.install_frame(base_pointer, method, generic_inst, pinned_locals, None);
    }

    // INVARIANT: F6.InvocationDestinationIdentity — this segment-local high-water mark is never
    // reset when frames are suspended, recycled, or restored.
    fn issue_frame_identity(&mut self) -> FrameId {
        let next = self
            .last_frame_id
            .checked_add(1)
            .expect("managed frame identity space exhausted");
        self.last_frame_id = next;
        FrameId(std::num::NonZeroU64::new(next).expect("frame identity starts above zero"))
    }

    /// Installs a frame with fresh identity and the return destination chosen by the call site.
    pub fn install_frame(
        &mut self,
        base_pointer: BasePointer,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
        pinned_locals: PinnedLocals,
        return_destination: Option<FrameReturnDestination>,
    ) -> FrameId {
        let identity = self.issue_frame_identity();
        let installation = FrameInstallation {
            identity,
            segment: self.segment,
            return_destination,
        };
        self.frames.push(StackFrame::new(
            base_pointer,
            method,
            generic_inst,
            pinned_locals,
            installation,
        ));
        identity
    }

    pub fn segment_id(&self) -> SegmentId {
        self.segment
    }

    /// Find a live frame by its segment-local identity, including frames suspended by filters.
    pub fn frame_by_address_mut(&mut self, address: FrameAddress) -> Option<&mut StackFrame<'gc>> {
        self.frames
            .iter_mut()
            .chain(self.suspended.iter_mut().flat_map(|s| s.frames.iter_mut()))
            .find(|frame| frame.segment == address.segment && frame.identity == address.frame)
    }

    pub fn pop(&mut self) -> Option<StackFrame<'gc>> {
        self.frames.pop()
    }

    /// Issues the serial of a new home block. Serials only increase, so no two blocks of this
    /// thread share one.
    pub fn issue_home_serial(&mut self) -> FrameHomeSerial {
        let serial = FrameHomeSerial::new(self.last_home_serial).next();
        self.last_home_serial = serial.get();
        serial
    }

    /// Transfer the thread's home serial high-water mark between execution segments.
    pub fn inherit_home_serial(&mut self, other: &Self) {
        self.last_home_serial = self.last_home_serial.max(other.last_home_serial);
    }

    /// The base and length of the home block of the live frame with `serial`. Searches from
    /// the current frame down, so a byref into the current or a nearby caller frame resolves
    /// in a few steps. Filter-suspended frames remain live.
    pub fn home_block(&self, serial: FrameHomeSerial) -> Option<(NonNull<u8>, usize)> {
        self.frames
            .iter()
            .rev()
            .chain(self.suspended_frames().rev())
            .find_map(|frame| frame.homes.block_for(serial))
    }

    /// Whether an address into the live home block with `serial` has been issued.
    pub fn home_block_exposure(&self, serial: FrameHomeSerial) -> Option<Exposure> {
        self.frames
            .iter()
            .rev()
            .chain(self.suspended_frames().rev())
            .find_map(|frame| frame.homes.block_exposure(serial))
    }

    /// Records that an address into the live home block with `serial` is about to be
    /// issued. Returns whether a live frame of this stack owns the block.
    pub fn expose_home_block(&self, serial: FrameHomeSerial) -> bool {
        self.frames
            .iter()
            .rev()
            .chain(self.suspended_frames().rev())
            .any(|frame| frame.homes.expose_block(serial))
    }

    /// The storage layout of a home block in an active or suspended frame.
    pub fn home_block_layout(
        &self,
        serial: FrameHomeSerial,
    ) -> Option<&dotnet_value::layout::FieldLayoutManager> {
        self.frames
            .iter()
            .rev()
            .chain(self.suspended_frames().rev())
            .find_map(|frame| frame.homes.block_layout(serial))
    }

    /// Recognizes serialized byref variables in active and suspended frames.
    pub fn is_byref_home(&self, serial: FrameHomeSerial, offset: usize) -> bool {
        self.frames
            .iter()
            .chain(self.suspended_frames())
            .any(|frame| frame.homes.is_byref_home(serial, offset))
    }

    pub fn current_frame(&self) -> &StackFrame<'gc> {
        self.frames.last().expect("Frame stack underflow")
    }

    #[inline(always)]
    pub fn current_frame_opt_mut(&mut self) -> Option<&mut StackFrame<'gc>> {
        self.frames.last_mut()
    }

    pub fn current_frame_mut(&mut self) -> &mut StackFrame<'gc> {
        self.frames.last_mut().expect("Frame stack underflow")
    }

    pub fn state(&self) -> &MethodState {
        &self.current_frame().state
    }

    pub fn state_mut(&mut self) -> &mut MethodState {
        &mut self.current_frame_mut().state
    }

    pub fn branch(&mut self, target: usize) {
        self.state_mut().ip = target;
    }

    pub fn conditional_branch(&mut self, condition: bool, target: usize) -> bool {
        if condition {
            self.state_mut().ip = target;
            true
        } else {
            false
        }
    }

    pub fn increment_ip(&mut self) {
        self.state_mut().ip += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Managed frames this segment holds, including those suspended under a handler.
    pub fn depth(&self) -> usize {
        // Runs on every call: one length per suspended filter, and there is almost never one.
        self.frames.len() + self.suspended.iter().map(|s| s.frames.len()).sum::<usize>()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.suspended.clear();
    }

    /// The running filters, outermost first.
    pub fn suspended_filters(&self) -> &[SuspendedFilter<'gc>] {
        &self.suspended
    }

    /// The innermost running filter.
    pub fn active_filter(&self) -> Option<crate::FilterState<'gc>> {
        self.suspended.last().map(|suspended| suspended.filter)
    }

    /// Frames detached by running filters, oldest first.
    pub fn suspended_frames(&self) -> impl DoubleEndedIterator<Item = &StackFrame<'gc>> + Clone {
        self.suspended.iter().flat_map(|s| s.frames.iter())
    }

    pub fn suspended_frames_mut(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = &mut StackFrame<'gc>> {
        self.suspended.iter_mut().flat_map(|s| s.frames.iter_mut())
    }

    /// Detach the frames above the one that owns `filter`, with the operands at and above that
    /// frame's stack base, so the filter block runs on an empty operand stack as the top frame.
    /// All `handler_unwinds` go too: what the filter leaves or catches is never inside their
    /// handlers, and the frames that the filter calls get the indices of the detached ones.
    pub fn suspend_for_filter(
        &mut self,
        filter: crate::FilterState<'gc>,
        operands: &mut EvaluationStack<'gc>,
        handler_unwinds: &mut Vec<crate::SavedHandlerUnwind<'gc>>,
    ) {
        let index = filter.handler.frame_index;
        let base = self.frames[index].base.stack.as_usize();
        self.suspended.push(SuspendedFilter {
            filter,
            frames: self.frames.drain(index + 1..).collect(),
            operands: operands.stack.drain(base..).collect(),
            handler_unwinds: std::mem::take(handler_unwinds),
        });
    }

    /// Reattach what the innermost filter detached, discarding the operands and handler unwinds
    /// the filter left behind. The filter's own frames must already be gone.
    pub fn resume_from_filter(
        &mut self,
        operands: &mut EvaluationStack<'gc>,
        handler_unwinds: &mut Vec<crate::SavedHandlerUnwind<'gc>>,
    ) -> crate::FilterState<'gc> {
        let suspended = self.suspended.pop().expect("no filter is running");
        let index = suspended.filter.handler.frame_index;
        assert_eq!(
            self.frames.len(),
            index + 1,
            "filter frames still active on resume"
        );
        let base = self.frames[index].base.stack.as_usize();
        assert!(operands.stack.len() >= base, "filter operand base lost");
        operands.stack.truncate(base);
        operands.stack.extend(suspended.operands);
        self.frames.extend(suspended.frames);
        *handler_unwinds = suspended.handler_unwinds;
        suspended.filter
    }

    /// Drop every running filter with its detached frames and operands.
    pub fn clear_suspended(&mut self) {
        self.suspended.clear();
    }
}
