use crate::{
    cts_cli_conversion::CtsToCli,
    object::{HeapStorage, Object, ObjectRef},
    pointer::{self, ManagedPtr, PointerOffset, UnmanagedPtr},
    string::CLRString,
};
use dotnet_types::{TypeDescription, error::ExecutionError};
use dotnet_utils::{
    ByteOffset,
    atomic::{StandardAtomicAccess, validate_atomic_access},
    gc::GCHandle,
    is_ptr_aligned_to_field,
    sync::{Ordering as AtomicOrdering, TransferGuard},
};
use dotnetdll::prelude::*;
use gc_arena::{Collect, Gc, collect::Trace};
use std::{
    cmp::Ordering,
    fmt::Debug,
    ops::{Add, BitAnd, BitOr, BitXor, Deref, DerefMut, Mul, Neg, Not, Shl, Sub},
    ptr::NonNull,
    sync::Arc,
};
use thiserror::Error;

#[cfg(feature = "fuzzing")]
use arbitrary::Arbitrary;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("{exception_type}: {message}")]
pub struct ManagedExceptionError {
    pub exception_type: &'static str,
    pub message: &'static str,
}

impl ManagedExceptionError {
    pub const fn overflow() -> Self {
        Self {
            exception_type: "System.OverflowException",
            message: "Arithmetic operation resulted in an overflow.",
        }
    }

    pub const fn divide_by_zero() -> Self {
        Self {
            exception_type: "System.DivideByZeroException",
            message: "Attempted to divide by zero.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum StackValueError {
    #[error("{0}")]
    ManagedException(#[from] ManagedExceptionError),
    #[error(transparent)]
    Execution(#[from] ExecutionError),
}

#[derive(Clone, Debug, PartialEq, PartialOrd)]
pub struct StackManagedPtr<'gc>(Box<ManagedPtr<'gc>>);

impl<'gc> StackManagedPtr<'gc> {
    pub fn new(ptr: ManagedPtr<'gc>) -> Self {
        Self(Box::new(ptr))
    }

    pub fn into_inner(self) -> ManagedPtr<'gc> {
        *self.0
    }
}

impl<'gc> From<ManagedPtr<'gc>> for StackManagedPtr<'gc> {
    fn from(value: ManagedPtr<'gc>) -> Self {
        Self::new(value)
    }
}

impl<'gc> Deref for StackManagedPtr<'gc> {
    type Target = ManagedPtr<'gc>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'gc> DerefMut for StackManagedPtr<'gc> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

// SAFETY: F5.TracesEveryGcRef — StackManagedPtr contains a boxed ManagedPtr and delegates tracing to it.
unsafe impl<'gc> Collect<'gc> for StackManagedPtr<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.0.trace(cc);
    }
}

/// A frame-owned `typedref` value.
///
/// Unlike a byte-encoded `typedref`, this slot retains both the managed
/// pointer's recoverable origin and a strong reference to the type descriptor.
/// It may only live in a parameter, local, or evaluation-stack slot.
#[derive(Clone, Debug)]
pub struct TypedReferenceSlot<'gc> {
    value: StackManagedPtr<'gc>,
    type_desc: Arc<TypeDescription>,
}

impl<'gc> TypedReferenceSlot<'gc> {
    pub fn new(value: StackManagedPtr<'gc>, type_desc: Arc<TypeDescription>) -> Self {
        Self { value, type_desc }
    }

    pub fn value(&self) -> &StackManagedPtr<'gc> {
        &self.value
    }

    pub fn type_desc(&self) -> &Arc<TypeDescription> {
        &self.type_desc
    }

    pub fn into_parts(self) -> (StackManagedPtr<'gc>, Arc<TypeDescription>) {
        (self.value, self.type_desc)
    }
}

// SAFETY: F5.TracesEveryGcRef — TypedReferenceSlot delegates tracing to its provenance-carrying managed pointer.
unsafe impl<'gc> Collect<'gc> for TypedReferenceSlot<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        self.value.trace(cc);
    }
}

#[derive(Clone, Debug)]
pub enum StackValue<'gc> {
    Int32(i32),
    Int64(i64),
    NativeInt(isize),
    NativeFloat(f64),
    ObjectRef(ObjectRef<'gc>),
    UnmanagedPtr(UnmanagedPtr),
    ManagedPtr(StackManagedPtr<'gc>),
    /// A struct value. Boxed to keep `StackValue` at two words; see `STACK_VALUE_SIZE_LIMIT`.
    ValueType(Box<Object<'gc>>),
    /// A valid frame-owned typed reference. Boxed for the same reason as `ValueType`.
    TypedRef(Box<TypedReferenceSlot<'gc>>),
    /// The distinct zero-initialized state of a `typedref` local.
    UninitializedTypedRef,
}

// Every interpreter instruction moves evaluation-stack values, so a value must stay two words:
// the compiler then keeps it in registers. At 112 bytes, with the struct variant stored inline,
// each push and pop copied the value through memory with a wide load of bytes that narrower
// stores had just written; that load cannot be forwarded from the store buffer, and it took 37%
// of the `arithmetic` benchmark. The variants wider than one word are boxed for this reason.
#[cfg(all(not(loom), target_pointer_width = "64"))]
const STACK_VALUE_SIZE_LIMIT: usize = 16;
#[cfg(all(not(loom), target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<StackValue<'static>>() <= STACK_VALUE_SIZE_LIMIT);

#[cfg(feature = "fuzzing")]
impl<'a, 'gc> Arbitrary<'a> for StackValue<'gc> {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let variant = u.int_in_range(0..=9)?;
        match variant {
            0 => Ok(StackValue::Int32(u.arbitrary()?)),
            1 => Ok(StackValue::Int64(u.arbitrary()?)),
            2 => Ok(StackValue::NativeInt(u.arbitrary()?)),
            3 => Ok(StackValue::NativeFloat(u.arbitrary()?)),
            4 => Ok(StackValue::ObjectRef(u.arbitrary()?)),
            5 => Ok(StackValue::UnmanagedPtr(u.arbitrary()?)),
            6 => Ok(StackValue::ManagedPtr(StackManagedPtr::new(u.arbitrary()?))),
            7 => Ok(StackValue::ValueType(u.arbitrary()?)),
            8 => Ok(StackValue::TypedRef(Box::new(TypedReferenceSlot::new(
                StackManagedPtr::new(u.arbitrary()?),
                Arc::new(u.arbitrary()?),
            )))),
            9 => Ok(StackValue::UninitializedTypedRef),
            _ => unreachable!(),
        }
    }
}

// SAFETY: F5.TracesEveryGcRef — StackValue contains several variants that hold GC-managed references.
// We manually implement trace to ensure all such references (ObjectRef, ManagedPtr, ValueType)
// are correctly visited by the GC. Cross-arena references are recorded for coordinated GC.
unsafe impl<'gc> Collect<'gc> for StackValue<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        match self {
            Self::ObjectRef(o) => o.trace(cc),
            Self::ManagedPtr(m) => m.trace(cc),
            Self::TypedRef(slot) => slot.trace(cc),
            Self::ValueType(v) => {
                v.trace(cc);
            }
            _ => {}
        }
    }
}

