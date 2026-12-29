use crate::{
    StackValue,
    cts_cli_conversion::CtsToCli,
    layout::{ArrayLayoutManager, HasLayout, LayoutManager, Scalar},
    pointer::ManagedPtr,
    storage::FieldStorage,
};

#[cfg(any(feature = "memory-validation", debug_assertions))]
use crate::ValidationTag;
use dotnet_types::{
    TypeDescription,
    generics::{ArrayKind, ConcreteType, GenericLookup},
};
use dotnet_utils::DebugStr;
use gc_arena::{Collect, Mutation, collect::Trace};
use std::{
    collections::HashSet,
    fmt::{self, Debug, Formatter},
    iter,
    marker::PhantomData,
    mem::size_of,
    sync::LazyLock,
};

#[cfg(feature = "fuzzing")]
use arbitrary::Arbitrary;
#[cfg(any(feature = "fuzzing", test))]
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum ValueType<'gc> {
    Bool(bool),
    Char(u16),
    Int8(i8),
    UInt8(u8),
    Int16(i16),
    UInt16(u16),
    Int32(i32),
    UInt32(u32),
    Int64(i64),
    UInt64(u64),
    NativeInt(isize),
    NativeUInt(usize),
    Pointer(ManagedPtr<'gc>),
    Float32(f32),
    Float64(f64),
    Struct(Object<'gc>),
}

// SAFETY: F5.TracesEveryGcRef — ValueType is an enum where only Pointer and Struct variants contain
// potential GC references. We manually trace these variants.
unsafe impl<'gc> Collect<'gc> for ValueType<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        match self {
            Self::Pointer(p) => p.trace(cc),
            Self::Struct(o) => o.trace(cc),
            _ => {}
        }
    }
}

impl<'gc> ValueType<'gc> {
    pub fn size_bytes(&self) -> usize {
        match self {
            ValueType::Bool(_) => 1,
            ValueType::Char(_) => 2,
            ValueType::Int8(_) | ValueType::UInt8(_) => 1,
            ValueType::Int16(_) | ValueType::UInt16(_) => 2,
            ValueType::Int32(_) | ValueType::UInt32(_) => 4,
            ValueType::Int64(_) | ValueType::UInt64(_) => 8,
            ValueType::NativeInt(_) | ValueType::NativeUInt(_) => size_of::<usize>(),
            ValueType::Float32(_) => 4,
            ValueType::Float64(_) => 8,
            ValueType::Pointer(_) => 16,
            ValueType::Struct(o) => o.size_bytes(),
        }
    }

    pub fn validate_resurrection_invariants(&self) {
        match self {
            ValueType::Pointer(p) => p.validate_magic(),
            ValueType::Struct(o) => o.validate_resurrection_invariants(),
            _ => {}
        }
    }

    pub fn resurrect(
        &self,
        fc: &'gc gc_arena::Finalization<'gc>,
        visited: &mut HashSet<usize>,
        depth: usize,
    ) {
        match self {
            ValueType::Pointer(p) => p.resurrect(fc, visited, depth),
            ValueType::Struct(o) => o.resurrect(fc, visited, depth),
            _ => {}
        }
    }
}

