use crate::layout::{
    FieldLayoutManager, FieldType, HasLayout, LayoutRef, PrimitiveFieldType, ReferenceFieldType,
    Scalar,
};

#[cfg(any(feature = "memory-validation", debug_assertions))]
use crate::ValidationTag;
use dotnet_types::TypeDescription;
use dotnet_utils::sync::{
    MappedRwLockReadGuard, MappedRwLockWriteGuard, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use dotnet_utils::{
    atomic::{Atomic, PointerAtomicOp, remove_atomic_locations_in_range},
    is_ptr_aligned_to_field,
    sync::{Arc, ExposureFlag, Ordering, TransferPermit},
};
use gc_arena::{Collect, collect::Trace};
use std::{
    fmt::{self, Debug, Formatter},
    marker::PhantomData,
    ops::Range,
    sync::LazyLock,
};

#[cfg(any(feature = "memory-validation", debug_assertions))]
const FIELD_STORAGE_MAGIC: u64 = 0x5AFE_F1E1_D500_0000;

static TRACE_GC_PTR_READ: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DOTNET_TRACE_GC_PTR_READ").is_ok());

type FieldStorageData = RwLock<FieldBytes>;

// Keep the ordinary Vec and its allocation identity intact. Box the aligned
// descriptor so the uncommon representation does not grow every FieldStorage.
enum FieldBytes {
    Ordinary(Vec<u8>),
    Aligned(Box<AlignedBytes>),
}

struct AlignedBytes {
    allocation: Vec<u8>,
    offset: usize,
}

#[cfg(all(not(loom), target_pointer_width = "64"))]
const _: () = assert!(size_of::<FieldBytes>() == size_of::<Vec<u8>>());

impl FieldBytes {
    fn parts(&self) -> (&Vec<u8>, usize) {
        match self {
            Self::Ordinary(data) => (data, 0),
            Self::Aligned(data) => (&data.allocation, data.offset),
        }
    }

    fn parts_mut(&mut self) -> (&mut Vec<u8>, usize) {
        match self {
            Self::Ordinary(data) => (data, 0),
            Self::Aligned(data) => (&mut data.allocation, data.offset),
        }
    }

    fn payload(&self) -> &[u8] {
        let (data, offset) = self.parts();
        &data[offset..]
    }

    fn payload_mut(&mut self) -> &mut [u8] {
        let (data, offset) = self.parts_mut();
        &mut data[offset..]
    }

    // Native code can write to adjacent fields without taking our lock. Constructing a
    // slice of the entire Vec before indexing it would also borrow those fields.
    fn range(&self, range: Range<usize>) -> Option<&[u8]> {
        let (base, len) = self.block();
        if range.start > range.end || range.end > len {
            return None;
        }
        // SAFETY: F10.RawMemoryAccessValid — the checked range lies in the initialized
        // payload. The read guard keeps it stable for the lifetime of this borrow.
        Some(unsafe { std::slice::from_raw_parts(base.wrapping_add(range.start), range.len()) })
    }

    fn range_mut(&mut self, range: Range<usize>) -> &mut [u8] {
        let (data, offset) = self.parts_mut();
        assert!(range.start <= range.end && range.end <= data.len() - offset);
        let start = data.as_mut_ptr().wrapping_add(offset + range.start);
        // SAFETY: F10.RawMemoryAccessValid — the write guard gives exclusive access
        // to this checked range. Adjacent bytes are never borrowed.
        unsafe { std::slice::from_raw_parts_mut(start, range.len()) }
    }

    fn block(&self) -> (*const u8, usize) {
        let (data, offset) = self.parts();
        (data.as_ptr().wrapping_add(offset), data.len() - offset)
    }
}

fn allocate_aligned_bytes(bytes: Vec<u8>, alignment: usize) -> AlignedBytes {
    assert!(alignment.is_power_of_two());
    assert!(alignment > 1);
    let len = bytes.len();
    let padding = alignment - 1;
    let allocation_len = len
        .checked_add(padding)
        .expect("FieldStorage allocation size overflow");
    let mut allocation = vec![0; allocation_len];
    let offset = allocation.as_ptr().align_offset(alignment);
    assert_ne!(offset, usize::MAX, "FieldStorage alignment is unsupported");
    let end = offset
        .checked_add(len)
        .expect("FieldStorage aligned range overflow");
    assert!(
        end <= allocation.len(),
        "FieldStorage aligned range out of bounds"
    );
    allocation[offset..end].copy_from_slice(&bytes);
    allocation.truncate(end);
    AlignedBytes { allocation, offset }
}

pub type FieldDataReadGuard<'a> = MappedRwLockReadGuard<'a, [u8]>;
pub type FieldDataWriteGuard<'a> = MappedRwLockWriteGuard<'a, [u8]>;

/// A reference to a specific field, carrying its layout type.
///
/// Callers establish the lifetime of a stored object reference when reading it.
/// ```compile_fail,E0133
/// use dotnet_value::{ObjectRef, storage::FieldStorage};
/// fn escape(storage: &FieldStorage) -> ObjectRef<'static> {
///     storage.field_at_offset::<ObjectRef<'static>>(0).unwrap().read_reference()
/// }
/// ```
/// The same restriction applies to managed pointers.
/// ```compile_fail,E0133
/// use dotnet_value::{ManagedPtr, storage::FieldStorage};
/// fn escape(storage: &FieldStorage) -> ManagedPtr<'static> {
///     storage.field_at_offset::<ManagedPtr<'static>>(0).unwrap().read_reference()
/// }
/// ```
pub struct FieldRef<'a, T: FieldType> {
    storage: &'a FieldStorage,
    offset: usize,
    _type: PhantomData<T>,
}