#[inline]
pub fn stack_value_kind(v: &StackValue<'_>) -> &'static str {
    match v {
        StackValue::Int32(_) => "Int32",
        StackValue::Int64(_) => "Int64",
        StackValue::NativeInt(_) => "NativeInt",
        StackValue::NativeFloat(_) => "NativeFloat",
        StackValue::ObjectRef(_) => "ObjectRef",
        StackValue::UnmanagedPtr(_) => "UnmanagedPtr",
        StackValue::ManagedPtr(_) => "ManagedPtr",
        StackValue::ValueType(_) => "ValueType",
        StackValue::TypedRef(_) => "TypedRef",
        StackValue::UninitializedTypedRef => "UninitializedTypedRef",
    }
}

/// If `obj` is a boxed/struct enum value, read its `value__` storage (always at
/// offset 0) and produce the underlying primitive as a [`StackValue`], widening
/// sub-`int` underlying types to `Int32` per ECMA-335 stack-normalization rules.
/// Returns `None` for non-enum value types.
fn enum_value_type_to_underlying<'gc>(obj: &Object<'gc>) -> Option<StackValue<'gc>> {
    let member = obj.description.is_enum()?;
    let MemberType::Base(base) = member else {
        return None;
    };
    obj.with_data(|data| CtsToCli::widen_enum_underlying_bytes(base.as_ref(), data))
}

#[inline]
fn extract_shift_amount(v: StackValue<'_>) -> Result<u32, ExecutionError> {
    match v {
        StackValue::Int32(i) => Ok(i as u32),
        StackValue::NativeInt(i) => Ok(i as u32),
        v => Err(ExecutionError::TypeMismatch {
            expected: "shift amount (Int32 or NativeInt)",
            actual: stack_value_kind(&v).into(),
        }),
    }
}

/// Observes an address without rooting the owner, retaining a borrow, or granting access.
#[inline]
fn managed_ptr_to_raw(m: &StackManagedPtr<'_>) -> *mut u8 {
    m.observe_address()
        .map_or(std::ptr::null_mut(), NonNull::as_ptr)
}

/// Observe pointer and native-integer addresses without exposing provenance.
#[inline]
fn pointer_address(value: &StackValue<'_>) -> Option<usize> {
    match value {
        StackValue::NativeInt(i) => Some(*i as usize),
        StackValue::UnmanagedPtr(p) => Some(p.addr()),
        StackValue::ManagedPtr(m) => Some(managed_ptr_to_raw(m).addr()),
        _ => None,
    }
}

/// The owner-relative offsets of two managed pointers into the same storage. Their
/// difference needs no address.
#[inline]
fn same_owner_offsets<'gc>(lhs: &StackValue<'gc>, rhs: &StackValue<'gc>) -> Option<(i32, i32)> {
    if let (StackValue::ManagedPtr(lhs), StackValue::ManagedPtr(rhs)) = (lhs, rhs)
        && lhs.origin() == rhs.origin()
        && let (PointerOffset::Managed(lhs), PointerOffset::Managed(rhs)) =
            (lhs.pointer_offset(), rhs.pointer_offset())
    {
        return Some((lhs, rhs));
    }
    None
}

#[inline]
fn pointer_difference<'gc>(lhs: &StackValue<'gc>, rhs: &StackValue<'gc>) -> isize {
    if let Some((lhs, rhs)) = same_owner_offsets(lhs, rhs) {
        return (lhs as isize).wrapping_sub(rhs as isize);
    }
    let lhs = pointer_address(lhs).expect("left pointer value has an observable address");
    let rhs = pointer_address(rhs).expect("right pointer value has an observable address");
    lhs.wrapping_sub(rhs) as isize
}

macro_rules! checked_arithmetic_op {
    ($l:expr, $r:expr, $sgn:expr, $op:ident) => {
        match ($l, $r, $sgn) {
            (StackValue::Int32(l), StackValue::Int32(r), NumberSign::Signed) => l
                .$op(r)
                .map(StackValue::Int32)
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::Int32(l), StackValue::Int32(r), NumberSign::Unsigned) => (l as u32)
                .$op(r as u32)
                .map(|v| StackValue::Int32(v as i32))
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::Int64(l), StackValue::Int64(r), NumberSign::Signed) => l
                .$op(r)
                .map(StackValue::Int64)
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::Int64(l), StackValue::Int64(r), NumberSign::Unsigned) => (l as u64)
                .$op(r as u64)
                .map(|v| StackValue::Int64(v as i64))
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::NativeInt(l), StackValue::NativeInt(r), NumberSign::Signed) => l
                .$op(r)
                .map(StackValue::NativeInt)
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::NativeInt(l), StackValue::NativeInt(r), NumberSign::Unsigned) => (l
                as usize)
                .$op(r as usize)
                .map(|v| StackValue::NativeInt(v as isize))
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            // Mixed types (Int32 <-> NativeInt)
            (StackValue::NativeInt(l), StackValue::Int32(r), NumberSign::Signed) => l
                .$op(r as isize)
                .map(StackValue::NativeInt)
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::NativeInt(l), StackValue::Int32(r), NumberSign::Unsigned) => (l as usize)
                .$op((r as u32) as usize)
                .map(|v| StackValue::NativeInt(v as isize))
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::Int32(l), StackValue::NativeInt(r), NumberSign::Signed) => (l as isize)
                .$op(r)
                .map(StackValue::NativeInt)
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (StackValue::Int32(l), StackValue::NativeInt(r), NumberSign::Unsigned) => ((l as u32)
                as usize)
                .$op(r as usize)
                .map(|v| StackValue::NativeInt(v as isize))
                .ok_or_else(|| ManagedExceptionError::overflow().into()),
            (l, r, _) => Err(ExecutionError::TypeMismatch {
                expected: "checked arithmetic operands (Int32, Int64, NativeInt)",
                actual: format!("{}, {}", stack_value_kind(&l), stack_value_kind(&r)).into(),
            }
            .into()),
        }
    };
}

