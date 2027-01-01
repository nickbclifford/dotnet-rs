use crate::sync::TransferGuard;
use crate::{
    is_ptr_aligned_to_field,
    sync::{AtomicPtr, Ordering},
};
use std::{mem::align_of, ptr};

#[cfg(feature = "multithreading")]
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64};

#[cfg(feature = "memory-validation")]
use std::{cell::RefCell, collections::HashSet};

#[cfg(feature = "memory-validation")]
thread_local! {
    static ATOMIC_LOCATIONS: RefCell<HashSet<*const u8>> = RefCell::new(HashSet::new());
    static NON_ATOMIC_LOCATIONS: RefCell<HashSet<*const u8>> = RefCell::new(HashSet::new());
}

#[cfg(feature = "memory-validation")]
pub fn validate_atomic_access(ptr: *const u8, is_atomic: bool) {
    if is_atomic {
        NON_ATOMIC_LOCATIONS.with(|locations| {
            if locations.borrow().contains(&ptr) {
                tracing::warn!("Mixed atomic and non-atomic access to the same location detected: {:p}. This may indicate a data race or incorrect synchronization.", ptr);
            }
        });
        ATOMIC_LOCATIONS.with(|locations| {
            locations.borrow_mut().insert(ptr);
        });
    } else {
        ATOMIC_LOCATIONS.with(|locations| {
            if locations.borrow().contains(&ptr) {
                tracing::warn!("Mixed atomic and non-atomic access to the same location detected: {:p}. This may indicate a data race or incorrect synchronization.", ptr);
            }
        });
        NON_ATOMIC_LOCATIONS.with(|locations| {
            locations.borrow_mut().insert(ptr);
        });
    }
}

#[cfg(feature = "multithreading")]
fn validate_ordering(ordering: Ordering, is_load: bool) {
    {
        match (is_load, ordering) {
            (true, Ordering::Release) | (true, Ordering::AcqRel) => {
                // invariant: internal atomic load callers must use load-compatible orderings.
                panic!("Invalid load ordering: {:?}", ordering);
            }
            (false, Ordering::Acquire) | (false, Ordering::AcqRel) => {
                // invariant: internal atomic store callers must use store-compatible orderings.
                panic!("Invalid store ordering: {:?}", ordering);
            }
            _ => {}
        }
    }
}

#[cfg(not(feature = "memory-validation"))]
#[inline(always)]
pub fn validate_atomic_access(_ptr: *const u8, _is_atomic: bool) {}

#[cfg(feature = "memory-validation")]
pub fn remove_atomic_locations_in_range(base_ptr: *const u8, len: usize) {
    if len == 0 {
        return;
    }

    let start = base_ptr.addr();
    let end = start.saturating_add(len);

    // Use try_with so that if ATOMIC_LOCATIONS has already been destroyed during
    // TLS teardown (e.g. when GCArena drops its objects after ATOMIC_LOCATIONS
    // was already destroyed), we silently skip cleanup rather than panicking.
    let _ = ATOMIC_LOCATIONS.try_with(|locations| {
        locations.borrow_mut().retain(|location| {
            let addr = location.addr();
            addr < start || addr >= end
        });
    });
}

#[cfg(not(feature = "memory-validation"))]
#[inline(always)]
pub fn remove_atomic_locations_in_range(_base_ptr: *const u8, _len: usize) {}

mod sealed {
    pub trait Sealed {}
}

/// A sealed marker for one of the VM's supported atomic widths.
pub trait AtomicWidth: sealed::Sealed {
    /// The integer representation whose size is exactly this width.
    type Repr: AtomicRepr;
    /// Number of bytes in this width.
    const SIZE: usize;
}

/// One-byte atomic width.
pub struct W1;
/// Two-byte atomic width.
pub struct W2;
/// Four-byte atomic width.
pub struct W4;
/// Eight-byte atomic width.
pub struct W8;

macro_rules! impl_atomic_width {
    ($width:ty, $repr:ty, $size:expr) => {
        impl sealed::Sealed for $width {}
        impl AtomicWidth for $width {
            type Repr = $repr;
            const SIZE: usize = $size;
        }
    };
}

impl_atomic_width!(W1, u8, 1);
impl_atomic_width!(W2, u16, 2);
impl_atomic_width!(W4, u32, 4);
impl_atomic_width!(W8, u64, 8);

/// Internal primitive operations selected by a sealed [`AtomicWidth`].
///
/// # Safety
///
/// Every unsafe method requires `ptr` to be valid for a `size_of::<Self>()`-byte
/// access aligned to `size_of::<Self>()`, readable for `load`, writable for
/// `store`, and readable and writable for the read-modify-write methods, with no
/// conflicting non-atomic access to those bytes.
#[doc(hidden)]
pub trait AtomicRepr: sealed::Sealed + Copy {
    fn from_u64(value: u64) -> Self;
    fn into_u64(self) -> u64;
    fn from_ne_bytes(bytes: &[u8]) -> Self;
    fn to_ne_bytes(self) -> Vec<u8>;

    unsafe fn load(ptr: *const u8, ordering: Ordering) -> Self;
    unsafe fn store(ptr: *mut u8, value: Self, ordering: Ordering);
    unsafe fn compare_exchange(
        ptr: *mut u8,
        expected: Self,
        new: Self,
        success: Ordering,
        failure: Ordering,
    ) -> Result<Self, Self>;
    unsafe fn exchange(ptr: *mut u8, new: Self, ordering: Ordering) -> Self;
    unsafe fn exchange_add(ptr: *mut u8, value: Self, ordering: Ordering) -> Self;
}

