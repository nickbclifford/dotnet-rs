//! Managed pointer access.
//!
//! **Heap access contract:** For `Heap` and `CrossArenaObjectRef` origins,
//! address observation is distinct from reading, writing, copying, or atomic
//! access. `ManagedPtr::observe_address(&self) -> Option<NonNull<u8>>`,
//! used by `PointerLike::pointer`, obtains the retained payload base under the
//! shared object borrow and forms `base.wrapping_offset(displacement)` without a payload
//! slice or a bounds check. A null base or a result wrapping to zero yields
//! `None`. The raw address neither keeps the borrow/arena lease nor roots the
//! owner; it grants no right to dereference, and later access needs its own
//! owner, lifetime, bounds, alignment, synchronization, and barrier proofs.
//! Expose provenance explicitly when an address is converted to an integer for
//! later pointer reconstruction.
//!
//! Heap reads are exact-or-reject: `with_data` checks
//! a nonnegative offset and `offset.checked_add(size) <= payload_len` before forming only the requested
//! slice. Offset equal to payload length is valid for size zero; overflow or an
//! out-of-range window is rejected, never silently shortened. The unsafe
//! `try_with_data<T>(&self, size: usize, f: impl FnOnce(&[u8]) -> T) -> Option<T>`
//! returns `None` without calling `f` for a rejected heap range; it does not catch
//! callback panics.
//!
//! `Static` origins use the cached address unchecked: the caller supplies
//! range and lifetime. Not yet handled: giving them owner-checked access like the heap
//! (see docs/plans/README.md). `Transient` origins
//! share ownership, but raw observations do not retain that owner or grant access;
//! native-integer conversion and fallible Transient pointer stores are rejected.
//! `Unmanaged` retains its caller contract. These non-heap paths are not covered
//! by the heap observation/read rules.
//!
//! These rules do not govern `ObjectRef`/`ManagedPtr` serialization words, pointer
//! atomics (`AtomicPtr`), or write barriers.

use crate::{
    ByteOffset, ValidationTag,
    object::{Object, ObjectRef},
    ptr_common::PointerLike,
};
use dashmap::DashMap;
use dotnet_types::{
    TypeDescription, error::MemoryAccessError, generics::GenericLookup, resolution::MetadataArena,
};
use dotnet_utils::ManagedByteOffset;
use gc_arena::{Collect, collect::Trace, static_collect};
use std::{
    cmp::Ordering as CmpOrdering,
    fmt::{self, Debug, Formatter},
    ptr::NonNull,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU32, Ordering as AtomicOrdering},
    },
};

#[cfg(feature = "fuzzing")]
use arbitrary::Arbitrary;

pub mod cross_arena;
pub mod origin;
pub mod retained;
pub mod serde;

pub use origin::*;
pub use retained::*;

/// Reconstructs a raw pointer at an unmanaged integer address.
///
/// This is the single reconstruction primitive for address-only `Unmanaged`,
/// P/Invoke, and `Unsafe.*` boundaries. Managed origins must instead derive a
/// pointer from their provenance-carrying owner or resolver.
///
/// # Safety
///
/// For every later access through the returned pointer, the caller must prove
/// that `addr` is zero or denotes live storage with the required provenance,
/// bounds, alignment, lifetime, and synchronization. Nonzero `addr` values
/// that are later dereferenced must carry provenance previously exposed from
/// the corresponding pointer; arbitrary integers do not root allocations or
/// acquire access rights. This function validates none of those properties. It
/// must never recover a managed `ManagedPtr` origin from serialized address bits.
#[inline]
pub unsafe fn unmanaged_ptr_from_addr(addr: usize) -> *mut u8 {
    std::ptr::with_exposed_provenance_mut::<u8>(addr)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StaticMetadata {
    pub type_desc: TypeDescription,
    pub generics: GenericLookup,
    /// The owning executor for a thread-static field, or None for ordinary statics.
    pub thread_id: Option<u64>,
}

pub(crate) fn static_registry() -> &'static DashMap<u32, Arc<StaticMetadata>> {
    static REGISTRY: OnceLock<DashMap<u32, Arc<StaticMetadata>>> = OnceLock::new();
    REGISTRY.get_or_init(DashMap::new)
}

pub(crate) fn static_dedup_map() -> &'static DashMap<StaticMetadata, u32> {
    static DEDUP: OnceLock<DashMap<StaticMetadata, u32>> = OnceLock::new();
    DEDUP.get_or_init(DashMap::new)
}

pub fn reset_static_registry() {
    static_registry().clear();
    static_dedup_map().clear();
    NEXT_STATIC_ID.store(1, AtomicOrdering::SeqCst);
}

/// Forgets the serialized-pointer ids of statics declared in `arena`'s assemblies.
///
/// A serialized static pointer stores an id into this process-wide registry, and each entry
/// holds a `TypeDescription` into `arena`. The assembly loader that owns `arena` calls this when
/// it drops, before the arena is freed. Every VM holds its loader, so no VM that could still
/// decode one of these ids remains; keeping the entries would leave descriptors whose metadata is
/// gone (F9.MetadataArenaOutlivesDescriptors). A stale id fails to decode as `InvalidStaticId`.
pub fn release_static_ids(arena: &Arc<MetadataArena>) {
    let declared_in_arena =
        |metadata: &StaticMetadata| metadata.type_desc.resolution.is_owned_by(arena);
    static_dedup_map().retain(|metadata, _| !declared_in_arena(metadata));
    static_registry().retain(|_, metadata| !declared_in_arena(metadata));
}

pub(crate) static NEXT_STATIC_ID: AtomicU32 = AtomicU32::new(1);