macro_rules! arithmetic_op {
    ($l:expr, $r:expr, $sgn:expr, $op:tt) => {
        match ($l, $r, $sgn) {
            (StackValue::Int32(l), StackValue::Int32(r), NumberSign::Signed) => {
                Ok(StackValue::Int32(l $op r))
            }
            (StackValue::Int32(l), StackValue::Int32(r), NumberSign::Unsigned) => {
                Ok(StackValue::Int32(((l as u32) $op (r as u32)) as i32))
            }
            (StackValue::Int64(l), StackValue::Int64(r), NumberSign::Signed) => {
                Ok(StackValue::Int64(l $op r))
            }
            (StackValue::Int64(l), StackValue::Int64(r), NumberSign::Unsigned) => {
                Ok(StackValue::Int64(((l as u64) $op (r as u64)) as i64))
            }
            (StackValue::NativeInt(l), StackValue::NativeInt(r), NumberSign::Signed) => {
                Ok(StackValue::NativeInt(l $op r))
            }
            (StackValue::NativeInt(l), StackValue::NativeInt(r), NumberSign::Unsigned) => {
                Ok(StackValue::NativeInt(((l as usize) $op (r as usize)) as isize))
            }
            (StackValue::NativeFloat(l), StackValue::NativeFloat(r), _) => {
                Ok(StackValue::NativeFloat(l $op r))
            }
            // Mixed types (Int32 <-> NativeInt)
            (StackValue::NativeInt(l), StackValue::Int32(r), NumberSign::Signed) => {
                Ok(StackValue::NativeInt(l $op (r as isize)))
            }
            (StackValue::NativeInt(l), StackValue::Int32(r), NumberSign::Unsigned) => {
                Ok(StackValue::NativeInt(
                    ((l as usize) $op ((r as u32) as usize)) as isize,
                ))
            }
            (StackValue::Int32(l), StackValue::NativeInt(r), NumberSign::Signed) => {
                Ok(StackValue::NativeInt((l as isize) $op r))
            }
            (StackValue::Int32(l), StackValue::NativeInt(r), NumberSign::Unsigned) => {
                Ok(StackValue::NativeInt(
                    (((l as u32) as usize) $op (r as usize)) as isize,
                ))
            }
            (l, r, _) => Err(ExecutionError::TypeMismatch {
                expected: "arithmetic operands (Int32, Int64, NativeInt, NativeFloat)",
                actual: format!("{}, {}", stack_value_kind(&l), stack_value_kind(&r)).into(),
            }),
        }
    };
}

macro_rules! shift_op {
    ($target:expr, $amount:expr, $sgn:expr, $op:tt) => {
        match ($target, $sgn) {
            (StackValue::Int32(i), NumberSign::Signed) => Ok(StackValue::Int32(i $op $amount)),
            (StackValue::Int32(i), NumberSign::Unsigned) => {
                Ok(StackValue::Int32(((i as u32) $op $amount) as i32))
            }
            (StackValue::Int64(i), NumberSign::Signed) => Ok(StackValue::Int64(i $op $amount)),
            (StackValue::Int64(i), NumberSign::Unsigned) => {
                Ok(StackValue::Int64(((i as u64) $op $amount) as i64))
            }
            (StackValue::NativeInt(i), NumberSign::Signed) => {
                Ok(StackValue::NativeInt(i $op $amount))
            }
            (StackValue::NativeInt(i), NumberSign::Unsigned) => {
                Ok(StackValue::NativeInt(((i as usize) $op $amount) as isize))
            }
            (v, _) => Err(ExecutionError::TypeMismatch {
                expected: "shift target (Int32, Int64, NativeInt)",
                actual: stack_value_kind(&v).into(),
            }),
        }
    };
}

macro_rules! bitwise_op {
    ($l:expr, $r:expr, $op:tt) => {
        match ($l, $r) {
            (StackValue::Int32(l), StackValue::Int32(r)) => Ok(StackValue::Int32(l $op r)),
            (StackValue::Int32(l), StackValue::NativeInt(r)) => {
                Ok(StackValue::NativeInt((l as isize) $op r))
            }
            (StackValue::Int64(l), StackValue::Int64(r)) => Ok(StackValue::Int64(l $op r)),
            (StackValue::Int64(l), StackValue::NativeInt(r)) => {
                Ok(StackValue::Int64(l $op (r as i64)))
            }
            (StackValue::NativeInt(l), StackValue::Int32(r)) => {
                Ok(StackValue::NativeInt(l $op (r as isize)))
            }
            (StackValue::NativeInt(l), StackValue::Int64(r)) => Ok(StackValue::Int64((l as i64) $op r)),
            (StackValue::NativeInt(l), StackValue::NativeInt(r)) => Ok(StackValue::NativeInt(l $op r)),
            (l, r) => Err(ExecutionError::TypeMismatch {
                expected: "bitwise operands (Int32, Int64, NativeInt)",
                actual: format!("{}, {}", stack_value_kind(&l), stack_value_kind(&r)).into(),
            }),
        }
    };
}

macro_rules! wrapping_arithmetic_op {
    ($l:expr, $r:expr, $op:ident, $float_op:tt) => {
        match ($l, $r) {
            (StackValue::Int32(l), StackValue::Int32(r)) => Ok(StackValue::Int32(l.$op(r))),
            (StackValue::Int32(l), StackValue::NativeInt(r)) => {
                Ok(StackValue::NativeInt((l as isize).$op(r)))
            }
            (StackValue::Int64(l), StackValue::Int64(r)) => Ok(StackValue::Int64(l.$op(r))),
            (StackValue::Int64(l), StackValue::NativeInt(r)) => {
                Ok(StackValue::Int64(l.$op(r as i64)))
            }
            (StackValue::NativeInt(l), StackValue::Int32(r)) => {
                Ok(StackValue::NativeInt(l.$op(r as isize)))
            }
            (StackValue::NativeInt(l), StackValue::Int64(r)) => {
                Ok(StackValue::Int64((l as i64).$op(r)))
            }
            (StackValue::NativeInt(l), StackValue::NativeInt(r)) => {
                Ok(StackValue::NativeInt(l.$op(r)))
            }
            (StackValue::NativeFloat(l), StackValue::NativeFloat(r)) => {
                Ok(StackValue::NativeFloat(l $float_op r))
            }
            (StackValue::ObjectRef(l), StackValue::NativeInt(r)) => {
                let ptr = l.0.map(|p| Gc::as_ptr(p).expose_provenance() as isize).unwrap_or(0);
                Ok(StackValue::NativeInt(ptr.$op(r)))
            }
            (StackValue::ObjectRef(l), StackValue::Int32(r)) => {
                let ptr = l.0.map(|p| Gc::as_ptr(p).expose_provenance() as isize).unwrap_or(0);
                Ok(StackValue::NativeInt(ptr.$op(r as isize)))
            }
            (StackValue::ObjectRef(l), StackValue::ObjectRef(r)) => {
                let ptr_l = l.0.map(|p| Gc::as_ptr(p).expose_provenance() as isize).unwrap_or(0);
                let ptr_r = r.0.map(|p| Gc::as_ptr(p).expose_provenance() as isize).unwrap_or(0);
                Ok(StackValue::NativeInt(ptr_l.$op(ptr_r)))
            }
            (l, r) => Err(ExecutionError::TypeMismatch {
                expected: "arithmetic operands (Int32, Int64, NativeInt, NativeFloat, ObjectRef+nint)",
                actual: format!("{}, {}", stack_value_kind(&l), stack_value_kind(&r)).into(),
            }),
        }
    };
}

