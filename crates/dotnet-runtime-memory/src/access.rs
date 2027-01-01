use crate::{heap::HeapManager, validation::*};
use dotnet_types::{
    TypeDescription,
    error::{CompareExchangeError, MemoryAccessError, PointerDeserializationError},
    generics::GenericLookup,
    resolution::ResolutionS,
};
use dotnet_utils::{
    ArenaId, ByteOffset,
    atomic::{
        AccessKind, Atomic, NativeWord, PointerAtomicOp, StandardAtomicAccess, load_bytes,
        load_pointer_word, load_scalar, store_bytes, store_pointer_word, store_scalar,
        validate_atomic_access,
    },
    gc::GCHandle,
    sync::{Exposure, TransferGuard, TransferPermit},
};
use dotnet_value::{
    StackValue,
    layout::{FieldLayoutManager, HasLayout, LayoutManager, LayoutRef, OwnerLayout, Scalar},
    object::{HeapStorage, Object as ObjectInstance, ObjectRef},
    pointer::{ManagedPtr, NoManagedPtrResolver, PointerOrigin, unmanaged_ptr_from_addr},
    storage::FieldStorage,
};
use std::{mem::size_of, ptr, ptr::NonNull, sync::Arc};

#[cfg(all(feature = "bench-instrumentation", feature = "multithreading"))]
use std::time::Instant;

use crate::write_barrier::*;

/// Checks whether a pointer `ptr` into a buffer `[base, base+len)` can safely
/// access `size` bytes.  Returns `Err(BoundsCheck)` when the access would
/// exceed the buffer, wrapping around, or go before `base`.
///
/// `base` being null disables the check (unmanaged pointer path).
fn check_bounds(
    ptr: *const u8,
    base: *const u8,
    len: usize,
    size: usize,
) -> Result<(), MemoryAccessError> {
    if !base.is_null() {
        let base_addr = base.addr();
        let ptr_addr = ptr.addr();

        if ptr_addr < base_addr
            || (ptr_addr - base_addr)
                .checked_add(size)
                .is_none_or(|end| end > len)
        {
            return Err(MemoryAccessError::BoundsCheck {
                offset: ptr_addr.wrapping_sub(base_addr),
                size,
                len,
            });
        }
    }
    Ok(())
}

/// The destination layout determines the write width. The source is a
/// separate stack value and can have a shorter payload.
fn checked_struct_bytes(bytes: &[u8], size: usize) -> Result<&[u8], MemoryAccessError> {
    bytes.get(..size).ok_or(MemoryAccessError::BoundsCheck {
        offset: 0,
        size,
        len: bytes.len(),
    })
}

/// Loads `size` bytes atomically when `ptr` is aligned for them, else by copying.
///
/// # Safety
///
/// `ptr` must be valid for reads of `size` initialized bytes. If it is not aligned for
/// `size`, no other thread may access those bytes during the call.
unsafe fn load_atomic_with_unaligned_fallback(
    guard: &TransferGuard<'_>,
    ptr: *const u8,
    size: usize,
    ordering: dotnet_utils::sync::Ordering,
) -> u64 {
    if !matches!(size, 1 | 2 | 4 | 8) {
        panic!("Unsupported atomic size: {size}");
    }

    if dotnet_utils::is_ptr_aligned_to_field(ptr, size) {
        // SAFETY: F4.WidthAligned — `size` is 1, 2, 4 or 8 (checked above) and `is_ptr_aligned_to_field` just proved `ptr` aligned for it; this function's `# Safety` contract makes it readable for `size` bytes.
        return unsafe { StandardAtomicAccess::load_atomic_sized(guard, ptr, size, ordering) };
    }

    validate_atomic_access(ptr, false);
    let mut buf = [0u8; 8];
    // SAFETY: F10.RawMemoryAccessValid — `ptr` is readable for `size` ≤ 8 bytes per this function's `# Safety` contract, which also excludes racing access on this unaligned path; `buf` is a distinct 8-byte local.
    unsafe { load_bytes(guard, ptr, &mut buf[..size], AccessKind::Plain) };
    match size {
        1 => buf[0] as u64,
        2 => u16::from_ne_bytes(buf[..2].try_into().expect("buffer prefix is two bytes")) as u64,
        4 => u32::from_ne_bytes(buf[..4].try_into().expect("buffer prefix is four bytes")) as u64,
        8 => u64::from_ne_bytes(buf),
        _ => unreachable!(),
    }
}

/// Stores `size` bytes atomically when `ptr` is aligned for them, else by copying.
///
/// # Safety
///
/// `ptr` must be valid for writes of `size` bytes. If it is not aligned for `size`, no
/// other thread may access those bytes during the call.
unsafe fn store_atomic_with_unaligned_fallback(
    guard: &TransferGuard<'_>,
    ptr: *mut u8,
    size: usize,
    value: u64,
    ordering: dotnet_utils::sync::Ordering,
) {
    if !matches!(size, 1 | 2 | 4 | 8) {
        panic!("Unsupported atomic size: {size}");
    }

    if dotnet_utils::is_ptr_aligned_to_field(ptr, size) {
        // SAFETY: F4.WidthAligned — `size` is 1, 2, 4 or 8 (checked above) and `is_ptr_aligned_to_field` just proved `ptr` aligned for it; this function's `# Safety` contract makes it writable for `size` bytes.
        unsafe { StandardAtomicAccess::store_atomic_sized(guard, ptr, size, value, ordering) };
        return;
    }

    match size {
        1 => {
            // SAFETY: F10.RawMemoryAccessValid — this arm writes 1 byte, `size`, which this function's `# Safety` contract makes writable and race-free.
            unsafe { Atomic::store_field(guard, ptr, &(value as u8).to_ne_bytes(), ordering) };
        }
        2 => {
            // SAFETY: F10.RawMemoryAccessValid — this arm writes 2 bytes, `size`, which this function's `# Safety` contract makes writable and race-free.
            unsafe { Atomic::store_field(guard, ptr, &(value as u16).to_ne_bytes(), ordering) };
        }
        4 => {
            // SAFETY: F10.RawMemoryAccessValid — this arm writes 4 bytes, `size`, which this function's `# Safety` contract makes writable and race-free.
            unsafe { Atomic::store_field(guard, ptr, &(value as u32).to_ne_bytes(), ordering) };
        }
        8 => {
            // SAFETY: F10.RawMemoryAccessValid — this arm writes 8 bytes, `size`, which this function's `# Safety` contract makes writable and race-free.
            unsafe { Atomic::store_field(guard, ptr, &value.to_ne_bytes(), ordering) };
        }
        _ => unreachable!(),
    }
}

fn field_layout_contains_heap_refs(layout: &FieldLayoutManager) -> bool {
    layout.has_ref_fields
        || !layout.gc_desc.bitmap.is_empty()
        || !layout.gc_desc.unaligned_offsets.is_empty()
}

/// Manages unsafe memory access, enforcing bounds checks, GC write barriers, and type integrity.
pub struct RawMemoryAccess<'a, 'gc> {
    _heap: &'a HeapManager<'gc>,
    /// The kind of the guest access this value performs. It selects the ordering of
    /// every scalar the typed and byte transfers move.
    kind: AccessKind,
    /// Grants the transfer guard each byte transfer takes.
    permit: TransferPermit<'a>,
    /// Whether an address has been issued for the storage that the transfers addressed
    /// by pointer touch. A transfer through an owner uses the owner's flag instead,
    /// read under the owner's lock.
    exposure: Exposure,
}

impl<'a, 'gc> RawMemoryAccess<'a, 'gc> {
    /// An accessor for plain (non-`volatile.`) accesses.
    pub fn new(heap: &'a HeapManager<'gc>, permit: TransferPermit<'a>) -> Self {
        Self::with_kind(heap, AccessKind::Plain, permit)
    }

    /// Transfers addressed by pointer take the transfer lock unless
    /// [`Self::with_exposure`] says the storage has no issued address.
    pub fn with_kind(
        heap: &'a HeapManager<'gc>,
        kind: AccessKind,
        permit: TransferPermit<'a>,
    ) -> Self {
        Self {
            _heap: heap,
            kind,
            permit,
            exposure: Exposure::Exposed,
        }
    }

    /// States the exposure of the storage that pointer-addressed transfers touch.
    /// `Unexposed` is correct only while the caller holds the lock that every other
    /// path to that storage takes, or the storage is private to this thread.
    pub fn with_exposure(&self, exposure: Exposure) -> Self {
        Self {
            _heap: self._heap,
            kind: self.kind,
            permit: self.permit,
            exposure,
        }
    }

