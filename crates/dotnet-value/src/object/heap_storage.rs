//! Heap payload storage.
//!
//! The [`HeapStorage::payload_len`] and [`HeapStorage::payload_base_ptr`] helpers
//! distinguish the initialized byte extent and allocation base from
//! `size_bytes()` (which remains allocation-pressure accounting). The raw base
//! is obtained without a payload slice/reference, and its address alone grants
//! no access right.
//!
//! For vectors use the backing `Vec<u8>` length and raw base. For objects and
//! boxed values use `FieldStorage`'s backing Vec length and raw base, retaining
//! the necessary object and field synchronization; a len-only accessor must
//! not create a payload slice. The length accessor holds the field read lock
//! while reading Vec metadata through `data_ptr`, excluding field writers. For
//! strings use the UTF-16 element count times two and obtain the base directly
//! from the owned Vec or `Arc::as_ptr`, not through `CLRString`'s slice Deref.
//! String observation and reads do not create a writable contract, particularly
//! for shared interned `Arc` data.
//!
//! A retained owner and the applicable borrow/lease must cover each scoped
//! read; observing an address does not retain those guards after return. Writes,
//! copies, and atomics have separate rights and retain their existing locks
//! and barriers. These helpers provide metadata and a raw address only; callers
//! must retain the owner and establish separate synchronization for accesses.

use crate::{
    StackValue,
    object::types::{Object, Vector},
    string::CLRString,
};
use gc_arena::{Collect, collect::Trace};
use std::{any::Any, fmt, ptr::NonNull, sync::Arc};

/// State the VM keeps on the heap so that it is collected with the objects that refer to it.
/// Managed code can hold a reference to the owning object and cannot look inside: the object
/// has no type, fields or payload bytes.
///
/// `values` are traced like operands on the evaluation stack, so they may refer to objects of
/// any arena. `record` is whatever the VM needs to interpret them and holds no GC references.
#[derive(Clone, Collect)]
#[collect(no_drop)]
pub struct OpaqueState<'gc> {
    pub values: Vec<StackValue<'gc>>,
    #[collect(require_static)]
    pub record: Arc<dyn Any + Send + Sync>,
}

// SAFETY: F11.OpaqueStateThreadSafe — the parts of a `StackValue` that are not `Send + Sync` on
// their own are GC pointers to `ThreadSafeLock<ObjectInner>`, the pointee `ObjectPtr` is already
// sent for, and raw addresses that grant no access. The state is reached only through the lock of
// the object that owns it, and a thread that takes values out of it uses them inside its own
// mutation, exactly as it uses a reference decoded from another object's field bytes.
#[cfg(feature = "multithreading")]
unsafe impl Send for OpaqueState<'_> {}

// SAFETY: F11.OpaqueStateThreadSafe — as for `Send` above; shared access goes through the owning
// object's `ThreadSafeLock`.
#[cfg(feature = "multithreading")]
unsafe impl Sync for OpaqueState<'_> {}

impl fmt::Debug for OpaqueState<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpaqueState")
            .field("values", &self.values.len())
            .finish_non_exhaustive()
    }
}

