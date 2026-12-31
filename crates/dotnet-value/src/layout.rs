use crate::{object::ObjectRef, pointer::ManagedPtr};
use dotnet_types::TypeDescription;
use dotnet_utils::sync::Arc;
use gc_arena::{Collect, collect::Trace};
use hashbrown::{Equivalent, HashMap};
use smallvec::SmallVec;
use std::{
    hash::{Hash, Hasher},
    marker::PhantomData,
    ops::Range,
    sync::LazyLock,
};

pub trait HasLayout {
    fn size(&self) -> crate::ByteOffset;
}

#[derive(Clone, Debug, PartialEq)]
pub enum LayoutManager {
    Field(FieldLayoutManager),
    Array(ArrayLayoutManager),
    Scalar(Scalar),
}
/// The layout of a heap object's own storage, as memory checks need it after the object's lock
/// is released. An object shares its field layout here; copying it would clone the field map on
/// every heap read and write.
#[derive(Clone, Debug, PartialEq)]
pub enum OwnerLayout {
    Field(Arc<FieldLayoutManager>),
    Array(ArrayLayoutManager),
}

impl OwnerLayout {
    #[must_use]
    pub fn as_layout_ref(&self) -> LayoutRef<'_> {
        match self {
            OwnerLayout::Field(f) => LayoutRef::Field(f),
            OwnerLayout::Array(a) => LayoutRef::Array(a),
        }
    }
}