macro_rules! impl_atomic_repr {
    ($repr:ty, $atomic:ty) => {
        impl sealed::Sealed for $repr {}
        impl AtomicRepr for $repr {
            fn from_u64(value: u64) -> Self {
                value as Self
            }

            fn into_u64(self) -> u64 {
                self as u64
            }

            fn from_ne_bytes(bytes: &[u8]) -> Self {
                <$repr>::from_ne_bytes(
                    bytes
                        .try_into()
                        .expect("atomic width marker guarantees representation byte length"),
                )
            }

            fn to_ne_bytes(self) -> Vec<u8> {
                <$repr>::to_ne_bytes(self).to_vec()
            }

            unsafe fn load(ptr: *const u8, ordering: Ordering) -> Self {
                #[cfg(feature = "multithreading")]
                {
                    // SAFETY: F4.WidthAligned — per this trait's `# Safety` contract `ptr` is valid and aligned for `Self`, which is the atomic's own size and alignment.
                    unsafe { <$atomic>::from_ptr(ptr.cast_mut().cast::<Self>()) }.load(ordering)
                }
                #[cfg(not(feature = "multithreading"))]
                {
                    let _ = ordering;
                    // SAFETY: F10.RawMemoryAccessValid — per this trait's `# Safety` contract `ptr` is readable for `size_of::<Self>()` bytes; `read_unaligned` needs no alignment.
                    unsafe { ptr.cast::<Self>().read_unaligned() }
                }
            }

            unsafe fn store(ptr: *mut u8, value: Self, ordering: Ordering) {
                #[cfg(feature = "multithreading")]
                {
                    // SAFETY: F4.WidthAligned — per this trait's `# Safety` contract `ptr` is valid and aligned for `Self`, which is the atomic's own size and alignment.
                    unsafe { <$atomic>::from_ptr(ptr.cast::<Self>()) }.store(value, ordering);
                }
                #[cfg(not(feature = "multithreading"))]
                {
                    let _ = ordering;
                    // SAFETY: F10.RawMemoryAccessValid — per this trait's `# Safety` contract `ptr` is writable for `size_of::<Self>()` bytes; `write_unaligned` needs no alignment.
                    unsafe { ptr.cast::<Self>().write_unaligned(value) };
                }
            }

            unsafe fn compare_exchange(
                ptr: *mut u8,
                expected: Self,
                new: Self,
                success: Ordering,
                failure: Ordering,
            ) -> Result<Self, Self> {
                #[cfg(feature = "multithreading")]
                {
                    // SAFETY: F4.WidthAligned — per this trait's `# Safety` contract `ptr` is valid and aligned for `Self`, which is the atomic's own size and alignment.
                    unsafe { <$atomic>::from_ptr(ptr.cast::<Self>()) }
                        .compare_exchange(expected, new, success, failure)
                }
                #[cfg(not(feature = "multithreading"))]
                {
                    let _ = (success, failure);
                    // SAFETY: F10.RawMemoryAccessValid — this method's contract (readable and writable `ptr`) covers `load`'s.
                    let current = unsafe { Self::load(ptr, Ordering::Relaxed) };
                    if current == expected {
                        // SAFETY: F10.RawMemoryAccessValid — this method's contract (readable and writable `ptr`) covers `store`'s.
                        unsafe { Self::store(ptr, new, Ordering::Relaxed) };
                        Ok(current)
                    } else {
                        Err(current)
                    }
                }
            }

            unsafe fn exchange(ptr: *mut u8, new: Self, ordering: Ordering) -> Self {
                #[cfg(feature = "multithreading")]
                {
                    // SAFETY: F4.WidthAligned — per this trait's `# Safety` contract `ptr` is valid and aligned for `Self`, which is the atomic's own size and alignment.
                    unsafe { <$atomic>::from_ptr(ptr.cast::<Self>()) }.swap(new, ordering)
                }
                #[cfg(not(feature = "multithreading"))]
                {
                    // SAFETY: F10.RawMemoryAccessValid — this method's contract (readable and writable `ptr`) covers `load`'s.
                    let current = unsafe { Self::load(ptr, ordering) };
                    // SAFETY: F10.RawMemoryAccessValid — this method's contract (readable and writable `ptr`) covers `store`'s.
                    unsafe { Self::store(ptr, new, ordering) };
                    current
                }
            }

            unsafe fn exchange_add(ptr: *mut u8, value: Self, ordering: Ordering) -> Self {
                #[cfg(feature = "multithreading")]
                {
                    // SAFETY: F4.WidthAligned — per this trait's `# Safety` contract `ptr` is valid and aligned for `Self`, which is the atomic's own size and alignment.
                    unsafe { <$atomic>::from_ptr(ptr.cast::<Self>()) }.fetch_add(value, ordering)
                }
                #[cfg(not(feature = "multithreading"))]
                {
                    // SAFETY: F10.RawMemoryAccessValid — this method's contract (readable and writable `ptr`) covers `load`'s.
                    let current = unsafe { Self::load(ptr, ordering) };
                    // SAFETY: F10.RawMemoryAccessValid — this method's contract (readable and writable `ptr`) covers `store`'s.
                    unsafe { Self::store(ptr, current.wrapping_add(value), ordering) };
                    current
                }
            }
        }
    };
}

impl_atomic_repr!(u8, AtomicU8);
impl_atomic_repr!(u16, AtomicU16);
impl_atomic_repr!(u32, AtomicU32);
impl_atomic_repr!(u64, AtomicU64);

/// Whether a guest access carries the `volatile.` prefix (ECMA-335 III.2.6).
///
/// Handlers pass this to the transfer instead of choosing an [`Ordering`]; the two
/// methods below are the only mapping from the prefix to an ordering (I.12.6.7).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AccessKind {
    #[default]
    Plain,
    Volatile,
}

impl AccessKind {
    pub const fn from_volatile_prefix(volatile: bool) -> Self {
        if volatile {
            Self::Volatile
        } else {
            Self::Plain
        }
    }

    /// A volatile read acquires; a plain read is relaxed.
    pub const fn load_ordering(self) -> Ordering {
        match self {
            Self::Plain => Ordering::Relaxed,
            Self::Volatile => Ordering::Acquire,
        }
    }

    /// A volatile write releases; a plain write is relaxed.
    pub const fn store_ordering(self) -> Ordering {
        match self {
            Self::Plain => Ordering::Relaxed,
            Self::Volatile => Ordering::Release,
        }
    }
}

/// The integer representation of a native word.
#[cfg(target_pointer_width = "64")]
pub type NativeWord = u64;
/// The integer representation of a native word.
#[cfg(target_pointer_width = "32")]
pub type NativeWord = u32;

/// Loads one scalar. In the `multithreading` build an aligned load is one atomic
/// instruction of the scalar's width (ECMA-335 I.12.6.6); an unaligned load, and every
/// load in the single-threaded build, is a plain copy.
///
/// # Safety
///
/// `ptr` must be valid for a read of `size_of::<R>()` initialized bytes. If it is not
/// aligned for `R`, no other thread may write those bytes during the call.
#[inline]
pub unsafe fn load_scalar<R: AtomicRepr>(
    _guard: &TransferGuard<'_>,
    ptr: *const u8,
    kind: AccessKind,
) -> R {
    if is_ptr_aligned_to_field(ptr, size_of::<R>()) {
        // SAFETY: F4.WidthAligned — `ptr` was just checked aligned for `R`, and this function's `# Safety` contract makes it readable for `R`'s size.
        unsafe { R::load(ptr, kind.load_ordering()) }
    } else {
        // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract makes `ptr` readable for `R`'s size and excludes writers on this unaligned path.
        unsafe { ptr.cast::<R>().read_unaligned() }
    }
}

/// Stores one scalar; the counterpart of [`load_scalar`].
///
/// # Safety
///
/// `ptr` must be valid for a write of `size_of::<R>()` bytes. If it is not aligned for
/// `R`, no other thread may access those bytes during the call.
#[inline]
pub unsafe fn store_scalar<R: AtomicRepr>(
    _guard: &TransferGuard<'_>,
    ptr: *mut u8,
    value: R,
    kind: AccessKind,
) {
    if is_ptr_aligned_to_field(ptr, size_of::<R>()) {
        // SAFETY: F4.WidthAligned — `ptr` was just checked aligned for `R`, and this function's `# Safety` contract makes it writable for `R`'s size.
        unsafe { R::store(ptr, value, kind.store_ordering()) };
    } else {
        // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract makes `ptr` writable for `R`'s size and excludes other threads on this unaligned path.
        unsafe { ptr.cast::<R>().write_unaligned(value) };
    }
}

