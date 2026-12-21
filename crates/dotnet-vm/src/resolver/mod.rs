//! VM-side adapter over `dotnet-runtime-resolver`, wiring the resolver's generic
//! cache and layout parameters to the concrete VM implementations.
use crate::{
    intrinsics,
    state::{GlobalCaches, HIERARCHY_FRONT_CACHE, SharedGlobalState, VMT_FRONT_CACHE},
    sync::Arc,
};
use dotnet_assemblies::AssemblyLoader;
use dotnet_runtime_resolver::{
    IntrinsicCacheAdapter, ResolverLayoutAdapter, StaticConstrainedCacheAdapter,
    StaticConstrainedCacheKey, TypePropertyCacheAdapter, VmtCacheAdapter,
};
use dotnet_types::{
    TypeDescription,
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
};
use dotnet_value::layout::{FieldLayoutManager, LayoutManager};
use std::{collections::HashMap, ops::Deref};

#[derive(Clone)]
pub struct VmResolverService {
    inner: dotnet_runtime_resolver::ResolverService<VmResolverCaches, VmResolverLayout>,
}

impl std::fmt::Debug for VmResolverService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VmResolverService").finish_non_exhaustive()
    }
}

impl Deref for VmResolverService {
    type Target = dotnet_runtime_resolver::ResolverService<VmResolverCaches, VmResolverLayout>;

    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl VmResolverService {
    pub fn new(shared: Arc<SharedGlobalState>) -> Self {
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "no-MT resolver caches are executor-confined; Arc preserves feature-neutral ownership"
        )]
        let caches = Arc::new(VmResolverCaches::new(shared.caches.clone()));
        let layout = VmResolverLayout::new(shared.caches.clone());
        let inner = dotnet_runtime_resolver::ResolverService::from_parts(
            shared.loader.clone(),
            caches,
            layout,
        );
        Self { inner }
    }

    pub fn from_parts(loader: Arc<AssemblyLoader>, caches: Arc<GlobalCaches>) -> Self {
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "no-MT resolver caches are executor-confined; Arc preserves feature-neutral ownership"
        )]
        let adapter = Arc::new(VmResolverCaches::new(caches.clone()));
        let layout = VmResolverLayout::new(caches);
        let inner = dotnet_runtime_resolver::ResolverService::from_parts(loader, adapter, layout);
        Self { inner }
    }

    pub fn loader(&self) -> &AssemblyLoader {
        self.inner.loader()
    }
}

#[derive(Clone)]
pub struct VmResolverCaches {
    caches: Arc<GlobalCaches>,
}

#[cfg(feature = "validation-all")]
thread_local! {
    static BYPASS_VMT_CACHE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static VMT_CACHE_HIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "validation-all")]
static VMT_DISPATCH_SHADOW_CHECKS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Number of completed validation-only VMT dispatch shadow comparisons.
#[cfg(feature = "validation-all")]
pub fn vmt_dispatch_shadow_checks() -> u64 {
    VMT_DISPATCH_SHADOW_CHECKS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "validation-all")]
pub(crate) fn record_vmt_dispatch_shadow_check() {
    VMT_DISPATCH_SHADOW_CHECKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "validation-all")]
pub(crate) fn take_vmt_cache_hit() -> bool {
    VMT_CACHE_HIT.with(|flag| flag.replace(false))
}

#[cfg(feature = "validation-all")]
pub(crate) fn with_uncached_vmt<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            BYPASS_VMT_CACHE.with(|flag| flag.set(self.0));
        }
    }
    let previous = BYPASS_VMT_CACHE.with(|flag| flag.replace(true));
    let _restore = Restore(previous);
    f()
}

impl VmResolverCaches {
    fn new(caches: Arc<GlobalCaches>) -> Self {
        Self { caches }
    }
}

impl IntrinsicCacheAdapter for VmResolverCaches {
    fn get_intrinsic_cached(&self, method: &MethodDescription) -> Option<bool> {
        self.caches.intrinsic_cache.get(method)
    }

    fn set_intrinsic_cached(&self, method: MethodDescription, is_intrinsic: bool) {
        self.caches.intrinsic_cache.insert(method, is_intrinsic);
    }

    fn compute_is_intrinsic(&self, method: MethodDescription, loader: &AssemblyLoader) -> bool {
        intrinsics::is_intrinsic(method, loader, &self.caches.intrinsic_registry)
    }

    fn get_intrinsic_field_cached(&self, field: &FieldDescription) -> Option<bool> {
        self.caches.intrinsic_field_cache.get(field)
    }

    fn set_intrinsic_field_cached(&self, field: FieldDescription, is_intrinsic: bool) {
        self.caches
            .intrinsic_field_cache
            .insert(field, is_intrinsic);
    }