#[derive(Debug)]
pub enum CTSValue<'gc> {
    Value(ValueType<'gc>),
    Ref(super::ObjectRef<'gc>),
}

impl<'gc> CTSValue<'gc> {
    pub fn into_stack(self) -> StackValue<'gc> {
        CtsToCli::widen(self)
    }

    pub fn write(&self, dest: &mut [u8]) {
        use ValueType::*;
        match self {
            CTSValue::Value(v) => match v {
                Bool(b) => dest.copy_from_slice(&[*b as u8]),
                Char(c) => dest.copy_from_slice(&c.to_ne_bytes()),
                Int8(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                UInt8(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                Int16(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                UInt16(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                Int32(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                UInt32(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                Int64(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                UInt64(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                NativeInt(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                NativeUInt(i) => dest.copy_from_slice(&i.to_ne_bytes()),
                Pointer(p) => {
                    if dest.len() == size_of::<usize>() {
                        // A one-word slot is an unmanaged-pointer field (the layout of
                        // `T*`); `read_cts_value` decodes it as a raw address. A
                        // serialized ManagedPtr cannot fit, so store the address.
                        let address = p
                            .try_observe_address()
                            .expect("pointer address cannot escape its owner")
                            .map_or(0, |a| a.as_ptr().expose_provenance());
                        let word = address.to_ne_bytes();
                        assert!(
                            address != 0 || p.is_null(),
                            "pointer address is unavailable"
                        );
                        dest.copy_from_slice(&word);
                        return;
                    }
                    assert_eq!(dest.len(), ManagedPtr::SIZE, "invalid pointer slot size");
                    assert!(
                        !matches!(p.origin(), crate::pointer::PointerOrigin::Transient(_)),
                        "transient pointer cannot be serialized"
                    );
                    p.write(dest);
                }
                Float32(f) => dest.copy_from_slice(&f.to_ne_bytes()),
                Float64(f) => dest.copy_from_slice(&f.to_ne_bytes()),
                Struct(o) => o.instance_storage.with_data(|d| dest.copy_from_slice(d)),
            },
            CTSValue::Ref(o) => o.write(dest),
        }
    }
}

#[cfg(any(feature = "memory-validation", debug_assertions))]
pub(crate) const VECTOR_MAGIC: u64 = 0x5AFE_7EC7_0B00_0000;

static TRACE_GC_PTR_READ: LazyLock<bool> =
    LazyLock::new(|| std::env::var("DOTNET_TRACE_GC_PTR_READ").is_ok());

/// One dimension of a general array: valid indices run from `lower_bound` to
/// `lower_bound + length - 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dimension {
    pub lower_bound: i32,
    pub length: usize,
}

/// Whether an array object is a vector or a general array, and the extent of each dimension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArrayShape {
    /// `T[]`: one dimension, lower bound 0.
    Vector { length: usize },
    /// `T[*]`, `T[,]`, `T[,,]`: one entry per dimension, in declaration order. One dimension is
    /// `T[*]` whatever its lower bound.
    General { dimensions: Box<[Dimension]> },
}

/// Why an array cannot have the dimensions asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrayShapeError {
    /// A length is negative.
    NegativeLength,
    /// A dimension's last index is above `int.MaxValue`.
    UpperBoundOverflow,
    /// A length is above [`ArrayShape::MAX_LENGTH`], or the total length overflows 32 bits.
    TooLarge,
}

impl ArrayShape {
    /// The longest any one dimension can be: `Array.MaxLength`.
    pub const MAX_LENGTH: i32 = 0x7FFF_FFC7;

    /// The most dimensions an array type can have.
    pub const MAX_RANK: usize = 32;

    /// The shape of an array created with these `(lower bound, length)` pairs, one per dimension.
    ///
    /// The CLR has no `T[*]` object with lower bound 0: one dimension from 0 is a vector, even
    /// when the type asked for is `T[*]`.
    pub fn from_bounds(bounds: &[(i32, i32)]) -> Result<Self, ArrayShapeError> {
        match *bounds {
            [(0, length)] => Self::vector(length),
            _ => Self::general(bounds),
        }
    }

    /// The shape of a vector of `length` elements.
    pub fn vector(length: i32) -> Result<Self, ArrayShapeError> {
        match usize::try_from(length) {
            Err(_) => Err(ArrayShapeError::NegativeLength),
            Ok(_) if length > Self::MAX_LENGTH => Err(ArrayShapeError::TooLarge),
            Ok(length) => Ok(Self::Vector { length }),
        }
    }

    /// The shape of a general array with these `(lower bound, length)` pairs.
    ///
    /// With several faults the error is the one the CLR reports: it goes through the dimensions
    /// in order, but reports a length above the maximum only once all of them have passed.
    pub fn general(bounds: &[(i32, i32)]) -> Result<Self, ArrayShapeError> {
        let mut dimensions = Vec::with_capacity(bounds.len());
        let mut total = 1u32;
        let mut length_above_maximum = false;
        for &(lower_bound, length) in bounds {
            let unsigned = u32::try_from(length).map_err(|_| ArrayShapeError::NegativeLength)?;
            length_above_maximum |= length > Self::MAX_LENGTH;
            if length > 0 && lower_bound.checked_add(length - 1).is_none() {
                return Err(ArrayShapeError::UpperBoundOverflow);
            }
            total = total
                .checked_mul(unsigned)
                .ok_or(ArrayShapeError::TooLarge)?;
            dimensions.push(Dimension {
                lower_bound,
                length: unsigned as usize,
            });
        }
        if length_above_maximum {
            return Err(ArrayShapeError::TooLarge);
        }
        Ok(Self::General {
            dimensions: dimensions.into_boxed_slice(),
        })
    }

    pub fn kind(&self) -> ArrayKind {
        match self {
            Self::Vector { .. } => ArrayKind::Vector,
            Self::General { dimensions } => ArrayKind::General {
                rank: dimensions.len(),
            },
        }
    }

    pub fn rank(&self) -> usize {
        match self {
            Self::Vector { .. } => 1,
            Self::General { dimensions } => dimensions.len(),
        }
    }

    /// The number of elements in all dimensions together, or `None` if it overflows.
    pub fn total_length(&self) -> Option<usize> {
        match self {
            Self::Vector { length } => Some(*length),
            Self::General { dimensions } => {
                dimensions.iter().try_fold(1usize, |total, dimension| {
                    total.checked_mul(dimension.length)
                })
            }
        }
    }

    /// The dimension at `index`, counted from 0, or `None` past the last one.
    pub fn dimension(&self, index: usize) -> Option<Dimension> {
        match self {
            Self::Vector { length } => (index == 0).then_some(Dimension {
                lower_bound: 0,
                length: *length,
            }),
            Self::General { dimensions } => dimensions.get(index).copied(),
        }
    }

    /// The position in row-major storage of the element at `indices` (ECMA-335 I.8.9.1), or
    /// `None` if there is not one index per dimension or any index is outside its dimension.
    pub fn flat_index(&self, indices: &[i32]) -> Option<usize> {
        if indices.len() != self.rank() {
            return None;
        }
        indices
            .iter()
            .enumerate()
            .try_fold(0usize, |flat, (position, &index)| {
                let dimension = self.dimension(position)?;
                let offset =
                    usize::try_from(i64::from(index) - i64::from(dimension.lower_bound)).ok()?;
                if offset >= dimension.length {
                    return None;
                }
                flat.checked_mul(dimension.length)?.checked_add(offset)
            })
    }

    /// Bytes the shape holds outside the array object itself.
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Vector { .. } => 0,
            Self::General { dimensions } => size_of_val::<[Dimension]>(dimensions),
        }
    }
}

/// An array object of any shape: a vector (`T[]`) or a general array (`T[,]`, `T[*]`), as
/// [`Vector::shape`] says. The elements are stored flat in row-major order, and `layout.length` is
/// the length of all dimensions together.
// Manual implementation of Clone and PartialEq to handle ThreadSafeLock
pub struct Vector<'gc> {
    #[cfg(any(feature = "memory-validation", debug_assertions))]
    pub(crate) magic: ValidationTag,
    pub element: ConcreteType,
    pub layout: ArrayLayoutManager,
    pub(crate) storage: Vec<u8>,
    shape: ArrayShape,
    pub(crate) _contains_gc: PhantomData<fn(&'gc ()) -> &'gc ()>,
}

impl<'gc> Clone for Vector<'gc> {
    fn clone(&self) -> Self {
        self.validate_magic();
        Self {
            #[cfg(any(feature = "memory-validation", debug_assertions))]
            magic: ValidationTag::new(VECTOR_MAGIC),
            element: self.element.clone(),
            layout: self.layout.clone(),
            storage: self.storage.clone(),
            shape: self.shape.clone(),
            _contains_gc: PhantomData,
        }
    }
}

impl<'gc> PartialEq for Vector<'gc> {
    fn eq(&self, other: &Self) -> bool {
        self.validate_magic();
        other.validate_magic();
        self.element == other.element
            && self.layout == other.layout
            && self.storage == other.storage
            && self.shape == other.shape
    }
}

// SAFETY: F5.TracesEveryGcRef — Vector contains raw byte storage that may hold GC pointers (ObjectRef).
// We use the layout manager to identify and trace any such pointers.
unsafe impl<'gc> Collect<'gc> for Vector<'gc> {
    #[inline]
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.validate_magic();
        let element = &self.layout.element_layout;
        match element.as_ref() {
            LayoutManager::Scalar(Scalar::ObjectRef) => {
                let element_size = element.size();
                for i in 0..self.layout.length {
                    // SAFETY: F2.DescriptorMatchesEcmaLayout — The object layout selected valid serialized storage for this value and preserves its lifetime.
                    unsafe {
                        super::ObjectRef::read_unchecked(
                            &self.storage[(element_size * i).as_usize()..],
                        )
                    }
                    .trace(cc);
                }
            }
            _ => {
                // Direct ObjectRef vectors are handled above. Composite value-type elements can
                // also contain ordinary ObjectRefs (for example,
                // SharedArrayPoolThreadLocalArray.Array), not just ManagedPtrs. Trace every
                // reference-bearing element so serialized references in vector storage keep
                // their targets alive across collection.
                if !element.is_or_contains_refs() {
                    return;
                }

                let element_size = element.size();
                for i in 0..self.layout.length {
                    LayoutManager::trace(
                        element,
                        &self.storage[(element_size * i).as_usize()..],
                        cc,
                    );
                }
            }
        }
    }
}

impl<'gc> Vector<'gc> {
    /// A vector `element[]` of `layout.length` elements.
    pub fn new(element: ConcreteType, layout: ArrayLayoutManager, storage: Vec<u8>) -> Self {
        let shape = ArrayShape::Vector {
            length: layout.length,
        };
        Self::with_shape(element, layout, storage, shape)
    }

    /// An array of any shape. `layout.length` must be the total length of `shape`.
    pub fn with_shape(
        element: ConcreteType,
        layout: ArrayLayoutManager,
        storage: Vec<u8>,
        shape: ArrayShape,
    ) -> Self {
        debug_assert_eq!(shape.total_length(), Some(layout.length));
        Self {
            #[cfg(any(feature = "memory-validation", debug_assertions))]
            magic: ValidationTag::new(VECTOR_MAGIC),
            element,
            layout,
            storage,
            shape,
            _contains_gc: PhantomData,
        }
    }

    fn validate_magic(&self) {
        #[cfg(any(feature = "memory-validation", debug_assertions))]
        self.magic.validate(VECTOR_MAGIC, "Vector");
    }

    pub fn shape(&self) -> &ArrayShape {
        &self.shape
    }

    /// The elements of an array whose element type is stored as an `int32`.
    pub fn int32_elements(&self) -> impl Iterator<Item = i32> + '_ {
        self.get()
            .as_chunks()
            .0
            .iter()
            .map(|&element| i32::from_ne_bytes(element))
    }

    pub fn size_bytes(&self) -> usize {
        self.validate_magic();
        size_of::<Vector>() + self.storage.len() + self.shape.heap_bytes()
    }

    pub fn validate_resurrection_invariants(&self) {
        self.validate_magic();
        let actual_size = self.storage.len();
        let expected_size = self.layout.size();
        if actual_size != expected_size.as_usize() {
            panic!(
                "Vector storage size mismatch during resurrection: actual {}, expected {}",
                actual_size, expected_size
            );
        }
    }

    pub fn resurrect(
        &self,
        fc: &'gc gc_arena::Finalization<'gc>,
        visited: &mut HashSet<usize>,
        depth: usize,
    ) {
        self.validate_magic();
        self.layout.resurrect(&self.storage, fc, visited, depth);
    }

    pub fn get(&self) -> &[u8] {
        self.validate_magic();
        &self.storage
    }

    pub fn get_mut(&mut self) -> &mut [u8] {
        self.validate_magic();
        &mut self.storage
    }

    /// Iterates this vector's bytes as serialized [`super::ObjectRef`] elements.
    ///
    /// The iterator advances in `ObjectRef::SIZE` chunks and brands each element
    /// with the supplied GC mutation context.
    ///
    /// # Invariants
    ///
    /// This helper is only valid for vectors whose element layout is object
    /// references. Consume it inside the current `as_vector` borrow scope so the
    /// branded references do not outlive the active GC handle.
    pub fn object_ref_elements<'a>(
        &'a self,
        gc: &'a Mutation<'gc>,
    ) -> impl ExactSizeIterator<Item = super::ObjectRef<'gc>> + 'a {
        self.validate_magic();
        let chunks = self.storage.chunks_exact(super::ObjectRef::SIZE);
        debug_assert!(chunks.remainder().is_empty());
        // SAFETY: F2.DescriptorMatchesEcmaLayout — The object layout selected valid serialized storage for this value and preserves its lifetime.
        chunks.map(move |chunk| unsafe { super::ObjectRef::read_branded(chunk, gc) })
    }

    /// Writes serialized object-reference elements into this vector in order.
    ///
    /// Uses `ObjectRef::SIZE` stride centrally so callers do not repeat manual
    /// offset arithmetic.
    ///
    /// # Panics
    ///
    /// Panics if `elements` contains more entries than this vector can store.
    pub fn write_object_ref_elements_mut(&mut self, elements: &[super::ObjectRef<'gc>]) {
        self.validate_magic();
        debug_assert_eq!(self.storage.len() % super::ObjectRef::SIZE, 0);
        let mut chunks = self.storage.chunks_exact_mut(super::ObjectRef::SIZE);
        let vector_len = self.layout.length;

        for element in elements {
            let chunk = chunks.next().unwrap_or_else(|| {
                panic!(
                    "write_object_ref_elements_mut received {} elements for vector length {}",
                    elements.len(),
                    vector_len
                )
            });
            element.write(chunk);
        }
    }

    /// Returns the raw data allocation base without taking a field access guard.
    /// The address retains neither this vector's owner/root nor a borrow/lock and
    /// does not itself authorize payload access.
    ///
    /// # Safety
    /// The caller must retain the owner and ensure synchronization is provided
    /// elsewhere (e.g. during STW GC), with no writer or reallocation while the
    /// pointer is used. Any access must independently satisfy its range and aliasing contract.
    pub unsafe fn raw_data_ptr(&self) -> *mut u8 {
        self.storage.as_ptr() as *mut u8
    }
}

impl Debug for Vector<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(
                iter::once(match &self.shape {
                    ArrayShape::Vector { length } => {
                        format!("vector of {:?} (length {length})", self.element)
                    }
                    ArrayShape::General { dimensions } => {
                        format!("array of {:?} (dimensions {dimensions:?})", self.element)
                    }
                })
                .chain(
                    self.storage
                        .chunks(self.layout.element_layout.size().as_usize())
                        .map(match self.layout.element_layout.as_ref() {
                            LayoutManager::Scalar(Scalar::ObjectRef) => |chunk: &[u8]| {
                                // SAFETY: F2.DescriptorMatchesEcmaLayout — The object layout selected valid serialized storage for this value and preserves its lifetime.
                                format!("{:?}", unsafe { super::ObjectRef::read_unchecked(chunk) })
                            },
                            LayoutManager::Scalar(Scalar::ManagedPtr) => {
                                |chunk: &[u8]| {
                                    // ManagedPtr is now printed via its Debug impl if we could read it.
                                    // But read_unchecked returns ObjectRef.
                                    // We need ManagedPtr::read_from_bytes.
                                    // For now just print bytes to avoid issues.
                                    let bytes: Vec<_> =
                                        chunk.iter().map(|b| format!("{:02x}", b)).collect();
                                    format!("ptr({})", bytes.join(" "))
                                }
                            }
                            _ => |chunk: &[u8]| {
                                let bytes: Vec<_> =
                                    chunk.iter().map(|b| format!("{:02x}", b)).collect();
                                bytes.join(" ")
                            },
                        }),
                )
                .map(DebugStr),
            )
            .finish()
    }
}

