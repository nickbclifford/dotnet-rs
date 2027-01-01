#[cfg(feature = "multithreading")]
use crate::StepResult;
use crate::{
    dispatch::{DriverOutcome, ExecutionEngine, FinalizerAdmission},
    error::{ExecutionError, VmError},
    gc::coordinator::*,
    process::ProcessEnd,
    stack::{
        CallStack, GCArena,
        native_effects::{ParkRecheck, ParkTicket},
        ops::VmCallOps,
    },
    state::{ArenaLocalState, SharedGlobalState},
    threading::{ThreadManagerOps, local::next_managed_id},
    wake::{WakeEndpoint, WakeSubscription, WakeTicket},
};
use dotnet_metrics::{CacheStats, RuntimeMetricsSnapshot};
use dotnet_tracer::Tracer;
#[cfg(not(feature = "fuzzing"))]
use dotnet_types::WellKnown;
use dotnet_types::members::MethodDescription;
use dotnet_utils::{
    ArenaId,
    gc::GCHandle,
    sync::{Arc, Ordering},
};
use dotnet_value::StackValue;
#[cfg(feature = "multithreading")]
use dotnet_value::object::ObjectPtr;
#[cfg(any(not(feature = "fuzzing"), feature = "multithreading"))]
use dotnet_value::object::ObjectRef;
#[cfg(not(feature = "fuzzing"))]
use dotnet_value::{object::HeapStorage, string::CLRString};
use dotnet_vm_data::ManagedException;
#[cfg(not(feature = "fuzzing"))]
use dotnet_vm_ops::{LoaderOps, MemoryOps};
use dotnetdll::prelude::{BaseType, MethodType, ParameterType};
#[cfg(feature = "multithreading")]
use std::sync::atomic::Ordering as StdOrdering;

#[cfg(feature = "multithreading")]
use crate::{
    gc::arena::ArenaOwner,
    threading::{local::NO_MANAGED_ID, native::OwnThread, workers::WorkerRole},
};

#[cfg(test)]
thread_local! {
    pub(crate) static WAIT_TEST_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = std::cell::RefCell::new(None);
}

#[cfg(test)]
type NativeCallTestHook = Box<dyn FnMut(&mut Executor, &mut dotnet_pinvoke::NativeCall)>;
#[cfg(test)]
thread_local! {
    /// Runs in place of every native function this thread calls.
    pub(crate) static NATIVE_CALL_TEST_HOOK: std::cell::Cell<Option<NativeCallTestHook>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(all(test, feature = "multithreading"))]
type WorkerStartTestHook = Box<dyn FnOnce(&mut Executor) -> ExecutorResult>;
#[cfg(all(test, feature = "multithreading"))]
type PoolDispatchTestHook = Box<dyn FnMut()>;
#[cfg(all(test, feature = "multithreading"))]
type RetiredQuiescenceTestHook = Box<dyn FnMut(bool)>;

// Inject an early worker failure with live state before the common teardown.
#[cfg(all(test, feature = "multithreading"))]
thread_local! {
    static WORKER_START_TEST_HOOK: std::cell::RefCell<Option<WorkerStartTestHook>> = std::cell::RefCell::new(None);
    pub(crate) static POOL_DISPATCH_TEST_HOOK: std::cell::RefCell<Option<PoolDispatchTestHook>> = std::cell::RefCell::new(None);
    static RETIRED_QUIESCENCE_TEST_HOOK: std::cell::RefCell<Option<RetiredQuiescenceTestHook>> = std::cell::RefCell::new(None);
}

#[cfg(all(test, feature = "multithreading"))]
fn pool_dispatch_test_hook() {
    POOL_DISPATCH_TEST_HOOK.with(|hook| {
        if let Some(callback) = hook.borrow_mut().as_mut() {
            callback();
        }
    });
}

// Declared after the executor, so unwinding closes its managed owner before the
// executor unregisters and before the registry publishes a panic outcome.
#[cfg(feature = "multithreading")]
struct ManagedThreadStaticsGuard {
    shared: Arc<SharedGlobalState>,
    owner: u64,
}

#[cfg(feature = "multithreading")]
impl Drop for ManagedThreadStaticsGuard {
    fn drop(&mut self) {
        self.shared.statics.close_thread(self.owner);
    }
}

enum ParkState {
    BeforeSleep { ticket: ParkTicket, observed: u64 },
    Recheck(ParkRecheck),
}

enum SchedulerTurn {
    Drive(DriverOutcome),
    Sleep(ParkTicket, u64),
    FinalizersComplete,
}

/// Thread-affine execution owner. Neither Executor nor its extracted arena
/// guard may be sent to or shared with another OS thread.
pub struct Executor {
    _affinity: std::marker::PhantomData<std::rc::Rc<()>>,
    #[cfg(feature = "multithreading")]
    owner: ArenaOwner,
    #[cfg(feature = "multithreading")]
    own_thread: OwnThread,
    shared: Arc<SharedGlobalState>,
    /// Thread ID for this executor
    thread_id: ArenaId,
    registered: bool,
    /// Keeps this OS thread sampled by the VM profiler while any executor on it lives.
    /// Zero-sized unless `dotnet-profiler` records.
    _profiling: dotnet_profiler::ThreadRegistration,
    wake: Arc<WakeEndpoint>,
    wake_subscriptions: Vec<WakeSubscription>,
    /// Whether the entry method's return value replaces `Environment.ExitCode`. A `void` one
    /// leaves the exit code to guest code.
    entry_returns_exit_code: bool,
    /// Owner-held registration; moved into `ArenaGuard` by `extract_arena`.
    #[cfg(feature = "multithreading")]
    registration: std::cell::RefCell<Option<dotnet_utils::gc::ArenaRegistration>>,
    #[cfg(not(feature = "multithreading"))]
    arena: Box<GCArena>,
    #[cfg(feature = "fuzzing")]
    pub instruction_budget: Option<u64>,
    #[cfg(not(feature = "multithreading"))]
    gc_tick_counter: u32,
    #[cfg(feature = "multithreading")]
    reap_tick_counter: u8,
}

#[derive(Clone, Debug)]
pub enum ExecutorResult {
    Exited(u8),
    Threw(ManagedException),
    Error(VmError),
}

impl std::fmt::Display for ExecutorResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecutorResult::Exited(code) => write!(f, "Exited with code {}", code),
            ExecutorResult::Threw(exc) => write!(f, "{}", exc),
            ExecutorResult::Error(err) => write!(f, "Internal VM Error: {}", err),
        }
    }
}