    fn compute_is_intrinsic_field(&self, field: FieldDescription, loader: &AssemblyLoader) -> bool {
        intrinsics::is_intrinsic_field(field, loader, &self.caches.intrinsic_registry)
    }
}

// VMT and hierarchy caching intentionally retain split get/set adapter methods. Their builds run
// in the `dotnet-runtime-resolver` consumer crate (for example, `resolve_virtual_method`), so a
// closure-based entry point here would invert that boundary and carry resolver error types into
// the adapter. Consolidation is therefore limited to their L1/L2 cache boilerplate.
impl VmtCacheAdapter for VmResolverCaches {
    fn get_vmt_cached(
        &self,
        base_method: &MethodDescription,
        this_type: &TypeDescription,
        generics: &GenericLookup,
    ) -> Option<MethodDescription> {
        #[cfg(feature = "validation-all")]
        if BYPASS_VMT_CACHE.with(std::cell::Cell::get) {
            return None;
        }
        self.caches.vmt_cache.record_key_clones(3);
        let key = (base_method.clone(), this_type.clone(), generics.clone());
        let result = self
            .caches
            .vmt_cache
            .try_get_with_front(&key, &VMT_FRONT_CACHE);
        #[cfg(feature = "validation-all")]
        if result.is_some() {
            VMT_CACHE_HIT.with(|flag| flag.set(true));
        }
        result
    }

    fn set_vmt_cached(
        &self,
        base_method: MethodDescription,
        this_type: TypeDescription,
        generics: GenericLookup,
        method: MethodDescription,
    ) {
        #[cfg(feature = "validation-all")]
        if BYPASS_VMT_CACHE.with(std::cell::Cell::get) {
            return;
        }
        self.caches.vmt_cache.insert_with_front(
            (base_method, this_type, generics),
            method,
            &VMT_FRONT_CACHE,
        );
    }

    fn record_vmt_key_clones(&self, count: u64) {
        self.caches.vmt_cache.record_key_clones(count);
    }

    fn get_overrides_cached(
        &self,
        key: &(TypeDescription, GenericLookup),
    ) -> Option<Arc<HashMap<MethodDescription, MethodDescription>>> {
        self.caches.overrides_cache.get(key)
    }

    fn set_overrides_cached(
        &self,
        key: (TypeDescription, GenericLookup),
        overrides: Arc<HashMap<MethodDescription, MethodDescription>>,
    ) {
        self.caches.overrides_cache.insert(key, overrides);
    }
}

impl StaticConstrainedCacheAdapter for VmResolverCaches {
    fn get_static_constrained_cached(
        &self,
        key: &StaticConstrainedCacheKey,
    ) -> Option<MethodDescription> {
        self.caches.static_constrained_cache.get(key)
    }

    fn set_static_constrained_cached(
        &self,
        key: StaticConstrainedCacheKey,
        method: MethodDescription,
    ) {
        self.caches.static_constrained_cache.insert(key, method);
    }

    fn record_static_constrained_key_clones(&self, count: u64) {
        self.caches
            .static_constrained_cache
            .record_key_clones(count);
    }
}

impl TypePropertyCacheAdapter for VmResolverCaches {
    fn get_hierarchy_cached(&self, child: &ConcreteType, parent: &ConcreteType) -> Option<bool> {
        self.caches.hierarchy_cache.record_key_clones(2);
        let key = (child.clone(), parent.clone());
        self.caches
            .hierarchy_cache
            .try_get_with_front(&key, &HIERARCHY_FRONT_CACHE)
    }

    fn set_hierarchy_cached(&self, child: ConcreteType, parent: ConcreteType, is_match: bool) {
        self.caches.hierarchy_cache.insert_with_front(
            (child, parent),
            is_match,
            &HIERARCHY_FRONT_CACHE,
        );
    }

    fn record_hierarchy_key_clones(&self, count: u64) {
        self.caches.hierarchy_cache.record_key_clones(count);
    }

    fn get_value_type_cached(&self, td: &TypeDescription) -> Option<bool> {
        self.caches.value_type_cache.get(td)
    }

    fn set_value_type_cached(&self, td: TypeDescription, is_value_type: bool) {
        self.caches.value_type_cache.insert(td, is_value_type);
    }

    fn get_has_finalizer_cached(&self, td: &TypeDescription) -> Option<bool> {
        self.caches.has_finalizer_cache.get(td)
    }

    fn set_has_finalizer_cached(&self, td: TypeDescription, has_finalizer: bool) {
        self.caches.has_finalizer_cache.insert(td, has_finalizer);
    }
}

#[derive(Clone)]
pub struct VmResolverLayout {
    caches: Arc<GlobalCaches>,
}

impl VmResolverLayout {
    fn new(caches: Arc<GlobalCaches>) -> Self {
        Self { caches }
    }
}

impl ResolverLayoutAdapter for VmResolverLayout {
    fn get_layout_cached(&self, key: &ConcreteType) -> Option<Arc<LayoutManager>> {
        self.caches.layout_cache.get(key)
    }