pub struct Object<'gc> {
    pub description: TypeDescription,
    pub generics: GenericLookup,
    pub instance_storage: FieldStorage,
    pub has_finalizer: bool,
    pub finalizer_suppressed: bool,
    pub _phantom: PhantomData<&'gc ()>,
}

#[cfg(feature = "fuzzing")]
impl<'a, 'gc> Arbitrary<'a> for Object<'gc> {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        Ok(Self {
            description: u.arbitrary()?,
            generics: u.arbitrary()?,
            instance_storage: FieldStorage::new(
                Arc::new(crate::layout::FieldLayoutManager {
                    fields: hashbrown::HashMap::new(),
                    total_size: 0,
                    alignment: 1,
                    gc_desc: crate::layout::GcDesc::default(),
                    has_ref_fields: false,
                }),
                vec![],
            ),
            has_finalizer: u.arbitrary()?,
            finalizer_suppressed: u.arbitrary()?,
            _phantom: PhantomData,
        })
    }
}

impl<'gc> Clone for Object<'gc> {
    fn clone(&self) -> Self {
        Self {
            description: self.description,
            generics: self.generics.clone(),
            instance_storage: self.instance_storage.clone(),
            has_finalizer: self.has_finalizer,
            finalizer_suppressed: self.finalizer_suppressed,
            _phantom: PhantomData,
        }
    }
}