impl Executor {
    #[cfg(feature = "fuzzing")]
    fn fuzzing_default_entrypoint_arg<'gc>(
        parameter: &ParameterType<MethodType>,
    ) -> StackValue<'gc> {
        match parameter {
            ParameterType::Value(MethodType::Base(base_type)) => match base_type.as_ref() {
                BaseType::Boolean
                | BaseType::Char
                | BaseType::Int8
                | BaseType::UInt8
                | BaseType::Int16
                | BaseType::UInt16
                | BaseType::Int32
                | BaseType::UInt32 => StackValue::Int32(0),
                BaseType::Int64 | BaseType::UInt64 => StackValue::Int64(0),
                BaseType::Float32 | BaseType::Float64 => StackValue::NativeFloat(0.0),
                BaseType::IntPtr
                | BaseType::UIntPtr
                | BaseType::FunctionPointer(_)
                | BaseType::ValuePointer(_, _) => StackValue::NativeInt(0),
                BaseType::Object
                | BaseType::String
                | BaseType::Array(_, _)
                | BaseType::Vector(_, _)
                | BaseType::Type { .. } => StackValue::null(),
            },
            _ => StackValue::null(),
        }
    }

    #[cfg(feature = "multithreading")]
    fn thread_arena_not_initialized_error() -> VmError {
        VmError::Execution(ExecutionError::InternalError(
            "Thread arena not initialized".into(),
        ))
    }

    fn with_arena<R>(&mut self, f: impl FnOnce(&mut GCArena) -> R) -> Result<R, VmError> {
        #[cfg(feature = "multithreading")]
        {
            self.owner.with(|arena| {
                Ok(f(
                    arena.ok_or_else(Self::thread_arena_not_initialized_error)?
                ))
            })
        }
        #[cfg(not(feature = "multithreading"))]
        {
            Ok(f(&mut self.arena))
        }
    }

    fn with_arena_ref<R>(&self, f: impl FnOnce(&GCArena) -> R) -> Result<R, VmError> {
        #[cfg(feature = "multithreading")]
        {
            self.owner.with(|arena| {
                Ok(f(
                    arena.ok_or_else(Self::thread_arena_not_initialized_error)?
                ))
            })
        }
        #[cfg(not(feature = "multithreading"))]
        {
            Ok(f(&self.arena))
        }
    }

    fn collection_check(&mut self) -> Result<(bool, bool), VmError> {
        self.with_arena(|arena| {
            arena.mutate(|_, c| {
                let full_collect = if c.stack.local.heap.needs_full_collect.get() {
                    c.stack.local.heap.needs_full_collect.set(false);
                    true
                } else {
                    false
                };

                #[cfg(feature = "multithreading")]
                {
                    let collection_requested =
                        full_collect || c.stack.arena.needs_collection().load(Ordering::Acquire);
                    (full_collect, collection_requested)
                }

                #[cfg(not(feature = "multithreading"))]
                {
                    (full_collect, full_collect)
                }
            })
        })
    }

    pub fn tracer_enabled(&self) -> bool {
        self.shared.tracer_enabled.load(Ordering::Relaxed)
    }

    pub fn tracer(&self) -> &Tracer {
        &self.shared.tracer
    }

    pub fn indent(&self) -> usize {
        0
    }

    pub fn get_cache_stats(&self) -> CacheStats {
        self.shared.get_cache_stats()
    }

    pub fn get_runtime_metrics_snapshot(&self) -> RuntimeMetricsSnapshot {
        self.shared.get_runtime_metrics_snapshot()
    }

    pub fn new(shared: Arc<SharedGlobalState>) -> Self {
        Self::with_managed_id(shared, next_managed_id())
    }

    fn with_managed_id(shared: Arc<SharedGlobalState>, managed_id: i32) -> Self {
        #[cfg(feature = "multithreading")]
        let owner = {
            let owner = ArenaOwner::reserve();
            #[cfg(test)]
            ownership_checkpoint("reservation");
            owner
        };
        let wake = Arc::new(WakeEndpoint::new());
        let shared_clone = Arc::clone(&shared);
        let arena_wake = Arc::clone(&wake);
        let arena = Box::new(GCArena::new(|_| {
            let local = ArenaLocalState::with_wake(arena_wake, managed_id);
            ExecutionEngine::new(CallStack::new(shared_clone, local))
        }));

        let wake_subscriptions = {
            let subscriptions = vec![
                shared.subscribe_abort_wake(&wake),
                shared.subscribe_finalizer_work_wake(&wake),
                shared.thread_manager.subscribe_wake(&wake),
            ];
            #[cfg(feature = "multithreading")]
            let subscriptions = {
                let mut subscriptions = subscriptions;
                subscriptions.push(shared.canonical.subscribe_settled(&wake));
                subscriptions.push(shared.finalizers.subscribe_wake(&wake));
                subscriptions.push(shared.pool.subscribe_wake(&wake));
                let worker_wake = Arc::clone(&wake);
                subscriptions.push(shared.workers.subscribe_wake(Arc::new(move || {
                    worker_wake.notify();
                })));
                subscriptions
            };
            subscriptions
        };

        // Install every always-relevant control subscription before publication in the mutator
        // registry. The first scheduler probe can therefore pair an already-current predicate
        // with its endpoint sequence without a registration gap.
        let thread_id = shared.thread_manager.register_thread();

        #[cfg(feature = "multithreading")]
        owner.install(arena);

        let mut executor = Self {
            _affinity: std::marker::PhantomData,
            #[cfg(feature = "multithreading")]
            own_thread: OwnThread::new(&shared.thread_manager, thread_id),
            shared,
            thread_id,
            registered: true,
            _profiling: dotnet_profiler::register_thread(),
            wake,
            wake_subscriptions,
            #[cfg(feature = "multithreading")]
            owner,
            #[cfg(feature = "multithreading")]
            registration: std::cell::RefCell::new(None),
            #[cfg(not(feature = "multithreading"))]
            arena,
            entry_returns_exit_code: true,
            #[cfg(feature = "fuzzing")]
            instruction_budget: None,
            #[cfg(not(feature = "multithreading"))]
            gc_tick_counter: 0,
            #[cfg(feature = "multithreading")]
            reap_tick_counter: 0,
        };
        // From here all fallible initialization is covered by Executor Drop.
        // No arena pointer has been published yet. Capture the exact registration
        // rather than ever falling back to an ID-only removal.
        #[cfg(feature = "multithreading")]
        let arena_identity = {
            let identity = dotnet_utils::gc::try_acquire_lease(thread_id)
                .expect("new Executor arena registration must be live")
                .identity();
            let registration = dotnet_utils::gc::registration_for_identity(identity)
                .expect("new Executor arena registration must be live");
            *executor.registration.get_mut() = Some(registration);
            executor.owner.bind_identity(identity);
            identity
        };
        #[cfg(feature = "multithreading")]
        {
            let handle = ArenaHandle::new(thread_id);
            executor.shared.gc_coordinator.register_arena(handle);
            #[cfg(test)]
            ownership_checkpoint("construction");
        }
        let shared = Arc::clone(&executor.shared);
        executor
            .with_arena(|arena| {
                arena.mutate_root(|_gc, c| {
                    c.stack.thread_id.set(thread_id);
                    #[cfg(feature = "multithreading")]
                    {
                        c.stack.arena_identity = Some(arena_identity);
                        let stack_arena = ArenaHandle::new(thread_id);
                        shared
                            .gc_coordinator
                            .bind_collection_pressure_flag(&stack_arena);
                        c.stack.arena = stack_arena;
                    }
                    #[cfg(not(feature = "multithreading"))]
                    let _ = &shared;
                })
            })
            .expect("newly installed arena");
        executor
    }

    pub fn entrypoint(&mut self, method: MethodDescription) -> Result<(), VmError> {
        #[cfg(not(feature = "fuzzing"))]
        let argv: Vec<String> = std::env::args().skip(1).collect();
        #[cfg(feature = "bench-instrumentation")]
        let metrics = self.shared.metrics.clone();
        #[cfg(feature = "bench-instrumentation")]
        let _metrics_scope = dotnet_metrics::ActiveRuntimeMetricsGuard::enter(&metrics);
        #[cfg(feature = "memory-validation")]
        let thread_id = self.thread_id;
        self.entry_returns_exit_code = method.signature().return_type.1.is_some();
        self.with_arena(|arena| {
            arena.mutate_root(|gc, c| -> Result<(), VmError> {
                let gc_handle = GCHandle::new(
                    gc,
                    #[cfg(feature = "multithreading")]
                    // SAFETY: F1.GcHandleRooted — `arena_inner_gc` is only used while mutating this thread's
                    // root in the owning arena context.
                    unsafe {
                        c.stack.arena_inner_gc()
                    },
                    #[cfg(feature = "memory-validation")]
                    thread_id,
                );

                let shared = c.stack.shared.clone();
                let info = shared
                    .caches
                    .get_method_info(method, &Default::default(), shared.clone())?;
                let mut ctx = c.ves_context(gc_handle);
                #[cfg(not(feature = "fuzzing"))]
                {
                    assert!(
                        !info.signature.instance,
                        "Entrypoint must be static (ECMA-335 II.15.4.1.2)"
                    );
                    assert!(
                        info.source
                            .parent
                            .definition()
                            .generic_parameters
                            .is_empty(),
                        "Entrypoint cannot be declared on a generic type (ECMA-335 II.15.4.1.2)"
                    );
                    let has_supported_return_type = match &info.signature.return_type.1 {
                        None => true,
                        Some(ParameterType::Value(MethodType::Base(base_type))) => {
                            matches!(base_type.as_ref(), BaseType::Int32 | BaseType::UInt32)
                        }
                        _ => false,
                    };
                    assert!(
                        has_supported_return_type,
                        "Entrypoint return type must be void, int32, or uint32 (ECMA-335 II.15.4.1.2)"
                    );
                }
                let entrypoint_args = match info.signature.parameters.len() {
                    0 => vec![],
                    1 => {
                        let entrypoint_param = &info.signature.parameters[0].1;
                        #[cfg(not(feature = "fuzzing"))]
                        {
                            let accepts_string_array = matches!(
                                entrypoint_param,
                                ParameterType::Value(MethodType::Base(base_type))
                                    if matches!(
                                        base_type.as_ref(),
                                        BaseType::Vector(_, element)
                                            if matches!(
                                                element,
                                                MethodType::Base(element_base)
                                                    if matches!(element_base.as_ref(), BaseType::String)
                                            )
                                    )
                            );
                            assert!(
                                accepts_string_array,
                                "Entrypoint parameter must be a string[] vector (ECMA-335 II.15.4.1.2)"
                            );

                            let string_type = ctx.loader().corlib_wkt(WellKnown::String)?;
                            let mut argv_vector = ctx.new_vector(string_type.into(), argv.len())?;

                            for (arg, chunk) in argv
                                .iter()
                                .zip(argv_vector.get_mut().chunks_exact_mut(ObjectRef::SIZE))
                            {
                                let arg_ref =
                                    ObjectRef::new(gc_handle, HeapStorage::Str(CLRString::from(arg)));
                                ctx.register_new_object(&arg_ref);
                                arg_ref.write(chunk);
                            }

                            let argv_ref = ctx.alloc_vec_ref(gc_handle, argv_vector);
                            vec![StackValue::ObjectRef(argv_ref)]
                        }
                        #[cfg(feature = "fuzzing")]
                        {
                            vec![Self::fuzzing_default_entrypoint_arg(entrypoint_param)]
                        }
                    }
                    #[cfg(not(feature = "fuzzing"))]
                    _ => {
                        return Err(VmError::Execution(ExecutionError::TypeMismatch {
                            expected: "zero parameters or a single string[] parameter at entrypoint",
                            actual: format!("{} parameters", info.signature.parameters.len()).into(),
                        }));
                    }
                    #[cfg(feature = "fuzzing")]
                    _ => info
                        .signature
                        .parameters
                        .iter()
                        .map(|parameter| Self::fuzzing_default_entrypoint_arg(&parameter.1))
                        .collect(),
                };

                ctx.entrypoint_frame(info, Default::default(), entrypoint_args)?;
                Ok(())
            })
        })??;
        Ok(())
    }

    /// Runs an already-resolved managed `ThreadStart` target in a fresh worker executor.
    ///
    /// The test seam accepts owned resolution metadata and no managed references.
    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) fn run_thread_start(
        shared: Arc<SharedGlobalState>,
        method: MethodDescription,
        generic_inst: dotnet_types::generics::GenericLookup,
        worker: crate::threading::workers::RunningWorker,
    ) {
        Self::run_thread_start_inner(shared, method, generic_inst, None, worker);
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn run_managed_thread_start(
        shared: Arc<SharedGlobalState>,
        method: MethodDescription,
        generic_inst: dotnet_types::generics::GenericLookup,
        start: crate::threading::local::WorkerStart,
        worker: crate::threading::workers::RunningWorker,
    ) {
        Self::run_thread_start_inner(shared, method, generic_inst, Some(start), worker);
    }

    #[cfg(feature = "multithreading")]
    fn run_thread_start_inner(
        shared: Arc<SharedGlobalState>,
        method: MethodDescription,
        generic_inst: dotnet_types::generics::GenericLookup,
        start: Option<crate::threading::local::WorkerStart>,
        worker: crate::threading::workers::RunningWorker,
    ) {
        let mut executor = Self::new(shared);
        worker.attach_native_caller(executor.own_thread.native_caller());
        let tls_guard = ManagedThreadStaticsGuard {
            shared: executor.shared.clone(),
            owner: executor.thread_id.as_u64(),
        };
        let retained = start.as_ref().map(|start| start.retained.clone());
        let result = match executor.install_thread_start_with_args(method, generic_inst, start) {
            Ok(()) => executor.run_installed_thread_start(),
            Err(error) => ExecutorResult::Error(error),
        };
        let result = match result {
            ExecutorResult::Threw(exception) => {
                executor.shared.report_fatal_exception(exception);
                // Join must never turn the unhandled exception into a catchable guest error.
                ExecutorResult::Exited(0)
            }
            result => result,
        };
        // The finished segment cannot retain its stack or resume after publication.
        let cleanup = executor.with_arena(|arena| {
            arena.mutate_root(|_, c| {
                c.abandon_execution();
                c.stack.execution = crate::stack::context::ThreadContext::default();
                if retained.is_some() {
                    let threads = &c.stack.local.managed_threads;
                    if let Some(thread) = threads.current() {
                        // CoreLib's own members check this field. Set it before a Join can
                        // return, which is when the completion is published.
                        crate::stack::write_thread_field(thread, "_isDead", 1_u8);
                    }
                    threads.clear_current();
                }
            });
        });
        if let Some(retained) = retained
            && cleanup.is_ok()
        {
            retained.store(false, StdOrdering::Release);
        }
        let result = cleanup.map_or_else(ExecutorResult::Error, |_| result);
        executor.serve_retired(worker.complete_with_cleanup(result, || drop(tls_guard)));
    }

    /// Run each claimed request through CoreLib's managed dispatcher on one reusable executor.
    #[cfg(feature = "multithreading")]
    pub(crate) fn run_pool_worker(
        shared: Arc<SharedGlobalState>,
        dispatch: MethodDescription,
        setter: MethodDescription,
        worker: crate::threading::workers::RunningWorker,
    ) {
        use crate::stack::ops::TypedStackOps;
        use dotnet_intrinsics_threading::ManagedThreadHost;
        let mut executor = Self::new(shared);
        worker.attach_native_caller(executor.own_thread.native_caller());
        executor.shared.pool.worker_started();
        #[cfg(feature = "memory-validation")]
        let thread_id = executor.thread_id;
        let setup = executor
            .with_arena(|arena| {
                arena.mutate_root(|gc, c| -> Result<(), VmError> {
                    let gc = GCHandle::new(
                        gc,
                        // SAFETY: F1.GcHandleRooted — this mutation holds the owning arena root.
                        unsafe { c.stack.arena_inner_gc() },
                        #[cfg(feature = "memory-validation")]
                        thread_id,
                    );
                    let shared = c.stack.shared.clone();
                    let info = shared.caches.get_method_info(
                        setter.clone(),
                        &Default::default(),
                        shared.clone(),
                    )?;
                    let mut ctx = c.ves_context(gc);
                    match ctx.threading_current_thread(setter.parent) {
                        StepResult::Continue => (),
                        StepResult::Error(error) => return Err(error),
                        other => {
                            return Err(ExecutionError::InternalError(
                                format!("pool thread setup: {other:?}").into(),
                            )
                            .into());
                        }
                    }
                    let thread = ctx.pop_obj();
                    worker.attach_pool_thread(thread.as_ptr().expect("current thread"));
                    ctx.entrypoint_frame(
                        info,
                        Default::default(),
                        vec![StackValue::ObjectRef(thread), StackValue::Int32(1)],
                    )?;
                    Ok(())
                })
            })
            .and_then(|result| result);
        let mut result = match setup {
            Ok(()) => {
                let result = executor.run_inner(false);
                #[cfg(test)]
                pool_dispatch_test_hook();
                result
            }
            Err(error) => ExecutorResult::Error(error),
        };
        loop {
            let pool_ticket = WakeTicket::observe(&executor.wake, None);
            match result {
                ExecutorResult::Threw(exception) => {
                    executor.shared.report_fatal_exception(exception);
                    result = ExecutorResult::Exited(0);
                    break;
                }
                ExecutorResult::Error(ref error) => {
                    if !executor.shared.is_abort_requested() {
                        executor.shared.report_worker_error(error.clone());
                    }
                    break;
                }
                ExecutorResult::Exited(_) => (),
            }
            if let Err(error) = executor.with_arena(|arena| {
                arena.mutate_root(|_, c| {
                    c.stack.execution = crate::stack::context::ThreadContext::default();
                })
            }) {
                executor.shared.report_worker_error(error.clone());
                result = ExecutorResult::Error(error);
                break;
            }
            if executor.shared.is_abort_requested() {
                break;
            }
            if executor.shared.thread_manager.is_gc_stop_requested() {
                executor
                    .shared
                    .thread_manager
                    .safe_point(executor.thread_id, &executor.shared.gc_coordinator);
            }
            // Finalizer admission belongs to the engine turn, even when this worker is idle.
            // A no-work finalizer turn returns immediately without inspecting its context here.
            result = executor.run_inner(true);
            if !matches!(result, ExecutorResult::Exited(_)) {
                continue;
            }
            if !executor
                .shared
                .pool
                .claim_or_wait(&executor.wake, pool_ticket)
            {
                continue;
            }
            result = match executor.install_thread_start_with_args(
                dispatch.clone(),
                Default::default(),
                None,
            ) {
                Ok(()) => {
                    let result = executor.run_inner(false);
                    #[cfg(test)]
                    pool_dispatch_test_hook();
                    result
                }
                Err(error) => ExecutorResult::Error(error),
            };
        }
        executor.shared.pool.worker_exited();
        let cleanup = executor.with_arena(|arena| {
            arena.mutate_root(|_, c| {
                c.abandon_execution();
                c.stack.execution = crate::stack::context::ThreadContext::default();
                c.stack.local.managed_threads.clear_current();
            })
        });
        let result = cleanup.map_or_else(ExecutorResult::Error, |_| result);
        executor.serve_retired(worker.complete(result));
    }

    #[cfg(feature = "multithreading")]
    fn run_installed_thread_start(&mut self) -> ExecutorResult {
        #[cfg(test)]
        if let Some(hook) = WORKER_START_TEST_HOOK.with(|slot| slot.borrow_mut().take()) {
            return hook(self);
        }
        self.run_inner(false)
    }

    #[cfg(feature = "multithreading")]
    fn serve_retired(mut self, completed: crate::threading::workers::CompletedWorker) {
        let retired = completed.retire();
        self.end_process_without_entry_thread();
        let shared = self.shared.clone();
        let wake = Arc::clone(&self.wake);
        self.clear_retired_roots();
        let mut settled_after = crate::threading::completed_sweeps();
        loop {
            let wake_ticket = WakeTicket::observe(&wake, None);
            if shared.thread_manager.is_gc_stop_requested() {
                shared
                    .thread_manager
                    .safe_point(self.thread_id, &shared.gc_coordinator);
            }
            let pending = self
                .with_arena_ref(|arena| {
                    arena.mutate(|_, c| c.stack.local.heap.has_pending_finalizers())
                })
                .expect("retired owner must retain its arena");
            if pending && retired.begin_finalizing(|| shared.is_abort_requested()) {
                let result = self.run_inner(true);
                match result {
                    ExecutorResult::Threw(exception) => shared.report_fatal_exception(exception),
                    ExecutorResult::Error(_) => shared.abort_signal().request_abort(),
                    ExecutorResult::Exited(_) => {}
                }
                // Finalizers can hydrate caches or leave exception operands behind too.
                self.clear_retired_roots();
                // Publish failures while the registry still sees this owner as Finalizing.
                retired.finish_finalizing();
                // A finalizer can allocate or resurrect. Require a new sweep after its effects.
                settled_after = crate::threading::completed_sweeps();
            }
            if crate::threading::completed_sweeps() != settled_after
                && self.retired_arena_is_empty()
            {
                // INVARIANT: F1.RetiredCollectionExclusion — a completed sweep cleared weak
                // references and traced all external roots. Recheck emptiness and lifecycle
                // under exclusion before removing this owner from future collection snapshots.
                let releasing =
                    shared
                        .gc_coordinator
                        .try_exclude_collection_or_subscribe(&wake, || {
                            if !self.retired_arena_is_empty() {
                                return None;
                            }
                            let releasing = retired.begin_release()?;
                            self.publish_pending_finalizers();
                            // Arm storage retention before unregistering or any fallible drain.
                            let retained = self.owner.take().map(RetainedArena::new);
                            let registration = self.registration.get_mut().take();
                            self.unregister();
                            Some((releasing, retained, registration))
                        });
                let releasing = match releasing {
                    Ok(releasing) => releasing,
                    Err(_subscription) => {
                        wake_ticket.wait(&wake);
                        continue;
                    }
                };
                if let Some((releasing, retained, registration)) = releasing {
                    // Lease holders can need coordinator/registry locks to release a lease.
                    let drained = retained.is_some_and(|arena| arena.drain(registration));
                    drop(self);
                    releasing.finish(drained);
                    return;
                }
            }
            if shared.thread_manager.retired_shutdown_requested() {
                // INVARIANT: F1.RetiredCollectionExclusion — a collection may have
                // queued work after the last probe, so recheck while excluding it.
                let done = shared
                    .gc_coordinator
                    .try_exclude_collection_or_subscribe(&wake, || {
                        let pending = self
                            .with_arena_ref(|arena| {
                                arena.mutate(|_, c| c.stack.local.heap.has_pending_finalizers())
                            })
                            .expect("retired owner must retain its arena");
                        if pending && !shared.is_abort_requested() {
                            return false;
                        }
                        // INVARIANT: F1.RetiredCollectionExclusion — freeing this arena is only
                        // safe for a retained nonempty arena once no managed code can collect: a trace
                        // reads owner identity through references into every arena. Another owner's
                        // finalizer, a still-running worker or a pending queue keeps this one
                        // serving. Abort abandons pending finalizers, as in the entry-arena wait.
                        let quiescent = shared.workers.is_quiescent(|| {
                            shared.is_abort_requested() || !shared.has_pending_finalizers()
                        });
                        #[cfg(test)]
                        RETIRED_QUIESCENCE_TEST_HOOK.with(|hook| {
                            if let Some(callback) = hook.borrow_mut().as_mut() {
                                callback(quiescent);
                            }
                        });
                        if !quiescent {
                            return false;
                        }
                        retired.begin_shutdown();
                        self.unregister();
                        true
                    });
                match done {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(_subscription) => {
                        wake_ticket.wait(&wake);
                        continue;
                    }
                }
            }
            // Recheck after every source publication, including lifecycle and exclusion releases.
            // No arena lease or collection exclusion is held while this endpoint parks.
            wake_ticket.wait(&wake);
        }
        // Lease holders can need coordinator locks before releasing their leases.
        let retained = self.owner.take().map(RetainedArena::new);
        let registration = self.registration.get_mut().take();
        let drained = retained.is_some_and(|arena| arena.drain(registration));
        drop(self);
        retired.finish_shutdown(drained);
    }

    /// Does what the entry thread would do after `run_inner`, if the VM has ended while that thread
    /// is in native code and the host has an exit hook. It then never returns.
    ///
    /// Every worker that stops comes here, and the canonical service thread always stops after an
    /// abort request. So it does not matter which thread ended the VM, or whether a host did.
    #[cfg(feature = "multithreading")]
    fn end_process_without_entry_thread(&mut self) {
        if !self.shared.is_abort_requested() {
            return;
        }
        let Some(exit) = self.shared.entry_thread.abandon() else {
            return;
        };
        // This worker is retired, so it does not wait for itself.
        self.wait_for_foreground_workers();
        self.shared.tracer.flush();
        exit(self.ended().unwrap_or_else(Self::aborted))
    }

    #[cfg(feature = "multithreading")]
    fn retired_arena_is_empty(&self) -> bool {
        self.with_arena_ref(|arena| {
            arena.metrics().total_gc_count() == 0
                && arena.mutate(|_, c| {
                    !c.stack.local.heap.has_pending_finalizers()
                        && c.stack.local.managed_threads.records_write().is_empty()
                })
        })
        .expect("retired owner must retain its arena")
    }

    #[cfg(feature = "multithreading")]
    fn clear_retired_roots(&mut self) {
        self.with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                engine.abandon_execution();
                let stack = &mut engine.stack;
                stack.execution = crate::stack::context::ThreadContext::default();
                stack.heap_managed_ptr_decode_cache.clear();
                stack.local.reflection.clear_object_caches();
                stack.local.managed_threads.clear_current();
                // Active and unstarted child records still root delegates and arguments.
                // Only completion's retention flag authorizes removing a record.
                drop(stack.local.managed_threads.records_write());
            });
        })
        .expect("retired owner must retain its arena");
    }

    /// Installs a `ThreadStart` target without applying CLI entrypoint argument rules.
    #[cfg(all(test, feature = "multithreading"))]
    fn install_thread_start(
        &mut self,
        method: MethodDescription,
        generic_inst: dotnet_types::generics::GenericLookup,
    ) -> Result<(), VmError> {
        self.install_thread_start_with_args(method, generic_inst, None)
    }

    #[cfg(feature = "multithreading")]
    fn install_thread_start_with_args(
        &mut self,
        method: MethodDescription,
        generic_inst: dotnet_types::generics::GenericLookup,
        start: Option<crate::threading::local::WorkerStart>,
    ) -> Result<(), VmError> {
        #[cfg(feature = "memory-validation")]
        let thread_id = self.thread_id;
        self.with_arena(|arena| {
            arena.mutate_root(|gc, c| -> Result<(), VmError> {
                let gc_handle = GCHandle::new(
                    gc,
                    #[cfg(feature = "multithreading")]
                    // SAFETY: F1.GcHandleRooted — `arena_inner_gc` is only used while mutating this worker's
                    // root in its owning arena context.
                    unsafe {
                        c.stack.arena_inner_gc()
                    },
                    #[cfg(feature = "memory-validation")]
                    thread_id,
                );
                let shared = c.stack.shared.clone();
                let info = shared
                    .caches
                    .get_method_info(method, &generic_inst, shared.clone())?;
                let args = if let Some(start) = start {
                    // SAFETY: F1.GcHandleRooted — the creating and starting arenas retain these
                    // objects in traced thread records until this worker's cleanup has
                    // completed. Those arenas cannot be destroyed while this worker is running.
                    let decode = |ptr: ObjectPtr| unsafe {
                        ObjectRef::from_storage_ptr(ptr.as_ptr().cast_mut().cast())
                    };
                    let thread = decode(start.thread);
                    let start_helper = decode(start.start_helper);
                    let local = &c.stack.local;
                    local
                        .managed_threads
                        .adopt(thread, start.id, start.control, &local.wake);
                    vec![StackValue::ObjectRef(start_helper)]
                } else {
                    vec![]
                };
                let mut ctx = c.ves_context(gc_handle);

                ctx.entrypoint_frame(info, generic_inst, args)?;
                Ok(())
            })
        })??;
        Ok(())
    }

    /// Keep the entry arena participating in GC while foreground workers finish.
    /// `run` calls this before returning. Call it separately if entrypoint setup fails.
    pub fn wait_for_foreground_workers(&mut self) {
        let mut stopping_background = false;
        loop {
            let wake_ticket = WakeTicket::observe(&self.wake, None);
            #[cfg(feature = "multithreading")]
            self.shared.workers.reap_released();
            #[cfg(feature = "multithreading")]
            if self.shared.is_abort_requested() {
                self.shared.workers.abandon_native_callers();
            }
            let idle = || true;
            if stopping_background {
                if self.shared.workers.is_quiescent(idle) {
                    break;
                }
            } else if self
                .shared
                .workers
                .foreground_quiescent(idle, || self.shared.abort_signal().request_abort())
            {
                if !self.shared.is_abort_requested() {
                    break;
                }
                // Keep participating in GC until canceled workers have stopped executing.
                stopping_background = true;
                continue;
            }
            #[cfg(feature = "multithreading")]
            if self.shared.thread_manager.is_gc_stop_requested() {
                self.shared
                    .thread_manager
                    .safe_point(self.thread_id, &self.shared.gc_coordinator);
            }
            if !self.shared.is_abort_requested()
                && self
                    .with_arena_ref(|arena| {
                        arena.mutate(|_, c| c.stack.local.heap.has_pending_finalizers())
                    })
                    .unwrap_or(false)
            {
                let result = self.run_inner(true);
                if !matches!(result, ExecutorResult::Exited(_)) {
                    self.shared.abort_signal().request_abort();
                }
            }
            wake_ticket.wait(&self.wake);
        }
    }

    /// Runs only the entry point with its arguments already on the stack. Unlike [`Self::run`],
    /// it returns as soon as the entry method does, without waiting for workers or finalizers
    /// (a finalizer that never returns would otherwise block it). The caller must call
    /// [`Self::wait_for_foreground_workers`] before dropping the executor.
    pub fn run_entrypoint(&mut self) -> ExecutorResult {
        #[cfg(feature = "multithreading")]
        self.start_service_threads();
        #[cfg(feature = "multithreading")]
        let shared = Arc::clone(&self.shared);
        #[cfg(feature = "multithreading")]
        let running = shared.entry_thread.run(self.own_thread.native_caller());
        let result = self.run_inner(false);
        #[cfg(feature = "multithreading")]
        drop(running);
        if let ExecutorResult::Exited(code) = result
            && self.entry_returns_exit_code
        {
            self.shared.process.set_exit_code(i32::from(code));
        }
        #[cfg(feature = "multithreading")]
        if let ExecutorResult::Threw(exception) = &result {
            // Publish before waiting for workers: a worker may be blocked on a monitor
            // held by this unhandled entry frame, whose finally will not run.
            self.shared.report_fatal_exception(exception.clone());
        }
        result
    }

    /// Starts the finalizer thread and the canonical service thread. Returns when the service
    /// accepts requests.
    #[cfg(feature = "multithreading")]
    fn start_service_threads(&self) {
        if self.shared.finalizer_started.swap(true, Ordering::AcqRel) {
            return;
        }
        self.shared.notify_finalizer_service_started();
        self.spawn_service_thread(WorkerRole::CanonicalService, Self::run_canonical_thread);
        // Taken here, so that it does not depend on which thread runs first. It is 2 in a new
        // process, as on CoreCLR.
        let managed_id = next_managed_id();
        self.spawn_service_thread(WorkerRole::Finalizer, move |shared, worker| {
            Self::run_finalizer_thread(shared, worker, managed_id);
        });
        self.wait_for_canonical_startup();
    }

    /// Runs `run` on a new thread. A panic aborts the VM with the panic as its error and closes
    /// the canonical service, which would otherwise admit requests that nobody serves. The
    /// registry then records the worker as leaked.
    #[cfg(feature = "multithreading")]
    fn spawn_service_thread(
        &self,
        role: WorkerRole,
        run: impl FnOnce(Arc<SharedGlobalState>, crate::threading::workers::RunningWorker)
        + Send
        + 'static,
    ) {
        let shared = self.shared.clone();
        self.shared
            .workers
            .spawn_service_owner(role, move |worker| {
                let state = Arc::clone(&shared);
                let run = std::panic::AssertUnwindSafe(|| run(shared, worker));
                if let Err(panic) = std::panic::catch_unwind(run) {
                    // First, so that a request that fails with the service does not become the error.
                    state.report_worker_error(service_panic_error(role, panic.as_ref()));
                    state.canonical.close();
                    std::panic::resume_unwind(panic);
                }
            });
    }

    #[cfg(feature = "multithreading")]
    fn wait_for_canonical_startup(&self) {
        // Guest code must not run before the service accepts requests: until then a miss would
        // be homed in the requester's arena. Stay a GC participant while the owner registers.
        loop {
            let ticket = WakeTicket::observe(&self.wake, None);
            if self.shared.is_abort_requested() || self.shared.canonical.is_settled() {
                break;
            }
            if self.shared.thread_manager.is_gc_stop_requested() {
                self.shared
                    .thread_manager
                    .safe_point(self.thread_id, &self.shared.gc_coordinator);
                continue;
            }
            ticket.wait(&self.wake);
        }
    }

    /// Install the canonical empty string, then start admitting requests. The owner's arena is
    /// retained until shutdown, so every service-homed object outlives its requester.
    #[cfg(feature = "multithreading")]
    fn open_canonical_service(&mut self) -> Result<(), VmError> {
        #[cfg(feature = "memory-validation")]
        let thread_id = self.thread_id;
        self.with_arena(|arena| {
            arena.mutate_root(|gc, c| {
                let gc = GCHandle::new(
                    gc,
                    // SAFETY: F1.GcHandleRooted — the executor holds this arena's mutation.
                    unsafe { c.stack.arena_inner_gc() },
                    #[cfg(feature = "memory-validation")]
                    thread_id,
                );
                c.ves_context(gc).materialize_canonical_string(&[]);
            })
        })?;
        // Before admission opens, so that the first request cannot be missed.
        self.wake_subscriptions
            .push(self.shared.canonical.subscribe_work(&self.wake));
        self.shared.canonical.open(self.thread_id);
        Ok(())
    }

    /// Materialize a bounded batch of queued canonical requests inside this arena's own active
    /// mutation, and return whether requests are left. This is host allocation, not guest
    /// dispatch: it never enters a constructor and acquires no guest monitor or initializer claim.
    #[cfg(feature = "multithreading")]
    fn service_canonical(&mut self) -> Result<bool, VmError> {
        const BATCH: usize = 64;
        if !self.shared.canonical.has_work() {
            return Ok(false);
        }
        #[cfg(feature = "memory-validation")]
        let thread_id = self.thread_id;
        self.with_arena(|arena| {
            arena.mutate_root(|gc, c| {
                let gc = GCHandle::new(
                    gc,
                    // SAFETY: F1.GcHandleRooted — the executor holds this arena's mutation.
                    unsafe { c.stack.arena_inner_gc() },
                    #[cfg(feature = "memory-validation")]
                    thread_id,
                );
                c.ves_context(gc).service_canonical_batch(BATCH);
            })
        })?;
        // A bounded batch is not proof that the queue is drained.
        Ok(self.shared.canonical.has_work())
    }

    /// The canonical service thread. It runs no managed code, so nothing that managed code waits
    /// for, such as a native call, can delay a request.
    #[cfg(feature = "multithreading")]
    fn run_canonical_thread(
        shared: Arc<SharedGlobalState>,
        worker: crate::threading::workers::RunningWorker,
    ) {
        #[cfg(test)]
        if shared.panic_canonical_startup.load(Ordering::Acquire) {
            panic!("injected canonical startup panic");
        }
        let mut executor = Self::with_managed_id(shared.clone(), NO_MANAGED_ID);
        let served = executor
            .open_canonical_service()
            .and_then(|()| executor.serve_canonical_requests());
        let result = match served {
            Ok(()) => ExecutorResult::Exited(0),
            Err(error) => {
                shared.report_worker_error(error.clone());
                ExecutorResult::Error(error)
            }
        };
        // Close admission atomically with queue ownership before the arena is retired: every
        // queued completion resolves with shutdown and sleepers wake.
        shared.canonical.close();
        executor.serve_retired(worker.complete(result));
    }

    /// Serves requests until the VM ends.
    #[cfg(feature = "multithreading")]
    fn serve_canonical_requests(&mut self) -> Result<(), VmError> {
        loop {
            let wake_ticket = WakeTicket::observe(&self.wake, None);
            if self.shared.is_abort_requested() {
                return Ok(());
            }
            if self.shared.thread_manager.is_gc_stop_requested() {
                self.shared
                    .thread_manager
                    .safe_point(self.thread_id, &self.shared.gc_coordinator);
            }
            if !self.service_canonical()? {
                wake_ticket.wait(&self.wake);
            }
        }
    }

    #[cfg(feature = "multithreading")]
    fn run_finalizer_thread(
        shared: Arc<SharedGlobalState>,
        worker: crate::threading::workers::RunningWorker,
        managed_id: i32,
    ) {
        let mut executor = Self::with_managed_id(shared.clone(), managed_id);
        let result = loop {
            let wake_ticket = WakeTicket::observe(&executor.wake, None);
            if shared.is_abort_requested() || shared.finalizer_shutdown.load(Ordering::Acquire) {
                break ExecutorResult::Exited(0);
            }
            shared.workers.reap_released();
            if shared.thread_manager.is_gc_stop_requested() {
                shared
                    .thread_manager
                    .safe_point(executor.thread_id, &shared.gc_coordinator);
            }
            // Claim and install while this mutator is active. The shared active entry remains
            // rooted through the entire finalizer call, including collections it requests.
            #[cfg(feature = "memory-validation")]
            let thread_id = executor.thread_id;
            let claimed = executor
                .with_arena(|arena| {
                    arena.mutate_root(|gc, c| {
                        if let Some(ptr) = shared.finalizers.claim() {
                            // SAFETY: F1.FinalizerPublication — the shared active entry roots the object and this arena is
                            // in an active mutation; the local pending queue roots the branded ref.
                            let object = ObjectRef(Some(unsafe {
                                gc_arena::Gc::from_ptr(ptr.as_ptr().cast())
                            }));
                            c.stack
                                .local
                                .heap
                                .pending_finalization
                                .borrow_mut()
                                .push(object);
                            let gc = GCHandle::new(
                                gc,
                                // SAFETY: F1.GcHandleRooted — the executor holds this arena's mutation.
                                unsafe { c.stack.arena_inner_gc() },
                                #[cfg(feature = "memory-validation")]
                                thread_id,
                            );
                            match c.admit_pending_finalizer(gc, false)? {
                                FinalizerAdmission::Installed => Ok(true),
                                FinalizerAdmission::Active
                                | FinalizerAdmission::Deferred
                                | FinalizerAdmission::Idle
                                | FinalizerAdmission::Complete => Ok(false),
                            }
                        } else {
                            Ok(false)
                        }
                    })
                })
                .and_then(|result| result);
            match claimed {
                Ok(true) => {
                    let result = executor.run_inner(true);
                    shared.finalizers.complete();
                    match result {
                        ExecutorResult::Exited(_) => {}
                        ExecutorResult::Threw(exception) => {
                            shared.report_fatal_exception(exception);
                            break ExecutorResult::Exited(0);
                        }
                        ExecutorResult::Error(error) => {
                            if !shared.is_abort_requested() {
                                shared.report_worker_error(error.clone());
                            }
                            break ExecutorResult::Error(error);
                        }
                    }
                }
                Ok(false) => {
                    shared.finalizers.complete();
                    wake_ticket.wait(&executor.wake);
                }
                Err(error) => {
                    shared.finalizers.complete();
                    shared.report_worker_error(error.clone());
                    break ExecutorResult::Error(error);
                }
            }
        };
        executor.serve_retired(worker.complete(result));
    }

    /// Runs the entry point with its arguments already on the stack, and waits for foreground
    /// workers before returning. `Environment.Exit` on any thread decides the result; otherwise
    /// the first unhandled exception takes precedence over the entry point's own result.
    pub fn run(&mut self) -> ExecutorResult {
        let result = self.run_entrypoint();
        // Foreground workers can throw after the entry method has returned. Keep the entry
        // arena participating in GC until they stop, then return the first fatal exception.
        self.wait_for_foreground_workers();
        if let Some(ended) = self.ended() {
            return ended;
        }
        match result {
            // Foreground workers may have set `Environment.ExitCode` since.
            ExecutorResult::Exited(_) => self.exited(),
            failed => failed,
        }
    }

    /// The result of a VM that guest code or a failed worker ended.
    fn ended(&self) -> Option<ExecutorResult> {
        match self.shared.process.ended() {
            Some(ProcessEnd::Exited) => return Some(self.exited()),
            Some(ProcessEnd::Threw(exception)) => return Some(ExecutorResult::Threw(exception)),
            None => {}
        }
        #[cfg(feature = "multithreading")]
        if let Some(exception) = self.shared.fatal_exception() {
            return Some(ExecutorResult::Threw(exception));
        }
        #[cfg(feature = "multithreading")]
        if let Some(error) = self.shared.fatal_worker_error() {
            return Some(ExecutorResult::Error(error));
        }
        None
    }

    /// The result of an executor that an abort request stopped.
    fn aborted() -> ExecutorResult {
        ExecutorResult::Error(VmError::Execution(ExecutionError::Aborted(
            "Requested by user/timeout".into(),
        )))
    }

    /// The host keeps the low byte of the exit code.
    fn exited(&self) -> ExecutorResult {
        ExecutorResult::Exited(self.shared.process.exit_code() as u8)
    }

    fn run_inner(&mut self, finalizers_only: bool) -> ExecutorResult {
        #[cfg(feature = "bench-instrumentation")]
        let metrics = self.shared.metrics.clone();
        #[cfg(feature = "bench-instrumentation")]
        let _metrics_scope = dotnet_metrics::ActiveRuntimeMetricsGuard::enter(&metrics);
        let mut parked: Option<ParkState> = None;
        let result = loop {
            // Sample before scheduler and wait-condition probes. A publication after this point
            // changes the endpoint sequence; a publication before it is visible to those probes.
            let observed_wake = self.wake.observe();
            #[cfg(feature = "multithreading")]
            {
                self.reap_tick_counter = self.reap_tick_counter.wrapping_add(1);
                if self.reap_tick_counter == 0 {
                    self.shared.workers.reap_released();
                }
            }
            if self.shared.is_abort_requested() {
                let _ = self.with_arena_ref(|arena| {
                    arena.mutate(|_, engine| {
                        *engine.stack.shared.last_instructions.lock() = engine.ring_buffer.clone();
                    })
                });
                break Self::aborted();
            }

            #[cfg(feature = "fuzzing")]
            if let Some(budget) = self.instruction_budget.as_mut() {
                if *budget == 0 {
                    break ExecutorResult::Error(VmError::Execution(
                        ExecutionError::FuzzBudgetExceeded,
                    ));
                }
                *budget -= 1;
            }

            // Incremental collection progress. Only collect debt every 8 ticks to reduce overhead.
            #[cfg(not(feature = "multithreading"))]
            {
                self.gc_tick_counter += 1;
                if self.gc_tick_counter.is_multiple_of(8)
                    && let Err(e) = self.with_arena(|arena| {
                        arena.collect_single_threaded(crate::gc::CollectionWork::Debt);
                    })
                {
                    break ExecutorResult::Error(e);
                }
            }

            let (_full_collect, collection_requested) = match self.collection_check() {
                Ok(v) => v,
                Err(e) => break ExecutorResult::Error(e),
            };

            if collection_requested {
                parked = None;
                if let Err(e) = self.perform_full_gc() {
                    break ExecutorResult::Error(e);
                }
            }
            if collection_requested {
                #[cfg(feature = "multithreading")]
                if let Err(e) = self.with_arena(|arena| {
                    arena.mutate(|_, c| {
                        c.stack
                            .arena
                            .needs_collection()
                            .store(false, Ordering::Release);
                        c.stack
                            .arena
                            .allocation_counter()
                            .store(0, Ordering::Release);
                    })
                }) {
                    break ExecutorResult::Error(e);
                }
            }

            // Reach a safe point between instructions if requested
            // This check is performed on every loop iteration, but `is_gc_stop_requested()`
            // is optimized to be a fast atomic load that returns false in the common case.
            // For further optimization, consider checking only on:
            // - Backward branches (loops)
            // - Method calls/returns
            // - Long-running operations
            #[cfg(feature = "multithreading")]
            if self.shared.thread_manager.is_gc_stop_requested() {
                parked = None;
                if let Err(error) = self.prepare_native_waits_for_gc() {
                    break ExecutorResult::Error(error);
                }
                self.shared
                    .thread_manager
                    .safe_point(self.thread_id, &self.shared.gc_coordinator);
            }

            #[cfg(feature = "memory-validation")]
            let thread_id = self.thread_id;
            // Admit finalizers and advance the selected context in the same rooted turn.
            // The only action allowed to leave this mutation without advancing is a sleep.
            let turn = match self.with_arena(|arena| {
                arena.mutate_root(|gc, engine| {
                    let gc = GCHandle::new(
                        gc,
                        #[cfg(feature = "multithreading")]
                        // SAFETY: F1.GcHandleRooted — admission, park validation and guest
                        // execution use the inner handle of this arena inside its mutate_root.
                        unsafe {
                            engine.stack.arena_inner_gc()
                        },
                        #[cfg(feature = "memory-validation")]
                        thread_id,
                    );
                    match engine.admit_pending_finalizer(gc, finalizers_only)? {
                        FinalizerAdmission::Complete => {
                            return Ok(SchedulerTurn::FinalizersComplete);
                        }
                        FinalizerAdmission::Installed => {
                            // The interrupted registration remains rooted in the saved caller.
                            // Its readiness will be checked by the driver after restoration.
                            parked = None;
                        }
                        FinalizerAdmission::Active
                        | FinalizerAdmission::Deferred
                        | FinalizerAdmission::Idle => {}
                    }
                    match parked.take() {
                        Some(ParkState::Recheck(recheck)) => {
                            if let Some(outcome) = engine.run_after_park(gc, recheck) {
                                return Ok(SchedulerTurn::Drive(outcome));
                            }
                        }
                        Some(ParkState::BeforeSleep { ticket, observed })
                            if engine.park_ticket_is_current(gc, &ticket) =>
                        {
                            return Ok(SchedulerTurn::Sleep(ticket, observed));
                        }
                        _ => {}
                    }
                    // With no ticket (or a stale one), select work afresh, independent of the wake.
                    Ok(SchedulerTurn::Drive(engine.run_outcome(gc)))
                })
            }) {
                Ok(Ok(turn)) => turn,
                Ok(Err(error)) | Err(error) => break ExecutorResult::Error(error),
            };

            let outcome = match turn {
                SchedulerTurn::FinalizersComplete => break ExecutorResult::Exited(0),
                SchedulerTurn::Drive(outcome) => outcome,
                SchedulerTurn::Sleep(ticket, observed) => {
                    #[cfg(test)]
                    if let Some(callback) = WAIT_TEST_HOOK.with(|hook| hook.borrow_mut().take()) {
                        callback();
                        parked = Some(ParkState::BeforeSleep { ticket, observed });
                        continue;
                    }
                    if self.shared.is_abort_requested() {
                        continue;
                    }
                    // No guest code has run since the driver parked, so the published guest stack
                    // is the waiting one.
                    dotnet_profiler::guest::park();
                    let recheck = {
                        let _profile = dotnet_profiler::activity(
                            dotnet_profiler::Activity::Park,
                            ticket.wait_detail(),
                        );
                        ticket.wait(&self.wake, observed)
                    };
                    dotnet_profiler::guest::leave_driver();
                    parked = Some(ParkState::Recheck(recheck));
                    continue;
                }
            };

            match outcome {
                DriverOutcome::Completed(Some(exit_code)) if !finalizers_only => {
                    break ExecutorResult::Exited(exit_code);
                }
                // Successful finalizer returns restore the caller and report Runnable.
                // Only admission can complete a finalizers-only turn.
                DriverOutcome::Completed(_) => {
                    break ExecutorResult::Error(
                        ExecutionError::InternalError(
                            "unexpected segment completion in scheduler turn".into(),
                        )
                        .into(),
                    );
                }
                DriverOutcome::Runnable | DriverOutcome::SafepointRequested => {}
                DriverOutcome::NativeCall(call, detail) => {
                    if let Err(error) = self.run_native_call(call, detail) {
                        break ExecutorResult::Error(error);
                    }
                }
                DriverOutcome::Parked(ticket) => {
                    parked = Some(ParkState::BeforeSleep {
                        ticket,
                        observed: observed_wake,
                    });
                }
                DriverOutcome::UnhandledManagedException(exception) => {
                    break ExecutorResult::Threw(exception);
                }
                DriverOutcome::HostFailure(error) => {
                    break ExecutorResult::Error(error);
                }
            }
        };

        if let Err(error) = self.with_arena(|arena| {
            arena.mutate_root(|_, c| {
                c.abandon_execution();
            });
        }) {
            return ExecutorResult::Error(error);
        }
        // Thread unregistration is handled by `Executor`'s `Drop` impl,
        // which runs when the Executor is dropped after this function returns.
        self.shared.tracer.flush();
        result
    }

    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) fn test_wake_endpoint(&self) -> Arc<WakeEndpoint> {
        Arc::clone(&self.wake)
    }

    /// Runs `f` while this thread counts as being in native code: a collector may take the arena
    /// meanwhile, and `with_arena` fails. Never returns if the VM ends meanwhile.
    #[cfg(feature = "multithreading")]
    fn in_native<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> Result<R, VmError> {
        struct InNative<'a>(&'a mut Executor);
        impl Drop for InNative<'_> {
            fn drop(&mut self) {
                self.0.owner.put_back(self.0.own_thread.leave());
            }
        }

        let arena = self
            .owner
            .take()
            .ok_or_else(Self::thread_arena_not_initialized_error)?;
        self.own_thread.enter(arena);
        let native = InNative(self);
        Ok(f(native.0))
    }

    /// No other thread can want the arena.
    #[cfg(not(feature = "multithreading"))]
    fn in_native<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> Result<R, VmError> {
        Ok(f(self))
    }

    /// Runs native code for the driver, with no borrow of the arena and no object lock.
    fn run_native_call(
        &mut self,
        mut call: dotnet_pinvoke::NativeCall,
        detail: dotnet_profiler::Detail,
    ) -> Result<(), VmError> {
        // The guest stack does not change until the driver runs again.
        dotnet_profiler::guest::park();
        {
            let _profile = dotnet_profiler::activity(dotnet_profiler::Activity::PInvoke, detail);
            self.in_native(|executor| executor.invoke_native(&mut call))?;
        }
        dotnet_profiler::guest::leave_driver();
        self.with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                engine.stack.execution.call_state.native_call_returned(call);
            });
        })
    }

    fn invoke_native(&mut self, call: &mut dotnet_pinvoke::NativeCall) {
        // The end of the VM requests the abort before it looks for threads in native code. If
        // it missed this one, the request is visible here, and `run_inner` stops before anything
        // reads the result.
        if self.shared.is_abort_requested() {
            return;
        }
        #[cfg(test)]
        if let Some(mut hook) = NATIVE_CALL_TEST_HOOK.take() {
            hook(self, call);
            NATIVE_CALL_TEST_HOOK.set(Some(hook));
            return;
        }
        // SAFETY: F11.NativeCallOperandsRetained — this thread's driver just prepared the call,
        // and `NativeCallState::Running` and the evaluation stack keep what its arguments point
        // to until `finish_native_call`.
        unsafe { call.invoke() };
    }

    fn prepare_native_waits_for_gc(&mut self) -> Result<(), VmError> {
        self.with_arena(|arena| {
            arena.mutate_root(|_, engine| {
                engine
                    .stack
                    .execution
                    .call_state
                    .prepare_native_waits_for_gc()?;
                if let Some(parked) = engine.stack.parked_finalizer_caller.as_mut() {
                    parked.call_state.prepare_native_waits_for_gc()?;
                }
                Ok(())
            })
        })?
    }

    /// Perform a full GC collection with stop-the-world coordination.
    fn perform_full_gc(&mut self) -> Result<(), VmError> {
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::GcCollect,
            dotnet_profiler::Detail::NONE,
        );
        self.prepare_native_waits_for_gc()?;
        #[cfg(feature = "multithreading")]
        {
            use std::time::Instant;
            let start_time = Instant::now();

            vm_trace_gc_collection_start!(self, 0, "allocation pressure");

            // 1. Enter a typestate collection session. Drop restores Idle if
            //    we unwind before the explicit `finish()` below.
            let coordinator = Arc::clone(&self.shared.gc_coordinator);
            let Some(session) = coordinator.begin_collection() else {
                // The other session may not have stopped this thread yet. Keep the request
                // pending so an explicit collection cannot complete before a collection runs.
                self.with_arena(|arena| {
                    arena.mutate(|_, c| c.stack.local.heap.needs_full_collect.set(true));
                })?;
                return Ok(());
            };

            self.with_arena(|arena| {
                arena.mutate(|_, c| {
                    vm_debug!(c.stack, "GC: Coordinated stop-the-world collection started");
                });
            })?;

            // 2. Request stop-the-world pause and bind it with the collection
            //    session into a single guard that enforces drop order:
            //    session cleanup before thread resume.
            let thread_manager = Arc::clone(&self.shared.thread_manager);
            let stw_guard = thread_manager.request_stop_the_world();
            let mut gc_cycle = GcCycleGuard::new(session, stw_guard);

            // 3. Perform coordinated GC across all arenas
            gc_cycle.collect_all_arenas(self.thread_id);

            // 4. End the STW cycle before recording pause metrics so the sample
            //    covers the full pause boundary, including coordinator cleanup
            //    and thread-resume handoff.
            drop(gc_cycle);
            let duration = start_time.elapsed();
            self.shared.metrics.record_gc_pause(duration);

            vm_trace_gc_collection_end!(self, 0, 0, duration.as_micros() as u64);

            self.with_arena(|arena| {
                arena.mutate(|_, c| {
                    vm_debug!(
                        c.stack,
                        "GC: Coordinated collection completed in {:?}",
                        duration
                    );
                });
            })?;
        }
        #[cfg(not(feature = "multithreading"))]
        {
            use std::time::Instant;
            let start_time = Instant::now();
            vm_trace_gc_collection_start!(self, 0, "allocation pressure");

            if !self.shared.is_abort_requested() {
                // Perform full collection with finalization (mimics multithreading behavior)
                self.with_arena(|arena| {
                    arena.collect_single_threaded(crate::gc::CollectionWork::Full);
                })?;
            }

            let duration = start_time.elapsed();
            self.shared.metrics.record_gc_pause(duration);
            vm_trace_gc_collection_end!(self, 0, 0, duration.as_micros() as u64);
        }
        Ok(())
    }
}