    fn set_layout_cached(&self, key: ConcreteType, layout: Arc<LayoutManager>) {
        self.caches.layout_cache.insert(key, layout);
    }

    fn get_instance_field_layout_cached(
        &self,
        key: &(TypeDescription, GenericLookup),
    ) -> Option<Arc<FieldLayoutManager>> {
        self.caches.instance_field_layout_cache.get(key)
    }

    fn set_instance_field_layout_cached(
        &self,
        key: (TypeDescription, GenericLookup),
        layout: Arc<FieldLayoutManager>,
    ) {
        self.caches.instance_field_layout_cache.insert(key, layout);
    }
}

#[cfg(all(test, not(miri)))]
#[allow(
    clippy::arc_with_non_send_sync,
    reason = "cache constructors take Arc metrics in every feature mode; these tests stay on one thread"
)]
mod vmt_key_tests {
    use super::*;
    use dotnet_metrics::RuntimeMetrics;
    use dotnet_runtime_resolver::VmtCacheAdapter;
    use dotnet_tracer::Tracer;
    use dotnetdll::prelude::MethodMemberIndex;

    fn fixture() -> (Arc<AssemblyLoader>, VmResolverCaches) {
        let runtime = dotnet_assemblies::find_dotnet_app_path().unwrap();
        let loader = Arc::new(AssemblyLoader::new(runtime.to_string_lossy().into_owned()).unwrap());
        let global = Arc::new(GlobalCaches::new(
            &loader,
            &Tracer::new(),
            Arc::new(RuntimeMetrics::new()),
        ));
        (loader, VmResolverCaches::new(global))
    }

    fn methods(
        loader: &AssemblyLoader,
        type_name: &str,
    ) -> (TypeDescription, Vec<MethodDescription>) {
        let ty = loader.corlib_type(type_name).unwrap();
        let methods = (0..ty.definition().methods.len())
            .map(|i| {
                MethodDescription::new(
                    ty.clone(),
                    GenericLookup::default(),
                    ty.resolution.clone(),
                    MethodMemberIndex::Method(i),
                )
            })
            .collect();
        (ty, methods)
    }

    #[test]
    fn vmt_cache_distinguishes_exact_key_components() {
        let (loader, caches) = fixture();
        let (object, object_methods) = methods(&loader, "System.Object");
        let (string, string_methods) = methods(&loader, "System.String");
        let generics = GenericLookup::default();
        let base = object_methods[0].clone();
        let target = string_methods[0].clone();
        assert!(caches.get_vmt_cached(&base, &string, &generics).is_none());
        caches.set_vmt_cached(
            base.clone(),
            string.clone(),
            generics.clone(),
            target.clone(),
        );
        for _ in 0..2 {
            assert_eq!(
                caches.get_vmt_cached(&base, &string, &generics),
                Some(target.clone())
            );
        }
        assert!(
            caches
                .get_vmt_cached(&object_methods[1], &string, &generics)
                .is_none()
        );
        assert!(caches.get_vmt_cached(&base, &object, &generics).is_none());
        let mut type_generics = generics.clone();
        type_generics.set_type_generics(vec![object.clone().into()].into());
        assert!(
            caches
                .get_vmt_cached(&base, &string, &type_generics)
                .is_none()
        );
        let mut method_generics = generics.clone();
        method_generics.set_method_generics(vec![object.into()].into());
        assert!(
            caches
                .get_vmt_cached(&base, &string, &method_generics)
                .is_none()
        );
    }

    #[test]
    fn dropping_the_loader_empties_this_threads_vmt_front_cache() {
        let (loader, caches) = fixture();
        let (_, object_methods) = methods(&loader, "System.Object");
        let (string, string_methods) = methods(&loader, "System.String");
        let generics = GenericLookup::default();
        let key = (object_methods[0].clone(), string.clone(), generics.clone());
        let mut epoch = dotnet_types::resolution::MetadataEpoch::new();
        epoch.changed();
        caches.set_vmt_cached(
            object_methods[0].clone(),
            string.clone(),
            generics,
            string_methods[0].clone(),
        );
        let cached = VMT_FRONT_CACHE.with(|front| front.borrow_mut().get(&key).is_some());
        // Another test thread dropping an arena in between also empties the cache, so the
        // entry is only required to be there when no arena was dropped meanwhile.
        if !epoch.changed() {
            assert!(
                cached,
                "the front cache should hold the entry before the loader drops"
            );
        }

        drop((caches, object_methods, string_methods, string));
        drop(loader);
        // `key` now points into freed metadata. Hashing and comparing it reads only addresses
        // and indices; the front cache must discard its entries before it does either.
        assert!(VMT_FRONT_CACHE.with(|front| front.borrow_mut().get(&key).is_none()));
    }
}