impl<'gc> PartialEq for Object<'gc> {
    fn eq(&self, other: &Self) -> bool {
        self.description == other.description
            && self.generics == other.generics
            && self.instance_storage == other.instance_storage
            && self.has_finalizer == other.has_finalizer
            && self.finalizer_suppressed == other.finalizer_suppressed
    }
}

impl<'gc> Eq for Object<'gc> {}

// SAFETY: F5.TracesEveryGcRef — Object contains field storage that may hold GC pointers.
// We use the layout manager associated with the type description to trace fields.
unsafe impl<'gc> Collect<'gc> for Object<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        if *TRACE_GC_PTR_READ {
            eprintln!(
                "[GC] tracing Object type={:?} generics={:?}",
                self.description, self.generics
            );
        }
        self.instance_storage.trace(cc);
        // ManagedPtr fields are self-contained and traced via their layout.
    }
}

impl<'gc> Object<'gc> {
    pub fn size_bytes(&self) -> usize {
        size_of::<Object>() + self.instance_storage.data_len()
    }

    /// Safely accesses the object's data as a byte slice.
    pub fn with_data<T>(&self, f: impl FnOnce(&[u8]) -> T) -> T {
        self.instance_storage.with_data(f)
    }

    pub fn validate_resurrection_invariants(&self) {
        // SAFETY: F10.BorrowedStorageStable — The object layout selected valid serialized storage for this value and preserves its lifetime.
        let actual_size = unsafe { self.instance_storage.raw_data_unsynchronized().len() };
        let expected_size = self.instance_storage.layout().total_size;
        if actual_size != expected_size {
            panic!(
                "Object storage size mismatch during resurrection: actual {}, expected {}",
                actual_size, expected_size
            );
        }
    }

