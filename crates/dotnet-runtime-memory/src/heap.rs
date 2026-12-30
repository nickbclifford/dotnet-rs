use crate::host::MemorySharedStateHost;
use dotnet_utils::{ArenaId, gc::GCHandleType};
use dotnet_value::object::{HeapStorage, ObjectRef};
use gc_arena::{Collect, Gc, collect::Trace};
use smallvec::SmallVec;
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
};

#[cfg(not(feature = "heap-diagnostics"))]
use slab::Slab;
#[cfg(not(feature = "heap-diagnostics"))]
use std::collections::HashMap;

#[cfg(feature = "heap-diagnostics")]
use std::collections::BTreeMap;

#[cfg(feature = "multithreading")]
use dotnet_value::object::ObjectPtr;

const SMALL_QUEUE_CAPACITY: usize = 8;
#[cfg(not(feature = "heap-diagnostics"))]
const REGISTRY_BUCKET_SHIFT: usize = 6;

type FinalizationQueue<'gc> = SmallVec<[ObjectRef<'gc>; SMALL_QUEUE_CAPACITY]>;
type PinnedObjects<'gc> = SmallVec<[ObjectRef<'gc>; SMALL_QUEUE_CAPACITY]>;

pub struct HeapManager<'gc> {
    pub finalization_queue: RefCell<FinalizationQueue<'gc>>,
    pub pending_finalization: RefCell<FinalizationQueue<'gc>>,
    pub pinned_objects: RefCell<PinnedObjects<'gc>>,
    pub processing_finalizer: Cell<bool>,
    pub finalizers_published: Cell<bool>,
    pub needs_full_collect: Cell<bool>,
    /// Roots for objects in this arena that are referenced by other arenas.
    /// This is populated during the coordinated GC marking phase.
    #[cfg(feature = "multithreading")]
    pub cross_arena_roots: RefCell<HashSet<ObjectPtr>>,
    /// Untraced handles to every heap object in this arena (diagnostics mode).
    /// Used by the tracer during debugging and for conservative stack scanning.
    #[cfg(feature = "heap-diagnostics")]
    pub _all_objs: RefCell<BTreeMap<usize, ObjectRef<'gc>>>,
    #[cfg(not(feature = "heap-diagnostics"))]
    object_registry: RefCell<ObjectRegistry<'gc>>,
}

impl<'gc> HeapManager<'gc> {
    pub fn new() -> Self {
        Self {
            finalization_queue: RefCell::new(SmallVec::new()),
            pending_finalization: RefCell::new(SmallVec::new()),
            pinned_objects: RefCell::new(SmallVec::new()),
            processing_finalizer: Cell::new(false),
            finalizers_published: Cell::new(false),
            needs_full_collect: Cell::new(false),
            #[cfg(feature = "multithreading")]
            cross_arena_roots: RefCell::new(HashSet::new()),
            #[cfg(feature = "heap-diagnostics")]
            _all_objs: RefCell::new(BTreeMap::new()),
            #[cfg(not(feature = "heap-diagnostics"))]
            object_registry: RefCell::new(ObjectRegistry::new()),
        }
    }

    #[inline]
    pub fn register_object(&self, instance: ObjectRef<'gc>) {
        let Some(ptr) = instance.0 else {
            return;
        };
        let addr = Gc::as_ptr(ptr).addr();

        #[cfg(feature = "heap-diagnostics")]
        {
            self._all_objs.borrow_mut().insert(addr, instance);
        }
        #[cfg(not(feature = "heap-diagnostics"))]
        {
            if let Some(size) = object_size(instance) {
                self.object_registry
                    .borrow_mut()
                    .insert(addr, size, instance);
            }
        }
    }

    #[inline]
    pub fn pin_object(&self, object: ObjectRef<'gc>) {
        let mut pinned = self.pinned_objects.borrow_mut();
        if !pinned.contains(&object) {
            pinned.push(object);
        }
    }

