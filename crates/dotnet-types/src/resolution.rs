use dotnet_utils::sync::Mutex;
use dotnetdll::prelude::*;
use gc_arena::static_collect;
use std::{
    collections::HashMap,
    fmt::{Debug, Formatter},
    hash::Hash,
    ops::Deref,
    path::PathBuf,
    ptr::{self, NonNull},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

#[cfg(any(miri, feature = "handle-validation"))]
use std::sync::atomic::{AtomicBool, AtomicPtr};

#[cfg(feature = "fuzzing")]
use arbitrary::Arbitrary;

/// MethodDef details needed after accessors have been moved out of the method list.
pub struct RawMethodDetails {
    pub impl_flags: u16,
    pub row: usize,
    /// Parameter flag bytes when metadata order or reserved bits differ from the decoded form.
    pub parameter_flags: Option<Box<[u8]>>,
}

/// Raw method details indexed by their resolved type and method member.
type RawMethodMetadata = HashMap<(TypeIndex, MethodMemberIndex), RawMethodDetails>;

/// Only reflected bodies are cached; an absent RVA is cached as `None`.
type RawMethodBodies = HashMap<(TypeIndex, MethodMemberIndex), Option<Arc<RawMethodBody>>>;

/// Original IL and physical header and exception sections of a method body.
pub struct RawMethodBody {
    pub il: Vec<u8>,
    /// The byte offset in `il` of each decoded instruction.
    pub instruction_offsets: Vec<usize>,
    pub local_signature_token: u32,
    pub clauses: Vec<dotnetdll::binary::method::Exception>,
}

/// Attributes missing from dotnetdll's lazy per-owner attribute accessors.
#[derive(Default)]
struct DeferredAttributes {
    parameters: HashMap<(MethodIndex, Option<usize>), Vec<Attribute<'static>>>,
    type_generics: HashMap<(TypeIndex, usize), Vec<Attribute<'static>>>,
    method_generics: HashMap<(MethodIndex, usize), Vec<Attribute<'static>>>,
    properties: HashMap<PropertyIndex, Vec<Attribute<'static>>>,
    events: HashMap<EventIndex, Vec<Attribute<'static>>>,
}

/// Metadata owner used for raw custom-attribute blob lookup.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AttributeOwner {
    Type(TypeIndex),
    TypeGeneric(TypeIndex, usize),
    MethodGeneric(TypeIndex, MethodMemberIndex, usize),
    Field(TypeIndex, usize),
    Method(TypeIndex, MethodMemberIndex),
    Parameter(TypeIndex, MethodMemberIndex, Option<usize>),
    Property(TypeIndex, usize),
    Event(TypeIndex, usize),
    Assembly,
}

type RawAttributeBlobs = HashMap<AttributeOwner, Vec<&'static [u8]>>;

/// The PE image a resolution was read from, kept so metadata the decoded form does not carry can
/// be read on demand. Only reflection asks for it, so loading an assembly does no work for it:
/// each table is built on its first query and kept for the arena's lifetime.
struct MetadataSource {
    /// The absolute path of the file, or `None` for an image built into the VM.
    path: Option<PathBuf>,
    bytes: &'static [u8],
    options: ReadOptions,
    method_metadata: Option<RawMethodMetadata>,
    method_bodies: Option<RawMethodBodies>,
    attribute_blobs: Option<RawAttributeBlobs>,
    interop_metadata: Option<RawInteropMetadata>,
    deferred_attributes: Option<DeferredAttributes>,
}

/// Interop rows that dotnetdll decodes lossily: marshalling descriptors are kept as the original
/// blobs, and ImplMap rows keep their original mapping flags.
#[derive(Default)]
struct RawInteropMetadata {
    marshal: HashMap<AttributeOwner, &'static [u8]>,
    pinvoke_flags: HashMap<(TypeIndex, MethodMemberIndex), u16>,
}

impl MetadataSource {
    /// MethodDef rows, implementation flags and exceptional parameter flags. The table rows are
    /// read from a second parse of the retained image's metadata header.
    fn method_metadata(
        &mut self,
        resolution: &Resolution<'static>,
    ) -> dotnetdll::dll::Result<&RawMethodMetadata> {
        if self.method_metadata.is_none() {
            let dll = dotnetdll::dll::DLL::parse(self.bytes)?;
            let (_, _, _, _, header) = dll.get_all_streams()?;
            self.method_metadata = Some(build_raw_method_metadata(resolution, &header));
        }
        Ok(self.method_metadata.get_or_insert_default())
    }

    /// Reparse only on first access when lazy distribution omitted these owners.
    fn deferred_attributes(&mut self) -> Option<dotnetdll::dll::Result<&DeferredAttributes>> {
        if !self.options.lazy_attributes {
            return None;
        }
        if self.deferred_attributes.is_none() {
            match parse_deferred_attributes(self.bytes, self.options) {
                Ok(attributes) => self.deferred_attributes = Some(attributes),
                Err(error) => return Some(Err(error)),
            }
        }
        Some(Ok(self.deferred_attributes.get_or_insert_default()))
    }
}

