use super::{VesContext, context::NativeActivity};
use crate::{
    MethodState, StepResult,
    resolution::ValueResolution,
    stack::ops::*,
    sync::{Arc, SyncBlockOps, SyncManagerOps},
};
use dotnet_tracer::Tracer;
use dotnet_types::{
    TypeDescription, WellKnown,
    error::{ExecutionError, IntrinsicError, TypeResolutionError},
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    runtime::RuntimeType,
};
use dotnet_utils::{BorrowScopeOps, gc::GCHandle};
use dotnet_value::{
    StackValue,
    layout::{ArrayLayoutManager, LayoutManager},
    object::{HeapStorage, Object, ObjectRef},
    pointer::{ManagedPtrResolver, StaticMetadata},
};
use dotnet_vm_ops::MemoryOps;
use dotnet_vm_ops::ops::StackOps;
use dotnetdll::prelude::{MethodMemberIndex, MethodType};
#[cfg(feature = "multithreading")]
use std::sync::atomic::AtomicBool;
use std::{ptr::NonNull, sync::Arc as StdArc};

impl<'a, 'gc> VesContext<'a, 'gc> {
    /// Exposes the storage behind a managed pointer that is about to become a CTS value. No
    /// CTS type keeps it as a managed pointer: converting it stores its address.
    fn expose_converted(&self, data: &StackValue<'gc>) -> Result<(), TypeResolutionError> {
        self.expose_value(data).map_err(|error| {
            TypeResolutionError::InvalidLayout(
                format!("pointer address cannot escape its owner: {error}").into(),
            )
        })
    }

    /// Save the unwind that is running managed code before starting nested exception control
    /// flow.
    pub fn push_handler_unwind(&mut self, state: dotnet_vm_data::UnwindState<'gc>) {
        let step = self.running_unwind_step(state.cursor.frame_index);
        self.handler_unwinds
            .push(dotnet_vm_data::SavedHandlerUnwind { state, step });
    }

    /// The code that the unwind which has reached `frame_index` is running.
    fn running_unwind_step(&self, frame_index: usize) -> dotnet_vm_data::UnwindStep {
        let called_by_unwind = self
            .frame_stack
            .frames
            .get(frame_index + 1)
            .is_some_and(|frame| {
                matches!(
                    frame.return_destination,
                    Some(dotnet_vm_data::FrameReturnDestination::Unwind { .. })
                )
            });
        if called_by_unwind {
            return dotnet_vm_data::UnwindStep::Call { frame_index };
        }
        let frame = &self.frame_stack.frames[frame_index];
        let ip = frame.state.ip;
        frame
            .state
            .info_handle
            .exceptions
            .iter()
            .enumerate()
            .flat_map(|(section_index, section)| {
                section
                    .handlers
                    .iter()
                    .enumerate()
                    .map(move |(handler_index, handler)| (section_index, handler_index, handler))
            })
            .filter(|(_, _, h)| {
                matches!(
                    h.kind,
                    dotnet_vm_data::exceptions::HandlerKind::Finally
                        | dotnet_vm_data::exceptions::HandlerKind::Fault
                ) && h.instructions.contains(&ip)
            })
            .min_by_key(|(_, _, h)| h.instructions.end - h.instructions.start)
            .map(
                |(section_index, handler_index, _)| dotnet_vm_data::HandlerAddress {
                    frame_index,
                    section_index,
                    handler_index,
                },
            )
            .map(dotnet_vm_data::UnwindStep::Handler)
            .expect("executing handler must contain its frame instruction pointer")
    }

    /// Discard suspended unwinds that have reached frames being removed.
    pub fn discard_handler_unwinds_from(&mut self, frame_index: usize) {
        self.handler_unwinds
            .retain(|saved| saved.step.frame_index() < frame_index);
    }

    /// Discard the unwinds whose code control has left and resume the innermost one whose code
    /// contains the destination.
    pub fn resume_handler_unwind(
        &mut self,
        destination: Option<(usize, usize)>,
    ) -> Option<dotnet_vm_data::UnwindState<'gc>> {
        let unwinds = &mut *self.handler_unwinds;
        while let Some(saved) = unwinds.last() {
            let step = saved.step;
            let contains = destination.is_some_and(|(frame, ip)| {
                step.frame_index() < frame
                    || (matches!(step, dotnet_vm_data::UnwindStep::Handler(h)
                        if h.frame_index == frame
                        && self
                            .frame_stack
                            .frames
                            .get(frame)
                            .and_then(|f| f.state.info_handle.exceptions.get(h.section_index))
                            .and_then(|s| s.handlers.get(h.handler_index))
                            .is_some_and(|handler| handler.instructions.contains(&ip))))
            });
            if contains {
                break;
            }
            unwinds.pop();
        }
        unwinds.pop().map(|saved| saved.state)
    }
}

impl<'a, 'gc> LoaderOps for VesContext<'a, 'gc> {
    #[inline]
    fn loader(&self) -> &Arc<dotnet_assemblies::AssemblyLoader> {
        &self.shared.loader
    }
}

impl<'a, 'gc> SimdCapabilityOps for VesContext<'a, 'gc> {
    #[inline]
    fn simd_vector128_is_hardware_accelerated(&self) -> bool {
        dotnet_intrinsics_core::simd::vector128_is_hardware_accelerated()
    }

    #[inline]
    fn simd_vector256_is_hardware_accelerated(&self) -> bool {
        dotnet_intrinsics_core::simd::vector256_is_hardware_accelerated()
    }
}