impl<T: FieldType> FieldRef<'_, T> {
    fn range(&self) -> Range<usize> {
        self.offset..self.offset + T::SCALAR.size_const()
    }

    fn read_slot(&self) -> FieldDataReadGuard<'_> {
        self.storage.validate_magic();
        RwLockReadGuard::map(self.storage.data.read(), |data| {
            data.range(self.range()).expect("field outside storage")
        })
    }

    fn write_slot(&self, value: T) {
        self.storage.validate_magic();
        value.write_to(self.storage.data.write().range_mut(self.range()));
    }
}

impl<T: PrimitiveFieldType> FieldRef<'_, T> {
    pub fn read(&self) -> T {
        // SAFETY: F2.DescriptorMatchesEcmaLayout — every bit pattern is valid for T
        // and the guard covers the complete field.
        unsafe { T::read_from(&self.read_slot()) }
    }

    pub fn write(&self, value: T) {
        self.write_slot(value)
    }
}

impl<T: ReferenceFieldType> FieldRef<'_, T> {
    /// Reads the reference currently stored in this slot.
    ///
    /// # Safety
    /// The slot must contain a valid encoding of `T` when read. The reference must
    /// have the brand selected by `T`, and its allocation and any pointer origin
    /// must remain live for the returned value's lifetime.
    pub unsafe fn read_reference(&self) -> T {
        // SAFETY: F1.GcHandleRooted — the caller supplies the encoding, brand and
        // liveness proof. Construction checks the kind and the guard covers the slot.
        unsafe { T::read_from(&self.read_slot()) }
    }

    /// Writes a reference into this slot.
    ///
    /// # Safety
    /// The stored value must remain valid whenever this storage is traced or
    /// read, including through copies of the storage. The caller must ensure
    /// the destination can retain this reference and perform any write-barrier
    /// bookkeeping required by its owner.
    pub unsafe fn write_reference(&self, value: T) {
        self.write_slot(value)
    }
}

pub struct BoundedPtr {
    ptr: *mut u8,
    len: usize,
}

impl BoundedPtr {
    pub fn new(ptr: *mut u8, len: usize) -> Self {
        Self { ptr, len }
    }

    /// # Safety
    /// The pointer must be live and readable for the selected range, with no concurrent
    /// writes. Bytes must encode a valid `T`, whose owners outlive the result.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "the checked offset is converted to a slice and decoded as one field value"
    )]
    pub unsafe fn read<T: FieldType>(&self, offset: usize) -> T {
        assert!(offset + size_of::<T>() <= self.len);
        // SAFETY: F10.RawMemoryAccessValid — The FieldStorage layout and access guard guarantee valid storage for this raw operation.
        unsafe {
            T::read_from(std::slice::from_raw_parts(
                self.ptr.add(offset),
                size_of::<T>(),
            ))
        }
    }
}

pub struct FieldStorage {
    #[cfg(any(feature = "memory-validation", debug_assertions))]
    magic: ValidationTag,
    layout: Arc<FieldLayoutManager>,
    data: FieldStorageData,
}

impl Clone for FieldStorage {
    fn clone(&self) -> Self {
        self.validate_magic();
        let data = self.data.read();
        let cloned_data = data.payload().to_vec();
        let aligned = matches!(&*data, FieldBytes::Aligned(_));
        drop(data);
        if aligned {
            Self::new_aligned(self.layout.clone(), cloned_data)
        } else {
            Self::new(self.layout.clone(), cloned_data)
        }
    }
}

impl PartialEq for FieldStorage {
    fn eq(&self, other: &Self) -> bool {
        self.validate_magic();
        other.validate_magic();
        if !Arc::ptr_eq(&self.layout, &other.layout) {
            return false;
        }

        self.with_data(|lhs| other.with_data(|rhs| lhs == rhs))
    }
}

impl Drop for FieldStorage {
    fn drop(&mut self) {
        let (base, len) = self.data.get_mut().block();
        remove_atomic_locations_in_range(base, len);
    }
}

impl FieldStorage {
    pub fn new(layout: Arc<FieldLayoutManager>, data: Vec<u8>) -> Self {
        Self {
            #[cfg(any(feature = "memory-validation", debug_assertions))]
            magic: ValidationTag::new(FIELD_STORAGE_MAGIC),
            layout,
            data: RwLock::new(FieldBytes::Ordinary(data)),
        }
    }