/// Resolves live storage bases for executable managed-pointer deserialization.
///
/// Serialized FrameHome and Static origins retain only a block serial or metadata
/// handle plus an offset. Implementors must return a currently live base for
/// that handle; [`ManagedPtr::read_resolved_unchecked`] derives the resulting
/// pointer from that provenance-carrying base and the encoded offset.
pub trait ManagedPtrResolver<'gc> {
    /// Returns the live start address of static storage for `metadata`.
    fn static_storage_base(&self, metadata: &StaticMetadata) -> Option<NonNull<u8>> {
        self.static_storage_block(metadata).map(|(base, _)| base)
    }

    /// Returns the live start address and byte length of static storage for `metadata`, for
    /// range-checked access. The address must carry provenance for writes to the whole block.
    /// Resolvers that can't supply it reject every static range.
    fn static_storage_block(&self, _metadata: &StaticMetadata) -> Option<(NonNull<u8>, usize)> {
        None
    }

    /// Returns the base address and length of the block with `serial` owned by a live
    /// frame, or `None` when no live frame owns that block. Resolvers without frames
    /// reject every frame-home pointer.
    fn frame_home_block(&self, _serial: FrameHomeSerial) -> Option<(NonNull<u8>, usize)> {
        None
    }
}

/// The address of `size` bytes at `offset` in the live frame-owned block with `serial`.
///
/// This is the only way a frame-home byref becomes an accessible address: it fails with
/// [`MemoryAccessError::InvalidOrigin`] when `resolver` has no live frame with that serial (the
/// frame returned), and with [`MemoryAccessError::BoundsCheck`] when the range leaves the
/// block. The returned address derives from the block base the resolver supplies.
pub fn frame_home_window<'r, R: ManagedPtrResolver<'r> + ?Sized>(
    resolver: &R,
    serial: FrameHomeSerial,
    offset: usize,
    size: usize,
) -> Result<NonNull<u8>, MemoryAccessError> {
    let (base, len) = resolver
        .frame_home_block(serial)
        .ok_or(MemoryAccessError::InvalidOrigin)?;
    if offset.checked_add(size).is_none_or(|end| end > len) {
        return Err(MemoryAccessError::BoundsCheck { offset, size, len });
    }
    // INVARIANT: F3.StableFrameHomes; F10.FrameHomeChecked — the frame is live and `offset + size <= len`, so the
    // result stays inside the block allocation (one past its end only when `size` is zero).
    Ok(NonNull::new(base.as_ptr().wrapping_add(offset)).expect("a live home block is not at null"))
}

/// Caller-owned cache for decoded non-null Heap handles.
///
/// Implementations must own values from a GC-traced root and must discard every
/// entry after the collection cycle that can recycle serialized handle-address
/// words. Implementations must never retain an object-data pointer, storage
/// guard, or CrossArena lease: a cache hit only avoids decoding the serialized
/// Heap handle and still resolves current object storage.
///
/// This trait deliberately covers Heap handles only. FrameHome and Static storage
/// remains resolver-owned, while CrossArena decoding must acquire a fresh arena
/// lease for every traversal.
pub trait HeapManagedPtrDecodeCache<'gc> {
    /// Returns the rooted handle previously decoded from `serialized_handle`.
    fn get_heap_handle(&mut self, serialized_handle: usize) -> Option<ObjectRef<'gc>>;

    /// Retains a newly decoded non-null Heap handle under its complete wire word.
    fn insert_heap_handle(&mut self, serialized_handle: usize, owner: ObjectRef<'gc>);
}

/// A resolver for contexts that deliberately cannot deserialize FrameHome or Static
/// pointers into executable addresses.
///
/// This is suitable only when a caller accepts Heap, CrossArena, and Unmanaged
/// origins and wants FrameHome/Static origins rejected with a contextual error.
#[derive(Debug, Default, Copy, Clone)]
pub struct NoManagedPtrResolver;

impl<'gc> ManagedPtrResolver<'gc> for NoManagedPtrResolver {
    fn static_storage_base(&self, _metadata: &StaticMetadata) -> Option<NonNull<u8>> {
        None
    }
}

/// An unmanaged address that is never null. On the evaluation stack, null is
/// represented as `NativeInt(0)`, including when the wrapping offset helper
/// reaches address zero. That null result drops provenance; dereferencing an address
/// reconstructed after it requires prior provenance exposure.
#[derive(Copy, Clone, Debug, PartialEq, PartialOrd)]
pub struct UnmanagedPtr(pub NonNull<u8>);

impl UnmanagedPtr {
    /// Observes the address without exposing provenance or granting access.
    pub fn addr(self) -> usize {
        self.0.as_ptr().addr()
    }

    /// Forms a wrapping byte address, returning `None` exactly for address zero.
    ///
    /// A zero result drops provenance rather than retaining a null pointer.
    pub fn wrapping_byte_offset(self, delta: isize) -> Option<Self> {
        NonNull::new(self.0.as_ptr().wrapping_byte_offset(delta)).map(Self)
    }
}

#[cfg(feature = "fuzzing")]
impl<'a> Arbitrary<'a> for UnmanagedPtr {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let ptr_val: usize = u.arbitrary()?;
        Ok(UnmanagedPtr(
            NonNull::new(std::ptr::without_provenance_mut(ptr_val)).unwrap_or(NonNull::dangling()),
        ))
    }
}
static_collect!(UnmanagedPtr);

/// Logical managed displacement or an absolute unmanaged address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "fuzzing", derive(Arbitrary))]
pub enum PointerOffset {
    Managed(i32),
    Unmanaged(usize),
}

