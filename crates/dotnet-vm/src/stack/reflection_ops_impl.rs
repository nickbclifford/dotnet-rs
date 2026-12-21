use crate::{
    MethodInfo, MethodType, ResolutionContext, StepResult,
    resolver::VmResolverService,
    stack::{
        context::VesContext,
        ops::{
            IntrinsicDispatchOps, LoaderOps, ReflectionLookupOps, ThreadOps, VmCallOps,
            VmLoaderOps, VmReflectionOps, VmResolutionOps, VmStaticsOps,
        },
    },
    state::{ReflectionRegistry, SharedGlobalState, StaticStorageManager},
    sync::Arc,
};
use dotnet_types::{
    TypeDescription,
    error::{ExecutionError, TypeResolutionError},
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    resolution::ResolutionS,
    runtime::RuntimeType,
};
use dotnet_utils::ArenaId;
use dotnet_value::{
    StackValue,
    object::{Object, ObjectRef},
};
use dotnetdll::prelude::{FieldSource, MethodType as DllMethodType, UserType};

#[cfg(feature = "multithreading")]
use dashmap::{DashMap, mapref::entry::Entry};
#[cfg(feature = "multithreading")]
use dotnet_metrics::{CacheEvent, CacheKind};
#[cfg(feature = "multithreading")]
use dotnet_utils::sync::{AtomicUsize, Ordering};

#[cfg(feature = "multithreading")]
fn shared_reflection_index_get_or_insert<K, V, H, M>(
    map: &DashMap<K, usize>,
    rev_map: &DashMap<usize, V>,
    next_index: &AtomicUsize,
    key: K,
    value: V,
    on_hit: H,
    on_miss: M,
) -> usize
where
    K: Eq + std::hash::Hash,
    H: FnOnce(),
    M: FnOnce(),
{
    match map.entry(key) {
        Entry::Occupied(entry) => {
            on_hit();
            *entry.get()
        }
        Entry::Vacant(entry) => {
            on_miss();
            let idx = next_index.fetch_add(1, Ordering::Relaxed);
            rev_map.insert(idx, value);
            entry.insert(idx);
            idx
        }
    }
}

#[cfg(feature = "multithreading")]
fn shared_reflection_by_index<V: Clone>(
    rev_map: &DashMap<usize, V>,
    index: usize,
    invalid_index_message: &'static str,
) -> V {
    rev_map
        .get(&index)
        .map(|entry| entry.clone())
        .expect(invalid_index_message)
}

// Published objects are rooted by the shared table. New objects use the long-lived service
// arena when active; otherwise their owner arena remains registered until shutdown.
// The returned handle is used only within this arena.
#[cfg(feature = "multithreading")]
fn shared_reflection_object<'gc>(ptr: dotnet_value::object::ObjectPtr) -> ObjectRef<'gc> {
    // SAFETY: F1.GcHandleRooted; F6.NoEscapeAcrossArena — see above.
    ObjectRef(Some(unsafe { gc_arena::Gc::from_ptr(ptr.as_ptr().cast()) }))
}

#[cfg(feature = "multithreading")]
fn shared_reflection_object_get<'gc, K: Eq + std::hash::Hash>(
    table: &DashMap<K, dotnet_value::object::ObjectPtr>,
    key: &K,
) -> Option<ObjectRef<'gc>> {
    table.get(key).map(|entry| shared_reflection_object(*entry))
}

#[cfg(feature = "multithreading")]
fn shared_reflection_object_publish<'gc, K: Eq + std::hash::Hash>(
    table: &DashMap<K, dotnet_value::object::ObjectPtr>,
    key: K,
    object: ObjectRef<'gc>,
) -> ObjectRef<'gc> {
    let ptr = *table
        .entry(key)
        .or_insert(object.as_ptr().expect("reflection object is non-null"));
    shared_reflection_object(ptr)
}

#[cfg(not(feature = "multithreading"))]
fn local_reflection_index_get_or_insert<V: PartialEq>(list: &mut Vec<V>, value: V) -> usize {
    if let Some(existing) = list.iter().position(|entry| entry == &value) {
        existing
    } else {
        list.push(value);
        list.len() - 1
    }
}

#[cfg(not(feature = "multithreading"))]
fn local_reflection_by_index<V: Clone>(list: &[V], index: usize) -> V {
    list[index].clone()
}