    /// The guard for one byte transfer. Take it as a temporary in the transfer's own
    /// statement: bounds checks come before it, decoding and barrier recording after.
    #[inline(always)]
    fn guard(&self) -> TransferGuard<'a> {
        self.permit.acquire(self.exposure)
    }

    /// Performs a pointer-valued atomic operation on a GC reference slot.
    ///
    /// # Safety
    /// The slot must contain an initialized object-reference representation;
    /// the caller must retain its GC lifetime and synchronize unaligned access.
    /// With no `owner`, `offset` is the slot's address and must carry its provenance.
    /// A pointer written by `op` must be null or the storage encoding of an object
    /// reference that stays live for `'gc`.
    pub unsafe fn object_atomic(
        &mut self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        op: PointerAtomicOp,
    ) -> Result<*mut u8, MemoryAccessError> {
        if let Some(owner) = owner {
            let (previous, written) = owner.with_data_block_mut(gc, |base, len, exposure| {
                let ptr = base.wrapping_add(offset.as_usize());
                check_bounds(ptr, base, len, size_of::<*mut u8>())?;
                // SAFETY: F10.RawMemoryAccessValid — `check_bounds` proved a pointer-sized slot inside the payload, `with_data_block_mut` holds the owner's write guard, and this function's `# Safety` contract says the slot holds an initialized object reference.
                unsafe { op.execute(&self.permit.acquire(exposure), ptr) }
                    .ok_or(MemoryAccessError::UnalignedAccess(ptr.addr()))
            })??;
            if written {
                Self::backward_barrier_for_heap_write(gc, Some(owner));
                #[cfg(feature = "multithreading")]
                {
                    let value = match op {
                        PointerAtomicOp::Store(value, _)
                        | PointerAtomicOp::Exchange(value, _)
                        | PointerAtomicOp::CompareExchange(_, value, _, _) => value,
                        PointerAtomicOp::Load(_) => unreachable!(),
                    };
                    // SAFETY: F1.GcHandleRooted — `value` is the pointer `op` just wrote into the slot, and this function's `# Safety` contract requires a written pointer to be null or a live object reference of this arena.
                    let object = unsafe { ObjectRef::from_storage_ptr(value) };
                    let _flush_guard = WriteBarrierPanicFlushGuard;
                    WB_LOCAL_BUF.with(|buf| {
                        let mut buffer = buf.borrow_mut();
                        let mut recorder = WriteBarrierRecorder::new(owner.owner_id(), &mut buffer);
                        recorder.record_ref(object);
                    });
                }
            }
            Ok(previous)
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, `offset` is the slot's own address, and this function's `# Safety` contract supplies the slot validity `unmanaged_ptr_from_addr` defers to later accesses; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "object atomic operation on null pointer",
                ));
            }
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above) and names the initialized, synchronized slot this function's `# Safety` contract requires.
            unsafe { op.execute(&self.guard(), ptr) }
                .map(|(previous, _)| previous)
                .ok_or(MemoryAccessError::UnalignedAccess(ptr.addr()))
        }
    }

    /// Performs a pointer-valued atomic operation through a live slot pointer.
    ///
    /// # Safety
    /// `slot` must be valid and synchronized for an initialized object pointer
    /// slot and must not require a heap-owner write barrier.
    pub unsafe fn object_atomic_ptr(
        &mut self,
        slot: NonNull<u8>,
        op: PointerAtomicOp,
    ) -> Result<*mut u8, MemoryAccessError> {
        // SAFETY: F10.RawMemoryAccessValid — `slot` is the valid, synchronized, initialized pointer slot this function's `# Safety` contract requires.
        unsafe { op.execute(&self.guard(), slot.as_ptr()) }
            .map(|(previous, _)| previous)
            .ok_or(MemoryAccessError::UnalignedAccess(slot.as_ptr().addr()))
    }

    /// Writes a value to a memory location (owner + offset), performing necessary checks.
    ///
    /// # Safety
    /// If `owner` is `None`, `offset` must be the address of storage valid and synchronized
    /// for a write of `layout.size()` bytes.
    pub unsafe fn write_unaligned(
        &mut self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        value: StackValue<'gc>,
        layout: &LayoutManager,
    ) -> Result<(), MemoryAccessError> {
        if let Some(owner) = owner {
            // Get layout before acquiring field access to avoid deadlock/borrow re-entry.
            let dest_layout = self.get_layout_from_owner(owner)?;

            // `write_heap_value_with_barrier` writes under `with_data_mut`, which provides
            // exclusive access for the duration of the closure.
            self.write_heap_value_with_barrier(gc, owner, offset, value, layout, dest_layout)
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` an address valid for the write; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: writing to unmanaged null pointer",
                ));
            }
            validate_atomic_access(ptr as *const u8, false);
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above) and writable for `layout`'s size by this function's `# Safety` contract.
            unsafe {
                self.write_value_internal(gc, ptr, None, value, layout)?;
            }
            Ok(())
        }
    }

    /// Reads a value from a memory location.
    ///
    /// # Safety
    /// If `owner` is `None`, `offset` must be the address of storage valid and synchronized
    /// for a read of `layout.size()` initialized bytes.
    pub unsafe fn read_unaligned(
        &self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        layout: &LayoutManager,
        type_desc: Option<TypeDescription>,
    ) -> Result<StackValue<'gc>, MemoryAccessError> {
        if let Some(owner) = owner {
            // Get layout before acquiring field access to avoid deadlock/borrow re-entry.
            let src_layout = self.get_layout_from_owner(owner)?;

            // The read guard keeps the payload stable for the closure; no slice of it is formed.
            owner.with_data_block(|base, len, exposure| {
                let ptr = base.wrapping_add(offset.as_usize());
                validate_atomic_access(ptr, false);

                // 1. Bounds Check
                check_bounds(ptr, base, len, layout.size().as_usize())?;

                // 2. Read Safety Check
                check_read_safety(
                    layout,
                    src_layout.as_ref().map(OwnerLayout::as_layout_ref),
                    offset.as_usize(),
                )?;

                // 3. Perform Read
                // SAFETY: F10.RawMemoryAccessValid — The closure keeps `owner`'s storage stable; the preceding bounds and
                // layout checks prove this derived pointer is valid for the requested read.
                unsafe {
                    self.with_exposure(exposure).read_value_internal(
                        gc,
                        ptr,
                        Some(owner),
                        layout,
                        type_desc,
                    )
                }
            })?
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` an address valid for the read; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: reading from unmanaged null pointer",
                ));
            }
            validate_atomic_access(ptr, false);
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above) and readable and initialized for `layout`'s size by this function's `# Safety` contract.
            unsafe { self.read_value_internal(gc, ptr, None, layout, type_desc) }
        }
    }

    /// Safely writes raw bytes to a memory location.
    ///
    /// # Safety
    ///
    /// If `owner` is `None`, `offset` must be the address of storage valid and synchronized
    /// for a write of `data.len()` bytes that does not overlap `data`.
    /// If `owner` is provided, it must be the object that contains the memory to ensure GC safety.
    pub unsafe fn write_bytes(
        &mut self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        data: &[u8],
    ) -> Result<(), MemoryAccessError> {
        if let Some(owner) = owner {
            // Get layout before acquiring field access to avoid deadlock/borrow re-entry.
            #[cfg(feature = "multithreading")]
            let layout = self.get_layout_from_owner(owner)?;

            // The panic-flush guard preserves unwind safety while allowing
            // normal-path write-barrier batching.
            let _flush_guard = WriteBarrierPanicFlushGuard;
            WB_LOCAL_BUF.with(|buf| {
                let mut b = buf.borrow_mut();
                let mut _recorder = WriteBarrierRecorder::new(owner.owner_id(), &mut b);

                owner.with_data_block_mut(gc, |base, len, exposure| {
                    let ptr = base.wrapping_add(offset.as_usize());
                    validate_atomic_access(ptr as *const u8, false);

                    // Bounds Check
                    check_bounds(ptr, base, len, data.len())?;

                    // Perform Write
                    // SAFETY: F10.RawMemoryAccessValid — `ptr` points into the owner's payload at an offset that was
                    // just bounds-checked, under the owner's write guard. `data` (the caller's source slice) is
                    // a separate allocation, so there is no aliasing.
                    unsafe { store_bytes(&self.permit.acquire(exposure), ptr, data, self.kind) };

                    #[cfg(feature = "multithreading")]
                    {
                        if let Some(layout) = layout {
                            #[cfg(feature = "bench-instrumentation")]
                            let layout_scan_start = Instant::now();
                            // SAFETY: F10.RawMemoryAccessValid — `base` is the start of the owner's payload and `[offset, offset + data.len())` was bounds-checked above; the `with_data_block_mut` guard excludes other owner paths for the scan.
                            unsafe {
                                self.with_exposure(exposure)
                                    .record_owner_refs_in_range_with_recorder(
                                        gc,
                                        base,
                                        Some(data),
                                        layout.as_layout_ref(),
                                        offset.as_usize()..offset.as_usize() + data.len(),
                                        &mut _recorder,
                                    );
                            }
                            #[cfg(feature = "bench-instrumentation")]
                            dotnet_metrics::record_active_layout_scan_timing(
                                "record_refs_in_range_with_recorder",
                                layout_scan_start.elapsed(),
                            );
                        }
                    }
                    Ok(())
                })?
            })
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` an address valid for the byte write; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: writing bytes to unmanaged null pointer",
                ));
            }
            validate_atomic_access(ptr as *const u8, false);
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above) and writable for `data.len()` bytes by this function's `# Safety` contract, which rules out overlap with the shared `data` borrow.
            unsafe { store_bytes(&self.guard(), ptr, data, self.kind) };
            Ok(())
        }
    }

    /// Publishes references in a heap range following a raw block copy.
    ///
    /// # Safety
    /// `base` must be the live payload base of `owner`, `layout` must describe it, and
    /// every reference slot in `range` must hold either null or a valid initialized
    /// reference. No concurrent writer or collection may intervene through publication.
    pub unsafe fn publish_bulk_copy(
        &self,
        gc: GCHandle<'gc>,
        owner: MemoryOwner<'gc>,
        _base: *const u8,
        _layout: LayoutRef<'_>,
        _range: std::ops::Range<usize>,
    ) {
        Self::backward_barrier_for_heap_write(gc, Some(owner));
        #[cfg(feature = "multithreading")]
        {
            let owner_id = owner.owner_id();
            let _flush_guard = WriteBarrierPanicFlushGuard;
            WB_LOCAL_BUF.with(|buffer| {
                let mut buffer = buffer.borrow_mut();
                let mut recorder = WriteBarrierRecorder::new(owner_id, &mut buffer);
                // SAFETY: F10.RawMemoryAccessValid — the caller supplies the live destination
                // base, its layout and complete synchronized reference encodings.
                unsafe {
                    self.record_owner_refs_in_range_with_recorder(
                        gc,
                        _base,
                        None,
                        _layout,
                        _range,
                        &mut recorder,
                    );
                }
            });
        }
    }

    /// Writes raw bytes through a provenance-carrying pointer.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` is valid and writable for `data.len()` bytes,
    /// and that the write is appropriately synchronized. The pointed-to storage must not
    /// require a heap-owner write barrier.
    pub unsafe fn write_bytes_ptr(
        &mut self,
        ptr: NonNull<u8>,
        data: &[u8],
    ) -> Result<(), MemoryAccessError> {
        let ptr = ptr.as_ptr();
        validate_atomic_access(ptr as *const u8, false);
        // SAFETY: F10.RawMemoryAccessValid — The caller guarantees that `ptr` is valid and writable for `data.len()`
        // bytes. `data` is the caller's separate source slice, so the regions do not alias.
        unsafe { store_bytes(&self.guard(), ptr, data, self.kind) };
        Ok(())
    }

    /// Safely reads raw bytes from a memory location.
    ///
    /// # Safety
    ///
    /// If `owner` is `None`, `offset` must be the address of storage valid and synchronized
    /// for a read of `dest.len()` initialized bytes.
    /// If `owner` is provided, it must be the object that contains the memory to ensure GC safety.
    pub unsafe fn read_bytes(
        &self,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        dest: &mut [u8],
    ) -> Result<(), MemoryAccessError> {
        if let Some(owner) = owner {
            owner.with_data_block(|base, len, exposure| {
                let start = offset.as_usize();
                if start.checked_add(dest.len()).is_none_or(|end| end > len) {
                    return Err(MemoryAccessError::BoundsCheck {
                        offset: start,
                        size: dest.len(),
                        len,
                    });
                }
                // SAFETY: F10.RawMemoryAccessValid — the checked range lies in the owner's
                // payload, which the read guard keeps stable. `dest` is a separate
                // exclusive borrow. Only the requested bytes are read.
                unsafe {
                    load_bytes(
                        &self.permit.acquire(exposure),
                        base.wrapping_add(start),
                        dest,
                        self.kind,
                    )
                };
                Ok(())
            })?
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` an address valid for the byte read; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: reading bytes from unmanaged null pointer",
                ));
            }
            validate_atomic_access(ptr, false);
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above) and readable for `dest.len()` bytes by this function's `# Safety` contract; `dest` is an exclusive borrow, so it cannot overlap the source.
            unsafe { load_bytes(&self.guard(), ptr, dest, self.kind) };
            Ok(())
        }
    }

    /// Reads raw bytes through a provenance-carrying pointer.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` is valid and readable for `dest.len()` bytes,
    /// and that the read is appropriately synchronized.
    pub unsafe fn read_bytes_ptr(
        &self,
        ptr: NonNull<u8>,
        dest: &mut [u8],
    ) -> Result<(), MemoryAccessError> {
        let ptr = ptr.as_ptr();
        validate_atomic_access(ptr, false);
        // SAFETY: F10.RawMemoryAccessValid — The caller guarantees that `ptr` is valid and readable for `dest.len()`
        // bytes. `dest` is the caller's separate destination slice, so the regions do not alias.
        unsafe { load_bytes(&self.guard(), ptr, dest, self.kind) };
        Ok(())
    }

    /// Atomically compares and exchanges a value in memory.
    ///
    /// # Safety
    /// With an `owner`, `offset` is relative to its storage and an out-of-range `offset`/`size`
    /// is rejected with a bounds error before any access.
    /// If `owner` is `None`, `offset` must be the non-null address of storage valid and
    /// synchronized for a `size`-byte read and write.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn compare_exchange_atomic(
        &mut self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        expected: u64,
        new: u64,
        size: usize,
        success: dotnet_utils::sync::Ordering,
        failure: dotnet_utils::sync::Ordering,
    ) -> Result<u64, CompareExchangeError> {
        if let Some(owner) = owner {
            let result = owner
                .with_data_block_mut(gc, |base, len, exposure| {
                    // Wrapping arithmetic: `offset` is unchecked here, and `check_bounds`
                    // rejects any result outside `base..base + len` before it is used.
                    let ptr = base.wrapping_add(offset.as_usize());

                    check_bounds(ptr, base, len, size).map_err(CompareExchangeError::Bounds)?;

                    if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
                        return Err(CompareExchangeError::Bounds(
                            MemoryAccessError::UnalignedAccess(ptr.addr()),
                        ));
                    }

                    // SAFETY: F4.WidthAligned — `check_bounds` and `is_ptr_aligned_to_field` above proved `ptr` lies within the payload and is aligned for `size`; `with_data_block_mut` holds the owner's write guard.
                    unsafe {
                        StandardAtomicAccess::compare_exchange_atomic_sized(
                            &self.permit.acquire(exposure),
                            ptr,
                            size,
                            expected,
                            new,
                            success,
                            failure,
                        )
                    }
                    .map_err(CompareExchangeError::Mismatch)
                })
                .map_err(CompareExchangeError::Bounds)?;

            // Successful CAS mutates heap storage in-place. Treat it like any
            // other heap write so incremental GC revisits the parent object.
            if result.is_ok() {
                Self::backward_barrier_for_heap_write(gc, Some(owner));
            }

            result
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` a valid, synchronized address for the `size`-byte operation.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
                return Err(CompareExchangeError::Bounds(
                    MemoryAccessError::UnalignedAccess(ptr.addr()),
                ));
            }
            // SAFETY: F4.WidthAligned — alignment for `size` was checked above, and with no owner this function's `# Safety` contract makes `ptr` valid and synchronized for a `size`-byte read and write.
            unsafe {
                StandardAtomicAccess::compare_exchange_atomic_sized(
                    &self.guard(),
                    ptr,
                    size,
                    expected,
                    new,
                    success,
                    failure,
                )
            }
            .map_err(CompareExchangeError::Mismatch)
        }
    }

    /// Atomically compares and exchanges through a provenance-carrying pointer.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` is valid for a read and write of `size` bytes, remains
    /// live for the operation, and is appropriately synchronized. The pointer must be aligned
    /// for `size`; unaligned pointers return `MemoryAccessError::UnalignedAccess`. The pointed-to
    /// storage must not require a heap-owner write barrier.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn compare_exchange_atomic_ptr(
        &mut self,
        ptr: NonNull<u8>,
        expected: u64,
        new: u64,
        size: usize,
        success: dotnet_utils::sync::Ordering,
        failure: dotnet_utils::sync::Ordering,
    ) -> Result<u64, CompareExchangeError> {
        let ptr = ptr.as_ptr();
        if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
            return Err(CompareExchangeError::Bounds(
                MemoryAccessError::UnalignedAccess(ptr.addr()),
            ));
        }
        // SAFETY: F10.RawMemoryAccessValid — The caller guarantees valid synchronized storage, and the preceding check
        // proves that `ptr` is aligned for `size`.
        unsafe {
            StandardAtomicAccess::compare_exchange_atomic_sized(
                &self.guard(),
                ptr,
                size,
                expected,
                new,
                success,
                failure,
            )
        }
        .map_err(CompareExchangeError::Mismatch)
    }

    /// Atomically exchanges a value in memory.
    ///
    /// # Safety
    /// With an `owner`, `offset` is relative to its storage and an out-of-range `offset`/`size`
    /// is rejected with a bounds error before any access.
    /// If `owner` is `None`, `offset` must be the address of storage valid and synchronized
    /// for a `size`-byte read and write.
    pub unsafe fn exchange_atomic(
        &mut self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError> {
        if let Some(owner) = owner {
            let result = owner.with_data_block_mut(gc, |base, len, exposure| {
                // Wrapping arithmetic: `offset` is unchecked here, and `check_bounds`
                // rejects any result outside `base..base + len` before it is used.
                let ptr = base.wrapping_add(offset.as_usize());

                check_bounds(ptr, base, len, size)?;

                if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
                    return Err(MemoryAccessError::UnalignedAccess(ptr.addr()));
                }

                // SAFETY: F4.WidthAligned — `check_bounds` and `is_ptr_aligned_to_field` above proved `ptr` lies within the payload and is aligned for `size`; `with_data_block_mut` holds the owner's write guard.
                Ok(unsafe {
                    StandardAtomicAccess::exchange_atomic_sized(
                        &self.permit.acquire(exposure),
                        ptr,
                        size,
                        value,
                        ordering,
                    )
                })
            })?;

            if result.is_ok() {
                Self::backward_barrier_for_heap_write(gc, Some(owner));
            }

            result
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` a valid, synchronized address for the `size`-byte operation; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: exchange_atomic to unmanaged null pointer",
                ));
            }
            if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
                return Err(MemoryAccessError::UnalignedAccess(ptr.addr()));
            }
            // SAFETY: F4.WidthAligned — non-null and alignment for `size` were checked above, and with no owner this function's `# Safety` contract makes `ptr` valid and synchronized for a `size`-byte read and write.
            Ok(unsafe {
                StandardAtomicAccess::exchange_atomic_sized(
                    &self.guard(),
                    ptr,
                    size,
                    value,
                    ordering,
                )
            })
        }
    }

    /// Atomically exchanges a value through a provenance-carrying pointer.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` is valid for a read and write of `size` bytes, remains
    /// live for the operation, and is appropriately synchronized. The pointer must be aligned
    /// for `size`; unaligned pointers return `MemoryAccessError::UnalignedAccess`. The pointed-to
    /// storage must not require a heap-owner write barrier.
    pub unsafe fn exchange_atomic_ptr(
        &mut self,
        ptr: NonNull<u8>,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError> {
        let ptr = ptr.as_ptr();
        if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
            return Err(MemoryAccessError::UnalignedAccess(ptr.addr()));
        }
        // SAFETY: F10.RawMemoryAccessValid — The caller guarantees valid synchronized storage, and the preceding check
        // proves that `ptr` is aligned for `size`.
        Ok(unsafe {
            StandardAtomicAccess::exchange_atomic_sized(&self.guard(), ptr, size, value, ordering)
        })
    }

    /// Atomically adds a value to a memory location.
    ///
    /// # Safety
    /// With an `owner`, `offset` is relative to its storage and an out-of-range `offset`/`size`
    /// is rejected with a bounds error before any access.
    /// If `owner` is `None`, `offset` must be the address of storage valid and synchronized
    /// for a `size`-byte read and write.
    pub unsafe fn exchange_add_atomic(
        &mut self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError> {
        if let Some(owner) = owner {
            owner.with_data_block_mut(gc, |base, len, exposure| {
                // Wrapping arithmetic: `offset` is unchecked here, and `check_bounds`
                // rejects any result outside `base..base + len` before it is used.
                let ptr = base.wrapping_add(offset.as_usize());

                check_bounds(ptr, base, len, size)?;

                if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
                    return Err(MemoryAccessError::UnalignedAccess(ptr.addr()));
                }

                Ok(
                    // SAFETY: F4.WidthAligned — `check_bounds` and `is_ptr_aligned_to_field` above proved `ptr` lies within the payload and is aligned for `size`; `with_data_block_mut` holds the owner's write guard.
                    unsafe {
                        StandardAtomicAccess::exchange_add_atomic_sized(
                            &self.permit.acquire(exposure),
                            ptr,
                            size,
                            value,
                            ordering,
                        )
                    },
                )
            })?
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` a valid, synchronized address for the `size`-byte operation; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: exchange_add_atomic to unmanaged null pointer",
                ));
            }
            if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
                return Err(MemoryAccessError::UnalignedAccess(ptr.addr()));
            }
            // SAFETY: F4.WidthAligned — non-null and alignment for `size` were checked above, and with no owner this function's `# Safety` contract makes `ptr` valid and synchronized for a `size`-byte read and write.
            Ok(unsafe {
                StandardAtomicAccess::exchange_add_atomic_sized(
                    &self.guard(),
                    ptr,
                    size,
                    value,
                    ordering,
                )
            })
        }
    }

    /// Atomically adds a value through a provenance-carrying pointer.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` is valid for a read and write of `size` bytes, remains
    /// live for the operation, and is appropriately synchronized. The pointer must be aligned
    /// for `size`; unaligned pointers return `MemoryAccessError::UnalignedAccess`. The pointed-to
    /// storage must not require a heap-owner write barrier.
    pub unsafe fn exchange_add_atomic_ptr(
        &mut self,
        ptr: NonNull<u8>,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError> {
        let ptr = ptr.as_ptr();
        if !dotnet_utils::is_ptr_aligned_to_field(ptr as *const u8, size) {
            return Err(MemoryAccessError::UnalignedAccess(ptr.addr()));
        }
        // SAFETY: F10.RawMemoryAccessValid — The caller guarantees valid synchronized storage, and the preceding check
        // proves that `ptr` is aligned for `size`.
        Ok(unsafe {
            StandardAtomicAccess::exchange_add_atomic_sized(
                &self.guard(),
                ptr,
                size,
                value,
                ordering,
            )
        })
    }

    /// Loads a value atomically when aligned, with synchronized memcpy for misaligned storage.
    ///
    /// # Safety
    /// With an `owner`, `offset` is relative to its storage and an out-of-range `offset`/`size`
    /// is rejected with a bounds error before any access.
    /// If `owner` is `None`, `offset` must be the address of storage valid for a `size`-byte read.
    /// A misaligned unmanaged access must not race with another access to the same bytes.
    pub unsafe fn load_atomic(
        &self,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError> {
        if let Some(owner) = owner {
            owner.with_data_block(|base, len, exposure| {
                // Wrapping arithmetic: `offset` is unchecked here, and `check_bounds`
                // rejects any result outside `base..base + len` before it is used.
                let ptr = base.wrapping_add(offset.as_usize());
                check_bounds(ptr, base, len, size)?;
                // SAFETY: F10.RawMemoryAccessValid — Bounds and the storage guard provide valid synchronized access.
                Ok(unsafe {
                    load_atomic_with_unaligned_fallback(
                        &self.permit.acquire(exposure),
                        ptr,
                        size,
                        ordering,
                    )
                })
            })?
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` a valid, synchronized address for the `size`-byte load; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: load_atomic from unmanaged null pointer",
                ));
            }
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above), and with no owner this function's `# Safety` contract makes it readable for `size` bytes and race-free if unaligned.
            Ok(unsafe { load_atomic_with_unaligned_fallback(&self.guard(), ptr, size, ordering) })
        }
    }

    /// Loads through a provenance-carrying pointer, using the unaligned fallback when needed.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` is valid for a read of `size` bytes, remains live for
    /// the operation, and is appropriately synchronized. As with `load_atomic`, an unaligned
    /// access must not race with another access to the same bytes.
    pub unsafe fn load_atomic_ptr(
        &self,
        ptr: NonNull<u8>,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<u64, MemoryAccessError> {
        let ptr = ptr.as_ptr();
        // SAFETY: F10.RawMemoryAccessValid — The caller guarantees valid synchronized storage; the helper retains the
        // aligned atomic operation and unaligned fallback used by `load_atomic`.
        Ok(unsafe { load_atomic_with_unaligned_fallback(&self.guard(), ptr, size, ordering) })
    }

    /// Stores a value atomically when aligned, with synchronized memcpy for misaligned storage.
    ///
    /// # Safety
    /// With an `owner`, `offset` is relative to its storage and an out-of-range `offset`/`size`
    /// is rejected with a bounds error before any access.
    /// If `owner` is `None`, `offset` must be the address of storage valid for a `size`-byte write.
    /// A misaligned unmanaged access must not race with another access to the same bytes.
    pub unsafe fn store_atomic(
        &mut self,
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        offset: ByteOffset,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<(), MemoryAccessError> {
        if let Some(owner) = owner {
            let result = owner.with_data_block_mut(gc, |base, len, exposure| {
                // Wrapping arithmetic: `offset` is unchecked here, and `check_bounds`
                // rejects any result outside `base..base + len` before it is used.
                let ptr = base.wrapping_add(offset.as_usize());
                check_bounds(ptr, base, len, size)?;
                // SAFETY: F10.RawMemoryAccessValid — Bounds and the storage guard provide valid synchronized access.
                unsafe {
                    store_atomic_with_unaligned_fallback(
                        &self.permit.acquire(exposure),
                        ptr,
                        size,
                        value,
                        ordering,
                    )
                };
                Ok(())
            })?;

            if result.is_ok() {
                Self::backward_barrier_for_heap_write(gc, Some(owner));
            }

            result
        } else {
            // SAFETY: F10.RawMemoryAccessValid — with no owner, this function's `# Safety` contract makes `offset` a valid, synchronized address for the `size`-byte store; null is rejected below.
            let ptr = unsafe { unmanaged_ptr_from_addr(offset.as_usize()) };
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "NullReferenceException: store_atomic to unmanaged null pointer",
                ));
            }
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above), and with no owner this function's `# Safety` contract makes it writable for `size` bytes and race-free if unaligned.
            unsafe {
                store_atomic_with_unaligned_fallback(&self.guard(), ptr, size, value, ordering)
            };
            Ok(())
        }
    }

    /// Stores through a provenance-carrying pointer, using the unaligned fallback when needed.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` is valid for a write of `size` bytes, remains live for
    /// the operation, and is appropriately synchronized. As with `store_atomic`, an unaligned
    /// access must not race with another access to the same bytes. The pointed-to storage must
    /// not require a heap-owner write barrier.
    pub unsafe fn store_atomic_ptr(
        &mut self,
        ptr: NonNull<u8>,
        value: u64,
        size: usize,
        ordering: dotnet_utils::sync::Ordering,
    ) -> Result<(), MemoryAccessError> {
        let ptr = ptr.as_ptr();
        // SAFETY: F10.RawMemoryAccessValid — The caller guarantees valid synchronized storage; the helper retains the
        // aligned atomic operation and unaligned fallback used by `store_atomic`.
        unsafe { store_atomic_with_unaligned_fallback(&self.guard(), ptr, size, value, ordering) };
        Ok(())
    }

    pub fn get_storage_base(&self, owner: ObjectRef<'gc>) -> (*const u8, usize) {
        if let Some(h) = owner.0 {
            let obj = h.borrow();
            match &obj.storage {
                HeapStorage::Obj(_) | HeapStorage::Boxed(_) | HeapStorage::Vec(_) => {
                    // SAFETY: F10.RawMemoryAccessValid — `obj` is a live, borrow-locked `ObjectInner`.
                    // `raw_data_ptr()` returns a pointer to the inner allocation
                    // that is valid for at least the lifetime of `obj` (the guard).
                    let ptr = unsafe { obj.storage.raw_data_ptr() } as *const u8;
                    let size = obj.storage.size_bytes();
                    (ptr, size)
                }
                _ => (ptr::null(), 0),
            }
        } else {
            (ptr::null(), 0)
        }
    }

    pub fn get_layout_from_owner(
        &self,
        owner: MemoryOwner<'gc>,
    ) -> Result<Option<OwnerLayout>, MemoryAccessError> {
        owner.as_heap_storage(|storage| match storage {
            HeapStorage::Obj(o) | HeapStorage::Boxed(o) => {
                Some(OwnerLayout::Field(Arc::clone(o.instance_storage.layout())))
            }
            HeapStorage::Vec(v) => Some(OwnerLayout::Array(v.layout.clone())),
            HeapStorage::Str(_) | HeapStorage::Opaque(_) => None,
        })
    }

    fn write_heap_value_with_barrier(
        &mut self,
        gc: GCHandle<'gc>,
        owner: MemoryOwner<'gc>,
        offset: ByteOffset,
        value: StackValue<'gc>,
        layout: &LayoutManager,
        dest_layout: Option<OwnerLayout>,
    ) -> Result<(), MemoryAccessError> {
        // The panic-flush guard drains WB_LOCAL_BUF only during unwinding;
        // normal-path writes batch until threshold or safepoint flush.
        let _flush_guard = WriteBarrierPanicFlushGuard;
        WB_LOCAL_BUF.with(|buf| {
            let mut b = buf.borrow_mut();
            let mut recorder = WriteBarrierRecorder::new(owner.owner_id(), &mut b);
            owner.with_data_block_mut(gc, |base, len, exposure| {
                let ptr = base.wrapping_add(offset.as_usize());
                validate_atomic_access(ptr as *const u8, false);

                check_bounds(ptr, base, len, layout.size().as_usize())?;
                if let Some(dest) = dest_layout {
                    validate_ref_integrity(dest.as_layout_ref(), offset.as_usize(), layout)?;
                }

                // SAFETY: F10.RawMemoryAccessValid — bounds/integrity are validated above; owner/data originate from
                // a live heap object and with_data_block_mut holds the owner's write guard.
                unsafe {
                    self.with_exposure(exposure)
                        .write_value_internal_with_recorder(
                            gc,
                            ptr,
                            Some(owner),
                            value,
                            layout,
                            &mut recorder,
                        )
                }
            })?
        })
    }

    /// Writes a value to a heap-allocated object, ensuring memory bounds,
    /// layout integrity, and GC write barriers.
    ///
    /// # Safety
    /// The caller must ensure that `offset` lies within the `owner`'s storage.
    pub unsafe fn write_to_heap(
        &mut self,
        gc: GCHandle<'gc>,
        target: HeapWriteTarget<'gc>,
        offset: ByteOffset,
        value: StackValue<'gc>,
        layout: &LayoutManager,
    ) -> Result<(), MemoryAccessError> {
        let owner = target.0;
        let dest_layout = self.get_layout_from_owner(owner)?;

        self.write_heap_value_with_barrier(gc, owner, offset, value, layout, dest_layout)
    }

    /// Writes a value to unmanaged or static memory (e.g. stack, static fields, unmanaged pointers).
    ///
    /// # Safety
    /// The caller must ensure that `ptr` is a valid, writable address and has enough space
    /// for the value layout.
    pub unsafe fn write_to_unmanaged(
        &mut self,
        gc: GCHandle<'gc>,
        ptr: *mut u8,
        value: StackValue<'gc>,
        layout: &LayoutManager,
    ) -> Result<(), MemoryAccessError> {
        if ptr.is_null() {
            return Err(MemoryAccessError::NullPointer(
                "NullReferenceException: writing to unmanaged null pointer",
            ));
        }
        validate_atomic_access(ptr as *const u8, false);
        // SAFETY: F10.RawMemoryAccessValid — `ptr` is non-null (checked above) and writable for `layout`'s size by this function's `# Safety` contract, which is `write_value_internal`'s with no owner.
        unsafe { self.write_value_internal(gc, ptr, None, value, layout) }
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn record_objref_cross_arena_with_recorder(
        &self,
        r: ObjectRef<'gc>,
        _owner_tid: ArenaId,
        recorder: &mut WriteBarrierRecorder<'_, 'gc>,
    ) {
        recorder.record_ref(r);
    }

    /// Records the object reference stored at `ptr` with the cross-arena recorder.
    ///
    /// # Safety
    ///
    /// `ptr` must be readable for `ObjectRef::SIZE` bytes holding an initialized object
    /// reference of `gc`'s arena, with no concurrent writer.
    #[cfg(feature = "multithreading")]
    pub(crate) unsafe fn record_objref_at_ptr_with_recorder(
        &self,
        gc: GCHandle<'gc>,
        ptr: *const u8,
        owner_tid: ArenaId,
        recorder: &mut WriteBarrierRecorder<'_, 'gc>,
    ) {
        let mut buf = [0u8; ObjectRef::SIZE];
        // SAFETY: F10.RawMemoryAccessValid — `ptr` is readable for `ObjectRef::SIZE` bytes per this function's `# Safety` contract; `buf` is a distinct local of that size.
        unsafe { ptr::copy_nonoverlapping(ptr, buf.as_mut_ptr(), ObjectRef::SIZE) };
        // SAFETY: F6.NoEscapeAcrossArena — `buf` now holds one complete branded ObjectRef serialization copied above.
        let r = unsafe { ObjectRef::read_branded(&buf, &gc) };
        self.record_objref_cross_arena_with_recorder(r, owner_tid, recorder);
    }

    #[cfg(feature = "multithreading")]
    pub(crate) fn record_managedptr_cross_arena_with_recorder(
        &self,
        m: &ManagedPtr<'gc>,
        _owner_tid: ArenaId,
        recorder: &mut WriteBarrierRecorder<'_, 'gc>,
    ) {
        recorder.record_managed_ptr(m);
    }

    /// Records the owner of the managed pointer stored at `ptr` with the cross-arena recorder.
    ///
    /// # Safety
    ///
    /// `ptr` must be readable for `ManagedPtr::SIZE` bytes holding an initialized managed
    /// pointer of `gc`'s arena, with no concurrent writer.
    #[cfg(feature = "multithreading")]
    pub(crate) unsafe fn record_managedptr_at_ptr_with_recorder(
        &self,
        gc: GCHandle<'gc>,
        ptr: *const u8,
        owner_tid: ArenaId,
        recorder: &mut WriteBarrierRecorder<'_, 'gc>,
    ) {
        if recorder.arena_id == ArenaId::INVALID {
            return;
        }

        // SAFETY: F10.RawMemoryAccessValid — `ptr` is readable for `ManagedPtr::SIZE` bytes with no concurrent writer per this function's `# Safety` contract, so this shared slice is valid for the call.
        let bytes = unsafe { std::slice::from_raw_parts(ptr, ManagedPtr::SIZE) };
        // SAFETY: F10.RawMemoryAccessValid — `bytes` is the complete live ManagedPtr representation validated above.
        let info = unsafe { ManagedPtr::read_metadata_branded(bytes, &gc) }
            .expect("record_managedptr_at_ptr: failed to read ManagedPtr");
        match &info.origin {
            PointerOrigin::Heap(r) => {
                self.record_objref_cross_arena_with_recorder(*r, owner_tid, recorder)
            }
            PointerOrigin::CrossArenaObjectRef(origin)
                if origin.identity().arena_id != owner_tid =>
            {
                recorder.buffer.push(origin.cross_arena_ref());
                maybe_flush_write_barrier_entries(recorder.buffer);
            }
            _ => {}
        }
    }

    /// Writes `value` with `layout` at `ptr`, recording write barriers for `owner`.
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::write_value_internal_with_recorder`].
    pub(crate) unsafe fn write_value_internal(
        &mut self,
        gc: GCHandle<'gc>,
        ptr: *mut u8,
        owner: Option<MemoryOwner<'gc>>,
        value: StackValue<'gc>,
        layout: &LayoutManager,
    ) -> Result<(), MemoryAccessError> {
        // The panic-flush guard drains WB_LOCAL_BUF only during unwinding;
        // normal-path writes batch until threshold or safepoint flush.
        let _flush_guard = WriteBarrierPanicFlushGuard;
        WB_LOCAL_BUF.with(|buf| {
            let mut b = buf.borrow_mut();
            let mut _recorder = WriteBarrierRecorder::new(
                // INVALID sentinel: unowned write; the recorder skips cross-arena tracking.
                owner.map(|o| o.owner_id()).unwrap_or(ArenaId::INVALID),
                &mut b,
            );
            // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract is `write_value_internal_with_recorder`'s, and `ptr`, `owner` and `layout` are passed through unchanged.
            unsafe {
                self.write_value_internal_with_recorder(
                    gc,
                    ptr,
                    owner,
                    value,
                    layout,
                    &mut _recorder,
                )
            }
        })
    }

    /// Writes `value` with `layout` at `ptr` using an existing write-barrier recorder.
    ///
    /// # Safety
    ///
    /// `ptr` must be null or valid and synchronized for a write of `layout.size()` bytes.
    /// If `owner` is `Some`, `ptr` must lie within that owner's storage.
    pub(crate) unsafe fn write_value_internal_with_recorder(
        &mut self,
        gc: GCHandle<'gc>,
        ptr: *mut u8,
        owner: Option<MemoryOwner<'gc>>,
        value: StackValue<'gc>,
        layout: &LayoutManager,
        _recorder: &mut WriteBarrierRecorder<'_, 'gc>,
    ) -> Result<(), MemoryAccessError> {
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "the layout-dispatched writes share the caller-validated raw storage range"
        )]
        // SAFETY: F10.RawMemoryAccessValid — null is rejected first; otherwise this function's `# Safety` contract makes `ptr` writable for `layout.size()` bytes, and each arm accesses at most that many bytes, unaligned.
        unsafe {
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "RawMemoryAccess::write_value_internal called with null pointer!",
                ));
            }

            Self::backward_barrier_for_heap_ref_write(gc, owner, &value, layout);
            let kind = self.kind;

            match layout {
                LayoutManager::Scalar(s) => match s {
                    // Each arm decodes the operand before it takes the guard: a mismatch
                    // formats the value, which reads the object it refers to.
                    Scalar::Int8 | Scalar::UInt8 => {
                        let value = extract_int(value)? as u8;
                        store_scalar(&self.guard(), ptr, value, kind);
                    }
                    Scalar::Int16 | Scalar::UInt16 => {
                        let value = extract_int(value)? as u16;
                        store_scalar(&self.guard(), ptr, value, kind);
                    }
                    Scalar::Int32 => {
                        let value = extract_int(value)? as u32;
                        store_scalar(&self.guard(), ptr, value, kind);
                    }
                    Scalar::Int64 => {
                        let value = extract_long(value)? as u64;
                        store_scalar(&self.guard(), ptr, value, kind);
                    }
                    Scalar::NativeInt => {
                        let value = extract_native_int(value)? as NativeWord;
                        store_scalar(&self.guard(), ptr, value, kind);
                    }
                    Scalar::Float32 => {
                        let value = (extract_float(value)? as f32).to_bits();
                        store_scalar(&self.guard(), ptr, value, kind);
                    }
                    Scalar::Float64 => {
                        let value = extract_float(value)?.to_bits();
                        store_scalar(&self.guard(), ptr, value, kind);
                    }
                    Scalar::ManagedPtr => {
                        if let StackValue::ManagedPtr(m) = value {
                            if matches!(m.origin(), PointerOrigin::Transient(_)) {
                                return Err(MemoryAccessError::InvalidOrigin);
                            }
                            // Encoding registers static origins under a lock, so it runs
                            // on private bytes and the transfer moves the finished words.
                            let mut encoded = [0u8; ManagedPtr::SIZE];
                            m.write(&mut encoded);
                            store_bytes(&self.guard(), ptr, &encoded, kind);

                            #[cfg(feature = "multithreading")]
                            if let Some(owner) = owner {
                                self.record_managedptr_cross_arena_with_recorder(
                                    &m,
                                    owner.owner_id(),
                                    _recorder,
                                );
                            }
                        } else {
                            return Err(MemoryAccessError::TypeMismatch(
                                "Expected ManagedPtr".into(),
                            ));
                        }
                    }
                    Scalar::ObjectRef => {
                        if let StackValue::ObjectRef(r) = value {
                            // The storage pointer carries the cross-arena tag and the
                            // reference's provenance, so it moves as a pointer. Encoding
                            // it takes an arena lease, so it is done before the guard.
                            let word = r.to_storage_ptr();
                            store_pointer_word(&self.guard(), ptr, word, kind);

                            #[cfg(feature = "multithreading")]
                            if let Some(owner) = owner {
                                self.record_objref_cross_arena_with_recorder(
                                    r,
                                    owner.owner_id(),
                                    _recorder,
                                );
                            }
                        } else {
                            return Err(MemoryAccessError::TypeMismatch(
                                "Expected ObjectRef".into(),
                            ));
                        }
                    }
                },
                LayoutManager::Field(flm) => {
                    if let StackValue::ValueType(src_obj) = value {
                        let size = flm.size().as_usize();
                        src_obj.instance_storage.with_data(|bytes| {
                            let source = checked_struct_bytes(bytes, size)?;
                            store_bytes(&self.guard(), ptr, source, kind);

                            // The barrier records the references in the value that was
                            // written, not whatever the destination holds afterwards.
                            #[cfg(feature = "multithreading")]
                            if owner.is_some() {
                                #[cfg(feature = "bench-instrumentation")]
                                let layout_scan_start = Instant::now();
                                self.record_refs_recursive_with_recorder(
                                    gc,
                                    source.as_ptr(),
                                    layout,
                                    _recorder,
                                );
                                #[cfg(feature = "bench-instrumentation")]
                                dotnet_metrics::record_active_layout_scan_timing(
                                    "record_refs_recursive_with_recorder",
                                    layout_scan_start.elapsed(),
                                );
                            }
                            Ok::<_, MemoryAccessError>(())
                        })?;
                    } else {
                        return Err(MemoryAccessError::TypeMismatch(
                            "Expected ValueType for Struct write".into(),
                        ));
                    }
                }
                LayoutManager::Array(_) => {
                    return Err(MemoryAccessError::TypeMismatch(
                        "Cannot write entire array unaligned".into(),
                    ));
                }
            }
            Ok(())
        }
    }

    fn backward_barrier_for_heap_write(gc: GCHandle<'gc>, owner: Option<MemoryOwner<'gc>>) {
        let Some(MemoryOwner::Local(parent)) = owner else {
            return;
        };
        let Some(parent_gc) = parent.0 else {
            return;
        };

        // A heap pointer can refer to a foreign object. Only its owner arena can
        // requeue it for marking. The recorder handles references between arenas.
        #[cfg(feature = "multithreading")]
        if MemoryOwner::Local(parent).owner_id() != dotnet_utils::sync::get_current_thread_id() {
            return;
        }
        let _ = gc_arena::Gc::write(gc.mutation(), parent_gc);
    }

    fn backward_barrier_for_heap_ref_write(
        gc: GCHandle<'gc>,
        owner: Option<MemoryOwner<'gc>>,
        value: &StackValue<'gc>,
        layout: &LayoutManager,
    ) {
        let should_barrier = match layout {
            LayoutManager::Scalar(Scalar::ObjectRef) => {
                matches!(value, StackValue::ObjectRef(ObjectRef(Some(_))))
            }
            LayoutManager::Scalar(Scalar::ManagedPtr) => matches!(
                value,
                StackValue::ManagedPtr(m) if m.owner().is_some_and(|r| r.0.is_some())
            ),
            LayoutManager::Field(flm) => {
                field_layout_contains_heap_refs(flm) && matches!(value, StackValue::ValueType(_))
            }
            _ => false,
        };

        if should_barrier {
            Self::backward_barrier_for_heap_write(gc, owner);
        }
    }

    #[cfg(feature = "multithreading")]
    /// Recursively records GC references reachable from `layout` rooted at `ptr`.
    ///
    /// # Safety
    ///
    /// The caller must ensure that `ptr` points into live object memory and is valid to read as
    /// initialized `FieldStorage` bytes for `layout` (including all recursively visited subfields).
    /// No concurrent mutation may occur while this scan is in progress; it is only valid during
    /// stop-the-world (STW) execution where writers are excluded.
    unsafe fn record_refs_recursive_with_recorder(
        &self,
        gc: GCHandle<'gc>,
        ptr: *const u8,
        layout: &LayoutManager,
        recorder: &mut WriteBarrierRecorder<'_, 'gc>,
    ) {
        if recorder.arena_id == ArenaId::INVALID {
            return;
        }

        if !layout.is_or_contains_refs() {
            return;
        }
        let owner_tid = recorder.arena_id;
        match layout {
            // SAFETY: F10.RawMemoryAccessValid — `layout` is `ObjectRef`, so this function's `# Safety` contract makes `ptr` an initialized, readable object-reference slot.
            LayoutManager::Scalar(Scalar::ObjectRef) => unsafe {
                self.record_objref_at_ptr_with_recorder(gc, ptr, owner_tid, recorder);
            },
            LayoutManager::Scalar(Scalar::ManagedPtr) => {
                // SAFETY: F10.RawMemoryAccessValid — `ptr` names the caller-validated live scalar slot and this branch uses
                // the matching ManagedPtr layout.
                unsafe { self.record_managedptr_at_ptr_with_recorder(gc, ptr, owner_tid, recorder) }
            }
            LayoutManager::Field(flm) => {
                // Use GcDesc for fast ObjectRef recording
                let ptr_size = ObjectRef::SIZE;
                flm.gc_desc.for_each_word_index(|word_index| {
                    let offset = word_index * ptr_size;
                    // SAFETY: F10.RawMemoryAccessValid — `offset` is a word-aligned byte offset from the layout's GC bitmap,
                    // so it lies within this live field-storage allocation.
                    let child = unsafe { ptr.add(offset) };
                    // SAFETY: F10.RawMemoryAccessValid — `child` is the validated ObjectRef slot derived above.
                    unsafe {
                        self.record_objref_at_ptr_with_recorder(gc, child, owner_tid, recorder)
                    };
                });
                for offset in &flm.gc_desc.unaligned_offsets {
                    // SAFETY: F10.RawMemoryAccessValid — Layout construction validates every unaligned offset as lying
                    // within this live field-storage allocation.
                    let child = unsafe { ptr.add(*offset) };
                    // SAFETY: F10.RawMemoryAccessValid — `child` is the validated ObjectRef slot derived above.
                    unsafe {
                        self.record_objref_at_ptr_with_recorder(gc, child, owner_tid, recorder)
                    };
                }
                // Use visit_managed_ptrs for recursive ManagedPtr recording
                if flm.has_ref_fields {
                    flm.visit_managed_ptrs(ByteOffset::new(0), &mut |offset| {
                        // SAFETY: F10.RawMemoryAccessValid — The layout visitor yields offsets within this live field range.
                        let child = unsafe { ptr.add(offset.as_usize()) };
                        // SAFETY: F10.RawMemoryAccessValid — `child` is the validated ManagedPtr slot derived above.
                        unsafe {
                            self.record_managedptr_at_ptr_with_recorder(
                                gc, child, owner_tid, recorder,
                            )
                        };
                    });
                }
            }
            LayoutManager::Array(arr) if arr.element_layout.is_or_contains_refs() => {
                let elem_size = arr.element_layout.size().as_usize();
                for i in 0..arr.length {
                    // SAFETY: F10.RawMemoryAccessValid — `i < arr.length`, and `arr.length * elem_size` is the live array's
                    // total allocation size, so this element offset is in bounds.
                    let child = unsafe { ptr.add(i * elem_size) };
                    // SAFETY: F10.RawMemoryAccessValid — `child` is the validated element base derived above.
                    unsafe {
                        self.record_refs_recursive_with_recorder(
                            gc,
                            child,
                            &arr.element_layout,
                            recorder,
                        )
                    };
                }
            }
            _ => {}
        }
    }

    /// Record each reference slot touched by a byte write to `range`.
    ///
    /// `written`, when given, holds the bytes that were written to `range`. A slot that
    /// lies wholly inside them is recorded from those bytes. Any other slot is copied
    /// out of the storage under a transfer guard first.
    ///
    /// # Safety
    /// `ptr` must be the base of live storage matching `layout`, stable for the call.
    /// Every affected slot must hold a valid, initialized reference.
    #[cfg(feature = "multithreading")]
    unsafe fn record_owner_refs_in_range_with_recorder(
        &self,
        gc: GCHandle<'gc>,
        ptr: *const u8,
        written: Option<&[u8]>,
        layout: LayoutRef<'_>,
        range: std::ops::Range<usize>,
        recorder: &mut WriteBarrierRecorder<'_, 'gc>,
    ) {
        let owner = recorder.arena_id;
        if owner == ArenaId::INVALID {
            return;
        }
        let written_start = range.start;
        let Ok(()) = layout.try_for_each_reference(range, |offset, kind| {
            let width = kind.size_const();
            let mut captured = [0u8; ManagedPtr::SIZE];
            let from_written = written.and_then(|bytes| {
                let start = offset.checked_sub(written_start)?;
                bytes.get(start..start.checked_add(width)?)
            });
            match from_written {
                Some(bytes) => captured[..width].copy_from_slice(bytes),
                // SAFETY: F10.RawMemoryAccessValid — the layout supplies a complete slot
                // of this kind within the live storage, and the guard orders the copy
                // with other transfers on it.
                None => unsafe {
                    load_bytes(
                        &self.guard(),
                        ptr.wrapping_add(offset),
                        &mut captured[..width],
                        AccessKind::Plain,
                    )
                },
            }
            let slot = captured.as_ptr();
            match kind {
                // SAFETY: F10.RawMemoryAccessValid — the visitor selected an initialized ObjectRef.
                Scalar::ObjectRef => unsafe {
                    self.record_objref_at_ptr_with_recorder(gc, slot, owner, recorder)
                },
                // SAFETY: F10.RawMemoryAccessValid — the visitor selected a complete ManagedPtr.
                Scalar::ManagedPtr => unsafe {
                    self.record_managedptr_at_ptr_with_recorder(gc, slot, owner, recorder)
                },
                _ => unreachable!("only reference slots are visited"),
            }
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// Reads a value of the provided layout from `ptr` without additional bounds checks.
    ///
    /// # Safety
    ///
    /// The caller must guarantee `ptr` is non-null, properly aligned/valid for reads of
    /// `layout.size()` bytes, and points to initialized storage for the given layout.
    pub unsafe fn read_value_internal(
        &self,
        gc: GCHandle<'gc>,
        ptr: *const u8,
        _owner: Option<MemoryOwner<'gc>>,
        layout: &LayoutManager,
        type_desc: Option<TypeDescription>,
    ) -> Result<StackValue<'gc>, MemoryAccessError> {
        #[expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "the layout-dispatched reads share the caller-validated raw storage range"
        )]
        // SAFETY: F10.RawMemoryAccessValid — null is rejected first; otherwise this function's `# Safety` contract makes `ptr` readable and initialized for `layout.size()` bytes, and each arm reads at most that many bytes, unaligned.
        unsafe {
            if ptr.is_null() {
                return Err(MemoryAccessError::NullPointer(
                    "RawMemoryAccess::read_value_internal called with null pointer!",
                ));
            }
            let kind = self.kind;

            Ok(match layout {
                LayoutManager::Scalar(s) => match s {
                    Scalar::Int8 => {
                        StackValue::Int32(load_scalar::<u8>(&self.guard(), ptr, kind) as i8 as i32)
                    }
                    Scalar::UInt8 => {
                        StackValue::Int32(load_scalar::<u8>(&self.guard(), ptr, kind) as i32)
                    }
                    Scalar::Int16 => {
                        StackValue::Int32(load_scalar::<u16>(&self.guard(), ptr, kind) as i16 as i32)
                    }
                    Scalar::UInt16 => {
                        StackValue::Int32(load_scalar::<u16>(&self.guard(), ptr, kind) as i32)
                    }
                    Scalar::Int32 => {
                        StackValue::Int32(load_scalar::<u32>(&self.guard(), ptr, kind) as i32)
                    }
                    Scalar::Int64 => {
                        StackValue::Int64(load_scalar::<u64>(&self.guard(), ptr, kind) as i64)
                    }
                    Scalar::NativeInt => {
                        StackValue::NativeInt(
                            load_scalar::<NativeWord>(&self.guard(), ptr, kind) as isize
                        )
                    }
                    Scalar::Float32 => StackValue::NativeFloat(f32::from_bits(load_scalar::<u32>(
                        &self.guard(),
                        ptr,
                        kind,
                    )) as f64),
                    Scalar::Float64 => StackValue::NativeFloat(f64::from_bits(load_scalar::<u64>(
                        &self.guard(),
                        ptr,
                        kind,
                    ))),
                    Scalar::ObjectRef => {
                        // The slot holds a storage pointer; loading it as a pointer keeps
                        // the reference's provenance. `gc` brands the result.
                        let word = load_pointer_word(&self.guard(), ptr, kind);
                        StackValue::ObjectRef(ObjectRef::from_storage_ptr(word))
                    }
                    Scalar::ManagedPtr => {
                        // Decoding looks static origins up under a lock, so it runs on a
                        // private copy.
                        let mut encoded = [0u8; ManagedPtr::SIZE];
                        load_bytes(&self.guard(), ptr, &mut encoded, kind);
                        let bytes = &encoded[..];
                        // Heap and unmanaged pointers can be resolved here. Stack, static and
                        // frame-home pointers require VM-owned live bases, so retain their
                        // stable origin metadata for the VM to resolve when they are
                        // dereferenced.
                        let info = match ManagedPtr::read_resolved_branded(
                            bytes,
                            &gc,
                            &NoManagedPtrResolver,
                        ) {
                            Ok(info) => Ok(info),
                            Err(
                                PointerDeserializationError::UnresolvedStaticStorage
                                | PointerDeserializationError::UnresolvedFrameHome(_),
                            ) => ManagedPtr::read_metadata_branded(bytes, &gc),
                            Err(error) => Err(error),
                        }
                        .map_err(|e| {
                            MemoryAccessError::TypeMismatch(
                                format!("ManagedPtr read failed: {:?}", e).into(),
                            )
                        })?;

                        let actual_desc = type_desc
                            .unwrap_or(TypeDescription::new(ResolutionS::NULL, std::mem::zeroed()));

                        let m = ManagedPtr::from_info_full(info, actual_desc, false);
                        StackValue::ManagedPtr(m.into())
                    }
                },
                LayoutManager::Field(flm) => {
                    if let Some(desc) = type_desc {
                        let size = flm.size();
                        let mut data = vec![0u8; size.as_usize()];
                        load_bytes(&self.guard(), ptr, &mut data, kind);

                        let storage = FieldStorage::new(Arc::new(flm.clone()), data);
                        let obj = ObjectInstance::new(desc, GenericLookup::default(), storage);

                        StackValue::ValueType(Box::new(obj))
                    } else {
                        return Err(MemoryAccessError::TypeMismatch(
                            "Struct read requires TypeDescription, which is not passed to read_unaligned".into(),
                        ));
                    }
                }
                _ => {
                    return Err(MemoryAccessError::TypeMismatch(
                        "Array read not supported".into(),
                    ));
                }
            })
        }
    }
}

