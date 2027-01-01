use crate::{
    ArenaId, ByteOffset, CLRString, HeapStorage, ManagedPtr, ObjectRef, ThreadSafeLock,
    layout::{
        ArrayLayoutManager, FieldKey, FieldLayout, FieldLayoutManager, GcDesc, LayoutManager,
        Scalar,
    },
    object::{ObjectInner, Vector},
    storage::FieldStorage,
};
use dotnet_types::{TypeDescription, generics::ConcreteType, resolution::ResolutionS};
use dotnet_utils::sync::{Arc, ExposureFlag, TransferLock};
use dotnetdll::prelude::BaseType;
use gc_arena::{Arena, Collect, Gc, GcWeak, Rootable, collect::Trace};
use std::sync::atomic::{AtomicPtr, Ordering};

const NATIVE_VALUE: i32 = 42;

#[derive(Default)]
struct CountTrace(usize);

impl<'gc> Trace<'gc> for CountTrace {
    fn trace_gc(&mut self, _gc: Gc<'gc, ()>) {
        self.0 += 1;
    }

    fn trace_gc_weak(&mut self, _gc: GcWeak<'gc, ()>) {}
}

fn with_target(test: impl for<'gc> FnOnce(ObjectRef<'gc>)) {
    let arena = Arena::<Rootable![()]>::new(|_| ());
    arena.mutate(|gc, _| {
        test(ObjectRef(Some(Gc::new(
            gc,
            ThreadSafeLock::new(ObjectInner::new(
                HeapStorage::Str(CLRString::from("trace target")),
                ArenaId::INVALID,
            )),
        ))));
    });
}

fn field_layout(reference: Option<(usize, Scalar)>, int_offset: usize) -> FieldLayoutManager {
    let mut gc_desc = GcDesc::default();
    if let Some((offset, Scalar::ObjectRef)) = reference {
        gc_desc.set_offset(offset);
    }
    let has_ref_fields = matches!(reference, Some((_, Scalar::ManagedPtr)));
    let fields = reference
        .map(|(offset, kind)| ("first", offset, kind))
        .into_iter()
        .chain([("number", int_offset, Scalar::Int32)])
        .map(|(name, offset, kind)| {
            (
                FieldKey {
                    owner: TypeDescription::NULL,
                    name: name.into(),
                },
                FieldLayout {
                    position: ByteOffset::new(offset),
                    layout: Arc::new(LayoutManager::Scalar(kind)),
                },
            )
        })
        .collect();
    FieldLayoutManager {
        fields,
        total_size: int_offset + size_of::<i32>(),
        alignment: if has_ref_fields { ObjectRef::SIZE } else { 1 },
        gc_desc,
        has_ref_fields,
    }
}

/// # Safety
/// The caller retains a writable i32 outside all reference slots until the writer joins.
unsafe fn trace_during_native_write<'gc>(
    storage: &impl Collect<'gc>,
    slot: AtomicPtr<i32>,
    count: usize,
) {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let ptr = slot.load(Ordering::Relaxed);
            // SAFETY: F10.RawMemoryAccessValid — the caller retains the storage. This thread
            // writes only the i32 slot, which is disjoint from every reference slot.
            unsafe { ptr.write_unaligned(NATIVE_VALUE) };
        });
        let mut trace = CountTrace::default();
        storage.trace(&mut trace);
        assert_eq!(trace.0, count);
    });
    let ptr = slot.load(Ordering::Relaxed);
    // SAFETY: F10.RawMemoryAccessValid — the slot remains live and the writer has joined.
    assert_eq!(unsafe { ptr.read_unaligned() }, NATIVE_VALUE);
}

fn trace_fields(layout: FieldLayoutManager, bytes: Vec<u8>, int_offset: usize, count: usize) {
    let storage = FieldStorage::new(Arc::new(layout), bytes);
    // SAFETY: F10.BorrowedStorageStable — this lookup occurs before the writer starts,
    // and storage retains the allocation through the writer's join.
    let base = unsafe { storage.raw_data_ptr() };
    let slot = AtomicPtr::new(base.wrapping_add(int_offset).cast());
    // SAFETY: F10.RawMemoryAccessValid — the layout places the integer outside all references.
    unsafe { trace_during_native_write(&storage, slot, count) };
}

fn trace_fields_with_object_ref(offset: usize) {
    with_target(|target| {
        let int_offset = offset + ObjectRef::SIZE;
        let layout = field_layout(Some((offset, Scalar::ObjectRef)), int_offset);
        let mut bytes = vec![0; layout.total_size];
        target.write(&mut bytes[offset..]);
        trace_fields(layout, bytes, int_offset, 1);
    });
}

#[test]
fn field_storage_traces_aligned_reference_during_native_write() {
    trace_fields_with_object_ref(0);
}

#[test]
fn field_storage_traces_unaligned_reference_during_native_write() {
    trace_fields_with_object_ref(1);
}

#[test]
fn field_storage_traces_managed_pointer_during_native_write() {
    with_target(|target| {
        let int_offset = ManagedPtr::SIZE;
        let layout = field_layout(Some((0, Scalar::ManagedPtr)), int_offset);
        let mut bytes = vec![0; layout.total_size];
        ManagedPtr::new(
            target.pointer(),
            TypeDescription::NULL,
            Some(target),
            false,
            None,
        )
        .write(&mut bytes);
        trace_fields(layout, bytes, int_offset, 1);
    });
}

