use crate::wake::WakeSource;
#[cfg(feature = "multithreading")]
use crate::wake::WakeSubscription;
use crate::{context::ResolutionContext, layout::static_fields};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{
    TypeDescription,
    error::{MemoryAccessError, TypeResolutionError},
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    resolution::ResolutionS,
};
use dotnet_utils::{
    DebugStr,
    sync::{Arc, AtomicU64, ExposureFlag, Mutex, OrderedMutex, Ordering, RwLock, levels},
};
use dotnet_value::{
    layout::{FieldKey, FieldLayout, FieldLayoutManager, GcDesc, HasLayout, LayoutManager, Scalar},
    object::ObjectRef,
    storage::FieldStorage,
};
use dotnetdll::prelude::{BaseType, TypeSource, UserType};
use gc_arena::{Collect, collect::Trace};
use std::{
    collections::{HashMap, HashSet},
    fmt::{Debug, Formatter},
};

/// One acquired snapshot contains both the state and its initializing owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitState {
    Uninitialized,
    Initializing(u64),
    Initialized,
    Failed,
}

#[derive(Clone, Copy, Debug)]
enum InitEvent {
    Claim(u64),
    NoConstructor,
    Publish(u64),
    Fail(u64),
}

impl InitState {
    fn encode(self) -> u64 {
        match self {
            Self::Uninitialized => 0,
            Self::Initialized => 1,
            Self::Failed => 2,
            Self::Initializing(owner) => {
                assert_ne!(owner, 0, "initializer owner must be nonzero");
                owner
                    .checked_add(2)
                    .expect("initializer owner exceeds state encoding")
            }
        }
    }

    fn decode(word: u64) -> Self {
        match word {
            0 => Self::Uninitialized,
            1 => Self::Initialized,
            2 => Self::Failed,
            owner => Self::Initializing(owner - 2),
        }
    }

    fn transition(self, event: InitEvent) -> Option<Self> {
        match (self, event) {
            (Self::Uninitialized, InitEvent::Claim(owner))
                if owner != 0 && owner <= u64::MAX - 2 =>
            {
                Some(Self::Initializing(owner))
            }
            (Self::Uninitialized, InitEvent::NoConstructor) => Some(Self::Initialized),
            (Self::Initializing(owner), InitEvent::Publish(actor)) if owner == actor => {
                Some(Self::Initialized)
            }
            (Self::Initializing(owner), InitEvent::Fail(actor)) if owner == actor => {
                Some(Self::Failed)
            }
            _ => None,
        }
    }

    pub fn is_initializing(self) -> bool {
        matches!(self, Self::Initializing(_))
    }
}

/// Synchronization-only state can be retained by a frame without retaining GC references.
#[derive(Debug)]
struct Initialization {
    word: AtomicU64,
    mutex: OrderedMutex<levels::StaticInitMutex, ()>,
    wake_source: Arc<WakeSource>,
}

impl Initialization {
    fn state(&self) -> InitState {
        InitState::decode(self.word.load(Ordering::Acquire))
    }

