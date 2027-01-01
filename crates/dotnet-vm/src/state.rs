use crate::{
    MethodInfo,
    cache::{DEFAULT_CAPACITY, FrontCache, FrontCachePolicy, LockedCache, ShardedCache},
    dispatch::ring_buffer::InstructionRingBuffer,
    error::TypeResolutionError,
    gc::GCCoordinator,
    intrinsics::IntrinsicRegistry,
    sync::SyncBlockManager,
    threading::{ThreadManager, local::ManagedThreadLocalState},
};
use dashmap::DashMap;
use dotnet_assemblies::AssemblyLoader;
use dotnet_metrics::{
    CacheKind, CacheSize, CacheSizes, CacheStats, RuntimeMetrics, RuntimeMetricsSnapshot,
};
use dotnet_pinvoke::NativeLibraries;
use dotnet_runtime_memory::HeapManager;
use dotnet_tracer::{TraceLevel, Tracer};
use dotnet_types::{
    TypeDescription,
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    resolution::ResolutionS,
    runtime::RuntimeType,
};
use dotnet_utils::sync::{Arc, AtomicBool, AtomicUsize, Mutex, Ordering};
use dotnet_value::{
    layout::{FieldLayoutManager, LayoutManager},
    object::ObjectRef,
    string::parse_env_bool,
};
use gc_arena::{Collect, collect::Trace};
use std::{
    cell::{Cell, Ref, RefCell, RefMut},
    collections::HashMap,
    env,
    sync::OnceLock,
};
#[cfg(feature = "multithreading")]
use {dotnet_metrics::ArenaGcPressureSnapshot, std::mem::size_of};

pub use crate::statics::StaticStorageManager;

fn parse_env_usize(key: &str) -> Option<usize> {
    env::var(key)
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
}

/// Expands a cache capacity configuration from the global-cache registry.
macro_rules! global_cache_capacity {
    (unbounded, $method_info:ident, $vmt:ident, $hierarchy:ident $(,)?) => {
        None
    };
    (method_info, $method_info:ident, $vmt:ident, $hierarchy:ident $(,)?) => {
        $method_info
    };
    (vmt, $method_info:ident, $vmt:ident, $hierarchy:ident $(,)?) => {
        $vmt
    };
    (hierarchy, $method_info:ident, $vmt:ident, $hierarchy:ident $(,)?) => {
        $hierarchy
    };
}

/// Expands a front-cache configuration from the global-cache registry.
macro_rules! global_cache_front_policy {
    ((none), $enabled:ident, $capacity:ident $(,)?) => {
        None
    };
    ((configured, $tls:ident, $key:ty, $value:ty), $enabled:ident, $capacity:ident $(,)?) => {
        Some(FrontCachePolicy::new($enabled, $capacity))
    };
}

/// Emits the typed TLS companion coupled to a configured front-cache policy.
macro_rules! global_cache_tls {
    ((none)) => {};
    ((configured, $tls:ident, $key:ty, $value:ty)) => {
        thread_local! {
            pub(crate) static $tls: RefCell<FrontCache<$key, $value>> =
                RefCell::new(FrontCache::default());
        }
    };
}