impl Executor {
    /// Extract this owner's arena at most once. The thread-affine guard may
    /// outlive the Executor, but cannot release or access its TLS reservation.
    /// The reservation remains until Executor Drop, even if the guard drops first.
    /// Further arena operations fail after extraction. Guard Drop frees storage
    /// only after an exact completed lease drain; interrupted cleanup retains it.
    #[cfg(feature = "multithreading")]
    pub fn extract_arena(&self) -> Option<ArenaGuard> {
        let arena = self.owner.take()?;
        Some(ArenaGuard {
            arena: Some(arena),
            registration: self.registration.borrow_mut().take(),
            _affinity: std::marker::PhantomData,
        })
    }
}

/// Thread-affine extracted storage. Drop drains its original registration,
/// retaining storage if draining cannot complete (including during unwind).
#[cfg(feature = "multithreading")]
pub struct ArenaGuard {
    arena: Option<Box<GCArena>>,
    registration: Option<dotnet_utils::gc::ArenaRegistration>,
    _affinity: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Armed before any fallible cleanup: incomplete teardown retains storage,
/// including on unwind. No destructor or logging is needed to retain it.
#[cfg(feature = "multithreading")]
struct RetainedArena(std::mem::ManuallyDrop<Box<GCArena>>);

#[cfg(feature = "multithreading")]
impl RetainedArena {
    fn new(arena: Box<GCArena>) -> Self {
        Self(std::mem::ManuallyDrop::new(arena))
    }

