use dotnet_types::TypeDescription;
use dotnet_types::error::ExecutionError;
use dotnet_types::error::MemoryAccessError;
use dotnet_utils::ByteOffset;
use dotnet_value::pointer::PointerOrigin;
use dotnet_vm_ops::ops::PInvokeContext;
use libffi::middle::Cif;
use std::{
    alloc::{Layout, alloc_zeroed, dealloc},
    mem::{align_of, size_of},
    ptr::NonNull,
};

/// A `ref` argument into another thread's arena. Native code receives the address of `copy`,
/// because a lease on that arena cannot last for the whole call.
pub(crate) struct CopiedRef<'gc> {
    pub(crate) origin: PointerOrigin<'gc>,
    pub(crate) offset: ByteOffset,
    pub(crate) original: Vec<u8>,
    pub(crate) copy: Vec<u8>,
}

impl<'gc> CopiedRef<'gc> {
    /// Writes back only the bytes native code changed, so that a concurrent write to the rest
    /// of the object is not undone.
    pub(crate) fn write_back(
        &self,
        ctx: &mut dyn PInvokeContext<'gc>,
    ) -> Result<(), MemoryAccessError> {
        for (start, bytes) in changed_runs(&self.original, &self.copy) {
            let offset = self.offset + ByteOffset::new(start);
            // SAFETY: F10.RawMemoryAccessValid — the origin owns its storage, and the memory
            // layer checks the range against it.
            unsafe { ctx.write_bytes(self.origin.clone(), offset, bytes) }?;
        }
        Ok(())
    }
}

/// The maximal runs of bytes in `current` that differ from `original`, with their offsets.
pub(crate) fn changed_runs<'a>(
    original: &'a [u8],
    current: &'a [u8],
) -> impl Iterator<Item = (usize, &'a [u8])> {
    let changed = move |i: &usize| original[*i] != current[*i];
    let mut next = 0;
    std::iter::from_fn(move || {
        let start = (next..current.len()).find(changed)?;
        next = (start..current.len())
            .find(|i| !changed(i))
            .unwrap_or(current.len());
        Some((start, &current[start..next]))
    })
}

/// Native, call-scoped representation of a `typedref` input parameter.
///
/// This is deliberately not VM storage. `value` and `type_handle` borrow the
/// live [`TypedReferenceSlot`](dotnet_value::TypedReferenceSlot) being
/// marshaled, and must not outlive the synchronous libffi call.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct PInvokeTypedReferenceAbi {
    pub(crate) value: *mut u8,
    pub(crate) type_handle: *const TypeDescription,
}

/// Storage for one native argument. libffi receives its address while further arguments are added to
/// the same list, so every variant keeps its bytes in an allocation of its own.
pub(crate) enum TempBuffer {
    I32(Box<i32>),
    I64(Box<i64>),
    Isize(Box<isize>),
    F64(Box<f64>),
    Ptr(Box<*mut u8>),
    Bytes(Vec<u8>),
    TypedReference(Box<PInvokeTypedReferenceAbi>),
}

impl TempBuffer {
    fn kind_name(&self) -> &'static str {
        match self {
            TempBuffer::I32(_) => "i32",
            TempBuffer::I64(_) => "i64",
            TempBuffer::Isize(_) => "isize",
            TempBuffer::F64(_) => "f64",
            TempBuffer::Ptr(_) => "ptr",
            TempBuffer::Bytes(_) => "bytes",
            TempBuffer::TypedReference(_) => "typedref",
        }
    }

    pub(crate) fn as_i32(&self) -> Result<&i32, ExecutionError> {
        match self {
            TempBuffer::I32(val) => Ok(val),
            _ => Err(ExecutionError::TypeMismatch {
                expected: "P/Invoke temp buffer i32",
                actual: self.kind_name().into(),
            }),
        }
    }

    pub(crate) fn as_i64(&self) -> Result<&i64, ExecutionError> {
        match self {
            TempBuffer::I64(val) => Ok(val),
            _ => Err(ExecutionError::TypeMismatch {
                expected: "P/Invoke temp buffer i64",
                actual: self.kind_name().into(),
            }),
        }
    }

    pub(crate) fn as_isize(&self) -> Result<&isize, ExecutionError> {
        match self {
            TempBuffer::Isize(val) => Ok(val),
            _ => Err(ExecutionError::TypeMismatch {
                expected: "P/Invoke temp buffer isize",
                actual: self.kind_name().into(),
            }),
        }
    }

    pub(crate) fn as_f64(&self) -> Result<&f64, ExecutionError> {
        match self {
            TempBuffer::F64(val) => Ok(val),
            _ => Err(ExecutionError::TypeMismatch {
                expected: "P/Invoke temp buffer f64",
                actual: self.kind_name().into(),
            }),
        }
    }

    pub(crate) fn as_ptr(&self) -> Result<&*mut u8, ExecutionError> {
        match self {
            TempBuffer::Ptr(val) => Ok(val),
            _ => Err(ExecutionError::TypeMismatch {
                expected: "P/Invoke temp buffer ptr",
                actual: self.kind_name().into(),
            }),
        }
    }

    pub(crate) fn as_bytes(&self) -> Result<&[u8], ExecutionError> {
        match self {
            TempBuffer::Bytes(buf) => Ok(buf),
            _ => Err(ExecutionError::TypeMismatch {
                expected: "P/Invoke temp buffer bytes",
                actual: self.kind_name().into(),
            }),
        }
    }

    pub(crate) fn as_typed_reference(&self) -> Result<&PInvokeTypedReferenceAbi, ExecutionError> {
        match self {
            TempBuffer::TypedReference(value) => Ok(value),
            _ => Err(ExecutionError::TypeMismatch {
                expected: "P/Invoke temp buffer typedref",
                actual: self.kind_name().into(),
            }),
        }
    }
}