    /// Creates field storage with a backing payload aligned for the layout and
    /// native 8-byte atomic field access. `data` must have exactly the layout's
    /// total size. The logical byte range and layout are unchanged; the aligned
    /// prefix is recorded separately from the logical layout.
    ///
    /// # Panics
    /// Panics if `data` does not match the layout size or the aligned allocation
    /// size overflows.
    pub fn new_aligned(layout: Arc<FieldLayoutManager>, data: Vec<u8>) -> Self {
        let alignment = layout.alignment.max(size_of::<u64>());
        assert_eq!(data.len(), layout.total_size);
        let data = allocate_aligned_bytes(data, alignment);
        Self {
            #[cfg(any(feature = "memory-validation", debug_assertions))]
            magic: ValidationTag::new(FIELD_STORAGE_MAGIC),
            layout,
            data: RwLock::new(FieldBytes::Aligned(Box::new(data))),
        }
    }

    fn validate_magic(&self) {
        #[cfg(any(feature = "memory-validation", debug_assertions))]
        self.magic.validate(FIELD_STORAGE_MAGIC, "FieldStorage");
    }

    /// Gets a typed field reference after checking the declared field width.
    pub fn field<T: FieldType>(
        &self,
        owner: TypeDescription,
        name: &str,
    ) -> Option<FieldRef<'_, T>> {
        let field = self.layout.get_field(owner, name)?;
        let width = field.declared_layout().size().as_usize();
        if matches!(T::SCALAR, Scalar::ObjectRef | Scalar::ManagedPtr)
            && T::SCALAR.size_const() != width
        {
            return None;
        }
        assert_eq!(T::SCALAR.size_const(), width);
        self.field_at_offset(field.position.as_usize())
    }

    /// Gets a typed field reference at a layout-resolved byte offset.
    ///
    /// Reference types require an exact scalar-kind match at the slot start.
    /// Primitive fields must fit without overlapping any reference slot.
    pub fn field_at_offset<T: FieldType>(&self, offset: usize) -> Option<FieldRef<'_, T>> {
        let end = offset.checked_add(T::SCALAR.size_const())?;
        if end > self.layout.total_size {
            return None;
        }
        let layout = LayoutRef::Field(&self.layout);
        let valid = if matches!(T::SCALAR, Scalar::ObjectRef | Scalar::ManagedPtr) {
            layout.has_reference_at(offset, &T::SCALAR)
        } else {
            !layout.overlaps_reference(offset..end)
        };
        if !valid {
            return None;
        }
        Some(FieldRef {
            storage: self,
            offset,
            _type: PhantomData,
        })
    }

    pub fn with_data<T>(&self, f: impl FnOnce(&[u8]) -> T) -> T {
        self.validate_magic();

        f(self.data.read().payload())
    }

    pub fn with_data_mut<T>(&self, f: impl FnOnce(&mut [u8]) -> T) -> T {
        self.validate_magic();

        f(self.data.write().payload_mut())
    }

    /// Invokes `f` with the payload base and length under the read guard, without
    /// constructing a slice. Native code and unmanaged aliases can access bytes that
    /// the caller does not touch, so the caller borrows or reads only its own range.
    /// The base carries the allocation's provenance. It is dangling when the payload
    /// is empty and must not be used after `f` returns.
    pub fn with_data_block<T>(&self, f: impl FnOnce(*const u8, usize) -> T) -> T {
        self.validate_magic();
        let guard = self.data.read();
        let (base, len) = guard.block();
        f(base, len)
    }

    /// Like [`Self::with_data_block`], under the write guard and with a writable base.
    pub fn with_data_block_mut<T>(&self, f: impl FnOnce(*mut u8, usize) -> T) -> T {
        self.validate_magic();
        let mut guard = self.data.write();
        let (data, offset) = guard.parts_mut();
        let len = data.len() - offset;
        f(data.as_mut_ptr().wrapping_add(offset), len)
    }

    /// Returns the logical payload length while excluding concurrent field writers.
    ///
    /// This reads Vec metadata only; it does not construct a slice over the payload bytes.
    pub fn data_len(&self) -> usize {
        self.observe_data_block().1
    }

    /// Snapshots the logical payload base while excluding concurrent field writers.
    /// The returned pointer retains neither the guard nor permission to access bytes.
    pub(crate) fn observe_data_base(&self) -> *const u8 {
        self.observe_data_block().0
    }

    /// Snapshots the logical payload base and length together while excluding concurrent field
    /// writers, without constructing a payload slice. The base is derived from the Vec's own
    /// allocation pointer, so it carries provenance for the payload; the snapshot retains neither
    /// the guard nor permission to access bytes.
    pub fn observe_data_block(&self) -> (*const u8, usize) {
        self.validate_magic();
        self.data.read().block()
    }

    /// Snapshots the logical base with writable allocation provenance, without
    /// borrowing the payload bytes. Use this when an observed address may later
    /// be exposed as an unmanaged pointer. The snapshot retains neither the
    /// storage owner nor the lock; it does not authorize any payload access.
    pub fn observe_data_base_for_pointer(&self) -> *mut u8 {
        self.observe_data_block_for_pointer().0
    }

    /// Like [`Self::observe_data_base_for_pointer`], with the initialized length
    /// observed under the same guard for range checks.
    pub fn observe_data_block_for_pointer(&self) -> (*mut u8, usize) {
        self.validate_magic();
        let mut guard = self.data.write();
        let (data, offset) = guard.parts_mut();
        (data.as_mut_ptr().wrapping_add(offset), data.len() - offset)
    }

    /// Invokes `f` with exactly the requested in-bounds byte range, without
    /// first constructing a slice over the whole payload.
    pub(crate) fn try_with_data_range<T>(
        &self,
        offset: usize,
        size: usize,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        self.validate_magic();
        let guard = self.data.read();
        guard.range(offset..offset.checked_add(size)?).map(f)
    }

    /// Invokes `f` with up to `max_size` bytes from `offset`, passing a shorter
    /// slice when the payload ends first, as P/Invoke buffers require.
    pub(crate) fn with_data_up_to<T>(
        &self,
        offset: usize,
        max_size: usize,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        self.validate_magic();
        let guard = self.data.read();
        let end = offset.saturating_add(max_size).min(guard.block().1);
        guard.range(offset..end).map(f)
    }

    pub fn layout(&self) -> &Arc<FieldLayoutManager> {
        &self.layout
    }

    pub fn has_field(&self, owner: TypeDescription, name: &str) -> bool {
        self.layout.get_field(owner, name).is_some()
    }

    pub fn get_field_local(&self, owner: TypeDescription, name: &str) -> FieldDataReadGuard<'_> {
        self.validate_magic();
        let field = self.layout.get_field(owner, name).expect("Field not found");
        let alignment = field.layout.alignment();
        let range = field.as_range();

        let guard = RwLockReadGuard::map(self.data.read(), |v| {
            v.range(range).expect("field outside storage")
        });
        debug_assert!(
            is_ptr_aligned_to_field(guard.as_ptr(), alignment),
            "Alignment violation: FieldStorage::get_field_local: ptr {:p} is not aligned to {} bytes",
            guard.as_ptr(),
            alignment
        );
        guard
    }

    pub fn get_field_mut_local(
        &self,
        owner: TypeDescription,
        name: &str,
    ) -> FieldDataWriteGuard<'_> {
        self.validate_magic();
        let field = self.layout.get_field(owner, name).expect("Field not found");
        let alignment = field.layout.alignment();
        let range = field.as_range();

        let guard = RwLockWriteGuard::map(self.data.write(), |v| v.range_mut(range));
        debug_assert!(
            is_ptr_aligned_to_field(guard.as_ptr(), alignment),
            "Alignment violation: FieldStorage::get_field_mut_local: ptr {:p} is not aligned to {} bytes",
            guard.as_ptr(),
            alignment
        );
        guard
    }

    /// Returns a copy of the field's data using atomic operations for supported sizes.
    /// This method respects the provided `Ordering` and is suitable for volatile access.
    /// It acquires a read access guard; for sizes > 8 or misaligned fields the guard
    /// protects a non-atomic memcpy fallback instead of a hardware atomic load.
    ///
    /// # Memory Ordering
    /// Callers derive `ord` from `AccessKind`: acquire for a volatile load, relaxed otherwise.
    pub fn get_field_atomic(
        &self,
        owner: TypeDescription,
        name: &str,
        ord: Ordering,
        permit: TransferPermit<'_>,
        exposed: &ExposureFlag,
    ) -> Vec<u8> {
        // Resolve the layout before taking the data lock to avoid borrow re-entry.
        let field = self.layout.get_field(owner, name).expect("Field not found");
        let alignment = field.declared_layout().alignment();

        self.validate_magic();
        let range = field.as_range();
        let guard = RwLockReadGuard::map(self.data.read(), |v| {
            v.range(range).expect("field outside storage")
        });
        let field_ptr = guard.as_ptr();
        debug_assert!(
            is_ptr_aligned_to_field(field_ptr, alignment),
            "Alignment violation: FieldStorage::get_field_atomic: ptr {:p} is not aligned to {} bytes",
            field_ptr,
            alignment
        );
        // A struct containing just one reference also fits in an integer atomic.
        // Moving that word through an integer would discard the pointer's provenance.
        if guard.len() == size_of::<*mut u8>() && field.declared_layout().is_or_contains_refs() {
            // SAFETY: F10.RawMemoryAccessValid — the layout selects a single pointer word.
            // The read guard excludes writers even when an unaligned load is needed.
            let loaded = unsafe {
                PointerAtomicOp::Load(ord)
                    .execute(&permit.acquire(exposed.get()), field_ptr.cast_mut())
            };
            let (ptr, _) = loaded.expect("pointer loads support unaligned slots");
            let mut bytes = vec![0u8; guard.len()];
            // SAFETY: F10.RawMemoryAccessValid — the new buffer has exactly one word.
            unsafe { bytes.as_mut_ptr().cast::<*mut u8>().write_unaligned(ptr) };
            return bytes;
        }
        // SAFETY: F10.RawMemoryAccessValid — the guard covers this entire field.
        // Wider aggregates use the lock-protected byte copy.
        unsafe { Atomic::load_field(&permit.acquire(exposed.get()), field_ptr, guard.len(), ord) }
    }

    /// Sets the field's data using atomic operations for supported sizes.
    /// This method respects the provided `Ordering` and is suitable for volatile access.
    /// It acquires a write access guard; for sizes > 8 or misaligned fields the guard
    /// protects a non-atomic memcpy fallback instead of a hardware atomic store.
    ///
    /// # Memory Ordering
    /// Callers derive `ord` from `AccessKind`: release for a volatile store, relaxed otherwise.
    ///
    /// # Safety
    /// Any references in `value` must be valid for this field, retain their storage
    /// provenance and stay live whenever traced. The caller must perform any write
    /// barrier required by the owner.
    pub unsafe fn set_field_atomic(
        &self,
        owner: TypeDescription,
        name: &str,
        value: &[u8],
        ord: Ordering,
        permit: TransferPermit<'_>,
        exposed: &ExposureFlag,
    ) {
        // Resolve the layout before taking the data lock to avoid borrow re-entry.
        let field = self.layout.get_field(owner, name).expect("Field not found");
        let alignment = field.layout.alignment();

        self.validate_magic();
        let range = field.as_range();
        assert_eq!(
            value.len(),
            range.len(),
            "atomic store must cover one field"
        );
        let mut guard = RwLockWriteGuard::map(self.data.write(), |v| v.range_mut(range));
        let field_ptr = guard.as_mut_ptr();
        debug_assert!(
            is_ptr_aligned_to_field(field_ptr, alignment),
            "Alignment violation: FieldStorage::set_field_atomic: ptr {:p} is not aligned to {} bytes",
            field_ptr,
            alignment
        );
        if guard.len() == size_of::<*mut u8>() && field.declared_layout().is_or_contains_refs() {
            // SAFETY: F10.RawMemoryAccessValid — the width check covers one complete
            // pointer. The caller supplies its initialized encoding.
            let ptr = unsafe { value.as_ptr().cast::<*mut u8>().read_unaligned() };
            // SAFETY: F10.RawMemoryAccessValid — the write guard protects this complete
            // pointer slot, including the fallback for an unaligned field.
            let stored = unsafe {
                PointerAtomicOp::Store(ptr, ord).execute(&permit.acquire(exposed.get()), field_ptr)
            };
            stored.expect("pointer stores support unaligned slots");
        } else {
            // SAFETY: F10.RawMemoryAccessValid — the write guard covers value.len()
            // bytes. Wider aggregates use the lock-protected byte copy.
            unsafe { Atomic::store_field(&permit.acquire(exposed.get()), field_ptr, value, ord) }
        }
    }

    /// Returns the logical payload base without acquiring a field access guard.
    /// The address retains neither the owner/root nor a borrow/lock and does not
    /// itself authorize payload access.
    ///
    /// # Safety
    /// The caller must retain the owner and ensure synchronization is provided
    /// elsewhere (e.g. during STW GC), with no writer or reallocation while the
    /// pointer is used. Any access must independently satisfy its range and aliasing contract.
    #[allow(
        unused_unsafe,
        reason = "compat::RwLock::data_ptr is unsafe while parking_lot::RwLock::data_ptr is safe"
    )]
    pub unsafe fn raw_data_ptr(&self) -> *mut u8 {
        // SAFETY: F10.BorrowedStorageStable — this function's `# Safety` contract excludes writers and reallocation while the pointer is used; here it is dereferenced only for the base lookup below.
        let data_ptr = unsafe { self.data.data_ptr() };
        // SAFETY: F10.RawMemoryAccessValid — `data_ptr` points to the backing descriptor, which
        // the caller's synchronization keeps exclusive for this lookup. Vec::as_mut_ptr does
        // not borrow the payload bytes.
        let (data, offset) = unsafe { (*data_ptr).parts_mut() };
        data.as_mut_ptr().wrapping_add(offset)
    }
}