impl<'a> dotnet_intrinsics_reflection::RuntimeTypeContext for ResolutionContext<'a> {
    fn reflection_locate_type(
        &self,
        handle: UserType,
    ) -> Result<TypeDescription, TypeResolutionError> {
        self.locate_type(handle)
    }

    fn reflection_type_owner(&self) -> Option<TypeDescription> {
        self.type_owner.clone()
    }

    fn reflection_method_owner(&self) -> Option<MethodDescription> {
        self.method_owner.clone()
    }
}

impl<'a, 'gc> VmLoaderOps for VesContext<'a, 'gc> {
    #[inline]
    fn resolver(&self) -> VmResolverService {
        VmResolverService::new(self.shared.clone())
    }

    #[inline]
    fn shared(&self) -> &Arc<SharedGlobalState> {
        self.shared
    }
}

impl<'a, 'gc> VmStaticsOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn statics(&self) -> &StaticStorageManager {
        &self.shared.statics
    }

    fn start_static_field(&mut self, action: crate::stack::ops::StaticFieldAction) -> StepResult {
        self.start_static_field_effect(action)
    }
}

impl<'a, 'gc> ThreadOps for VesContext<'a, 'gc> {
    fn thread_id(&self) -> ArenaId {
        #[cfg(not(feature = "multithreading"))]
        if self.parked_finalizer_caller.is_some() {
            // The ST-only logical key is outside the arena allocator's range and within
            // the initializer state encoding. It never denotes an allocation arena.
            return ArenaId::new(u64::MAX - 2);
        }
        self.thread_id.get()
    }

    fn managed_thread_id(&self) -> i32 {
        self.local.managed_threads.current_id()
    }
}

impl<'a, 'gc> IntrinsicDispatchOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn is_intrinsic_field_cached(&self, field: FieldDescription) -> bool {
        self.resolver().is_intrinsic_field_cached(field)
    }

    #[inline]
    fn is_intrinsic_cached(&self, method: MethodDescription) -> bool {
        self.resolver().is_intrinsic_cached(method)
    }

    #[inline]
    fn execute_intrinsic_field(
        &mut self,
        field: FieldDescription,
        type_generics: Arc<[ConcreteType]>,
        is_address: bool,
    ) -> StepResult {
        crate::intrinsics::intrinsic_field(self, field, type_generics, is_address)
    }

    #[inline]
    fn dispatch_intrinsic_constructor(
        &mut self,
        method: MethodDescription,
        lookup: &GenericLookup,
        kind: dotnet_vm_ops::effects::NativeConstructorKind,
        constructor_result: Option<dotnet_vm_data::frame_homes::ConstructorResult>,
    ) -> StepResult {
        crate::intrinsics::intrinsic_constructor_call(
            self,
            method,
            lookup,
            kind,
            constructor_result,
        )
    }
}

impl<'a, 'gc> dotnet_intrinsics_reflection::ResolutionContextHost<'gc> for VesContext<'a, 'gc> {
    fn reflection_make_runtime_type_with_lookup(
        &self,
        source: &DllMethodType,
        lookup: &GenericLookup,
    ) -> RuntimeType {
        let ctx = self.current_context().with_generics(lookup);
        dotnet_intrinsics_reflection::common::make_runtime_type(&ctx, source)
            .expect("failed to build runtime type")
    }

    fn reflection_make_runtime_type_for_method(
        &self,
        method: MethodDescription,
        lookup: &GenericLookup,
        source: &DllMethodType,
    ) -> RuntimeType {
        let ctx = ResolutionContext::for_method(
            method,
            self.loader_arc(),
            lookup,
            self.shared().caches.clone(),
            Some(Arc::downgrade(self.shared())),
        );

        if let Ok(concrete) = ctx.make_concrete(source)
            && let Some(rt) =
                dotnet_types::runtime::runtime_type_from_concrete(self.loader().as_ref(), &concrete)
        {
            return rt;
        }

        dotnet_intrinsics_reflection::common::make_runtime_type(&ctx, source)
            .expect("failed to build runtime type")
    }

    fn reflection_is_value_type_with_lookup(
        &self,
        td: TypeDescription,
        lookup: &GenericLookup,
    ) -> Result<bool, TypeResolutionError> {
        let ctx = self.current_context().with_generics(lookup);
        ctx.resolver().is_value_type(td)
    }

    fn reflection_new_object_with_lookup(
        &self,
        td: TypeDescription,
        lookup: &GenericLookup,
    ) -> Result<Object<'gc>, TypeResolutionError> {
        let ctx = self.current_context().with_generics(lookup);
        ctx.resolver().new_object(td, &ctx)
    }

    fn reflection_method_info(
        &self,
        method: MethodDescription,
        lookup: &GenericLookup,
    ) -> Result<MethodInfo<'static>, TypeResolutionError> {
        self.shared()
            .caches
            .get_method_info(method, lookup, self.shared().clone())
    }

    fn reflection_empty_generics(&self) -> GenericLookup {
        self.shared().empty_generics.clone()
    }

    fn reflection_calling_assembly(&self) -> ResolutionS {
        self.current_context().resolution
    }

    fn reflection_constructor_frame(
        &mut self,
        instance: Object<'gc>,
        method: MethodInfo<'static>,
        generic_inst: GenericLookup,
    ) -> Result<(), TypeResolutionError> {
        self.constructor_frame(instance, method, generic_inst)
    }
}