pub(crate) struct AlignedReturnBuffer {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

impl AlignedReturnBuffer {
    pub(crate) fn new_zeroed(len: usize, align: usize) -> Result<Self, ExecutionError> {
        if align == 0 || !align.is_power_of_two() {
            return Err(ExecutionError::InternalError(
                format!("P/Invoke return buffer alignment is invalid: {}", align).into(),
            ));
        }

        let layout = Layout::from_size_align(len.max(1), align).map_err(|e| {
            ExecutionError::InternalError(
                format!(
                    "P/Invoke return buffer layout is invalid (size={}, align={}): {}",
                    len, align, e
                )
                .into(),
            )
        })?;

        // SAFETY: F10.RawMemoryAccessValid — `layout` is validated above. A null return is handled as OOM.
        let ptr = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(ptr).ok_or_else(|| {
            ExecutionError::InternalError(
                format!(
                    "P/Invoke return buffer allocation failed (size={}, align={})",
                    len, align
                )
                .into(),
            )
        })?;

        Ok(Self { ptr, len, layout })
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        // SAFETY: F10.RawMemoryAccessValid — `ptr` points to `layout.size()` bytes for this allocation; callers only read
        // up to `len`, which is <= `layout.size()`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for AlignedReturnBuffer {
    fn drop(&mut self) {
        // SAFETY: F10.RawAllocationOwnership — `ptr` was allocated with `alloc_zeroed` using `layout` in `new_zeroed`.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

pub(crate) fn ffi_return_layout_from_raw(
    raw: &libffi::raw::ffi_type,
    unknown_align_fallback: usize,
) -> Result<(usize, usize), ExecutionError> {
    let size = raw.size;
    let align = usize::from(raw.alignment);

    let align = if align == 0 {
        unknown_align_fallback
    } else {
        align
    };

    if align == 0 || !align.is_power_of_two() {
        return Err(ExecutionError::InternalError(
            format!("P/Invoke return ffi_type alignment is invalid: {}", align).into(),
        ));
    }

    Ok((size, align))
}

pub(crate) fn ffi_cif_return_layout(cif: &Cif) -> Result<(usize, usize), ExecutionError> {
    // SAFETY: F11.PInvokeAbiAgreement — `Cif` owns a prepared `ffi_cif`; rtype is set by `ffi_prep_cif`.
    let rtype = unsafe { (*cif.as_raw_ptr()).rtype };
    if rtype.is_null() {
        return Err(ExecutionError::InternalError(
            "P/Invoke ffi_cif has null return type".into(),
        ));
    }

    // Use a conservative fallback when libffi leaves alignment unset for aggregate metadata.
    // This keeps return buffers safely over-aligned even when rtype alignment is unknown.
    // SAFETY: F11.PInvokeAbiAgreement — null checked above.
    let raw = unsafe { &*rtype };
    ffi_return_layout_from_raw(raw, 64)
}

pub(crate) fn validate_typed_return_abi<T>(cif: &Cif) -> Result<(), ExecutionError> {
    let (ffi_size, ffi_align) = ffi_cif_return_layout(cif)?;
    let rust_size = size_of::<T>();
    let rust_align = align_of::<T>();
    if ffi_size != rust_size || ffi_align != rust_align {
        return Err(ExecutionError::InternalError(
            format!(
                "P/Invoke return ABI mismatch: ffi(size={}, align={}), rust(size={}, align={})",
                ffi_size, ffi_align, rust_size, rust_align
            )
            .into(),
        ));
    }
    Ok(())
}

pub(crate) fn copy_value_type_return_data(dest: &mut [u8], src: &[u8]) {
    let copy_len = std::cmp::min(dest.len(), src.len());
    dest[..copy_len].copy_from_slice(&src[..copy_len]);
}