#[test]
fn field_storage_without_references_traces_during_native_write() {
    let layout = field_layout(None, 0);
    let bytes = vec![0; layout.total_size];
    trace_fields(layout, bytes, 0, 0);
}

#[test]
fn vector_traces_structure_elements_during_native_write() {
    with_target(|target| {
        let int_offset = ObjectRef::SIZE;
        let layout = field_layout(Some((0, Scalar::ObjectRef)), int_offset);
        let stride = layout.total_size;
        let mut bytes = vec![0; 2 * stride];
        for element in bytes.chunks_exact_mut(stride) {
            target.write(element);
        }
        let mut vector = Vector::new(
            ConcreteType::new(
                ResolutionS::NULL,
                BaseType::valuetype(TypeDescription::NULL.index),
            ),
            ArrayLayoutManager {
                element_layout: Arc::new(LayoutManager::Field(layout)),
                length: 2,
            },
            bytes,
        );
        let base = vector.get_mut().as_mut_ptr();
        let slot = AtomicPtr::new(base.wrapping_add(stride + int_offset).cast());
        // SAFETY: F10.RawMemoryAccessValid — the last four bytes belong to the second integer.
        unsafe { trace_during_native_write(&vector, slot, 2) };
    });
}

#[test]
fn field_access_during_native_write() {
    let owner = TypeDescription::NULL;
    let mut layout = field_layout(Some((0, Scalar::Int32)), 4);
    layout.alignment = align_of::<i32>();
    let storage = FieldStorage::new_aligned(Arc::new(layout), vec![0; 8]);
    let slot = AtomicPtr::new(
        storage
            .observe_data_base_for_pointer()
            .wrapping_add(4)
            .cast::<i32>(),
    );
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // SAFETY: F10.RawMemoryAccessValid — the storage lives through the join. The
            // managed thread operates on the first integer and this writer owns the second.
            unsafe { slot.load(Ordering::Relaxed).write_unaligned(NATIVE_VALUE) };
        });
        let field = storage.field_at_offset::<i32>(0).unwrap();
        field.write(1);
        assert_eq!(field.read(), 1);
        let name = "first";
        storage
            .get_field_mut_local(owner, name)
            .copy_from_slice(&2_i32.to_ne_bytes());
        assert_eq!(&*storage.get_field_local(owner, name), &2_i32.to_ne_bytes());
        // SAFETY: F2.DescriptorMatchesEcmaLayout — the destination is an i32.
        unsafe {
            storage.set_field_atomic(
                owner,
                name,
                &3_i32.to_ne_bytes(),
                Ordering::Release,
                TransferLock::new().permit(),
                &ExposureFlag::new(),
            )
        };
        assert_eq!(
            storage.get_field_atomic(
                owner,
                name,
                Ordering::Acquire,
                TransferLock::new().permit(),
                &ExposureFlag::new()
            ),
            3_i32.to_ne_bytes()
        );
    });
    assert_eq!(
        storage.field_at_offset::<i32>(4).unwrap().read(),
        NATIVE_VALUE
    );
}

#[test]
fn atomic_reference_round_trip_and_trace() {
    with_target(|target| {
        let owner = TypeDescription::NULL;
        let direct = field_layout(Some((0, Scalar::ObjectRef)), ObjectRef::SIZE);
        // A one-field struct can be exactly the same size as its reference.
        let mut inner = direct.clone();
        inner.fields.retain(|key, _| key.name == "first");
        inner.total_size = ObjectRef::SIZE;
        inner.alignment = align_of::<*mut u8>();
        let mut nested = direct.clone();
        nested
            .fields
            .get_mut(&FieldKey {
                owner,
                name: "first".into(),
            })
            .unwrap()
            .layout = Arc::new(LayoutManager::Field(inner));
        for layout in [direct, nested] {
            let bytes = vec![0; layout.total_size];
            let storage = FieldStorage::new_aligned(Arc::new(layout), bytes);
            let mut encoded = [0; ObjectRef::SIZE];
            target.write(&mut encoded);
            // SAFETY: F1.GcHandleRooted — this local storage and its target both live
            // inside this mutation. No heap owner needs a barrier.
            unsafe {
                storage.set_field_atomic(
                    owner,
                    "first",
                    &encoded,
                    Ordering::Release,
                    TransferLock::new().permit(),
                    &ExposureFlag::new(),
                )
            };
            let mut trace = CountTrace::default();
            storage.trace(&mut trace);
            assert_eq!(trace.0, 1);
            let loaded = storage.get_field_atomic(
                owner,
                "first",
                Ordering::Acquire,
                TransferLock::new().permit(),
                &ExposureFlag::new(),
            );
            // SAFETY: F1.GcHandleRooted — the slot holds the live target of this mutation.
            let value = unsafe { ObjectRef::read_unchecked(&loaded) };
            assert_eq!(value, target);
            // SAFETY: F2.DescriptorMatchesEcmaLayout — a zero word encodes a null reference.
            unsafe {
                storage.set_field_atomic(
                    owner,
                    "first",
                    &[0; ObjectRef::SIZE],
                    Ordering::SeqCst,
                    TransferLock::new().permit(),
                    &ExposureFlag::new(),
                )
            };
            let mut cleared = CountTrace::default();
            storage.trace(&mut cleared);
            assert_eq!(cleared.0, 0);
        }
    });
}