/// Defines the single registry of VM-global caches.
///
/// Each entry owns the cross-cutting declaration, construction, size-reporting, and optional
/// typed TLS companion work. `IntrinsicRegistry` remains an ordinary `GlobalCaches` field
/// outside this registry.
macro_rules! define_global_caches {
    ($(
        $(#[$meta:meta])*
        $field:ident: $cache:ty => {
            kind: $kind:expr,
            capacity: $capacity:ident,
            front: $front:tt
        };
    )+) => {
        /// Grouped caches for type resolution and layout computation.
        /// This struct reduces the API surface area of ResolutionContext.
        pub struct GlobalCaches {
            $(
                $(#[$meta])*
                pub(crate) $field: $cache,
            )+
            /// Registry of intrinsic methods.
            pub intrinsic_registry: IntrinsicRegistry,
        }

        impl GlobalCaches {
            pub fn new(
                _loader: &AssemblyLoader,
                _tracer: &Tracer,
                metrics: Arc<RuntimeMetrics>,
            ) -> Self {
                let intrinsic_registry = IntrinsicRegistry::initialize();
                let method_info_capacity = parse_env_usize("DOTNET_CACHE_LIMIT_METHOD_INFO");
                let vmt_capacity = parse_env_usize("DOTNET_CACHE_LIMIT_VMT");
                let hierarchy_capacity = parse_env_usize("DOTNET_CACHE_LIMIT_HIERARCHY");
                let front_cache_enabled = parse_env_bool("DOTNET_FRONT_CACHE_ENABLED", true);
                let front_cache_capacity = parse_env_usize("DOTNET_FRONT_CACHE_CAPACITY")
                    .unwrap_or(DEFAULT_CAPACITY);
                Self {
                    $(
                        $field: <$cache>::new(
                            $kind,
                            Arc::clone(&metrics),
                            global_cache_capacity!(
                                $capacity,
                                method_info_capacity,
                                vmt_capacity,
                                hierarchy_capacity,
                            ),
                            global_cache_front_policy!(
                                $front,
                                front_cache_enabled,
                                front_cache_capacity,
                            ),
                        ),
                    )+
                    intrinsic_registry,
                }
            }

            /// Iterates over the one report for each cache declared in this registry.
            fn cache_size_reports(
                &self,
            ) -> impl Iterator<Item = (CacheKind, CacheSize)> + '_ {
                [$(self.$field.size_report(),)+].into_iter()
            }
        }

        $(global_cache_tls!($front);)+
    };
}

define_global_caches! {
    /// Cache for type layouts: `ConcreteType` -> `Arc<LayoutManager>`.
    layout_cache: ShardedCache<ConcreteType, Arc<LayoutManager>> => {
        kind: CacheKind::Layout,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for virtual dispatch: `(base_method, this_type, generics)` -> resolved method.
    vmt_cache: ShardedCache<
        (MethodDescription, TypeDescription, GenericLookup),
        MethodDescription,
    > => {
        kind: CacheKind::Vmt,
        capacity: vmt,
        front: (
            configured,
            VMT_FRONT_CACHE,
            (MethodDescription, TypeDescription, GenericLookup),
            MethodDescription
        )
    };
    /// Cache for intrinsic classification: method -> its handler metadata, or `None` for a
    /// method the VM does not implement natively. Read through
    /// [`GlobalCaches::classify_intrinsic`].
    intrinsic_cache: LockedCache<MethodDescription, Option<crate::intrinsics::IntrinsicMetadata>> => {
        kind: CacheKind::Intrinsic,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for intrinsic field checks: field -> `is_intrinsic`.
    intrinsic_field_cache: LockedCache<FieldDescription, bool> => {
        kind: CacheKind::IntrinsicField,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for type hierarchy checks: `(child, parent)` -> `is_a` result.
    hierarchy_cache: ShardedCache<(ConcreteType, ConcreteType), bool> => {
        kind: CacheKind::Hierarchy,
        capacity: hierarchy,
        front: (configured, HIERARCHY_FRONT_CACHE, (ConcreteType, ConcreteType), bool)
    };
    /// Cache for static field layouts: descriptor and generics -> `Arc<FieldLayoutManager>`.
    static_field_layout_cache: ShardedCache<
        (TypeDescription, GenericLookup),
        Arc<FieldLayoutManager>,
    > => {
        kind: CacheKind::StaticFieldLayout,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for instance field layouts: descriptor and generics -> `Arc<FieldLayoutManager>`.
    instance_field_layout_cache: ShardedCache<
        (TypeDescription, GenericLookup),
        Arc<FieldLayoutManager>,
    > => {
        kind: CacheKind::InstanceFieldLayout,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for value-type checks: `TypeDescription` -> `bool`.
    value_type_cache: LockedCache<TypeDescription, bool> => {
        kind: CacheKind::ValueType,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for finalizer checks: `TypeDescription` -> `bool`.
    has_finalizer_cache: LockedCache<TypeDescription, bool> => {
        kind: CacheKind::HasFinalizer,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for resolved overrides: descriptor and generics -> declaration/implementation map.
    overrides_cache: ShardedCache<
        (TypeDescription, GenericLookup),
        Arc<HashMap<MethodDescription, MethodDescription>>,
    > => {
        kind: CacheKind::Overrides,
        capacity: unbounded,
        front: (none)
    };
    /// Cache for method info: method and generics -> `Arc<MethodInfo<'static>>`.
    method_info_cache: ShardedCache<
        (MethodDescription, GenericLookup),
        Arc<MethodInfo<'static>>,
    > => {
        kind: CacheKind::MethodInfo,
        capacity: method_info,
        front: (
            configured,
            METHOD_INFO_FRONT_CACHE,
            (MethodDescription, GenericLookup),
            Arc<MethodInfo<'static>>
        )
    };
    /// Cache for bodyless resolved-method delegate dispatch classification.
    delegate_dispatch_cache: LockedCache<
        MethodDescription,
        dotnet_intrinsics_delegates::DelegateDispatchKind,
    > => {
        kind: CacheKind::DelegateDispatch,
        capacity: unbounded,
        front: (none)
    };
    /// Exact static constrained metadata: `(kind, constraint, base method, source lookup)`.
    /// It is intentionally separate from the VMT, which remains the sole virtual-target cache.
    static_constrained_cache: ShardedCache<
        dotnet_runtime_resolver::StaticConstrainedCacheKey,
        MethodDescription,
    > => {
        kind: CacheKind::StaticConstrained,
        capacity: unbounded,
        front: (none)
    };
    /// Method-token resolution: `(resolution, token, caller lookup)` -> method and callee
    /// lookup, or array accessor.
    /// It holds `find_generic_method`'s result only; virtual targets stay in the VMT.
    method_token_cache: ShardedCache<
        dotnet_runtime_resolver::MethodTokenCacheKey,
        dotnet_runtime_resolver::MethodTokenCacheEntry,
    > => {
        kind: CacheKind::MethodToken,
        capacity: unbounded,
        front: (none)
    };
    /// Field-token resolution: a `FieldDef`, or a `FieldRef` under a caller lookup -> field.
    field_token_cache: ShardedCache<
        dotnet_runtime_resolver::FieldTokenCacheKey,
        dotnet_runtime_resolver::FieldTokenCacheEntry,
    > => {
        kind: CacheKind::FieldToken,
        capacity: unbounded,
        front: (none)
    };
}

#[cfg(feature = "multithreading")]
pub struct SharedReflectionRegistry {
    pub runtime_types: DashMap<RuntimeType, usize>,
    pub runtime_types_rev: DashMap<usize, RuntimeType>,
    pub next_type_index: AtomicUsize,
    /// Canonical reflection objects, rooted by every arena until VM shutdown.
    pub(crate) runtime_type_objects: DashMap<RuntimeType, dotnet_value::object::ObjectPtr>,
    pub(crate) runtime_method_objects:
        DashMap<(MethodDescription, GenericLookup), dotnet_value::object::ObjectPtr>,
    pub(crate) runtime_field_objects:
        DashMap<(FieldDescription, GenericLookup), dotnet_value::object::ObjectPtr>,
    pub(crate) runtime_accessor_member_objects:
        DashMap<(MethodDescription, GenericLookup), dotnet_value::object::ObjectPtr>,
    pub(crate) runtime_assembly_objects: DashMap<ResolutionS, dotnet_value::object::ObjectPtr>,
    pub(crate) runtime_assembly_resolutions: DashMap<dotnet_value::object::ObjectPtr, ResolutionS>,
    pub runtime_methods: DashMap<(MethodDescription, GenericLookup), usize>,
    pub runtime_methods_rev: DashMap<usize, (MethodDescription, GenericLookup)>,
    pub next_method_index: AtomicUsize,
    pub runtime_fields: DashMap<(FieldDescription, GenericLookup), usize>,
    pub runtime_fields_rev: DashMap<usize, (FieldDescription, GenericLookup)>,
    pub next_field_index: AtomicUsize,
}

#[cfg(feature = "multithreading")]
impl SharedReflectionRegistry {
    fn new() -> Self {
        Self {
            runtime_types: DashMap::new(),
            runtime_types_rev: DashMap::new(),
            next_type_index: AtomicUsize::new(0),
            runtime_type_objects: DashMap::new(),
            runtime_method_objects: DashMap::new(),
            runtime_field_objects: DashMap::new(),
            runtime_accessor_member_objects: DashMap::new(),
            runtime_assembly_objects: DashMap::new(),
            runtime_assembly_resolutions: DashMap::new(),
            runtime_methods: DashMap::new(),
            runtime_methods_rev: DashMap::new(),
            next_method_index: AtomicUsize::new(0),
            runtime_fields: DashMap::new(),
            runtime_fields_rev: DashMap::new(),
            next_field_index: AtomicUsize::new(0),
        }
    }

    fn cache_size_reports(&self) -> [(CacheKind, CacheSize); 3] {
        let runtime_types_entries = self.runtime_types.len();
        let runtime_methods_entries = self.runtime_methods.len();
        let runtime_fields_entries = self.runtime_fields.len();
        [
            (
                CacheKind::SharedRuntimeTypes,
                CacheSize {
                    entries: runtime_types_entries,
                    pointer_bytes: (runtime_types_entries as u64)
                        .saturating_mul((size_of::<RuntimeType>() + size_of::<usize>()) as u64),
                },
            ),
            (
                CacheKind::SharedRuntimeMethods,
                CacheSize {
                    entries: runtime_methods_entries,
                    pointer_bytes: (runtime_methods_entries as u64).saturating_mul(
                        (size_of::<(MethodDescription, GenericLookup)>() + size_of::<usize>())
                            as u64,
                    ),
                },
            ),
            (
                CacheKind::SharedRuntimeFields,
                CacheSize {
                    entries: runtime_fields_entries,
                    pointer_bytes: (runtime_fields_entries as u64).saturating_mul(
                        (size_of::<(FieldDescription, GenericLookup)>() + size_of::<usize>())
                            as u64,
                    ),
                },
            ),
        ]
    }
}

struct AbortControl {
    requested: AtomicBool,
    wake_source: Arc<crate::wake::WakeSource>,
}

/// A clonable handle used to request executor abortion without sharing VM state.
#[derive(Clone)]
pub struct AbortSignal(Arc<AbortControl>);

impl std::fmt::Debug for AbortSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortSignal")
            .field("requested", &self.0.requested.load(Ordering::Acquire))
            .finish()
    }
}

impl AbortSignal {
    /// Requests that the associated executor stop at its next abort check.
    pub fn request_abort(&self) {
        // Sequentially consistent for `is_abort_requested` in a thread that has just entered
        // native code: either it sees the request, or whoever ends the VM sees it there.
        self.0.requested.store(true, Ordering::SeqCst);
        self.0.wake_source.notify();
    }
}

#[cfg(test)]
static_assertions::assert_impl_all!(AbortSignal: Send, Sync);

/// Global VM state that does not contain any GC-managed pointers.
///
/// Multithreaded builds share this state across execution threads and arenas. In no-MT builds it
/// is deliberately `!Send` and executor-confined; only an [`AbortSignal`] may cross threads.
pub struct SharedGlobalState {
    pub loader: Arc<AssemblyLoader>,
    pub pinvoke: NativeLibraries,
    pub sync_blocks: SyncBlockManager,
    pub thread_manager: Arc<ThreadManager>,
    pub(crate) workers: crate::threading::workers::WorkerRegistry,
    #[cfg(feature = "multithreading")]
    pub(crate) entry_thread: crate::threading::workers::EntryThread,
    pub(crate) pool: crate::threading::pool::ThreadPool,
    pub(crate) wait_objects: crate::threading::wait_objects::WaitObjects,
    /// Orders byte transfers on storage whose address has been issued, and every
    /// transfer through an unmanaged address.
    pub(crate) transfer_lock: dotnet_utils::sync::TransferLock,
    pub(crate) process: crate::process::Process,
    #[cfg(feature = "multithreading")]
    fatal_exception: Mutex<Option<dotnet_vm_data::ManagedException>>,
    #[cfg(feature = "multithreading")]
    fatal_worker_error: Mutex<Option<crate::error::VmError>>,
    pending_finalizer_arenas: AtomicUsize,
    finalizer_work_wake: Arc<crate::wake::WakeSource>,
    #[cfg(feature = "multithreading")]
    pub(crate) finalizers: crate::finalizers::Finalizers,
    /// Whether the finalizer thread and the canonical service thread were started.
    #[cfg(feature = "multithreading")]
    pub(crate) finalizer_started: AtomicBool,
    /// Homes canonical shared objects in the retained arena of the canonical service thread.
    #[cfg(feature = "multithreading")]
    pub(crate) canonical: crate::threading::canonical::CanonicalService,
    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) collect_between_canonical_lookups: Arc<std::sync::atomic::AtomicBool>,
    /// Test fault: the canonical service thread panics before it opens the service.
    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) panic_canonical_startup: AtomicBool,
    #[cfg(feature = "multithreading")]
    pub(crate) finalizer_shutdown: AtomicBool,
    pub metrics: Arc<RuntimeMetrics>,
    pub tracer: Tracer,
    pub tracer_enabled: Arc<AtomicBool>,
    pub empty_generics: GenericLookup,
    /// Grouped caches for type resolution and layout computation
    pub caches: Arc<GlobalCaches>,
    /// The resolver over `loader` and `caches`. Built once here because execution contexts ask
    /// for it on most instructions, and building one allocates and clones three `Arc`s.
    pub(crate) resolver: crate::resolver::VmResolverService,
    pub statics: Arc<StaticStorageManager>,
    pub gc_handles: dotnet_runtime_memory::handles::SharedGcHandles,
    pub last_instructions: Arc<Mutex<InstructionRingBuffer>>,
    abort_requested: Arc<AbortControl>,
    pub gc_coordinator: Arc<GCCoordinator>,
    /// Canonical literal objects; every arena traces this table until VM shutdown.
    pub(crate) interned_strings: DashMap<Vec<u16>, dotnet_value::object::ObjectPtr>,
    #[cfg(feature = "multithreading")]
    pub reflection_registry: SharedReflectionRegistry,
    pub resolution_shared_cache: OnceLock<Arc<crate::context::ResolutionShared>>,
    /// The support assembly's `RuntimeAsync` methods that the VM calls, found on first use.
    pub(crate) runtime_async_methods: OnceLock<crate::stack::runtime_async::RuntimeAsyncMethods>,
    pub app_context_switches: DashMap<String, bool>,
}

#[cfg(all(test, not(feature = "multithreading")))]
static_assertions::assert_not_impl_all!(SharedGlobalState: Send);

impl GlobalCaches {
    /// Classifies `method` as intrinsic or not, computing the answer once per method.
    ///
    /// Every call dispatch asks this. The uncached classification formats the declaring type's
    /// name into a registry key and, on a registry miss, walks the method's custom attributes, so
    /// it must not run per call. The answer depends only on the method's metadata and the
    /// registry, both fixed for the lifetime of these caches.
    pub(crate) fn classify_intrinsic(
        &self,
        method: &MethodDescription,
        loader: &AssemblyLoader,
    ) -> Option<crate::intrinsics::IntrinsicMetadata> {
        if let Some(cached) = self.intrinsic_cache.get(method) {
            return cached;
        }
        let result =
            crate::intrinsics::classify_intrinsic(method, loader, Some(&self.intrinsic_registry));
        self.intrinsic_cache.insert(method.clone(), result);
        result
    }

    pub fn get_method_info(
        &self,
        method: MethodDescription,
        generics: &GenericLookup,
        shared: Arc<SharedGlobalState>,
    ) -> Result<MethodInfo<'static>, TypeResolutionError> {
        self.method_info_cache.record_key_clones(2);
        let key = (method.clone(), generics.clone());
        if let Some(cached) = self
            .method_info_cache
            .try_get_with_front(&key, &METHOD_INFO_FRONT_CACHE)
        {
            return Ok((*cached).clone());
        }
        let built = crate::build_method_info(method, generics, shared.clone())?;
        let built_arc = Arc::new(built.clone());
        if self.method_info_cache.front_cache_enabled() {
            // Retaining the compound key for the L1 fill makes the L2 insertion clone both key
            // components; the disabled path moves the key directly into L2.
            self.method_info_cache.record_key_clones(2);
        }
        self.method_info_cache
            .insert_with_front(key, built_arc, &METHOD_INFO_FRONT_CACHE);
        Ok(built)
    }
}

/// Reports this runtime's cumulative metrics to the profiler until the runtime is dropped.
///
/// Multithreaded builds only: the profiler's drain thread reads the counters, and single-threaded
/// builds share `RuntimeMetrics` through executor-confined handles.
#[cfg(feature = "multithreading")]
fn register_profiler_counters(metrics: &Arc<RuntimeMetrics>) {
    use std::sync::atomic::Ordering::Relaxed;
    dotnet_profiler::register_counters(|| {
        let metrics = Arc::downgrade(metrics);
        move |report: &mut dyn FnMut(&'static str, &'static str, u64)| {
            let Some(metrics) = metrics.upgrade() else {
                return false;
            };
            report("GC collections", "", metrics.gc_pause_count.load(Relaxed));
            report("GC pause µs", "", metrics.gc_pause_total_us.load(Relaxed));
            report(
                "Monitor contentions",
                "",
                metrics.lock_contention_count.load(Relaxed),
            );
            report(
                "Monitor contention µs",
                "",
                metrics.lock_contention_total_us.load(Relaxed),
            );
            for kind in dotnet_metrics::CacheKind::ALL {
                let (hits, misses) = metrics.cache_event_counts(kind);
                report("Cache hits", kind.as_key(), hits);
                report("Cache misses", kind.as_key(), misses);
            }
            true
        }
    });
}

impl SharedGlobalState {
    /// The right to take the transfer lock for one byte transfer on this runtime's storage.
    #[inline(always)]
    pub fn transfer_permit(&self) -> dotnet_utils::sync::TransferPermit<'_> {
        self.transfer_lock.permit()
    }

    pub fn new(loader: Arc<AssemblyLoader>) -> Self {
        // The first runtime in the process starts the profiler capture, if one is configured,
        // before any executor registers its thread.
        dotnet_profiler::start_from_env();
        let tracer = Tracer::new();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "no-MT global state is executor-confined; Arc preserves feature-neutral metrics ownership"
        )]
        let metrics = Arc::new(RuntimeMetrics::new());
        #[cfg(feature = "multithreading")]
        register_profiler_counters(&metrics);
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "no-MT global caches are executor-confined; Arc preserves feature-neutral ownership"
        )]
        let caches = Arc::new(GlobalCaches::new(&loader, &tracer, Arc::clone(&metrics)));

        let tracer_enabled = Arc::new(AtomicBool::new(tracer.is_enabled()));

        let stw_in_progress = Arc::new(AtomicBool::new(false));

        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "no-MT static storage is executor-confined; Arc preserves feature-neutral ownership"
        )]
        let statics = Arc::new(StaticStorageManager::new());
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "no-MT instruction history is executor-confined; Arc preserves feature-neutral ownership"
        )]
        let last_instructions = Arc::new(Mutex::new(InstructionRingBuffer::new()));

        let resolver =
            crate::resolver::VmResolverService::from_parts(loader.clone(), caches.clone());
        let state = Self {
            pinvoke: {
                let p = NativeLibraries::new(loader.get_root())
                    .with_search_dirs(loader.native_search_dirs());
                #[cfg(feature = "fuzzing")]
                let p = p.with_sandbox(Arc::new(dotnet_pinvoke::DenySandbox));
                p
            },
            loader,
            sync_blocks: SyncBlockManager::new(),
            thread_manager: ThreadManager::new(stw_in_progress.clone()),
            workers: crate::threading::workers::WorkerRegistry::default(),
            #[cfg(feature = "multithreading")]
            entry_thread: Default::default(),
            pool: crate::threading::pool::ThreadPool::default(),
            wait_objects: crate::threading::wait_objects::WaitObjects::default(),
            transfer_lock: dotnet_utils::sync::TransferLock::new(),
            process: crate::process::Process::from_host(),
            #[cfg(feature = "multithreading")]
            fatal_exception: Mutex::new(None),
            #[cfg(feature = "multithreading")]
            fatal_worker_error: Mutex::new(None),
            pending_finalizer_arenas: AtomicUsize::new(0),
            finalizer_work_wake: Arc::new(crate::wake::WakeSource::default()),
            #[cfg(feature = "multithreading")]
            finalizers: Default::default(),
            #[cfg(feature = "multithreading")]
            finalizer_started: AtomicBool::new(false),
            #[cfg(feature = "multithreading")]
            finalizer_shutdown: AtomicBool::new(false),
            metrics,
            tracer,
            tracer_enabled,
            empty_generics: GenericLookup::default(),
            caches,
            resolver,
            statics,
            gc_handles: Default::default(),
            last_instructions,
            abort_requested: Arc::new(AbortControl {
                requested: AtomicBool::new(false),
                wake_source: Arc::new(crate::wake::WakeSource::default()),
            }),
            gc_coordinator: Arc::new(GCCoordinator::new(stw_in_progress.clone())),
            interned_strings: DashMap::new(),
            #[cfg(feature = "multithreading")]
            canonical: Default::default(),
            #[cfg(all(test, feature = "multithreading"))]
            collect_between_canonical_lookups: Default::default(),
            #[cfg(all(test, feature = "multithreading"))]
            panic_canonical_startup: AtomicBool::new(false),
            #[cfg(feature = "multithreading")]
            reflection_registry: SharedReflectionRegistry::new(),
            resolution_shared_cache: OnceLock::new(),
            runtime_async_methods: OnceLock::new(),
            app_context_switches: {
                let switches = DashMap::new();
                switches.insert("System.Globalization.Invariant".to_string(), true);
                switches.insert(
                    "System.Globalization.PredefinedCulturesOnly".to_string(),
                    true,
                );
                switches
            },
        };

        state
            .thread_manager
            .set_coordinator(Arc::downgrade(&state.gc_coordinator));

        state
    }

    /// Sets what ends the host's process if the VM ends while the thread in
    /// [`Executor::run`](crate::Executor::run) or
    /// [`Executor::run_entrypoint`](crate::Executor::run_entrypoint) is in a native call.
    ///
    /// That thread is then abandoned and never returns to the host. The hook gets the result that
    /// `run` would have returned. It is called at most once, on a VM thread that holds no lock and
    /// borrows no arena, when every other thread of the VM has stopped or is abandoned in native
    /// code. It has to end the process. It must not wait for the entry thread or call
    /// [`Self::shutdown_workers`], which would wait for the thread that the hook runs on.
    ///
    /// Without a hook, `run` returns after the native call has. Threads other than the entry
    /// thread do not need one.
    ///
    /// # Panics
    /// If the VM has a hook already. A VM with a hook also panics if a second executor runs an
    /// entry point while the first one does.
    #[cfg(feature = "multithreading")]
    pub fn set_exit_hook(&self, hook: crate::ExitHook) {
        self.entry_thread.set_hook(hook);
    }

    /// Reap native workers after all executors that belong to this entry point have stopped.
    /// A worker in native code is abandoned: its OS thread, this VM and all arenas that still exist
    /// then stay until the process exits.
    /// Do not call while this thread is registered with the GC coordinator.
    pub fn shutdown_workers(&self) {
        #[cfg(feature = "multithreading")]
        {
            self.finalizer_shutdown.store(true, Ordering::Release);
            self.abort_signal().request_abort();
            self.workers
                .shutdown(|| self.thread_manager.shutdown_retired());
        }
        #[cfg(not(feature = "multithreading"))]
        self.workers.shutdown();
    }

    pub(crate) fn has_pending_finalizers(&self) -> bool {
        #[cfg(feature = "multithreading")]
        if self.finalizer_started.load(Ordering::Acquire) {
            return self.finalizers.is_pending();
        }
        self.pending_finalizer_arenas.load(Ordering::Acquire) != 0
    }

    pub(crate) fn publish_finalizers(&self, heap: &HeapManager<'_>, active: bool) {
        // INVARIANT: F1.FinalizerPublication — only this arena's owner changes its contribution.
        if heap.finalizers_published.replace(active) != active {
            if active {
                self.pending_finalizer_arenas.fetch_add(1, Ordering::AcqRel);
            } else {
                self.pending_finalizer_arenas.fetch_sub(1, Ordering::AcqRel);
            }
        }
        self.finalizer_work_wake.notify();
    }

    pub(crate) fn subscribe_finalizer_work_wake(
        &self,
        endpoint: &Arc<crate::wake::WakeEndpoint>,
    ) -> crate::wake::WakeSubscription {
        self.finalizer_work_wake.subscribe(endpoint)
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn notify_finalizer_service_started(&self) {
        self.finalizer_work_wake.notify();
    }

    /// Returns the narrow thread-safe handle for requesting executor cancellation.
    pub fn abort_signal(&self) -> AbortSignal {
        AbortSignal(Arc::clone(&self.abort_requested))
    }

    pub(crate) fn subscribe_abort_wake(
        &self,
        endpoint: &Arc<crate::wake::WakeEndpoint>,
    ) -> crate::wake::WakeSubscription {
        self.abort_requested.wake_source.subscribe(endpoint)
    }

    /// Returns whether an abort has been requested for this executor.
    pub(crate) fn is_abort_requested(&self) -> bool {
        self.abort_requested.requested.load(Ordering::SeqCst)
    }

    /// Ends the process for guest code: every executor stops at its next abort check, without
    /// running guest finally blocks.
    pub(crate) fn end_process(&self, end: crate::process::ProcessEnd) {
        // Publish how the process ended before signaling executors through the abort flag.
        self.process.end(end);
        self.abort_signal().request_abort();
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn report_fatal_exception(&self, exception: dotnet_vm_data::ManagedException) {
        let mut fatal = self.fatal_exception.lock();
        if fatal.is_none() {
            *fatal = Some(exception);
        }
        // Publish the exception before signaling executors through the existing abort flag.
        self.abort_signal().request_abort();
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn fatal_exception(&self) -> Option<dotnet_vm_data::ManagedException> {
        self.fatal_exception.lock().clone()
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn report_worker_error(&self, error: crate::error::VmError) {
        let mut fatal = self.fatal_worker_error.lock();
        if fatal.is_none() {
            *fatal = Some(error);
        }
        self.abort_signal().request_abort();
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn fatal_worker_error(&self) -> Option<crate::error::VmError> {
        self.fatal_worker_error.lock().clone()
    }

    pub fn get_cache_stats(&self) -> CacheStats {
        self.metrics.cache_statistics(self.cache_sizes())
    }

    pub fn get_runtime_metrics_snapshot(&self) -> RuntimeMetricsSnapshot {
        #[cfg(feature = "multithreading")]
        let gc_pressure_by_arena = self
            .gc_coordinator
            .arena_gc_pressure_snapshot()
            .into_iter()
            .map(|(arena_id, metrics)| {
                (
                    arena_id.to_string(),
                    ArenaGcPressureSnapshot {
                        collection_trigger_count: metrics.collection_trigger_count,
                        peak_allocation_counter: metrics.peak_allocation_counter,
                    },
                )
            })
            .collect();
        #[cfg(not(feature = "multithreading"))]
        let gc_pressure_by_arena = std::collections::BTreeMap::new();

        self.metrics
            .update_arena_gc_pressure_metrics(gc_pressure_by_arena);

        let cache_sizes = self.cache_sizes();
        let cache_stats = self.metrics.cache_statistics(cache_sizes);
        self.metrics.snapshot(cache_stats, cache_sizes)
    }

    fn cache_sizes(&self) -> CacheSizes {
        let mut caches = [CacheSize::default(); CacheKind::COUNT];
        for (kind, size) in self.caches.cache_size_reports() {
            caches[kind.as_index()] = size;
        }

        #[cfg(feature = "multithreading")]
        for (kind, size) in self.reflection_registry.cache_size_reports() {
            caches[kind.as_index()] = size;
        }

        CacheSizes {
            caches,
            assembly_type_info: (
                self.loader.type_cache_hits.load(Ordering::Relaxed),
                self.loader.type_cache_misses.load(Ordering::Relaxed),
                self.loader.type_cache_size(),
            ),
            assembly_method_info: (
                self.loader.method_cache_hits.load(Ordering::Relaxed),
                self.loader.method_cache_misses.load(Ordering::Relaxed),
                self.loader.method_cache_size(),
            ),
        }
    }

    pub fn resolution_shared(self: &Arc<Self>) -> Arc<crate::context::ResolutionShared> {
        self.resolution_shared_cache
            .get_or_init(|| {
                #[allow(
                    clippy::arc_with_non_send_sync,
                    reason = "no-MT resolver state is executor-confined; Arc preserves feature-neutral ownership"
                )]
                let shared = Arc::new(crate::context::ResolutionShared::new(
                    self.loader.clone(),
                    self.caches.clone(),
                    Some(Arc::downgrade(self)),
                ));
                shared
            })
            .clone()
    }
}

impl dotnet_runtime_memory::MemoryOrderingHost for SharedGlobalState {
    fn tracer_enabled_relaxed(&self) -> bool {
        self.tracer_enabled.load(Ordering::Relaxed)
    }
}

impl dotnet_runtime_memory::MemorySharedStateHost for SharedGlobalState {
    fn gc_handles(&self) -> &dotnet_runtime_memory::handles::SharedGcHandles {
        &self.gc_handles
    }

    fn trace_gc_resurrection(&self, indent: usize, obj_type_name: &str, addr: usize) {
        self.tracer
            .trace_gc_resurrection(indent, obj_type_name, addr);
    }
}

impl Drop for SharedGlobalState {
    fn drop(&mut self) {
        // Only pay cache-lock costs when the tracer is actually consuming the stats.
        if self.tracer_enabled.load(Ordering::Relaxed) {
            let stats = self.get_cache_stats();
            self.tracer
                .msg(TraceLevel::Info, 0, format_args!("{}", stats));
        }
    }
}

// SAFETY: F5.TracesEveryGcRef — the tables contain reflection-object pointers published
// under the owner mutation. With an active service, new objects use its long-lived arena;
// otherwise the allocating arena remains registered until shutdown. The tables root each
// winner. ObjectRef::trace marks local objects and records foreign ones for the cross-arena
// fixed point.
#[cfg(feature = "multithreading")]
unsafe impl<'gc> Collect<'gc> for SharedReflectionRegistry {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        fn trace_objects<'gc, K: Eq + std::hash::Hash, Tr: Trace<'gc>>(
            objects: &DashMap<K, dotnet_value::object::ObjectPtr>,
            cc: &mut Tr,
        ) {
            for entry in objects.iter() {
                // SAFETY: F1.StwParked; F6.NoEscapeAcrossArena — the table roots the
                // allocation and STW retains its owner. This temporary handle is only
                // used by ObjectRef's owner-aware trace.
                let object = ObjectRef(Some(unsafe {
                    gc_arena::Gc::from_ptr(entry.value().as_ptr().cast())
                }));
                object.trace(cc);
            }
        }
        trace_objects(&self.runtime_type_objects, cc);
        trace_objects(&self.runtime_method_objects, cc);
        trace_objects(&self.runtime_field_objects, cc);
        trace_objects(&self.runtime_accessor_member_objects, cc);
        trace_objects(&self.runtime_assembly_objects, cc);
    }
}

/// Thread-local reflection caches stored inside the GC arena root.
///
/// The `RefCell` fields here are intentional and load-bearing for the `gc_arena` model:
/// `Collect::trace` is called with `&self`, and reflection operations frequently reach this
/// state through shared borrows (for example trait methods that only take `&self`). We still
/// need to mutate these caches on that path, so interior mutability is required.
///
/// In other words, these `RefCell`s are not borrow-checker convenience; they are what allows
/// this type to be both `Collect`-traceable and writable from shared arena access patterns.
pub struct ReflectionLocalState<'gc> {
    pub runtime_asms: RefCell<HashMap<ResolutionS, ObjectRef<'gc>>>,
    pub runtime_asm_resolutions: RefCell<HashMap<ObjectRef<'gc>, ResolutionS>>,
    pub runtime_types: RefCell<HashMap<RuntimeType, ObjectRef<'gc>>>,
    pub runtime_types_list: RefCell<Vec<RuntimeType>>,
    pub runtime_methods: RefCell<Vec<(MethodDescription, GenericLookup)>>,
    pub runtime_method_objs: RefCell<HashMap<(MethodDescription, GenericLookup), ObjectRef<'gc>>>,
    pub runtime_fields: RefCell<Vec<(FieldDescription, GenericLookup)>>,
    pub runtime_field_objs: RefCell<HashMap<(FieldDescription, GenericLookup), ObjectRef<'gc>>>,
    pub runtime_accessor_member_objs:
        RefCell<HashMap<(MethodDescription, GenericLookup), ObjectRef<'gc>>>,
}