#[cold]
fn parse_deferred_attributes(
    bytes: &'static [u8],
    options: ReadOptions,
) -> dotnetdll::dll::Result<DeferredAttributes> {
    // Everything that shapes member indices stays as it was in the original parse; only the
    // attribute distribution and the unused method bodies differ.
    let resolution = Resolution::parse(
        bytes,
        options
            .with_lazy_attributes(false)
            .with_lazy_method_bodies(false)
            .with_skip_method_bodies(true),
    )?;
    let mut attributes = DeferredAttributes::default();
    let mut record = |index: MethodIndex, method: &Method<'static>| {
        if let Some(metadata) = &method.return_type_metadata
            && !metadata.attributes.is_empty()
        {
            attributes
                .parameters
                .insert((index, None), metadata.attributes.clone());
        }
        for (position, generic) in method.generic_parameters.iter().enumerate() {
            if !generic.attributes.is_empty() {
                attributes
                    .method_generics
                    .insert((index, position), generic.attributes.clone());
            }
        }
        for (position, metadata) in method.parameter_metadata.iter().enumerate() {
            if let Some(metadata) = metadata
                && !metadata.attributes.is_empty()
            {
                attributes
                    .parameters
                    .insert((index, Some(position)), metadata.attributes.clone());
            }
        }
    };
    for (ty, _) in resolution.enumerate_type_definitions() {
        for (index, method) in resolution.enumerate_methods(ty) {
            record(index, method);
        }
        for (property, definition) in resolution.enumerate_properties(ty) {
            if let Some(index) = resolution.property_getter_index(property) {
                record(index, &resolution[index]);
            }
            if let Some(index) = resolution.property_setter_index(property) {
                record(index, &resolution[index]);
            }
            for other in 0..definition.other.len() {
                if let Some(index) = resolution.property_other_index(property, other) {
                    record(index, &resolution[index]);
                }
            }
        }
        for (event, definition) in resolution.enumerate_events(ty) {
            for index in [
                Some(resolution.event_add_index(event)),
                Some(resolution.event_remove_index(event)),
                resolution.event_raise_index(event),
            ]
            .into_iter()
            .flatten()
            {
                record(index, &resolution[index]);
            }
            for other in 0..definition.other.len() {
                if let Some(index) = resolution.event_other_index(event, other) {
                    record(index, &resolution[index]);
                }
            }
        }
    }
    for (ty, definition) in resolution.enumerate_type_definitions() {
        for (position, generic) in definition.generic_parameters.iter().enumerate() {
            if !generic.attributes.is_empty() {
                attributes
                    .type_generics
                    .insert((ty, position), generic.attributes.clone());
            }
        }
        for (index, property) in resolution.enumerate_properties(ty) {
            if !property.attributes.is_empty() {
                attributes
                    .properties
                    .insert(index, property.attributes.clone());
            }
        }
        for (index, event) in resolution.enumerate_events(ty) {
            if !event.attributes.is_empty() {
                attributes.events.insert(index, event.attributes.clone());
            }
        }
    }
    Ok(attributes)
}

/// Number of `MetadataArena`s dropped so far in this process. See [`MetadataEpoch`].
static ARENAS_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Detects that a metadata arena was dropped since a cache last looked.
///
/// Handles do not own their arena, so a per-thread or global cache that outlives the
/// `AssemblyLoader` whose descriptors it holds would otherwise keep dangling handles, and a later
/// arena allocated at the same address could make a stale key compare equal to a live one. Each
/// such cache keeps one `MetadataEpoch` and empties itself when [`Self::changed`] returns true.
/// A thread cannot clear another thread's thread-locals, so the check runs lazily on each
/// thread's next cache access instead of when the loader drops.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MetadataEpoch(u64);

impl MetadataEpoch {
    /// An epoch older than any arena drop, so the first [`Self::changed`] after an arena has been
    /// dropped reports a change (emptying a cache that is still empty is harmless).
    pub const fn new() -> Self {
        Self(0)
    }

    /// Records the current epoch and reports whether any arena was dropped since the previous
    /// call. The caller must then discard every cached descriptor without dereferencing it.
    #[inline]
    pub fn changed(&mut self) -> bool {
        // Relaxed is enough: a handle may only be used while its loader is alive, so any thread
        // that could look up a stale entry is ordered after the loader's drop by whatever
        // synchronization handed it the next loader or VM, and coherence then makes this load
        // observe the increment.
        let now = ARENAS_DROPPED.load(Ordering::Relaxed);
        if now == self.0 {
            return false;
        }
        self.0 = now;
        true
    }
}

/// How a handle reaches its arena in unchecked builds: the arena's address.
#[cfg(not(any(miri, feature = "handle-validation")))]
#[derive(Clone, Copy)]
struct ArenaRef(NonNull<MetadataArena>);

#[cfg(not(any(miri, feature = "handle-validation")))]
impl ArenaRef {
    fn new(arena: &Arc<MetadataArena>) -> Self {
        // `Arc::as_ptr` derives the pointer from the allocation without an intermediate
        // reference, so the handle's provenance is not tied to a temporary borrow.
        Self(NonNull::new(Arc::as_ptr(arena).cast_mut()).expect("Arc::as_ptr is never null"))
    }

    #[inline(always)]
    fn assert_live(self) {}

    fn is(self, arena: &MetadataArena) -> bool {
        ptr::eq(self.0.as_ptr(), arena)
    }

    #[inline(always)]
    fn pointer(self) -> NonNull<MetadataArena> {
        self.0
    }
}

/// Per-arena record that checked builds leak, so it outlives the arena it describes: a handle
/// can then tell that its arena is gone without touching the arena's freed memory. One per
/// arena, in checked builds only.
#[cfg(any(miri, feature = "handle-validation"))]
struct ArenaSlot {
    alive: AtomicBool,
    /// The arena's address inside its `Arc`, recorded by every handle construction (always the
    /// same value), since the arena is built before it is moved into the `Arc`.
    arena: AtomicPtr<MetadataArena>,
}