/// Loads one pointer-sized word as a pointer, keeping its provenance. Aligned loads in
/// the `multithreading` build are one atomic instruction; see [`load_scalar`].
///
/// # Safety
///
/// `slot` must be valid for a read of one initialized pointer-sized word. If it is not
/// pointer-aligned, no other thread may write those bytes during the call.
#[inline]
pub unsafe fn load_pointer_word(
    _guard: &TransferGuard<'_>,
    slot: *const u8,
    kind: AccessKind,
) -> *mut u8 {
    #[cfg(feature = "multithreading")]
    if is_ptr_aligned_to_field(slot, align_of::<AtomicPtr<u8>>()) {
        // SAFETY: F4.WidthAligned — `slot` was just checked pointer-aligned, and this function's `# Safety` contract makes it a readable, initialized pointer-sized word.
        let atomic = unsafe { AtomicPtr::from_ptr(slot.cast_mut().cast::<*mut u8>()) };
        return atomic.load(kind.load_ordering());
    }
    let _ = kind;
    // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract makes `slot` readable for one pointer and excludes writers on this path.
    unsafe { slot.cast::<*mut u8>().read_unaligned() }
}

/// Stores one pointer-sized word as a pointer; the counterpart of [`load_pointer_word`].
///
/// # Safety
///
/// `slot` must be valid for a write of one pointer-sized word. If it is not
/// pointer-aligned, no other thread may access those bytes during the call.
#[inline]
pub unsafe fn store_pointer_word(
    _guard: &TransferGuard<'_>,
    slot: *mut u8,
    value: *mut u8,
    kind: AccessKind,
) {
    #[cfg(feature = "multithreading")]
    if is_ptr_aligned_to_field(slot, align_of::<AtomicPtr<u8>>()) {
        // SAFETY: F4.WidthAligned — `slot` was just checked pointer-aligned, and this function's `# Safety` contract makes it a writable pointer-sized word.
        let atomic = unsafe { AtomicPtr::from_ptr(slot.cast::<*mut u8>()) };
        atomic.store(value, kind.store_ordering());
        return;
    }
    let _ = kind;
    // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract makes `slot` writable for one pointer and excludes other threads on this path.
    unsafe { slot.cast::<*mut u8>().write_unaligned(value) };
}

/// Copies `dest.len()` bytes out of guest storage. A 1, 2, 4 or 8 byte range aligned to
/// its own size moves as one scalar, as [`load_scalar`] does; a pointer-sized range
/// moves as a pointer so that a reference keeps its provenance. Every other range is a
/// plain copy.
///
/// # Safety
///
/// `src` must be valid for a read of `dest.len()` initialized bytes that do not overlap
/// `dest`. Unless the range moves as one aligned scalar, no other thread may write it
/// during the call.
#[inline]
pub unsafe fn load_bytes(
    guard: &TransferGuard<'_>,
    src: *const u8,
    dest: &mut [u8],
    kind: AccessKind,
) {
    let out = dest.as_mut_ptr();
    match dest.len() {
        n if n == size_of::<*mut u8>() => {
            // SAFETY: F10.RawMemoryAccessValid — the range is one pointer-sized word, which this function's `# Safety` contract makes readable under `load_pointer_word`'s terms.
            let word = unsafe { load_pointer_word(guard, src, kind) };
            // SAFETY: F10.RawMemoryAccessValid — `dest` is exactly one pointer wide (matched above); `write_unaligned` needs no alignment.
            unsafe { out.cast::<*mut u8>().write_unaligned(word) };
        }
        1 => {
            // SAFETY: F10.RawMemoryAccessValid — the range is one byte, readable per this function's `# Safety` contract.
            let value = unsafe { load_scalar::<u8>(guard, src, kind) };
            // SAFETY: F10.RawMemoryAccessValid — `dest` is exactly one byte (matched above).
            unsafe { out.write(value) };
        }
        2 => {
            // SAFETY: F10.RawMemoryAccessValid — the range is two bytes, readable per this function's `# Safety` contract under `load_scalar`'s terms.
            let value = unsafe { load_scalar::<u16>(guard, src, kind) };
            // SAFETY: F10.RawMemoryAccessValid — `dest` is exactly two bytes (matched above); `write_unaligned` needs no alignment.
            unsafe { out.cast::<u16>().write_unaligned(value) };
        }
        4 => {
            // SAFETY: F10.RawMemoryAccessValid — the range is four bytes, readable per this function's `# Safety` contract under `load_scalar`'s terms.
            let value = unsafe { load_scalar::<u32>(guard, src, kind) };
            // SAFETY: F10.RawMemoryAccessValid — `dest` is exactly four bytes (matched above); `write_unaligned` needs no alignment.
            unsafe { out.cast::<u32>().write_unaligned(value) };
        }
        8 => {
            // SAFETY: F10.RawMemoryAccessValid — the range is eight bytes, readable per this function's `# Safety` contract under `load_scalar`'s terms.
            let value = unsafe { load_scalar::<u64>(guard, src, kind) };
            // SAFETY: F10.RawMemoryAccessValid — `dest` is exactly eight bytes (matched above); `write_unaligned` needs no alignment.
            unsafe { out.cast::<u64>().write_unaligned(value) };
        }
        n => {
            // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract makes `src` readable for `n` bytes that do not overlap `dest` and excludes writers.
            unsafe { ptr::copy_nonoverlapping(src, out, n) };
        }
    }
}

/// Copies `src` into guest storage; the counterpart of [`load_bytes`].
///
/// # Safety
///
/// `dest` must be valid for a write of `src.len()` bytes that do not overlap `src`.
/// Unless the range moves as one aligned scalar, no other thread may access it during
/// the call.
#[inline]
pub unsafe fn store_bytes(guard: &TransferGuard<'_>, dest: *mut u8, src: &[u8], kind: AccessKind) {
    let input = src.as_ptr();
    match src.len() {
        n if n == size_of::<*mut u8>() => {
            // SAFETY: F10.RawMemoryAccessValid — `src` is exactly one pointer wide (matched above); `read_unaligned` needs no alignment.
            let word = unsafe { input.cast::<*mut u8>().read_unaligned() };
            // SAFETY: F10.RawMemoryAccessValid — the range is one pointer-sized word, which this function's `# Safety` contract makes writable under `store_pointer_word`'s terms.
            unsafe { store_pointer_word(guard, dest, word, kind) };
        }
        1 => {
            // SAFETY: F10.RawMemoryAccessValid — the range is one byte, writable per this function's `# Safety` contract.
            unsafe { store_scalar::<u8>(guard, dest, src[0], kind) };
        }
        2 => {
            // SAFETY: F10.RawMemoryAccessValid — `src` is exactly two bytes (matched above); `read_unaligned` needs no alignment.
            let value = unsafe { input.cast::<u16>().read_unaligned() };
            // SAFETY: F10.RawMemoryAccessValid — the range is two bytes, writable per this function's `# Safety` contract under `store_scalar`'s terms.
            unsafe { store_scalar(guard, dest, value, kind) };
        }
        4 => {
            // SAFETY: F10.RawMemoryAccessValid — `src` is exactly four bytes (matched above); `read_unaligned` needs no alignment.
            let value = unsafe { input.cast::<u32>().read_unaligned() };
            // SAFETY: F10.RawMemoryAccessValid — the range is four bytes, writable per this function's `# Safety` contract under `store_scalar`'s terms.
            unsafe { store_scalar(guard, dest, value, kind) };
        }
        8 => {
            // SAFETY: F10.RawMemoryAccessValid — `src` is exactly eight bytes (matched above); `read_unaligned` needs no alignment.
            let value = unsafe { input.cast::<u64>().read_unaligned() };
            // SAFETY: F10.RawMemoryAccessValid — the range is eight bytes, writable per this function's `# Safety` contract under `store_scalar`'s terms.
            unsafe { store_scalar(guard, dest, value, kind) };
        }
        n => {
            // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract makes `dest` writable for `n` bytes that do not overlap `src` and excludes other threads.
            unsafe { ptr::copy_nonoverlapping(input, dest, n) };
        }
    }
}