impl<'a, 'gc> ResolutionOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn stack_value_type(
        &self,
        val: &StackValue<'gc>,
    ) -> Result<TypeDescription, TypeResolutionError> {
        self.resolver().stack_value_type(val)
    }

    #[inline]
    fn make_concrete(&self, t: &MethodType) -> Result<ConcreteType, TypeResolutionError> {
        let f = self.frame_stack.current_frame();
        self.resolver()
            .make_concrete(f.source_resolution, &f.generic_inst, t)
    }

    #[inline]
    fn is_a(
        &self,
        value: ConcreteType,
        ancestor: ConcreteType,
    ) -> Result<bool, TypeResolutionError> {
        self.current_context().is_a(value, ancestor)
    }

    #[inline]
    fn instance_field_layout(
        &self,
        td: TypeDescription,
    ) -> Result<dotnet_value::layout::FieldLayoutManager, TypeResolutionError> {
        self.resolver().instance_fields(td, &self.current_context())
    }
}

impl<'a, 'gc> StackOps<'gc> for VesContext<'a, 'gc> {}

impl<'a, 'gc> dotnet_vm_ops::MemoryOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn no_active_borrows_token(&self) -> dotnet_utils::GcReadyToken<'_> {
        self.gc_ready_token()
    }

    #[inline]
    fn gc_with_token(&self, token: &dotnet_utils::GcReadyToken<'_>) -> GCHandle<'gc> {
        assert!(
            token.belongs_to(self),
            "gc_with_token requires a token issued by this VesContext",
        );
        self.gc
    }

    #[inline]
    fn new_vector(
        &self,
        element: ConcreteType,
        size: usize,
    ) -> Result<dotnet_value::object::Vector<'gc>, TypeResolutionError> {
        self.resolver()
            .new_vector(element, size, &self.current_context())
    }

    #[inline]
    fn new_object(&self, td: TypeDescription) -> Result<Object<'gc>, TypeResolutionError> {
        self.resolver().new_object(td, &self.current_context())
    }

    #[inline]
    fn new_object_with_lookup(
        &self,
        td: TypeDescription,
        lookup: &GenericLookup,
    ) -> Result<Object<'gc>, TypeResolutionError> {
        let ctx = self.current_context().with_generics(lookup);
        self.resolver().new_object(td, &ctx)
    }

    #[inline]
    fn new_value_type(
        &self,
        t: &ConcreteType,
        data: StackValue<'gc>,
    ) -> Result<dotnet_value::object::ValueType<'gc>, TypeResolutionError> {
        self.expose_converted(&data)?;
        self.resolver()
            .new_value_type(t, data, &self.current_context())
    }

    #[inline]
    fn new_cts_value(
        &self,
        t: &ConcreteType,
        data: StackValue<'gc>,
    ) -> Result<dotnet_value::object::CTSValue<'gc>, TypeResolutionError> {
        self.expose_converted(&data)?;
        self.resolver()
            .new_cts_value(t, data, &self.current_context())
    }

    #[inline]
    fn read_cts_value(
        &self,
        t: &ConcreteType,
        data: &[u8],
    ) -> Result<dotnet_value::object::CTSValue<'gc>, TypeResolutionError> {
        self.resolver()
            .read_cts_value(t, data, self.gc, &self.current_context())
    }

    #[inline]
    fn box_value(
        &self,
        t: &ConcreteType,
        data: StackValue<'gc>,
    ) -> Result<ObjectRef<'gc>, TypeResolutionError> {
        self.expose_converted(&data)?;
        self.resolver()
            .box_value(t, data, self.gc, &self.current_context())
    }

    #[inline]
    fn clone_object(&self, obj: ObjectRef<'gc>) -> ObjectRef<'gc> {
        let gc = self.gc;
        let h = obj.0.expect("cannot clone null object");
        let inner = h.borrow();
        let cloned_storage = inner.storage.clone();

        let new_inner =
            dotnet_value::object::ObjectInner::new(cloned_storage, self.thread_id.get());

        let new_h = gc_arena::Gc::new(&gc, dotnet_utils::gc::ThreadSafeLock::new(new_inner));
        let new_ref = ObjectRef(Some(new_h));
        self.register_new_object(&new_ref);
        new_ref
    }

    #[inline]
    fn register_new_object(&self, instance: &ObjectRef<'gc>) {
        VesContext::register_new_object(self, instance)
    }
}

impl<'a, 'gc> ReflectionOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn get_heap_description(
        &self,
        object: ObjectRef<'gc>,
    ) -> Result<TypeDescription, TypeResolutionError> {
        if let Some(handle) = object.0 {
            self.resolver().get_heap_description(handle)
        } else {
            self.shared.loader.corlib_wkt(WellKnown::Object)
        }
    }

    #[cfg(feature = "multithreading")]
    fn await_runtime_method_object(
        &mut self,
        method: &MethodDescription,
        lookup: &GenericLookup,
    ) -> Option<StepResult> {
        self.push_reflection_object_on_miss(
            crate::stack::ops::ReflectionObjectKey::Method(method, lookup),
            1,
        )
    }
}

impl<'a, 'gc> dotnet_intrinsics_delegates::DelegateInvokeHost<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn delegate_dispatch_kind(
        &self,
        method: &MethodDescription,
    ) -> Option<dotnet_intrinsics_delegates::DelegateDispatchKind> {
        self.shared.caches.delegate_dispatch_cache.get(method)
    }

    #[inline]
    fn cache_delegate_dispatch_kind(
        &self,
        method: MethodDescription,
        kind: dotnet_intrinsics_delegates::DelegateDispatchKind,
    ) {
        self.shared
            .caches
            .delegate_dispatch_cache
            .insert(method, kind);
    }

    #[inline]
    fn delegate_lookup_method_by_index(&self, index: usize) -> (MethodDescription, GenericLookup) {
        self.lookup_method_by_index(index)
    }

    #[inline]
    fn delegate_runtime_method_obj(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> ObjectRef<'gc> {
        self.get_runtime_method_obj(method, lookup)
    }

    #[inline]
    fn delegate_dispatch_method(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
        destination: dotnet_vm_data::FrameReturnDestination,
        returns_value: bool,
    ) -> StepResult {
        #[cfg(test)]
        crate::dispatch::DELEGATE_REDIRECTS.with(|count| count.set(count.get() + 1));
        self.queue_redirect_with_contract(
            method,
            lookup,
            Some(crate::stack::context::InvocationResultShape::from_has_result(returns_value)),
            Some(destination),
        )
    }
}

