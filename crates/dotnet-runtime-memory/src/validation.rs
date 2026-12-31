use dotnet_types::error::MemoryAccessError;
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, LayoutRef, Scalar},
};

/// Every reference the result will decode must have the same representation
/// in the source. Non-reference reads impose no such requirement.
pub fn check_read_safety(
    result_layout: &LayoutManager,
    src_layout: Option<LayoutRef<'_>>,
    src_ptr_offset: usize,
) -> Result<(), MemoryAccessError> {
    let Some(source) = src_layout else {
        return Ok(());
    };
    LayoutRef::from(result_layout).try_for_each_reference(
        0..result_layout.size().as_usize(),
        |offset, kind| {
            let start = src_ptr_offset
                .checked_add(offset)
                .ok_or(MemoryAccessError::InvalidOrigin)?;
            if !source.has_reference_at(start, kind) {
                return Err(MemoryAccessError::TypeMismatch(
                    format!("Cannot read {kind:?} from incompatible storage at offset {start}")
                        .into(),
                ));
            }
            check_alignment(start, kind)
        },
    )
}

/// A typed write must replace each affected reference in full, with the same kind.
pub(crate) fn validate_ref_integrity(
    dest: LayoutRef<'_>,
    offset: usize,
    src: &LayoutManager,
) -> Result<(), MemoryAccessError> {
    let end = offset
        .checked_add(src.size().as_usize())
        .ok_or(MemoryAccessError::InvalidOrigin)?;
    validate_reference_write(dest, offset..end, Some((src.into(), 0)), true)
}

/// A byte copy can move unaligned slots. It must still write each slot in full
/// and preserve its kind. An unmanaged source has no layout to check.
pub fn validate_bulk_copy(
    dest: LayoutRef<'_>,
    range: std::ops::Range<usize>,
    source: Option<(LayoutRef<'_>, usize)>,
) -> Result<(), MemoryAccessError> {
    validate_reference_write(dest, range, source, false)
}

fn validate_reference_write(
    dest: LayoutRef<'_>,
    range: std::ops::Range<usize>,
    source: Option<(LayoutRef<'_>, usize)>,
    require_alignment: bool,
) -> Result<(), MemoryAccessError> {
    dest.try_for_each_reference(range.clone(), |start, kind| {
        if start < range.start || range.end - start < kind.size_const() {
            return Err(MemoryAccessError::TypeMismatch(
                format!("Write partially overwrites {kind:?} at offset {start}").into(),
            ));
        }
        if let Some((layout, offset)) = source {
            let at = offset
                .checked_add(start - range.start)
                .ok_or(MemoryAccessError::InvalidOrigin)?;
            if !layout.has_reference_at(at, kind) {
                return Err(MemoryAccessError::TypeMismatch(
                    format!("Cannot overwrite {kind:?} with incompatible data at offset {start}")
                        .into(),
                ));
            }
        }
        if require_alignment {
            check_alignment(start, kind)?;
        }
        Ok(())
    })
}

fn check_alignment(offset: usize, kind: &Scalar) -> Result<(), MemoryAccessError> {
    if offset.is_multiple_of(kind.alignment()) {
        Ok(())
    } else {
        Err(MemoryAccessError::UnalignedAccess(offset))
    }
}

pub(crate) fn extract_int(val: StackValue) -> Result<i32, MemoryAccessError> {
    let val = val.coerce_enum_to_underlying();
    match val {
        StackValue::Int32(v) => Ok(v),
        _ => Err(MemoryAccessError::TypeMismatch(
            format!("Expected Int32, got {:?}", val).into(),
        )),
    }
}

pub(crate) fn extract_long(val: StackValue) -> Result<i64, MemoryAccessError> {
    let val = val.coerce_enum_to_underlying();
    match val {
        StackValue::Int64(v) => Ok(v),
        _ => Err(MemoryAccessError::TypeMismatch(
            format!("Expected Int64, got {:?}", val).into(),
        )),
    }
}

pub(crate) fn extract_native_int(val: StackValue) -> Result<isize, MemoryAccessError> {
    let val = val.coerce_enum_to_underlying();
    match val {
        StackValue::NativeInt(v) => Ok(v),
        // A native-integer store is a pointer-to-integer boundary: expose the
        // provenance so a later integer load can be used to access the pointer.
        StackValue::UnmanagedPtr(p) => Ok(p.0.as_ptr().expose_provenance() as isize),
        _ => Err(MemoryAccessError::TypeMismatch(
            format!("Expected NativeInt, got {:?}", val).into(),
        )),
    }
}

pub(crate) fn extract_float(val: StackValue) -> Result<f64, MemoryAccessError> {
    match val {
        StackValue::NativeFloat(v) => Ok(v),
        _ => Err(MemoryAccessError::TypeMismatch(
            format!("Expected NativeFloat, got {:?}", val).into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dotnet_value::{ManagedPtr, ObjectRef, layout::ArrayLayoutManager};

    fn array(kind: Scalar, length: usize) -> LayoutManager {
        ArrayLayoutManager {
            element_layout: LayoutManager::Scalar(kind).into(),
            length,
        }
        .into()
    }

    #[test]
    fn equal_byte_counts_do_not_make_reference_kinds_interchangeable() {
        let byref = LayoutManager::Scalar(Scalar::ManagedPtr);
        let objects = array(Scalar::ObjectRef, ManagedPtr::SIZE / ObjectRef::SIZE);
        for (src, dst) in [(&byref, &objects), (&objects, &byref)] {
            assert_eq!(src.size(), dst.size());
            assert!(check_read_safety(dst, Some(src.into()), 0).is_err());
            assert!(validate_ref_integrity(dst.into(), 0, src).is_err());
            assert_eq!(check_read_safety(src, Some(src.into()), 0), Ok(()));
            assert_eq!(validate_ref_integrity(src.into(), 0, src), Ok(()));
        }
    }

    #[test]
    fn bulk_copies_match_slots_relative_to_both_operands() {
        let objects = array(Scalar::ObjectRef, 4);
        let byref = LayoutManager::Scalar(Scalar::ManagedPtr);
        let word = ObjectRef::SIZE;
        let dest = LayoutRef::from(&objects);
        let first_two = 0..2 * word;
        assert_eq!(
            validate_bulk_copy(dest, first_two.clone(), Some((dest, word))),
            Ok(())
        );
        assert!(validate_bulk_copy(dest, first_two.clone(), Some((dest, 1))).is_err());
        assert!(validate_bulk_copy(dest, first_two, Some(((&byref).into(), 0))).is_err());
        assert!(validate_bulk_copy(dest, 1..word, None).is_err());
        assert!(validate_bulk_copy(dest, word..word + 1, None).is_err());
    }

    #[test]
    fn every_byte_of_a_repeated_managed_pointer_is_protected() {
        let slots = array(Scalar::ManagedPtr, 2);
        let byte = LayoutManager::Scalar(Scalar::UInt8);
        for offset in 0..slots.size().as_usize() {
            assert!(
                validate_ref_integrity((&slots).into(), offset, &byte).is_err(),
                "byte {offset}"
            );
        }
        let byref = LayoutManager::Scalar(Scalar::ManagedPtr);
        assert_eq!(
            validate_ref_integrity((&slots).into(), ManagedPtr::SIZE, &byref),
            Ok(())
        );
        assert!(validate_ref_integrity((&slots).into(), ObjectRef::SIZE, &byref).is_err());
    }
}