    pub fn resurrect(
        &self,
        fc: &'gc gc_arena::Finalization<'gc>,
        visited: &mut HashSet<usize>,
        depth: usize,
    ) {
        self.instance_storage.resurrect(fc, visited, depth);
    }

    pub fn new(
        description: TypeDescription,
        generics: GenericLookup,
        instance_storage: FieldStorage,
    ) -> Self {
        Self::new_with_finalizer_flag(description, generics, instance_storage, false)
    }

    pub fn new_with_finalizer_flag(
        description: TypeDescription,
        generics: GenericLookup,
        instance_storage: FieldStorage,
        has_finalizer: bool,
    ) -> Self {
        Self {
            description,
            generics,
            instance_storage,
            has_finalizer,
            finalizer_suppressed: false,
            _phantom: PhantomData,
        }
    }
}

impl Debug for Object<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_tuple(&self.description.type_name())
            .field(&self.instance_storage)
            .field(&DebugStr(format!(
                "stored at {:#?}",
                self.instance_storage.with_data(|d| d.as_ptr())
            )))
            .finish()
    }
}

#[cfg(test)]
mod vector_object_ref_tests {
    use super::*;
    use crate::{
        layout::{
            ArrayLayoutManager, FieldKey, FieldLayout, FieldLayoutManager, GcDesc, LayoutManager,
            Scalar,
        },
        object::{HeapStorage, ObjectRef},
        test_helpers::with_test_gc_context,
    };
    use dotnet_types::{TypeDescription, generics::ConcreteType, resolution::ResolutionS};
    use dotnetdll::prelude::BaseType;
    use gc_arena::{Gc, GcWeak, collect::Trace};