/// A permit on one process-wide lock, for tests that build a `RawMemoryAccess` without a VM.
#[cfg(test)]
pub(crate) fn test_permit() -> TransferPermit<'static> {
    static LOCK: std::sync::LazyLock<dotnet_utils::sync::TransferLock> =
        std::sync::LazyLock::new(dotnet_utils::sync::TransferLock::new);
    LOCK.permit()
}

#[cfg(test)]
mod tests {
    use super::{
        check_bounds, field_layout_contains_heap_refs, load_atomic_with_unaligned_fallback,
        store_atomic_with_unaligned_fallback,
    };
    use dotnet_types::error::{CompareExchangeError, MemoryAccessError};
    use dotnet_utils::ArenaId;
    use dotnet_value::layout::{FieldLayoutManager, GcDesc};

    #[test]
    fn struct_store_checks_the_actual_source_length() {
        let bytes = [1, 2, 3, 4];
        assert_eq!(super::checked_struct_bytes(&bytes, 2).unwrap(), &[1, 2]);
        assert_eq!(super::checked_struct_bytes(&bytes, 4).unwrap(), &bytes);
        assert_eq!(
            super::checked_struct_bytes(&bytes, 8),
            Err(MemoryAccessError::BoundsCheck {
                offset: 0,
                size: 8,
                len: 4
            })
        );
    }

