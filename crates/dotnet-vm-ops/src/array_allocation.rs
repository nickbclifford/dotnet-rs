//! Allocation of arrays of any shape, shared by the array constructors and `Array.CreateInstance`.
use crate::ops::{ExceptionOps, TypeLayoutOps};
use dotnet_types::{error::TypeResolutionError, generics::ConcreteType};
use dotnet_value::{
    layout::HasLayout,
    object::{ArrayShape, ArrayShapeError, Vector},
};
use dotnet_vm_data::StepResult;

const OVERFLOW_MSG: &str = "Arithmetic operation resulted in an overflow.";
const ARRAY_DIMENSIONS_MSG: &str = "Array dimensions exceeded supported range.";
const UPPER_BOUND_MSG: &str =
    "Higher indices will exceed Int32.MaxValue because of large lower bound and/or length.";
/// The largest element storage the VM allocates for one array.
const MAX_STORAGE_BYTES: usize = 0x7FFF_FFFF;

/// A zeroed array of `shape`, or the exception the CLR throws for dimensions it cannot have.
///
/// The array is not on the heap yet: the caller passes it to `MemoryOps::alloc_vec_ref`.
pub fn new_array<'gc, T: ExceptionOps<'gc> + TypeLayoutOps>(
    ctx: &mut T,
    element: ConcreteType,
    shape: Result<ArrayShape, ArrayShapeError>,
) -> Result<Vector<'gc>, StepResult> {
    let shape = shape.map_err(|error| {
        let (exception, message) = match error {
            ArrayShapeError::NegativeLength => ("System.OverflowException", OVERFLOW_MSG),
            ArrayShapeError::UpperBoundOverflow => {
                ("System.ArgumentOutOfRangeException", UPPER_BOUND_MSG)
            }
            ArrayShapeError::TooLarge => ("System.OutOfMemoryException", ARRAY_DIMENSIONS_MSG),
        };
        ctx.throw_by_name_with_message(exception, message)
    })?;
    let layout = match shape.total_length() {
        Some(length) => ctx.array_layout(element.clone(), length),
        None => Err(TypeResolutionError::MassiveAllocation(
            ARRAY_DIMENSIONS_MSG.into(),
        )),
    };
    match layout {
        Ok(layout) if layout.size().as_usize() <= MAX_STORAGE_BYTES => {
            let storage = vec![0; layout.size().as_usize()];
            Ok(Vector::with_shape(element, layout, storage, shape))
        }
        Ok(_) | Err(TypeResolutionError::MassiveAllocation(_)) => {
            Err(ctx.throw_by_name_with_message("System.OutOfMemoryException", ARRAY_DIMENSIONS_MSG))
        }
        Err(error) => Err(StepResult::Error(error.into())),
    }
}