impl<'gc> ReflectionLocalState<'gc> {
    /// Drop hydrated object caches when an execution segment has finished. Shared canonical
    /// registries remain authoritative; metadata vectors keep their stable handle indices.
    #[cfg(feature = "multithreading")]
    pub(crate) fn clear_object_caches(&mut self) {
        self.runtime_asms.get_mut().clear();
        self.runtime_asm_resolutions.get_mut().clear();
        self.runtime_types.get_mut().clear();
        self.runtime_method_objs.get_mut().clear();
        self.runtime_field_objs.get_mut().clear();
        self.runtime_accessor_member_objs.get_mut().clear();
    }

    pub fn new() -> Self {
        Self {
            runtime_asms: RefCell::new(HashMap::new()),
            runtime_asm_resolutions: RefCell::new(HashMap::new()),
            runtime_types: RefCell::new(HashMap::new()),
            runtime_types_list: RefCell::new(vec![]),
            runtime_methods: RefCell::new(vec![]),
            runtime_method_objs: RefCell::new(HashMap::new()),
            runtime_fields: RefCell::new(vec![]),
            runtime_field_objs: RefCell::new(HashMap::new()),
            runtime_accessor_member_objs: RefCell::new(HashMap::new()),
        }
    }
}

impl<'gc> Default for ReflectionLocalState<'gc> {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: F5.TracesEveryGcRef — `ReflectionLocalState` traces every `ObjectRef<'gc>` stored in its reflection cache
// maps. The companion vectors (`runtime_types_list`, `runtime_methods`, `runtime_fields`) contain
// no GC-managed references.
unsafe impl<'gc> Collect<'gc> for ReflectionLocalState<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        for o in self.runtime_asms.borrow().values() {
            o.trace(cc);
        }
        for o in self.runtime_asm_resolutions.borrow().keys() {
            o.trace(cc);
        }
        for o in self.runtime_types.borrow().values() {
            o.trace(cc);
        }
        for o in self.runtime_method_objs.borrow().values() {
            o.trace(cc);
        }
        for o in self.runtime_field_objs.borrow().values() {
            o.trace(cc);
        }
        for o in self.runtime_accessor_member_objs.borrow().values() {
            o.trace(cc);
        }
    }
}