    fn transition(&self, state: InitState, event: InitEvent) -> bool {
        let Some(next) = state.transition(event) else {
            return false;
        };
        self.word
            .compare_exchange(
                state.encode(),
                next.encode(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn finish(&self, owner: u64, success: bool) {
        let lock = self.mutex.lock();
        let event = if success {
            InitEvent::Publish(owner)
        } else {
            InitEvent::Fail(owner)
        };
        let published = self.transition(InitState::Initializing(owner), event);
        drop(lock);
        if published {
            self.wake_source.notify();
        }
    }

    fn notify_waiters(&self) {
        self.wake_source.notify();
    }
}

/// Owns the obligation to publish completion; Drop only changes synchronization state.
#[derive(Debug)]
pub struct InitializerClaim {
    initialization: Arc<Initialization>,
    owner: u64,
    armed: bool,
}

// INVARIANT: F6.InitializerClaimLifetime — the claim retains only an atomic word, synchronization
// primitives, an owner ID and an armed bit. Its destructor only publishes failure and notifies.
impl InitializerClaim {
    pub fn succeed(&mut self) {
        self.initialization.finish(self.owner, true);
        self.armed = false;
    }
    pub fn fail(&mut self) {
        self.initialization.finish(self.owner, false);
        self.armed = false;
    }
}

impl Drop for InitializerClaim {
    fn drop(&mut self) {
        // INVARIANT: F6.InitializerClaimLifetime — abandoned execution publishes failure without managed code or GC references.
        if self.armed {
            self.initialization.finish(self.owner, false);
        }
    }
}

/// Shared through `Arc`: field bytes and their initialization obligation must have one identity.
pub struct StaticStorage {
    initialization: Arc<Initialization>,
    /// Storage for static fields. Access must use atomic operations
    /// for thread-safety.
    pub storage: FieldStorage,
    /// Traced exception retained when initialization fails.
    failure: RwLock<Option<FieldStorage>>,
    /// Set once an address into `storage` has been issued as an integer or to native
    /// code. Read and set under `storage`'s lock.
    exposed: ExposureFlag,
}

impl StaticStorage {
    /// The flag that decides whether a transfer on `storage` takes the transfer lock.
    /// Read it only while holding `storage`'s lock, and keep the lock for the transfer.
    pub fn exposed(&self) -> &ExposureFlag {
        &self.exposed
    }

    /// Records that an address into `storage` is about to be issued.
    pub fn expose(&self) {
        self.storage
            .with_data_block_mut(|_, _| self.exposed.expose());
    }

    pub fn init_state(&self) -> InitState {
        self.initialization.state()
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn subscribe_wake(&self, notify: Arc<dyn Fn() + Send + Sync>) -> WakeSubscription {
        self.initialization.wake_source.subscribe_notify(notify)
    }

    pub fn layout(&self) -> Arc<FieldLayoutManager> {
        self.storage.layout().clone()
    }
}

// SAFETY: F5.TracesEveryGcRef — both field storage and the retained exception carrier
// are traced; the atomics and synchronization primitives contain no GC handles.
// FieldStorage is traced only during a stop-the-world pause, when mutators cannot modify it.
unsafe impl<'gc> Collect<'gc> for StaticStorage {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.storage.trace(cc);
        if let Some(failure) = self.failure.read().as_ref() {
            failure.trace(cc);
        }
    }
}

impl Debug for StaticStorage {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self.init_state() {
            InitState::Initialized => Debug::fmt(&self.storage, f),
            InitState::Initializing(_) => write!(f, "initializing"),
            InitState::Uninitialized => write!(f, "uninitialized"),
            InitState::Failed => write!(f, "failed"),
        }
    }
}

type StaticMap = HashMap<(TypeDescription, GenericLookup), Arc<StaticStorage>>;

#[derive(Default)]
struct ThreadStatics {
    entries: HashMap<(TypeDescription, GenericLookup, u64), Arc<StaticStorage>>,
    exited: HashSet<u64>,
}

pub struct StaticStorageManager {
    /// Thread-safe map of types to their static storage.
    /// We use a striped lock table for better performance and to allow concurrent access to different types,
    /// and each StaticStorage has its own locks for even more granularity.
    shards: [RwLock<StaticMap>; 16],
    // INVARIANT: F6.ThreadStaticRoot — live owners are traced; closing and creation share this lock.
    thread_statics: RwLock<ThreadStatics>,
    /// Loader-resolved canonical type arguments, remembered per raw spelling by `init` so the
    /// loader-free lookups (`get`, `get_init_state`, ...) agree with the keys `init` created.
    canonical_args: RwLock<HashMap<GenericLookup, dotnet_types::generics::GenericArgs>>,
    /// Active initialization dependencies, including independently parked segments on one thread.
    wait_graph: OrderedMutex<levels::StaticWaitGraph, WaitGraph>,
    pool_placeholder: FieldStorage,
    pool_placeholder_lock: Mutex<()>,
}

const NUM_SHARDS: usize = 16;

/// Maps a primitive `System.*` type definition to its signature element type.
fn primitive_base(td: &TypeDescription) -> Option<BaseType<ConcreteType>> {
    let def = td.definition();
    if def.namespace.as_deref() != Some("System") {
        return None;
    }
    Some(match def.name.as_ref() {
        "Boolean" => BaseType::Boolean,
        "Char" => BaseType::Char,
        "SByte" => BaseType::Int8,
        "Byte" => BaseType::UInt8,
        "Int16" => BaseType::Int16,
        "UInt16" => BaseType::UInt16,
        "Int32" => BaseType::Int32,
        "UInt32" => BaseType::UInt32,
        "Int64" => BaseType::Int64,
        "UInt64" => BaseType::UInt64,
        "Single" => BaseType::Float32,
        "Double" => BaseType::Float64,
        "IntPtr" => BaseType::IntPtr,
        "UIntPtr" => BaseType::UIntPtr,
        "Object" => BaseType::Object,
        "String" => BaseType::String,
        _ => return None,
    })
}

/// Resolution-independent form of a generic argument, used only for static-storage keys.
///
/// `ConcreteType` equality includes its metadata resolution, so one closed generic reached via
/// a `RuntimeType` (corlib-stamped primitives) and via a field operand (referencing-assembly
/// stamped) would otherwise get two storage entries. Primitives and structural shapes
/// (vectors, arrays, pointers) carry no resolution (`ResolutionS::NULL`); user types are
/// spelled as a `TypeDef` in their defining resolution, which unifies `TypeRef` and `TypeDef`
/// spellings. Without a loader, user types cannot be resolved and are left as spelled;
/// `StaticStorageManager::canonical_lookup` bridges that gap with the aliases `init` records.
fn canonical_concrete(ty: &ConcreteType, loader: Option<&AssemblyLoader>) -> ConcreteType {
    let canon_user = |source: ResolutionS,
                      user: UserType|
     -> (ResolutionS, UserType, Option<BaseType<ConcreteType>>) {
        match loader.and_then(|l| l.locate_type(source, user).ok()) {
            Some(td) => {
                let primitive = primitive_base(&td);
                (td.resolution, UserType::Definition(td.index), primitive)
            }
            None => (source, user, None),
        }
    };
    let rebuild = |modifiers_empty: bool, base: BaseType<ConcreteType>| {
        let source = if modifiers_empty {
            ResolutionS::NULL
        } else {
            ty.resolution()
        };
        ConcreteType::new(source, base)
    };
    match ty.get() {
        BaseType::Type {
            source: TypeSource::User(user),
            ..
        } => {
            let (resolution, user, primitive) = canon_user(ty.resolution(), *user);
            match primitive {
                Some(base) => ConcreteType::new(ResolutionS::NULL, base),
                None => ConcreteType::new(
                    resolution,
                    BaseType::Type {
                        source: TypeSource::User(user),
                        value_kind: None,
                    },
                ),
            }
        }
        BaseType::Type {
            source: TypeSource::Generic { base, parameters },
            ..
        } => {
            let (resolution, base, _) = canon_user(ty.resolution(), *base);
            let parameters = parameters
                .iter()
                .map(|p| canonical_concrete(p, loader))
                .collect();
            ConcreteType::new(
                resolution,
                BaseType::Type {
                    source: TypeSource::Generic { base, parameters },
                    value_kind: None,
                },
            )
        }
        BaseType::Vector(modifiers, inner) => rebuild(
            modifiers.is_empty(),
            BaseType::Vector(modifiers.clone(), canonical_concrete(inner, loader)),
        ),
        BaseType::Array(inner, shape) => rebuild(
            true,
            BaseType::Array(canonical_concrete(inner, loader), shape.clone()),
        ),
        BaseType::ValuePointer(modifiers, inner) => rebuild(
            modifiers.is_empty(),
            BaseType::ValuePointer(
                modifiers.clone(),
                inner.as_ref().map(|i| canonical_concrete(i, loader)),
            ),
        ),
        BaseType::FunctionPointer(_) => ty.clone(),
        primitive => ConcreteType::new(ResolutionS::NULL, primitive.clone()),
    }
}

#[derive(Default)]
struct WaitGraph {
    #[cfg(feature = "multithreading")]
    next: u64,
    edges: HashMap<u64, HashMap<u64, u64>>,
}

impl WaitGraph {
    #[cfg(feature = "multithreading")]
    fn insert(&mut self, waiter: u64, target: u64) -> u64 {
        self.next = self
            .next
            .checked_add(1)
            .expect("static wait identity exhausted");
        self.edges
            .entry(waiter)
            .or_default()
            .insert(self.next, target);
        self.next
    }

    fn remove(&mut self, waiter: u64, id: u64) {
        if let Some(edges) = self.edges.get_mut(&waiter) {
            edges.remove(&id);
            if edges.is_empty() {
                self.edges.remove(&waiter);
            }
        }
    }

    #[cfg(feature = "multithreading")]
    fn causes_cycle(&self, start: u64, target: u64) -> bool {
        let mut pending = vec![target];
        let mut visited = std::collections::HashSet::new();
        while let Some(current) = pending.pop() {
            if current == start {
                return true;
            }
            if visited.insert(current)
                && let Some(edges) = self.edges.get(&current)
            {
                pending.extend(edges.values().copied());
            }
        }
        false
    }
}

/// Cleans up an inserted edge until ownership transfers to a registration.
#[cfg(feature = "multithreading")]
struct WaitGraphEdgeGuard<'a> {
    wait_graph: &'a OrderedMutex<levels::StaticWaitGraph, WaitGraph>,
    waiter: u64,
    id: u64,
    armed: bool,
}

#[cfg(feature = "multithreading")]
impl<'a> WaitGraphEdgeGuard<'a> {
    fn new(
        wait_graph: &'a OrderedMutex<levels::StaticWaitGraph, WaitGraph>,
        waiter: u64,
        id: u64,
    ) -> Self {
        Self {
            wait_graph,
            waiter,
            id,
            armed: true,
        }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(feature = "multithreading")]
impl Drop for WaitGraphEdgeGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.wait_graph.lock().remove(self.waiter, self.id);
        }
    }
}