    fn drain(self, registration: Option<dotnet_utils::gc::ArenaRegistration>) -> bool {
        // INVARIANT: F1.ExecutorArenaRetained — only an exact, completed drain
        // disarms retention. Missing handles and interrupted drains leak. So does every arena
        // of a VM with an abandoned thread, whose native code may still write to its objects.
        if let Some(registration) = registration {
            #[cfg(test)]
            ownership_checkpoint("drain");
            let drained = registration.unregister_and_drain();
            let abandoned = self
                .0
                .mutate(|_, c| c.stack.shared.thread_manager.has_abandoned_thread());
            if drained == dotnet_utils::gc::TeardownOutcome::Drained && !abandoned {
                drop(std::mem::ManuallyDrop::into_inner(self.0));
                return true;
            }
        }
        false
    }
}

#[cfg(all(test, feature = "multithreading"))]
fn ownership_checkpoint(_point: &'static str) {
    OWNERSHIP_PANIC.with(|fault| {
        if fault.get() == Some(_point) {
            fault.set(None);
            panic!("injected ownership panic at {_point}");
        }
    });
}

#[cfg(all(test, feature = "multithreading"))]
thread_local! {
    static OWNERSHIP_PANIC: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "multithreading")]
impl Drop for ArenaGuard {
    fn drop(&mut self) {
        let retained = self.arena.take().map(RetainedArena::new);
        #[cfg(test)]
        ownership_checkpoint("guard");
        if let Some(retained) = retained {
            retained.0.mutate(|_, c| {
                c.stack
                    .shared
                    .publish_finalizers(&c.stack.local.heap, false);
            });
            let _ = retained.drain(self.registration.take());
        }
    }
}