/// Unified, width-typed atomic memory operations.
pub trait AtomicAccess {
    /// # Safety
    /// `ptr` must be valid and aligned for `W::Repr`, and readable for the operation.
    unsafe fn load_atomic<W: AtomicWidth>(ptr: *const u8, ordering: Ordering) -> W::Repr;

    /// # Safety
    /// `ptr` must be valid and aligned for `W::Repr`, and writable for the operation.
    unsafe fn store_atomic<W: AtomicWidth>(ptr: *mut u8, value: W::Repr, ordering: Ordering);

    /// # Safety
    /// `ptr` must be valid and aligned for `W::Repr`, and readable and writable for the operation.
    unsafe fn compare_exchange_atomic<W: AtomicWidth>(
        ptr: *mut u8,
        expected: W::Repr,
        new: W::Repr,
        success: Ordering,
        failure: Ordering,
    ) -> Result<W::Repr, W::Repr>;

    /// # Safety
    /// `ptr` must be valid and aligned for `W::Repr`, and readable and writable for the operation.
    unsafe fn exchange_atomic<W: AtomicWidth>(
        ptr: *mut u8,
        new: W::Repr,
        ordering: Ordering,
    ) -> W::Repr;

    /// # Safety
    /// `ptr` must be valid and aligned for `W::Repr`, and readable and writable for the operation.
    unsafe fn exchange_add_atomic<W: AtomicWidth>(
        ptr: *mut u8,
        value: W::Repr,
        ordering: Ordering,
    ) -> W::Repr;
}

/// Concrete implementation using `AtomicT::from_ptr`.
pub struct StandardAtomicAccess;

/// Operations on a pointer-valued atomic slot. Unlike integer atomics these
/// retain the provenance of both the stored and returned pointer.
#[derive(Clone, Copy)]
pub enum PointerAtomicOp {
    Load(Ordering),
    Store(*mut u8, Ordering),
    Exchange(*mut u8, Ordering),
    CompareExchange(*mut u8, *mut u8, Ordering, Ordering),
}

impl PointerAtomicOp {
    /// Operates on one initialized pointer slot, returning its previous value
    /// and whether the slot was written. Unaligned load/store require external
    /// synchronization; unaligned read-modify-write operations are rejected.
    ///
    /// # Safety
    /// `slot` must be valid for a pointer-sized access, initialized as a
    /// pointer slot, and synchronized against conflicting non-atomic accesses.
    pub unsafe fn execute(
        self,
        _guard: &TransferGuard<'_>,
        slot: *mut u8,
    ) -> Option<(*mut u8, bool)> {
        let aligned = is_ptr_aligned_to_field(slot, align_of::<AtomicPtr<u8>>());
        if !aligned {
            validate_atomic_access(slot, false);
            return match self {
                Self::Load(_) => {
                    // SAFETY: F10.RawMemoryAccessValid — `slot` is a valid, initialized, synchronized pointer slot per this function's `# Safety` contract; `read_unaligned` needs no alignment.
                    Some((unsafe { slot.cast::<*mut u8>().read_unaligned() }, false))
                }
                Self::Store(value, _) => {
                    // SAFETY: F10.RawMemoryAccessValid — `slot` is a valid, synchronized pointer slot per this function's `# Safety` contract; `write_unaligned` needs no alignment.
                    unsafe { slot.cast::<*mut u8>().write_unaligned(value) };
                    Some((ptr::null_mut(), true))
                }
                _ => None,
            };
        }
        validate_atomic_access(slot, true);
        // SAFETY: F4.WidthAligned — `slot` is a valid, initialized pointer slot per this function's `# Safety` contract, and the `aligned` check above returned early otherwise.
        let atomic = unsafe { AtomicPtr::from_ptr(slot.cast::<*mut u8>()) };
        Some(match self {
            Self::Load(order) => (atomic.load(order), false),
            Self::Store(value, order) => {
                atomic.store(value, order);
                (ptr::null_mut(), true)
            }
            Self::Exchange(value, order) => (atomic.swap(value, order), true),
            Self::CompareExchange(expected, value, success, failure) => {
                match atomic.compare_exchange(expected, value, success, failure) {
                    Ok(previous) => (previous, true),
                    Err(previous) => (previous, false),
                }
            }
        })
    }
}

#[cfg(test)]
mod pointer_atomic_tests {
    use super::{Ordering, PointerAtomicOp, TransferGuard};
    use std::ptr;

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "the test checks a sequence of operations on one live pointer slot"
    )]
    fn preserves_pointer_provenance_through_atomic_operations() {
        let first = Box::new(11u32);
        let second = Box::new(22u32);
        let a = (&*first as *const u32).cast_mut().cast::<u8>();
        let b = (&*second as *const u32).cast_mut().cast::<u8>();
        let mut slot = std::ptr::null_mut::<u8>();
        let ptr = (&mut slot as *mut *mut u8).cast::<u8>();
        // SAFETY: F4.WidthAligned — `ptr` is a live, aligned, initialized pointer slot; the boxes remain live.
        unsafe {
            PointerAtomicOp::Store(a, Ordering::Release)
                .execute(&TransferGuard::private(), ptr)
                .unwrap();
            let (loaded, _) = PointerAtomicOp::Load(Ordering::Acquire)
                .execute(&TransferGuard::private(), ptr)
                .unwrap();
            assert_eq!(*loaded.cast::<u32>(), 11);
            let (previous, changed) =
                PointerAtomicOp::CompareExchange(b, b, Ordering::SeqCst, Ordering::SeqCst)
                    .execute(&TransferGuard::private(), ptr)
                    .unwrap();
            assert!(!changed);
            assert_eq!(*previous.cast::<u32>(), 11);
            let (previous, changed) =
                PointerAtomicOp::CompareExchange(a, b, Ordering::SeqCst, Ordering::SeqCst)
                    .execute(&TransferGuard::private(), ptr)
                    .unwrap();
            assert!(changed);
            assert_eq!(*previous.cast::<u32>(), 11);
            let (previous, _) = PointerAtomicOp::Exchange(ptr::null_mut(), Ordering::SeqCst)
                .execute(&TransferGuard::private(), ptr)
                .unwrap();
            assert_eq!(*previous.cast::<u32>(), 22);
            assert!(
                PointerAtomicOp::Load(Ordering::Relaxed)
                    .execute(&TransferGuard::private(), ptr)
                    .unwrap()
                    .0
                    .is_null()
            );
        }
    }

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "the test checks synchronized operations on one unaligned slot"
    )]
    fn unaligned_pointer_access_is_limited_to_synchronized_load_and_store() {
        #[repr(align(16))]
        struct Buffer([u8; 32]);
        let value = Box::new(42u32);
        let raw = (&*value as *const u32).cast_mut().cast::<u8>();
        let mut bytes = Buffer([0; 32]);
        let slot = bytes.0.as_mut_ptr().wrapping_add(1);
        // SAFETY: F10.RawMemoryAccessValid — `slot` is in bounds and externally synchronized for the test.
        unsafe {
            PointerAtomicOp::Store(raw, Ordering::Release)
                .execute(&TransferGuard::private(), slot)
                .unwrap();
            let (loaded, _) = PointerAtomicOp::Load(Ordering::Acquire)
                .execute(&TransferGuard::private(), slot)
                .unwrap();
            assert_eq!(*loaded.cast::<u32>(), 42);
            assert!(
                PointerAtomicOp::Exchange(raw, Ordering::SeqCst)
                    .execute(&TransferGuard::private(), slot)
                    .is_none()
            );
        }
    }
}