/// A borrowed layout of any kind, so checks can walk a [`LayoutManager`] and an [`OwnerLayout`]
/// through the same code.
#[derive(Clone, Copy, Debug)]
pub enum LayoutRef<'a> {
    Field(&'a FieldLayoutManager),
    Array(&'a ArrayLayoutManager),
    Scalar(&'a Scalar),
}

impl<'a> From<&'a LayoutManager> for LayoutRef<'a> {
    fn from(layout: &'a LayoutManager) -> Self {
        match layout {
            LayoutManager::Field(f) => LayoutRef::Field(f),
            LayoutManager::Array(a) => LayoutRef::Array(a),
            LayoutManager::Scalar(s) => LayoutRef::Scalar(s),
        }
    }
}

impl HasLayout for LayoutManager {
    fn size(&self) -> crate::ByteOffset {
        match self {
            LayoutManager::Field(f) => f.size(),
            LayoutManager::Array(a) => a.size(),
            LayoutManager::Scalar(s) => s.size(),
        }
    }
}
impl From<FieldLayoutManager> for LayoutManager {
    fn from(f: FieldLayoutManager) -> Self {
        Self::Field(f)
    }
}
impl From<ArrayLayoutManager> for LayoutManager {
    fn from(a: ArrayLayoutManager) -> Self {
        Self::Array(a)
    }
}
impl From<Scalar> for LayoutManager {
    fn from(s: Scalar) -> Self {
        Self::Scalar(s)
    }
}

impl LayoutRef<'_> {
    /// Visit the full slots intersecting a byte range, including a slot that
    /// starts before the range. Offsets are relative to this layout's base.
    pub fn try_for_each_reference<E>(
        self,
        range: Range<usize>,
        mut visit: impl FnMut(usize, &Scalar) -> Result<(), E>,
    ) -> Result<(), E> {
        if range.is_empty() {
            return Ok(());
        }
        self.walk_references(0, &range, &mut visit)
    }

    fn walk_references<E>(
        self,
        base: usize,
        range: &Range<usize>,
        visit: &mut impl FnMut(usize, &Scalar) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::Scalar(kind @ (Scalar::ObjectRef | Scalar::ManagedPtr)) => {
                if base < range.end && base + kind.size_const() > range.start {
                    visit(base, kind)?;
                }
            }
            Self::Scalar(_) => {}
            Self::Field(fields) => {
                for field in fields.fields.values() {
                    let start = base + field.position.as_usize();
                    if start < range.end && start + field.layout.size().as_usize() > range.start {
                        Self::from(field.layout.as_ref()).walk_references(start, range, visit)?;
                    }
                }
            }
            Self::Array(array) => {
                let width = array.element_layout.size().as_usize();
                if width == 0 || !array.element_layout.is_or_contains_refs() {
                    return Ok(());
                }
                let first = range.start.saturating_sub(base) / width;
                let end = range
                    .end
                    .saturating_sub(base)
                    .div_ceil(width)
                    .min(array.length);
                for i in first..end {
                    Self::from(array.element_layout.as_ref()).walk_references(
                        base + width * i,
                        range,
                        visit,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn has_reference_at(self, offset: usize, expected: &Scalar) -> bool {
        self.try_for_each_reference(offset..offset.saturating_add(1), |start, kind| {
            if start == offset && kind == expected {
                Err(())
            } else {
                Ok(())
            }
        })
        .is_err()
    }

    pub fn overlaps_reference(self, range: Range<usize>) -> bool {
        self.try_for_each_reference(range, |_, _| Err(())).is_err()
    }
}

impl LayoutManager {
    pub fn visit_managed_ptrs(
        &self,
        offset: crate::ByteOffset,
        visitor: &mut dyn FnMut(crate::ByteOffset),
    ) {
        match self {
            Self::Scalar(Scalar::ManagedPtr) => visitor(offset),
            Self::Field(flm) => {
                for field in flm.fields.values() {
                    field.layout.visit_managed_ptrs(
                        offset.checked_add(field.position).expect(
                            "field offsets stay within usize range for any real object layout",
                        ),
                        visitor,
                    );
                }
            }
            Self::Array(alm) => {
                let elem_size = alm.element_layout.size();
                for i in 0..alm.length {
                    alm.element_layout.visit_managed_ptrs(
                        offset
                            .checked_add(elem_size.checked_mul(i).expect(
                                "array byte size stays within usize range for any real array",
                            ))
                            .expect(
                                "array element offsets stay within usize range for any real array",
                            ),
                        visitor,
                    );
                }
            }
            _ => {}
        }
    }

    pub fn is_gc_ptr(&self) -> bool {
        matches!(
            self,
            LayoutManager::Scalar(Scalar::ObjectRef) | LayoutManager::Scalar(Scalar::ManagedPtr)
        )
    }

    pub fn is_or_contains_refs(&self) -> bool {
        match self {
            LayoutManager::Field(f) => f.fields.values().any(|f| f.layout.is_or_contains_refs()),
            LayoutManager::Array(a) => a.element_layout.is_or_contains_refs(),
            LayoutManager::Scalar(Scalar::ObjectRef)
            | LayoutManager::Scalar(Scalar::ManagedPtr) => true,
            _ => false,
        }
    }

    pub fn has_managed_ptrs(&self) -> bool {
        match self {
            LayoutManager::Field(f) => f.has_ref_fields,
            LayoutManager::Array(a) => a.element_layout.has_managed_ptrs(),
            LayoutManager::Scalar(Scalar::ManagedPtr) => true,
            _ => false,
        }
    }

    pub fn alignment(&self) -> usize {
        match self {
            LayoutManager::Field(f) => f.alignment,
            LayoutManager::Array(a) => a.element_layout.alignment(),
            LayoutManager::Scalar(s) => s.alignment(),
        }
    }

    /// # Safety
    /// The block must contain live reference encodings at this layout's slots.
    unsafe fn trace<'gc, Tr: Trace<'gc>>(&self, storage: TracedBlock<'_>, cc: &mut Tr) {
        match self {
            Self::Scalar(Scalar::ObjectRef) => {
                // SAFETY: F2.DescriptorMatchesEcmaLayout — the scalar occupies this entire slot.
                let bytes =
                    unsafe { storage.slot::<{ ObjectRef::SIZE }>(0) }.expect("missing ObjectRef");
                // SAFETY: F1.GcHandleRooted — the caller supplies a live encoded reference.
                unsafe { ObjectRef::read_unchecked(bytes) }.trace(cc);
            }
            Self::Scalar(Scalar::ManagedPtr) => {
                // SAFETY: F2.DescriptorMatchesEcmaLayout — all words belong to this managed pointer.
                let bytes =
                    unsafe { storage.slot::<{ ManagedPtr::SIZE }>(0) }.expect("missing ManagedPtr");
                // SAFETY: F1.GcHandleRooted — the caller supplies a live encoded origin.
                let info = unsafe { ManagedPtr::read_metadata_unchecked(bytes) }
                    .expect("LayoutManager::trace: failed to read ManagedPtr");
                info.origin.trace(cc);
            }
            // SAFETY: F2.DescriptorMatchesEcmaLayout — the caller matched this block to its fields.
            Self::Field(f) => unsafe { f.trace(storage, cc) },
            // SAFETY: F2.DescriptorMatchesEcmaLayout — the block contains the repeated element layout.
            Self::Array(a) if a.element_layout.is_or_contains_refs() => unsafe {
                a.trace(storage, cc)
            },
            _ => {}
        }
    }
}

/// Storage the collector may inspect while native code writes to other fields.
/// Only `slot` borrows payload bytes.
#[derive(Clone, Copy)]
pub struct TracedBlock<'a> {
    base: *const u8,
    len: usize,
    _owner: PhantomData<&'a ()>,
}

impl<'a> TracedBlock<'a> {
    /// # Safety
    /// The allocation must remain live and stable for `len` bytes throughout
    /// `'a`. Its reference slots must be initialized and free of writes for `'a`.
    pub unsafe fn new(base: *const u8, len: usize) -> Self {
        Self {
            base,
            len,
            _owner: PhantomData,
        }
    }

    fn at_offset(self, offset: usize) -> Self {
        let len = self
            .len
            .checked_sub(offset)
            .expect("element outside traced storage");
        Self {
            base: self.base.wrapping_add(offset),
            len,
            _owner: PhantomData,
        }
    }

    /// # Safety
    /// The layout must identify the requested bytes as one reference slot.
    unsafe fn slot<const N: usize>(self, offset: usize) -> Option<&'a [u8; N]> {
        if offset > self.len.checked_sub(N)? {
            return None;
        }
        // SAFETY: F10.RawMemoryAccessValid — the range fits and the caller
        // identified these N stable bytes as a slot. Byte arrays need no alignment.
        Some(unsafe { &*self.base.wrapping_add(offset).cast::<[u8; N]>() })
    }
}

impl ArrayLayoutManager {
    /// # Safety
    /// The block must hold valid encodings for the array's live references.
    pub(crate) unsafe fn trace<'gc, Tr: Trace<'gc>>(&self, storage: TracedBlock<'_>, cc: &mut Tr) {
        if matches!(
            self.element_layout.as_ref(),
            LayoutManager::Scalar(Scalar::ObjectRef)
        ) {
            for i in 0..self.length {
                // SAFETY: F2.DescriptorMatchesEcmaLayout — each element is a single reference slot.
                let slot = unsafe { storage.slot::<{ ObjectRef::SIZE }>(i * ObjectRef::SIZE) }
                    .expect("missing array reference");
                // SAFETY: F1.GcHandleRooted — this element contains a live serialized handle.
                unsafe { ObjectRef::read_unchecked(slot) }.trace(cc);
            }
        } else {
            let width = self.element_layout.size().as_usize();
            for i in 0..self.length {
                let element = storage.at_offset(i * width);
                // SAFETY: F2.DescriptorMatchesEcmaLayout — the array repeats this layout at each stride.
                unsafe { self.element_layout.trace(element, cc) };
            }
        }
    }
}

pub const fn align_up(value: usize, align: usize) -> usize {
    let misalignment = value % align;
    if misalignment == 0 {
        value
    } else {
        value + align - misalignment
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldLayout {
    pub position: crate::ByteOffset,
    pub layout: Arc<LayoutManager>,
}

impl FieldLayout {
    /// A named access to an inline array's sole field addresses element zero.
    /// Ordinary CLI array fields store an ObjectRef, never an inline Array.
    pub fn declared_layout(&self) -> &LayoutManager {
        match self.layout.as_ref() {
            LayoutManager::Array(array) => &array.element_layout,
            layout => layout,
        }
    }

    pub fn as_range(&self) -> Range<usize> {
        self.position.as_usize()
            ..self.position.as_usize() + self.declared_layout().size().as_usize()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FieldKeyRef<'a> {
    pub owner: &'a TypeDescription,
    pub name: &'a str,
}

impl PartialEq for FieldKeyRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.owner == other.owner && self.name == other.name
    }
}

impl Eq for FieldKeyRef<'_> {}

impl Hash for FieldKeyRef<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.owner.hash(state);
        self.name.hash(state);
    }
}

impl Equivalent<FieldKey> for FieldKeyRef<'_> {
    fn equivalent(&self, key: &FieldKey) -> bool {
        key.owner == *self.owner && key.name == self.name
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FieldKey {
    pub owner: TypeDescription,
    pub name: String,
}

impl std::fmt::Display for FieldKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name)
    }
}