impl<'a, 'gc> dotnet_intrinsics_reflection::ReflectionRegistryHost<'gc> for VesContext<'a, 'gc> {
    #[cfg(all(feature = "multithreading", debug_assertions))]
    fn reflection_assert_canonical_owner(&self, object: ObjectRef<'gc>) {
        let owner = object
            .as_ptr()
            .expect("reflection candidate is non-null")
            .owner_id();
        debug_assert_eq!(owner, self.thread_id.get());
        debug_assert!(self.shared.canonical.is_recorded_owner(owner));
    }

    fn reflection_assembly_requires_homing(&self) -> bool {
        #[cfg(feature = "multithreading")]
        {
            self.shared.canonical.must_queue(self.thread_id.get())
        }
        #[cfg(not(feature = "multithreading"))]
        {
            false
        }
    }

    fn reflection_type_requires_homing(&self) -> bool {
        #[cfg(feature = "multithreading")]
        {
            self.shared.canonical.must_queue(self.thread_id.get())
        }
        #[cfg(not(feature = "multithreading"))]
        {
            false
        }
    }

    fn reflection_method_requires_homing(&self) -> bool {
        #[cfg(feature = "multithreading")]
        {
            self.shared.canonical.must_queue(self.thread_id.get())
        }
        #[cfg(not(feature = "multithreading"))]
        {
            false
        }
    }

    fn reflection_cached_runtime_assembly(
        &self,
        resolution: ResolutionS,
    ) -> Option<ObjectRef<'gc>> {
        if let Some(object) = self.reflection().asms_read().get(&resolution).copied() {
            return Some(object);
        }
        #[cfg(feature = "multithreading")]
        {
            let object = shared_reflection_object_get(
                &self.shared().reflection_registry.runtime_assembly_objects,
                &resolution,
            )?;
            self.reflection()
                .asms_write()
                .insert(resolution.clone(), object);
            self.reflection()
                .asm_resolutions_write()
                .insert(object, resolution);
            Some(object)
        }
        #[cfg(not(feature = "multithreading"))]
        None
    }

    fn reflection_cache_runtime_assembly(
        &self,
        resolution: ResolutionS,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc> {
        #[cfg(feature = "multithreading")]
        let object = {
            let registry = &self.shared().reflection_registry;
            let ptr = match registry.runtime_assembly_objects.entry(resolution.clone()) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let ptr = object.as_ptr().expect("assembly object is non-null");
                    debug_assert!(
                        !self.shared.canonical.is_active()
                            || self.shared.canonical.is_active_owner(ptr.owner_id()),
                        "canonical assembly allocated outside its owner arena"
                    );
                    // Publish the reverse mapping before making the object visible.
                    registry
                        .runtime_assembly_resolutions
                        .insert(ptr, resolution.clone());
                    entry.insert(ptr);
                    ptr
                }
            };
            shared_reflection_object(ptr)
        };
        self.reflection()
            .asms_write()
            .insert(resolution.clone(), object);
        self.reflection()
            .asm_resolutions_write()
            .insert(object, resolution);
        object
    }

    fn reflection_runtime_assembly_resolution(
        &self,
        object: ObjectRef<'gc>,
    ) -> Option<ResolutionS> {
        if let Some(resolution) = self
            .reflection()
            .asm_resolutions_read()
            .get(&object)
            .cloned()
        {
            return Some(resolution);
        }
        #[cfg(feature = "multithreading")]
        {
            let ptr = object.as_ptr()?;
            let resolution = self
                .shared()
                .reflection_registry
                .runtime_assembly_resolutions
                .get(&ptr)?
                .clone();
            self.reflection()
                .asm_resolutions_write()
                .insert(object, resolution.clone());
            Some(resolution)
        }
        #[cfg(not(feature = "multithreading"))]
        None
    }

    fn reflection_cached_runtime_type(&self, target: &RuntimeType) -> Option<ObjectRef<'gc>> {
        if let Some(object) = self.reflection().types_read().get(target).copied() {
            return Some(object);
        }
        #[cfg(feature = "multithreading")]
        {
            let ptr = *self
                .shared()
                .reflection_registry
                .runtime_type_objects
                .get(target)?;
            // SAFETY: F1.GcHandleRooted; F6.NoEscapeAcrossArena — the shared table
            // roots the original object and its owner arena is retained until shutdown.
            let object = ObjectRef(Some(unsafe { gc_arena::Gc::from_ptr(ptr.as_ptr().cast()) }));
            self.reflection()
                .types_write()
                .insert(target.clone(), object);
            Some(object)
        }
        #[cfg(not(feature = "multithreading"))]
        None
    }

    fn reflection_cache_runtime_type(
        &self,
        target: RuntimeType,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc> {
        #[cfg(feature = "multithreading")]
        let object = {
            let ptr = *self
                .shared()
                .reflection_registry
                .runtime_type_objects
                .entry(target.clone())
                .or_insert(object.as_ptr().expect("type object is non-null"));
            // SAFETY: F1.GcHandleRooted; F6.NoEscapeAcrossArena — the published
            // winner is rooted by the table and its arena is retained until shutdown.
            ObjectRef(Some(unsafe { gc_arena::Gc::from_ptr(ptr.as_ptr().cast()) }))
        };
        self.reflection().types_write().insert(target, object);
        object
    }

    fn reflection_heap_object_type(&self, object: ObjectRef<'gc>) -> RuntimeType {
        crate::intrinsics::object_ops::runtime_type_from_heap(self.loader().as_ref(), object)
    }

    fn reflection_runtime_type_index_get_or_insert(&self, target: RuntimeType) -> usize {
        #[cfg(feature = "multithreading")]
        {
            let shared = self.shared();
            let registry = &shared.reflection_registry;
            match registry.runtime_types.entry(target.clone()) {
                Entry::Occupied(entry) => {
                    shared
                        .metrics
                        .record_cache(CacheKind::SharedRuntimeTypes, CacheEvent::Hit);
                    *entry.get()
                }
                Entry::Vacant(entry) => {
                    shared
                        .metrics
                        .record_cache(CacheKind::SharedRuntimeTypes, CacheEvent::Miss);
                    let idx = registry.next_type_index.fetch_add(1, Ordering::Relaxed);
                    registry.runtime_types_rev.insert(idx, target);
                    entry.insert(idx);
                    idx
                }
            }
        }

        #[cfg(not(feature = "multithreading"))]
        {
            let mut list = self.reflection().types_list_write();
            local_reflection_index_get_or_insert(&mut list, target)
        }
    }

    fn reflection_runtime_type_by_index(&self, index: usize) -> RuntimeType {
        #[cfg(feature = "multithreading")]
        {
            self.shared()
                .reflection_registry
                .runtime_types_rev
                .get(&index)
                .map(|e| e.clone())
                .expect("invalid runtime type index")
        }

        #[cfg(not(feature = "multithreading"))]
        {
            self.reflection().types_list_read()[index].clone()
        }
    }

    fn reflection_runtime_type_try_by_index(&self, index: usize) -> Option<RuntimeType> {
        #[cfg(feature = "multithreading")]
        {
            self.shared()
                .reflection_registry
                .runtime_types_rev
                .get(&index)
                .map(|entry| entry.clone())
        }

        #[cfg(not(feature = "multithreading"))]
        {
            self.reflection().types_list_read().get(index).cloned()
        }
    }

    fn reflection_runtime_method_index_get_or_insert(
        &self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> usize {
        #[cfg(feature = "multithreading")]
        {
            let shared = self.shared();
            let registry = &shared.reflection_registry;
            let key = (method.clone(), lookup.clone());
            let value = (method, lookup);
            shared_reflection_index_get_or_insert(
                &registry.runtime_methods,
                &registry.runtime_methods_rev,
                &registry.next_method_index,
                key,
                value,
                || {
                    shared
                        .metrics
                        .record_cache(CacheKind::SharedRuntimeMethods, CacheEvent::Hit)
                },
                || {
                    shared
                        .metrics
                        .record_cache(CacheKind::SharedRuntimeMethods, CacheEvent::Miss)
                },
            )
        }

        #[cfg(not(feature = "multithreading"))]
        {
            let mut methods = self.reflection().methods_write();
            local_reflection_index_get_or_insert(&mut methods, (method, lookup))
        }
    }

    fn reflection_runtime_method_by_index(
        &self,
        index: usize,
    ) -> (MethodDescription, GenericLookup) {
        #[cfg(feature = "multithreading")]
        {
            let shared = self.shared();
            shared_reflection_by_index(
                &shared.reflection_registry.runtime_methods_rev,
                index,
                "invalid runtime method index",
            )
        }

        #[cfg(not(feature = "multithreading"))]
        {
            let methods = self.reflection().methods_read();
            local_reflection_by_index(&methods, index)
        }
    }

    fn reflection_runtime_field_index_get_or_insert(
        &self,
        field: FieldDescription,
        lookup: GenericLookup,
    ) -> usize {
        #[cfg(feature = "multithreading")]
        {
            let shared = self.shared();
            let registry = &shared.reflection_registry;
            let key = (field.clone(), lookup.clone());
            let value = (field, lookup);
            shared_reflection_index_get_or_insert(
                &registry.runtime_fields,
                &registry.runtime_fields_rev,
                &registry.next_field_index,
                key,
                value,
                || {
                    shared
                        .metrics
                        .record_cache(CacheKind::SharedRuntimeFields, CacheEvent::Hit)
                },
                || {
                    shared
                        .metrics
                        .record_cache(CacheKind::SharedRuntimeFields, CacheEvent::Miss)
                },
            )
        }

        #[cfg(not(feature = "multithreading"))]
        {
            let mut fields = self.reflection().fields_write();
            local_reflection_index_get_or_insert(&mut fields, (field, lookup))
        }
    }

    fn reflection_runtime_field_by_index(&self, index: usize) -> (FieldDescription, GenericLookup) {
        #[cfg(feature = "multithreading")]
        {
            let shared = self.shared();
            shared_reflection_by_index(
                &shared.reflection_registry.runtime_fields_rev,
                index,
                "invalid runtime field index",
            )
        }

        #[cfg(not(feature = "multithreading"))]
        {
            let fields = self.reflection().fields_read();
            local_reflection_by_index(&fields, index)
        }
    }

    fn reflection_runtime_field_try_by_index(
        &self,
        index: usize,
    ) -> Option<(FieldDescription, GenericLookup)> {
        #[cfg(feature = "multithreading")]
        {
            self.shared()
                .reflection_registry
                .runtime_fields_rev
                .get(&index)
                .map(|entry| entry.clone())
        }

        #[cfg(not(feature = "multithreading"))]
        {
            self.reflection().fields_read().get(index).cloned()
        }
    }

    fn reflection_cached_runtime_method_obj(
        &self,
        method: &MethodDescription,
        lookup: &GenericLookup,
    ) -> Option<ObjectRef<'gc>> {
        let key = (method.clone(), lookup.clone());
        if let Some(object) = self.reflection().method_objs_read().get(&key).copied() {
            return Some(object);
        }
        #[cfg(feature = "multithreading")]
        {
            let object = shared_reflection_object_get(
                &self.shared().reflection_registry.runtime_method_objects,
                &key,
            )?;
            self.reflection().method_objs_write().insert(key, object);
            Some(object)
        }
        #[cfg(not(feature = "multithreading"))]
        None
    }

    fn reflection_cache_runtime_method_obj(
        &self,
        method: MethodDescription,
        lookup: GenericLookup,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc> {
        let key = (method, lookup);
        #[cfg(feature = "multithreading")]
        let object = shared_reflection_object_publish(
            &self.shared().reflection_registry.runtime_method_objects,
            key.clone(),
            object,
        );
        self.reflection().method_objs_write().insert(key, object);
        object
    }

    fn reflection_cached_runtime_field_obj(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
    ) -> Option<ObjectRef<'gc>> {
        let key = (field.clone(), lookup.clone());
        if let Some(object) = self.reflection().field_objs_read().get(&key).copied() {
            return Some(object);
        }
        #[cfg(feature = "multithreading")]
        {
            let object = shared_reflection_object_get(
                &self.shared().reflection_registry.runtime_field_objects,
                &key,
            )?;
            self.reflection().field_objs_write().insert(key, object);
            Some(object)
        }
        #[cfg(not(feature = "multithreading"))]
        None
    }

    fn reflection_cache_runtime_field_obj(
        &self,
        field: FieldDescription,
        lookup: GenericLookup,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc> {
        let key = (field, lookup);
        #[cfg(feature = "multithreading")]
        let object = shared_reflection_object_publish(
            &self.shared().reflection_registry.runtime_field_objects,
            key.clone(),
            object,
        );
        self.reflection().field_objs_write().insert(key, object);
        object
    }

    fn reflection_cached_accessor_member_obj(
        &self,
        accessor: &MethodDescription,
        lookup: &GenericLookup,
    ) -> Option<ObjectRef<'gc>> {
        let key = (accessor.clone(), lookup.clone());
        if let Some(object) = self
            .reflection()
            .accessor_member_objs_read()
            .get(&key)
            .copied()
        {
            return Some(object);
        }
        #[cfg(feature = "multithreading")]
        {
            let object = shared_reflection_object_get(
                &self
                    .shared()
                    .reflection_registry
                    .runtime_accessor_member_objects,
                &key,
            )?;
            self.reflection()
                .accessor_member_objs_write()
                .insert(key, object);
            Some(object)
        }
        #[cfg(not(feature = "multithreading"))]
        None
    }

    fn reflection_cache_accessor_member_obj(
        &self,
        accessor: MethodDescription,
        lookup: GenericLookup,
        object: ObjectRef<'gc>,
    ) -> ObjectRef<'gc> {
        let key = (accessor, lookup);
        #[cfg(feature = "multithreading")]
        let object = shared_reflection_object_publish(
            &self
                .shared()
                .reflection_registry
                .runtime_accessor_member_objects,
            key.clone(),
            object,
        );
        self.reflection()
            .accessor_member_objs_write()
            .insert(key, object);
        object
    }

    #[cfg(feature = "multithreading")]
    fn reflection_push_canonical_array_on_miss(
        &mut self,
        keys: Vec<dotnet_vm_ops::effects::CanonicalKey>,
        count: usize,
        element: dotnet_types::WellKnown,
    ) -> Option<StepResult> {
        if keys.iter().any(|key| self.reflection_key_misses(key)) {
            Some(self.push_canonical_array(keys, count, element))
        } else {
            None
        }
    }

    #[cfg(feature = "multithreading")]
    fn reflection_push_canonical_on_miss(
        &mut self,
        key: dotnet_vm_ops::effects::CanonicalKey,
        count: usize,
    ) -> Option<StepResult> {
        if !self.reflection_key_misses(&key) {
            return None;
        }
        Some(self.push_canonical_key(key, count))
    }

    #[cfg(feature = "multithreading")]
    fn reflection_box_pointer_on_miss(
        &mut self,
        target: RuntimeType,
        bytes: &[u8],
    ) -> Option<StepResult> {
        let key = self.canonical_miss_key(crate::stack::ops::ReflectionObjectKey::Type(&target))?;
        Some(self.push_canonical_pointer(key, bytes.to_vec()))
    }
}