    struct NoopTrace;

    impl<'gc> Trace<'gc> for NoopTrace {
        fn trace_gc(&mut self, _gc: Gc<'gc, ()>) {}

        fn trace_gc_weak(&mut self, _gc: GcWeak<'gc, ()>) {}
    }

    #[derive(Default)]
    struct CountingTrace(usize);

    impl<'gc> Trace<'gc> for CountingTrace {
        fn trace_gc(&mut self, _gc: Gc<'gc, ()>) {
            self.0 += 1;
        }

        fn trace_gc_weak(&mut self, _gc: GcWeak<'gc, ()>) {}
    }

    fn object_ref_vector<'gc>(length: usize, fill_byte: u8) -> Vector<'gc> {
        Vector::new(
            ConcreteType::new(ResolutionS::NULL, BaseType::Object),
            ArrayLayoutManager {
                element_layout: Arc::new(LayoutManager::Scalar(Scalar::ObjectRef)),
                length,
            },
            vec![fill_byte; length * ObjectRef::SIZE],
        )
    }

    fn collect_object_ref_elements<'gc>(
        vector: &Vector<'gc>,
        gc: &Mutation<'gc>,
    ) -> Vec<ObjectRef<'gc>> {
        vector.object_ref_elements(gc).collect()
    }

    #[test]
    fn object_ref_elements_reads_pointer_sized_stride_with_gc_branding() {
        with_test_gc_context(|gc| {
            let first = ObjectRef::new(gc, HeapStorage::Str(crate::string::CLRString::from("a")));
            let second = ObjectRef::new(gc, HeapStorage::Str(crate::string::CLRString::from("b")));
            let mut vector = object_ref_vector(3, 0);

            vector.write_object_ref_elements_mut(&[first, ObjectRef(None), second]);

            let collected = collect_object_ref_elements(&vector, &gc);
            assert_eq!(collected, vec![first, ObjectRef(None), second]);
        });
    }