/// Owns one dependency without borrowing the manager across a suspension.
pub struct StaticWaitRegistration {
    manager: Arc<StaticStorageManager>,
    waiter: u64,
    id: u64,
}

impl std::fmt::Debug for StaticWaitRegistration {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticWaitRegistration")
            .field("waiter", &self.waiter)
            .field("id", &self.id)
            .finish()
    }
}

impl StaticWaitRegistration {
    #[cfg(feature = "multithreading")]
    fn new(manager: Arc<StaticStorageManager>, waiter: u64, id: u64) -> Self {
        let mut guard = WaitGraphEdgeGuard::new(&manager.wait_graph, waiter, id);
        let registration = Self {
            manager: manager.clone(),
            waiter,
            id,
        };
        guard.disarm();
        registration
    }
}

impl Drop for StaticWaitRegistration {
    fn drop(&mut self) {
        self.manager.wait_graph.lock().remove(self.waiter, self.id);
    }
}

// SAFETY: F5.TracesEveryGcRef — `StaticStorageManager::trace` correctly traces all `StaticStorage` values in its map.
// The map keys are non-GC metadata and do not need tracing. Each `StaticStorage` value is traced,
// which in turn traces all GC-managed references in static fields.
// Release builds read each shard without its lock, relying on the stop-the-world pause.
// The pool placeholder is a traced object slot. The `wait_graph` and placeholder lock
// contain no GC references and do not need tracing.
unsafe impl<'gc> Collect<'gc> for StaticStorageManager {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.pool_placeholder.trace(cc);
        // INVARIANT: F6.ThreadStaticRoot — all mutators are stopped and every live owner allocation is traced.
        for storage in self
            .thread_statics
            .try_read()
            .expect("thread statics locked during GC")
            .entries
            .values()
        {
            storage.trace(cc);
        }
        for shard in &self.shards {
            #[cfg(debug_assertions)]
            {
                #[cfg(feature = "multithreading")]
                if let Some(id) = dotnet_utils::gc::get_currently_tracing() {
                    // Robust check: we only assert if the arena is still registered.
                    // This avoids false positives in parallel tests where reset_arena_registry()
                    // might have cleared the global registry.
                    if dotnet_utils::gc::is_valid_cross_arena_ref(id) {
                        debug_assert!(
                            dotnet_utils::gc::is_stw_in_progress(id),
                            "StaticStorageManager::trace: STW flag not set during tracing for arena {:?}",
                            id
                        );
                    }
                }

                // INVARIANT: F1.StwParked — tracing runs during a stop-the-world pause, so no mutator
                // holds a shard write lock and `try_read` succeeds; failure means STW was violated.
                let map = shard.try_read().expect(
                    "StaticStorageManager::trace: failed to acquire lock; STW failed? \
                     (another thread is holding a write lock)",
                );
                for v in map.values() {
                    v.trace(cc);
                }
            }
            #[cfg(not(debug_assertions))]
            {
                #[allow(
                    clippy::mutable_key_type,
                    reason = "the key's Hash/Eq never inspect interior-mutable metadata state; see the same allowance in dotnet-runtime-resolver's method caches"
                )]
                #[cfg_attr(
                    not(feature = "multithreading"),
                    expect(
                        clippy::multiple_unsafe_ops_per_block,
                        reason = "the single-threaded lock's `data_ptr` is itself unsafe; both operations share the stop-the-world premise"
                    )
                )]
                // SAFETY: F1.StwParked — tracing runs during a stop-the-world pause, so no mutator
                // holds or can acquire the shard lock while this shared reference is live. Debug
                // builds take `try_read` instead to check that premise.
                let map = unsafe { &*shard.data_ptr() };
                for v in map.values() {
                    v.trace(cc);
                }
            }
        }
    }
}