    #[test]
    fn owner_retention_transient_managed_ptr_store_is_rejected() {
        use dotnet_types::{TypeDescription, generics::GenericLookup};
        use dotnet_utils::{ByteOffset, gc::GCHandle, sync::Arc};
        use dotnet_value::{
            StackValue,
            layout::{LayoutManager, Scalar},
            object::Object,
            pointer::ManagedPtr,
            storage::FieldStorage,
        };

        type TestRoot = Rootable![()];
        let arena = Arena::<TestRoot>::new(|_| ());
        let _arena_id = ArenaId::new(4050);
        #[cfg(feature = "multithreading")]
        let arena_handle = Box::into_raw(Box::new(ArenaHandle::new(_arena_id)));

        arena.mutate(|mc, _| {
            let gc = GCHandle::new(
                mc,
                #[cfg(feature = "multithreading")]
                // SAFETY: F1.GcHandleRooted — The boxed arena handle remains live until after mutate returns.
                unsafe {
                    (&*arena_handle).as_inner()
                },
                #[cfg(feature = "memory-validation")]
                _arena_id,
            );
            let layout = Arc::new(FieldLayoutManager {
                fields: Default::default(),
                total_size: 1,
                alignment: 1,
                gc_desc: GcDesc::default(),
                has_ref_fields: false,
            });
            let obj = Object::new(
                TypeDescription::NULL,
                GenericLookup::default(),
                FieldStorage::new(layout, vec![0xA5]),
            );
            let base = obj.with_data(|d| std::ptr::NonNull::new(d.as_ptr().cast_mut()).unwrap());
            let managed = ManagedPtr::new_transient(
                Some(base),
                TypeDescription::NULL,
                obj,
                ByteOffset::new(0),
            );
            let heap = crate::heap::HeapManager::new();
            let mut memory = super::RawMemoryAccess::new(&heap, crate::access::test_permit());
            let mut dest = [0xA5u8; ManagedPtr::SIZE];
            // SAFETY: F10.RawMemoryAccessValid — `dest` is live, exclusively owned writable storage of the layout size.
            let result = unsafe {
                memory.write_to_unmanaged(
                    gc,
                    dest.as_mut_ptr(),
                    StackValue::ManagedPtr(managed.into()),
                    &LayoutManager::Scalar(Scalar::ManagedPtr),
                )
            };
            assert_eq!(result, Err(MemoryAccessError::InvalidOrigin));
            assert_eq!(dest, [0xA5; ManagedPtr::SIZE]);

            // SAFETY: F10.RawMemoryAccessValid — The same exclusive destination remains writable.
            let result = unsafe {
                memory.write_to_unmanaged(
                    gc,
                    dest.as_mut_ptr(),
                    StackValue::ManagedPtr(ManagedPtr::null().into()),
                    &LayoutManager::Scalar(Scalar::ManagedPtr),
                )
            };
            assert_eq!(result, Ok(()));
            assert_eq!(dest, [0; ManagedPtr::SIZE]);
        });
        #[cfg(feature = "multithreading")]
        // SAFETY: F10.RawMemoryAccessValid — The handle was allocated above and mutate has finished using it.
        unsafe {
            drop(Box::from_raw(arena_handle))
        };
    }