    #[inline]
    pub fn unpin_object(&self, object: ObjectRef<'gc>) {
        let mut pinned = self.pinned_objects.borrow_mut();
        if let Some(i) = pinned.iter().position(|o| *o == object) {
            pinned.swap_remove(i);
        }
    }

    #[inline]
    pub fn live_object_count(&self) -> usize {
        #[cfg(feature = "heap-diagnostics")]
        {
            self._all_objs.borrow().len()
        }
        #[cfg(not(feature = "heap-diagnostics"))]
        {
            self.object_registry.borrow().len()
        }
    }

    #[inline]
    pub fn snapshot_objects(&self) -> Vec<ObjectRef<'gc>> {
        #[cfg(feature = "heap-diagnostics")]
        {
            self._all_objs.borrow().values().copied().collect()
        }
        #[cfg(not(feature = "heap-diagnostics"))]
        {
            Vec::new()
        }
    }

    pub fn find_object(&self, ptr: usize) -> Option<ObjectRef<'gc>> {
        #[cfg(feature = "heap-diagnostics")]
        {
            let all_objs = self._all_objs.borrow();
            let (&start, &obj) = all_objs.range(..=ptr).next_back()?;
            let size = object_size(obj)?;

            if ptr < start + size { Some(obj) } else { None }
        }
        #[cfg(not(feature = "heap-diagnostics"))]
        {
            self.object_registry.borrow().find(ptr)
        }
    }

    pub fn has_pending_finalizers(&self) -> bool {
        !self.pending_finalization.borrow().is_empty()
    }

    pub fn finalize_check(
        &self,
        owner: ArenaId,
        fc: &'gc gc_arena::Finalization<'gc>,
        shared: &impl MemorySharedStateHost,
        indent: usize,
    ) {
        #[cfg(not(feature = "multithreading"))]
        // SAFETY: F1.StwParked — the single arena is collecting itself at its fully marked
        // point, before sweeping, and no other mutator exists.
        unsafe {
            shared.gc_handles().clear_dead_dependents(owner, fc)
        };
        let mut queue = self.finalization_queue.borrow_mut();
        let mut resurrected = HashSet::new();

        let mut to_finalize = Vec::new();
        if !queue.is_empty() {
            #[cfg(feature = "memory-validation")]
            {
                let mut seen = HashSet::new();
                for obj in queue.iter() {
                    let ptr = obj.0.expect("object in finalization queue is null");
                    let addr = Gc::as_ptr(ptr).addr();
                    if !seen.insert(addr) {
                        // invariant: GC bug — finalization queue must not contain duplicates.
                        panic!(
                            "Duplicate object in finalization queue at address {:#x}",
                            addr
                        );
                    }

                    let inner = ptr.borrow();
                    match &inner.storage {
                        HeapStorage::Obj(o) => {
                            if !o.has_finalizer {
                                // invariant: GC bug — only objects with finalizers belong in this queue.
                                panic!(
                                    "Object without finalizer in finalization queue: {:?}",
                                    o.description
                                );
                            }
                        }
                        _ => {
                            // invariant: GC bug — finalization queue entries must always be heap objects.
                            panic!("Non-object in finalization queue");
                        }
                    }
                }
            }

            let mut i = 0;
            while i < queue.len() {
                let obj = queue[i];
                let ptr = obj.0.expect("object in finalization queue is null");

                let is_dead = Gc::is_dead(fc, ptr);

                let is_suppressed = match &ptr.borrow().storage {
                    HeapStorage::Obj(o) => o.finalizer_suppressed,
                    _ => false,
                };

                if is_suppressed {
                    queue.swap_remove(i);
                    continue;
                }

                if is_dead {
                    to_finalize.push(queue.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }

        // 1. Zero out Weak handles for dead objects.
        // This MUST be done before resurrection because "short" weak handles
        // are cleared as soon as the object is no longer strongly reachable.
        // SAFETY: F1.StwParked — finalization runs in the owner arena at the fully marked point.
        unsafe {
            shared
                .gc_handles()
                .clear_dead(owner, fc, GCHandleType::Weak, &resurrected)
        };

        if !to_finalize.is_empty() {
            let mut pending = self.pending_finalization.borrow_mut();
            for obj in to_finalize {
                let ptr = obj
                    .0
                    .expect("finalization queue only ever holds non-null object references");
                pending.push(obj);
                if resurrected.insert(Gc::as_ptr(ptr).addr()) {
                    // Trace resurrection event
                    if shared.tracer_enabled_relaxed() {
                        let obj_type_name = match &ptr.borrow().storage {
                            HeapStorage::Obj(o) => format!("{:?}", o.description),
                            HeapStorage::Vec(_) => "Vector".to_string(),
                            HeapStorage::Str(_) => "String".to_string(),
                            HeapStorage::Boxed(_) => "Boxed".to_string(),
                            HeapStorage::Opaque(_) => "VM state".to_string(),
                        };
                        let addr = Gc::as_ptr(ptr).addr();
                        shared.trace_gc_resurrection(indent, &obj_type_name, addr);
                    }
                    Gc::resurrect(fc, ptr);
                    // gc-arena traces the gray object iteratively when marking resumes.
                    // Its tracer records foreign edges instead of recoloring foreign objects.
                }
            }
        }
    }

    /// Called after all promoted finalization roots and their transitive edges have been marked.
    pub fn finish_finalization(
        &self,
        owner: ArenaId,
        fc: &'gc gc_arena::Finalization<'gc>,
        shared: &impl MemorySharedStateHost,
    ) {
        let resurrected = HashSet::new();
        // 2. Zero out WeakTrackResurrection handles
        // These are only cleared if the object was NOT resurrected.
        // SAFETY: F1.StwParked — finalization runs in the owner arena before any sweep.
        unsafe {
            shared.gc_handles().clear_dead(
                owner,
                fc,
                GCHandleType::WeakTrackResurrection,
                &resurrected,
            )
        };

        // 3. Prune dead objects from the debugging harness
        #[cfg(feature = "heap-diagnostics")]
        self._all_objs.borrow_mut().retain(|addr, obj| match obj.0 {
            Some(ptr) => !Gc::is_dead(fc, ptr) || resurrected.contains(addr),
            None => false,
        });
        #[cfg(not(feature = "heap-diagnostics"))]
        self.object_registry
            .borrow_mut()
            .prune_dead(fc, &resurrected);
    }
}

impl<'gc> Default for HeapManager<'gc> {
    fn default() -> Self {
        Self::new()
    }
}

fn object_size(obj: ObjectRef<'_>) -> Option<usize> {
    let inner_gc = obj.0?;
    let inner = inner_gc.borrow();
    Some(inner.storage.size_bytes())
}

#[cfg(not(feature = "heap-diagnostics"))]
struct RegistryEntry<'gc> {
    start: usize,
    size: usize,
    obj: ObjectRef<'gc>,
}

#[cfg(not(feature = "heap-diagnostics"))]
struct ObjectRegistry<'gc> {
    entries: Slab<RegistryEntry<'gc>>,
    start_to_id: HashMap<usize, usize>,
    buckets: HashMap<usize, SmallVec<[usize; 2]>>,
}

