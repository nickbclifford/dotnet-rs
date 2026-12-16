use dotnet_utils::sync::Mutex;
use dotnetdll::prelude::*;
use gc_arena::static_collect;
use std::{
    collections::HashMap,
    fmt::{Debug, Formatter},
    hash::Hash,
    ops::Deref,
    ptr::{self, NonNull},
    sync::{Arc, Weak},
};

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
pub type RawMethodMetadata = HashMap<(TypeIndex, MethodMemberIndex), RawMethodDetails>;
type RawMethodMetadataByResolution = HashMap<usize, RawMethodMetadata>;

/// Custom attributes on the return parameter of every method that declares any.
type ReturnParameterAttributes = HashMap<MethodIndex, Vec<Attribute<'static>>>;

/// Metadata input retained for resolutions whose custom attributes are decoded lazily. Return
/// parameter attributes are not covered by that lazy path, so the first query for a resolution
/// parses the same input once with eager attributes and keeps only the return-parameter entries.
struct ReturnParameterSource {
    bytes: &'static [u8],
    options: ReadOptions,
    attributes: Option<ReturnParameterAttributes>,
}

impl ReturnParameterSource {
    fn attributes(&mut self) -> dotnetdll::dll::Result<&ReturnParameterAttributes> {
        if self.attributes.is_none() {
            self.attributes = Some(parse_return_parameter_attributes(self.bytes, self.options)?);
        }
        Ok(self.attributes.get_or_insert_default())
    }
}

fn parse_return_parameter_attributes(
    bytes: &'static [u8],
    options: ReadOptions,
) -> dotnetdll::dll::Result<ReturnParameterAttributes> {
    // Everything that shapes member indices stays as it was in the original parse; only the
    // attribute distribution and the unused method bodies differ.
    let resolution = Resolution::parse(
        bytes,
        options
            .with_lazy_attributes(false)
            .with_lazy_method_bodies(false)
            .with_skip_method_bodies(true),
    )?;
    let mut attributes = ReturnParameterAttributes::new();
    let mut record = |index: MethodIndex, method: &Method<'static>| {
        if let Some(metadata) = &method.return_type_metadata
            && !metadata.attributes.is_empty()
        {
            attributes.insert(index, metadata.attributes.clone());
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
    Ok(attributes)
}

/// Metadata arena that owns leaked metadata and byte slices.
/// Shared via Arc to keep metadata alive as long as any descriptor references it.
pub struct MetadataArena {
    dynamic_method: bool,
    resolutions: Mutex<Vec<*mut Resolution<'static>>>,
    u64_slices: Mutex<Vec<*mut [u64]>>,
    method_metadata: Mutex<RawMethodMetadataByResolution>,
    return_parameter_sources: Mutex<HashMap<usize, ReturnParameterSource>>,
}

impl MetadataArena {
    pub fn new() -> Self {
        Self {
            dynamic_method: false,
            resolutions: Mutex::new(Vec::new()),
            u64_slices: Mutex::new(Vec::new()),
            method_metadata: Mutex::new(HashMap::new()),
            return_parameter_sources: Mutex::new(HashMap::new()),
        }
    }

    /// Creates an arena for a synthetic dynamic-method resolution.
    pub fn dynamic_method() -> Self {
        Self {
            dynamic_method: true,
            resolutions: Mutex::new(Vec::new()),
            u64_slices: Mutex::new(Vec::new()),
            method_metadata: Mutex::new(HashMap::new()),
            return_parameter_sources: Mutex::new(HashMap::new()),
        }
    }

    /// Adds a resolution pointer to the arena.
    ///
    /// # Safety
    ///
    /// The pointer must have been obtained from `Box::into_raw(Box::new(res))`.
    pub unsafe fn add_resolution(self: &Arc<Self>, res: *const Resolution<'static>) {
        self.resolutions.lock().push(res as *mut _);
    }

    /// Adds a u64 slice pointer to the arena.
    ///
    /// # Safety
    ///
    /// The pointer must have been obtained from `Box::into_raw(vec.into_boxed_slice())`.
    pub unsafe fn add_u64_slice(self: &Arc<Self>, slice: *mut [u64]) {
        self.u64_slices.lock().push(slice);
    }

    /// Retains MethodDef ordering, implementation flags, and exceptional parameter flag bytes.
    pub fn set_raw_method_metadata(
        &self,
        resolution: *const Resolution<'static>,
        metadata: RawMethodMetadata,
    ) {
        self.method_metadata
            .lock()
            .insert(resolution as usize, metadata);
    }

    /// Retains the metadata input of a resolution parsed with lazy custom attributes, so return
    /// parameter attributes can be read on demand.
    pub fn set_return_parameter_source(
        &self,
        resolution: *const Resolution<'static>,
        bytes: &'static [u8],
        options: ReadOptions,
    ) {
        if !options.lazy_attributes {
            return;
        }
        self.return_parameter_sources.lock().insert(
            resolution as usize,
            ReturnParameterSource {
                bytes,
                options,
                attributes: None,
            },
        );
    }

    /// Reads the return-parameter attributes of `method` from the input retained for
    /// `resolution`, or `None` when no input was retained. The first read of a resolution parses
    /// it; the parse runs under the source table's lock, so concurrent first reads share it.
    fn return_parameter_attributes(
        &self,
        resolution: *const Resolution<'static>,
        method: MethodIndex,
    ) -> Option<dotnetdll::dll::Result<Vec<Attribute<'static>>>> {
        let mut sources = self.return_parameter_sources.lock();
        let source = sources.get_mut(&(resolution as usize))?;
        Some(
            source
                .attributes()
                .map(|attributes| attributes.get(&method).cloned().unwrap_or_default()),
        )
    }

    fn raw_method_impl_flags(
        &self,
        resolution: *const Resolution<'static>,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<u16> {
        self.method_metadata
            .lock()
            .get(&(resolution as usize))?
            .get(&(type_index, member_index))
            .map(|details| details.impl_flags)
    }
}