impl<'a, 'gc> dotnet_intrinsics_string::IntrinsicStringHost<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn with_char_span_bytes<R>(
        &self,
        span: Object<'gc>,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, IntrinsicError> {
        dotnet_intrinsics_span::helpers::with_span_data(
            self,
            span,
            TypeDescription::NULL,
            size_of::<u16>(),
            f,
        )
    }
}

impl<'a, 'gc> dotnet_vm_ops::ops::TypeLayoutOps for VesContext<'a, 'gc> {
    #[inline]
    fn type_layout(&self, t: ConcreteType) -> Result<StdArc<LayoutManager>, TypeResolutionError> {
        crate::layout::type_layout(t, &self.current_context())
    }

    #[inline]
    fn array_layout(
        &self,
        element: ConcreteType,
        length: usize,
    ) -> Result<ArrayLayoutManager, TypeResolutionError> {
        crate::layout::create_array_layout(element, length, &self.current_context())
    }
}

impl<'a, 'gc, 'resolver> ManagedPtrResolver<'resolver> for VesContext<'a, 'gc> {
    #[inline]
    fn static_storage_block(&self, metadata: &StaticMetadata) -> Option<(NonNull<u8>, usize)> {
        let storage = self.static_storage_for_metadata(metadata).ok()?;
        let (base, len) = storage.storage.observe_data_block_for_pointer();
        NonNull::new(base).map(|base| (base, len))
    }

    #[inline]
    fn frame_home_block(
        &self,
        serial: dotnet_value::pointer::FrameHomeSerial,
    ) -> Option<(NonNull<u8>, usize)> {
        self.frame_stack.home_block(serial).or_else(|| {
            self.parked_finalizer_caller
                .as_ref()?
                .frame_stack
                .home_block(serial)
        })
    }
}

impl<'a, 'gc> dotnet_intrinsics_span::SpanPointerIntrospectionHost<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn span_ptr_info(
        &mut self,
        val: &StackValue<'gc>,
    ) -> Result<
        (
            dotnet_value::pointer::PointerOrigin<'gc>,
            dotnet_utils::ByteOffset,
        ),
        StepResult,
    > {
        crate::instructions::objects::get_ptr_info(self, val)
    }
}

impl<'a, 'gc> dotnet_intrinsics_span::SpanObjectFactoryHost<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn span_new_object_with_type_generics(
        &self,
        td: TypeDescription,
        type_generics: Vec<ConcreteType>,
    ) -> Result<Object<'gc>, TypeResolutionError> {
        let lookup = GenericLookup::new(type_generics);
        let current = self.current_context();
        current.with_generics(&lookup).new_object(td)
    }
}

impl<'a, 'gc> dotnet_intrinsics_span::SpanRuntimeHost<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn span_resolve_runtime_field(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<(FieldDescription, GenericLookup), ExecutionError> {
        self.resolve_runtime_field(obj)
    }

    #[inline]
    fn span_resolve_runtime_type(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<RuntimeType, ExecutionError> {
        self.resolve_runtime_type(obj)
    }

    #[inline]
    fn span_dispatch_method(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> StepResult {
        #[cfg(test)]
        crate::dispatch::SPAN_REDIRECTS.with(|count| count.set(count.get() + 1));
        self.queue_redirect(method, lookup)
    }
}

impl<'a, 'gc> dotnet_intrinsics_threading::MonitorHost<'gc> for VesContext<'a, 'gc> {
    type SyncBlock = Arc<crate::sync::SyncBlock>;

    #[inline]
    fn monitor_get_sync_block_for_object(&self, object: ObjectRef<'gc>) -> Option<Self::SyncBlock> {
        object
            .sync_block_index()
            .and_then(|index| self.shared().sync_blocks.get_sync_block(index))
    }

    #[inline]
    fn monitor_get_or_create_sync_block_for_object(
        &self,
        object: ObjectRef<'gc>,
        gc: GCHandle<'gc>,
    ) -> Self::SyncBlock {
        let blocks = &self.shared().sync_blocks;
        let mut created = None;
        let mut create = || {
            let (index, block) = blocks.create_sync_block();
            created = Some(block);
            index
        };
        let index = object.get_or_assign_sync_block_index(gc, &mut create);
        match created {
            Some(block) => block,
            // Sync blocks are never removed, so an index published on an object always resolves.
            None => blocks
                .get_sync_block(index)
                .expect("published sync block index has no block"),
        }
    }

    #[inline]
    fn monitor_try_enter(
        &self,
        sync_block: &Self::SyncBlock,
        thread_id: dotnet_utils::ArenaId,
    ) -> bool {
        sync_block.try_enter(thread_id)
    }

    #[inline]
    fn monitor_exit(&self, sync_block: &Self::SyncBlock, thread_id: dotnet_utils::ArenaId) -> bool {
        sync_block.exit(thread_id)
    }
    fn monitor_is_owned(&self, block: &Self::SyncBlock, thread: dotnet_utils::ArenaId) -> bool {
        block.is_owned(thread)
    }
    fn monitor_pulse(
        &self,
        block: &Self::SyncBlock,
        thread: dotnet_utils::ArenaId,
        all: bool,
    ) -> bool {
        block.pulse(thread, all)
    }
}

impl<'a, 'gc> dotnet_intrinsics_threading::StackSlotWriteHost<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn threading_set_stack_slot(&mut self, index: crate::StackSlotIndex, value: StackValue<'gc>) {
        self.set_slot(index, value);
    }
}

const THREAD_NOT_STARTABLE: &str = "Thread is running or terminated; it cannot restart.";