impl Debug for StaticStorageManager {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let mut map = f.debug_map();
        for shard in &self.shards {
            let shard = shard.read();
            for (k, v) in shard.iter() {
                map.entry(&DebugStr(k.0.type_name()), v);
            }
        }
        map.finish()
    }
}

#[derive(Debug)]
pub enum StaticInitResult {
    /// This thread must execute the static constructor.
    Execute(MethodDescription, InitializerClaim),
    /// The type is already fully initialized.
    Initialized,
    /// This is a recursive call on the same thread; proceed as if initialized.
    Recursive,
    /// Type initialization failed previously.
    Failed,
    /// Another thread is currently initializing this type.
    Waiting(StaticWaitRegistration),
    /// The initializing owner is parked on this executor.
    #[cfg(not(feature = "multithreading"))]
    WouldDeadlock,
}

impl StaticStorageManager {
    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) fn has_initializer_waits(&self) -> bool {
        !self.wait_graph.lock().edges.is_empty()
    }

    pub fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| RwLock::new(HashMap::new())),
            thread_statics: RwLock::new(ThreadStatics::default()),
            canonical_args: RwLock::new(HashMap::new()),
            wait_graph: OrderedMutex::new(WaitGraph::default()),
            pool_placeholder: {
                let mut fields = hashbrown::HashMap::new();
                fields.insert(
                    FieldKey {
                        owner: TypeDescription::NULL,
                        name: "placeholder".into(),
                    },
                    FieldLayout {
                        position: dotnet_utils::ByteOffset::new(0),
                        layout: Arc::new(LayoutManager::Scalar(Scalar::ObjectRef)),
                    },
                );
                let mut gc_desc = GcDesc::default();
                gc_desc.set(0);
                FieldStorage::new(
                    Arc::new(FieldLayoutManager {
                        fields,
                        total_size: ObjectRef::SIZE,
                        alignment: 8,
                        gc_desc,
                        has_ref_fields: true,
                    }),
                    vec![0; ObjectRef::SIZE],
                )
            },
            pool_placeholder_lock: Mutex::new(()),
        }
    }

    /// Publish one traced completion placeholder and return its stable identity.
    pub(crate) fn pool_placeholder<'gc>(
        &self,
        _gc: dotnet_utils::gc::GCHandle<'gc>,
        candidate: ObjectRef<'gc>,
    ) -> ObjectRef<'gc> {
        let _lock = self.pool_placeholder_lock.lock();
        let slot = self
            .pool_placeholder
            .field_at_offset::<ObjectRef<'gc>>(0)
            .expect("pool placeholder layout");
        // SAFETY: F6.PoolPlaceholderRoot — the published slot is traced by every CallStack,
        // retaining the placeholder, and the GC handle brands it for this mutation.
        let existing = unsafe { slot.read_reference() };
        if existing.0.is_some() {
            existing
        } else {
            // SAFETY: F6.PoolPlaceholderRoot — the current mutation holds the candidate live
            // until publication in this shared traced slot between safepoints.
            unsafe { slot.write_reference(candidate) };
            candidate
        }
    }

    /// Builds the storage-map key's generic component.
    ///
    /// Only the type arguments are canonicalized (see [`canonical_concrete`]); the method
    /// arguments are kept as given. The lookup stored in the entry and used for layout and
    /// initializer execution is never replaced by this value.
    fn canonical_lookup(
        &self,
        generics: &GenericLookup,
        loader: Option<&AssemblyLoader>,
    ) -> GenericLookup {
        if generics.type_generics.is_empty() {
            return generics.clone();
        }
        let raw = GenericLookup::from_type_arc(generics.type_generics.clone());
        if let Some(known) = self.canonical_args.read().get(&raw) {
            return GenericLookup::from_arcs(known.clone(), generics.method_generics.clone());
        }
        let canonical: dotnet_types::generics::GenericArgs = generics
            .type_generics
            .iter()
            .map(|arg| canonical_concrete(arg, loader))
            .collect();
        if loader.is_some() {
            self.canonical_args.write().insert(raw, canonical.clone());
        }
        GenericLookup::from_arcs(canonical, generics.method_generics.clone())
    }

    fn get_shard_idx(&self, key: &(TypeDescription, GenericLookup)) -> usize {
        use std::hash::{Hash, Hasher};
        let mut s = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut s);
        (s.finish() as usize) % NUM_SHARDS
    }

    pub fn get_static_field_layout(
        &self,
        description: TypeDescription,
        context: &ResolutionContext,
    ) -> Result<Arc<FieldLayoutManager>, TypeResolutionError> {
        let key = (description, context.generics.clone());

        if let Some(cached) = context.caches().static_field_layout_cache.get(&key) {
            return Ok(cached);
        }

        let result = Arc::new(static_fields(description, context)?);
        context
            .caches()
            .static_field_layout_cache
            .insert(key, Arc::clone(&result));
        Ok(result)
    }
}