impl<'gc> StackValue<'gc> {
    /// Constructs a non-null unmanaged pointer, or `NativeInt(0)` for null.
    /// Wrapping to zero through [`Self::unmanaged_ptr_offset`] produces this
    /// explicit null and drops provenance; dereferencing an address reconstructed
    /// after it requires prior provenance exposure.
    pub fn unmanaged_ptr(ptr: *mut u8) -> Self {
        match NonNull::new(ptr) {
            Some(p) => Self::UnmanagedPtr(UnmanagedPtr(p)),
            None => Self::NativeInt(0),
        }
    }

    /// Forms a wrapping unmanaged address, mapping zero to explicit null.
    pub fn unmanaged_ptr_offset(ptr: UnmanagedPtr, delta: isize) -> Self {
        Self::unmanaged_ptr(
            ptr.wrapping_byte_offset(delta)
                .map_or(std::ptr::null_mut(), |p| p.0.as_ptr()),
        )
    }

    pub fn managed_ptr(
        ptr: *mut u8,
        target_type: TypeDescription,
        pinned: bool,
        offset: Option<ByteOffset>,
    ) -> Self {
        Self::managed_ptr_with_owner(ptr, target_type, None, pinned, offset)
    }

    pub fn managed_ptr_with_owner(
        ptr: *mut u8,
        target_type: TypeDescription,
        owner: Option<ObjectRef<'gc>>,
        pinned: bool,
        offset: Option<ByteOffset>,
    ) -> Self {
        Self::ManagedPtr(StackManagedPtr::new(ManagedPtr::new(
            NonNull::new(ptr),
            target_type,
            owner,
            pinned,
            offset,
        )))
    }

    pub fn null() -> Self {
        Self::ObjectRef(ObjectRef(None))
    }

    pub fn size_bytes(&self) -> usize {
        match self {
            Self::ValueType(v) => v.size_bytes(),
            _ => size_of::<StackValue>(),
        }
    }

    pub fn string(gc: GCHandle<'gc>, s: CLRString) -> Self {
        Self::ObjectRef(ObjectRef::new(gc, HeapStorage::Str(s)))
    }