/// GC-managed state local to a single thread's arena.
pub struct ArenaLocalState<'gc> {
    pub(crate) wake: Arc<crate::wake::WakeEndpoint>,
    pub heap: HeapManager<'gc>,
    pub reflection: ReflectionLocalState<'gc>,
    pub(crate) enum_infos: RefCell<
        HashMap<
            (TypeDescription, dotnet_types::generics::ConcreteType),
            crate::stack::ops::EnumInfoCacheEntry<'gc>,
        >,
    >,
    pub active_borrows: Cell<usize>,
    pub pinvoke_last_error: i32,
    pub(crate) managed_threads: ManagedThreadLocalState<'gc>,
}

// SAFETY: F5.TracesEveryGcRef and F11.PInvokeLastErrorArenaLocal — `ArenaLocalState` correctly
// traces all GC-managed fields in its `trace` implementation.
// This includes the `heap`, nested `reflection` cache state, and parent-arena-local
// `managed_threads` registry. The `active_borrows` and `pinvoke_last_error` fields are non-GC
// scalars with no GC references. The arena-owned `pinvoke_last_error` `i32` is therefore
// intentionally not traced.
unsafe impl<'gc> Collect<'gc> for ArenaLocalState<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.heap.trace(cc);
        self.reflection.trace(cc);
        for entry in self.enum_infos.borrow().values() {
            entry.info.trace(cc);
            for name in &entry.name_objects {
                name.trace(cc);
            }
        }
        self.managed_threads.trace(cc);
    }
}