    #[test]
    fn owner_atomic_load_rejects_offset_past_allocation() {
        use dotnet_types::{TypeDescription, generics::GenericLookup};
        use dotnet_utils::{ByteOffset, gc::GCHandle, sync::Arc};
        use dotnet_value::object::{HeapStorage, Object, ObjectRef};
        use dotnet_value::storage::FieldStorage;

        type TestRoot = Rootable![()];
        let arena = Arena::<TestRoot>::new(|_| ());
        let _arena_id = dotnet_utils::sync::get_current_thread_id();
        #[cfg(feature = "multithreading")]
        let arena_handle = Box::into_raw(Box::new(ArenaHandle::new(_arena_id)));

        arena.mutate(|mc, _| {
            let gc = GCHandle::new(
                mc,
                #[cfg(feature = "multithreading")]
                // SAFETY: F1.GcHandleRooted — The boxed arena handle remains live until after mutate returns.
                unsafe {
                    (&*arena_handle).as_inner()
                },
                #[cfg(feature = "memory-validation")]
                _arena_id,
            );
            let layout = Arc::new(FieldLayoutManager {
                fields: Default::default(),
                total_size: 8,
                alignment: 8,
                gc_desc: GcDesc::default(),
                has_ref_fields: false,
            });
            let obj = ObjectRef::new(
                gc,
                HeapStorage::Obj(Box::new(Object::new(
                    TypeDescription::NULL,
                    GenericLookup::default(),
                    FieldStorage::new(layout, vec![0; 8]),
                ))),
            );
            let heap = crate::heap::HeapManager::new();
            let memory = super::RawMemoryAccess::new(&heap, crate::access::test_permit());
            for offset in [8usize, 4096, usize::MAX / 2] {
                // SAFETY: F10.RawMemoryAccessValid — with an owner, an out-of-range offset is
                // rejected before any access, which is what this test checks.
                let result = unsafe {
                    memory.load_atomic(
                        Some(crate::MemoryOwner::Local(obj)),
                        ByteOffset::new(offset),
                        4,
                        dotnet_utils::sync::Ordering::SeqCst,
                    )
                };
                assert!(
                    matches!(result, Err(MemoryAccessError::BoundsCheck { .. })),
                    "offset {offset}: {result:?}"
                );
            }
        });
        #[cfg(feature = "multithreading")]
        // SAFETY: F10.RawMemoryAccessValid — The handle was allocated above and mutate has finished using it.
        unsafe {
            drop(Box::from_raw(arena_handle))
        };
    }