    #[test]
    fn write_object_ref_elements_mut_uses_pointer_stride_and_preserves_tail() {
        with_test_gc_context(|gc| {
            let first = ObjectRef::new(gc, HeapStorage::Str(crate::string::CLRString::from("x")));
            let second = ObjectRef::new(gc, HeapStorage::Str(crate::string::CLRString::from("y")));
            let mut vector = object_ref_vector(3, 0x01);

            vector.write_object_ref_elements_mut(&[first, second]);

            let mut iter = vector.object_ref_elements(&gc);
            assert_eq!(iter.next(), Some(first));
            assert_eq!(iter.next(), Some(second));

            let tail = &vector.get()[2 * ObjectRef::SIZE..3 * ObjectRef::SIZE];
            assert_eq!(tail, &[0x01; ObjectRef::SIZE]);
        });
    }

    fn general(dimensions: &[(i32, usize)]) -> ArrayShape {
        ArrayShape::General {
            dimensions: dimensions
                .iter()
                .map(|&(lower_bound, length)| Dimension {
                    lower_bound,
                    length,
                })
                .collect(),
        }
    }

    #[test]
    fn array_shape_flattens_indices_in_row_major_order() {
        let shape = general(&[(5, 2), (-1, 3), (0, 4)]);
        assert_eq!(shape.rank(), 3);
        assert_eq!(shape.kind(), ArrayKind::General { rank: 3 });
        assert_eq!(shape.total_length(), Some(24));

        let mut expected = 0;
        for i in 5..7 {
            for j in -1..2 {
                for k in 0..4 {
                    assert_eq!(shape.flat_index(&[i, j, k]), Some(expected));
                    expected += 1;
                }
            }
        }

        let vector = ArrayShape::Vector { length: 3 };
        assert_eq!(vector.flat_index(&[2]), Some(2));
        assert_eq!(vector.dimension(0), general(&[(0, 3)]).dimension(0));
    }

    #[test]
    fn general_shape_reports_the_fault_the_clr_reports() {
        use ArrayShapeError::*;
        const MAX: i32 = i32::MAX;
        assert_eq!(
            ArrayShape::general(&[(5, 2), (-1, 3)]),
            Ok(general(&[(5, 2), (-1, 3)]))
        );
        assert_eq!(
            ArrayShape::general(&[(MAX, 1), (0, 0)]),
            Ok(general(&[(MAX, 1), (0, 0)]))
        );
        // A zero before the large lengths keeps the running total at zero.
        assert!(ArrayShape::general(&[(0, 0), (0, 65536), (0, 65536)]).is_ok());
        for (bounds, error) in [
            (&[(0, 2), (0, -1)][..], NegativeLength),
            (&[(0, 0), (0, -1)], NegativeLength),
            (&[(0, 65536), (0, 65536)], TooLarge),
            (&[(0, 65536), (0, 65536), (0, 0)], TooLarge),
            (&[(0, MAX), (0, 0)], TooLarge),
            // Faults in two dimensions.
            (&[(0, 65536), (0, 65536), (0, -1)], TooLarge),
            (&[(0, MAX), (0, -1)], NegativeLength),
            (&[(MAX, 2), (0, -1)], UpperBoundOverflow),
            (&[(0, MAX), (MAX, 2)], UpperBoundOverflow),
        ] {
            assert_eq!(ArrayShape::general(bounds), Err(error), "{bounds:?}");
        }
    }

    #[test]
    fn vector_shape_checks_its_length() {
        assert_eq!(ArrayShape::vector(3), Ok(ArrayShape::Vector { length: 3 }));
        assert_eq!(ArrayShape::vector(-1), Err(ArrayShapeError::NegativeLength));
        assert!(ArrayShape::vector(ArrayShape::MAX_LENGTH).is_ok());
        assert_eq!(
            ArrayShape::vector(ArrayShape::MAX_LENGTH + 1),
            Err(ArrayShapeError::TooLarge)
        );
    }