impl<'gc> ArenaLocalState<'gc> {
    pub fn new() -> Self {
        Self::with_wake(
            Arc::new(crate::wake::WakeEndpoint::new()),
            crate::threading::local::next_managed_id(),
        )
    }

    pub(crate) fn with_wake(wake: Arc<crate::wake::WakeEndpoint>, managed_id: i32) -> Self {
        Self {
            managed_threads: ManagedThreadLocalState::new(&wake, managed_id),
            wake,
            heap: HeapManager::new(),
            reflection: ReflectionLocalState::new(),
            enum_infos: RefCell::new(HashMap::new()),
            active_borrows: Cell::new(0),
            pinvoke_last_error: 0,
        }
    }
}

impl<'gc> Default for ArenaLocalState<'gc> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ReflectionRegistry<'a, 'gc> {
    local: &'a ReflectionLocalState<'gc>,
}

impl<'a, 'gc> ReflectionRegistry<'a, 'gc> {
    pub fn new(local: &'a ReflectionLocalState<'gc>) -> Self {
        Self { local }
    }

    pub fn asms_read(&self) -> Ref<'a, HashMap<ResolutionS, ObjectRef<'gc>>> {
        self.local.runtime_asms.borrow()
    }

    pub fn asms_write(&self) -> RefMut<'a, HashMap<ResolutionS, ObjectRef<'gc>>> {
        self.local.runtime_asms.borrow_mut()
    }