impl PointerOffset {
    /// Constructs an offset from a nonnegative access index and its origin.
    pub fn from_byte_offset(origin: &PointerOrigin<'_>, offset: ByteOffset) -> Self {
        if matches!(origin, PointerOrigin::Unmanaged) {
            Self::Unmanaged(offset.as_usize())
        } else {
            Self::Managed(
                i32::try_from(offset.as_usize()).expect("managed offset exceeds compact range"),
            )
        }
    }

    /// Converts to an access index only when the displacement is nonnegative.
    pub fn checked_byte_offset(self) -> Result<ByteOffset, MemoryAccessError> {
        match self {
            Self::Managed(offset) => usize::try_from(offset).map(ByteOffset::new).map_err(|_| {
                MemoryAccessError::BoundsCheck {
                    offset: 0,
                    size: 0,
                    len: 0,
                }
            }),
            Self::Unmanaged(address) => Ok(ByteOffset::new(address)),
        }
    }
}

/// Detailed information about a [`ManagedPtr`] read from memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPtrInfo<'gc> {
    /// The actual memory address being pointed to.
    pub address: Option<NonNull<u8>>,
    pub origin: PointerOrigin<'gc>,
    /// The offset from the base of the owner (an object, static storage, or a frame-home block).
    pub offset: PointerOffset,
}

#[cfg(feature = "fuzzing")]
impl<'a, 'gc> Arbitrary<'a> for ManagedPtrInfo<'gc> {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let ptr_val: usize = u.arbitrary()?;
        let origin: PointerOrigin<'gc> = u.arbitrary()?;
        let offset = if matches!(origin, PointerOrigin::Unmanaged) {
            PointerOffset::Unmanaged(u.arbitrary()?)
        } else {
            PointerOffset::Managed(u.arbitrary()?)
        };
        Ok(Self {
            address: NonNull::new(std::ptr::without_provenance_mut(ptr_val)),
            origin,
            offset,
        })
    }
}

impl<'gc> ManagedPtrInfo<'gc> {
    pub fn owner(&self) -> Option<ObjectRef<'gc>> {
        self.origin.owner()
    }
}

pub(crate) const MANAGED_PTR_MAGIC: u32 = 0x504F_494E;

const MANAGED_PTR_FLAG_PINNED: u8 = 0b0000_0001;
const MANAGED_PTR_FLAG_UNMANAGED_INLINE_OFFSET: u8 = 0b0000_0010;

/// An offset cannot be represented by the current managed-pointer form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedPtrOffsetError {
    /// Signed offset arithmetic overflowed.
    ArithmeticOverflow,
    /// The managed offset does not fit in the compact representation.
    CompactRangeExceeded,
    /// A non-unmanaged cached address wrapped to null.
    NullCachedAddress,
}

/// An ownership-preserving conversion cannot be performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedPtrOwnershipError {
    /// A native address cannot retain the transient owner.
    TransientEscapes,
}

#[derive(Clone)]
pub struct ManagedPtr<'gc> {
    pub(crate) magic: ValidationTag,
    pub(crate) _value: Option<NonNull<u8>>,
    pub(crate) origin: PointerOrigin<'gc>,
    pub(crate) inner_type: TypeDescription,
    /// Compact byte offset for managed origins; unmanaged absolute addresses are read from `_value`.
    pub(crate) offset: ManagedByteOffset,
    pub(crate) flags: u8,
    pub(crate) _marker: std::marker::PhantomData<&'gc ()>,
}

#[cfg(feature = "fuzzing")]
impl<'a, 'gc> Arbitrary<'a> for ManagedPtr<'gc> {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let ptr_val: usize = u.arbitrary()?;
        let origin: PointerOrigin<'gc> = u.arbitrary()?;
        let offset: ByteOffset = if matches!(origin, PointerOrigin::Unmanaged) {
            u.arbitrary()?
        } else {
            ByteOffset::new(u.int_in_range(0..=i32::MAX as usize)?)
        };
        let pinned: bool = u.arbitrary()?;
        let value = NonNull::new(std::ptr::without_provenance_mut(ptr_val));
        let packed_offset = Self::pack_offset(&origin, value, offset);
        let unmanaged_inline_offset = matches!(origin, PointerOrigin::Unmanaged)
            && packed_offset.as_usize() == offset.as_usize();
        Ok(Self {
            magic: ValidationTag::new(MANAGED_PTR_MAGIC as u64),
            _value: value,
            origin,
            inner_type: u.arbitrary()?,
            offset: packed_offset,
            flags: Self::with_unmanaged_inline_offset_flag(
                Self::flags_from_pinned(pinned),
                unmanaged_inline_offset,
            ),
            _marker: std::marker::PhantomData,
        })
    }
}

impl Debug for ManagedPtr<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.validate_magic();
        write!(
            f,
            "[{}] offset: {:?} (origin: {:?}, pinned: {})",
            self.inner_type.type_name(),
            self.pointer_offset(),
            self.origin,
            self.is_pinned()
        )
    }
}

impl PartialEq for ManagedPtr<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.validate_magic();
        other.validate_magic();
        self.origin == other.origin && self.pointer_offset() == other.pointer_offset()
    }
}