#[cfg(not(feature = "heap-diagnostics"))]
impl<'gc> ObjectRegistry<'gc> {
    fn new() -> Self {
        Self {
            entries: Slab::new(),
            start_to_id: HashMap::new(),
            buckets: HashMap::new(),
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn insert(&mut self, start: usize, size: usize, obj: ObjectRef<'gc>) {
        if size == 0 {
            return;
        }

        if let Some(existing) = self.start_to_id.remove(&start) {
            self.remove_entry(existing);
        }

        let id = self.entries.insert(RegistryEntry { start, size, obj });
        self.start_to_id.insert(start, id);

        for bucket in bucket_range(start, size) {
            let ids = self.buckets.entry(bucket).or_default();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }

    fn find(&self, ptr: usize) -> Option<ObjectRef<'gc>> {
        if let Some(id) = self.start_to_id.get(&ptr).copied()
            && let Some(entry) = self.entries.get(id)
        {
            return Some(entry.obj);
        }

        let bucket = ptr >> REGISTRY_BUCKET_SHIFT;
        let ids = self.buckets.get(&bucket)?;
        for id in ids {
            let Some(entry) = self.entries.get(*id) else {
                continue;
            };
            if ptr >= entry.start && ptr < entry.start.saturating_add(entry.size) {
                return Some(entry.obj);
            }
        }

        None
    }

    fn prune_dead(&mut self, fc: &'gc gc_arena::Finalization<'gc>, resurrected: &HashSet<usize>) {
        let mut to_remove = Vec::new();
        for (id, entry) in &self.entries {
            let remove = match entry.obj.0 {
                Some(ptr) => Gc::is_dead(fc, ptr) && !resurrected.contains(&entry.start),
                None => true,
            };
            if remove {
                to_remove.push(id);
            }
        }

        for id in to_remove {
            self.remove_entry(id);
        }
    }

    fn remove_entry(&mut self, id: usize) {
        if !self.entries.contains(id) {
            return;
        }

        let entry = self.entries.remove(id);
        self.start_to_id.remove(&entry.start);

        for bucket in bucket_range(entry.start, entry.size) {
            let mut clear_bucket = false;
            if let Some(ids) = self.buckets.get_mut(&bucket) {
                if let Some(pos) = ids.iter().position(|existing| *existing == id) {
                    ids.swap_remove(pos);
                }
                clear_bucket = ids.is_empty();
            }
            if clear_bucket {
                self.buckets.remove(&bucket);
            }
        }
    }
}

#[cfg(not(feature = "heap-diagnostics"))]
fn bucket_range(start: usize, size: usize) -> std::ops::RangeInclusive<usize> {
    let end = start.saturating_add(size.saturating_sub(1));
    (start >> REGISTRY_BUCKET_SHIFT)..=(end >> REGISTRY_BUCKET_SHIFT)
}

#[cfg(all(test, not(feature = "heap-diagnostics")))]
mod registry_tests {
    use super::*;

    #[test]
    fn replacement_and_removal_update_address_indexes() {
        let boundary = 1 << REGISTRY_BUCKET_SHIFT;
        let start = boundary - 1;
        let mut registry = ObjectRegistry::new();
        registry.insert(start, 3, ObjectRef(None));
        registry.insert(boundary + 2, 1, ObjectRef(None));
        assert!(registry.find(start).is_some());
        assert!(registry.find(boundary + 1).is_some());

        registry.insert(start, 1, ObjectRef(None));
        assert_eq!(registry.len(), 2);
        assert!(registry.find(boundary).is_none());
        assert!(registry.find(boundary + 2).is_some());

        let id = registry.start_to_id[&start];
        registry.remove_entry(id);
        registry.remove_entry(id);
        registry.remove_entry(usize::MAX);
        assert_eq!(registry.len(), 1);
        assert!(registry.find(start).is_none());
        assert!(!registry.buckets.contains_key(&0));
        assert!(registry.find(boundary + 2).is_some());
    }
}

// SAFETY: F5.TracesEveryGcRef — pinned objects, pending
// finalizers and cross-arena roots are traced. Finalization queues are weak; all remaining fields are non-GC metadata.
unsafe impl<'gc> Collect<'gc> for HeapManager<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        for obj in self.pinned_objects.borrow().iter() {
            obj.trace(cc);
        }
        #[cfg(feature = "multithreading")]
        for ptr in self.cross_arena_roots.borrow().iter() {
            // SAFETY: F1.StwParked; F6.NoEscapeAcrossArena — This is an accepted cross-arena boundary. Coordinated STW keeps every
            // arena alive and all mutators stopped, so each recorded pointer remains valid while the
            // temporary, rebranded handle is traced and cannot escape. `Gc::from_ptr` cannot
            // encode the foreign ownership; see
            // `docs/GC_AND_MEMORY_SAFETY.md#accepted-risk-boundaries`.
            unsafe {
                Gc::from_ptr(ptr.as_ptr()).trace(cc);
            }
        }
        self.pending_finalization.borrow().trace(cc);
    }
}