impl Default for StaticStorageManager {
    fn default() -> Self {
        Self::new()
    }
}

impl StaticStorageManager {
    #[cfg(not(feature = "multithreading"))]
    pub(crate) fn has_initializer_owned_by(&self, owner: u64) -> bool {
        self.shards.iter().any(|shard| {
            shard
                .read()
                .values()
                .any(|storage| storage.init_state() == InitState::Initializing(owner))
        })
    }

    /// Close an owner and discard its roots atomically with respect to lookup and creation.
    #[cfg(feature = "multithreading")]
    pub(crate) fn close_thread(&self, owner: u64) {
        let mut state = self.thread_statics.write();
        state.exited.insert(owner);
        state.entries.retain(|(_, _, id), _| *id != owner);
    }

    /// Returns the owner's static storage. Only the executing owner may create an entry.
    pub fn get_for_thread(
        &self,
        description: TypeDescription,
        generics: &GenericLookup,
        owner: u64,
        actor: u64,
    ) -> Result<Arc<StaticStorage>, MemoryAccessError> {
        let key = (description, self.canonical_lookup(generics, None), owner);
        {
            let state = self.thread_statics.read();
            if state.exited.contains(&owner) {
                return Err(MemoryAccessError::InvalidOrigin);
            }
            if let Some(storage) = state.entries.get(&key) {
                return Ok(storage.clone());
            }
        }
        if owner != actor {
            return Err(MemoryAccessError::InvalidOrigin);
        }
        let shared = self.get(description, generics);
        let layout = shared.layout();
        let mut state = self.thread_statics.write();
        if state.exited.contains(&owner) {
            return Err(MemoryAccessError::InvalidOrigin);
        }
        Ok(state
            .entries
            .entry(key)
            .or_insert_with(|| {
                #[allow(
                    clippy::arc_with_non_send_sync,
                    reason = "single-threaded storage is executor confined"
                )]
                Arc::new(StaticStorage {
                    initialization: shared.initialization.clone(),
                    storage: FieldStorage::new_aligned(
                        layout.clone(),
                        vec![0; layout.size().as_usize()],
                    ),
                    failure: RwLock::new(None),
                    exposed: ExposureFlag::new(),
                })
            })
            .clone())
    }

    pub fn get_for_metadata(
        &self,
        metadata: &dotnet_value::pointer::StaticMetadata,
        actor: u64,
    ) -> Result<Arc<StaticStorage>, MemoryAccessError> {
        match metadata.thread_id {
            Some(id) => self.get_for_thread(metadata.type_desc, &metadata.generics, id, actor),
            None => Ok(self.get(metadata.type_desc, &metadata.generics)),
        }
    }

    fn lookup_in_shard(
        &self,
        description: TypeDescription,
        generics: &GenericLookup,
    ) -> Option<Arc<StaticStorage>> {
        let key = (description, self.canonical_lookup(generics, None));
        let shard_idx = self.get_shard_idx(&key);
        let shard = self.shards[shard_idx].read();
        shard.get(&key).cloned()
    }

    pub fn get(
        &self,
        description: TypeDescription,
        generics: &GenericLookup,
    ) -> Arc<StaticStorage> {
        self.lookup_in_shard(description, generics)
            .expect("Static storage should have been initialized via init()")
    }

    /// Get the current initialization state of a type.
    pub fn get_init_state(
        &self,
        description: TypeDescription,
        generics: &GenericLookup,
    ) -> InitState {
        self.lookup_in_shard(description, generics)
            .map(|s| s.init_state())
            .unwrap_or(InitState::Uninitialized)
    }

    /// Mark a type as failed after its .cctor throws an exception.
    pub fn mark_failed(&self, description: TypeDescription, generics: &GenericLookup) {
        if let Some(storage) = self.lookup_in_shard(description, generics) {
            {
                let _lock = storage.initialization.mutex.lock();
                if let InitState::Initializing(owner) = storage.init_state() {
                    assert!(
                        storage
                            .initialization
                            .transition(InitState::Initializing(owner), InitEvent::Fail(owner))
                    );
                }
            }
            storage.initialization.notify_waiters();
        }
    }

    pub(crate) fn failed_exception<'gc>(
        &self,
        description: TypeDescription,
        generics: &GenericLookup,
        _gc: dotnet_utils::gc::GCHandle<'gc>,
    ) -> Option<ObjectRef<'gc>> {
        let storage = self.get(description, generics);
        let failure = storage.failure.read();
        failure.as_ref().map(|carrier| {
            let slot = carrier
                .field_at_offset::<ObjectRef<'gc>>(0)
                .expect("exception carrier layout");
            // SAFETY: F6.InitializerFailureRoot — the traced carrier and its owner remain live
            // while this mutation decodes the reference into its GC-handle brand.
            unsafe { slot.read_reference() }
        })
    }

    /// Publish a failed initializer and retain its exception through coordinated collections.
    pub(crate) fn mark_failed_with_exception(
        &self,
        description: TypeDescription,
        generics: &GenericLookup,
        exception: ObjectRef<'_>,
    ) {
        let storage = self.get(description, generics);
        let mut fields = hashbrown::HashMap::new();
        fields.insert(
            FieldKey {
                owner: TypeDescription::NULL,
                name: "exception".into(),
            },
            FieldLayout {
                position: dotnet_utils::ByteOffset::new(0),
                layout: Arc::new(LayoutManager::Scalar(Scalar::ObjectRef)),
            },
        );
        let mut gc_desc = GcDesc::default();
        gc_desc.set(0);
        let carrier = FieldStorage::new(
            Arc::new(FieldLayoutManager {
                fields,
                total_size: ObjectRef::SIZE,
                alignment: 8,
                gc_desc,
                has_ref_fields: true,
            }),
            vec![0; ObjectRef::SIZE],
        );
        let slot = carrier
            .field_at_offset::<ObjectRef>(0)
            .expect("exception carrier layout");
        // SAFETY: F6.InitializerFailureRoot — the current exception state or native activation
        // retains this object until publication of the new carrier as a shared traced root.
        unsafe { slot.write_reference(exception) };
        {
            let _lock = storage.initialization.mutex.lock();
            *storage.failure.write() = Some(carrier);
            if let InitState::Initializing(owner) = storage.init_state() {
                assert!(
                    storage
                        .initialization
                        .transition(InitState::Initializing(owner), InitEvent::Fail(owner))
                );
            }
        }
        storage.initialization.notify_waiters();
    }

    /// Initialize static storage for a type and determine if a .cctor needs to run.
    /// This implementation ensures that a type's static constructor is only assigned
    /// to exactly one thread for execution, even if multiple threads race to initialize
    /// the same type simultaneously.
    ///
    /// Returns a `StaticInitResult` indicating what the calling thread should do.
    pub fn init(
        self: &Arc<Self>,
        description: TypeDescription,
        context: &ResolutionContext,
        thread_id: dotnet_utils::ArenaId,
    ) -> Result<StaticInitResult, TypeResolutionError> {
        let key = (
            description,
            self.canonical_lookup(context.generics, Some(context.loader())),
        );
        let shard_idx = self.get_shard_idx(&key);

        // Ensure the storage exists.
        let storage_exists = {
            let shard = self.shards[shard_idx].read();
            shard.contains_key(&key)
        };

        if !storage_exists {
            let _profile = dotnet_profiler::activity(
                dotnet_profiler::Activity::StaticInit,
                dotnet_profiler::text(|| description.type_name()),
            );
            // Use the cached layout if available, or create and cache it.
            // DO NOT hold the shard lock while doing layout computation,
            // as it might be expensive or trigger recursive resolutions.
            let layout = self.get_static_field_layout(description, context)?;
            let size = layout.size();
            let mut data = vec![0; size.as_usize()];

            // Seed static RVA-backed fields (for example, UTF-8 literal backing data)
            // into the static storage image so `ldsflda` sees the correct bytes.
            for field in &description.definition().fields {
                let Some(initial_data) = &field.initial_value else {
                    continue;
                };
                let Some(field_layout) = layout.get_field(description, field.name.as_ref()) else {
                    continue;
                };

                let dst_start = field_layout.position.as_usize();
                let field_size = field_layout.layout.size().as_usize();
                let copy_len = std::cmp::min(field_size, initial_data.len());
                if copy_len == 0 {
                    continue;
                }

                let dst_end = dst_start + copy_len;
                data[dst_start..dst_end].copy_from_slice(&initial_data[..copy_len]);
            }

            let mut shard = self.shards[shard_idx].write();
            shard.entry(key.clone()).or_insert_with(|| {
                #[allow(
                    clippy::arc_with_non_send_sync,
                    reason = "single-threaded static storage is executor-confined"
                )]
                let storage = Arc::new(StaticStorage {
                    initialization: Arc::new(Initialization {
                        word: AtomicU64::new(InitState::Uninitialized.encode()),
                        mutex: OrderedMutex::new(()),
                        wake_source: Arc::new(WakeSource::default()),
                    }),
                    storage: FieldStorage::new_aligned(layout, data),
                    failure: RwLock::new(None),
                    exposed: ExposureFlag::new(),
                });
                storage
            });
        }

        // Get the storage and check its state.
        let storage = self.get(description, context.generics);
        let state = storage.init_state();

        if state == InitState::Initialized {
            return Ok(StaticInitResult::Initialized);
        }

        if state == InitState::Failed {
            return Ok(StaticInitResult::Failed);
        }

        if state == InitState::Initializing(thread_id.as_u64()) {
            return Ok(StaticInitResult::Recursive);
        }

        // Check if there's a static initializer
        let cctor = description.clone().static_initializer();

        if cctor.is_none() {
            storage
                .initialization
                .transition(InitState::Uninitialized, InitEvent::NoConstructor);
            return Ok(StaticInitResult::Initialized);
        }

        let cctor = cctor.expect("checked is_none() above and returned early");

        let _init_lock = storage.initialization.mutex.lock();
        match storage.init_state() {
            InitState::Uninitialized => {
                assert!(storage.initialization.transition(
                    InitState::Uninitialized,
                    InitEvent::Claim(thread_id.as_u64())
                ));
                let claim = InitializerClaim {
                    initialization: storage.initialization.clone(),
                    owner: thread_id.as_u64(),
                    armed: true,
                };
                Ok(StaticInitResult::Execute(cctor, claim))
            }
            InitState::Initialized => Ok(StaticInitResult::Initialized),
            InitState::Failed => Ok(StaticInitResult::Failed),
            InitState::Initializing(target) => {
                if target == thread_id.as_u64() {
                    return Ok(StaticInitResult::Recursive);
                }
                #[cfg(not(feature = "multithreading"))]
                return Ok(StaticInitResult::WouldDeadlock);
                #[cfg(feature = "multithreading")]
                {
                    let id = {
                        let mut graph = self.wait_graph.lock_after(_init_lock.held_level());
                        if graph.causes_cycle(thread_id.as_u64(), target) {
                            return Ok(StaticInitResult::Recursive);
                        }
                        graph.insert(thread_id.as_u64(), target)
                    };
                    Ok(StaticInitResult::Waiting(StaticWaitRegistration::new(
                        self.clone(),
                        thread_id.as_u64(),
                        id,
                    )))
                }
            }
        }
    }

    /// Publish `Initialized` without a claim, for tests that stand in for a finished `.cctor`.
    /// Production code publishes through the `InitializerClaim` that `init()` returned.
    #[cfg(test)]
    pub fn mark_initialized(&self, description: TypeDescription, generics: &GenericLookup) {
        if let Some(storage) = self.lookup_in_shard(description, generics) {
            {
                let _lock = storage.initialization.mutex.lock();
                if let InitState::Initializing(owner) = storage.init_state() {
                    assert!(
                        storage
                            .initialization
                            .transition(InitState::Initializing(owner), InitEvent::Publish(owner))
                    );
                }
            }
            storage.initialization.notify_waiters();
        }
    }
}