impl PartialEq for OpaqueState<'_> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.record, &other.record) && self.values == other.values
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum HeapStorage<'gc> {
    Vec(Box<Vector<'gc>>),
    Obj(Box<Object<'gc>>),
    Str(CLRString),
    Boxed(Box<Object<'gc>>),
    /// VM-owned state, or `None` once the VM has taken it back.
    Opaque(Option<Box<OpaqueState<'gc>>>),
}

// SAFETY: F5.TracesEveryGcRef — HeapStorage is an enum where each variant either implements Collect or
// contains no GC references (like CLRString). We manually trace each variant.
unsafe impl<'gc> Collect<'gc> for HeapStorage<'gc> {
    fn trace<Tr: Trace<'gc>>(&self, cc: &mut Tr) {
        match self {
            Self::Vec(v) => v.trace(cc),
            Self::Obj(o) => o.trace(cc),
            Self::Boxed(v) => v.trace(cc),
            Self::Opaque(state) => state.trace(cc),
            Self::Str(_) => {}
        }
    }
}

impl<'gc> HeapStorage<'gc> {
    /// Returns the initialized byte extent of this payload, excluding any
    /// vector/object headers, array dimensions, and backing allocation capacity.
    pub fn payload_len(&self) -> usize {
        match self {
            HeapStorage::Vec(v) => v.storage.len(),
            HeapStorage::Obj(o) => o.instance_storage.data_len(),
            HeapStorage::Str(s) => s.len() * 2,
            HeapStorage::Boxed(o) => o.instance_storage.data_len(),
            HeapStorage::Opaque(_) => 0,
        }
    }

    /// Returns the raw base address of this payload without constructing a payload reference.
    ///
    /// # Safety
    /// The owner must remain alive and the backing storage must not be mutated,
    /// reallocated, or otherwise invalidated while the returned pointer is used.
    /// For object and boxed storage, the caller must also provide synchronization
    /// against field writers. This pointer does not retain the owner or a lock,
    /// and observation does not grant permission to read, write, copy, or perform
    /// atomic access through it; each access requires its own valid guard/right.
    pub unsafe fn payload_base_ptr(&self) -> *const u8 {
        match self {
            HeapStorage::Vec(v) => v.storage.as_ptr(),
            HeapStorage::Obj(o) => {
                // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract (owner alive, no writer or reallocation while the pointer is used) is the field storage's `raw_data_ptr` contract.
                unsafe { o.instance_storage.raw_data_ptr().cast_const() }
            }
            HeapStorage::Str(s) => s.raw_data_ptr(),
            HeapStorage::Boxed(o) => {
                // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract (owner alive, no writer or reallocation while the pointer is used) is the field storage's `raw_data_ptr` contract.
                unsafe { o.instance_storage.raw_data_ptr().cast_const() }
            }
            HeapStorage::Opaque(_) => std::ptr::null(),
        }
    }

    /// Snapshots the retained base without a payload slice or an access right.
    /// Field storage takes its own read guard while inspecting the Vec descriptor;
    /// that guard ends before the returned address is used and is not retained by it.
    /// The address itself is not a GC root.
    pub(crate) fn observe_payload_base(&self) -> *const u8 {
        match self {
            HeapStorage::Obj(o) | HeapStorage::Boxed(o) => o.instance_storage.observe_data_base(),
            // SAFETY: F10.BorrowedStorageStable — The shared object borrow keeps these
            // Vec/string descriptors stable while their raw bases are obtained.
            _ => unsafe { self.payload_base_ptr() },
        }
    }

    /// Observes an address within or beyond this payload using wrapping arithmetic.
    ///
    /// This does not check bounds, retain the owner or a borrow/lock, or grant
    /// permission to dereference the returned address. A later access requires
    /// its own valid owner, synchronization, range, and access right.
    pub fn observe_address(&self, offset: usize) -> Option<NonNull<u8>> {
        let base = self.observe_payload_base();
        if base.is_null() {
            return None;
        }
        NonNull::new(base.wrapping_add(offset).cast_mut())
    }

    /// Runs a callback over exactly the checked payload range, if it is in bounds.
    pub(crate) fn try_with_data_range<T>(
        &self,
        offset: usize,
        size: usize,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        match self {
            HeapStorage::Vec(v) => {
                with_payload_window(v.storage.as_ptr(), v.storage.len(), offset, size, false, f)
            }
            HeapStorage::Obj(o) => o.instance_storage.try_with_data_range(offset, size, f),
            HeapStorage::Str(s) => {
                with_payload_window(s.raw_data_ptr(), s.len() * 2, offset, size, false, f)
            }
            HeapStorage::Boxed(o) => o.instance_storage.try_with_data_range(offset, size, f),
            HeapStorage::Opaque(_) => (offset == 0 && size == 0).then(|| f(&[])),
        }
    }

    /// Runs a callback over up to the requested number of payload bytes. This
    /// explicit short-read path is retained for P/Invoke's zero-filled buffers.
    pub(crate) fn with_data_up_to<T>(
        &self,
        offset: usize,
        max_size: usize,
        f: impl FnOnce(&[u8]) -> T,
    ) -> Option<T> {
        match self {
            HeapStorage::Vec(v) => with_payload_window(
                v.storage.as_ptr(),
                v.storage.len(),
                offset,
                max_size,
                true,
                f,
            ),
            HeapStorage::Obj(o) => o.instance_storage.with_data_up_to(offset, max_size, f),
            HeapStorage::Str(s) => {
                with_payload_window(s.raw_data_ptr(), s.len() * 2, offset, max_size, true, f)
            }
            HeapStorage::Boxed(o) => o.instance_storage.with_data_up_to(offset, max_size, f),
            HeapStorage::Opaque(_) => (offset == 0).then(|| f(&[])),
        }
    }

    pub fn size_bytes(&self) -> usize {
        match self {
            HeapStorage::Vec(v) => v.size_bytes(),
            HeapStorage::Obj(o) => o.size_bytes(),
            HeapStorage::Str(s) => s.size_bytes(),
            HeapStorage::Boxed(o) => o.size_bytes(),
            HeapStorage::Opaque(state) => state.as_ref().map_or(0, |state| {
                size_of::<OpaqueState<'_>>() + state.values.len() * size_of::<StackValue<'_>>()
            }),
        }
    }

    /// The allocated type's name for the profiler's allocation samples, with generic arguments:
    /// `System.Collections.Generic.List`1<System.Int32>`, `System.Int32[]`,
    /// `System.Int32 (boxed)`.
    pub fn profiler_type_name(&self) -> String {
        fn object_name(object: &Object<'_>) -> String {
            let mut name = object.description.type_name();
            if let Some((first, rest)) = object.generics.type_generics.split_first() {
                use std::fmt::Write;
                let _ = write!(name, "<{first:?}");
                for argument in rest {
                    let _ = write!(name, ", {argument:?}");
                }
                name.push('>');
            }
            name
        }
        match self {
            HeapStorage::Vec(v) => format!("{:?}{}", v.element, v.shape().kind()),
            HeapStorage::Obj(o) => object_name(o),
            HeapStorage::Str(_) => "System.String".to_owned(),
            HeapStorage::Boxed(o) => format!("{} (boxed)", object_name(o)),
            HeapStorage::Opaque(_) => "(VM state)".to_owned(),
        }
    }

    pub fn as_obj(&self) -> Option<&Object<'gc>> {
        match self {
            HeapStorage::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_obj_mut(&mut self) -> Option<&mut Object<'gc>> {
        match self {
            HeapStorage::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn with_data<T>(&self, f: impl FnOnce(&[u8]) -> T) -> T {
        match self {
            HeapStorage::Vec(v) => f(&v.storage),
            // SAFETY: F10.RawMemoryAccessValid — `s` holds `s.len()` initialized `u16` code units, `s.len() * 2` bytes, borrowed through `&self` for the call; `u8` needs no alignment.
            HeapStorage::Str(s) => unsafe {
                let bytes = std::slice::from_raw_parts(s.as_ptr() as *const u8, s.len() * 2);
                f(bytes)
            },
            HeapStorage::Obj(o) => o.instance_storage.with_data(f),
            HeapStorage::Boxed(o) => o.instance_storage.with_data(f),
            HeapStorage::Opaque(_) => f(&[]),
        }
    }

    pub fn with_data_mut<T>(&mut self, f: impl FnOnce(&mut [u8]) -> T) -> T {
        match self {
            HeapStorage::Vec(v) => f(&mut v.storage),
            HeapStorage::Str(_) => panic!("Cannot modify CLRString directly"),
            HeapStorage::Obj(o) => o.instance_storage.with_data_mut(f),
            HeapStorage::Boxed(o) => o.instance_storage.with_data_mut(f),
            HeapStorage::Opaque(_) => f(&mut []),
        }
    }

    /// Invokes `f` with the payload base and length, without constructing a slice over
    /// the payload. See [`crate::storage::FieldStorage::with_data_block`].
    pub fn with_data_block<T>(&self, f: impl FnOnce(*const u8, usize) -> T) -> T {
        match self {
            HeapStorage::Vec(v) => f(v.storage.as_ptr(), v.storage.len()),
            HeapStorage::Str(s) => f(s.raw_data_ptr().cast(), s.len() * 2),
            HeapStorage::Obj(o) => o.instance_storage.with_data_block(f),
            HeapStorage::Boxed(o) => o.instance_storage.with_data_block(f),
            HeapStorage::Opaque(_) => f(std::ptr::NonNull::dangling().as_ptr(), 0),
        }
    }

    /// Like [`Self::with_data_block`], with a writable base.
    pub fn with_data_block_mut<T>(&mut self, f: impl FnOnce(*mut u8, usize) -> T) -> T {
        match self {
            HeapStorage::Vec(v) => {
                let len = v.storage.len();
                f(v.storage.as_mut_ptr(), len)
            }
            HeapStorage::Str(_) => panic!("Cannot modify CLRString directly"),
            HeapStorage::Obj(o) => o.instance_storage.with_data_block_mut(f),
            HeapStorage::Boxed(o) => o.instance_storage.with_data_block_mut(f),
            HeapStorage::Opaque(_) => f(std::ptr::NonNull::dangling().as_ptr(), 0),
        }
    }

    /// Returns the raw payload base without taking a field access guard.
    ///
    /// The pointer's allocation provenance does not retain the owner, root it, or
    /// retain a borrow/lock; its `*mut` type does not grant a write right (in
    /// particular for strings backed by shared interned `Arc` data).
    ///
    /// # Safety
    /// The caller must retain the owner and ensure synchronization is provided
    /// elsewhere (e.g. during STW GC), with no writer or reallocation while the
    /// pointer is used. Every read, write, copy, or atomic operation needs its own
    /// valid access rights and range.
    pub unsafe fn raw_data_ptr(&self) -> *mut u8 {
        match self {
            // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract is the vector's `raw_data_ptr` contract.
            HeapStorage::Vec(v) => unsafe { v.raw_data_ptr() },
            // The mutable pointer type does not grant write access to interned strings.
            HeapStorage::Str(s) => s.raw_data_ptr().cast_mut(),
            // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract is the object field storage's `raw_data_ptr` contract.
            HeapStorage::Obj(o) => unsafe { o.instance_storage.raw_data_ptr() },
            // SAFETY: F10.RawMemoryAccessValid — this function's `# Safety` contract is the boxed field storage's `raw_data_ptr` contract.
            HeapStorage::Boxed(o) => unsafe { o.instance_storage.raw_data_ptr() },
            HeapStorage::Opaque(_) => std::ptr::null_mut(),
        }
    }
}

fn with_payload_window<T>(
    base: *const u8,
    payload_len: usize,
    offset: usize,
    requested_size: usize,
    allow_short: bool,
    f: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    let available = payload_len.checked_sub(offset)?;
    let size = if allow_short {
        requested_size.min(available)
    } else {
        requested_size
    };
    let end = offset.checked_add(size)?;
    if end > payload_len {
        return None;
    }

    // SAFETY: F10.RawMemoryAccessValid — The storage variant supplies a non-null base for its
    // retained payload, and `offset <= payload_len` was checked before pointer formation.
    let range_ptr = unsafe { base.add(offset) };
    // SAFETY: F10.RawMemoryAccessValid — `end <= payload_len` was checked before constructing
    // this requested window; the caller keeps the storage and its synchronization live while `f` runs.
    let bytes = unsafe { std::slice::from_raw_parts(range_ptr, size) };
    Some(f(bytes))
}