// SAFETY: F5.TracesEveryGcRef — the layout visits every ObjectRef and ManagedPtr slot.
unsafe impl<'gc> Collect<'gc> for FieldStorage {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.validate_magic();
        #[allow(
            unused_unsafe,
            reason = "compat::RwLock::data_ptr is unsafe while parking_lot::RwLock::data_ptr is safe"
        )]
        // SAFETY: F1.StwParked — managed writers cannot change the backing descriptor.
        let data_ptr = unsafe { self.data.data_ptr() };
        // SAFETY: F10.BorrowedStorageStable — the descriptor stays live. block() reads only
        // the allocation pointer, logical offset and length.
        let (base, len) = unsafe { &*data_ptr }.block();
        // SAFETY: F1.StwParked; F11.NativeWritesNoReferences — the allocation is stable,
        // and any concurrent native writes are outside its reference slots.
        let block = unsafe { crate::layout::TracedBlock::new(base, len) };
        if *TRACE_GC_PTR_READ {
            eprintln!(
                "[GC] FieldStorage trace: data_len={} gc_desc_bitmap={:?} gc_desc_unaligned={:?}",
                len, self.layout.gc_desc.bitmap, self.layout.gc_desc.unaligned_offsets
            );
        }
        // SAFETY: F2.DescriptorMatchesEcmaLayout — this layout describes the stored reference encodings.
        unsafe { self.layout.trace(block, cc) };
    }
}