impl AtomicAccess for StandardAtomicAccess {
    unsafe fn load_atomic<W: AtomicWidth>(ptr: *const u8, ordering: Ordering) -> W::Repr {
        validate_atomic_access(ptr, true);
        #[cfg(feature = "multithreading")]
        validate_ordering(ordering, true);
        // SAFETY: F4.WidthAligned — `load_atomic`'s contract (valid, readable, aligned for `W::Repr`) is `AtomicRepr::load`'s for that representation.
        unsafe { W::Repr::load(ptr, ordering) }
    }

    unsafe fn store_atomic<W: AtomicWidth>(ptr: *mut u8, value: W::Repr, ordering: Ordering) {
        validate_atomic_access(ptr.cast_const(), true);
        #[cfg(feature = "multithreading")]
        validate_ordering(ordering, false);
        // SAFETY: F4.WidthAligned — `store_atomic`'s contract (valid, writable, aligned for `W::Repr`) is `AtomicRepr::store`'s for that representation.
        unsafe { W::Repr::store(ptr, value, ordering) };
    }

    unsafe fn compare_exchange_atomic<W: AtomicWidth>(
        ptr: *mut u8,
        expected: W::Repr,
        new: W::Repr,
        success: Ordering,
        failure: Ordering,
    ) -> Result<W::Repr, W::Repr> {
        // SAFETY: F4.WidthAligned — this method's contract (readable, writable, aligned for `W::Repr`) is `AtomicRepr::compare_exchange`'s for that representation.
        unsafe { W::Repr::compare_exchange(ptr, expected, new, success, failure) }
    }

    unsafe fn exchange_atomic<W: AtomicWidth>(
        ptr: *mut u8,
        new: W::Repr,
        ordering: Ordering,
    ) -> W::Repr {
        // SAFETY: F4.WidthAligned — this method's contract (readable, writable, aligned for `W::Repr`) is `AtomicRepr::exchange`'s for that representation.
        unsafe { W::Repr::exchange(ptr, new, ordering) }
    }

    unsafe fn exchange_add_atomic<W: AtomicWidth>(
        ptr: *mut u8,
        value: W::Repr,
        ordering: Ordering,
    ) -> W::Repr {
        // SAFETY: F4.WidthAligned — this method's contract (readable, writable, aligned for `W::Repr`) is `AtomicRepr::exchange_add`'s for that representation.
        unsafe { W::Repr::exchange_add(ptr, value, ordering) }
    }
}

trait AtomicOperation {
    type Output;

    /// # Safety
    ///
    /// `ptr` must be valid and aligned for `W::Repr`, readable and writable as the
    /// operation requires, with no conflicting non-atomic access.
    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) -> Self::Output;
}

struct LoadOperation {
    ordering: Ordering,
}

struct LoadBytesOperation {
    ordering: Ordering,
}

impl AtomicOperation for LoadBytesOperation {
    type Output = Vec<u8>;

    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) -> Self::Output {
        // SAFETY: F4.WidthAligned — `execute`'s contract (valid and aligned for `W::Repr`) is `load_atomic::<W>`'s.
        unsafe { <StandardAtomicAccess as AtomicAccess>::load_atomic::<W>(ptr, self.ordering) }
            .to_ne_bytes()
    }
}

impl AtomicOperation for LoadOperation {
    type Output = u64;

    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) -> Self::Output {
        // SAFETY: F4.WidthAligned — `execute`'s contract (valid and aligned for `W::Repr`) is `load_atomic::<W>`'s.
        unsafe { <StandardAtomicAccess as AtomicAccess>::load_atomic::<W>(ptr, self.ordering) }
            .into_u64()
    }
}

struct StoreOperation {
    value: u64,
    ordering: Ordering,
}

impl AtomicOperation for StoreOperation {
    type Output = ();

    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) {
        // SAFETY: F4.WidthAligned — `execute`'s contract (valid and aligned for `W::Repr`) is `store_atomic::<W>`'s; `from_u64` truncates the value to that width.
        unsafe {
            <StandardAtomicAccess as AtomicAccess>::store_atomic::<W>(
                ptr,
                W::Repr::from_u64(self.value),
                self.ordering,
            );
        }
    }
}

struct StoreBytesOperation<'a> {
    value: &'a [u8],
    ordering: Ordering,
}

impl AtomicOperation for StoreBytesOperation<'_> {
    type Output = ();

    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) {
        // SAFETY: F4.WidthAligned — `execute`'s contract (valid and aligned for `W::Repr`) is `store_atomic::<W>`'s; the dispatcher chose `W` from `value.len()`, so `from_ne_bytes` gets exactly `W`'s width.
        unsafe {
            <StandardAtomicAccess as AtomicAccess>::store_atomic::<W>(
                ptr,
                W::Repr::from_ne_bytes(self.value),
                self.ordering,
            );
        }
    }
}

struct CompareExchangeOperation {
    expected: u64,
    new: u64,
    success: Ordering,
    failure: Ordering,
}

impl AtomicOperation for CompareExchangeOperation {
    type Output = Result<u64, u64>;

    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) -> Self::Output {
        // SAFETY: F4.WidthAligned — `execute`'s contract (valid and aligned for `W::Repr`) is `compare_exchange_atomic::<W>`'s.
        unsafe {
            <StandardAtomicAccess as AtomicAccess>::compare_exchange_atomic::<W>(
                ptr,
                W::Repr::from_u64(self.expected),
                W::Repr::from_u64(self.new),
                self.success,
                self.failure,
            )
        }
        .map(AtomicRepr::into_u64)
        .map_err(AtomicRepr::into_u64)
    }
}

struct ExchangeOperation {
    new: u64,
    ordering: Ordering,
}

impl AtomicOperation for ExchangeOperation {
    type Output = u64;

    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) -> Self::Output {
        // SAFETY: F4.WidthAligned — `execute`'s contract (valid and aligned for `W::Repr`) is `exchange_atomic::<W>`'s.
        unsafe {
            <StandardAtomicAccess as AtomicAccess>::exchange_atomic::<W>(
                ptr,
                W::Repr::from_u64(self.new),
                self.ordering,
            )
        }
        .into_u64()
    }
}

struct ExchangeAddOperation {
    value: u64,
    ordering: Ordering,
}

impl AtomicOperation for ExchangeAddOperation {
    type Output = u64;

    unsafe fn execute<W: AtomicWidth>(self, ptr: *mut u8) -> Self::Output {
        // SAFETY: F4.WidthAligned — `execute`'s contract (valid and aligned for `W::Repr`) is `exchange_add_atomic::<W>`'s.
        unsafe {
            <StandardAtomicAccess as AtomicAccess>::exchange_add_atomic::<W>(
                ptr,
                W::Repr::from_u64(self.value),
                self.ordering,
            )
        }
        .into_u64()
    }
}