impl<'a, 'gc> ReflectionLookupOps<'gc> for VesContext<'a, 'gc> {
    #[cfg(feature = "multithreading")]
    fn push_reflection_object_on_miss(
        &mut self,
        key: crate::stack::ops::ReflectionObjectKey<'_>,
        count: usize,
    ) -> Option<StepResult> {
        self.canonical_miss_key(key)
            .map(|key| self.push_canonical_key(key, count))
    }

    #[cfg(feature = "multithreading")]
    fn await_token_object(
        &mut self,
        key: crate::stack::ops::ReflectionObjectKey<'_>,
    ) -> Option<StepResult> {
        self.canonical_miss_key(key)
            .map(|key| self.push_token_key(key))
    }

    #[inline]
    fn get_runtime_method_index(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> usize {
        dotnet_intrinsics_reflection::common::get_runtime_method_index(self, method, lookup)
    }

    #[inline]
    fn get_runtime_type(&mut self, target: RuntimeType) -> ObjectRef<'gc> {
        dotnet_intrinsics_reflection::common::get_runtime_type(self, target)
    }

    #[inline]
    fn get_runtime_method_obj(
        &mut self,
        method: MethodDescription,
        lookup: GenericLookup,
    ) -> ObjectRef<'gc> {
        dotnet_intrinsics_reflection::common::get_runtime_method_obj(self, method, lookup)
    }

    #[inline]
    fn get_runtime_field_obj(
        &mut self,
        field: FieldDescription,
        lookup: GenericLookup,
    ) -> ObjectRef<'gc> {
        dotnet_intrinsics_reflection::common::get_runtime_field_obj(self, field, lookup)
    }
}