impl Debug for FieldStorage {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let len = self.data_len();
        write!(f, "FieldStorage({} bytes)", len)
    }
}

#[cfg(all(test, debug_assertions))]
mod alignment_tests {
    use super::*;
    use crate::layout::{FieldKey, FieldLayout, GcDesc, LayoutManager, Scalar};
    use dotnet_types::TypeDescription;

    const FIELD_NAME: &str = "misaligned";

    fn misaligned_int32_storage() -> FieldStorage {
        let data = vec![0; 8];
        let offset = (0..4)
            .find(|offset| {
                !is_ptr_aligned_to_field(data.as_ptr().wrapping_add(*offset), align_of::<i32>())
            })
            .expect("one of four consecutive byte addresses must be misaligned for i32");
        let layout = Arc::new(FieldLayoutManager {
            fields: [(
                FieldKey {
                    owner: TypeDescription::NULL,
                    name: FIELD_NAME.to_string(),
                },
                FieldLayout {
                    position: crate::ByteOffset::new(offset),
                    layout: Arc::new(LayoutManager::Scalar(Scalar::Int32)),
                },
            )]
            .into_iter()
            .collect(),
            total_size: data.len(),
            alignment: align_of::<i32>(),
            gc_desc: GcDesc::default(),
            has_ref_fields: false,
        });

        FieldStorage::new(layout, data)
    }