/// Runs `operation` at the marker width equal to `size`; panics for any other size.
///
/// # Safety
///
/// `ptr` must be valid and aligned for a `size`-byte access, readable and writable as
/// `operation` requires, with no conflicting non-atomic access.
unsafe fn dispatch_atomic_width<O: AtomicOperation>(
    ptr: *mut u8,
    size: usize,
    operation: O,
) -> O::Output {
    match size {
        // SAFETY: F4.WidthAligned — `size == 1` is `W1`'s width, so the contract for `size` bytes is `execute::<W1>`'s.
        1 => unsafe { operation.execute::<W1>(ptr) },
        // SAFETY: F4.WidthAligned — `size == 2` is `W2`'s width, so the contract for `size` bytes is `execute::<W2>`'s.
        2 => unsafe { operation.execute::<W2>(ptr) },
        // SAFETY: F4.WidthAligned — `size == 4` is `W4`'s width, so the contract for `size` bytes is `execute::<W4>`'s.
        4 => unsafe { operation.execute::<W4>(ptr) },
        // SAFETY: F4.WidthAligned — `size == 8` is `W8`'s width, so the contract for `size` bytes is `execute::<W8>`'s.
        8 => unsafe { operation.execute::<W8>(ptr) },
        _ => panic!("Unsupported atomic size: {size}"),
    }
}

impl StandardAtomicAccess {
    /// Dynamic-width bridge for runtime APIs that carry CTS widths as `usize`.
    /// The marker-typed [`AtomicAccess`] methods are the only primitive access path.
    ///
    /// # Safety
    /// `ptr` must be valid, readable, and aligned for the supported `size`.
    pub unsafe fn load_atomic_sized(
        _guard: &TransferGuard<'_>,
        ptr: *const u8,
        size: usize,
        ordering: Ordering,
    ) -> u64 {
        // SAFETY: F4.WidthAligned — this function's contract (readable and aligned for `size`) is `dispatch_atomic_width`'s; a load only reads through the `*mut` cast.
        unsafe { dispatch_atomic_width(ptr.cast_mut(), size, LoadOperation { ordering }) }
    }

    /// # Safety
    /// `ptr` must be valid, readable, and aligned for the supported `size`.
    pub unsafe fn load_atomic_sized_bytes(
        _guard: &TransferGuard<'_>,
        ptr: *const u8,
        size: usize,
        ordering: Ordering,
    ) -> Vec<u8> {
        // SAFETY: F4.WidthAligned — this function's contract (readable and aligned for `size`) is `dispatch_atomic_width`'s; a load only reads through the `*mut` cast.
        unsafe { dispatch_atomic_width(ptr.cast_mut(), size, LoadBytesOperation { ordering }) }
    }

    /// # Safety
    /// `ptr` must be valid, writable, and aligned for the supported `size`.
    pub unsafe fn store_atomic_sized(
        _guard: &TransferGuard<'_>,
        ptr: *mut u8,
        size: usize,
        value: u64,
        ordering: Ordering,
    ) {
        // SAFETY: F4.WidthAligned — this function's contract (writable and aligned for `size`) is `dispatch_atomic_width`'s.
        unsafe { dispatch_atomic_width(ptr, size, StoreOperation { value, ordering }) }
    }

    /// # Safety
    /// `ptr` must be valid, writable, and aligned for the supported `value.len()`.
    pub unsafe fn store_atomic_sized_bytes(
        _guard: &TransferGuard<'_>,
        ptr: *mut u8,
        value: &[u8],
        ordering: Ordering,
    ) {
        // SAFETY: F4.WidthAligned — this function's contract (writable and aligned for `value.len()`) is `dispatch_atomic_width`'s with `size = value.len()`.
        unsafe { dispatch_atomic_width(ptr, value.len(), StoreBytesOperation { value, ordering }) }
    }

    /// # Safety
    /// `ptr` must be valid, readable, writable, and aligned for the supported `size`.
    pub unsafe fn compare_exchange_atomic_sized(
        _guard: &TransferGuard<'_>,
        ptr: *mut u8,
        size: usize,
        expected: u64,
        new: u64,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u64, u64> {
        // SAFETY: F4.WidthAligned — this function's contract (readable, writable and aligned for `size`) is `dispatch_atomic_width`'s.
        unsafe {
            dispatch_atomic_width(
                ptr,
                size,
                CompareExchangeOperation {
                    expected,
                    new,
                    success,
                    failure,
                },
            )
        }
    }

    /// # Safety
    /// `ptr` must be valid, readable, writable, and aligned for the supported `size`.
    pub unsafe fn exchange_atomic_sized(
        _guard: &TransferGuard<'_>,
        ptr: *mut u8,
        size: usize,
        new: u64,
        ordering: Ordering,
    ) -> u64 {
        // SAFETY: F4.WidthAligned — this function's contract (readable, writable and aligned for `size`) is `dispatch_atomic_width`'s.
        unsafe { dispatch_atomic_width(ptr, size, ExchangeOperation { new, ordering }) }
    }

    /// # Safety
    /// `ptr` must be valid, readable, writable, and aligned for the supported `size`.
    pub unsafe fn exchange_add_atomic_sized(
        _guard: &TransferGuard<'_>,
        ptr: *mut u8,
        size: usize,
        value: u64,
        ordering: Ordering,
    ) -> u64 {
        // SAFETY: F4.WidthAligned — this function's contract (readable, writable and aligned for `size`) is `dispatch_atomic_width`'s.
        unsafe { dispatch_atomic_width(ptr, size, ExchangeAddOperation { value, ordering }) }
    }
}

pub struct Atomic;

impl Atomic {
    #[inline]
    fn is_atomic_field_access_supported(ptr: *const u8, size: usize) -> bool {
        (size == 1 || size == 2 || size == 4 || size == 8) && is_ptr_aligned_to_field(ptr, size)
    }

    /// # Safety
    /// Caller must ensure `ptr` is valid for `size` bytes.
    /// For sizes > 8 or misaligned pointers, the caller must hold an external lock;
    /// this falls back to a non-atomic memcpy guarded by that lock.
    pub unsafe fn load_field(
        guard: &TransferGuard<'_>,
        ptr: *const u8,
        size: usize,
        ordering: Ordering,
    ) -> Vec<u8> {
        if Self::is_atomic_field_access_supported(ptr, size) {
            // SAFETY: F4.WidthAligned — `is_atomic_field_access_supported` checked that `size` is 1, 2, 4 or 8 and `ptr` is aligned to it; `ptr` is readable for `size` bytes per this function's `# Safety` contract.
            unsafe { StandardAtomicAccess::load_atomic_sized_bytes(guard, ptr, size, ordering) }
        } else {
            validate_atomic_access(ptr, false);
            let mut buf = vec![0u8; size];
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is readable for `size` bytes per this function's `# Safety` contract, which also requires the external lock for this non-atomic path; `buf` is a fresh `size`-byte buffer, so the ranges do not overlap.
            unsafe { ptr::copy_nonoverlapping(ptr, buf.as_mut_ptr(), size) };
            buf
        }
    }