    /// Whether subtracting `other` from `self` computes an integer from a managed
    /// pointer's address. The difference against a pointer at a known address reveals
    /// the address, so the caller exposes the managed operands' storage first.
    pub fn pointer_difference_observes_address(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::ManagedPtr(_), Self::ManagedPtr(_)) => same_owner_offsets(self, other).is_none(),
            (Self::ManagedPtr(_), Self::UnmanagedPtr(_))
            | (Self::UnmanagedPtr(_), Self::ManagedPtr(_)) => true,
            _ => false,
        }
    }

    /// Returns the signed byte distance between pointer values without granting access.
    pub fn pointer_byte_offset(&self, origin: &Self) -> isize {
        pointer_difference(self, origin)
    }

    pub fn as_ptr(&self) -> *mut u8 {
        match self {
            Self::NativeInt(i) => {
                // SAFETY: F10.RawMemoryAccessValid — This reconstructs an unmanaged
                // address only. The integer does not root an allocation or grant an
                // access right; the eventual accessor/caller must supply provenance,
                // lifetime, range, and synchronization validity.
                unsafe { pointer::unmanaged_ptr_from_addr(*i as usize) }
            }
            Self::UnmanagedPtr(UnmanagedPtr(p)) => p.as_ptr(),
            Self::ManagedPtr(m) => {
                if m.is_null() {
                    std::ptr::null_mut()
                } else {
                    Self::managed_ptr_as_ptr(m)
                }
            }
            Self::TypedRef(slot) => {
                let value = slot.value();
                if value.is_null() {
                    std::ptr::null_mut()
                } else {
                    Self::managed_ptr_as_ptr(value)
                }
            }
            v => panic!("expected pointer on stack, received {:?}", v),
        }
    }

    fn managed_ptr_as_ptr(pointer: &ManagedPtr<'gc>) -> *mut u8 {
        pointer
            .observe_address()
            .map_or(std::ptr::null_mut(), NonNull::as_ptr)
    }

    pub fn try_as_i32(&self) -> Result<i32, ExecutionError> {
        match self {
            Self::Int32(i) => Ok(*i),
            Self::NativeInt(i) => Ok(*i as i32),
            v => Err(ExecutionError::TypeMismatch {
                expected: "Int32",
                actual: stack_value_kind(v).into(),
            }),
        }
    }

    pub fn as_i32(&self) -> i32 {
        match self {
            Self::Int32(i) => *i,
            Self::NativeInt(i) => *i as i32,
            v => panic!("expected Int32, received {:?}", v),
        }
    }

    pub fn as_i64(&self) -> i64 {
        match self {
            Self::Int64(i) => *i,
            v => panic!("expected Int64, received {:?}", v),
        }
    }

    pub fn as_f64(&self) -> f64 {
        match self {
            Self::NativeFloat(f) => *f,
            v => panic!("expected NativeFloat, received {:?}", v),
        }
    }

    pub fn try_as_isize(&self) -> Result<isize, ExecutionError> {
        match self {
            Self::NativeInt(i) => Ok(*i),
            Self::Int32(i) => Ok(*i as isize),
            v => Err(ExecutionError::TypeMismatch {
                expected: "NativeInt",
                actual: stack_value_kind(v).into(),
            }),
        }
    }

    pub fn as_isize(&self) -> isize {
        match self {
            Self::NativeInt(i) => *i,
            Self::Int32(i) => *i as isize,
            v => panic!("expected NativeInt, received {:?}", v),
        }
    }

    pub fn try_as_object_ref(&self) -> Result<ObjectRef<'gc>, ExecutionError> {
        match self {
            Self::ObjectRef(o) => Ok(*o),
            v => Err(ExecutionError::TypeMismatch {
                expected: "ObjectRef",
                actual: stack_value_kind(v).into(),
            }),
        }
    }

    pub fn as_object_ref(&self) -> ObjectRef<'gc> {
        match self {
            Self::ObjectRef(o) => *o,
            v => panic!("expected ObjectRef, received {:?}", v),
        }
    }

    pub fn try_as_managed_ptr(&self) -> Result<ManagedPtr<'gc>, ExecutionError> {
        match self {
            Self::ManagedPtr(m) => Ok(m.deref().clone()),
            v => Err(ExecutionError::TypeMismatch {
                expected: "ManagedPtr",
                actual: stack_value_kind(v).into(),
            }),
        }
    }

    pub fn as_managed_ptr(&self) -> ManagedPtr<'gc> {
        match self {
            Self::ManagedPtr(m) => m.deref().clone(),
            v => panic!("expected ManagedPtr, received {:?}", v),
        }
    }

    pub fn as_value_type(&self) -> Object<'gc> {
        match self {
            Self::ValueType(v) => Object::clone(v),
            v => panic!("expected ValueType, received {:?}", v),
        }
    }

    pub fn is_zero(&self) -> bool {
        matches!(self, Self::Int32(0) | Self::Int64(0) | Self::NativeInt(0))
    }

    /// CLI numeric opcodes (arithmetic, comparison, conversion, conditional
    /// branches) treat an enum exactly as its underlying integer type
    /// (ECMA-335 §III.1.1.1). An enum can land on the evaluation stack as a
    /// [`StackValue::ValueType`] — e.g. when read from a generic value-type slot
    /// such as `Dictionary<TKey, TEnum>` — so normalize such an operand to its
    /// underlying primitive before those operations. Non-enum values and other
    /// variants are returned unchanged.
    #[must_use]
    #[inline(always)]
    pub fn coerce_enum_to_underlying(self) -> Self {
        match self {
            StackValue::ValueType(obj) => Self::coerce_enum_value_type(obj),
            other => other,
        }
    }

    /// The struct case of [`Self::coerce_enum_to_underlying`], kept out of line so the inlined
    /// caller is only a tag test for every other variant.
    #[inline(never)]
    fn coerce_enum_value_type(obj: Box<Object<'gc>>) -> Self {
        match enum_value_type_to_underlying(&obj) {
            Some(coerced) => coerced,
            None => StackValue::ValueType(obj),
        }
    }

    /// Tests for null or zero. An `UnmanagedPtr` is never null: unmanaged null
    /// is `NativeInt(0)`, including a wrap-to-zero result from
    /// [`Self::unmanaged_ptr_offset`]. That result drops provenance, so a later
    /// reconstructed address requires prior exposure before dereferencing.
    pub fn is_null(&self) -> bool {
        match self {
            Self::ObjectRef(o) => o.0.is_none(),
            Self::ManagedPtr(m) => m.is_null(),
            Self::UnmanagedPtr(_) => false,
            _ => self.is_zero(),
        }
    }

    pub fn shr(self, other: Self, sgn: NumberSign) -> Result<Self, ExecutionError> {
        let amount = extract_shift_amount(other)?;
        shift_op!(self, amount, sgn, >>)
    }

    pub fn div(self, other: Self, sgn: NumberSign) -> Result<Self, StackValueError> {
        if other.is_zero() {
            return Err(ManagedExceptionError::divide_by_zero().into());
        }
        arithmetic_op!(self, other, sgn, /).map_err(StackValueError::from)
    }

    pub fn rem(self, other: Self, sgn: NumberSign) -> Result<Self, StackValueError> {
        if other.is_zero() {
            return Err(ManagedExceptionError::divide_by_zero().into());
        }
        arithmetic_op!(self, other, sgn, %).map_err(StackValueError::from)
    }

    pub fn compare(&self, other: &Self, sgn: NumberSign) -> Option<Ordering> {
        use NumberSign::*;
        use StackValue::*;
        match (self, other, sgn) {
            (Int32(l), Int32(r), Unsigned) => (*l as u32).partial_cmp(&(*r as u32)),
            (Int32(l), NativeInt(r), Unsigned) => (*l as u32 as usize).partial_cmp(&(*r as usize)),
            (NativeInt(l), Int32(r), Unsigned) => (*l as usize).partial_cmp(&(*r as u32 as usize)),
            (NativeInt(l), NativeInt(r), Unsigned) => (*l as usize).partial_cmp(&(*r as usize)),
            (Int64(l), Int64(r), Unsigned) => (*l as u64).partial_cmp(&(*r as u64)),
            (ManagedPtr(_) | UnmanagedPtr(_), NativeInt(_), Unsigned)
            | (NativeInt(_), ManagedPtr(_) | UnmanagedPtr(_), Unsigned) => {
                pointer_address(self).partial_cmp(&pointer_address(other))
            }
            _ => self.partial_cmp(other),
        }
    }

    pub fn checked_add(self, other: Self, sgn: NumberSign) -> Result<Self, StackValueError> {
        checked_arithmetic_op!(self, other, sgn, checked_add)
    }

    pub fn checked_sub(self, other: Self, sgn: NumberSign) -> Result<Self, StackValueError> {
        checked_arithmetic_op!(self, other, sgn, checked_sub)
    }

    pub fn checked_mul(self, other: Self, sgn: NumberSign) -> Result<Self, StackValueError> {
        checked_arithmetic_op!(self, other, sgn, checked_mul)
    }

    /// # Safety
    /// `ptr` must be a valid, aligned pointer to a value of the type specified by `t`.
    /// When `t` is `LoadType::Object`, the atomic object-storage precondition
    /// documented by [`Self::load_atomic`] also applies.
    pub unsafe fn load<'g>(
        guard: impl FnOnce() -> TransferGuard<'g>,
        ptr: *const u8,
        t: LoadType,
    ) -> Self {
        // SAFETY: F4.WidthAligned — this function's `# Safety` contract (valid and aligned for `t`, plus the object-storage rule) is `load_atomic`'s.
        unsafe { Self::load_atomic(guard, ptr, t, AtomicOrdering::Relaxed) }
    }

    /// # Safety
    /// `ptr` must be a valid, aligned pointer to a value of the type specified by `t`.
    /// Debug builds enforce this contract with `is_ptr_aligned_to_field`; release-build callers
    /// must uphold it. Managed-code instruction paths through `RawMemoryAccess` validate
    /// alignment before reaching this low-level operation.
    /// When `t` is `LoadType::Object`, the location must contain zero or a live
    /// object reference in the VM's atomic object-storage representation, with
    /// its pointer provenance and tagged cross-arena form intact.
    /// The caller must hold the GC lifetime and synchronization required to
    /// retain that object through use of the returned `StackValue`.
    ///
    /// Loads a value from a raw pointer using atomic operations.
    /// Note: This uses `AtomicT::from_ptr` which is supported in recent Rust versions.
    /// Also, it does not ensure that the appropriate locks are held for the memory being accessed.
    ///
    /// `guard` is called for the transfer alone: an object reference is decoded, which
    /// can take an arena lease, after the guard is dropped.
    pub unsafe fn load_atomic<'g>(
        guard: impl FnOnce() -> TransferGuard<'g>,
        ptr: *const u8,
        t: LoadType,
        ordering: AtomicOrdering,
    ) -> Self {
        debug_assert!(!ptr.is_null(), "Attempted to load from a null pointer");
        debug_assert!(
            is_ptr_aligned_to_field(ptr, load_type_alignment(t)),
            "Alignment violation: StackValue::load_atomic: ptr {:p} is not aligned to {} bytes",
            ptr,
            load_type_alignment(t)
        );

        if t == LoadType::Object {
            // Object storage carries GC-pointer provenance and may use the
            // tagged cross-arena form, so use pointer atomics instead of
            // converting it through an integer-sized atomic.
            validate_atomic_access(ptr, true);
            // SAFETY: F4.WidthAligned — `t` is `Object`, so this function's `# Safety` contract makes `ptr` an initialized pointer slot aligned for `AtomicPtr`; the debug assertion above checks the alignment.
            let stored_ptr = unsafe {
                let _guard = guard();
                dotnet_utils::sync::AtomicPtr::<u8>::from_ptr(ptr.cast_mut().cast::<*mut u8>())
                    .load(ordering)
            };
            // SAFETY: F11.CliLoadKindMatchesStorage — `t` is `Object`, so this function's `# Safety` contract makes `stored_ptr` zero or a live object reference in storage form, as `from_storage_ptr` requires.
            let object = unsafe { ObjectRef::from_storage_ptr(stored_ptr) };
            return Self::ObjectRef(object);
        }

        let size = match t {
            LoadType::Int8 | LoadType::UInt8 => 1,
            LoadType::Int16 | LoadType::UInt16 => 2,
            LoadType::Int32 | LoadType::UInt32 | LoadType::Float32 => 4,
            LoadType::Int64 | LoadType::Float64 => 8,
            LoadType::IntPtr => size_of::<isize>(),
            LoadType::Object => unreachable!("object loads preserve pointer provenance"),
        };

        // SAFETY: F4.WidthAligned — `size` is the width of `t`, and this function's `# Safety` contract makes `ptr` valid and aligned for it.
        let val = unsafe { StandardAtomicAccess::load_atomic_sized(&guard(), ptr, size, ordering) };

        // SAFETY: F11.CliLoadKindMatchesStorage — `t` is not `Object` (handled above), and `val` was loaded at `t`'s width, so it is decoded with the matching kind.
        unsafe { CtsToCli::widen_load_atomic_raw(t, val) }
    }

    /// # Safety
    /// `ptr` must be a valid, aligned pointer to a location with sufficient space for the type specified by `t`.
    /// When `t` is `StoreType::Object`, the stored object reference must be
    /// live for the destination VM storage's lifetime; the caller must ensure
    /// the synchronization and GC rooting required by that storage.
    pub unsafe fn store<'g>(
        self,
        guard: impl FnOnce() -> TransferGuard<'g>,
        ptr: *mut u8,
        t: StoreType,
    ) {
        // SAFETY: F4.WidthAligned — this function's `# Safety` contract (valid and aligned for `t`, plus the object-storage rule) is `store_atomic`'s.
        unsafe {
            self.store_atomic(guard, ptr, t, AtomicOrdering::Relaxed);
        }
    }

    /// # Safety
    /// `ptr` must be a valid, aligned pointer to a location with sufficient space for the type specified by `t`.
    /// When `t` is `StoreType::Object`, the stored reference must remain live
    /// for the destination storage's lifetime, with the synchronization and
    /// GC rooting required by that storage.
    /// Debug builds enforce this contract with `is_ptr_aligned_to_field`; release-build callers
    /// must uphold it. Managed-code instruction paths through `RawMemoryAccess` validate
    /// alignment before reaching this low-level operation.
    /// Stores a value to a raw pointer using atomic operations.
    /// Note: This uses `AtomicT::from_ptr` which is supported in recent Rust versions.
    /// Also, it does not ensure that the appropriate locks are held for the memory being accessed.
    ///
    /// `guard` is called for the transfer alone: an object reference is encoded, which
    /// can take an arena lease, before the guard exists.
    pub unsafe fn store_atomic<'g>(
        self,
        guard: impl FnOnce() -> TransferGuard<'g>,
        ptr: *mut u8,
        t: StoreType,
        ordering: AtomicOrdering,
    ) {
        debug_assert!(!ptr.is_null(), "Attempted to store to a null pointer");
        debug_assert!(
            is_ptr_aligned_to_field(ptr, store_type_alignment(t)),
            "Alignment violation: StackValue::store_atomic: ptr {:p} is not aligned to {} bytes",
            ptr,
            store_type_alignment(t)
        );

        if t == StoreType::Object {
            let object_ptr = self.as_object_ref().to_storage_ptr();
            validate_atomic_access(ptr.cast_const(), true);
            // SAFETY: F4.WidthAligned — `t` is `Object`, so this function's `# Safety` contract makes `ptr` a valid pointer slot aligned for `AtomicPtr`; the debug assertion above checks the alignment.
            unsafe {
                let _guard = guard();
                dotnet_utils::sync::AtomicPtr::<u8>::from_ptr(ptr.cast::<*mut u8>())
                    .store(object_ptr, ordering);
            }
            return;
        }

        let (val, size) = match t {
            StoreType::Int8 => (self.as_i32() as u64, 1),
            StoreType::Int16 => (self.as_i32() as u64, 2),
            StoreType::Int32 => (self.as_i32() as u64, 4),
            StoreType::Int64 => (self.as_i64() as u64, 8),
            StoreType::Float32 => ((self.as_f64() as f32).to_bits() as u64, 4),
            StoreType::Float64 => (self.as_f64().to_bits(), 8),
            StoreType::IntPtr => (self.as_isize() as u64, size_of::<isize>()),
            StoreType::Object => unreachable!("object stores preserve pointer provenance"),
        };

        // SAFETY: F4.WidthAligned — `size` is the width of `t`, and this function's `# Safety` contract makes `ptr` valid and aligned for it.
        unsafe {
            StandardAtomicAccess::store_atomic_sized(&guard(), ptr, size, val, ordering);
        }
    }
}