impl PartialOrd for ManagedPtr<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        self.validate_magic();
        other.validate_magic();

        if self.origin == other.origin
            && let (PointerOffset::Managed(a), PointerOffset::Managed(b)) =
                (self.pointer_offset(), other.pointer_offset())
        {
            return a.partial_cmp(&b);
        }
        // 1. Compare addresses (computed value)
        match (self._value, other._value) {
            (Some(a), Some(b)) => match a.as_ptr().partial_cmp(&b.as_ptr()) {
                Some(CmpOrdering::Equal) => {}
                ord => return ord,
            },
            (None, None) => {}
            (None, _) => return Some(CmpOrdering::Less),
            (_, None) => return Some(CmpOrdering::Greater),
        }

        // 2. Compare origins as tie-breaker
        match self.origin.discriminant().cmp(&other.origin.discriminant()) {
            CmpOrdering::Equal => {
                // If they are the same variant, we use offset as a tie-breaker.
                // We could compare the inner origin data, but that would require
                // implementing PartialOrd for TypeDescription, etc.
                self.offset.as_usize().partial_cmp(&other.offset.as_usize())
            }
            ord => Some(ord),
        }
    }
}

impl<'gc> ManagedPtr<'gc> {
    #[inline]
    fn flags_from_pinned(pinned: bool) -> u8 {
        if pinned { MANAGED_PTR_FLAG_PINNED } else { 0 }
    }

    #[inline]
    fn with_unmanaged_inline_offset_flag(flags: u8, enabled: bool) -> u8 {
        if enabled {
            flags | MANAGED_PTR_FLAG_UNMANAGED_INLINE_OFFSET
        } else {
            flags & !MANAGED_PTR_FLAG_UNMANAGED_INLINE_OFFSET
        }
    }

    #[inline]
    fn has_unmanaged_inline_offset(&self) -> bool {
        self.flags & MANAGED_PTR_FLAG_UNMANAGED_INLINE_OFFSET != 0
    }

    #[inline]
    fn pack_offset(
        origin: &PointerOrigin<'gc>,
        value: Option<NonNull<u8>>,
        offset: ByteOffset,
    ) -> ManagedByteOffset {
        if matches!(origin, PointerOrigin::Unmanaged) {
            // Unmanaged pointers keep compact offset when representable; otherwise `_value`
            // remains the authoritative absolute address.
            return ManagedByteOffset::try_from(offset.as_usize())
                .unwrap_or(ManagedByteOffset::ZERO);
        }

        match i32::try_from(offset.as_usize()).map(|v| ManagedByteOffset::new(v as u32)) {
            Ok(compact) => compact,
            Err(_) => {
                // For unmanaged pointers we preserve full-width absolute address in `_value`.
                // Managed origins use the nonnegative half of the signed compact range.
                let resolved = value.map(|p| p.as_ptr().addr()).unwrap_or(0);
                panic!(
                    "ManagedPtr offset exceeds compact range: offset={}, origin={:?}, value=0x{resolved:X}",
                    offset.as_usize(),
                    origin
                );
            }
        }
    }

    #[inline]
    fn unpack_offset(&self) -> ByteOffset {
        if matches!(self.origin, PointerOrigin::Unmanaged) {
            if self.has_unmanaged_inline_offset() {
                ByteOffset::new(self.offset.as_usize())
            } else {
                ByteOffset::new(self._value.map_or(0, |p| p.as_ptr().addr()))
            }
        } else {
            ByteOffset::new(self.offset.as_usize())
        }
    }