impl Default for MetadataArena {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MetadataArena {
    fn drop(&mut self) {
        // Drop resolutions first as they may contain references to the slices
        for res in self.resolutions.lock().drain(..) {
            // SAFETY: F10.RawAllocationOwnership. The pointer was added via add_resolution, which requires it to be from Box::into_raw.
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
// MetadataArena contains raw pointers to metadata that are owned exclusively. The metadata is
// immutable after construction, access to the storage is guarded by Mutex, and the raw pointers
// point to 'static data (leaked boxes). The Arc keeps the arena alive for every descriptor.
unsafe impl Send for MetadataArena {}
// SAFETY: F7.InitializationPublished; F9.MetadataArenaOutlivesDescriptors.
// The preceding `Send` proof's synchronized access and immutable metadata also make shared
// references to this arena safe.
unsafe impl Sync for MetadataArena {}

#[derive(Clone)]
pub struct ResolutionS(Option<(Arc<MetadataArena>, NonNull<Resolution<'static>>)>);

#[cfg(feature = "fuzzing")]
impl<'a> Arbitrary<'a> for ResolutionS {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let ptr_val: usize = u.arbitrary()?;
        let arena = Arc::new(MetadataArena::new());
        Ok(Self::new(std::ptr::without_provenance(ptr_val), arena))
    }
}
static_collect!(ResolutionS);

// SAFETY: F7.InitializationPublished; F9.MetadataArenaOutlivesDescriptors.
// ResolutionS carries an Arc<MetadataArena> alongside a raw pointer. The Arc keeps the
// arena (and its metadata) alive for every ResolutionS, while Arc ref-counting and immutable
// metadata after loading make it thread-safe.
unsafe impl Send for ResolutionS {}
// SAFETY: F7.InitializationPublished; F9.MetadataArenaOutlivesDescriptors.
// The preceding `Send` proof's immutable shared metadata and synchronized owning Arc make
// shared ResolutionS references safe.
unsafe impl Sync for ResolutionS {}
impl ResolutionS {
    pub const NULL: Self = Self(None);

    pub fn new(ptr: *const Resolution<'static>, arena: Arc<MetadataArena>) -> Self {
        NonNull::new(ptr as *mut _).map_or(Self(None), |p| Self(Some((arena, p))))
    }

    pub fn as_raw(&self) -> *const Resolution<'static> {
        match &self.0 {
            Some((_, p)) => p.as_ptr() as *const _,
            None => ptr::null(),
        }
    }

    /// Observes the metadata owner's lifetime without keeping it alive.
    pub fn downgrade_arena(&self) -> Option<Weak<MetadataArena>> {
        self.0.as_ref().map(|(arena, _)| Arc::downgrade(arena))
    }

    /// Whether `arena` owns this resolution's metadata.
    pub fn is_owned_by(&self, arena: &Arc<MetadataArena>) -> bool {
        self.0
            .as_ref()
            .is_some_and(|(owner, _)| Arc::ptr_eq(owner, arena))
    }

    /// Whether this resolution contains a synthetic DynamicMethod body.
    pub fn is_dynamic_method(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|(arena, _)| arena.dynamic_method)
    }

    pub const fn is_null(&self) -> bool {
        self.0.is_none()
    }

    pub fn definition(&self) -> &'static Resolution<'static> {
        match &self.0 {
            Some((_, p)) => {
                // SAFETY: F9.MetadataArenaOutlivesDescriptors. The pointer in ResolutionS is
                // kept alive by the Arc<MetadataArena> co-carried in the same Option variant.
                // The arena owns the metadata and outlives all ResolutionS instances.
                unsafe { &*p.as_ptr() }
            }
            None => {
                panic!("ResolutionS NULL");
            }
        }
    }

    /// Returns the custom attributes declared on the return parameter of `method`.
    ///
    /// Lazily decoded resolutions parse their retained input once on the first call; resolutions
    /// with eagerly distributed attributes read them directly.
    pub fn return_parameter_attributes(
        &self,
        method: MethodIndex,
    ) -> dotnetdll::dll::Result<Vec<Attribute<'static>>> {
        if let Some((arena, resolution)) = &self.0
            && let Some(attributes) = arena.return_parameter_attributes(resolution.as_ptr(), method)
        {
            return attributes;
        }
        Ok(self.definition()[method]
            .return_type_metadata
            .as_ref()
            .map(|metadata| metadata.attributes.clone())
            .unwrap_or_default())
    }

    /// Returns the original zero-based MethodDef row for a method, if available.
    pub fn raw_method_row(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<usize> {
        let (arena, resolution) = self.0.as_ref()?;
        let metadata = arena.method_metadata.lock();
        metadata
            .get(&(resolution.as_ptr() as usize))?
            .get(&(type_index, member_index))
            .map(|details| details.row)
    }

    /// Returns raw parameter flag bytes when their metadata representation cannot be reconstructed
    /// from the decoded parameters. The return parameter is excluded.
    pub fn raw_parameter_flags(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<Box<[u8]>> {
        let (arena, resolution) = self.0.as_ref()?;
        let metadata = arena.method_metadata.lock();
        metadata
            .get(&(resolution.as_ptr() as usize))?
            .get(&(type_index, member_index))?
            .parameter_flags
            .clone()
    }

    /// Returns the original MethodImpl flags for a defined method, when its metadata was loaded
    /// from a PE image that retained the raw metadata table values.
    pub fn raw_method_impl_flags(
        &self,
        type_index: TypeIndex,
        member_index: MethodMemberIndex,
    ) -> Option<u16> {
        let (arena, resolution) = self.0.as_ref()?;
        arena.raw_method_impl_flags(resolution.as_ptr(), type_index, member_index)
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

    #[test]
    fn test_descriptor_lifetime_safety() {
        let weak_arena;
        let res_s;
        {
            let arena = Arc::new(MetadataArena::new());
            weak_arena = Arc::downgrade(&arena);

            // We use a dangling pointer for testing the Arc lifetime.
            // ResolutionS::new only stores the pointer and the Arc, it doesn't dereference it.
            let dummy_ptr = NonNull::dangling().as_ptr();
            res_s = ResolutionS::new(dummy_ptr, arena);

            // 'arena' (the original Arc) goes out of scope here.
            // Ref count should still be 1 because res_s holds it.
        }

        // Arena should still be alive because res_s holds an Arc to it.
        assert!(
            weak_arena.upgrade().is_some(),
            "Arena should be kept alive by ResolutionS"
        );

        // Even if we clone res_s, it should still be alive.
        {
            let res_s_clone = res_s.clone();
            assert!(weak_arena.upgrade().is_some());
            drop(res_s_clone);
        }
        assert!(weak_arena.upgrade().is_some());

        drop(res_s);

        // Now it should be dropped.
        assert!(
            weak_arena.upgrade().is_none(),
            "Arena should be dropped after last ResolutionS is gone"
        );
    }

    #[test]
    fn test_multiple_descriptors_one_arena() {
        let arena = Arc::new(MetadataArena::new());
        let weak_arena = Arc::downgrade(&arena);

        let dummy_ptr1 = NonNull::dangling().as_ptr();
        let dummy_ptr2 = NonNull::dangling().as_ptr();

        let res_s1 = ResolutionS::new(dummy_ptr1, arena.clone());
        let res_s2 = ResolutionS::new(dummy_ptr2, arena.clone());

        drop(arena);
        assert!(weak_arena.upgrade().is_some());

        drop(res_s1);
        assert!(weak_arena.upgrade().is_some());

        drop(res_s2);
        assert!(weak_arena.upgrade().is_none());
    }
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
        // Pointer-identity comparison only (not Arc comparison) to preserve HashMap semantics
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some((_, p1)), Some((_, p2))) => p1 == p2,
            _ => false,
        }
    }
}
impl Eq for ResolutionS {}
impl Hash for ResolutionS {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Hash pointer only (not Arc) to preserve HashMap semantics
        match &self.0 {
            None => None::<usize>.hash(state),
            Some((_, p)) => p.hash(state),
        }
    }
}