    #[test]
    fn aligned_storage_preserves_allocation_alignment_and_layout_offsets() {
        let owner = TypeDescription::NULL;
        let layout = Arc::new(FieldLayoutManager {
            fields: [
                (
                    FieldKey {
                        owner,
                        name: "prefix".to_string(),
                    },
                    FieldLayout {
                        position: crate::ByteOffset::new(0),
                        layout: Arc::new(LayoutManager::Scalar(Scalar::UInt8)),
                    },
                ),
                (
                    FieldKey {
                        owner,
                        name: "word".to_string(),
                    },
                    FieldLayout {
                        position: crate::ByteOffset::new(8),
                        layout: Arc::new(LayoutManager::Scalar(Scalar::Int64)),
                    },
                ),
            ]
            .into_iter()
            .collect(),
            total_size: 16,
            alignment: 8,
            gc_desc: GcDesc::default(),
            has_ref_fields: false,
        });
        let bytes = (0..16).collect::<Vec<u8>>();
        let storage = FieldStorage::new_aligned(layout.clone(), bytes.clone());

        let (base, len) = storage.observe_data_block();
        assert_eq!(base.addr() % 8, 0);
        assert_eq!(len, bytes.len());
        assert!(Arc::ptr_eq(storage.layout(), &layout));
        assert_eq!(
            storage
                .layout()
                .get_field(owner, "prefix")
                .unwrap()
                .position
                .as_usize(),
            0
        );
        assert_eq!(
            storage
                .layout()
                .get_field(owner, "word")
                .unwrap()
                .position
                .as_usize(),
            8
        );
        assert_eq!(storage.with_data(|data| data.to_vec()), bytes);
        assert_eq!(
            storage.get_field_atomic(
                owner,
                "word",
                Ordering::Acquire,
                dotnet_utils::sync::TransferLock::new().permit(),
                &ExposureFlag::new()
            ),
            bytes[8..16]
        );

        let cloned = storage.clone();
        assert_eq!(cloned.observe_data_block().0.addr() % 8, 0);
        assert_eq!(cloned.with_data(|data| data.to_vec()), bytes);
        let (writable, len) = cloned.observe_data_block_for_pointer();
        assert_eq!(len, bytes.len());
        // SAFETY: F10.RawMemoryAccessValid — the clone is local to this test and
        // has at least one initialized byte. No access or borrow overlaps this write.
        unsafe { writable.write(42) };
        assert_eq!(cloned.with_data(|data| data[0]), 42);

        let mut ordinary_bytes = Vec::with_capacity(32);
        ordinary_bytes.extend_from_slice(&bytes);
        let ordinary_base = ordinary_bytes.as_ptr();
        let ordinary = FieldStorage::new(layout, ordinary_bytes);
        assert_eq!(ordinary.observe_data_base(), ordinary_base);
        assert_eq!(ordinary.with_data(|data| data.to_vec()), bytes);

        // Arrange for the ordinary allocation's length to match the size of a
        // logically unrelated aligned payload plus its would-be prefix.
        // A second live allocation ensures at least one can be selected even
        // when an allocator happens to return a highly aligned address.
        let mut buffers = (0..16)
            .map(|_| Vec::<u8>::with_capacity(4097))
            .collect::<Vec<_>>();
        let (mut ordinary_bytes, alignment, prefix) = buffers
            .drain(..)
            .find_map(|data| {
                let base = data.as_ptr();
                let alignment = (1usize << (base.addr().trailing_zeros() + 1)).max(8);
                let prefix = base.align_offset(alignment);
                (prefix < data.capacity()).then_some((data, alignment, prefix))
            })
            .expect("one allocation has a nonzero alignment prefix that fits");
        let base = ordinary_bytes.as_ptr();
        ordinary_bytes.resize(prefix + 1, 0xA5);
        let layout = Arc::new(FieldLayoutManager {
            fields: Default::default(),
            total_size: 1,
            alignment,
            gc_desc: GcDesc::default(),
            has_ref_fields: false,
        });
        let storage = FieldStorage::new(layout, ordinary_bytes);
        assert_eq!(storage.observe_data_block(), (base, prefix + 1));
        assert_eq!(
            storage.with_data(|data| data.to_vec()),
            vec![0xA5; prefix + 1]
        );
        assert_eq!(storage.clone().data_len(), prefix + 1);
    }