    // Read-only accessors
    pub fn origin(&self) -> &PointerOrigin<'gc> {
        &self.origin
    }
    pub fn inner_type(&self) -> TypeDescription {
        self.inner_type
    }
    pub fn is_pinned(&self) -> bool {
        self.flags & MANAGED_PTR_FLAG_PINNED != 0
    }
    pub fn pointer_offset(&self) -> PointerOffset {
        if matches!(self.origin, PointerOrigin::Unmanaged) {
            PointerOffset::Unmanaged(self.unpack_offset().as_usize())
        } else {
            PointerOffset::Managed(self.offset.as_usize() as u32 as i32)
        }
    }

    pub fn checked_byte_offset(&self) -> Result<ByteOffset, MemoryAccessError> {
        self.pointer_offset().checked_byte_offset()
    }

    pub fn byte_offset(&self) -> Result<ByteOffset, MemoryAccessError> {
        self.checked_byte_offset()
    }

    pub fn into_info(self) -> ManagedPtrInfo<'gc> {
        let offset = self.pointer_offset();
        ManagedPtrInfo {
            address: self._value,
            origin: self.origin,
            offset,
        }
    }

    pub fn with_origin(&self, origin: PointerOrigin<'gc>) -> Self {
        let mut clone = self.clone();
        if matches!(self.pointer_offset(), PointerOffset::Managed(_))
            && !matches!(origin, PointerOrigin::Unmanaged)
        {
            clone.origin = origin;
            clone.flags = Self::with_unmanaged_inline_offset_flag(clone.flags, false);
            return clone;
        }
        let byte_offset = self
            .byte_offset()
            .expect("changing to an unmanaged origin requires a nonnegative offset");
        let packed_offset = Self::pack_offset(&origin, clone._value, byte_offset);
        clone.origin = origin;
        clone.offset = packed_offset;
        clone.flags = Self::with_unmanaged_inline_offset_flag(
            clone.flags,
            matches!(clone.origin, PointerOrigin::Unmanaged)
                && packed_offset.as_usize() == byte_offset.as_usize(),
        );
        clone
    }

    pub fn with_inner_type(&self, inner_type: TypeDescription) -> Self {
        Self {
            inner_type,
            ..self.clone()
        }
    }

    pub fn owner(&self) -> Option<ObjectRef<'gc>> {
        match &self.origin {
            PointerOrigin::Heap(o) => Some(*o),
            _ => None,
        }
    }

    pub fn new_transient(
        value: Option<NonNull<u8>>,
        inner_type: TypeDescription,
        obj: Object<'gc>,
        offset: ByteOffset,
    ) -> Self {
        let origin = PointerOrigin::new_transient(obj);
        Self {
            magic: ValidationTag::new(MANAGED_PTR_MAGIC as u64),
            _value: value,
            inner_type,
            offset: Self::pack_offset(&origin, value, offset),
            origin,
            flags: 0,
            _marker: std::marker::PhantomData,
        }
    }

    pub fn new(
        value: Option<NonNull<u8>>,
        inner_type: TypeDescription,
        owner: Option<ObjectRef<'gc>>,
        pinned: bool,
        offset: Option<ByteOffset>,
    ) -> Self {
        let owner = owner.and_then(|o| if o.0.is_some() { Some(o) } else { None });
        let origin = if let Some(o) = owner {
            PointerOrigin::Heap(o)
        } else {
            PointerOrigin::Unmanaged
        };
        let offset = offset.unwrap_or_else(|| {
            if let PointerOrigin::Unmanaged = origin {
                ByteOffset::new(value.map_or(0, |p| p.as_ptr().expose_provenance()))
            } else {
                ByteOffset::new(0)
            }
        });
        let packed_offset = Self::pack_offset(&origin, value, offset);
        let unmanaged_inline_offset = matches!(origin, PointerOrigin::Unmanaged)
            && packed_offset.as_usize() == offset.as_usize();

        Self {
            magic: ValidationTag::new(MANAGED_PTR_MAGIC as u64),
            _value: value,
            inner_type,
            offset: packed_offset,
            origin,
            flags: Self::with_unmanaged_inline_offset_flag(
                Self::flags_from_pinned(pinned),
                unmanaged_inline_offset,
            ),
            _marker: std::marker::PhantomData,
        }
    }

    pub fn null() -> Self {
        Self {
            magic: ValidationTag::new(MANAGED_PTR_MAGIC as u64),
            _value: None,
            inner_type: TypeDescription::NULL,
            origin: PointerOrigin::Unmanaged,
            offset: ManagedByteOffset::ZERO,
            flags: 0,
            _marker: std::marker::PhantomData,
        }
    }

    /// Constructs a pointer from its address, offset, and origin.
    ///
    /// A Transient origin retains its shared object owner; the supplied address
    /// must refer to that owner's storage if it is to be used for access. Only
    /// null Heap origins are canonicalized to Unmanaged. Retaining an origin
    /// does not establish a range, a storage borrow, a GC root, or an arena lease.
    pub fn from_info_full(
        info: ManagedPtrInfo<'gc>,
        inner_type: TypeDescription,
        pinned: bool,
    ) -> Self {
        let mut origin = info.origin.normalize();
        let offset = info.offset;
        let value = info.address;

        if origin.is_null()
            && value.is_none()
            && matches!(
                offset,
                PointerOffset::Unmanaged(0) | PointerOffset::Managed(0)
            )
        {
            origin = PointerOrigin::Unmanaged;
        }
        let offset =
            if matches!(origin, PointerOrigin::Unmanaged) && offset == PointerOffset::Managed(0) {
                PointerOffset::Unmanaged(0)
            } else {
                offset
            };
        assert_eq!(
            matches!(origin, PointerOrigin::Unmanaged),
            matches!(offset, PointerOffset::Unmanaged(_)),
            "offset kind must match pointer origin"
        );
        let (packed_offset, unmanaged_inline_offset) = match offset {
            PointerOffset::Managed(d) => (ManagedByteOffset::new(d as u32), false),
            PointerOffset::Unmanaged(addr) => {
                let packed = Self::pack_offset(&origin, value, ByteOffset::new(addr));
                (
                    packed,
                    matches!(origin, PointerOrigin::Unmanaged) && packed.as_usize() == addr,
                )
            }
        };

        Self {
            magic: ValidationTag::new(MANAGED_PTR_MAGIC as u64),
            _value: value,
            inner_type,
            offset: packed_offset,
            origin,
            flags: Self::with_unmanaged_inline_offset_flag(
                Self::flags_from_pinned(pinned),
                unmanaged_inline_offset,
            ),
            _marker: std::marker::PhantomData,
        }
    }

    pub(crate) fn validate_magic(&self) {
        self.magic.validate(MANAGED_PTR_MAGIC as u64, "ManagedPtr");
    }

    #[inline]
    fn access_window(&self, source_len: usize, requested_size: usize) -> (usize, usize) {
        let offset = self
            .byte_offset()
            .expect("negative managed displacement is not accessible")
            .as_usize();
        let available = source_len.saturating_sub(offset);
        let to_access = std::cmp::min(requested_size, available);
        (offset, to_access)
    }

    /// Returns the initialized heap payload length without borrowing the payload.
    /// A foreign owner must still be registered. Non-heap and null origins return `None`.
    pub fn heap_payload_len(&self) -> Result<Option<usize>, MemoryAccessError> {
        Ok(match self.origin() {
            PointerOrigin::Heap(owner) => {
                owner.0.map(|handle| handle.borrow().storage.payload_len())
            }
            #[cfg(feature = "multithreading")]
            PointerOrigin::CrossArenaObjectRef(origin) => {
                let _lease = dotnet_utils::gc::try_acquire_lease_for_identity(origin.identity())
                    .ok_or(MemoryAccessError::CrossArenaViolation)?;
                // SAFETY: F1.ArenaGenerationMatch; F1.GcHandleRooted — the exact owner lease is held and the origin's root contract applies to this access.
                let ptr = unsafe { origin.object_ptr() };
                Some(ptr.as_heap_storage(|storage| storage.payload_len()))
            }
            _ => None,
        })
    }

    fn try_with_heap_data<T>(
        &self,
        size: usize,
        allow_short: bool,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        let offset = self.checked_byte_offset().ok()?.as_usize();
        match &self.origin {
            PointerOrigin::Heap(owner) => {
                let handle = owner
                    .0
                    .expect("ManagedPtr::with_data: null heap owner handle");
                let inner = handle.borrow();
                if allow_short {
                    inner.storage.with_data_up_to(offset, size, f)
                } else {
                    inner.storage.try_with_data_range(offset, size, f)
                }
            }
            #[cfg(feature = "multithreading")]
            PointerOrigin::CrossArenaObjectRef(origin) => {
                let _lease = dotnet_utils::gc::try_acquire_lease_for_identity(origin.identity())?;
                // SAFETY: F1.ArenaGenerationMatch; F1.GcHandleRooted — the exact lease is held and the origin retains the caller's rooting contract for this scoped access.
                let ptr = unsafe { origin.object_ptr() };
                if allow_short {
                    ptr.with_data_up_to(offset, size, f)
                } else {
                    ptr.try_with_data_range(offset, size, f)
                }
            }
            _ => unreachable!("heap range access requires a heap origin"),
        }
    }

    /// Attempts an exact read from a heap-backed managed pointer.
    ///
    /// For Heap and CrossArenaObjectRef origins, the requested window is checked
    /// against the actual payload length before any byte slice is formed; an
    /// invalid or overflowing window or unavailable cross-arena owner returns `None`
    /// without invoking `f`. The closure must not park at a safepoint.
    /// Other origins use the unchecked `with_data` path and return
    /// `Some` unless that behavior panics.
    ///
    /// # Safety
    /// If there is no heap owner, this method inherits `with_data`'s requirement
    /// that the cached pointer be valid for the requested range.
    pub unsafe fn try_with_data<T>(&self, size: usize, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
        self.validate_magic();
        self.checked_byte_offset().ok()?;
        match &self.origin {
            PointerOrigin::Heap(_) => self.try_with_heap_data(size, false, f),
            #[cfg(feature = "multithreading")]
            PointerOrigin::CrossArenaObjectRef(_) => self.try_with_heap_data(size, false, f),
            // Frame-home ranges are checked only through a resolver; see `with_frame_home_data`.
            PointerOrigin::FrameHome(_) => None,
            _ => {
                // SAFETY: F10.RawMemoryAccessValid — the origin is not heap-backed, so this function's `# Safety` contract supplies `with_data`'s: the cached pointer is valid for `size` bytes.
                Some(unsafe { self.with_data(size, f) })
            }
        }
    }

    /// Reads up to `max_size` bytes from a managed pointer.
    ///
    /// Heap reads explicitly clamp to the bytes remaining after the logical
    /// offset, for callers such as P/Invoke that preserve a zero-filled buffer
    /// tail. An offset beyond the payload is rejected. Other origins retain
    /// their previous behavior.
    ///
    /// # Safety
    /// If there is no heap owner, this method inherits `with_data`'s requirement
    /// that the cached pointer be valid for the requested range.
    pub unsafe fn with_data_up_to<T>(&self, max_size: usize, f: impl FnOnce(&[u8]) -> T) -> T {
        self.validate_magic();
        match &self.origin {
            PointerOrigin::Heap(_) => {
                self.try_with_heap_data(max_size, true, f)
                    .unwrap_or_else(|| {
                        panic!(
                            "ManagedPtr::with_data_up_to: heap offset {} exceeds payload extent",
                            self.byte_offset().map_or(0, |offset| offset.as_usize())
                        )
                    })
            }
            #[cfg(feature = "multithreading")]
            PointerOrigin::CrossArenaObjectRef(_) => self
                .try_with_heap_data(max_size, true, f)
                .unwrap_or_else(|| {
                    panic!(
                        "ManagedPtr::with_data_up_to: heap offset {} exceeds payload extent",
                        self.byte_offset().map_or(0, |offset| offset.as_usize())
                    )
                }),
            PointerOrigin::FrameHome(_) => {
                panic!("ManagedPtr::with_data_up_to: frame-home access requires a resolver")
            }
            _ => {
                // SAFETY: F10.RawMemoryAccessValid — the origin is not heap-backed, so this function's `# Safety` contract supplies `with_data`'s: the cached pointer is valid for `max_size` bytes.
                unsafe { self.with_data(max_size, f) }
            }
        }
    }

    /// Safely accesses the data pointed to by this ManagedPtr.
    ///
    /// Heap and cross-arena heap reads are exact: the complete requested range
    /// must fit within the actual payload extent, not allocation-pressure
    /// `size_bytes()`. Invalid offsets, size overflow, or short heap ranges panic
    /// rather than returning a truncated success. Other origins read through the
    /// cached address without a bounds check.
    ///
    /// # Safety
    /// If there is no owner, this method assumes the cached pointer is valid for at least `size` bytes.
    pub unsafe fn with_data<T>(&self, size: usize, f: impl FnOnce(&[u8]) -> T) -> T {
        self.validate_magic();
        self.checked_byte_offset()
            .expect("negative managed displacement is not accessible");
        match &self.origin {
            PointerOrigin::Heap(_) => self
                .try_with_heap_data(size, false, f)
                .unwrap_or_else(|| {
                    panic!(
                        "ManagedPtr::with_data: heap range overflow or out of bounds (offset {}, size {})",
                        self.byte_offset().map_or(0, |offset| offset.as_usize()),
                        size
                    )
                }),
            #[cfg(feature = "multithreading")]
            PointerOrigin::CrossArenaObjectRef(_) => self
                .try_with_heap_data(size, false, f)
                .unwrap_or_else(|| {
                    panic!(
                        "ManagedPtr::with_data: heap range overflow or out of bounds (offset {}, size {})",
                        self.byte_offset().map_or(0, |offset| offset.as_usize()),
                        size
                    )
                }),
            PointerOrigin::FrameHome(_) => {
                panic!("ManagedPtr::with_data: frame-home access requires a resolver")
            }
            // Transient access uses its shared owner, outside the heap payload contract.
            PointerOrigin::Transient(obj) => obj.with_data(|data| {
                let (offset, to_access) = self.access_window(data.len(), size);
                f(&data[offset..offset + to_access])
            }),
            _ => {
                // Static and Unmanaged origins: no owner to check against, so the
                // cached address is used directly.
                let ptr = self._value.expect("ManagedPtr::with_data: null pointer");
                // SAFETY: F10.RawMemoryAccessValid — the origin has no owner to check, so
                // this relies on the `# Safety` contract: the caller guarantees `ptr` is
                // valid for `size` bytes for the duration of `f`.
                let slice = unsafe { NonNull::slice_from_raw_parts(ptr, size).as_ref() };
                f(slice)
            }
        }
    }

    /// Reads `size` bytes at this frame-home pointer once `resolver` confirms that its frame
    /// is live and the range lies inside the frame's home block.
    ///
    /// # Safety
    /// `f` must not write to the frame's home block while it holds the slice.
    ///
    /// # Panics
    /// If the origin is not [`PointerOrigin::FrameHome`].
    pub unsafe fn with_frame_home_data<'r, T, R: ManagedPtrResolver<'r> + ?Sized>(
        &self,
        resolver: &R,
        size: usize,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, MemoryAccessError> {
        self.validate_magic();
        let PointerOrigin::FrameHome(serial) = self.origin else {
            panic!("ManagedPtr::with_frame_home_data: not a frame-home pointer");
        };
        let address = frame_home_window(
            resolver,
            serial,
            self.checked_byte_offset()?.as_usize(),
            size,
        )?;
        // SAFETY: F10.FrameHomeChecked — `frame_home_window` found the live frame and checked
        // that `size` bytes at `address` lie inside its home block; this function's `# Safety`
        // contract excludes writes to the block while the slice lives.
        let slice = unsafe { NonNull::slice_from_raw_parts(address, size).as_ref() };
        Ok(f(slice))
    }

    /// A byref to `offset` in the home block of the frame with `serial`; `address` is that
    /// location while the frame is live.
    pub fn new_frame_home(
        address: NonNull<u8>,
        inner_type: TypeDescription,
        serial: FrameHomeSerial,
        offset: ByteOffset,
        pinned: bool,
    ) -> Self {
        let origin = PointerOrigin::FrameHome(serial);
        Self {
            magic: ValidationTag::new(MANAGED_PTR_MAGIC as u64),
            _value: Some(address),
            inner_type,
            offset: Self::pack_offset(&origin, Some(address), offset),
            origin,
            flags: Self::flags_from_pinned(pinned),
            _marker: std::marker::PhantomData,
        }
    }

    pub fn new_static(
        value: Option<NonNull<u8>>,
        inner_type: TypeDescription,
        type_desc: TypeDescription,
        generics: GenericLookup,
        pinned: bool,
        offset: ByteOffset,
    ) -> Self {
        Self::new_static_for_thread(value, inner_type, type_desc, generics, None, pinned, offset)
    }

    pub fn new_static_for_thread(
        value: Option<NonNull<u8>>,
        inner_type: TypeDescription,
        type_desc: TypeDescription,
        generics: GenericLookup,
        thread_id: Option<u64>,
        pinned: bool,
        offset: ByteOffset,
    ) -> Self {
        let origin = PointerOrigin::Static(Arc::new(StaticMetadata {
            type_desc,
            generics,
            thread_id,
        }));
        Self {
            magic: ValidationTag::new(MANAGED_PTR_MAGIC as u64),
            _value: value,
            inner_type,
            offset: Self::pack_offset(&origin, value, offset),
            origin,
            flags: Self::flags_from_pinned(pinned),
            _marker: std::marker::PhantomData,
        }
    }

    /// Forms a wrapping address without granting any access to it.
    ///
    /// Managed displacements must fit the signed 32-bit representation. Unmanaged
    /// offsets wrap at native width; a cached address wrapping to zero becomes
    /// explicit null and loses its provenance. Offsetting a canonical unmanaged
    /// null reconstructs the resulting address using exposed provenance; other
    /// missing cached addresses remain missing (heap origins can resolve theirs
    /// from their owner).
    pub fn checked_offset(mut self, bytes: isize) -> Result<Self, ManagedPtrOffsetError> {
        let unmanaged = matches!(self.origin, PointerOrigin::Unmanaged);
        let current_offset = if unmanaged {
            self.unpack_offset().as_usize()
        } else {
            0
        };
        if unmanaged && self._value.is_none() && current_offset == 0 && bytes == 0 {
            return Ok(self);
        }
        let (new_offset, packed_offset) = if unmanaged {
            let address = current_offset.wrapping_add_signed(bytes);
            (
                address,
                Self::pack_offset(&self.origin, self._value, ByteOffset::new(address)),
            )
        } else {
            let current = self.offset.as_usize() as u32 as i32 as i64;
            let result = current
                .checked_add(bytes as i64)
                .ok_or(ManagedPtrOffsetError::ArithmeticOverflow)?;
            let displacement =
                i32::try_from(result).map_err(|_| ManagedPtrOffsetError::CompactRangeExceeded)?;
            (0, ManagedByteOffset::new(displacement as u32))
        };

        let address = if unmanaged && self._value.is_none() && current_offset == 0 {
            // A canonical null has no provenance to retain. Reconstruct nonzero
            // results through the exposed-provenance boundary instead.
            Some(NonNull::new(std::ptr::with_exposed_provenance_mut(
                new_offset,
            )))
        } else {
            self._value
                .map(|p| NonNull::new(p.as_ptr().wrapping_offset(bytes)))
        };
        if matches!(address, Some(None)) {
            if !unmanaged {
                return Err(ManagedPtrOffsetError::NullCachedAddress);
            }
            self._value = None;
            self.offset = ManagedByteOffset::ZERO;
            self.flags = Self::with_unmanaged_inline_offset_flag(self.flags, true);
            return Ok(self);
        }

        self.flags = Self::with_unmanaged_inline_offset_flag(
            self.flags,
            unmanaged && packed_offset.as_usize() == new_offset,
        );
        self.offset = packed_offset;
        self._value = address.flatten();
        Ok(self)
    }

    /// # Safety
    ///
    /// This performs a raw pointer offset using wrapping arithmetic, so creating the intermediate
    /// pointer value is UB-free even if it leaves allocation bounds. However, callers must ensure
    /// the resulting `ManagedPtr` is only used in ways that are valid for the same allocation
    /// provenance as the original pointer (for example, any eventual dereference must be in
    /// bounds and properly aligned for the accessed type).
    pub unsafe fn offset(self, bytes: isize) -> Self {
        let current_offset = self.pointer_offset();
        let origin = self.origin.clone();
        let value = self._value;
        self.checked_offset(bytes).unwrap_or_else(|error| match error {
            ManagedPtrOffsetError::ArithmeticOverflow => panic!("ManagedPtr::offset overflow"),
            ManagedPtrOffsetError::CompactRangeExceeded => {
                let result = format!("{current_offset:?} + {bytes}");
                let resolved = value.map(|p| p.as_ptr().addr()).unwrap_or(0);
                panic!(
                    "ManagedPtr offset exceeds compact range: offset={}, origin={:?}, value=0x{resolved:X}",
                    result, origin
                );
            }
            ManagedPtrOffsetError::NullCachedAddress => {
                panic!("ManagedPtr::offset produced null pointer")
            }
        })
    }

    /// Returns true if this ManagedPtr represents a null pointer.
    /// A null pointer has no owner, no frame-home origin, and zero offset.
    pub fn is_null(&self) -> bool {
        self.validate_magic();
        // A canonical null ManagedPtr MUST have origin Unmanaged, offset 0, AND no cached address.
        // We also check for non-canonical nulls (like Heap(None)) for robustness.
        match &self.origin {
            PointerOrigin::Unmanaged => self._value.is_none(),
            PointerOrigin::Heap(o) => o.0.is_none(),
            _ => false,
        }
    }
}

