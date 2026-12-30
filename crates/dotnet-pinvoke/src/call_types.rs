use dotnet_types::TypeDescription;
use dotnet_types::error::ExecutionError;
use dotnet_types::error::MemoryAccessError;
use dotnet_utils::ByteOffset;
use dotnet_value::pointer::PointerOrigin;
use dotnet_vm_ops::ops::PInvokeContext;
use gc_arena::Collect;
use libffi::middle::Cif;
use smallvec::{SmallVec, smallvec};
use std::{
    ffi::c_void,
    mem::{align_of, size_of},
};

/// A `ref` argument into another thread's arena. Native code receives the address of `copy`,
/// because a lease on that arena cannot last for the whole call.
#[derive(Collect)]
#[collect(no_drop, gc_lifetime = 'gc)]
pub(crate) struct CopiedRef<'gc> {
    pub(crate) origin: PointerOrigin<'gc>,
    #[collect(require_static)]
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
/// marshaled, and must not outlive the native call.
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
    F32(Box<f32>),
    F64(Box<f64>),
    Ptr(Box<*mut u8>),
    Bytes(Vec<u8>),
    TypedReference(Box<PInvokeTypedReferenceAbi>),
}

impl TempBuffer {
    /// The address libffi reads the argument from. It stays the same when the buffer is moved.
    pub(crate) fn address(&self) -> *mut c_void {
        fn of<T>(value: &T) -> *mut c_void {
            std::ptr::from_ref(value).cast_mut().cast()
        }
        match self {
            TempBuffer::I32(value) => of(&**value),
            TempBuffer::I64(value) => of(&**value),
            TempBuffer::Isize(value) => of(&**value),
            TempBuffer::F32(value) => of(&**value),
            TempBuffer::F64(value) => of(&**value),
            TempBuffer::Ptr(value) => of(&**value),
            TempBuffer::Bytes(bytes) => bytes.as_ptr().cast_mut().cast(),
            TempBuffer::TypedReference(value) => of(&**value),
        }
    }
}

/// Where libffi writes a result: zeroed, 16-byte aligned, and without an allocation for a scalar.
pub(crate) enum ReturnBuffer {
    Void,
    Value {
        storage: SmallVec<[u128; 1]>,
        len: usize,
    },
}

impl ReturnBuffer {
    pub(crate) fn for_value(cif: &Cif) -> Result<Self, ExecutionError> {
        let (len, align) = ffi_cif_return_layout(cif)?;
        if align > align_of::<u128>() {
            return Err(ExecutionError::InternalError(
                format!("P/Invoke return type needs alignment {align}").into(),
            ));
        }
        // At least 16 bytes: libffi widens a small integer to a whole register.
        let blocks = len.div_ceil(size_of::<u128>()).max(1);
        Ok(Self::Value {
            storage: smallvec![0; blocks],
            len,
        })
    }

    pub(crate) fn address(&mut self) -> *mut c_void {
        match self {
            Self::Void => std::ptr::null_mut(),
            Self::Value { storage, .. } => storage.as_mut_ptr().cast(),
        }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Void => &[],
            // SAFETY: F10.RawMemoryAccessValid — `storage` holds at least `len` initialized bytes.
            Self::Value { storage, len } => unsafe {
                std::slice::from_raw_parts(storage.as_ptr().cast(), *len)
            },
        }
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
    ffi_return_layout_from_raw(raw, 16)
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