    #[test]
    fn one_dimension_from_zero_is_a_vector() {
        assert_eq!(
            ArrayShape::from_bounds(&[(0, 3)]),
            Ok(ArrayShape::Vector { length: 3 })
        );
        assert_eq!(ArrayShape::from_bounds(&[(2, 3)]), Ok(general(&[(2, 3)])));
        assert_eq!(
            ArrayShape::from_bounds(&[(0, 3), (0, 1)]),
            Ok(general(&[(0, 3), (0, 1)]))
        );
        assert_eq!(
            ArrayShape::from_bounds(&[(0, -1)]),
            Err(ArrayShapeError::NegativeLength)
        );
    }

    #[test]
    fn array_shape_checks_each_dimension_on_its_own() {
        let shape = general(&[(5, 2), (-1, 3)]);
        // Each of these is out of range in one dimension only. The flat position of `[5, 2]`,
        // `(5 - 5) * 3 + (2 + 1)`, would be inside the array.
        for indices in [[4, 0], [7, 0], [5, -2], [5, 2]] {
            assert_eq!(shape.flat_index(&indices), None, "{indices:?}");
        }
        assert_eq!(shape.flat_index(&[5]), None);
        assert_eq!(shape.flat_index(&[5, 0, 0]), None);
        assert_eq!(shape.dimension(2), None);
        assert_eq!(ArrayShape::Vector { length: 3 }.dimension(1), None);

        // `index - lower_bound` does not fit in an `i32` here.
        let extremes = general(&[(i32::MIN, 1)]);
        assert_eq!(extremes.flat_index(&[i32::MIN]), Some(0));
        assert_eq!(extremes.flat_index(&[i32::MAX]), None);
        assert_eq!(general(&[(i32::MAX, 1)]).flat_index(&[i32::MIN]), None);
    }

    #[test]
    fn array_shape_total_length_reports_overflow() {
        assert_eq!(general(&[(0, usize::MAX), (0, 2)]).total_length(), None);
        assert_eq!(general(&[(0, 3), (0, 0)]).total_length(), Some(0));
    }

    #[test]
    fn one_dimensional_general_array_is_not_a_vector() {
        assert_eq!(
            general(&[(0, 3)]).kind(),
            ArrayKind::General { rank: 1 },
            "a zero lower bound does not make `T[*]` a vector"
        );
        assert_ne!(general(&[(0, 3)]), ArrayShape::Vector { length: 3 });
    }

    #[test]
    fn tracing_a_primitive_vector_skips_element_storage() {
        let vector = Vector::new(
            ConcreteType::new(ResolutionS::NULL, BaseType::Int32),
            ArrayLayoutManager {
                element_layout: Arc::new(LayoutManager::Scalar(Scalar::Int32)),
                length: 2,
            },
            // The fast path must not inspect primitive element storage at all. A non-empty
            // vector with no backing bytes would have panicked in the generic tracing loop.
            vec![],
        );
        let mut trace = NoopTrace;

        vector.trace(&mut trace);
    }

    #[test]
    #[allow(
        clippy::mutable_key_type,
        reason = "TypeDescription is the runtime layout key; this regression uses the null descriptor only as a field-map key"
    )]
    fn tracing_a_value_type_vector_visits_embedded_object_refs() {
        with_test_gc_context(|gc| {
            let mut gc_desc = GcDesc::default();
            gc_desc.set_offset(0);
            let element_layout = FieldLayoutManager {
                fields: [(
                    FieldKey {
                        owner: TypeDescription::NULL,
                        name: "array".to_string(),
                    },
                    FieldLayout {
                        position: crate::ByteOffset::new(0),
                        layout: Arc::new(LayoutManager::Scalar(Scalar::ObjectRef)),
                    },
                )]
                .into_iter()
                .collect(),
                total_size: ObjectRef::SIZE,
                alignment: ObjectRef::SIZE,
                gc_desc,
                has_ref_fields: false,
            };
            let array =
                ObjectRef::new(gc, HeapStorage::Str(crate::string::CLRString::from("live")));
            let mut storage = vec![0; ObjectRef::SIZE];
            array.write(&mut storage);
            let vector = Vector::new(
                ConcreteType::new(ResolutionS::NULL, BaseType::Object),
                ArrayLayoutManager {
                    element_layout: Arc::new(LayoutManager::Field(element_layout)),
                    length: 1,
                },
                storage,
            );

            let mut trace = CountingTrace::default();
            vector.trace(&mut trace);
            assert_eq!(
                trace.0, 1,
                "Vector::trace must visit the embedded ObjectRef field"
            );
        });
    }
}