/// Writes a field that CoreLib's `System.Threading.Thread` declares. A `bool` field is a `u8`.
pub(crate) fn write_thread_field<'gc, V: dotnet_value::layout::PrimitiveFieldType>(
    thread: ObjectRef<'gc>,
    field: &str,
    value: V,
) {
    thread.as_object(|object| {
        object
            .instance_storage
            .field::<V>(object.description, field)
            .expect("System.Threading.Thread field")
            .write(value);
    });
}

/// Reads a reference that CoreLib's `System.Threading.Thread` declares.
pub(crate) fn read_thread_reference<'gc>(thread: ObjectRef<'gc>, field: &str) -> ObjectRef<'gc> {
    thread.as_object(|object| {
        let slot = object
            .instance_storage
            .field::<ObjectRef<'gc>>(object.description, field)
            .expect("System.Threading.Thread field");
        // SAFETY: F1.GcHandleRooted — the live managed thread retains this object through its
        // traced field in the current VM mutation.
        unsafe { slot.read_reference() }
    })
}

fn read_thread_flag(thread: ObjectRef<'_>, field: &str) -> bool {
    thread.as_object(|object| {
        object
            .instance_storage
            .field::<u8>(object.description, field)
            .expect("System.Threading.Thread field")
            .read()
            != 0
    })
}

/// What the CLR fills in on a new Thread object.
fn initialize_thread_fields(thread: ObjectRef<'_>, id: i32) {
    const NORMAL_PRIORITY: i32 = 2;
    write_thread_field(thread, "_managedThreadId", id);
    write_thread_field(thread, "_priority", NORMAL_PRIORITY);
}

/// Moves the `StartHelper` out of a Thread that is being started.
#[cfg(feature = "multithreading")]
fn take_start_helper<'gc>(thread: ObjectRef<'gc>) -> ObjectRef<'gc> {
    thread.as_object(|object| {
        let field = object
            .instance_storage
            .field::<ObjectRef<'gc>>(object.description, "_startHelper")
            .expect("System.Threading.Thread field");
        // SAFETY: F1.GcHandleRooted — the live thread retains the helper until this
        // mutation reads it. Clearing the slot adds no edge requiring a write barrier.
        let helper = unsafe { field.read_reference() };
        // SAFETY: F1.GcHandleRooted — null introduces no reference or owner lifetime.
        unsafe { field.write_reference(ObjectRef(None)) };
        helper
    })
}