    #[test]
    #[should_panic(expected = "atomic store must cover one field")]
    fn atomic_store_checks_width_before_writing() {
        let storage = misaligned_int32_storage();
        // SAFETY: F2.DescriptorMatchesEcmaLayout — the field contains no references.
        unsafe {
            storage.set_field_atomic(
                TypeDescription::NULL,
                FIELD_NAME,
                &[0; 8],
                Ordering::Release,
                dotnet_utils::sync::TransferLock::new().permit(),
                &ExposureFlag::new(),
            )
        };
    }

    #[test]
    #[should_panic(expected = "Alignment violation: FieldStorage::get_field_local")]
    fn get_field_local_rejects_misaligned_storage() {
        let storage = misaligned_int32_storage();
        let _guard = storage.get_field_local(TypeDescription::NULL, FIELD_NAME);
    }

    #[test]
    #[should_panic(expected = "Alignment violation: FieldStorage::get_field_mut_local")]
    fn get_field_mut_local_rejects_misaligned_storage() {
        let storage = misaligned_int32_storage();
        let _guard = storage.get_field_mut_local(TypeDescription::NULL, FIELD_NAME);
    }

    #[test]
    #[should_panic(expected = "Alignment violation: FieldStorage::get_field_atomic")]
    fn get_field_atomic_rejects_misaligned_storage() {
        let storage = misaligned_int32_storage();
        let _ = storage.get_field_atomic(
            TypeDescription::NULL,
            FIELD_NAME,
            Ordering::Acquire,
            dotnet_utils::sync::TransferLock::new().permit(),
            &ExposureFlag::new(),
        );
    }

    #[test]
    #[should_panic(expected = "Alignment violation: FieldStorage::set_field_atomic")]
    fn set_field_atomic_rejects_misaligned_storage() {
        let storage = misaligned_int32_storage();
        // SAFETY: F2.DescriptorMatchesEcmaLayout — the destination is an i32.
        unsafe {
            storage.set_field_atomic(
                TypeDescription::NULL,
                FIELD_NAME,
                &[0; size_of::<i32>()],
                Ordering::Release,
                dotnet_utils::sync::TransferLock::new().permit(),
                &ExposureFlag::new(),
            );
        }
    }
}

#[cfg(test)]
mod safe_api_tests {
    use super::*;
    use crate::{
        ObjectRef,
        layout::{FieldKey, FieldLayout, GcDesc, LayoutManager},
        pointer::ManagedPtr,
    };
    use hashbrown::HashMap;

    fn storage(kind: Scalar) -> FieldStorage {
        let size = kind.size_const();
        let mut fields = HashMap::new();
        fields.insert(
            FieldKey {
                owner: TypeDescription::NULL,
                name: "slot".into(),
            },
            FieldLayout {
                position: crate::ByteOffset::new(0),
                layout: Arc::new(LayoutManager::Scalar(kind)),
            },
        );
        FieldStorage::new(
            Arc::new(FieldLayoutManager {
                fields,
                total_size: size,
                alignment: 8,
                gc_desc: GcDesc::default(),
                has_ref_fields: false,
            }),
            vec![0; size],
        )
    }