    pub fn asm_resolutions_read(&self) -> Ref<'a, HashMap<ObjectRef<'gc>, ResolutionS>> {
        self.local.runtime_asm_resolutions.borrow()
    }

    pub fn asm_resolutions_write(&self) -> RefMut<'a, HashMap<ObjectRef<'gc>, ResolutionS>> {
        self.local.runtime_asm_resolutions.borrow_mut()
    }

    pub fn types_read(&self) -> Ref<'a, HashMap<RuntimeType, ObjectRef<'gc>>> {
        self.local.runtime_types.borrow()
    }

    pub fn types_write(&self) -> RefMut<'a, HashMap<RuntimeType, ObjectRef<'gc>>> {
        self.local.runtime_types.borrow_mut()
    }

    pub fn types_list_read(&self) -> Ref<'a, Vec<RuntimeType>> {
        self.local.runtime_types_list.borrow()
    }

    pub fn types_list_write(&self) -> RefMut<'a, Vec<RuntimeType>> {
        self.local.runtime_types_list.borrow_mut()
    }

    pub fn methods_read(&self) -> Ref<'a, Vec<(MethodDescription, GenericLookup)>> {
        self.local.runtime_methods.borrow()
    }

    pub fn methods_write(&self) -> RefMut<'a, Vec<(MethodDescription, GenericLookup)>> {
        self.local.runtime_methods.borrow_mut()
    }

    pub fn method_objs_read(
        &self,
    ) -> Ref<'a, HashMap<(MethodDescription, GenericLookup), ObjectRef<'gc>>> {
        self.local.runtime_method_objs.borrow()
    }

    pub fn method_objs_write(
        &self,
    ) -> RefMut<'a, HashMap<(MethodDescription, GenericLookup), ObjectRef<'gc>>> {
        self.local.runtime_method_objs.borrow_mut()
    }

    pub fn fields_read(&self) -> Ref<'a, Vec<(FieldDescription, GenericLookup)>> {
        self.local.runtime_fields.borrow()
    }

    pub fn fields_write(&self) -> RefMut<'a, Vec<(FieldDescription, GenericLookup)>> {
        self.local.runtime_fields.borrow_mut()
    }

    pub fn field_objs_read(
        &self,
    ) -> Ref<'a, HashMap<(FieldDescription, GenericLookup), ObjectRef<'gc>>> {
        self.local.runtime_field_objs.borrow()
    }

    pub fn field_objs_write(
        &self,
    ) -> RefMut<'a, HashMap<(FieldDescription, GenericLookup), ObjectRef<'gc>>> {
        self.local.runtime_field_objs.borrow_mut()
    }

    pub fn accessor_member_objs_read(
        &self,
    ) -> Ref<'a, HashMap<(MethodDescription, GenericLookup), ObjectRef<'gc>>> {
        self.local.runtime_accessor_member_objs.borrow()
    }

    pub fn accessor_member_objs_write(
        &self,
    ) -> RefMut<'a, HashMap<(MethodDescription, GenericLookup), ObjectRef<'gc>>> {
        self.local.runtime_accessor_member_objs.borrow_mut()
    }
}