impl<'a, 'gc> dotnet_intrinsics_threading::ManagedThreadHost<'gc> for VesContext<'a, 'gc> {
    fn threading_current_thread(&mut self, thread_type: TypeDescription) -> StepResult {
        let thread = match self.local.managed_threads.current() {
            Some(thread) => thread,
            None => {
                let object = dotnet_vm_ops::vm_try!(self.new_object(thread_type));
                let thread = ObjectRef::new(self.gc, HeapStorage::Obj(Box::new(object)));
                self.register_new_object(&thread);
                self.local.managed_threads.set_current(thread);
                #[cfg(feature = "multithreading")]
                self.shared.workers.register_managed_thread(
                    thread.as_ptr().unwrap(),
                    crate::threading::workers::ManagedThreadMetadata {
                        id: self.local.managed_threads.current_id(),
                        started: true,
                        background: self.parked_finalizer_caller.is_some(),
                        completion_index: None,
                        retained: StdArc::new(AtomicBool::new(true)),
                        control: self.local.managed_threads.control(),
                    },
                );
                initialize_thread_fields(thread, self.local.managed_threads.current_id());
                thread
            }
        };
        self.push_obj(thread);
        StepResult::Continue
    }

    fn threading_initialize_thread(&mut self, thread: ObjectRef<'gc>) -> StepResult {
        #[cfg(not(feature = "multithreading"))]
        {
            let _ = thread;
            self.throw_by_name_with_message(
                "System.PlatformNotSupportedException",
                "Managed Thread(ThreadStart) requires the multithreading feature.",
            )
        }
        #[cfg(feature = "multithreading")]
        {
            let retained = StdArc::new(AtomicBool::new(true));
            self.local.managed_threads.records_write().insert(
                thread,
                crate::threading::local::ManagedThreadRecord::new(
                    ObjectRef(None),
                    retained.clone(),
                ),
            );
            let id = crate::threading::local::next_managed_id();
            self.shared.workers.register_managed_thread(
                thread.as_ptr().expect("Thread constructor receiver"),
                crate::threading::workers::ManagedThreadMetadata {
                    id,
                    started: false,
                    background: false,
                    completion_index: None,
                    retained,
                    control: Default::default(),
                },
            );
            initialize_thread_fields(thread, id);
            StepResult::Continue
        }
    }

    fn threading_start_managed_thread(&mut self, thread: ObjectRef<'gc>) -> StepResult {
        #[cfg(not(feature = "multithreading"))]
        {
            // Only the entry and finalizer threads have Thread objects here.
            let _ = thread;
            self.throw_by_name_with_message(
                "System.Threading.ThreadStateException",
                THREAD_NOT_STARTABLE,
            )
        }
        #[cfg(feature = "multithreading")]
        {
            let ptr = thread.as_ptr().expect("Thread.StartCore receiver");
            let Some(metadata) = self.shared.workers.begin_managed_thread(ptr) else {
                return self.throw_by_name_with_message(
                    "System.Threading.ThreadStateException",
                    THREAD_NOT_STARTABLE,
                );
            };
            let helper_type = dotnet_vm_ops::vm_try!(
                self.loader()
                    .corlib_type("System.Threading.Thread+StartHelper")
            );
            let run = helper_type
                .definition()
                .methods
                .iter()
                .position(|method| method.name == "Run")
                .expect("Thread.StartHelper.Run");
            let run = MethodDescription::new(
                helper_type,
                GenericLookup::default(),
                MethodMemberIndex::Method(run),
            );
            // From here on the helper is the worker's: a later call must find none, as on the
            // CLR. This arena's record roots it until the worker completes.
            let start_helper = take_start_helper(thread);
            self.local
                .managed_threads
                .records_write()
                .entry(thread)
                .or_insert_with(|| {
                    crate::threading::local::ManagedThreadRecord::new(
                        ObjectRef(None),
                        metadata.retained.clone(),
                    )
                })
                .start_helper = start_helper;
            crate::threading::spawn_thread_start(
                self.shared.clone(),
                run,
                GenericLookup::default(),
                crate::threading::local::WorkerStart {
                    thread: ptr,
                    start_helper: start_helper.as_ptr().expect("unstarted Thread's helper"),
                    id: metadata.id,
                    retained: metadata.retained,
                    control: metadata.control,
                },
            )
            .expect("multithreaded worker spawn");
            StepResult::Continue
        }
    }

    fn threading_state(&mut self, thread: ObjectRef<'gc>) -> StepResult {
        if thread.0.is_none() {
            return self.throw_by_name_with_message(
                "System.NullReferenceException",
                dotnet_vm_ops::NULL_REF_MSG,
            );
        }
        // System.Threading.ThreadState
        const BACKGROUND: i32 = 4;
        const UNSTARTED: i32 = 8;
        const STOPPED: i32 = 16;
        const WAIT_SLEEP_JOIN: i32 = 32;
        #[cfg(feature = "multithreading")]
        let state = {
            use crate::threading::workers::ThreadPhase;
            let workers = &self.shared.workers;
            let ptr = thread.as_ptr().unwrap();
            workers
                .managed_thread(ptr)
                .zip(workers.thread_phase(ptr))
                .map(|(metadata, phase)| {
                    let background = if metadata.background { BACKGROUND } else { 0 };
                    match phase {
                        ThreadPhase::Unstarted => UNSTARTED | background,
                        ThreadPhase::Running if metadata.control.is_waiting() => {
                            WAIT_SLEEP_JOIN | background
                        }
                        ThreadPhase::Running => background,
                        ThreadPhase::Stopped => STOPPED,
                    }
                })
        };
        #[cfg(not(feature = "multithreading"))]
        let state = {
            let _ = (UNSTARTED, STOPPED);
            let threads = &self.local.managed_threads;
            threads
                .control_for(thread)
                .zip(threads.background_for(thread, None))
                .map(|(control, background)| {
                    (if control.is_waiting() {
                        WAIT_SLEEP_JOIN
                    } else {
                        0
                    }) | if background { BACKGROUND } else { 0 }
                })
        };
        match state {
            Some(state) => {
                self.push_i32(state);
                StepResult::Continue
            }
            None => self.throw_by_name_with_message(
                "System.Threading.ThreadStateException",
                "Unknown managed thread.",
            ),
        }
    }

    fn threading_interrupt(&mut self, thread: ObjectRef<'gc>) -> StepResult {
        if thread.0.is_none() {
            return self.throw_by_name_with_message(
                "System.NullReferenceException",
                dotnet_vm_ops::NULL_REF_MSG,
            );
        }
        #[cfg(feature = "multithreading")]
        let control = self
            .shared
            .workers
            .managed_thread(thread.as_ptr().unwrap())
            .map(|metadata| metadata.control);
        #[cfg(not(feature = "multithreading"))]
        let control = self.local.managed_threads.control_for(thread);
        match control {
            Some(control) => {
                control.interrupt();
                StepResult::Continue
            }
            None => self.throw_by_name_with_message(
                "System.Threading.ThreadStateException",
                "Unknown managed thread.",
            ),
        }
    }

    fn threading_set_priority(&mut self, thread: ObjectRef<'gc>, priority: i32) -> StepResult {
        if thread.0.is_none() {
            return self.throw_by_name_with_message(
                "System.NullReferenceException",
                dotnet_vm_ops::NULL_REF_MSG,
            );
        }
        if read_thread_flag(thread, "_isDead") {
            return self.throw_by_name_with_message(
                "System.Threading.ThreadStateException",
                "Thread is dead; priority cannot be accessed.",
            );
        }
        // Lowest to Highest.
        if !(0..=4).contains(&priority) {
            return self.throw_by_name_with_message(
                "System.ArgumentOutOfRangeException",
                "Value of flags is invalid.",
            );
        }
        // The CLR does not pass it to the OS on Linux either; the getter reads it back.
        write_thread_field(thread, "_priority", priority);
        write_thread_field(thread, "_mayNeedResetForThreadPool", 1_u8);
        StepResult::Continue
    }

    fn threading_managed_id(&mut self, thread: ObjectRef<'gc>) -> StepResult {
        if thread.0.is_none() {
            return self.throw_by_name_with_message(
                "System.NullReferenceException",
                dotnet_vm_ops::NULL_REF_MSG,
            );
        }
        if self.local.managed_threads.current() == Some(thread) {
            self.push_i32(self.local.managed_threads.current_id());
            return StepResult::Continue;
        }
        #[cfg(not(feature = "multithreading"))]
        if let Some(id) = self.local.managed_threads.id_for(thread) {
            self.push_i32(id);
            return StepResult::Continue;
        }
        #[cfg(feature = "multithreading")]
        if let Some(metadata) = self.shared.workers.managed_thread(thread.as_ptr().unwrap()) {
            self.push_i32(metadata.id);
            return StepResult::Continue;
        }
        self.throw_by_name_with_message(
            "System.Threading.ThreadStateException",
            "Unknown managed thread.",
        )
    }

    fn threading_background(&mut self, thread: ObjectRef<'gc>, value: Option<bool>) -> StepResult {
        if thread.0.is_none() {
            return self.throw_by_name_with_message(
                "System.NullReferenceException",
                dotnet_vm_ops::NULL_REF_MSG,
            );
        }
        if read_thread_flag(thread, "_isDead") {
            return self.throw_by_name_with_message(
                "System.Threading.ThreadStateException",
                "Thread is dead; state cannot be accessed.",
            );
        }
        if value == Some(false) {
            write_thread_field(thread, "_mayNeedResetForThreadPool", 1_u8);
        }
        #[cfg(feature = "multithreading")]
        {
            let ptr = thread.as_ptr().unwrap();
            if let Some(value) = value {
                if self.shared.workers.set_background(ptr, value) {
                    return StepResult::Continue;
                }
            } else if let Some(metadata) = self.shared.workers.managed_thread(ptr) {
                self.push_i32(i32::from(metadata.background));
                return StepResult::Continue;
            }
        }
        #[cfg(not(feature = "multithreading"))]
        if let Some(background) = self.local.managed_threads.background_for(thread, value) {
            if value.is_none() {
                self.push_i32(i32::from(background));
            }
            return StepResult::Continue;
        }
        self.throw_by_name_with_message(
            "System.Threading.ThreadStateException",
            "Unknown managed thread.",
        )
    }
}