    /// Runs `f` with an eight-byte aligned object and then with a `byte[8]`, each with its
    /// allocation pointer as a native caller or an unmanaged alias would hold it.
    fn plan46_object(
        f: impl for<'gc> Fn(
            &mut super::RawMemoryAccess<'_, 'gc>,
            dotnet_utils::gc::GCHandle<'gc>,
            dotnet_value::object::ObjectRef<'gc>,
            *mut u8,
        ),
    ) {
        use dotnet_types::{TypeDescription, generics::GenericLookup};
        use dotnet_utils::{gc::GCHandle, sync::Arc};
        use dotnet_value::object::{HeapStorage, Object, ObjectRef};
        use dotnet_value::storage::FieldStorage;

        type TestRoot = Rootable![()];
        let arena = Arena::<TestRoot>::new(|_| ());
        let _arena_id = dotnet_utils::sync::get_current_thread_id();
        #[cfg(feature = "multithreading")]
        let arena_handle = Box::into_raw(Box::new(ArenaHandle::new(_arena_id)));
        arena.mutate(|mc, _| {
            let gc = GCHandle::new(
                mc,
                #[cfg(feature = "multithreading")]
                // SAFETY: F1.GcHandleRooted — The boxed arena handle remains live until after mutate returns.
                unsafe {
                    (&*arena_handle).as_inner()
                },
                #[cfg(feature = "memory-validation")]
                _arena_id,
            );
            let layout = Arc::new(FieldLayoutManager {
                fields: Default::default(),
                total_size: 8,
                alignment: 8,
                gc_desc: GcDesc::default(),
                has_ref_fields: false,
            });
            let storage = FieldStorage::new_aligned(layout, vec![0; 8]);
            let base = storage.observe_data_base_for_pointer();
            let obj = ObjectRef::new(
                gc,
                HeapStorage::Obj(Box::new(Object::new(
                    TypeDescription::NULL,
                    GenericLookup::default(),
                    storage,
                ))),
            );
            let heap = crate::heap::HeapManager::new();
            let mut memory = super::RawMemoryAccess::new(&heap, crate::access::test_permit());
            f(&mut memory, gc, obj, base);
            // The same for the elements of a `byte[8]`, with the address a span holds.
            let vector = dotnet_value::object::Vector::new(
                dotnet_types::generics::ConcreteType::new(
                    dotnet_types::resolution::ResolutionS::NULL,
                    dotnetdll::prelude::BaseType::UInt8,
                ),
                dotnet_value::layout::ArrayLayoutManager {
                    element_layout: Arc::new(dotnet_value::layout::LayoutManager::Scalar(
                        dotnet_value::layout::Scalar::UInt8,
                    )),
                    length: 8,
                },
                vec![0; 8],
            );
            // SAFETY: F10.RawMemoryAccessValid — the address is only observed here; each test states the access it performs.
            let base = unsafe { vector.raw_data_ptr() };
            let array = ObjectRef::new(gc, HeapStorage::Vec(Box::new(vector)));
            f(&mut memory, gc, array, base);
        });
        #[cfg(feature = "multithreading")]
        // SAFETY: F10.RawAllocationOwnership — `arena_handle` came from `Box::into_raw` above and nothing uses it after `mutate` returned.
        unsafe {
            drop(Box::from_raw(arena_handle))
        };
    }

    // Regressions for plan 46: an owner access borrows only the bytes it reads, so a
    // writer that holds the allocation pointer can use the rest of the payload, or the
    // same word atomically, at the same time. Run under Miri with Tree Borrows.
    #[test]
    fn plan46_read_bytes_during_adjacent_native_write() {
        use std::sync::atomic::{AtomicPtr, Ordering};
        plan46_object(|memory, _gc, obj, base| {
            let slot = AtomicPtr::new(base.wrapping_add(4));
            std::thread::scope(|scope| {
                // SAFETY: F10.RawMemoryAccessValid — byte 4 is inside the live eight-byte payload, and the reader below touches bytes 0 through 3 only.
                scope.spawn(|| unsafe { slot.load(Ordering::Relaxed).write(7) });
                let mut dest = [0u8; 4];
                // SAFETY: F10.RawMemoryAccessValid — the owner is passed, so the range is checked against its payload.
                unsafe {
                    memory
                        .read_bytes(
                            Some(crate::MemoryOwner::Local(obj)),
                            dotnet_utils::ByteOffset::new(0),
                            &mut dest,
                        )
                        .unwrap()
                };
                assert_eq!(dest, [0; 4]);
            });
        });
    }

    #[test]
    fn plan46_write_bytes_during_adjacent_native_write() {
        use std::sync::atomic::{AtomicPtr, Ordering};
        plan46_object(|memory, gc, obj, base| {
            let slot = AtomicPtr::new(base.wrapping_add(4));
            std::thread::scope(|scope| {
                // SAFETY: F10.RawMemoryAccessValid — byte 4 is inside the live eight-byte payload, and the writer below touches bytes 0 through 3 only.
                scope.spawn(|| unsafe { slot.load(Ordering::Relaxed).write(7) });
                // SAFETY: F10.RawMemoryAccessValid — the owner is passed, so the range is checked against its payload.
                unsafe {
                    memory
                        .write_bytes(
                            gc,
                            Some(crate::MemoryOwner::Local(obj)),
                            dotnet_utils::ByteOffset::new(0),
                            &[1, 2, 3, 4],
                        )
                        .unwrap()
                };
            });
            let mut all = [0u8; 8];
            // SAFETY: F10.RawMemoryAccessValid — the owner is passed and both writers have finished.
            unsafe {
                memory
                    .read_bytes(
                        Some(crate::MemoryOwner::Local(obj)),
                        dotnet_utils::ByteOffset::new(0),
                        &mut all,
                    )
                    .unwrap()
            };
            assert_eq!(all, [1, 2, 3, 4, 7, 0, 0, 0]);
        });
    }

    // Without `multithreading` the atomic operations are plain accesses.
    #[cfg(feature = "multithreading")]
    #[test]
    fn plan46_owner_atomic_load_during_atomic_store() {
        use std::sync::atomic::{AtomicPtr, Ordering};
        plan46_object(|memory, _gc, obj, base| {
            // A `byte[]` buffer has no word alignment, and an unaligned atomic is rejected.
            if !base.cast::<u32>().is_aligned() {
                return;
            }
            let slot = AtomicPtr::new(base);
            std::thread::scope(|scope| {
                // SAFETY: F4.WidthAligned — the payload is eight bytes, aligned to eight, and live for the scope; the other thread accesses the same word atomically at the same width.
                scope.spawn(|| unsafe {
                    store_atomic_with_unaligned_fallback(
                        &dotnet_utils::sync::TransferGuard::private(),
                        slot.load(Ordering::Relaxed),
                        4,
                        7,
                        dotnet_utils::sync::Ordering::Release,
                    )
                });
                // SAFETY: F10.RawMemoryAccessValid — the owner is passed, so the range is checked against its payload.
                let v = unsafe {
                    memory
                        .load_atomic(
                            Some(crate::MemoryOwner::Local(obj)),
                            dotnet_utils::ByteOffset::new(0),
                            4,
                            dotnet_utils::sync::Ordering::Acquire,
                        )
                        .unwrap()
                };
                assert!(v == 0 || v == 7);
            });
        });
    }

    // Without `multithreading` the atomic operations are plain accesses.
    #[cfg(feature = "multithreading")]
    #[test]
    fn plan46_ptr_atomic_load_during_atomic_store() {
        use std::sync::atomic::{AtomicPtr, Ordering};
        plan46_object(|memory, _gc, _obj, base| {
            // A `byte[]` buffer has no word alignment, and an unaligned atomic is rejected.
            if !base.cast::<u32>().is_aligned() {
                return;
            }
            let slot = AtomicPtr::new(base);
            std::thread::scope(|scope| {
                // SAFETY: F4.WidthAligned — the payload is eight bytes, aligned to eight, and live for the scope; the other thread accesses the same word atomically at the same width.
                scope.spawn(|| unsafe {
                    store_atomic_with_unaligned_fallback(
                        &dotnet_utils::sync::TransferGuard::private(),
                        slot.load(Ordering::Relaxed),
                        4,
                        7,
                        dotnet_utils::sync::Ordering::Release,
                    )
                });
                // SAFETY: F4.WidthAligned — `base` addresses the live, aligned payload, and the writer stores atomically at the same width.
                let v = unsafe {
                    memory
                        .load_atomic_ptr(
                            std::ptr::NonNull::new(base).unwrap(),
                            4,
                            dotnet_utils::sync::Ordering::Acquire,
                        )
                        .unwrap()
                };
                assert!(v == 0 || v == 7);
            });
        });
    }

    // A reference exchange on exposed storage, against a reader that holds the slot's
    // address and the transfer lock. The failed exchanges leave the slot as it was and
    // return what it holds; the successful one returns the old reference.
    #[cfg(feature = "multithreading")]
    #[test]
    fn plan46_reference_exchange_during_addressed_load() {
        use dotnet_utils::{atomic::PointerAtomicOp, sync::Exposure};
        use std::sync::atomic::{AtomicPtr, Ordering};
        const SEQ_CST: dotnet_utils::sync::Ordering = dotnet_utils::sync::Ordering::SeqCst;
        plan46_object(|memory, gc, obj, base| {
            // A `byte[]` buffer has no word alignment, and an unaligned exchange is rejected.
            if !base.cast::<*mut u8>().is_aligned() {
                return;
            }
            obj.expose(gc);
            let owner = Some(crate::MemoryOwner::Local(obj));
            let reference = obj.to_storage_ptr();
            let null = std::ptr::null_mut::<u8>();
            let mut exchange = |expected, new| {
                let op = PointerAtomicOp::CompareExchange(expected, new, SEQ_CST, SEQ_CST);
                // SAFETY: F10.RawMemoryAccessValid — the owner is passed, so the slot is checked against its payload; the payload starts as a null reference and `new` is null or this live object.
                unsafe { memory.object_atomic(gc, owner, dotnet_utils::ByteOffset::ZERO, op) }
                    .unwrap()
            };
            let slot = AtomicPtr::new(base);
            let written = reference.addr();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let guard = crate::access::test_permit().acquire(Exposure::Exposed);
                    // SAFETY: F4.WidthAligned — the payload is one aligned pointer slot, live for the scope, and the guard holds the lock the exchanges take for exposed storage.
                    let (seen, _) = unsafe {
                        PointerAtomicOp::Load(SEQ_CST).execute(&guard, slot.load(Ordering::Relaxed))
                    }
                    .unwrap();
                    assert!(seen.is_null() || seen.addr() == written);
                });
                assert_eq!(exchange(reference, reference), null);
                assert_eq!(exchange(null, null), null);
                assert_eq!(exchange(null, reference), null);
                assert_eq!(exchange(null, null), reference);
                assert_eq!(exchange(reference, null), reference);
                assert_eq!(exchange(reference, reference), null);
            });
        });
    }

    /// `check_bounds` is the gate used by `compare_exchange_atomic` to detect
    /// out-of-bounds accesses.  These tests confirm it produces the correct
    /// `MemoryAccessError::BoundsCheck` payload that gets wrapped into
    /// `CompareExchangeError::Bounds` at the call site.
    #[test]
    fn check_bounds_in_range_ok() {
        let buf = [0u8; 8];
        let base = buf.as_ptr();
        // offset=0, size=4 inside an 8-byte buffer — must succeed
        assert!(check_bounds(base, base, 8, 4).is_ok());
    }

    #[test]
    fn bytes_ptr_access_preserves_live_pointer_provenance() {
        let heap = crate::heap::HeapManager::new();
        let mut memory = super::RawMemoryAccess::new(&heap, crate::access::test_permit());
        let mut backing = [0u8; 4];
        let ptr = std::ptr::NonNull::new(backing.as_mut_ptr().wrapping_add(1))
            .expect("array-derived pointer is non-null");

        // SAFETY: F10.RawMemoryAccessValid — `ptr` points to the final three writable bytes of `backing`,
        // which are exclusively held by this test.
        unsafe {
            memory
                .write_bytes_ptr(ptr, &[0xA1, 0xB2, 0xC3])
                .expect("live pointer write succeeds");
        }
        assert_eq!(backing, [0, 0xA1, 0xB2, 0xC3]);

        let mut dest = [0u8; 3];
        // SAFETY: F10.RawMemoryAccessValid — `ptr` points to three initialized readable bytes of `backing`,
        // and `dest` is a separate writable array.
        unsafe {
            memory
                .read_bytes_ptr(ptr, &mut dest)
                .expect("live pointer read succeeds");
        }
        assert_eq!(dest, [0xA1, 0xB2, 0xC3]);
    }

    #[test]
    fn atomic_ptr_access_preserves_live_pointer_provenance_and_contracts() {
        let heap = crate::heap::HeapManager::new();
        let mut memory = super::RawMemoryAccess::new(&heap, crate::access::test_permit());
        let mut backing = [0u64; 2];
        let ptr = std::ptr::NonNull::new(backing.as_mut_ptr().cast::<u8>())
            .expect("array-derived pointer is non-null");

        // SAFETY: F4.WidthAligned — `ptr` is derived from the live, eight-byte-aligned first element of `backing`.
        // This test exclusively owns the backing storage and synchronizes every access with SeqCst.
        unsafe {
            memory
                .store_atomic_ptr(ptr, 5, 8, dotnet_utils::sync::Ordering::SeqCst)
                .expect("aligned pointer store succeeds");
        }
        // SAFETY: F10.RawMemoryAccessValid — `ptr` points to initialized, live backing storage exclusively accessed by this test.
        let loaded = unsafe {
            memory
                .load_atomic_ptr(ptr, 8, dotnet_utils::sync::Ordering::SeqCst)
                .expect("aligned pointer load succeeds")
        };
        assert_eq!(loaded, 5);
        // SAFETY: F4.WidthAligned — `ptr` is a live, aligned, exclusively accessed eight-byte storage location.
        let previous = unsafe {
            memory
                .compare_exchange_atomic_ptr(
                    ptr,
                    5,
                    9,
                    8,
                    dotnet_utils::sync::Ordering::SeqCst,
                    dotnet_utils::sync::Ordering::SeqCst,
                )
                .expect("aligned pointer compare-exchange succeeds")
        };
        assert_eq!(previous, 5);
        // SAFETY: F4.WidthAligned — `ptr` is a live, aligned, exclusively accessed eight-byte storage location.
        let previous = unsafe {
            memory
                .exchange_atomic_ptr(ptr, 12, 8, dotnet_utils::sync::Ordering::SeqCst)
                .expect("aligned pointer exchange succeeds")
        };
        assert_eq!(previous, 9);
        // SAFETY: F4.WidthAligned — `ptr` is a live, aligned, exclusively accessed eight-byte storage location.
        let previous = unsafe {
            memory
                .exchange_add_atomic_ptr(ptr, 7, 8, dotnet_utils::sync::Ordering::SeqCst)
                .expect("aligned pointer exchange-add succeeds")
        };
        assert_eq!(previous, 12);
        // SAFETY: F10.RawMemoryAccessValid — `ptr` points to initialized, live backing storage exclusively accessed by this test.
        let loaded = unsafe {
            memory
                .load_atomic_ptr(ptr, 8, dotnet_utils::sync::Ordering::SeqCst)
                .expect("aligned pointer load succeeds")
        };
        assert_eq!(loaded, 19);

        // SAFETY: F10.RawMemoryAccessValid — Adding one stays within the live backing allocation and deliberately produces
        // a pointer unaligned for four-byte atomic operations.
        let unaligned = std::ptr::NonNull::new(unsafe { ptr.as_ptr().add(1) })
            .expect("derived pointer is non-null");
        // SAFETY: F10.RawMemoryAccessValid — `unaligned` has four writable bytes in `backing`, which only this test accesses, so the unaligned fallback needs no lock.
        unsafe {
            memory
                .store_atomic_ptr(
                    unaligned,
                    0xDEAD_BEEF,
                    4,
                    dotnet_utils::sync::Ordering::SeqCst,
                )
                .expect("unaligned pointer store uses fallback");
        }
        // SAFETY: F10.RawMemoryAccessValid — `unaligned` has four initialized bytes in `backing`, which only this test accesses, so the unaligned fallback needs no lock.
        let loaded = unsafe {
            memory
                .load_atomic_ptr(unaligned, 4, dotnet_utils::sync::Ordering::SeqCst)
                .expect("unaligned pointer load uses fallback")
        };
        assert_eq!(loaded, 0xDEAD_BEEF);
        // SAFETY: F10.RawMemoryAccessValid — `unaligned` is valid for a four-byte read and write in `backing`; the method returns `UnalignedAccess` before accessing it.
        let compare_exchange = unsafe {
            memory.compare_exchange_atomic_ptr(
                unaligned,
                0,
                1,
                4,
                dotnet_utils::sync::Ordering::SeqCst,
                dotnet_utils::sync::Ordering::SeqCst,
            )
        };
        assert!(matches!(
            compare_exchange,
            Err(CompareExchangeError::Bounds(
                MemoryAccessError::UnalignedAccess(_)
            ))
        ));
        // SAFETY: F10.RawMemoryAccessValid — `unaligned` is valid for a four-byte read and write in `backing`; the method returns `UnalignedAccess` before accessing it.
        let exchange = unsafe {
            memory.exchange_atomic_ptr(unaligned, 1, 4, dotnet_utils::sync::Ordering::SeqCst)
        };
        assert!(matches!(
            exchange,
            Err(MemoryAccessError::UnalignedAccess(_))
        ));
        // SAFETY: F10.RawMemoryAccessValid — `unaligned` is valid for a four-byte read and write in `backing`; the method returns `UnalignedAccess` before accessing it.
        let exchange_add = unsafe {
            memory.exchange_add_atomic_ptr(unaligned, 1, 4, dotnet_utils::sync::Ordering::SeqCst)
        };
        assert!(matches!(
            exchange_add,
            Err(MemoryAccessError::UnalignedAccess(_))
        ));
    }

    #[test]
    fn check_bounds_null_base_skips_check() {
        // Null base means unmanaged pointer — check is skipped entirely.
        assert!(check_bounds(std::ptr::null(), std::ptr::null(), 0, 8).is_ok());
    }

    #[test]
    fn check_bounds_out_of_range_err() {
        let buf = [0u8; 4];
        let base = buf.as_ptr();
        // offset=0, size=8 overflows a 4-byte buffer — must fail
        assert_eq!(
            check_bounds(base, base, 4, 8),
            Err(MemoryAccessError::BoundsCheck {
                offset: 0,
                size: 8,
                len: 4,
            })
        );
    }

    #[test]
    fn check_bounds_offset_overflow_err() {
        let buf = [0u8; 8];
        let base = buf.as_ptr();
        // ptr points 6 bytes in; reading 4 bytes would end at offset 10 > 8 — must fail
        // SAFETY: F10.RawMemoryAccessValid — `base.add(6)` stays within the 8-byte allocation.
        let ptr = unsafe { base.add(6) };
        assert_eq!(
            check_bounds(ptr, base, 8, 4),
            Err(MemoryAccessError::BoundsCheck {
                offset: 6,
                size: 4,
                len: 8,
            })
        );
    }

    #[test]
    fn atomic_value_access_uses_unaligned_fallback() {
        let mut backing = [0u64; 2];
        // SAFETY: F10.RawMemoryAccessValid — Offset one remains within the live, eight-byte-aligned backing allocation.
        let ptr = unsafe { backing.as_mut_ptr().cast::<u8>().add(1) };

        // SAFETY: F10.RawMemoryAccessValid — `ptr` has four live bytes and this test provides exclusive access.
        unsafe {
            store_atomic_with_unaligned_fallback(
                &dotnet_utils::sync::TransferGuard::private(),
                ptr,
                4,
                0xDEAD_BEEF,
                dotnet_utils::sync::Ordering::SeqCst,
            );
        }
        // SAFETY: F10.RawMemoryAccessValid — `ptr` has four initialized live bytes and this test provides exclusive access.
        let loaded = unsafe {
            load_atomic_with_unaligned_fallback(
                &dotnet_utils::sync::TransferGuard::private(),
                ptr,
                4,
                dotnet_utils::sync::Ordering::SeqCst,
            )
        };
        assert_eq!(loaded, 0xDEAD_BEEF);
    }

    #[test]
    fn field_layout_with_object_ref_gc_desc_requires_heap_ref_barrier() {
        let mut gc_desc = GcDesc::default();
        gc_desc.set_offset(0);
        let layout = FieldLayoutManager {
            fields: Default::default(),
            total_size: 8,
            alignment: 8,
            gc_desc,
            has_ref_fields: false,
        };

        assert!(field_layout_contains_heap_refs(&layout));
    }

    #[test]
    fn field_layout_without_gc_desc_or_managed_ptrs_needs_no_heap_ref_barrier() {
        let layout = FieldLayoutManager {
            fields: Default::default(),
            total_size: 4,
            alignment: 4,
            gc_desc: GcDesc::default(),
            has_ref_fields: false,
        };

        assert!(!field_layout_contains_heap_refs(&layout));
    }

    #[test]
    fn compare_exchange_reports_mismatch_and_owner_bounds_errors() {
        use dotnet_utils::{ByteOffset, gc::GCHandle};
        use dotnet_value::{CLRString, HeapStorage, object::ObjectRef};
        use gc_arena::{Arena, Rootable};

        type TestRoot = Rootable![()];
        let arena = Arena::<TestRoot>::new(|_| ());
        #[cfg(any(feature = "multithreading", feature = "memory-validation"))]
        let arena_id = dotnet_utils::sync::get_current_thread_id();
        #[cfg(feature = "multithreading")]
        let arena_handle = dotnet_utils::gc::ArenaHandle::new(arena_id);
        #[cfg(feature = "multithreading")]
        let arena_handle_inner = {
            // SAFETY: F1.GcHandleRooted — the owner stays alive through `arena.mutate`, and the
            // extended reference is only used to construct the `GCHandle` passed into its closure.
            unsafe {
                std::mem::transmute::<
                    &dotnet_utils::gc::ArenaHandleInner,
                    &'static dotnet_utils::gc::ArenaHandleInner,
                >(arena_handle.as_inner())
            }
        };

        arena.mutate(|mc, _| {
            let gc = GCHandle::new(
                mc,
                #[cfg(feature = "multithreading")]
                arena_handle_inner,
                #[cfg(feature = "memory-validation")]
                arena_id,
            );
            let owner = crate::MemoryOwner::Local(ObjectRef::new(
                gc,
                HeapStorage::Str(CLRString::from("AB")),
            ));
            let before = owner.with_data(|bytes| bytes.to_vec()).unwrap();
            let current = u64::from(before[0]);
            let heap = crate::heap::HeapManager::new();
            let mut memory = super::RawMemoryAccess::new(&heap, crate::access::test_permit());

            // SAFETY: F10.RawMemoryAccessValid — the owner retains the live string storage, and a one-byte atomic access is valid at offset zero.
            let mismatch = unsafe {
                memory.compare_exchange_atomic(
                    gc,
                    Some(owner),
                    ByteOffset::ZERO,
                    current.wrapping_add(1),
                    0xFF,
                    1,
                    dotnet_utils::sync::Ordering::SeqCst,
                    dotnet_utils::sync::Ordering::SeqCst,
                )
            };
            assert_eq!(mismatch, Err(CompareExchangeError::Mismatch(current)));
            assert_eq!(owner.with_data(|bytes| bytes.to_vec()).unwrap(), before);

            let offset = before.len();
            // SAFETY: F10.RawMemoryAccessValid — an owner-backed access at offset `len` is rejected by the production bounds check before any pointer is used.
            let out_of_bounds = unsafe {
                memory.compare_exchange_atomic(
                    gc,
                    Some(owner),
                    ByteOffset::new(offset),
                    0,
                    0xFF,
                    1,
                    dotnet_utils::sync::Ordering::SeqCst,
                    dotnet_utils::sync::Ordering::SeqCst,
                )
            };
            assert_eq!(
                out_of_bounds,
                Err(CompareExchangeError::Bounds(
                    MemoryAccessError::BoundsCheck {
                        offset,
                        size: 1,
                        len: before.len(),
                    }
                ))
            );
            assert_eq!(owner.with_data(|bytes| bytes.to_vec()).unwrap(), before);
        });
    }

    /// An entry for an unregistered arena identity; flushing it is validated away, never
    /// dereferenced. The pointer is a real object allocation (from a leaked, never-collected
    /// arena) so `OpaqueObjectPtr::from_raw`'s contract holds truthfully.
    #[cfg(feature = "multithreading")]
    fn dummy_wb_entry() -> crate::write_barrier::WbEntry {
        use dotnet_utils::gc::ThreadSafeLock;
        use dotnet_value::{
            CLRString,
            object::{HeapStorage, ObjectInner},
        };
        use gc_arena::{Arena, Gc};

        let arena = Box::leak(Box::new(Arena::<gc_arena::Rootable![()]>::new(|_| ())));
        let ptr = arena.mutate(|gc, _| {
            let object = Gc::new(
                gc,
                ThreadSafeLock::new(ObjectInner::new(
                    HeapStorage::Str(CLRString::from("wb-dummy")),
                    ArenaId::new(0),
                )),
            );
            // SAFETY: F11.ObjectPointerThreadSafe — direct `Gc::as_ptr` of the concrete
            // object type; the leaked arena keeps it live and nothing dereferences it.
            unsafe { dotnet_utils::gc::OpaqueObjectPtr::from_raw(Gc::as_ptr(object).cast()) }
        });
        let identity = dotnet_utils::gc::ArenaIdentity {
            arena_id: ArenaId::new(0),
            generation: 0,
        };
        // SAFETY: F1.ArenaGenerationMatch — the identity names no live registration, so flushing validates it away.
        unsafe { dotnet_utils::gc::CrossArenaRef::new(identity, ptr) }
    }

    /// Verify that `WriteBarrierPanicFlushGuard::drop` drains `WB_LOCAL_BUF` even
    /// when the surrounding code panics mid-write.
    ///
    /// We manually seed the TLS buffer, then force a panic inside
    /// `catch_unwind` while the guard is live.  After unwinding the buffer
    /// must be empty — confirming that `Drop` ran and drained it.
    #[cfg(feature = "multithreading")]
    #[test]
    fn write_barrier_panic_flush_guard_drains_on_panic() {
        use std::panic::{self, AssertUnwindSafe};

        // Seed the TLS buffer with a dummy entry so there is something to drain.
        WB_LOCAL_BUF.with(|buf| {
            buf.borrow_mut().push(dummy_wb_entry());
        });

        // Introduce a guard, then panic.  The guard's Drop must drain the buffer
        // even though control never reaches the end of the closure normally.
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            let _flush_guard = WriteBarrierPanicFlushGuard;
            panic!("intentional test panic to verify flush-guard drop");
        }));

        assert!(result.is_err(), "expected the panic to be caught");

        // Buffer must be empty: Drop fired and drained it.
        WB_LOCAL_BUF.with(|buf| {
            assert!(
                buf.borrow().is_empty(),
                "WB_LOCAL_BUF should be empty after WriteBarrierPanicFlushGuard dropped on unwind"
            );
        });
    }

    #[cfg(feature = "multithreading")]
    #[test]
    fn write_barrier_panic_flush_guard_does_not_flush_on_normal_drop() {
        WB_LOCAL_BUF.with(|buf| {
            let mut b = buf.borrow_mut();
            b.clear();
            b.push(dummy_wb_entry());
        });

        {
            let _flush_guard = WriteBarrierPanicFlushGuard;
        }

        WB_LOCAL_BUF.with(|buf| {
            assert_eq!(buf.borrow().len(), 1);
            buf.borrow_mut().clear();
        });
    }

    #[cfg(feature = "multithreading")]
    use crate::write_barrier::{WB_LOCAL_BUF, WriteBarrierPanicFlushGuard};
    #[cfg(feature = "multithreading")]
    use dotnet_utils::gc::{
        ArenaHandle, GCHandle, ThreadSafeLock, register_arena, unregister_arena,
    };
    #[cfg(feature = "multithreading")]
    use dotnet_value::{
        CLRString,
        object::{HeapStorage, ObjectInner, ObjectPtr},
    };
    use gc_arena::{Arena, Rootable};

    #[cfg(feature = "multithreading")]
    fn storage_is_string(storage: &HeapStorage<'_>) -> bool {
        matches!(storage, HeapStorage::Str(_))
    }

    #[cfg(feature = "multithreading")]
    fn cross_arena_with_short_lifetime<'short>(
        gc: GCHandle<'short>,
        origin: dotnet_value::pointer::CrossArenaOrigin,
    ) -> bool {
        let owner = super::MemoryOwner::cross_arena(gc, origin);
        owner
            .as_heap_storage(storage_is_string)
            .expect("registered arena")
    }

    #[cfg(feature = "multithreading")]
    use std::sync::{Arc, atomic::AtomicBool};

    #[cfg(feature = "multithreading")]
    #[test]
    fn cross_arena_heap_storage_access_supports_non_static_gc_lifetime() {
        let arena_id = ArenaId::new(4043);
        let lock = Box::new(ThreadSafeLock::new(ObjectInner::new(
            HeapStorage::Str(CLRString::from("cross-arena-lifetime")),
            arena_id,
        )));
        let raw: *const ThreadSafeLock<ObjectInner<'static>> = Box::leak(lock);
        // SAFETY: F10.RawMemoryAccessValid — `raw` comes from `Box::leak`, is non-null, and remains valid
        // for the duration of this test until reconstructed with `Box::from_raw`.
        let ptr = unsafe { ObjectPtr::from_raw(raw) }.expect("non-null leaked lock pointer");

        // Register the arena so that `validate_arena_id` considers the
        // cross-arena reference live.  Under `memory-validation` the accessor
        // now calls `validate_arena_id`, which checks the global registry;
        // without registration it would panic with "Dangling cross-arena
        // reference".
        register_arena(arena_id, Arc::new(AtomicBool::new(false)));
        // SAFETY: F1.ArenaGenerationMatch; F10.RawAllocationOwnership — the box is live for this original registration.
        let origin = unsafe {
            dotnet_value::pointer::CrossArenaOrigin::new(
                ptr,
                &dotnet_utils::gc::try_acquire_lease(arena_id).unwrap(),
            )
        };

        type TestRoot = Rootable![()];
        let arena = Arena::<TestRoot>::new(|_mc| ());
        let arena_handle = Box::into_raw(Box::new(ArenaHandle::new(arena_id)));
        assert!(arena.mutate(|mc, _| {
            // SAFETY: F10.RawMemoryAccessValid — `arena_handle` was created by `Box::into_raw` above and
            // is not freed until after `mutate` returns; this shared borrow is valid.
            let arena_inner = unsafe { (&*arena_handle).as_inner() };
            let gc = GCHandle::new(
                mc,
                arena_inner,
                #[cfg(feature = "memory-validation")]
                arena_id,
            );
            cross_arena_with_short_lifetime(gc, origin)
        }));
        unregister_arena(arena_id);

        // SAFETY: F10.RawMemoryAccessValid — `raw` was obtained from `Box::leak`;
        // reconstructing it releases the allocation once, after unregistration.
        unsafe {
            drop(Box::from_raw(
                raw as *mut ThreadSafeLock<ObjectInner<'static>>,
            ));
        }

        arena.mutate(|mc, _| {
            // SAFETY: F10.RawMemoryAccessValid — the handle is retained through this mutation.
            let arena_inner = unsafe { (&*arena_handle).as_inner() };
            let gc = GCHandle::new(
                mc,
                arena_inner,
                #[cfg(feature = "memory-validation")]
                arena_id,
            );
            let owner = super::MemoryOwner::cross_arena(gc, origin);
            assert!(matches!(
                owner.as_heap_storage(|_| ()),
                Err(MemoryAccessError::CrossArenaViolation)
            ));
            assert!(matches!(
                owner.with_data(|_| ()),
                Err(MemoryAccessError::CrossArenaViolation)
            ));
            assert!(matches!(
                owner.with_data_mut(gc, |_| ()),
                Err(MemoryAccessError::CrossArenaViolation)
            ));
            let heap = crate::heap::HeapManager::new();
            let mut memory = super::RawMemoryAccess::new(&heap, crate::access::test_permit());
            let mut dest = [0x5a];
            // SAFETY: F1.ArenaGenerationMatch — no lease can be acquired for the unavailable owner, so it is rejected before the raw read.
            let read = unsafe {
                memory.read_bytes(Some(owner), dotnet_utils::ByteOffset::new(0), &mut dest)
            };
            assert!(matches!(read, Err(MemoryAccessError::CrossArenaViolation)));
            assert_eq!(dest, [0x5a]);
            // SAFETY: F1.ArenaGenerationMatch — no lease can be acquired for the unavailable owner, so it is rejected before the raw write.
            let write = unsafe {
                memory.write_bytes(gc, Some(owner), dotnet_utils::ByteOffset::new(0), &[1])
            };
            assert!(matches!(write, Err(MemoryAccessError::CrossArenaViolation)));
            // SAFETY: F1.ArenaGenerationMatch — no lease can be acquired for the unavailable owner, so it is rejected before the atomic access.
            let cas = unsafe {
                memory.compare_exchange_atomic(
                    gc,
                    Some(owner),
                    dotnet_utils::ByteOffset::new(0),
                    0,
                    1,
                    1,
                    dotnet_utils::sync::Ordering::SeqCst,
                    dotnet_utils::sync::Ordering::SeqCst,
                )
            };
            assert!(matches!(
                cas,
                Err(CompareExchangeError::Bounds(
                    MemoryAccessError::CrossArenaViolation
                ))
            ));
        });
        // SAFETY: F10.RawMemoryAccessValid — `arena_handle` came from `Box::into_raw`
        // and is uniquely owned here after both mutations.
        unsafe {
            drop(Box::from_raw(arena_handle));
        }
    }
    /// Stale MemoryOwner access
    /// is rejected after an ID is re-registered, before the callback runs.
    #[cfg(feature = "multithreading")]
    #[test]
    fn arena_identity_memory_owner_aba() {
        let id = ArenaId::new(190_433);
        register_arena(id, Arc::new(AtomicBool::new(false)));
        let raw = Box::into_raw(Box::new(ThreadSafeLock::new(ObjectInner::new(
            HeapStorage::Str(CLRString::from("live old allocation")),
            id,
        ))));
        // SAFETY: F10.RawAllocationOwnership — the box remains live until after both registrations.
        let ptr = unsafe { ObjectPtr::from_raw(raw) }.unwrap();
        // SAFETY: F1.ArenaGenerationMatch; F10.RawAllocationOwnership — the live test box belongs to this original registration.
        let origin = unsafe {
            dotnet_value::pointer::CrossArenaOrigin::new(
                ptr,
                &dotnet_utils::gc::try_acquire_lease(id).unwrap(),
            )
        };
        unregister_arena(id);
        register_arena(id, Arc::new(AtomicBool::new(false)));
        let arena = Arena::<Rootable![()]>::new(|_| ());
        let handle = Box::into_raw(Box::new(ArenaHandle::new(id)));
        arena.mutate(|mc, _| {
            // SAFETY: F6.NoEscapeAcrossArena — this handle remains live through the scoped mutation.
            let arena_inner = unsafe { (&*handle).as_inner() };
            let gc = GCHandle::new(
                mc,
                arena_inner,
                #[cfg(feature = "memory-validation")]
                id,
            );
            let owner = super::MemoryOwner::cross_arena(gc, origin);
            assert!(matches!(
                owner.with_data(|_| panic!("stale read callback")),
                Err(MemoryAccessError::CrossArenaViolation)
            ));
            assert!(matches!(
                owner.with_data_mut(gc, |_| panic!("stale write callback")),
                Err(MemoryAccessError::CrossArenaViolation)
            ));
            assert!(matches!(
                owner.as_heap_storage(|_| panic!("stale storage callback")),
                Err(MemoryAccessError::CrossArenaViolation)
            ));
        });
        unregister_arena(id);
        // SAFETY: F10.RawAllocationOwnership — the object box is uniquely owned and no accesses remain.
        unsafe {
            drop(Box::from_raw(raw));
        }
        // SAFETY: F10.RawAllocationOwnership — the handle box is uniquely owned and the mutation has ended.
        unsafe {
            drop(Box::from_raw(handle));
        }
    }
}
