//! String intrinsic handlers.
//!
//! This crate provides `#[dotnet_intrinsic]` and `#[dotnet_intrinsic_field]`
//! handlers for core `System.String` runtime behavior, including constructors,
//! indexing and length accessors, equality and hashing, and slicing and search.
//! The span crate registers the implicit conversion from string to `ReadOnlySpan<char>`.
//!
//! ## Host Trait
//!
//! VM contexts integrating these handlers implement [`IntrinsicStringHost<'gc>`].
//! It adds scoped access to span backing bytes for string constructors and concatenation.
//!
//! See `docs/BUILD_TIME_CODE_GENERATION.md` for how `#[dotnet_intrinsic]`
//! handlers are discovered and wired into generated intrinsic dispatch tables.

use dotnet_types::{TypeDescription, error::IntrinsicError};
use dotnet_value::object::Object;
use dotnet_vm_ops::{NULL_REF_MSG, ops::StringIntrinsicHost as VmStringIntrinsicHost};

pub mod accessors;
pub mod constructors;
pub mod interning;
pub mod operations;
pub mod search;
pub(crate) mod simd;

pub trait IntrinsicStringHost<'gc>: VmStringIntrinsicHost<'gc> {
    fn string_with_span_data<R, F: FnOnce(&[u8]) -> R>(
        &self,
        span: Object<'_>,
        element_type: TypeDescription,
        element_size: usize,
        f: F,
    ) -> Result<R, IntrinsicError>;
}

#[inline]
pub(crate) fn extend_from_utf16_ne_bytes(dest: &mut Vec<u16>, bytes: &[u8]) {
    dest.extend(
        bytes
            .chunks_exact(2)
            .map(|chunk| u16::from_ne_bytes([chunk[0], chunk[1]])),
    );
}

/// Push a string result whose empty case is specified to return string.Empty. The canonical
/// empty string is installed before the canonical service accepts requests, so this never
/// suspends after the caller consumed its operands.
pub(crate) fn push_string_or_empty<'gc, T: dotnet_vm_ops::ops::StringStackOps<'gc>>(
    ctx: &mut T,
    chars: Vec<u16>,
) {
    if chars.is_empty() {
        ctx.push_empty_string();
    } else {
        ctx.push_string(dotnet_value::CLRString::new(chars));
    }
}