const fn load_type_alignment(t: LoadType) -> usize {
    match t {
        LoadType::Int8 | LoadType::UInt8 => 1,
        LoadType::Int16 | LoadType::UInt16 => align_of::<i16>(),
        LoadType::Int32 | LoadType::UInt32 => align_of::<i32>(),
        LoadType::Int64 => align_of::<i64>(),
        LoadType::Float32 => align_of::<f32>(),
        LoadType::Float64 => align_of::<f64>(),
        LoadType::IntPtr => align_of::<isize>(),
        LoadType::Object => align_of::<dotnet_utils::sync::AtomicPtr<u8>>(),
    }
}

const fn store_type_alignment(t: StoreType) -> usize {
    match t {
        StoreType::Int8 => 1,
        StoreType::Int16 => align_of::<i16>(),
        StoreType::Int32 => align_of::<i32>(),
        StoreType::Int64 => align_of::<i64>(),
        StoreType::Float32 => align_of::<f32>(),
        StoreType::Float64 => align_of::<f64>(),
        StoreType::IntPtr => align_of::<isize>(),
        StoreType::Object => align_of::<dotnet_utils::sync::AtomicPtr<u8>>(),
    }
}
impl Default for StackValue<'_> {
    fn default() -> Self {
        Self::null()
    }
}
impl<'gc> PartialEq for StackValue<'gc> {
    fn eq(&self, other: &Self) -> bool {
        use StackValue::*;
        match (self, other) {
            (Int32(l), Int32(r)) => l == r,
            (Int32(l), NativeInt(r)) => (*l as isize) == *r,
            (Int64(l), Int64(r)) => l == r,
            (NativeInt(l), Int32(r)) => *l == (*r as isize),
            (NativeInt(l), NativeInt(r)) => l == r,
            (NativeFloat(l), NativeFloat(r)) => l == r,
            (ManagedPtr(l), ManagedPtr(r)) => l == r,
            (ManagedPtr(_), NativeInt(_) | UnmanagedPtr(_))
            | (UnmanagedPtr(_), ManagedPtr(_) | UnmanagedPtr(_) | NativeInt(_))
            | (NativeInt(_), ManagedPtr(_) | UnmanagedPtr(_)) => {
                pointer_address(self) == pointer_address(other)
            }
            (ObjectRef(l), ObjectRef(r)) => l == r,
            (ValueType(l), ValueType(r)) => l == r,
            _ => false,
        }
    }
}