static TRACE_GC_PTR_READ: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DOTNET_TRACE_GC_PTR_READ").is_ok());

#[derive(Clone, Debug, PartialEq, Default)]
pub struct GcDesc {
    /// Raw bitmap words where each bit marks an aligned ObjectRef slot by index.
    /// Bit i in word n corresponds to slot index `n * usize::BITS + i`.
    pub bitmap: SmallVec<[usize; 2]>,
    pub unaligned_offsets: SmallVec<[usize; 2]>,
}

impl GcDesc {
    const BITS_PER_WORD: usize = usize::BITS as usize;

    pub fn for_each_word_index(&self, mut f: impl FnMut(usize)) {
        for (bitmap_word_index, bitmap_word) in self.bitmap.iter().copied().enumerate() {
            let mut remaining_bits = bitmap_word;

            while remaining_bits != 0 {
                let bit_index = remaining_bits.trailing_zeros() as usize;
                let word_index = bitmap_word_index * Self::BITS_PER_WORD + bit_index;
                f(word_index);
                remaining_bits &= remaining_bits - 1;
            }
        }
    }

    pub fn set(&mut self, word_index: usize) {
        let bitmap_word_index = word_index / Self::BITS_PER_WORD;
        let bit_index = word_index % Self::BITS_PER_WORD;

        if bitmap_word_index >= self.bitmap.len() {
            self.bitmap.resize(bitmap_word_index + 1, 0);
        }

        self.bitmap[bitmap_word_index] |= 1usize << bit_index;
    }