#[cfg(test)]
mod abort_signal_tests {
    use super::*;

    #[cfg(feature = "multithreading")]
    #[test]
    fn first_fatal_exception_requests_abort_and_is_preserved() {
        let loader = AssemblyLoader::new_bare("fatal-worker-test".to_owned()).unwrap();
        let shared = SharedGlobalState::new(Arc::new(loader));
        let exception = |message: &str| dotnet_vm_data::ManagedException {
            type_name: "System.Exception".into(),
            message: Some(message.into()),
            stack_trace: None,
        };
        shared.report_fatal_exception(exception("first"));
        shared.report_fatal_exception(exception("second"));
        assert!(shared.is_abort_requested());
        assert_eq!(shared.fatal_exception(), Some(exception("first")));
    }

    #[test]
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the test confines the loader to one thread"
    )]
    fn finalizer_publication_counts_arenas_once() {
        let loader = AssemblyLoader::new_bare("finalizer-count-test".to_owned()).unwrap();
        let shared = SharedGlobalState::new(Arc::new(loader));
        let first = HeapManager::new();
        let second = HeapManager::new();
        shared.publish_finalizers(&first, true);
        shared.publish_finalizers(&first, true);
        shared.publish_finalizers(&second, true);
        shared.publish_finalizers(&first, false);
        assert!(shared.has_pending_finalizers());
        shared.publish_finalizers(&first, false);
        shared.publish_finalizers(&second, false);
        assert!(!shared.has_pending_finalizers());
    }

    #[test]
    fn cloned_signal_requests_abort_on_shared_flag_and_wakes_subscribers() {
        let control = Arc::new(AbortControl {
            requested: AtomicBool::new(false),
            wake_source: Arc::new(crate::wake::WakeSource::default()),
        });
        let signal = AbortSignal(Arc::clone(&control));
        let endpoint = Arc::new(crate::wake::WakeEndpoint::new());
        let _subscription = control.wake_source.subscribe(&endpoint);
        let observed = endpoint.observe();

        signal.clone().request_abort();

        assert!(control.requested.load(Ordering::Relaxed));
        assert_ne!(endpoint.observe(), observed);
    }
}