impl<'gc> PartialOrd for StackValue<'gc> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        use StackValue::*;
        match (self, other) {
            (Int32(l), Int32(r)) => l.partial_cmp(r),
            (Int32(l), NativeInt(r)) => (*l as isize).partial_cmp(r),
            (Int64(l), Int64(r)) => l.partial_cmp(r),
            (NativeInt(l), Int32(r)) => l.partial_cmp(&(*r as isize)),
            (NativeInt(l), NativeInt(r)) => l.partial_cmp(r),
            (NativeFloat(l), NativeFloat(r)) => l.partial_cmp(r),
            (ManagedPtr(l), ManagedPtr(r))
                if l.origin() == r.origin()
                    && matches!(l.pointer_offset(), PointerOffset::Managed(_)) =>
            {
                l.partial_cmp(r)
            }
            (ManagedPtr(_) | UnmanagedPtr(_), ManagedPtr(_) | UnmanagedPtr(_)) => {
                pointer_address(self).partial_cmp(&pointer_address(other))
            }
            (ManagedPtr(_) | UnmanagedPtr(_), NativeInt(_))
            | (NativeInt(_), ManagedPtr(_) | UnmanagedPtr(_)) => pointer_address(self)
                .map(|address| address as isize)
                .partial_cmp(&pointer_address(other).map(|address| address as isize)),
            (ObjectRef(l), ObjectRef(r)) => l.partial_cmp(r),
            _ => None,
        }
    }
}

fn managed_offset_error() -> ExecutionError {
    ExecutionError::NotImplemented(
        "managed pointer offset is unrepresentable (outside the compact displacement range or overflow or null cached address)".into(),
    )
}

fn managed_offset<'gc>(
    m: StackManagedPtr<'gc>,
    bytes: isize,
) -> Result<StackValue<'gc>, ExecutionError> {
    m.into_inner()
        .checked_offset(bytes)
        .map(|ptr| StackValue::ManagedPtr(StackManagedPtr::new(ptr)))
        .map_err(|_| managed_offset_error())
}

impl<'gc> Add for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn add(self, rhs: Self) -> Self::Output {
        use StackValue::*;
        match (self, rhs) {
            (Int32(i), ManagedPtr(m)) | (ManagedPtr(m), Int32(i)) => managed_offset(m, i as isize),
            (NativeInt(i), ManagedPtr(m)) | (ManagedPtr(m), NativeInt(i)) => managed_offset(m, i),
            (Int32(i), UnmanagedPtr(u)) | (UnmanagedPtr(u), Int32(i)) => {
                Ok(Self::unmanaged_ptr_offset(u, i as isize))
            }
            (NativeInt(i), UnmanagedPtr(u)) | (UnmanagedPtr(u), NativeInt(i)) => {
                Ok(Self::unmanaged_ptr_offset(u, i))
            }
            (l, r) => wrapping_arithmetic_op!(l, r, wrapping_add, +),
        }
    }
}

impl<'gc> Sub for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn sub(self, rhs: Self) -> Self::Output {
        use StackValue::*;
        match (self, rhs) {
            (ManagedPtr(m), Int32(i)) => managed_offset(
                m,
                (i as isize)
                    .checked_neg()
                    .ok_or_else(managed_offset_error)?,
            ),
            (ManagedPtr(m), NativeInt(i)) => {
                managed_offset(m, i.checked_neg().ok_or_else(managed_offset_error)?)
            }
            (ManagedPtr(m), Int64(i)) => {
                let bytes = i
                    .checked_neg()
                    .and_then(|n| isize::try_from(n).ok())
                    .ok_or_else(managed_offset_error)?;
                managed_offset(m, bytes)
            }
            (UnmanagedPtr(u), Int32(i)) => {
                Ok(Self::unmanaged_ptr_offset(u, (i as isize).wrapping_neg()))
            }
            (UnmanagedPtr(u), NativeInt(i)) => Ok(Self::unmanaged_ptr_offset(u, i.wrapping_neg())),
            (UnmanagedPtr(lhs), UnmanagedPtr(rhs)) => Ok(NativeInt(pointer_difference(
                &UnmanagedPtr(lhs),
                &UnmanagedPtr(rhs),
            ))),
            (NativeInt(lhs), UnmanagedPtr(rhs)) => Ok(NativeInt(pointer_difference(
                &NativeInt(lhs),
                &UnmanagedPtr(rhs),
            ))),
            (UnmanagedPtr(lhs), ManagedPtr(rhs)) => Ok(NativeInt(pointer_difference(
                &UnmanagedPtr(lhs),
                &ManagedPtr(rhs),
            ))),
            (ManagedPtr(lhs), UnmanagedPtr(rhs)) => Ok(NativeInt(pointer_difference(
                &ManagedPtr(lhs),
                &UnmanagedPtr(rhs),
            ))),
            (ManagedPtr(m1), ManagedPtr(m2)) => Ok(NativeInt(pointer_difference(
                &ManagedPtr(m1),
                &ManagedPtr(m2),
            ))),
            (l, r) => wrapping_arithmetic_op!(l, r, wrapping_sub, -),
        }
    }
}

impl<'gc> Mul for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn mul(self, rhs: Self) -> Self::Output {
        wrapping_arithmetic_op!(self, rhs, wrapping_mul, *)
    }
}

impl<'gc> BitAnd for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn bitand(self, rhs: Self) -> Self::Output {
        bitwise_op!(self, rhs, &)
    }
}

impl<'gc> BitOr for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn bitor(self, rhs: Self) -> Self::Output {
        bitwise_op!(self, rhs, |)
    }
}

impl<'gc> BitXor for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn bitxor(self, rhs: Self) -> Self::Output {
        bitwise_op!(self, rhs, ^)
    }
}