impl<'a, 'gc> VmReflectionOps<'gc> for VesContext<'a, 'gc> {
    #[inline]
    fn pre_initialize_reflection(&mut self) {
        dotnet_intrinsics_reflection::common::pre_initialize_reflection(self)
    }

    fn make_runtime_type(&self, ctx: &ResolutionContext<'_>, source: &MethodType) -> RuntimeType {
        // Resolve generic type/method parameters through the current lookup first.
        // Without this, `typeof(T)` inside a generic method returns an unresolved
        // TypeParameter that `to_concrete` maps to Object, breaking IsValueType etc.
        if let Ok(concrete) = ctx.generics.make_concrete(
            ctx.resolution.clone(),
            source.clone(),
            self.loader().as_ref(),
        ) && let Some(rt) =
            dotnet_types::runtime::runtime_type_from_concrete(self.loader().as_ref(), &concrete)
        {
            return rt;
        }
        dotnet_intrinsics_reflection::common::make_runtime_type(ctx, source)
            .expect("failed to build runtime type")
    }

    #[inline]
    fn locate_field(
        &self,
        handle: FieldSource,
    ) -> Result<(FieldDescription, GenericLookup), TypeResolutionError> {
        let context = self.current_context();
        self.resolver()
            .locate_field(context.resolution, handle, context.generics)
    }

    #[inline]
    fn resolve_runtime_type(&self, obj: ObjectRef<'gc>) -> Result<RuntimeType, ExecutionError> {
        dotnet_intrinsics_reflection::common::resolve_runtime_type(self, obj)
    }

    #[inline]
    fn resolve_runtime_method(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<(MethodDescription, GenericLookup), ExecutionError> {
        dotnet_intrinsics_reflection::common::resolve_runtime_method(self, obj)
    }

    #[inline]
    fn resolve_runtime_field(
        &self,
        obj: ObjectRef<'gc>,
    ) -> Result<(FieldDescription, GenericLookup), ExecutionError> {
        dotnet_intrinsics_reflection::common::resolve_runtime_field(self, obj)
    }

    #[inline]
    fn lookup_method_by_index(&self, index: usize) -> (MethodDescription, GenericLookup) {
        <Self as dotnet_intrinsics_reflection::ReflectionRegistryHost<'gc>>::reflection_runtime_method_by_index(
            self, index,
        )
    }

    #[inline]
    fn reflection(&self) -> ReflectionRegistry<'_, 'gc> {
        ReflectionRegistry::new(&self.local.reflection)
    }
}