#[cfg(test)]
#[allow(
    clippy::arc_with_non_send_sync,
    reason = "the cache API takes Arc metrics in every feature mode; this test never shares them between threads"
)]
mod global_cache_registry_tests {
    use super::*;

    #[test]
    fn construction_reports_every_registry_cache_once() {
        let loader = AssemblyLoader::new_bare("global-cache-registry-test".to_owned())
            .expect("bare assembly loader must initialize");
        let caches = GlobalCaches::new(&loader, &Tracer::new(), Arc::new(RuntimeMetrics::new()));

        let reports = caches.cache_size_reports().collect::<Vec<_>>();
        assert_eq!(
            reports.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(),
            CacheKind::GLOBAL
        );
        assert!(
            reports
                .iter()
                .all(|(_, size)| size.entries == 0 && size.pointer_bytes == 0)
        );

        assert_eq!(caches.layout_cache.front_cache_capacity(), None);
        assert_eq!(caches.intrinsic_cache.front_cache_capacity(), None);
        assert_eq!(caches.intrinsic_field_cache.front_cache_capacity(), None);
        assert!(caches.hierarchy_cache.front_cache_capacity().is_some());
        assert!(caches.vmt_cache.front_cache_capacity().is_some());
        assert_eq!(
            caches.static_field_layout_cache.front_cache_capacity(),
            None
        );
        assert_eq!(
            caches.instance_field_layout_cache.front_cache_capacity(),
            None
        );
        assert_eq!(caches.value_type_cache.front_cache_capacity(), None);
        assert_eq!(caches.has_finalizer_cache.front_cache_capacity(), None);
        assert_eq!(caches.overrides_cache.front_cache_capacity(), None);
        assert!(caches.method_info_cache.front_cache_capacity().is_some());
        assert_eq!(caches.delegate_dispatch_cache.front_cache_capacity(), None);
    }
}