impl<'a, 'gc> dotnet_intrinsics_threading::PoolHost<'gc> for VesContext<'a, 'gc> {
    #[cfg(feature = "multithreading")]
    fn pool_request(&mut self) -> StepResult {
        let spawn = self.shared.pool.request();
        if spawn {
            let corlib = self
                .loader()
                .corlib_wkt(WellKnown::Object)
                .expect("CoreLib Object")
                .resolution;
            let resolve = |type_name: &str, method_name: &str| -> Option<MethodDescription> {
                let (index, _) = corlib
                    .definition()
                    .enumerate_type_definitions()
                    .find(|(_, ty)| ty.type_name() == type_name)?;
                let ty = TypeDescription::new(corlib, index);
                let index = ty
                    .definition()
                    .methods
                    .iter()
                    .position(|m| m.name == method_name)
                    .map(MethodMemberIndex::Method)
                    .or_else(|| {
                        ty.definition()
                            .properties
                            .iter()
                            .position(|p| p.setter.as_ref().is_some_and(|m| m.name == method_name))
                            .map(MethodMemberIndex::PropertySetter)
                    })?;
                Some(MethodDescription::new(ty, GenericLookup::default(), index))
            };
            let Some(dispatch) = resolve("System.Threading.ThreadPoolWorkQueue", "Dispatch") else {
                return StepResult::Error(
                    ExecutionError::InternalError("CoreLib pool dispatcher not found".into())
                        .into(),
                );
            };
            // The worker discards the result: `bool` through .NET 10, the `DispatchResult` enum
            // from .NET 11.
            let signature = dispatch.signature();
            if signature.instance
                || !signature.parameters.is_empty()
                || !matches!(
                    &signature.return_type.1,
                    Some(dotnetdll::prelude::ParameterType::Value(MethodType::Base(base)))
                        if matches!(
                            base.as_ref(),
                            dotnetdll::prelude::BaseType::Boolean
                                | dotnetdll::prelude::BaseType::Type {
                                    value_kind: Some(dotnetdll::prelude::ValueKind::ValueType),
                                    ..
                                }
                        )
                )
            {
                return StepResult::Error(
                    ExecutionError::InternalError(
                        "CoreLib pool dispatcher has unexpected signature".into(),
                    )
                    .into(),
                );
            }
            let Some(setter) = resolve("System.Threading.Thread", "set_IsThreadPoolThread") else {
                return StepResult::Error(
                    ExecutionError::InternalError("CoreLib pool-thread setter not found".into())
                        .into(),
                );
            };
            let signature = setter.signature();
            if !signature.instance
                || signature.parameters.len() != 1
                || signature.return_type.1.is_some()
                || !matches!(&signature.parameters[0].1,
                    dotnetdll::prelude::ParameterType::Value(MethodType::Base(base))
                        if matches!(base.as_ref(), dotnetdll::prelude::BaseType::Boolean))
            {
                return StepResult::Error(
                    ExecutionError::InternalError(
                        "CoreLib pool-thread setter has unexpected signature".into(),
                    )
                    .into(),
                );
            }
            let shared = self.shared.clone();
            let worker_shared = shared.clone();
            shared.workers.spawn_pool_owner(move |running| {
                let fatal_shared = worker_shared.clone();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::Executor::run_pool_worker(worker_shared, dispatch, setter, running);
                }));
                if let Err(panic) = result {
                    fatal_shared.report_worker_error(
                        ExecutionError::InternalError("ThreadPool worker panicked".into()).into(),
                    );
                    std::panic::resume_unwind(panic);
                }
            });
        }
        StepResult::Continue
    }
    #[cfg(not(feature = "multithreading"))]
    fn pool_request(&mut self) -> StepResult {
        self.shared.pool.request();
        StepResult::Continue
    }
    fn pool_placeholder(&mut self) -> StepResult {
        let ty = self
            .loader()
            .corlib_wkt(WellKnown::Object)
            .expect("CoreLib Object");
        let object = dotnet_vm_ops::vm_try!(self.new_object(ty));
        let candidate = ObjectRef::new(self.gc, HeapStorage::Obj(Box::new(object)));
        self.register_new_object(&candidate);
        let placeholder = self.shared.statics.pool_placeholder(self.gc, candidate);
        self.push_obj(placeholder);
        StepResult::Continue
    }
    fn pool_complete(&self) {
        self.shared.pool.completed();
    }
    fn pool_completed_count(&self) -> i64 {
        self.shared.pool.completed_count()
    }
    fn pool_worker_count(&self) -> i32 {
        self.shared.pool.worker_count()
    }
    fn pool_set_min(&self, worker: i32, io: i32) -> bool {
        self.shared.pool.set_min(worker, io)
    }
    fn pool_set_max(&self, worker: i32, io: i32) -> bool {
        self.shared.pool.set_max(worker, io)
    }
    fn pool_min(&self) -> (i32, i32) {
        self.shared.pool.min()
    }
    fn pool_max(&self) -> (i32, i32) {
        self.shared.pool.max()
    }
    fn pool_available(&self) -> (i32, i32) {
        self.shared.pool.available()
    }
}