#[cfg(all(test, feature = "multithreading"))]
mod wait_graph_guard_tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn wait_graph_edge_guard_removes_edge_on_scope_exit() {
        let graph = OrderedMutex::<levels::StaticWaitGraph, WaitGraph>::new(WaitGraph::default());
        let id = graph.lock().insert(10, 20);
        {
            let _guard = WaitGraphEdgeGuard::new(&graph, 10, id);
            assert_eq!(graph.lock().edges[&10][&id], 20);
        }
        assert!(graph.lock().edges.is_empty());
    }

    #[test]
    fn wait_graph_edge_guard_removes_edge_during_unwind() {
        let graph = OrderedMutex::<levels::StaticWaitGraph, WaitGraph>::new(WaitGraph::default());
        let id = graph.lock().insert(30, 40);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let _guard = WaitGraphEdgeGuard::new(&graph, 30, id);
            panic!("forced unwind to verify wait-graph edge cleanup");
        }));
        assert!(graph.lock().edges.is_empty());
    }

    #[test]
    fn owned_wait_registration_removes_transferred_edge_on_unwind() {
        let manager = Arc::new(StaticStorageManager::new());
        let id = manager.wait_graph.lock().insert(50, 60);
        let registration = StaticWaitRegistration::new(manager.clone(), 50, id);
        assert_eq!(manager.wait_graph.lock().edges[&50][&id], 60);
        let _ = catch_unwind(AssertUnwindSafe(move || {
            let _registration = registration;
            panic!("forced unwind to verify owned wait cleanup");
        }));
        assert!(!manager.wait_graph.lock().edges.contains_key(&50));
    }

    #[test]
    fn wait_graph_preserves_nested_edges_and_detects_cycles() {
        let manager = Arc::new(StaticStorageManager::new());
        let (first, second) = {
            let mut graph = manager.wait_graph.lock();
            (graph.insert(1, 2), graph.insert(1, 3))
        };
        let first = StaticWaitRegistration::new(manager.clone(), 1, first);
        let second = StaticWaitRegistration::new(manager.clone(), 1, second);
        assert!(manager.wait_graph.lock().causes_cycle(2, 1));
        assert!(manager.wait_graph.lock().causes_cycle(3, 1));
        drop(second);
        assert!(manager.wait_graph.lock().causes_cycle(2, 1));
        assert!(!manager.wait_graph.lock().causes_cycle(3, 1));
        drop(first);
        assert!(manager.wait_graph.lock().edges.is_empty());
    }
}