    /// # Safety
    /// Caller must ensure `ptr` is valid for `value.len()` bytes.
    /// For sizes > 8 or misaligned pointers, the caller must hold an external lock;
    /// this falls back to a non-atomic memcpy guarded by that lock.
    pub unsafe fn store_field(
        guard: &TransferGuard<'_>,
        ptr: *mut u8,
        value: &[u8],
        ordering: Ordering,
    ) {
        let size = value.len();
        if Self::is_atomic_field_access_supported(ptr as *const u8, size) {
            // SAFETY: F4.WidthAligned — `is_atomic_field_access_supported` checked that `value.len()` is 1, 2, 4 or 8 and `ptr` is aligned to it; `ptr` is writable for that many bytes per this function's `# Safety` contract.
            unsafe { StandardAtomicAccess::store_atomic_sized_bytes(guard, ptr, value, ordering) };
        } else {
            validate_atomic_access(ptr as *const u8, false);
            // SAFETY: F10.RawMemoryAccessValid — `ptr` is writable for `size` bytes per this function's `# Safety` contract, which also requires the external lock for this non-atomic path; `value` is a shared borrow, so it cannot overlap the destination.
            unsafe { ptr::copy_nonoverlapping(value.as_ptr(), ptr, size) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[repr(align(8))]
    struct AlignedBytes<const N: usize>([u8; N]);

    #[test]
    fn test_sizes() {
        let mut data = [0u64; 2];
        let ptr = data.as_mut_ptr() as *mut u8;

        // SAFETY: F10.RawMemoryAccessValid — `ptr` points into the test's live two-word backing allocation.
        unsafe {
            StandardAtomicAccess::store_atomic_sized(
                &TransferGuard::private(),
                ptr,
                1,
                0xAA,
                Ordering::SeqCst,
            )
        };
        // SAFETY: F10.RawMemoryAccessValid — `ptr` points into the test's live two-word backing allocation.
        let first = unsafe {
            StandardAtomicAccess::load_atomic_sized(
                &TransferGuard::private(),
                ptr,
                1,
                Ordering::SeqCst,
            )
        };
        assert_eq!(first, 0xAA);
        assert_eq!(data[0] as u8, 0xAA);

        // SAFETY: F10.RawMemoryAccessValid — Offset two is within the test's live two-word backing allocation.
        let ptr2 = unsafe { ptr.add(2) };
        // SAFETY: F10.RawMemoryAccessValid — `ptr2` points into the test's live two-word backing allocation.
        unsafe {
            StandardAtomicAccess::store_atomic_sized(
                &TransferGuard::private(),
                ptr2,
                2,
                0xBBCC,
                Ordering::SeqCst,
            )
        };
        // SAFETY: F10.RawMemoryAccessValid — `ptr2` points into the test's live two-word backing allocation.
        let second = unsafe {
            StandardAtomicAccess::load_atomic_sized(
                &TransferGuard::private(),
                ptr2,
                2,
                Ordering::SeqCst,
            )
        };
        assert_eq!(second, 0xBBCC);
        let first_word = data[0].to_ne_bytes();
        assert_eq!(&first_word[2..4], &0xBBCCu16.to_ne_bytes());

        // SAFETY: F10.RawMemoryAccessValid — Offset four is within the test's live two-word backing allocation.
        let ptr4 = unsafe { ptr.add(4) };
        // SAFETY: F10.RawMemoryAccessValid — `ptr4` points into the test's live two-word backing allocation.
        unsafe {
            StandardAtomicAccess::store_atomic_sized(
                &TransferGuard::private(),
                ptr4,
                4,
                0xDEADBEEF,
                Ordering::SeqCst,
            )
        };
        // SAFETY: F10.RawMemoryAccessValid — `ptr4` points into the test's live two-word backing allocation.
        let fourth = unsafe {
            StandardAtomicAccess::load_atomic_sized(
                &TransferGuard::private(),
                ptr4,
                4,
                Ordering::SeqCst,
            )
        };
        assert_eq!(fourth, 0xDEADBEEF);
        let first_word = data[0].to_ne_bytes();
        assert_eq!(&first_word[4..8], &0xDEADBEEFu32.to_ne_bytes());

        // SAFETY: F10.RawMemoryAccessValid — Offset eight is the start of the second word in the allocation.
        let ptr8 = unsafe { ptr.add(8) };
        // SAFETY: F10.RawMemoryAccessValid — `ptr8` points into the test's live two-word backing allocation.
        unsafe {
            StandardAtomicAccess::store_atomic_sized(
                &TransferGuard::private(),
                ptr8,
                8,
                0x0123456789ABCDEF,
                Ordering::SeqCst,
            )
        };
        // SAFETY: F10.RawMemoryAccessValid — `ptr8` points into the test's live two-word backing allocation.
        let eighth = unsafe {
            StandardAtomicAccess::load_atomic_sized(
                &TransferGuard::private(),
                ptr8,
                8,
                Ordering::SeqCst,
            )
        };
        assert_eq!(eighth, 0x0123456789ABCDEF);
        assert_eq!(data[1], 0x0123456789ABCDEF);
    }

    #[test]
    fn typed_atomic_operations_cover_every_supported_width() {
        macro_rules! exercise_width {
            ($width:ty, $repr:ty, $initial:expr, $replacement:expr, $increment:expr) => {{
                let mut storage = 0u64;
                let ptr = std::ptr::from_mut(&mut storage).cast::<u8>();
                // SAFETY: F4.WidthAligned — A `u64` local supplies live storage aligned for each supported test width.
                unsafe {
                    <StandardAtomicAccess as AtomicAccess>::store_atomic::<$width>(
                        ptr,
                        $initial as $repr,
                        Ordering::SeqCst,
                    );
                }
                // SAFETY: F4.WidthAligned — The same live local remains aligned for this marker's representation.
                let loaded = unsafe {
                    <StandardAtomicAccess as AtomicAccess>::load_atomic::<$width>(
                        ptr,
                        Ordering::SeqCst,
                    )
                };
                assert_eq!(loaded, $initial as $repr);
                // SAFETY: F4.WidthAligned — The same live local remains aligned for this marker's representation.
                let compared = unsafe {
                    <StandardAtomicAccess as AtomicAccess>::compare_exchange_atomic::<$width>(
                        ptr,
                        $initial as $repr,
                        $replacement as $repr,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    )
                };
                assert_eq!(compared, Ok($initial as $repr));
                // SAFETY: F4.WidthAligned — The same live local remains aligned for this marker's representation.
                let mismatch = unsafe {
                    <StandardAtomicAccess as AtomicAccess>::compare_exchange_atomic::<$width>(
                        ptr,
                        $initial as $repr,
                        0 as $repr,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    )
                };
                assert_eq!(mismatch, Err($replacement as $repr));
                // SAFETY: F4.WidthAligned — The same live local remains aligned for this marker's representation.
                let exchanged = unsafe {
                    <StandardAtomicAccess as AtomicAccess>::exchange_atomic::<$width>(
                        ptr,
                        ($replacement + 1) as $repr,
                        Ordering::SeqCst,
                    )
                };
                assert_eq!(exchanged, $replacement as $repr);
                // SAFETY: F4.WidthAligned — The same live local remains aligned for this marker's representation.
                let added = unsafe {
                    <StandardAtomicAccess as AtomicAccess>::exchange_add_atomic::<$width>(
                        ptr,
                        $increment as $repr,
                        Ordering::SeqCst,
                    )
                };
                assert_eq!(added, ($replacement + 1) as $repr);
                // SAFETY: F4.WidthAligned — The same live local remains aligned for this marker's representation.
                let final_value = unsafe {
                    <StandardAtomicAccess as AtomicAccess>::load_atomic::<$width>(
                        ptr,
                        Ordering::SeqCst,
                    )
                };
                assert_eq!(final_value, ($replacement + 1 + $increment) as $repr);
            }};
        }

        exercise_width!(W1, u8, 10, 20, 3);
        exercise_width!(W2, u16, 100, 200, 30);
        exercise_width!(W4, u32, 1_000, 2_000, 300);
        exercise_width!(W8, u64, 10_000, 20_000, 3_000);
    }

    #[test]
    fn test_orderings() {
        let mut val = 0u64;
        let ptr = ptr::from_mut(&mut val).cast::<u8>();

        // Valid load orderings.
        for ord in [Ordering::Relaxed, Ordering::Acquire, Ordering::SeqCst] {
            // SAFETY: F4.WidthAligned — `ptr` points to the live local `u64` used by this test.
            unsafe {
                StandardAtomicAccess::load_atomic_sized(&TransferGuard::private(), ptr, 8, ord)
            };
        }

        // Valid store orderings.
        for ord in [Ordering::Relaxed, Ordering::Release, Ordering::SeqCst] {
            // SAFETY: F4.WidthAligned — `ptr` points to the live local `u64` used by this test.
            unsafe {
                StandardAtomicAccess::store_atomic_sized(&TransferGuard::private(), ptr, 8, 42, ord)
            };
        }
    }

    #[test]
    #[cfg(all(feature = "memory-validation", feature = "multithreading"))]
    #[should_panic(expected = "Invalid load ordering")]
    fn test_invalid_load_ordering() {
        let val = 0u64;
        let ptr = std::ptr::from_ref(&val).cast::<u8>();
        // SAFETY: F4.WidthAligned — `ptr` points to the live local `u64` used by this test.
        unsafe {
            StandardAtomicAccess::load_atomic_sized(
                &TransferGuard::private(),
                ptr,
                8,
                Ordering::Release,
            );
        }
    }

    #[test]
    #[cfg(all(feature = "memory-validation", feature = "multithreading"))]
    #[should_panic(expected = "Invalid store ordering")]
    fn test_invalid_store_ordering() {
        let mut val = 0u64;
        let ptr = ptr::from_mut(&mut val).cast::<u8>();
        // SAFETY: F4.WidthAligned — `ptr` points to the live local `u64` used by this test.
        unsafe {
            StandardAtomicAccess::store_atomic_sized(
                &TransferGuard::private(),
                ptr,
                8,
                42,
                Ordering::Acquire,
            );
        }
    }

    #[test]
    #[cfg(feature = "memory-validation")]
    fn test_mixed_access_validation_records_both_access_kinds() {
        let mut val = Box::new(0u64);
        let ptr = ptr::from_mut(&mut *val).cast::<u8>();
        let tracked_ptr = ptr.cast_const();
        ATOMIC_LOCATIONS.with(|locations| locations.borrow_mut().remove(&tracked_ptr));
        NON_ATOMIC_LOCATIONS.with(|locations| locations.borrow_mut().remove(&tracked_ptr));
        // SAFETY: F4.WidthAligned — `ptr` points to the live local `u64` used by this test.
        unsafe {
            StandardAtomicAccess::store_atomic_sized(
                &TransferGuard::private(),
                ptr,
                8,
                42,
                Ordering::SeqCst,
            );
            validate_atomic_access(tracked_ptr, false);
        }
        assert!(ATOMIC_LOCATIONS.with(|locations| locations.borrow().contains(&tracked_ptr)));
        assert!(NON_ATOMIC_LOCATIONS.with(|locations| locations.borrow().contains(&tracked_ptr)));
        ATOMIC_LOCATIONS.with(|locations| locations.borrow_mut().remove(&tracked_ptr));
        NON_ATOMIC_LOCATIONS.with(|locations| locations.borrow_mut().remove(&tracked_ptr));
    }

    #[test]
    #[cfg(feature = "memory-validation")]
    #[should_panic(expected = "Alignment violation")]
    fn test_validate_alignment_rejects_misaligned_pointer() {
        let data = AlignedBytes([0u8; 16]);
        // SAFETY: F10.RawMemoryAccessValid — Offset one remains within the live sixteen-byte allocation.
        let misaligned_ptr = unsafe { data.0.as_ptr().add(1) };
        crate::validate_alignment(misaligned_ptr, 4);
    }

    #[test]
    #[cfg(feature = "multithreading")]
    fn test_load_field_misaligned_falls_back_in_mt() {
        // Misaligned 8-byte load: not atomically expressible, falls back to memcpy.
        // Caller must hold an external lock; here we just verify correct data is returned.
        let mut data = AlignedBytes([0u8; 16]);
        data.0[1..9].copy_from_slice(&0x0102030405060708u64.to_ne_bytes());
        let ptr = data.0.as_ptr();
        // SAFETY: F10.RawMemoryAccessValid — offset 1 is within the 16-byte `data` array.
        let misaligned_ptr = unsafe { ptr.add(1) };
        // SAFETY: F10.RawMemoryAccessValid — bytes 1..9 lie within `data`, and this thread is its only user.
        let loaded = unsafe {
            Atomic::load_field(
                &TransferGuard::private(),
                misaligned_ptr,
                8,
                Ordering::SeqCst,
            )
        };
        assert_eq!(loaded, 0x0102030405060708u64.to_ne_bytes());
    }

    #[test]
    #[cfg(feature = "multithreading")]
    fn test_store_field_large_size_falls_back_in_mt() {
        // 3-byte store: not atomically expressible, falls back to memcpy.
        // Caller must hold an external lock; here we just verify the bytes are written.
        let mut data = [0u8; 8];
        // SAFETY: F10.RawMemoryAccessValid — `data` has 8 writable bytes, more than the 3 stored, and this thread is its only user.
        unsafe {
            Atomic::store_field(
                &TransferGuard::private(),
                data.as_mut_ptr(),
                &[1, 2, 3],
                Ordering::SeqCst,
            );
        }
        assert_eq!(&data[..3], &[1, 2, 3]);
    }

    #[test]
    #[cfg(not(feature = "multithreading"))]
    fn test_load_field_misaligned_falls_back_non_mt() {
        let mut data = AlignedBytes([0u8; 8]);
        data.0[1..5].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
        let ptr = data.0.as_ptr();
        // SAFETY: F10.RawMemoryAccessValid — offset 1 is within the 8-byte `data` array.
        let misaligned_ptr = unsafe { ptr.add(1) };
        // SAFETY: F10.RawMemoryAccessValid — bytes 1..5 lie within `data`, and this thread is its only user.
        let loaded = unsafe {
            Atomic::load_field(
                &TransferGuard::private(),
                misaligned_ptr,
                4,
                Ordering::SeqCst,
            )
        };
        assert_eq!(loaded, vec![0x11, 0x22, 0x33, 0x44]);
    }

    #[test]
    #[cfg(not(feature = "multithreading"))]
    fn test_store_field_unsupported_size_falls_back_non_mt() {
        let mut data = [0u8; 8];
        // SAFETY: F10.RawMemoryAccessValid — `data` has 8 writable bytes, more than the 3 stored, and this thread is its only user.
        unsafe {
            Atomic::store_field(
                &TransferGuard::private(),
                data.as_mut_ptr(),
                &[0xAA, 0xBB, 0xCC],
                Ordering::SeqCst,
            );
        }
        assert_eq!(&data[..3], &[0xAA, 0xBB, 0xCC]);
    }
}