impl<'gc> dotnet_intrinsics_reflection::ReflectionStaticFieldHost<'gc> for VesContext<'_, 'gc> {
    fn reflection_static_initialized(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
    ) -> bool {
        self.statics().get_init_state(field.parent.clone(), lookup)
            == crate::statics::InitState::Initialized
    }

    fn reflection_static_read(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
    ) -> Result<StackValue<'gc>, dotnet_types::error::VmError> {
        use crate::instructions::objects::fields::{
            StaticFieldLeafError, StaticFieldLeafInput, StaticFieldLeafResult, static_field_leaf,
        };
        match static_field_leaf(
            self,
            StaticFieldLeafInput::Load {
                field: field.clone(),
                generics: lookup.clone(),
                volatile: false,
            },
        ) {
            Ok(StaticFieldLeafResult::Load(value)) => Ok(value),
            Ok(_) => unreachable!("static load result"),
            Err(StaticFieldLeafError::Host(error)) => Err(error),
            Err(StaticFieldLeafError::Managed(_)) => Err(ExecutionError::InternalError(
                "invalid static pointer field size".into(),
            )
            .into()),
        }
    }

    fn reflection_static_write(
        &self,
        field: &FieldDescription,
        lookup: &GenericLookup,
        value: Option<StackValue<'gc>>,
    ) -> Result<(), dotnet_types::error::VmError> {
        use crate::instructions::objects::fields::{
            StaticFieldLeafError, StaticFieldLeafInput, StaticFieldLeafResult, static_field_leaf,
        };
        match static_field_leaf(
            self,
            StaticFieldLeafInput::Store {
                field: field.clone(),
                generics: lookup.clone(),
                volatile: false,
                value: Ok(value),
            },
        ) {
            Ok(StaticFieldLeafResult::Store) => Ok(()),
            Ok(_) => unreachable!("static store result"),
            Err(StaticFieldLeafError::Host(error)) => Err(error),
            Err(StaticFieldLeafError::Managed(_)) => {
                Err(dotnet_types::error::TypeResolutionError::InvalidLayout(
                    "invalid static pointer value or field size".into(),
                )
                .into())
            }
        }
    }
}