// SAFETY: F5.TracesEveryGcRef — `origin` is the only field that can hold a GC reference, and `trace` visits it; the cached address, type and offset fields hold none.
unsafe impl<'gc> Collect<'gc> for ManagedPtr<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.origin.trace(cc);
    }
}

// Wrapping address formation is observation only, not a bounds check or access right.
fn observed_address(base: *const u8, offset: isize) -> Option<NonNull<u8>> {
    if base.is_null() {
        return None;
    }
    NonNull::new(base.wrapping_offset(offset).cast_mut())
}

impl<'gc> ManagedPtr<'gc> {
    /// Observes a heap address without forming a payload slice or checking bounds.
    ///
    /// Wrapping formation is observation only, not an access check or permission
    /// to dereference. The returned address retains allocation provenance only;
    /// it neither roots the owner nor retains a borrow, arena lease, or lock.
    /// Other origins return their cached value.
    /// A Transient address does not retain its shared owner.
    pub fn observe_address(&self) -> Option<NonNull<u8>> {
        self.validate_magic();
        let base = match &self.origin {
            PointerOrigin::Heap(owner) => {
                let handle = owner.0?;
                handle.borrow().storage.observe_payload_base()
            }
            #[cfg(feature = "multithreading")]
            PointerOrigin::CrossArenaObjectRef(origin) => {
                let _lease = dotnet_utils::gc::try_acquire_lease_for_identity(origin.identity())?;
                // SAFETY: F1.ArenaGenerationMatch; F1.GcHandleRooted — the exact lease is held and the origin retains the caller's rooting contract for this scoped access.
                let ptr = unsafe { origin.object_ptr() };
                ptr.as_heap_storage(|storage| storage.observe_payload_base())
            }
            _ => return self._value,
        };
        observed_address(base, self.offset.as_usize() as u32 as i32 as isize)
    }

    /// Observes an address for conversion to a representation that cannot retain an owner.
    ///
    /// Transient origins are rejected even if their cached address is null. Other
    /// origins have exactly the observation and access limitations of
    /// [`Self::observe_address`]; the returned pointer does not retain a root or guard.
    pub fn try_observe_address(&self) -> Result<Option<NonNull<u8>>, ManagedPtrOwnershipError> {
        if matches!(self.origin(), PointerOrigin::Transient(_)) {
            Err(ManagedPtrOwnershipError::TransientEscapes)
        } else {
            Ok(self.observe_address())
        }
    }
}

impl<'gc> PointerLike for ManagedPtr<'gc> {
    #[inline]
    fn pointer(&self) -> Option<NonNull<u8>> {
        self.validate_magic();
        match &self.origin {
            PointerOrigin::Heap(_) => self.observe_address(),
            #[cfg(feature = "multithreading")]
            PointerOrigin::CrossArenaObjectRef(_) => self.observe_address(),
            // Non-heap origins return their cached address. A Transient address alone
            // does not retain its shared owner.
            _ => self._value,
        }
    }
}

#[cfg(test)]
mod tests;