/// The VM error that a panic on a service thread becomes, keeping the panic's message.
#[cfg(feature = "multithreading")]
fn service_panic_error(role: WorkerRole, panic: &(dyn std::any::Any + Send)) -> VmError {
    let message = panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("non-string panic payload");
    let thread = role.thread_name();
    ExecutionError::InternalError(format!("the {thread} thread panicked: {message}").into()).into()
}

impl Executor {
    fn publish_pending_finalizers(&self) {
        let _ = self.with_arena_ref(|arena| {
            arena.mutate(|_, c| {
                c.stack
                    .shared
                    .publish_finalizers(&c.stack.local.heap, false);
            })
        });
    }

    fn unregister(&mut self) {
        if !self.registered {
            return;
        }
        self.publish_pending_finalizers();
        #[cfg(feature = "multithreading")]
        self.shared.gc_coordinator.unregister_arena(self.thread_id);

        crate::threading::IS_PERFORMING_GC.set(false);
        clear_tracing_state();
        self.shared.thread_manager.unregister_thread(self.thread_id);
        self.registered = false;
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        let _ = self.with_arena(|arena| {
            arena.mutate_root(|_, engine| engine.abandon_execution());
        });
        self.publish_pending_finalizers();
        #[cfg(feature = "multithreading")]
        let retained = self.owner.take().map(RetainedArena::new);
        #[cfg(all(test, feature = "multithreading"))]
        ownership_checkpoint("executor");
        self.unregister();
        #[cfg(feature = "multithreading")]
        if let Some(retained) = retained {
            let _ = retained.drain(self.registration.get_mut().take());
        }
        self.wake_subscriptions.clear();
        self.wake.close();
    }
}