impl<'gc> Shl for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn shl(self, rhs: Self) -> Self::Output {
        let amount = extract_shift_amount(rhs)?;
        match self {
            StackValue::Int32(i) => Ok(StackValue::Int32(i << amount)),
            StackValue::Int64(i) => Ok(StackValue::Int64(i << amount)),
            StackValue::NativeInt(i) => Ok(StackValue::NativeInt(i << amount)),
            v => Err(ExecutionError::TypeMismatch {
                expected: "shift target (Int32, Int64, NativeInt)",
                actual: stack_value_kind(&v).into(),
            }),
        }
    }
}

impl<'gc> Not for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn not(self) -> Self::Output {
        use StackValue::*;
        match self {
            Int32(i) => Ok(Int32(!i)),
            Int64(i) => Ok(Int64(!i)),
            NativeInt(i) => Ok(NativeInt(!i)),
            v => Err(ExecutionError::TypeMismatch {
                expected: "not operand (Int32, Int64, NativeInt)",
                actual: stack_value_kind(&v).into(),
            }),
        }
    }
}

impl<'gc> Neg for StackValue<'gc> {
    type Output = Result<Self, ExecutionError>;
    fn neg(self) -> Self::Output {
        use StackValue::*;
        match self {
            // `neg` of the smallest integer is itself (ECMA-335 III.3.50).
            Int32(i) => Ok(Int32(i.wrapping_neg())),
            Int64(i) => Ok(Int64(i.wrapping_neg())),
            NativeInt(i) => Ok(NativeInt(i.wrapping_neg())),
            NativeFloat(f) => Ok(NativeFloat(-f)),
            v => Err(ExecutionError::TypeMismatch {
                expected: "neg operand (Int32, Int64, NativeInt, NativeFloat)",
                actual: stack_value_kind(&v).into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer::{FrameHomeSerial, PointerOrigin};

    #[test]
    fn neg_of_the_smallest_integer_is_itself() {
        for smallest in [
            StackValue::Int32(i32::MIN),
            StackValue::Int64(i64::MIN),
            StackValue::NativeInt(isize::MIN),
        ] {
            assert_eq!((-smallest.clone()).unwrap(), smallest);
        }
    }

    #[test]
    fn test_stack_value_arithmetic() {
        let v1 = StackValue::Int32(10);
        let v2 = StackValue::Int32(20);

        let sum = (v1.clone() + v2.clone()).unwrap();
        assert_eq!(sum, StackValue::Int32(30));

        let v3 = StackValue::Int32(30);
        let v4 = StackValue::Int32(10);
        let diff = (v3 - v4).unwrap();
        assert_eq!(diff, StackValue::Int32(20));

        // Test division by zero
        let v_zero = StackValue::Int32(0);
        let res = v1.div(v_zero, NumberSign::Signed);
        assert!(res.is_err());
        let err = res.unwrap_err();
        assert_eq!(
            err,
            StackValueError::ManagedException(ManagedExceptionError::divide_by_zero())
        );

        // Test checked overflow
        let v_max = StackValue::Int32(i32::MAX);
        let v_one = StackValue::Int32(1);
        let res = v_max.checked_add(v_one, NumberSign::Signed);
        assert!(res.is_err());
        let err = res.unwrap_err();
        assert_eq!(
            err,
            StackValueError::ManagedException(ManagedExceptionError::overflow())
        );
    }

    #[test]
    fn managed_pointer_numeric_operations_use_cached_non_heap_address() {
        let mut storage = [0u8; 8];
        let base = NonNull::new(storage.as_mut_ptr()).unwrap();
        let address = NonNull::new(base.as_ptr().wrapping_add(3)).unwrap();
        let ptr = ManagedPtr::new(
            Some(address),
            TypeDescription::NULL,
            None,
            false,
            Some(ByteOffset::new(3)),
        )
        .with_origin(PointerOrigin::FrameHome(FrameHomeSerial::new(1)));
        let managed = StackValue::ManagedPtr(ptr.into());
        let numeric = StackValue::NativeInt(address.as_ptr().addr() as isize);

        assert_eq!(managed, numeric);
        assert_eq!(managed.partial_cmp(&numeric), Some(Ordering::Equal));

        let difference = (managed.clone() - managed).unwrap();
        assert_eq!(difference, StackValue::NativeInt(0));
    }

    #[test]
    fn signed_managed_pointer_arithmetic_comparison_and_difference() {
        let mut storage = [42u8; 4];
        let base = NonNull::new(storage.as_mut_ptr()).unwrap();
        let ptr = ManagedPtr::new_frame_home(
            base,
            TypeDescription::NULL,
            FrameHomeSerial::FIRST,
            ByteOffset::ZERO,
            false,
        );
        let origin = StackValue::ManagedPtr(ptr.into());
        let before = (origin.clone() - StackValue::Int32(1)).unwrap();
        assert!(before < origin);
        assert_eq!(
            (before.clone() - origin.clone()).unwrap(),
            StackValue::NativeInt(-1)
        );
        assert_eq!(
            (origin.clone() - before.clone()).unwrap(),
            StackValue::NativeInt(1)
        );
        assert_eq!((before + StackValue::Int32(1)).unwrap(), origin);
        let extreme = (origin.clone() + StackValue::Int32(i32::MIN)).unwrap();
        assert!(extreme < origin);
        assert_eq!(extreme.pointer_byte_offset(&origin), i32::MIN as isize);
        assert_eq!(
            origin.pointer_byte_offset(&extreme),
            (i32::MIN as isize).wrapping_neg()
        );
    }

    #[test]
    fn typed_reference_slot_copy_retains_type_lifetime_and_pointer_origin() {
        let type_desc = Arc::new(TypeDescription::NULL);
        let origin = PointerOrigin::FrameHome(FrameHomeSerial::new(7));
        let ptr = ManagedPtr::new(
            Some(NonNull::dangling()),
            TypeDescription::NULL,
            None,
            false,
            Some(ByteOffset::new(3)),
        )
        .with_origin(origin.clone());
        let slot = TypedReferenceSlot::new(ptr.into(), Arc::clone(&type_desc));

        let copied = slot.clone();

        assert!(Arc::ptr_eq(slot.type_desc(), copied.type_desc()));
        assert_eq!(Arc::strong_count(&type_desc), 3);
        assert_eq!(slot.value().origin(), &origin);
        assert_eq!(copied.value().origin(), &origin);
        assert_eq!(slot.value().byte_offset().unwrap(), ByteOffset::new(3));
        assert_eq!(copied.value().byte_offset().unwrap(), ByteOffset::new(3));
    }

    #[test]
    fn uninitialized_typed_reference_has_a_distinct_stack_kind() {
        assert_eq!(
            stack_value_kind(&StackValue::UninitializedTypedRef),
            "UninitializedTypedRef"
        );
    }
}