impl<'a, 'gc> dotnet_intrinsics_unsafe::UnsafeIntrinsicHost<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn unsafe_check_read_safety(
        &self,
        result_layout: &dotnet_value::layout::LayoutManager,
        src_layout: Option<dotnet_value::layout::LayoutRef<'_>>,
        src_ptr_offset: usize,
    ) -> Result<(), dotnet_types::error::MemoryAccessError> {
        dotnet_runtime_memory::check_read_safety(result_layout, src_layout, src_ptr_offset)
    }

    #[inline]
    fn unsafe_lookup_owner_layout_and_base(
        &self,
        ptr: *mut u8,
        origin: &dotnet_value::pointer::PointerOrigin<'gc>,
    ) -> (Option<dotnet_value::layout::OwnerLayout>, Option<usize>) {
        let memory =
            dotnet_runtime_memory::RawMemoryAccess::new(&self.local.heap, self.transfer_permit());
        let owner = match origin {
            dotnet_value::pointer::PointerOrigin::Heap(o) => Some(*o),
            _ => self.local.heap.find_object(ptr.addr()),
        };

        if let Some(owner) = owner {
            let layout = memory
                .get_layout_from_owner(dotnet_runtime_memory::MemoryOwner::Local(owner))
                .expect("local owner cannot fail arena lease acquisition");
            let (base, _) = memory.get_storage_base(owner);
            let base_addr = if base.is_null() {
                None
            } else {
                Some(base.addr())
            };
            (layout, base_addr)
        } else {
            (None, None)
        }
    }

    #[inline]
    fn unsafe_get_last_pinvoke_error(&self) -> i32 {
        self.local.pinvoke_last_error
    }

    #[inline]
    fn unsafe_set_last_pinvoke_error(&mut self, value: i32) {
        self.local.pinvoke_last_error = value;
    }

    #[inline]
    fn unsafe_resolve_runtime_type(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<ConcreteType, ExecutionError> {
        Ok(self
            .resolve_runtime_type(obj)?
            .to_concrete(self.loader().as_ref()))
    }
}

impl<'a, 'gc> VesInternals<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn branch(&mut self, target: usize) {
        crate::vm_trace_branch!(self, "BR", target, true);
        self.frame_stack.branch(target);
    }

    #[inline]
    fn conditional_branch(&mut self, condition: bool, target: usize) -> bool {
        crate::vm_trace_branch!(self, "BR_COND", target, condition);
        self.frame_stack.conditional_branch(condition, target)
    }

    #[inline]
    fn increment_ip(&mut self) {
        self.frame_stack.increment_ip();
    }

    #[inline]
    fn state(&self) -> &MethodState {
        self.frame_stack.state()
    }

    #[inline]
    fn state_mut(&mut self) -> &mut MethodState {
        self.frame_stack.state_mut()
    }

    #[inline]
    fn exception_mode(&self) -> &dotnet_vm_data::ExceptionState<'gc> {
        self.exception_mode
    }

    #[inline]
    fn exception_mode_mut(&mut self) -> &mut dotnet_vm_data::ExceptionState<'gc> {
        self.exception_mode
    }

    fn current_intrinsic(&self) -> Option<MethodDescription> {
        self.current_intrinsic.as_ref().map(|m| m.0.clone())
    }

    #[inline]
    fn set_current_intrinsic(&mut self, method: Option<MethodDescription>) {
        *self.current_intrinsic = method.map(crate::CollectableMethodDescription);
    }

    fn native_boundaries(
        &self,
    ) -> Vec<(
        dotnet_vm_data::FrameAddress,
        dotnet_vm_data::NativeId,
        MethodDescription,
        usize,
    )> {
        self.call_state
            .native
            .iter()
            .map(|work| {
                (
                    work.caller_frame,
                    work.id,
                    work.method.0.clone(),
                    work.caller_ip,
                )
            })
            .collect()
    }

    fn native_capture_at(
        &self,
        caller: dotnet_vm_data::FrameAddress,
    ) -> Option<dotnet_vm_data::NativeReturnDestination> {
        self.call_state.native.iter().rev().find_map(|work| {
            if work.caller_frame != caller {
                return None;
            }
            let NativeActivity::Calling(pending) = &work.activity else {
                return None;
            };
            (pending.ambient_exception.is_some()
                && pending.destination.segment == caller.segment
                && pending.destination.id == work.id)
                .then_some(pending.destination)
        })
    }

    fn capture_native_exception(
        &mut self,
        destination: dotnet_vm_data::NativeReturnDestination,
        exception: ObjectRef<'gc>,
    ) -> Result<(), dotnet_types::error::VmError> {
        self.deliver_native_exception(destination, exception)
    }

    fn unwind_native_at(&mut self, caller: dotnet_vm_data::FrameAddress) {
        self.unwind_native_at(caller);
    }

    fn suspend_for_filter(&mut self, filter: dotnet_vm_data::FilterState<'gc>) {
        let frame_index = filter.handler.frame_index;
        let first = self
            .call_state
            .native
            .iter()
            .position(|work| work.caller_depth > frame_index)
            .unwrap_or(self.call_state.native.len());
        let segment = self.call_state.native.split_off(first);
        self.call_state.suspended_native.push(segment);
        self.frame_stack
            .suspend_for_filter(filter, self.evaluation_stack, self.handler_unwinds);
    }

    fn resume_from_filter(&mut self) -> dotnet_vm_data::FilterState<'gc> {
        let filter = self
            .frame_stack
            .resume_from_filter(self.evaluation_stack, self.handler_unwinds);
        let base = filter.handler.frame_index + 1;
        let segment = self
            .call_state
            .suspended_native
            .pop()
            .expect("native suspension underflow");
        assert!(
            self.call_state
                .native
                .last()
                .is_none_or(|work| { work.caller_depth < base }),
            "filter native call still active on restore"
        );
        self.call_state.native.extend(segment);
        filter
    }

    #[inline]
    fn unwind_frame(&mut self) -> Option<dotnet_vm_data::ThreadContexts<'gc>> {
        self.unwind_frame()
    }

    fn fault_task(
        &mut self,
        exception: ObjectRef<'gc>,
    ) -> Result<(), dotnet_types::error::VmError> {
        self.fault_task(exception)
    }

    fn restore_contexts_for_unwind(
        &mut self,
        contexts: dotnet_vm_data::ThreadContexts<'gc>,
    ) -> Result<(), dotnet_types::error::VmError> {
        self.restore_contexts_for_unwind(contexts)
    }

    fn notify_unhandled(
        &mut self,
        exception: ObjectRef<'gc>,
    ) -> Result<bool, dotnet_types::error::VmError> {
        self.notify_unhandled(exception)
    }

    #[inline]
    fn evaluation_stack_mut(&mut self) -> &mut dotnet_vm_data::EvaluationStack<'gc> {
        self.evaluation_stack
    }

    #[inline]
    fn frame_stack(&self) -> &dotnet_vm_data::FrameStack<'gc> {
        self.frame_stack
    }

    #[inline]
    fn frame_stack_mut(&mut self) -> &mut dotnet_vm_data::FrameStack<'gc> {
        self.frame_stack
    }

    #[inline]
    fn discard_handler_unwinds_from(&mut self, frame_index: usize) {
        VesContext::discard_handler_unwinds_from(self, frame_index)
    }

    fn resume_handler_unwind(
        &mut self,
        destination: Option<(usize, usize)>,
    ) -> Option<dotnet_vm_data::UnwindState<'gc>> {
        VesContext::resume_handler_unwind(self, destination)
    }
}