    pub fn set_offset(&mut self, byte_offset: usize) {
        let ptr_size = ObjectRef::SIZE;
        if byte_offset.is_multiple_of(ptr_size) {
            self.set(byte_offset / ptr_size);
            return;
        }

        if !self.unaligned_offsets.contains(&byte_offset) {
            self.unaligned_offsets.push(byte_offset);
            self.unaligned_offsets.sort_unstable();
        }
    }

    pub fn merge(&mut self, other: &GcDesc) {
        if other.bitmap.len() > self.bitmap.len() {
            self.bitmap.resize(other.bitmap.len(), 0);
        }

        for (index, other_word) in other.bitmap.iter().copied().enumerate() {
            self.bitmap[index] |= other_word;
        }

        for offset in &other.unaligned_offsets {
            if !self.unaligned_offsets.contains(offset) {
                self.unaligned_offsets.push(*offset);
            }
        }
        self.unaligned_offsets.sort_unstable();
    }

    /// # Safety
    /// Every marked slot must contain a live serialized ObjectRef.
    unsafe fn trace<'gc, Tr: Trace<'gc>>(&self, storage: TracedBlock<'_>, cc: &mut Tr) {
        self.for_each_word_index(|word_index| {
            let offset = word_index * ObjectRef::SIZE;
            // SAFETY: F2.DescriptorMatchesEcmaLayout — the bitmap selects an ObjectRef.
            if let Some(bytes) = unsafe { storage.slot::<{ ObjectRef::SIZE }>(offset) } {
                if *TRACE_GC_PTR_READ {
                    eprintln!(
                        "[GC] trace word_idx={} offset={} raw=0x{:016X} storage_len={}",
                        word_index,
                        offset,
                        usize::from_ne_bytes(*bytes),
                        storage.len
                    );
                }
                // SAFETY: F1.GcHandleRooted — this slot contains a live serialized handle.
                unsafe { ObjectRef::read_unchecked(bytes) }.trace(cc);
            }
        });

        for &offset in &self.unaligned_offsets {
            // SAFETY: F2.DescriptorMatchesEcmaLayout — this slot holds an unaligned ObjectRef.
            if let Some(bytes) = unsafe { storage.slot::<{ ObjectRef::SIZE }>(offset) } {
                // SAFETY: F1.GcHandleRooted — read_unchecked accepts an unaligned handle.
                unsafe { ObjectRef::read_unchecked(bytes) }.trace(cc);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldLayoutManager {
    pub fields: HashMap<FieldKey, FieldLayout>,
    pub total_size: usize,
    pub alignment: usize,
    pub gc_desc: GcDesc,
    pub has_ref_fields: bool,
}

impl HasLayout for FieldLayoutManager {
    fn size(&self) -> crate::ByteOffset {
        crate::ByteOffset::new(self.total_size)
    }
}

impl FieldLayoutManager {
    pub fn visit_managed_ptrs(
        &self,
        offset: crate::ByteOffset,
        visitor: &mut dyn FnMut(crate::ByteOffset),
    ) {
        for field in self.fields.values() {
            field
                .layout
                .visit_managed_ptrs(offset + field.position, visitor);
        }
    }

    /// # Safety
    /// The block must match this layout and contain valid encodings of live
    /// references. Only the reference slots must remain free of concurrent writes.
    pub unsafe fn trace<'gc, Tr: Trace<'gc>>(&self, storage: TracedBlock<'_>, cc: &mut Tr) {
        // SAFETY: F2.DescriptorMatchesEcmaLayout — the bitmap describes this block's ObjectRefs.
        unsafe { self.gc_desc.trace(storage, cc) };

        if self.has_ref_fields {
            self.visit_managed_ptrs(crate::ByteOffset::new(0), &mut |offset| {
                // SAFETY: F2.DescriptorMatchesEcmaLayout — the layout visitor selected a byref slot.
                let slot = unsafe { storage.slot::<{ ManagedPtr::SIZE }>(offset.as_usize()) };
                if let Some(bytes) = slot {
                    // SAFETY: F1.GcHandleRooted — the origin is live. Metadata decoding does
                    // not reconstruct an executable address for a frame home or static.
                    let info = unsafe { ManagedPtr::read_metadata_unchecked(bytes) }
                        .expect("FieldLayoutManager::trace: failed to read ManagedPtr");
                    info.origin.trace(cc);
                }
            });
        }
    }

    pub fn has_ref_fields(&self) -> bool {
        self.has_ref_fields
    }

    /// Get a field's layout by owner and name
    pub fn get_field(&self, owner: TypeDescription, name: &str) -> Option<&FieldLayout> {
        self.fields.get(&FieldKeyRef {
            owner: &owner,
            name,
        })
    }

    /// Get a field's layout by name, searching through all types
    /// This is a fallback for cases where we don't know the exact owner
    pub fn get_field_by_name(&self, name: &str) -> Option<&FieldLayout> {
        self.fields
            .iter()
            .find(|(k, _)| k.name == name)
            .map(|(_, v)| v)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ArrayLayoutManager {
    pub element_layout: Arc<LayoutManager>,
    pub length: usize,
}

impl HasLayout for ArrayLayoutManager {
    fn size(&self) -> crate::ByteOffset {
        self.element_layout.size() * self.length
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    ObjectRef,
    ManagedPtr,
    Int8,
    UInt8,
    Int16,
    UInt16,
    Int32,
    Int64,
    NativeInt,
    Float32,
    Float64,
}

impl HasLayout for Scalar {
    fn size(&self) -> crate::ByteOffset {
        crate::ByteOffset::new(self.size_const())
    }
}

impl Scalar {
    /// Const-compatible version of size calculation.
    /// Use this when you need compile-time size evaluation.
    pub const fn size_const(&self) -> usize {
        match self {
            Scalar::Int8 | Scalar::UInt8 => 1,
            Scalar::Int16 | Scalar::UInt16 => 2,
            Scalar::Int32 => 4,
            Scalar::Int64 => 8,
            Scalar::ObjectRef | Scalar::NativeInt => ObjectRef::SIZE,
            // ManagedPtr is stored as (ObjectRef, Offset, Checksum) to eliminate side-tables
            Scalar::ManagedPtr => ManagedPtr::SIZE,
            Scalar::Float32 => 4,
            Scalar::Float64 => 8,
        }
    }

    /// Const-compatible version of alignment calculation.
    pub const fn alignment_const(&self) -> usize {
        match self {
            Scalar::ManagedPtr => ObjectRef::SIZE,
            _ => self.size_const(),
        }
    }

    pub fn alignment(&self) -> usize {
        self.alignment_const()
    }
}

mod sealed {
    pub trait Sealed {}
}

/// Built-in types that can be read/written to field storage.
/// Raw byte decoding requires a representation proof:
/// ```compile_fail,E0133
/// use dotnet_value::{ObjectRef, layout::FieldType};
/// let value = <ObjectRef<'static> as FieldType>::read_from(&[0; 8]);
/// ```
/// Implementations are sealed:
/// ```compile_fail,E0277
/// use dotnet_value::layout::{FieldType, Scalar};
/// struct Forged;
/// impl FieldType for Forged {
///     const SCALAR: Scalar = Scalar::ObjectRef;
///     unsafe fn read_from(_: &[u8]) -> Self { Self }
///     fn write_to(&self, _: &mut [u8]) {}
/// }
/// ```
pub trait FieldType: Sized + sealed::Sealed {
    const SCALAR: Scalar;
    /// # Safety
    /// Bytes must contain a valid serialized value of this type, with reference
    /// owners alive for the returned value's lifetime.
    unsafe fn read_from(bytes: &[u8]) -> Self;
    fn write_to(&self, bytes: &mut [u8]);
}

/// A field type whose serialized bytes can be decoded for any bit pattern.
pub trait PrimitiveFieldType: FieldType {}

/// A field type whose serialized bytes may carry a GC reference or pointer origin.
pub trait ReferenceFieldType: FieldType {}

macro_rules! impl_scalar_field_type {
    ($type:ty, $scalar:expr) => {
        impl sealed::Sealed for $type {}
        impl PrimitiveFieldType for $type {}
        impl FieldType for $type {
            const SCALAR: Scalar = $scalar;
            unsafe fn read_from(bytes: &[u8]) -> Self {
                let size = std::mem::size_of::<Self>();
                let mut buf = [0u8; std::mem::size_of::<Self>()];
                buf.copy_from_slice(&bytes[..size]);
                <$type>::from_le_bytes(buf)
            }
            fn write_to(&self, bytes: &mut [u8]) {
                let size = std::mem::size_of::<Self>();
                bytes[..size].copy_from_slice(&self.to_le_bytes());
            }
        }
    };
}

impl_scalar_field_type!(i8, Scalar::Int8);
impl_scalar_field_type!(u8, Scalar::UInt8);
impl_scalar_field_type!(i16, Scalar::Int16);
impl_scalar_field_type!(u16, Scalar::UInt16);
impl_scalar_field_type!(i32, Scalar::Int32);
impl_scalar_field_type!(u32, Scalar::Int32); // u32 uses Int32 layout
impl_scalar_field_type!(i64, Scalar::Int64);
impl_scalar_field_type!(u64, Scalar::Int64); // u64 uses Int64 layout
impl_scalar_field_type!(f32, Scalar::Float32);
impl_scalar_field_type!(f64, Scalar::Float64);
impl_scalar_field_type!(isize, Scalar::NativeInt);
impl_scalar_field_type!(usize, Scalar::NativeInt);

impl sealed::Sealed for ObjectRef<'_> {}
impl ReferenceFieldType for ObjectRef<'_> {}
impl<'gc> FieldType for ObjectRef<'gc> {
    const SCALAR: Scalar = Scalar::ObjectRef;
    unsafe fn read_from(bytes: &[u8]) -> Self {
        // SAFETY: F2.DescriptorMatchesEcmaLayout — The layout selected this field and storage contains its valid serialized representation.
        unsafe { ObjectRef::read_unchecked(bytes) }
    }
    fn write_to(&self, bytes: &mut [u8]) {
        self.write(bytes);
    }
}

impl sealed::Sealed for ManagedPtr<'_> {}
impl ReferenceFieldType for ManagedPtr<'_> {}
impl<'gc> FieldType for ManagedPtr<'gc> {
    const SCALAR: Scalar = Scalar::ManagedPtr;
    unsafe fn read_from(bytes: &[u8]) -> Self {
        // SAFETY: F2.DescriptorMatchesEcmaLayout — The layout selected this field and storage contains its valid serialized representation.
        let info = unsafe {
            ManagedPtr::read_resolved_unchecked(bytes, &crate::pointer::NoManagedPtrResolver)
                .expect("bytes were written by ManagedPtr::write_to for this same field")
        };
        ManagedPtr::from_info_full(info, TypeDescription::NULL, false)
    }
    fn write_to(&self, bytes: &mut [u8]) {
        // FieldType is infallible, so a Transient pointer is written even though its
        // encoding cannot retain its owner and cannot be decoded.
        self.write(bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gc_desc_bitmap_set_and_merge() {
        let mut lhs = GcDesc::default();
        lhs.set(0);
        lhs.set(usize::BITS as usize);

        let mut rhs = GcDesc::default();
        rhs.set(1);
        rhs.set(usize::BITS as usize + 2);

        lhs.merge(&rhs);

        assert_eq!(lhs.bitmap.len(), 2);
        assert_eq!(lhs.bitmap[0] & 0b11, 0b11);
        assert_eq!(lhs.bitmap[1] & 0b101, 0b101);
    }

    #[test]
    fn test_gc_desc_unaligned_offsets_are_sorted_and_unique() {
        let mut desc = GcDesc::default();

        desc.set_offset(13);
        desc.set_offset(5);
        desc.set_offset(13);

        assert_eq!(desc.unaligned_offsets.as_slice(), &[5, 13]);
    }

    #[test]
    #[allow(
        clippy::mutable_key_type,
        reason = "ConcreteType reaches Arc<MetadataArena> which has Mutex fields, but \
                  its Hash/Eq never inspect arena state; ResolutionS identifies metadata \
                  by pointer. Copy-id interning would close this lint but is deferred to \
                  preserve descriptor-owned arena lifetimes."
    )]
    fn test_field_layout_manager_recursion() {
        // Inner struct: { int i; ref int r; }
        // ManagedPtr is 24 bytes, Int32 is 4 bytes.
        // On 64-bit, alignment will be 8.
        let inner_layout = Arc::new(FieldLayoutManager {
            fields: {
                let mut m = HashMap::new();
                m.insert(
                    FieldKey {
                        owner: TypeDescription::NULL,
                        name: "i".to_string(),
                    },
                    FieldLayout {
                        position: crate::ByteOffset::new(0),
                        layout: Arc::new(LayoutManager::Scalar(Scalar::Int32)),
                    },
                );
                m.insert(
                    FieldKey {
                        owner: TypeDescription::NULL,
                        name: "r".to_string(),
                    },
                    FieldLayout {
                        position: crate::ByteOffset::new(8),
                        layout: Arc::new(LayoutManager::Scalar(Scalar::ManagedPtr)),
                    },
                );
                m
            },
            total_size: 8 + ManagedPtr::SIZE,
            alignment: 8,
            gc_desc: GcDesc::default(),
            has_ref_fields: true,
        });

        // Outer struct: { Inner inner; } at offset 8
        let outer_layout = FieldLayoutManager {
            fields: {
                let mut m = HashMap::new();
                m.insert(
                    FieldKey {
                        owner: TypeDescription::NULL,
                        name: "inner".to_string(),
                    },
                    FieldLayout {
                        position: crate::ByteOffset::new(8),
                        layout: Arc::new(LayoutManager::Field((*inner_layout).clone())),
                    },
                );
                m
            },
            total_size: 8 + 8 + ManagedPtr::SIZE,
            alignment: 8,
            gc_desc: GcDesc::default(),
            has_ref_fields: true,
        };

        // 1. Verify visit_managed_ptrs() finds the correct recursive logic
        let mut found_offsets = Vec::new();
        outer_layout.visit_managed_ptrs(crate::ByteOffset::new(0), &mut |off| {
            found_offsets.push(off.as_usize())
        });

        assert_eq!(found_offsets.len(), 1);
        assert_eq!(found_offsets[0], 16); // Correctly found 'r' at offset 16
    }
}