/// How a handle reaches its arena in checked builds: through the arena's [`ArenaSlot`]. This
/// keeps the handle two words wide, the same as in unchecked builds.
#[cfg(any(miri, feature = "handle-validation"))]
#[derive(Clone, Copy)]
struct ArenaRef(&'static ArenaSlot);

#[cfg(any(miri, feature = "handle-validation"))]
impl ArenaRef {
    fn new(arena: &Arc<MetadataArena>) -> Self {
        // Relaxed: a thread that receives a handle made on another thread is ordered after this
        // store by the synchronization that handed it over.
        arena
            .slot
            .arena
            .store(Arc::as_ptr(arena).cast_mut(), Ordering::Relaxed);
        Self(arena.slot)
    }

    /// Relaxed because the check is a diagnostic: the dereference that follows is only sound
    /// when the arena is alive, which F9 makes the owner's job, and a drop racing a dereference
    /// on another thread is that owner's bug whether or not this load sees it.
    #[inline(always)]
    fn assert_live(self) {
        assert!(
            self.0.alive.load(Ordering::Relaxed),
            "metadata handle dereferenced after its MetadataArena was dropped \
             (F9.MetadataArenaOutlivesDescriptors: the AssemblyLoader must outlive its descriptors)"
        );
    }

    fn is(self, arena: &MetadataArena) -> bool {
        ptr::eq(self.0, arena.slot)
    }

    fn pointer(self) -> NonNull<MetadataArena> {
        NonNull::new(self.0.arena.load(Ordering::Relaxed))
            .expect("the arena address is recorded before any handle to it exists")
    }
}

/// Owns the metadata of the assemblies loaded into it: each `Resolution` and the PE image bytes
/// it borrows from.
///
/// Handles ([`ResolutionS`] and the descriptors built from it) do not own the arena. The owner,
/// the `AssemblyLoader` in the VM, must outlive every dereference of every handle into it
/// (`F9.MetadataArenaOutlivesDescriptors`). Builds with the `handle-validation` feature (enabled
/// by the `memory-validation` and `metadata-validation` lanes) and Miri builds check that rule:
/// each arena has a liveness flag that its drop clears and that every handle dereference
/// asserts. Other builds pay nothing per dereference.
pub struct MetadataArena {
    dynamic_method: bool,
    resolutions: Mutex<Vec<*mut Resolution<'static>>>,
    u64_slices: Mutex<Vec<*mut [u64]>>,
    /// Keyed by the address of the resolution read from each source.
    sources: Mutex<HashMap<usize, MetadataSource>>,
    #[cfg(any(miri, feature = "handle-validation"))]
    slot: &'static ArenaSlot,
}

impl MetadataArena {
    pub fn new() -> Self {
        Self::with_kind(false)
    }

    /// Creates an arena for a synthetic dynamic-method resolution.
    pub fn dynamic_method() -> Self {
        Self::with_kind(true)
    }

    fn with_kind(dynamic_method: bool) -> Self {
        Self {
            dynamic_method,
            resolutions: Mutex::new(Vec::new()),
            u64_slices: Mutex::new(Vec::new()),
            sources: Mutex::new(HashMap::new()),
            #[cfg(any(miri, feature = "handle-validation"))]
            slot: Box::leak(Box::new(ArenaSlot {
                alive: AtomicBool::new(true),
                arena: AtomicPtr::new(ptr::null_mut()),
            })),
        }
    }

    /// Takes ownership of `resolution` and returns a handle to it.
    ///
    /// # Safety
    ///
    /// The returned handle does not keep `self` alive. The caller must keep this arena alive
    /// for as long as the handle, any copy of it or any descriptor built from it is dereferenced
    /// (`F9.MetadataArenaOutlivesDescriptors`).
    pub unsafe fn adopt_resolution(
        self: &Arc<Self>,
        resolution: Resolution<'static>,
    ) -> ResolutionS {
        let raw = Box::into_raw(Box::new(resolution));
        self.resolutions.lock().push(raw);
        // SAFETY: F9.MetadataArenaOutlivesDescriptors; F10.RawAllocationOwnership. `raw` came from
        // `Box::into_raw` above and is now owned by this arena, which frees it only in its drop;
        // the caller guarantees the arena outlives every dereference of the handle.
        unsafe { ResolutionS::new(raw, self) }
    }

    /// Adds a u64 slice pointer to the arena.
    ///
    /// # Safety
    ///
    /// The pointer must have been obtained from `Box::into_raw(vec.into_boxed_slice())`.
    pub unsafe fn add_u64_slice(self: &Arc<Self>, slice: *mut [u64]) {
        self.u64_slices.lock().push(slice);
    }

    /// Retains the PE image `resolution` was read from, and its absolute path if it is a file, for metadata reflection reads on demand.
    pub fn set_metadata_source(
        &self,
        resolution: *const Resolution<'static>,
        path: Option<PathBuf>,
        bytes: &'static [u8],
        options: ReadOptions,
    ) {
        self.sources.lock().insert(
            resolution.addr(),
            MetadataSource {
                path,
                bytes,
                options,
                method_metadata: None,
                method_bodies: None,
                attribute_blobs: None,
                interop_metadata: None,
                deferred_attributes: None,
            },
        );
    }

    /// Reads an owner from the cached eager attribute distribution when needed.
    fn deferred_attributes<R>(
        &self,
        resolution: *const Resolution<'static>,
        read: impl FnOnce(&DeferredAttributes) -> R,
    ) -> Option<dotnetdll::dll::Result<R>> {
        let mut sources = self.sources.lock();
        let source = sources.get_mut(&resolution.addr())?;
        Some(source.deferred_attributes()?.map(read))
    }

    fn raw_attribute_blobs(
        &self,
        resolution: &'static Resolution<'static>,
        owner: AttributeOwner,
    ) -> Option<dotnetdll::dll::Result<Vec<Vec<u8>>>> {
        let mut sources = self.sources.lock();
        let source = sources.get_mut(&ptr::from_ref(resolution).addr())?;
        if source.attribute_blobs.is_none() {
            match build_raw_attribute_blobs(source.bytes, resolution) {
                Ok(blobs) => source.attribute_blobs = Some(blobs),
                Err(error) => return Some(Err(error)),
            }
        }
        Some(Ok(source
            .attribute_blobs
            .as_ref()
            .unwrap()
            .get(&owner)
            .map(|blobs| blobs.iter().map(|blob| blob.to_vec()).collect())
            .unwrap_or_default()))
    }

    fn raw_interop_metadata<R>(
        &self,
        resolution: &'static Resolution<'static>,
        read: impl FnOnce(&RawInteropMetadata) -> R,
    ) -> Option<dotnetdll::dll::Result<R>> {
        let mut sources = self.sources.lock();
        let source = sources.get_mut(&ptr::from_ref(resolution).addr())?;
        if source.interop_metadata.is_none() {
            match build_raw_interop_metadata(source.bytes, resolution) {
                Ok(metadata) => source.interop_metadata = Some(metadata),
                Err(error) => return Some(Err(error)),
            }
        }
        Some(Ok(read(source.interop_metadata.as_ref().unwrap())))
    }

    /// Looks up the raw MethodDef details of one method, building the resolution's table on the
    /// first query. `None` when no image was retained or it no longer parses.
    fn raw_method_details<R>(
        &self,
        resolution: &'static Resolution<'static>,
        key: (TypeIndex, MethodMemberIndex),
        read: impl FnOnce(&RawMethodDetails) -> R,
    ) -> Option<R> {
        let mut sources = self.sources.lock();
        let source = sources.get_mut(&ptr::from_ref(resolution).addr())?;
        source.method_metadata(resolution).ok()?.get(&key).map(read)
    }
}

impl Default for MetadataArena {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MetadataArena {
    fn drop(&mut self) {
        #[cfg(any(miri, feature = "handle-validation"))]
        self.slot.alive.store(false, Ordering::Release);
        ARENAS_DROPPED.fetch_add(1, Ordering::Relaxed);
        // Drop resolutions first as they may contain references to the slices
        for res in self.resolutions.lock().drain(..) {
            // SAFETY: F10.RawAllocationOwnership. Only `adopt_resolution` adds to `resolutions`,
            // and it adds the pointer it got from `Box::into_raw`.
            unsafe {
                drop(Box::from_raw(res));
            }
        }
        for slice in self.u64_slices.lock().drain(..) {
            // SAFETY: F10.RawAllocationOwnership. The pointer was added via add_u64_slice, which requires it to be from Box::into_raw.
            unsafe {
                drop(Box::from_raw(slice));
            }
        }
    }
}

// SAFETY: F7.InitializationPublished; F9.MetadataArenaOutlivesDescriptors.
// MetadataArena contains raw pointers to metadata that it owns exclusively. The metadata is
// immutable after construction, access to the storage is guarded by Mutex, and the arena frees
// the allocations only in its drop, after every handle dereference (F9).
unsafe impl Send for MetadataArena {}
// SAFETY: F7.InitializationPublished; F9.MetadataArenaOutlivesDescriptors.
// The preceding `Send` proof's synchronized access and immutable metadata also make shared
// references to this arena safe.
unsafe impl Sync for MetadataArena {}

/// The pointers a non-null [`ResolutionS`] carries.
#[derive(Clone, Copy)]
struct Handle {
    arena: ArenaRef,
    resolution: NonNull<Resolution<'static>>,
}

impl Handle {
    #[inline]
    fn resolution(&self) -> &'static Resolution<'static> {
        self.arena.assert_live();
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. The arena that owns this resolution frees
        // it only in its drop, and its owner keeps it alive across every handle dereference;
        // `assert_live` checks that in checked builds. The resolution is never mutated after
        // it is adopted.
        unsafe { self.resolution.as_ref() }
    }

    #[inline]
    fn arena(&self) -> &MetadataArena {
        self.arena.assert_live();
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. The pointer came from the arena's `Arc`,
        // whose allocation lives as long as the arena; see `resolution` above.
        unsafe { self.arena.pointer().as_ref() }
    }
}

/// Non-owning, `Copy` handle to one loaded assembly's metadata.
///
/// Equality and hashing use the resolution pointer alone. The handle does not keep its
/// [`MetadataArena`] alive; see that type for the lifetime rule and how checked builds enforce
/// it.
#[derive(Clone, Copy)]
pub struct ResolutionS(Option<Handle>);

#[cfg(feature = "fuzzing")]
impl<'a> Arbitrary<'a> for ResolutionS {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        // Fuzz inputs fabricate the resolution address. The arena is a process-wide empty one
        // that is never dropped, so the arena-only queries (`is_dynamic_method`, the raw
        // metadata lookups) stay sound and find nothing; nothing may dereference the resolution.
        static FABRICATED: std::sync::LazyLock<Arc<MetadataArena>> =
            std::sync::LazyLock::new(|| Arc::new(MetadataArena::new()));
        let ptr_val: usize = u.arbitrary()?;
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. `FABRICATED` is never dropped. The
        // fabricated resolution pointer is never dereferenced by the fuzz targets, which only
        // hash, compare and copy these values.
        Ok(unsafe { Self::new(std::ptr::without_provenance(ptr_val), &FABRICATED) })
    }
}
static_collect!(ResolutionS);

// SAFETY: F7.InitializationPublished; F9.MetadataArenaOutlivesDescriptors.
// ResolutionS is a pair of raw pointers into a MetadataArena. The metadata is immutable once
// adopted, the arena's mutable parts are behind its Mutexes, and its owner keeps it alive across
// every dereference on any thread (F9), so moving a handle between threads is safe.
unsafe impl Send for ResolutionS {}
// SAFETY: F7.InitializationPublished; F9.MetadataArenaOutlivesDescriptors.
// The preceding `Send` proof's immutable shared metadata and synchronized arena state make
// shared ResolutionS references safe.
unsafe impl Sync for ResolutionS {}
impl ResolutionS {
    pub const NULL: Self = Self(None);

    /// Wraps a resolution pointer with the arena that answers its arena queries. A null `ptr`
    /// gives [`Self::NULL`]. Prefer [`MetadataArena::adopt_resolution`], which also transfers
    /// ownership.
    ///
    /// # Safety
    ///
    /// The handle does not own `arena` or `*ptr`. Until the last dereference of the handle, any
    /// copy of it or any descriptor built from it, `arena` must stay alive and `ptr` must point
    /// to a `Resolution` that is alive and not mutated (`F9.MetadataArenaOutlivesDescriptors`).
    pub unsafe fn new(ptr: *const Resolution<'static>, arena: &Arc<MetadataArena>) -> Self {
        Self(NonNull::new(ptr.cast_mut()).map(|resolution| Handle {
            arena: ArenaRef::new(arena),
            resolution,
        }))
    }

    #[inline]
    pub fn as_raw(&self) -> *const Resolution<'static> {
        match &self.0 {
            Some(handle) => handle.resolution.as_ptr().cast_const(),
            None => ptr::null(),
        }
    }

    /// The arena this handle points into, after the checked-build liveness assertion.
    fn arena(&self) -> Option<&MetadataArena> {
        self.0.as_ref().map(Handle::arena)
    }

    /// Whether `arena` owns this resolution's metadata. Compares addresses only, so it is safe
    /// to call on handles whose arena is gone.
    pub fn is_owned_by(&self, arena: &MetadataArena) -> bool {
        self.0.as_ref().is_some_and(|handle| handle.arena.is(arena))
    }

    /// Whether this resolution contains a synthetic DynamicMethod body.
    pub fn is_dynamic_method(&self) -> bool {
        self.arena().is_some_and(|arena| arena.dynamic_method)
    }

    pub const fn is_null(&self) -> bool {
        self.0.is_none()
    }

    #[inline]
    pub fn definition(&self) -> &'static Resolution<'static> {
        match &self.0 {
            Some(handle) => handle.resolution(),
            None => {
                panic!("ResolutionS NULL");
            }
        }
    }

    /// Returns attributes on a method parameter, or its return parameter for `None`.
    pub fn parameter_attributes(
        &self,
        method: MethodIndex,
        position: Option<usize>,
    ) -> dotnetdll::dll::Result<Vec<Attribute<'static>>> {
        if let Some(arena) = self.arena()
            && let Some(attributes) = arena.deferred_attributes(self.as_raw(), |data| {
                data.parameters
                    .get(&(method, position))
                    .cloned()
                    .unwrap_or_default()
            })
        {
            return attributes;
        }
        let method = &self.definition()[method];
        Ok(match position {
            None => method.return_type_metadata.as_ref(),
            Some(position) => method
                .parameter_metadata
                .get(position)
                .and_then(Option::as_ref),
        }
        .map(|metadata| metadata.attributes.clone())
        .unwrap_or_default())
    }

    /// Returns the attributes declared on a method's return parameter.
    pub fn return_parameter_attributes(
        &self,
        method: MethodIndex,
    ) -> dotnetdll::dll::Result<Vec<Attribute<'static>>> {
        self.parameter_attributes(method, None)
    }

    /// Returns custom attributes on a generic type parameter.
    pub fn type_generic_attributes(
        &self,
        ty: TypeIndex,
        position: usize,
    ) -> dotnetdll::dll::Result<Vec<Attribute<'static>>> {
        if let Some(arena) = self.arena()
            && let Some(attributes) = arena.deferred_attributes(self.as_raw(), |data| {
                data.type_generics
                    .get(&(ty, position))
                    .cloned()
                    .unwrap_or_default()
            })
        {
            return attributes;
        }
        Ok(self.definition()[ty]
            .generic_parameters
            .get(position)
            .map(|generic| generic.attributes.clone())
            .unwrap_or_default())
    }

    /// Returns custom attributes on a generic method parameter.
    pub fn method_generic_attributes(
        &self,
        method: MethodIndex,
        position: usize,
    ) -> dotnetdll::dll::Result<Vec<Attribute<'static>>> {
        if let Some(arena) = self.arena()
            && let Some(attributes) = arena.deferred_attributes(self.as_raw(), |data| {
                data.method_generics
                    .get(&(method, position))
                    .cloned()
                    .unwrap_or_default()
            })
        {
            return attributes;
        }
        Ok(self.definition()[method]
            .generic_parameters
            .get(position)
            .map(|generic| generic.attributes.clone())
            .unwrap_or_default())
    }

    /// Returns custom attributes on a property, including lazily loaded metadata.
    pub fn property_attributes(
        &self,
        index: PropertyIndex,
    ) -> dotnetdll::dll::Result<Vec<Attribute<'static>>> {
        if let Some(arena) = self.arena()
            && let Some(attributes) = arena.deferred_attributes(self.as_raw(), |data| {
                data.properties.get(&index).cloned().unwrap_or_default()
            })
        {
            return attributes;
        }
        Ok(self.definition()[index].attributes.clone())
    }

    /// Returns custom attributes on an event, including lazily loaded metadata.
    pub fn event_attributes(
        &self,
        index: EventIndex,
    ) -> dotnetdll::dll::Result<Vec<Attribute<'static>>> {
        if let Some(arena) = self.arena()
            && let Some(attributes) = arena.deferred_attributes(self.as_raw(), |data| {
                data.events.get(&index).cloned().unwrap_or_default()
            })
        {
            return attributes;
        }
        Ok(self.definition()[index].attributes.clone())
    }

    /// Returns the original serialized custom-attribute blobs for an owner, in metadata order.
    /// Synthetic resolutions have no retained image and return `None`.
    pub fn raw_attribute_blobs(
        &self,
        owner: AttributeOwner,
    ) -> Option<dotnetdll::dll::Result<Vec<Vec<u8>>>> {
        let arena = self.arena()?;
        arena.raw_attribute_blobs(self.definition(), owner)
    }

    /// Returns the original FieldMarshal native-type blob of a field or parameter. The return
    /// parameter is `Parameter(.., None)`. Synthetic resolutions have no retained image and
    /// return `None`; `Ok(None)` means the owner has no marshalling descriptor.
    pub fn raw_marshal_descriptor(
        &self,
        owner: AttributeOwner,
    ) -> Option<dotnetdll::dll::Result<Option<Vec<u8>>>> {
        let arena = self.arena()?;
        arena.raw_interop_metadata(self.definition(), |metadata| {
            metadata.marshal.get(&owner).map(|blob| blob.to_vec())
        })
    }

    /// Returns the original ImplMap mapping flags of a method. Synthetic resolutions have no
    /// retained image and return `None`; `Ok(None)` means the method is not a P/Invoke.
    pub fn raw_pinvoke_flags(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<dotnetdll::dll::Result<Option<u16>>> {
        let arena = self.arena()?;
        arena.raw_interop_metadata(self.definition(), |metadata| {
            metadata
                .pinvoke_flags
                .get(&(type_index, member_index))
                .copied()
        })
    }

    /// Reads and caches the original body on demand from the retained image. `None` means that
    /// this resolution has no source image; `Ok(None)` means the MethodDef has no body.
    pub fn raw_method_body(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<dotnetdll::dll::Result<Option<Arc<RawMethodBody>>>> {
        use dotnetdll::binary::{
            cli::RVASize,
            method::{Header, SectionKind},
        };
        use dotnetdll::dll::ParseError;

        let arena = self.arena()?;
        let mut sources = arena.sources.lock();
        let source = sources.get_mut(&ptr::from_ref(self.definition()).addr())?;
        let key = (type_index, member_index);
        if let Some(body) = source
            .method_bodies
            .as_ref()
            .and_then(|bodies| bodies.get(&key))
        {
            return Some(Ok(body.clone()));
        }
        let body = (|| {
            let row = source
                .method_metadata(self.definition())?
                .get(&key)
                .ok_or(ParseError::BadStructure("method has no MethodDef row"))?
                .row;
            let dll = dotnetdll::dll::DLL::parse(source.bytes)?;
            let (_, _, _, _, metadata) = dll.get_all_streams()?;
            let def = &metadata.tables.method_def[row];
            if def.rva == 0 {
                return Ok(None);
            }
            let raw = dll.get_method(def)?;
            let (size, token, header_size) = match raw.header {
                Header::Tiny { size } => (size, 0, 1),
                Header::Fat {
                    size,
                    local_var_sig_tok,
                    ..
                } => {
                    let header = dll.at_rva(&RVASize {
                        rva: def.rva,
                        size: 2,
                    })?;
                    (size, local_var_sig_tok, u32::from(header[1] >> 4) * 4)
                }
            };
            let rva = def
                .rva
                .checked_add(header_size)
                .ok_or(ParseError::BadStructure("method body RVA overflow"))?;
            let size = u32::try_from(size)
                .map_err(|_| ParseError::BadStructure("method body size overflow"))?;
            let il = dll.at_rva(&RVASize { rva, size })?.to_vec();
            let mut next_offset = 0;
            let instruction_offsets = raw
                .body
                .iter()
                .map(|instruction| {
                    let offset = next_offset;
                    next_offset += instruction.bytesize();
                    offset
                })
                .collect();
            let clauses = raw
                .data_sections
                .into_iter()
                .flat_map(|section| match section.section {
                    SectionKind::Exceptions(clauses) => clauses,
                    SectionKind::Unrecognized { .. } => Vec::new(),
                })
                .collect();
            Ok(Some(Arc::new(RawMethodBody {
                il,
                instruction_offsets,
                local_signature_token: token,
                clauses,
            })))
        })();
        if let Ok(body) = &body {
            source
                .method_bodies
                .get_or_insert_default()
                .insert(key, body.clone());
        }
        Some(body)
    }

    /// The absolute path of the file this was read from, if it was read from one.
    pub fn image_path(&self) -> Option<PathBuf> {
        let arena = self.arena()?;
        let sources = arena.sources.lock();
        let source = sources.get(&ptr::from_ref(self.definition()).addr())?;
        source.path.clone()
    }

    /// Returns the original zero-based MethodDef row for a method, if available.
    pub fn raw_method_row(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<usize> {
        let arena = self.arena()?;
        arena.raw_method_details(self.definition(), (type_index, member_index), |details| {
            details.row
        })
    }

    /// Returns raw parameter flag bytes when their metadata representation cannot be reconstructed
    /// from the decoded parameters. The return parameter is excluded.
    pub fn raw_parameter_flags(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<Box<[u8]>> {
        let arena = self.arena()?;
        arena
            .raw_method_details(self.definition(), (type_index, member_index), |details| {
                details.parameter_flags.clone()
            })
            .flatten()
    }

    /// Returns the original MethodImpl flags for a defined method, when its metadata was loaded
    /// from a PE image that retained the raw metadata table values.
    pub fn raw_method_impl_flags(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<u16> {
        let arena = self.arena()?;
        arena.raw_method_details(self.definition(), (type_index, member_index), |details| {
            details.impl_flags
        })
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use static_assertions::assert_impl_all;

    assert_impl_all!(MetadataArena: Send, Sync);
    assert_impl_all!(ResolutionS: Send, Sync);
    assert_impl_all!(Resolution<'static>: Send, Sync);
    // Checked builds reach the liveness flag through the arena pointer, so the handle is two
    // words in every build; `StackValue`'s size limit depends on that.
    static_assertions::assert_eq_size!(ResolutionS, [usize; 2]);
    assert_impl_all!(ResolutionS: Copy);

    fn empty_resolution() -> Resolution<'static> {
        Resolution::new(Module::new("handles.dll"))
    }

    #[test]
    fn handles_are_copy_and_compare_by_resolution_pointer() {
        let arena = Arc::new(MetadataArena::new());
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. `arena` lives to the end of the test.
        let first = unsafe { arena.adopt_resolution(empty_resolution()) };
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. As above.
        let second = unsafe { arena.adopt_resolution(empty_resolution()) };
        let copy = first;
        assert_eq!(copy, first);
        assert_ne!(first, second);
        assert!(first.is_owned_by(&arena));
        assert!(!ResolutionS::NULL.is_owned_by(&arena));
        assert!(!first.is_dynamic_method());

        // The arena pointer does not take part in identity: the same resolution wrapped by a
        // second arena is the same handle.
        let other_arena = Arc::new(MetadataArena::dynamic_method());
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. Both arenas and the resolution `first`
        // points to live to the end of the test.
        let rewrapped = unsafe { ResolutionS::new(first.as_raw(), &other_arena) };
        assert_eq!(rewrapped, first);
        assert!(rewrapped.is_dynamic_method());
        let hash = |handle: &ResolutionS| {
            use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
            BuildHasherDefault::<DefaultHasher>::default().hash_one(handle)
        };
        assert_eq!(hash(&rewrapped), hash(&first));
        assert_eq!(first.definition().module.name, "handles.dll");
    }

    #[test]
    fn dropping_an_arena_advances_the_metadata_epoch() {
        // Other tests drop arenas concurrently, so only the direction that cannot race is
        // asserted: a drop after `changed` makes the next `changed` report it.
        let mut epoch = MetadataEpoch::new();
        epoch.changed();
        drop(MetadataArena::new());
        assert!(epoch.changed());
    }

    #[test]
    #[cfg(any(miri, feature = "handle-validation"))]
    #[should_panic(expected = "metadata handle dereferenced after its MetadataArena was dropped")]
    fn dereferencing_a_handle_after_its_arena_drops_is_caught() {
        let arena = Arc::new(MetadataArena::new());
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. Deliberately violated below; the checked
        // build's liveness assertion fires before the freed resolution is read.
        let handle = unsafe { arena.adopt_resolution(empty_resolution()) };
        drop(arena);
        // Comparing and hashing a stale handle stays defined; only dereferences are refused.
        assert_eq!(handle, handle);
        let _ = handle.definition();
    }

    #[test]
    #[cfg(any(miri, feature = "handle-validation"))]
    #[should_panic(expected = "metadata handle dereferenced after its MetadataArena was dropped")]
    fn arena_queries_after_the_arena_drops_are_caught() {
        let arena = Arc::new(MetadataArena::new());
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. Deliberately violated below; see above.
        let handle = unsafe { arena.adopt_resolution(empty_resolution()) };
        drop(arena);
        let _ = handle.is_dynamic_method();
    }
}

/// Adopts `resolution` into an arena that is never dropped, for tests that build descriptors
/// in helpers and use them after the helper returns.
#[cfg(test)]
pub(crate) fn leaked_test_resolution(resolution: Resolution<'static>) -> ResolutionS {
    let arena: &'static Arc<MetadataArena> = Box::leak(Box::new(Arc::new(MetadataArena::new())));
    // SAFETY: F9.MetadataArenaOutlivesDescriptors. The arena is leaked, so it is never dropped.
    unsafe { arena.adopt_resolution(resolution) }
}

impl Deref for ResolutionS {
    type Target = Resolution<'static>;
    fn deref(&self) -> &'static Self::Target {
        self.definition()
    }
}
impl Debug for ResolutionS {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            None => write!(f, "ResolutionS(NULL)"),
            Some(_) => write!(
                f,
                "ResolutionS({} @ {:#?})",
                self.definition()
                    .assembly
                    .as_ref()
                    .expect("loaded resolutions carry an assembly manifest")
                    .name,
                self.as_raw()
            ),
        }
    }
}
impl PartialEq for ResolutionS {
    fn eq(&self, other: &Self) -> bool {
        // Identity is the resolution pointer; the arena pointer is not compared.
        self.as_raw() == other.as_raw()
    }
}
impl Eq for ResolutionS {}
impl Hash for ResolutionS {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Hash the resolution pointer only (not the arena), matching `eq`.
        match &self.0 {
            None => None::<usize>.hash(state),
            Some(handle) => handle.resolution.hash(state),
        }
    }
}

/// Metadata table rows (`(table kind, one-based row)`) that can own attributes or interop
/// descriptors. Kinds are 0 TypeDef, 1 Field, 2 MethodDef, 3 Param, 4 Property, 5 Event,
/// 6 Assembly and 7 GenericParam.
type OwnerRows = HashMap<(u8, usize), AttributeOwner>;

fn build_attribute_owners(
    resolution: &Resolution<'static>,
    header: &dotnetdll::binary::metadata::header::Header,
) -> OwnerRows {
    use dotnetdll::binary::metadata::index::TypeOrMethodDef;
    let tables = &header.tables;
    let mut owners = OwnerRows::new();
    for (row, (ty, _)) in resolution.enumerate_type_definitions().enumerate() {
        owners.insert((0u8, row + 1), AttributeOwner::Type(ty));
        let start = tables.type_def[row].field_list.0;
        let end = tables
            .type_def
            .get(row + 1)
            .map_or(tables.field.len() + 1, |t| t.field_list.0);
        for (i, field_row) in (start..end).enumerate() {
            owners.insert((1, field_row), AttributeOwner::Field(ty, i));
        }
    }
    for ((ty, member), details) in build_raw_method_metadata(resolution, header) {
        let row = details.row;
        owners.insert((2, row + 1), AttributeOwner::Method(ty, member));
        let start = tables.method_def[row].param_list.0;
        let end = tables
            .method_def
            .get(row + 1)
            .map_or(tables.param.len() + 1, |m| m.param_list.0);
        for param_row in start..end {
            let sequence = tables.param[param_row - 1].sequence as usize;
            owners.insert(
                (3, param_row),
                AttributeOwner::Parameter(ty, member, sequence.checked_sub(1)),
            );
        }
    }
    for (i, map) in tables.property_map.iter().enumerate() {
        let Some(ty) = resolution.type_definition_index(map.parent.0 - 1) else {
            continue;
        };
        let end = tables
            .property_map
            .get(i + 1)
            .map_or(tables.property.len() + 1, |m| m.property_list.0);
        for (index, row) in (map.property_list.0..end).enumerate() {
            owners.insert((4, row), AttributeOwner::Property(ty, index));
        }
    }
    for (i, map) in tables.event_map.iter().enumerate() {
        let Some(ty) = resolution.type_definition_index(map.parent.0 - 1) else {
            continue;
        };
        let end = tables
            .event_map
            .get(i + 1)
            .map_or(tables.event.len() + 1, |m| m.event_list.0);
        for (index, row) in (map.event_list.0..end).enumerate() {
            owners.insert((5, row), AttributeOwner::Event(ty, index));
        }
    }
    owners.insert((6, 1), AttributeOwner::Assembly);
    for (row, parameter) in tables.generic_param.iter().enumerate() {
        let position = parameter.number as usize;
        let owner = match parameter.owner {
            TypeOrMethodDef::TypeDef(row) => match owners.get(&(0, row)) {
                Some(AttributeOwner::Type(ty)) => Some(AttributeOwner::TypeGeneric(*ty, position)),
                _ => None,
            },
            TypeOrMethodDef::MethodDef(row) => match owners.get(&(2, row)) {
                Some(AttributeOwner::Method(ty, member)) => {
                    Some(AttributeOwner::MethodGeneric(*ty, *member, position))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(owner) = owner {
            owners.insert((7, row + 1), owner);
        }
    }
    owners
}

#[cold]
fn build_raw_attribute_blobs(
    bytes: &'static [u8],
    resolution: &Resolution<'static>,
) -> dotnetdll::dll::Result<RawAttributeBlobs> {
    use dotnetdll::binary::{heap::Reader, metadata::index::HasCustomAttribute};
    let dll = dotnetdll::dll::DLL::parse(bytes)?;
    let (_, blobs, _, _, header) = dll.get_all_streams()?;
    let tables = &header.tables;
    let owners = build_attribute_owners(resolution, &header);
    let mut result: RawAttributeBlobs = HashMap::new();
    for attribute in &tables.custom_attribute {
        let key = match attribute.parent {
            HasCustomAttribute::TypeDef(row) => (0, row),
            HasCustomAttribute::Field(row) => (1, row),
            HasCustomAttribute::MethodDef(row) => (2, row),
            HasCustomAttribute::Param(row) => (3, row),
            HasCustomAttribute::Property(row) => (4, row),
            HasCustomAttribute::Event(row) => (5, row),
            HasCustomAttribute::Assembly(row) => (6, row),
            HasCustomAttribute::GenericParam(row) => (7, row),
            _ => continue,
        };
        if let Some(owner) = owners.get(&key) {
            result
                .entry(*owner)
                .or_default()
                .push(blobs.at_index(attribute.value)?);
        }
    }
    Ok(result)
}

#[cold]
fn build_raw_interop_metadata(
    bytes: &'static [u8],
    resolution: &Resolution<'static>,
) -> dotnetdll::dll::Result<RawInteropMetadata> {
    use dotnetdll::binary::{
        heap::Reader,
        metadata::index::{HasFieldMarshal, MemberForwarded},
    };
    let dll = dotnetdll::dll::DLL::parse(bytes)?;
    let (_, blobs, _, _, header) = dll.get_all_streams()?;
    let tables = &header.tables;
    let owners = build_attribute_owners(resolution, &header);
    let mut metadata = RawInteropMetadata::default();
    for marshal in &tables.field_marshal {
        let key = match marshal.parent {
            HasFieldMarshal::Field(row) => (1, row),
            HasFieldMarshal::Param(row) => (3, row),
            _ => continue,
        };
        if let Some(owner) = owners.get(&key) {
            metadata
                .marshal
                .insert(*owner, blobs.at_index(marshal.native_type)?);
        }
    }
    for map in &tables.impl_map {
        if let MemberForwarded::MethodDef(row) = map.member_forwarded
            && let Some(AttributeOwner::Method(ty, member)) = owners.get(&(2, row))
        {
            metadata
                .pinvoke_flags
                .insert((*ty, *member), map.mapping_flags);
        }
    }
    Ok(metadata)
}

fn build_raw_method_metadata(
    resolution: &Resolution<'_>,
    metadata: &dotnetdll::binary::metadata::header::Header,
) -> RawMethodMetadata {
    use dotnetdll::binary::metadata::index::HasSemantics;

    let tables = &metadata.tables;
    let mut rows_by_type: Vec<Vec<usize>> = tables
        .type_def
        .iter()
        .enumerate()
        .map(|(index, ty)| {
            let end = tables
                .type_def
                .get(index + 1)
                .map_or(tables.method_def.len() + 1, |next| next.method_list.0);
            (ty.method_list.0 - 1..end - 1).collect()
        })
        .collect();
    let mut flags = HashMap::with_capacity(tables.method_def.len());
    let mut record = |ty, member, row: usize| {
        let ty = resolution
            .type_definition_index(ty)
            .expect("resolved TypeDef");
        let method = &tables.method_def[row];
        let start = method.param_list.0 - 1;
        let end = tables
            .method_def
            .get(row + 1)
            .map_or(tables.param.len(), |next| next.param_list.0 - 1);
        let params = &tables.param[start..end];
        let mut last_sequence = 0;
        let mut needs_raw = false;
        for param in params {
            if param.sequence == 0 {
                continue;
            }
            if param.sequence <= last_sequence || (param.flags as u8 & !0x13) != 0 {
                needs_raw = true;
            }
            last_sequence = param.sequence;
        }
        let parameter_flags = needs_raw.then(|| {
            params
                .iter()
                .filter(|param| param.sequence != 0)
                .map(|param| param.flags as u8)
                .collect::<Box<[_]>>()
        });
        flags.insert(
            (ty, member),
            RawMethodDetails {
                impl_flags: method.impl_flags,
                row,
                parameter_flags,
            },
        );
    };

    // The reader relocates accessors out of the ordinary method list using swap_remove.
    // Follow its extraction order on row indices, not names (overloads may share a name).
    let mut event_semantics = vec![Vec::new(); tables.event.len()];
    for (index, semantics) in tables.method_semantics.iter().enumerate() {
        if let HasSemantics::Event(row) = semantics.association {
            event_semantics[row - 1].push(index);
        }
    }
    let mut event_locations = vec![(0, 0); tables.event.len()];
    let mut event_listener = vec![false; tables.method_semantics.len()];
    for (map_index, map) in tables.event_map.iter().enumerate() {
        let ty = map.parent.0 - 1;
        let start = map.event_list.0 - 1;
        let end = tables
            .event_map
            .get(map_index + 1)
            .map_or(tables.event.len(), |next| next.event_list.0 - 1);
        for row in start..end {
            let index = row - start;
            event_locations[row] = (ty, index);
            let entries = &mut event_semantics[row];
            for (bit, member) in [
                (0x8, MethodMemberIndex::EventAdd(index)),
                (0x10, MethodMemberIndex::EventRemove(index)),
            ] {
                let pos = entries
                    .iter()
                    .position(|&i| tables.method_semantics[i].semantics & bit != 0)
                    .expect("resolved event listener");
                let semantics_index = entries.swap_remove(pos);
                event_listener[semantics_index] = true;
                let method_row = tables.method_semantics[semantics_index].method.0 - 1;
                let rows = &mut rows_by_type[ty];
                let pos = rows
                    .iter()
                    .position(|&r| r == method_row)
                    .expect("resolved event method");
                rows.swap_remove(pos);
                record(ty, member, method_row);
            }
        }
    }

    let mut property_locations = vec![(0, 0); tables.property.len()];
    for (map_index, map) in tables.property_map.iter().enumerate() {
        let start = map.property_list.0 - 1;
        let end = tables
            .property_map
            .get(map_index + 1)
            .map_or(tables.property.len(), |next| next.property_list.0 - 1);
        for (index, location) in property_locations[start..end].iter_mut().enumerate() {
            *location = (map.parent.0 - 1, index);
        }
    }

    // Other accessors are extracted in descending current slot order, then assigned to
    // properties and events in MethodSemantics order.
    let mut extracted = vec![Vec::new(); rows_by_type.len()];
    let mut property_other = vec![0; tables.property.len()];
    let mut event_other = vec![0; tables.event.len()];
    for (index, semantics) in tables.method_semantics.iter().enumerate() {
        if event_listener[index] {
            continue;
        }
        let (ty, member) = match semantics.association {
            HasSemantics::Property(row) => {
                let (ty, property) = property_locations[row - 1];
                let member = if semantics.semantics & 0x1 != 0 {
                    Some(MethodMemberIndex::PropertySetter(property))
                } else if semantics.semantics & 0x2 != 0 {
                    Some(MethodMemberIndex::PropertyGetter(property))
                } else if semantics.semantics & 0x4 != 0 {
                    let other = &mut property_other[row - 1];
                    let member = MethodMemberIndex::PropertyOther {
                        property,
                        other: *other,
                    };
                    *other += 1;
                    Some(member)
                } else {
                    None
                };
                (ty, member)
            }
            HasSemantics::Event(row) => {
                let (ty, event) = event_locations[row - 1];
                let member = if semantics.semantics & 0x20 != 0 {
                    Some(MethodMemberIndex::EventRaise(event))
                } else if semantics.semantics & 0x4 != 0 {
                    let other = &mut event_other[row - 1];
                    let member = MethodMemberIndex::EventOther {
                        event,
                        other: *other,
                    };
                    *other += 1;
                    Some(member)
                } else {
                    None
                };
                (ty, member)
            }
            HasSemantics::Null => continue,
        };
        let row = semantics.method.0 - 1;
        let slot = rows_by_type[ty]
            .iter()
            .position(|&r| r == row)
            .expect("resolved accessor method");
        extracted[ty].push(slot);
        if let Some(member) = member {
            record(ty, member, row);
        }
    }
    for (ty, (mut rows, mut extracted)) in rows_by_type.into_iter().zip(extracted).enumerate() {
        extracted.sort_unstable_by(|a, b| b.cmp(a));
        for slot in extracted {
            rows.swap_remove(slot);
        }
        for (index, row) in rows.into_iter().enumerate() {
            record(ty, MethodMemberIndex::Method(index), row);
        }
    }
    flags
}