impl<'a, 'gc> VesBaseOps for VesContext<'a, 'gc> {
    #[inline]
    fn tracer_enabled(&self) -> bool {
        VesContext::tracer_enabled(self)
    }

    #[inline]
    fn tracer(&self) -> &Tracer {
        VesContext::tracer(self)
    }

    #[inline]
    fn indent(&self) -> usize {
        VesContext::indent(self)
    }
}

impl<'a, 'gc> ExceptionContext<'gc> for VesContext<'a, 'gc> {}

impl<'a, 'gc> PInvokeContext<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn pin_object(&mut self, object: ObjectRef<'gc>) {
        VesContext::pin_object(self, object)
    }

    #[inline]
    fn unpin_object(&mut self, object: ObjectRef<'gc>) {
        VesContext::unpin_object(self, object)
    }
}

impl<'a, 'gc> VesOps<'gc> for VesContext<'a, 'gc> {
    #[cfg(test)]
    fn run(&mut self) -> crate::dispatch::DriverOutcome {
        crate::dispatch::drive_segment::<false, _>(self, self.gc)
    }

    #[inline]
    fn handle_return(&mut self) -> StepResult {
        self.handle_return()
    }

    #[inline]
    fn handle_exception(&mut self) -> StepResult {
        self.handle_exception()
    }
}

impl<'a, 'gc> VesContext<'a, 'gc> {
    pub(crate) fn prepare_pending_finalizer(
        &mut self,
    ) -> Result<
        Option<(ObjectRef<'gc>, crate::MethodInfo<'static>, GenericLookup)>,
        crate::error::VmError,
    > {
        let _gc = self.gc;
        if self.local.heap.processing_finalizer.get() {
            return Ok(None);
        }
        let instance = self.local.heap.pending_finalization.borrow_mut().pop();

        if let Some(instance) = instance {
            self.local.heap.processing_finalizer.set(true);

            if self.tracer_enabled() {
                let ptr = instance
                    .0
                    .expect("finalization queue only ever holds non-null object references");
                let obj_type = match &ptr.borrow().storage {
                    HeapStorage::Obj(o) => o.description,
                    _ => unreachable!(),
                };
                let type_name = format!("{:?}", obj_type);
                let addr = gc_arena::Gc::as_ptr(ptr).addr();
                self.shared
                    .tracer
                    .trace_gc_finalization(self.indent(), &type_name, addr);
            }

            let finalizer_data: Option<(MethodDescription, GenericLookup)> = instance
                .as_heap_storage(|storage| {
                    if let HeapStorage::Obj(o) = storage {
                        let obj_type = o.description;
                        let generics = o.generics.clone();
                        let object_type = self
                            .shared
                            .loader
                            .corlib_wkt(WellKnown::Object)
                            .expect("System.Object must exist in corlib");
                        let method_desc = object_type
                            .definition()
                            .methods
                            .iter()
                            .enumerate()
                            .find_map(|(i, m)| {
                                if !m.virtual_member || m.name != "Finalize" {
                                    return None;
                                }
                                let d = MethodDescription::new(
                                    object_type,
                                    GenericLookup::default(),
                                    MethodMemberIndex::Method(i),
                                );
                                d.signature().parameters.is_empty().then_some(d)
                            })
                            .expect("System.Object::Finalize not found");

                        Some((
                            self.resolver()
                                .resolve_virtual_method(method_desc, obj_type, &generics)
                                .expect("Failed to resolve finalizer"),
                            generics,
                        ))
                    } else {
                        None
                    }
                });

            let Some((finalizer, generics)) = finalizer_data else {
                self.local.heap.processing_finalizer.set(false);
                return Ok(None);
            };

            let method_info =
                self.shared
                    .caches
                    .get_method_info(finalizer, &generics, self.shared.clone())?;
            return Ok(Some((instance, method_info, generics)));
        }

        Ok(None)
    }
}