#[cfg(test)]
#[path = "executor_teardown_tests.rs"]
mod executor_teardown_tests;

#[cfg(test)]
#[path = "executor_collection_tests.rs"]
mod executor_collection_tests;

#[cfg(all(test, feature = "multithreading"))]
#[path = "lent_arena_tests.rs"]
mod lent_arena_tests;

#[cfg(all(test, feature = "multithreading"))]
#[path = "abandoned_thread_tests.rs"]
mod abandoned_thread_tests;

// The fuzzing sandbox denies native calls.
#[cfg(all(test, not(feature = "fuzzing")))]
#[path = "native_call_tests.rs"]
mod native_call_tests;

#[cfg(all(test, feature = "multithreading"))]
#[path = "canonical_homing_tests.rs"]
mod canonical_homing_tests;

// The module reads a per-thread count that `dotnet-utils` does not keep under loom.
#[cfg(all(test, feature = "multithreading", not(loom)))]
#[path = "shared_transfer_tests.rs"]
mod shared_transfer_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_assemblies::AssemblyLoader;
    use dotnet_value::object::ObjectRef;

    fn completed_exit_value(executor: &Executor) -> Result<Option<u8>, VmError> {
        executor
            .with_arena_ref(|arena| arena.mutate(|_, engine| engine.complete_driver_segment()))?
    }

    /// Pending finalizers do not defer the entry point return.
    #[test]
    fn entrypoint_return_exits_while_finalizers_pending() {
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the executor unit test keeps shared state on its sole executor"
        )]
        let shared = Arc::new(SharedGlobalState::new(Arc::new(
            AssemblyLoader::new_bare("mock_root_executor".to_string())
                .expect("Failed to create mock AssemblyLoader"),
        )));
        let mut executor = Executor::new(shared);

        assert_eq!(
            completed_exit_value(&executor).unwrap(),
            Some(0),
            "no pending finalizers: the entry point return must report exit"
        );

        executor
            .with_arena(|arena| {
                arena.mutate(|_, c| {
                    c.stack
                        .local
                        .heap
                        .pending_finalization
                        .borrow_mut()
                        .push(ObjectRef(None));
                })
            })
            .unwrap();
        assert_eq!(
            completed_exit_value(&executor).unwrap(),
            Some(0),
            "pending finalizers must not delay exit"
        );

        executor
            .with_arena(|arena| {
                arena.mutate(|_, c| c.stack.local.heap.pending_finalization.borrow_mut().clear())
            })
            .unwrap();
        assert_eq!(completed_exit_value(&executor).unwrap(), Some(0));
    }
}

#[cfg(test)]
#[path = "native_tests/mod.rs"]
pub(crate) mod native_tests;
#[cfg(test)]
#[path = "runtime_async_tests.rs"]
mod runtime_async_tests;
#[cfg(test)]
#[path = "synchronized_tests.rs"]
pub(crate) mod synchronized_tests;