    #[cfg(feature = "multithreading")]
    #[test]
    fn object_size_while_storage_read_guard_is_held() {
        let object = crate::object::Object::new(
            TypeDescription::NULL,
            dotnet_types::generics::GenericLookup::default(),
            storage(Scalar::Int64),
        );
        std::thread::scope(|scope| {
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let object_ref = &object;
            scope.spawn(move || {
                object_ref.instance_storage.with_data(|_| {
                    ready_tx.send(()).unwrap();
                    done_rx.recv().unwrap();
                })
            });
            ready_rx.recv().unwrap();
            assert_eq!(object.size_bytes(), size_of::<crate::object::Object>() + 8);
            done_tx.send(()).unwrap();
        });
    }

    #[test]
    fn nested_and_array_reference_slots_require_exact_start() {
        let inner = storage(Scalar::ObjectRef);
        let mut outer = storage(Scalar::ObjectRef);
        let width = Scalar::ObjectRef.size_const();
        Arc::make_mut(&mut outer.layout)
            .fields
            .values_mut()
            .next()
            .unwrap()
            .layout = Arc::new(LayoutManager::Array(crate::layout::ArrayLayoutManager {
            element_layout: Arc::new(LayoutManager::Field((*inner.layout).clone())),
            length: 2,
        }));
        Arc::make_mut(&mut outer.layout).total_size = width * 2;
        *outer.data.write() = FieldBytes::Ordinary(vec![0; width * 2]);
        assert!(outer.field_at_offset::<ObjectRef>(0).is_some());
        assert!(outer.field_at_offset::<ObjectRef>(width).is_some());
        assert!(outer.field_at_offset::<ObjectRef>(1).is_none());
        assert!(outer.field_at_offset::<ObjectRef>(width * 2).is_none());
        assert!(outer.field_at_offset::<u8>(width).is_none());
        assert!(outer.field_at_offset::<u16>(width - 1).is_none());
    }

    #[test]
    fn typed_reference_access_requires_matching_slot() {
        let integer = storage(Scalar::Int64);
        assert!(
            integer
                .field::<ObjectRef>(TypeDescription::NULL, "slot")
                .is_none()
        );
        assert!(integer.field_at_offset::<ObjectRef>(0).is_none());
        assert!(integer.field_at_offset::<ObjectRef>(usize::MAX).is_none());
        let object = storage(Scalar::ObjectRef);
        assert!(object.field_at_offset::<ObjectRef>(0).is_some());
        assert!(object.field_at_offset::<ObjectRef>(1).is_none());
        assert!(object.field_at_offset::<ManagedPtr>(0).is_none());
        let field = object.field_at_offset::<ObjectRef>(0).unwrap();
        // SAFETY: F1.GcHandleRooted — the standalone storage receives a null reference,
        // which has no owner.
        unsafe { field.write_reference(ObjectRef(None)) };
        // SAFETY: F1.GcHandleRooted — the slot contains the encoded null just written above.
        assert_eq!(unsafe { field.read_reference() }, ObjectRef(None));
        let managed = storage(Scalar::ManagedPtr);
        assert!(managed.field_at_offset::<ObjectRef>(0).is_none());
        assert!(
            managed
                .field::<ObjectRef>(TypeDescription::NULL, "slot")
                .is_none()
        );
        let field = managed.field_at_offset::<ManagedPtr>(0).unwrap();
        let null = ManagedPtr::new(None, TypeDescription::NULL, None, false, None);
        // SAFETY: F1.GcHandleRooted — this null managed pointer has no live origin to retain.
        unsafe { field.write_reference(null.clone()) };
        // SAFETY: F1.GcHandleRooted — the slot contains the null encoding written above.
        assert_eq!(unsafe { field.read_reference() }, null);
    }

    #[test]
    fn primitive_fields_cannot_overlap_reference_slots() {
        for kind in [Scalar::ObjectRef, Scalar::ManagedPtr] {
            let width = kind.size_const();
            let mut storage = storage(kind);
            let layout = Arc::make_mut(&mut storage.layout);
            let start = 2;
            let end = start + width;
            layout.fields.values_mut().next().unwrap().position = start.into();
            layout.fields.insert(
                FieldKey {
                    owner: TypeDescription::NULL,
                    name: "overlapping_scalar".into(),
                },
                FieldLayout {
                    position: (start - 1).into(),
                    layout: Arc::new(LayoutManager::Scalar(Scalar::UInt16)),
                },
            );
            layout.total_size = end + 2;
            *storage.data.write() = FieldBytes::Ordinary(vec![0; layout.total_size]);

            assert!(storage.field_at_offset::<u32>(0).is_none());
            assert!(storage.field_at_offset::<u8>(start).is_none());
            assert!(storage.field_at_offset::<u16>(end - 1).is_none());
            assert!(storage.field_at_offset::<u64>(usize::MAX).is_none());
            assert!(
                storage
                    .field::<u16>(TypeDescription::NULL, "overlapping_scalar")
                    .is_none()
            );

            let before = storage.field_at_offset::<u16>(0).unwrap();
            before.write(42);
            assert_eq!(before.read(), 42);
            let after = storage.field_at_offset::<u16>(end).unwrap();
            after.write(43);
            assert_eq!(after.read(), 43);
        }
    }
}