#[cfg(test)]
mod initialization_tests {
    use super::*;

    #[test]
    fn initialization_transition_table() {
        use InitState::*;
        let states = [
            Uninitialized,
            Initializing(1),
            Initializing(2),
            Initialized,
            Failed,
        ];
        let events = [
            InitEvent::Claim(0),
            InitEvent::Claim(1),
            InitEvent::Claim(2),
            InitEvent::Claim(u64::MAX),
            InitEvent::NoConstructor,
            InitEvent::Publish(1),
            InitEvent::Publish(2),
            InitEvent::Fail(1),
            InitEvent::Fail(2),
        ];
        let expected = [
            [
                None,
                Some(Initializing(1)),
                Some(Initializing(2)),
                None,
                Some(Initialized),
                None,
                None,
                None,
                None,
            ],
            [
                None,
                None,
                None,
                None,
                None,
                Some(Initialized),
                None,
                Some(Failed),
                None,
            ],
            [
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Initialized),
                None,
                Some(Failed),
            ],
            [None; 9],
            [None; 9],
        ];
        for (row, state) in states.into_iter().enumerate() {
            assert_eq!(InitState::decode(state.encode()), state);
            for (column, event) in events.into_iter().enumerate() {
                assert_eq!(
                    state.transition(event),
                    expected[row][column],
                    "{state:?}, {event:?}"
                );
                #[allow(
                    clippy::arc_with_non_send_sync,
                    reason = "test state is executor-confined without multithreading"
                )]
                let initialization = Arc::new(Initialization {
                    word: AtomicU64::new(state.encode()),
                    mutex: OrderedMutex::new(()),
                    wake_source: Arc::new(WakeSource::default()),
                });
                assert_eq!(
                    initialization.transition(state, event),
                    expected[row][column].is_some()
                );
                assert_eq!(
                    initialization.state(),
                    expected[row][column].unwrap_or(state)
                );
                if expected[row][column].is_some() {
                    assert!(
                        !initialization.transition(state, event),
                        "stale snapshot must not publish twice"
                    );
                }
                assert!(!initialization.transition(Failed, InitEvent::Claim(1)));
            }
        }
        assert_eq!(
            InitState::decode(Initializing(u64::MAX - 2).encode()),
            Initializing(u64::MAX - 2)
        );
    }

    #[test]
    fn initializer_claim_drop_and_explicit_completion() {
        for completion in [None, Some(false), Some(true)] {
            #[allow(
                clippy::arc_with_non_send_sync,
                reason = "test state is executor-confined without multithreading"
            )]
            let initialization = Arc::new(Initialization {
                word: AtomicU64::new(InitState::Initializing(1).encode()),
                mutex: OrderedMutex::new(()),
                wake_source: Arc::new(WakeSource::default()),
            });
            let mut claim = InitializerClaim {
                initialization: initialization.clone(),
                owner: 1,
                armed: true,
            };
            match completion {
                Some(true) => claim.succeed(),
                Some(false) => claim.fail(),
                None => {}
            }
            drop(claim);
            assert_eq!(
                initialization.state(),
                if completion == Some(true) {
                    InitState::Initialized
                } else {
                    InitState::Failed
                }
            );
        }
    }
}