#[cfg(feature = "multithreading")]
impl VesContext<'_, '_> {
    fn reflection_key_misses(&self, key: &dotnet_vm_ops::effects::CanonicalKey) -> bool {
        use crate::stack::ops::ReflectionObjectKey;
        use dotnet_vm_ops::effects::CanonicalKey;
        let borrowed = match key {
            CanonicalKey::Type(ty) => ReflectionObjectKey::Type(ty),
            CanonicalKey::Method(method, lookup) => ReflectionObjectKey::Method(method, lookup),
            CanonicalKey::Field(field, lookup) => ReflectionObjectKey::Field(field, lookup),
            CanonicalKey::AccessorMember(accessor, lookup) => {
                ReflectionObjectKey::AccessorMember(accessor, lookup)
            }
            _ => return false,
        };
        self.canonical_miss_key(borrowed).is_some()
    }

    fn canonical_miss_key(
        &self,
        key: crate::stack::ops::ReflectionObjectKey<'_>,
    ) -> Option<dotnet_vm_ops::effects::CanonicalKey> {
        use crate::stack::ops::ReflectionObjectKey;
        use dotnet_vm_ops::effects::CanonicalKey;
        let registry = &self.shared.reflection_registry;
        let present = match &key {
            ReflectionObjectKey::Type(ty) => registry.runtime_type_objects.contains_key(*ty),
            ReflectionObjectKey::Method(method, lookup) => registry
                .runtime_method_objects
                .contains_key(&((*method).clone(), (*lookup).clone())),
            ReflectionObjectKey::Field(field, lookup) => registry
                .runtime_field_objects
                .contains_key(&((*field).clone(), (*lookup).clone())),
            ReflectionObjectKey::AccessorMember(accessor, lookup) => registry
                .runtime_accessor_member_objects
                .contains_key(&((*accessor).clone(), (*lookup).clone())),
        };
        if present || !self.shared.canonical.must_queue(self.thread_id.get()) {
            return None;
        }
        let owned = match key {
            ReflectionObjectKey::Type(ty) => CanonicalKey::Type(ty.clone()),
            ReflectionObjectKey::Method(method, lookup) => {
                CanonicalKey::Method(method.clone(), lookup.clone())
            }
            ReflectionObjectKey::Field(field, lookup) => {
                CanonicalKey::Field(field.clone(), lookup.clone())
            }
            ReflectionObjectKey::AccessorMember(accessor, lookup) => {
                CanonicalKey::AccessorMember(accessor.clone(), lookup.clone())
            }
        };
        Some(owned)
    }
}
