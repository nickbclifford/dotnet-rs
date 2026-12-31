use crate::{
    StepResult,
    instructions::{
        NULL_REF_MSG,
        objects::{get_ptr_context, get_ptr_info},
    },
    layout::instance_field_layout_cached,
    resolution::ValueResolution,
    stack::{
        VesContext,
        ops::{
            EvalStackOps, ExceptionOps, IntrinsicDispatchOps, LoaderOps, RawMemoryOps,
            StaticFieldAction, StaticFieldKind, ThreadOps, VmRawMemoryOps, VmReflectionOps,
            VmResolutionOps, VmStackOps,
        },
    },
    sync::Ordering as AtomicOrdering,
};
use dotnet_types::{generics::GenericLookup, members::FieldDescription};
use dotnet_utils::ByteOffset;
use dotnet_value::{
    object::{CTSValue, ValueType},
    pointer::ManagedPtrInfo,
};
use dotnet_vm_ops::ops::MemoryOps;

const ACCESS_VIOLATION_MSG: &str = "Attempted to read or write protected memory.";

/// Explains a failed instance-field access when CoreLib IL touched a field that the object's
/// support stub doesn't declare.
///
/// A support type such as `DotnetRs.RuntimeType` replaces a CoreLib type (`System.RuntimeType`)
/// but keeps only its own fields. CoreLib methods the stub doesn't replace still run their IL, and
/// a field like `m_cache` then lies outside the stub object. That is a VM gap, not a managed
/// access violation, so report it as one, naming the field and the stub to extend.
#[cold]
#[inline(never)]
fn stub_field_gap<'gc>(
    ctx: &VesContext<'_, 'gc>,
    parent: &StackValue<'gc>,
    field: &FieldDescription,
) -> Option<StepResult> {
    let StackValue::ObjectRef(ObjectRef(Some(handle))) = parent else {
        return None;
    };
    let actual = match &handle.borrow().storage {
        HeapStorage::Obj(object) => object.description.type_name(),
        _ => return None,
    };
    let declared = field.parent.type_name();
    if actual == declared || ctx.loader().canonical_type_name(&actual) != declared {
        return None;
    }
    let method = ctx.current_frame().state.info_handle.source.clone();
    Some(StepResult::Error(
        crate::error::ExecutionError::NotImplemented(
            format!(
                "{declared}.{} is not modeled by support stub {actual} (accessed from {}.{}); \
                 implement that method on the stub or as an intrinsic",
                field.field().name,
                method.parent.type_name(),
                method.method().name,
            )
            .into(),
        )
        .into(),
    ))
}
use dotnet_macros::dotnet_instruction;
use dotnet_value::{
    StackValue,
    layout::{HasLayout, LayoutManager, Scalar},
    object::{HeapStorage, ObjectRef},
    pointer::ManagedPtr,
};
use dotnetdll::prelude::*;
use std::ptr::{self, NonNull};

pub(crate) fn canonical_static_lookup(
    field: &FieldDescription,
    lookup: &GenericLookup,
) -> GenericLookup {
    let type_arity = field.parent.definition().generic_parameters.len();
    GenericLookup::new(
        lookup
            .type_generics
            .iter()
            .take(type_arity)
            .cloned()
            .collect(),
    )
}

fn static_field_thread(ctx: &VesContext<'_, '_>, field: &FieldDescription) -> Option<u64> {
    let resolution = field.parent.resolution.definition();
    let attributes = resolution
        .field_index(field.parent.index, field.index)
        .and_then(|index| resolution.field_attributes(index).ok())
        .unwrap_or_default();
    attributes
        .iter()
        .any(|attribute| {
            ctx.loader()
                .locate_attribute(field.parent.resolution, attribute)
                .is_ok_and(|ctor| ctor.parent.has_type_name("System.ThreadStaticAttribute"))
        })
        .then(|| ctx.thread_id().as_u64())
}

fn static_field_storage(
    ctx: &VesContext<'_, '_>,
    field: &FieldDescription,
    generics: &GenericLookup,
) -> Result<
    (crate::sync::Arc<crate::statics::StaticStorage>, Option<u64>),
    dotnet_types::error::MemoryAccessError,
> {
    let thread = static_field_thread(ctx, field);
    let storage = match thread {
        Some(id) => {
            ctx.statics()
                .get_for_thread(field.parent, generics, id, ctx.thread_id().as_u64())?
        }
        None => ctx.statics().get(field.parent, generics),
    };
    Ok((storage, thread))
}

#[dotnet_instruction(LoadField { param0, volatile })]
pub fn ldfld(ctx: &mut VesContext<'_, '_>, param0: &FieldSource, volatile: bool) -> StepResult {
    let (field, lookup) = dotnet_vm_ops::vm_try!(ctx.locate_field(*param0));

    // Special fields check (intrinsic fields)
    let parent = vm_pop!(ctx);

    if parent.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }

    // Strings are stored as `HeapStorage::Str(CLRString)`, not as field-laid-out
    // objects, so the generic field read below cannot resolve `_stringLength` /
    // `_firstChar`. CoreLib reads these fields directly (e.g. in
    // `String.GetHashCode`), so intercept them here, mirroring the `ldflda`
    // handling of `System.String._firstChar`.
    if let StackValue::ObjectRef(ObjectRef(Some(h))) = &parent
        && field.parent.has_type_name("System.String")
    {
        let data = h.borrow();
        if let HeapStorage::Str(ref s) = data.storage {
            let name = &field.field().name;
            let intercepted = if name == "_stringLength" {
                Some(StackValue::Int32(s.len() as i32))
            } else if name == "_firstChar" {
                // `_firstChar` is a `char`; the eval stack holds it as Int32.
                // An empty string's first char is the NUL terminator.
                Some(StackValue::Int32(s.first().copied().unwrap_or(0) as i32))
            } else {
                None
            };
            if let Some(val) = intercepted {
                return {
                    drop(data);
                    ctx.push(val);
                    StepResult::Continue
                };
            }
        }
    }

    let (origin, base_offset) = match get_ptr_info(ctx, &parent) {
        Ok(v) => v,
        Err(e) => return e,
    };

    let res_ctx = ctx
        .current_context()
        .for_type_with_generics(field.parent, &lookup);
    let name = &field.field().name;
    let t = dotnet_vm_ops::vm_try!(res_ctx.get_field_type(field));

    let _ordering = if volatile {
        AtomicOrdering::SeqCst
    } else {
        AtomicOrdering::Acquire
    };

    if let StackValue::ObjectRef(ObjectRef(Some(h))) = &parent
        && field
            .parent
            .has_type_name("System.Runtime.CompilerServices.RawArrayData")
    {
        let data = h.borrow();
        if let HeapStorage::Vec(ref vector) = data.storage {
            let intercepted = if name == "Length" {
                Some(CTSValue::Value(ValueType::UInt32(
                    vector.layout.length as u32,
                )))
            } else if name == "Data" {
                let b = if vector.layout.length > 0 {
                    vector.get()[0]
                } else {
                    0
                };
                Some(CTSValue::Value(ValueType::UInt8(b)))
            } else {
                None
            };

            if let Some(val) = intercepted {
                ctx.push(val.into_stack());
                return StepResult::Continue;
            }
        }
    }

    let layout = dotnet_vm_ops::vm_try!(instance_field_layout_cached(field.parent, &res_ctx));
    let field_layout = layout.get_field(field.parent, name.as_ref()).expect(
        "field was resolved from field.parent by locate_field, so it exists in that type's layout",
    );

    let offset = base_offset + field_layout.position;
    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(t));

    // SAFETY: F1.GcHandleRooted; F10.RawMemoryAccessValid — `get_ptr_info` identifies the live parent storage, and the resolved field layout
    // supplies an in-bounds field offset and the representation read here.
    let value = match unsafe {
        ctx.read_unaligned(
            origin.clone(),
            offset,
            field_layout.declared_layout(),
            Some(target_type),
        )
    } {
        Ok(v) => v,
        Err(error) => {
            if let Some(step) = crate::instructions::stale_frame_home(&origin, &error) {
                return step;
            }
            if offset.as_usize() == 0 {
                return ctx
                    .throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
            }
            if let Some(step) = stub_field_gap(ctx, &parent, &field) {
                return step;
            }
            return ctx.throw_by_name_with_message(
                "System.AccessViolationException",
                ACCESS_VIOLATION_MSG,
            );
        }
    };

    ctx.push(value);
    StepResult::Continue
}

#[dotnet_instruction(StoreField { param0, volatile })]
pub fn stfld(ctx: &mut VesContext<'_, '_>, param0: &FieldSource, volatile: bool) -> StepResult {
    let (field, lookup) = dotnet_vm_ops::vm_try!(ctx.locate_field(*param0));

    let value = vm_pop!(ctx);
    let parent = vm_pop!(ctx);

    if parent.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }
    let (origin, base_offset) = match get_ptr_info(ctx, &parent) {
        Ok(v) => v,
        Err(e) => return e,
    };

    let res_ctx = ctx
        .current_context()
        .for_type_with_generics(field.parent, &lookup);
    let name = &field.field().name;
    let _t = dotnet_vm_ops::vm_try!(res_ctx.get_field_type(field));

    let _ordering = if volatile {
        AtomicOrdering::SeqCst
    } else {
        AtomicOrdering::Release
    };

    let layout = dotnet_vm_ops::vm_try!(instance_field_layout_cached(field.parent, &res_ctx));
    let field_layout = layout.get_field(field.parent, name.as_ref()).expect(
        "field was resolved from field.parent by locate_field, so it exists in that type's layout",
    );

    let offset = if field.parent.has_type_name("System.String") && name == "_firstChar" {
        base_offset
    } else {
        base_offset + field_layout.position
    };

    // SAFETY: F1.GcHandleRooted; F10.RawMemoryAccessValid — `get_ptr_info` identifies the live parent storage, and the resolved field layout
    // supplies an in-bounds field offset; `write_unaligned` also applies the required write barrier.
    match unsafe {
        ctx.write_unaligned(
            origin.clone(),
            offset,
            value,
            field_layout.declared_layout(),
        )
    } {
        Ok(_) => {}
        Err(error) => {
            if let Some(step) = crate::instructions::stale_frame_home(&origin, &error) {
                return step;
            }
            if offset.as_usize() == 0 {
                return ctx
                    .throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
            }
            if let Some(step) = stub_field_gap(ctx, &parent, &field) {
                return step;
            }
            return ctx.throw_by_name_with_message(
                "System.AccessViolationException",
                ACCESS_VIOLATION_MSG,
            );
        }
    }

    StepResult::Continue
}

#[dotnet_instruction(LoadStaticField { param0, volatile })]
pub fn ldsfld(ctx: &mut VesContext<'_, '_>, param0: &FieldSource, volatile: bool) -> StepResult {
    let (field, lookup): (_, GenericLookup) = dotnet_vm_ops::vm_try!(ctx.locate_field(*param0));
    let static_lookup = canonical_static_lookup(&field, &lookup);

    // Special fields check (intrinsic fields)
    if ctx.is_intrinsic_field_cached(field) {
        let type_generics = ctx.current_context().generics.type_generics.clone();
        return ctx.execute_intrinsic_field(field, type_generics, false);
    }

    ctx.start_static_field_effect(StaticFieldAction {
        field,
        generics: static_lookup,
        kind: StaticFieldKind::Load { volatile },
    })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ManagedExceptionRequest {
    pub(crate) type_name: &'static str,
    pub(crate) message: &'static str,
}

#[derive(Debug)]
pub(crate) enum StaticFieldLeafError {
    Host(dotnet_types::error::VmError),
    Managed(ManagedExceptionRequest),
}

pub(crate) enum StaticFieldLeafInput<'gc> {
    Load {
        field: FieldDescription,
        generics: GenericLookup,
        volatile: bool,
    },
    Store {
        field: FieldDescription,
        generics: GenericLookup,
        volatile: bool,
        // Reflection may supply no value to write the zero/default representation.
        value: Result<Option<StackValue<'gc>>, dotnet_types::error::VmError>,
    },
    Address {
        field: FieldDescription,
        generics: GenericLookup,
    },
}

pub(crate) enum StaticFieldLeafResult<'gc> {
    Load(StackValue<'gc>),
    Store,
    Address(StackValue<'gc>),
}

fn static_object_ref_offset(
    storage: &dotnet_value::storage::FieldStorage,
    owner: dotnet_types::TypeDescription,
    name: &str,
) -> Option<usize> {
    let layout = storage.layout();
    let field = layout.get_field(owner, name)?;
    matches!(
        field.layout.as_ref(),
        LayoutManager::Scalar(Scalar::ObjectRef)
    )
    .then(|| field.position.as_usize())
}

/// Reads a direct object-reference slot with pointer atomics so the stored provenance is retained.
fn load_static_object_ref_pointer(
    storage: &dotnet_value::storage::FieldStorage,
    owner: dotnet_types::TypeDescription,
    name: &str,
    ordering: AtomicOrdering,
) -> Option<*mut u8> {
    let offset = static_object_ref_offset(storage, owner, name)?;
    if Scalar::ObjectRef.size_const() != size_of::<*mut u8>() {
        return None;
    }
    Some(storage.with_data(|data| {
        let end = offset
            .checked_add(size_of::<*mut u8>())
            .expect("static ObjectRef field range overflow");
        let slot = data
            .get(offset..end)
            .expect("static ObjectRef field lies within its storage")
            .as_ptr()
            .cast_mut();
        // SAFETY: F10.RawMemoryAccessValid — the checked slice proves this initialized pointer
        // slot is in-bounds; the storage read guard excludes writers, and pointer atomics retain
        // the slot's stored provenance. Static storage remains traced by its manager at STW.
        unsafe { dotnet_utils::atomic::PointerAtomicOp::Load(ordering).execute(slot) }
            .expect("pointer loads are supported for initialized ObjectRef slots")
            .0
    }))
}

/// Writes a direct object-reference slot without converting its pointer to integer bytes.
fn store_static_object_ref_pointer(
    storage: &dotnet_value::storage::FieldStorage,
    owner: dotnet_types::TypeDescription,
    name: &str,
    value: *mut u8,
    ordering: AtomicOrdering,
) -> bool {
    let Some(offset) = static_object_ref_offset(storage, owner, name) else {
        return false;
    };
    if Scalar::ObjectRef.size_const() != size_of::<*mut u8>() {
        return false;
    }
    storage.with_data_mut(|data| {
        let end = offset
            .checked_add(size_of::<*mut u8>())
            .expect("static ObjectRef field range overflow");
        let slot = data
            .get_mut(offset..end)
            .expect("static ObjectRef field lies within its storage")
            .as_mut_ptr();
        // SAFETY: F10.RawMemoryAccessValid — the checked mutable slice proves this initialized
        // pointer slot is in-bounds; the storage write guard excludes concurrent access. The value
        // is null or a live ObjectRef storage pointer subsequently traced as a static root.
        unsafe { dotnet_utils::atomic::PointerAtomicOp::Store(value, ordering).execute(slot) }
            .expect("pointer stores are supported for initialized ObjectRef slots");
    });
    true
}

macro_rules! static_field_try {
    ($expression:expr) => {
        match $expression {
            Ok(value) => value,
            Err(error) => {
                return Err(StaticFieldLeafError::Host(error.into()));
            }
        }
    };
}

pub(crate) fn static_field_leaf<'gc>(
    ctx: &VesContext<'_, 'gc>,
    input: StaticFieldLeafInput<'gc>,
) -> Result<StaticFieldLeafResult<'gc>, StaticFieldLeafError> {
    match input {
        StaticFieldLeafInput::Load {
            field,
            generics,
            volatile,
        } => {
            let res_ctx = ctx
                .current_context()
                .for_type_with_generics(field.parent, &generics);
            let name = &field.field().name;
            let ordering = if volatile {
                AtomicOrdering::SeqCst
            } else {
                AtomicOrdering::Acquire
            };

            // Thread-safe path: use GlobalState.
            let (storage, _) = static_field_try!(static_field_storage(ctx, &field, &generics));
            let t = static_field_try!(res_ctx.make_concrete(&field.field().return_type));
            if let Some(pointer) =
                load_static_object_ref_pointer(&storage.storage, field.parent, name, ordering)
            {
                // SAFETY: F5.TracesEveryGcRef — the manager retains this static storage and
                // traces this ObjectRef slot at STW, keeping its referent live for this mutation;
                // the pointer atomic returns the original provenance-bearing storage pointer.
                let value = unsafe { ObjectRef::from_storage_ptr(pointer) };
                return Ok(StaticFieldLeafResult::Load(StackValue::ObjectRef(value)));
            }

            let val_bytes = storage
                .storage
                .get_field_atomic(field.parent, name, ordering);

            // Unmanaged pointer fields occupy one native word in storage and live on the
            // evaluation stack as a native int, exactly as `ldfld` reads them. Routing them
            // through the CTS codec would build a `ManagedPtr` value instead.
            if matches!(t.get(), BaseType::ValuePointer(..)) {
                let Ok(word) = <[u8; size_of::<isize>()]>::try_from(val_bytes.as_slice()) else {
                    return Err(StaticFieldLeafError::Managed(ManagedExceptionRequest {
                        type_name: "System.AccessViolationException",
                        message: ACCESS_VIOLATION_MSG,
                    }));
                };
                return Ok(StaticFieldLeafResult::Load(StackValue::NativeInt(
                    isize::from_ne_bytes(word),
                )));
            }

            let value = static_field_try!(res_ctx.read_cts_value(
                &t,
                &val_bytes,
                ctx.gc_with_token(&ctx.no_active_borrows_token())
            ));
            Ok(StaticFieldLeafResult::Load(value.into_stack()))
        }
        StaticFieldLeafInput::Store {
            field,
            generics,
            volatile,
            value,
        } => {
            let name = &field.field().name;
            let res_ctx = ctx
                .current_context()
                .for_type_with_generics(field.parent, &generics);
            let ordering = if volatile {
                AtomicOrdering::SeqCst
            } else {
                AtomicOrdering::Release
            };

            // Thread-safe path: use GlobalState.
            let (storage, _) = static_field_try!(static_field_storage(ctx, &field, &generics));
            let layout = storage.layout();
            let field_layout = layout
                .get_field(field.parent, name.as_ref())
                .expect("field was resolved from field.parent by locate_field, so it exists in that type's layout");
            let mut val_bytes = vec![0u8; field_layout.layout.size().as_usize()];
            if !matches!(value, Ok(None)) {
                let t = static_field_try!(res_ctx.make_concrete(&field.field().return_type));
                if matches!(t.get(), BaseType::ValuePointer(..)) {
                    // Pointer statics hold a single native word, not a serialized ManagedPtr.
                    let address = value.ok().flatten().and_then(|value| {
                        dotnet_value::cts_cli_conversion::CliToCts::pointer_slot_address(value).ok()
                    });
                    let (Some(address), true) = (address, val_bytes.len() == size_of::<usize>())
                    else {
                        return Err(StaticFieldLeafError::Managed(ManagedExceptionRequest {
                            type_name: "System.AccessViolationException",
                            message: ACCESS_VIOLATION_MSG,
                        }));
                    };
                    val_bytes.copy_from_slice(&address.to_ne_bytes());
                } else {
                    let value = value
                        .map_err(StaticFieldLeafError::Host)?
                        .expect("non-default store");
                    let converted = static_field_try!(ctx.new_cts_value(&t, value));
                    if let CTSValue::Ref(reference) = &converted
                        && store_static_object_ref_pointer(
                            &storage.storage,
                            field.parent,
                            name,
                            reference.to_storage_ptr(),
                            ordering,
                        )
                    {
                        return Ok(StaticFieldLeafResult::Store);
                    }
                    converted.write(&mut val_bytes);
                }
            } else if store_static_object_ref_pointer(
                &storage.storage,
                field.parent,
                name,
                ptr::null_mut(),
                ordering,
            ) {
                return Ok(StaticFieldLeafResult::Store);
            }

            storage
                .storage
                .set_field_atomic(field.parent, name, &val_bytes, ordering);
            Ok(StaticFieldLeafResult::Store)
        }
        StaticFieldLeafInput::Address { field, generics } => {
            let res_ctx = ctx
                .current_context()
                .for_type_with_generics(field.parent, &generics);
            let name = &field.field().name;

            let (storage, thread_id) =
                static_field_try!(static_field_storage(ctx, &field, &generics));
            let base_ptr = storage.storage.observe_data_base_for_pointer();

            let layout = storage.layout();
            let field_layout = layout
                .get_field(field.parent, name.as_ref())
                .expect("field was resolved from field.parent by locate_field, so it exists in that type's layout");
            // SAFETY: F10.RawMemoryAccessValid — `field_layout.position` was resolved from this static storage's own layout, so the
            // derived field address remains within its fixed backing allocation.
            let field_ptr = unsafe { base_ptr.add(field_layout.position.as_usize()) };

            let t = static_field_try!(res_ctx.get_field_type(field));
            let target_type = static_field_try!(ctx.loader().find_concrete_type(t));

            Ok(StaticFieldLeafResult::Address(StackValue::ManagedPtr(
                ManagedPtr::new_static_for_thread(
                    NonNull::new(field_ptr),
                    target_type,
                    field.parent,
                    generics,
                    thread_id,
                    false,
                    field_layout.position,
                )
                .into(),
            )))
        }
    }
}

fn complete_static_field_leaf<'gc>(
    ctx: &mut VesContext<'_, 'gc>,
    result: Result<StaticFieldLeafResult<'gc>, StaticFieldLeafError>,
) -> StepResult {
    match result {
        Ok(StaticFieldLeafResult::Load(value) | StaticFieldLeafResult::Address(value)) => {
            ctx.push(value);
            StepResult::Continue
        }
        Ok(StaticFieldLeafResult::Store) => StepResult::Continue,
        Err(StaticFieldLeafError::Host(error)) => StepResult::Error(error),
        Err(StaticFieldLeafError::Managed(request)) => {
            ctx.throw_by_name_with_message(request.type_name, request.message)
        }
    }
}

#[dotnet_instruction(StoreStaticField { param0, volatile })]
pub fn stsfld(ctx: &mut VesContext<'_, '_>, param0: &FieldSource, volatile: bool) -> StepResult {
    let (field, lookup): (_, GenericLookup) = dotnet_vm_ops::vm_try!(ctx.locate_field(*param0));
    let static_lookup = canonical_static_lookup(&field, &lookup);

    ctx.start_static_field_effect(StaticFieldAction {
        field,
        generics: static_lookup,
        kind: StaticFieldKind::Store { volatile },
    })
}

#[dotnet_instruction(LoadFieldAddress(param0))]
pub fn ldflda(ctx: &mut VesContext<'_, '_>, param0: &FieldSource) -> StepResult {
    let (field, lookup) = dotnet_vm_ops::vm_try!(ctx.locate_field(*param0));

    // Special fields check (intrinsic fields)
    let parent = vm_pop!(ctx);

    if let StackValue::ObjectRef(ObjectRef(Some(h))) = &parent {
        if field
            .parent
            .has_type_name("System.Runtime.CompilerServices.RawData")
        {
            let data = h.borrow();
            let ptr = match &data.storage {
                // SAFETY: F1.GcHandleRooted — The active object borrow keeps the matched instance storage allocation
                // stable while its base address is captured into an owner-backed ManagedPtr.
                HeapStorage::Obj(o) | HeapStorage::Boxed(o) => unsafe {
                    o.instance_storage.raw_data_ptr()
                },
                // SAFETY: F10.BorrowedStorageStable — The active object borrow keeps the matched vector allocation stable
                // while its base address is captured into an owner-backed ManagedPtr.
                HeapStorage::Vec(v) => unsafe { v.raw_data_ptr() },
                HeapStorage::Str(_) | HeapStorage::Opaque(_) => ptr::null_mut(),
            };

            if !ptr.is_null() {
                let target_type =
                    dotnet_vm_ops::vm_try!(ctx.current_context().get_field_desc(field));
                drop(data);
                ctx.push(StackValue::ManagedPtr(
                    ManagedPtr::new(
                        NonNull::new(ptr),
                        target_type,
                        Some(ObjectRef(Some(*h))),
                        false,
                        Some(ByteOffset::new(0)),
                    )
                    .into(),
                ));
                return StepResult::Continue;
            }
        }

        if field
            .parent
            .has_type_name("System.Runtime.CompilerServices.RawArrayData")
        {
            let data = h.borrow();
            if let HeapStorage::Vec(ref vector) = data.storage {
                let ptr = if field.field().name == "Data" {
                    // SAFETY: F10.BorrowedStorageStable — The active object borrow keeps the matched vector allocation stable
                    // while its data address is captured into an owner-backed ManagedPtr.
                    unsafe { vector.raw_data_ptr() }
                } else if field.field().name == "Length" {
                    (&vector.layout.length as *const usize) as *mut u8
                } else {
                    ptr::null_mut()
                };

                if !ptr.is_null() {
                    let target_type =
                        dotnet_vm_ops::vm_try!(ctx.current_context().get_field_desc(field));
                    let offset = if field.field().name == "Data" {
                        ByteOffset::new(0)
                    } else {
                        // Length is at the beginning of the ObjectInner? No, Vector struct.
                        // Actually, Length field in RawArrayData is special.
                        // If it's not the data, we should probably still calculate offset correctly if we want it to be stable.
                        // But RawArrayData is a hack anyway.
                        ByteOffset::new(
                            ptr.addr()
                                // SAFETY: F10.BorrowedStorageStable — `data` is still immutably borrowed and matched as vector
                                // storage, so its backing allocation remains stable for this offset.
                                .wrapping_sub(unsafe { data.storage.raw_data_ptr() }.addr()),
                        )
                    };
                    drop(data);
                    ctx.push(StackValue::ManagedPtr(
                        ManagedPtr::new(
                            NonNull::new(ptr),
                            target_type,
                            Some(ObjectRef(Some(*h))),
                            false,
                            Some(offset),
                        )
                        .into(),
                    ));
                    return StepResult::Continue;
                }
            }
        }
    }

    if parent.is_null() {
        return ctx.throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
    }
    let (origin, base_offset) = match get_ptr_context(ctx, &parent) {
        Ok(v) => v,
        Err(e) => return e,
    };

    let res_ctx = ctx
        .current_context()
        .for_type_with_generics(field.parent, &lookup);
    let name = &field.field().name;

    let layout = dotnet_vm_ops::vm_try!(instance_field_layout_cached(field.parent, &res_ctx));
    let field_layout = layout.get_field(field.parent, name.as_ref()).expect(
        "field was resolved from field.parent by locate_field, so it exists in that type's layout",
    );

    let field_offset = if field.parent.has_type_name("System.String") && name == "_firstChar" {
        base_offset
    } else {
        base_offset + field_layout.position
    };
    let t = dotnet_vm_ops::vm_try!(res_ctx.get_field_type(field));
    let target_type = dotnet_vm_ops::vm_try!(ctx.loader().find_concrete_type(t));

    // Check if this is a ref field (ManagedPtr layout)
    if matches!(
        field_layout.declared_layout(),
        LayoutManager::Scalar(Scalar::ManagedPtr)
    ) {
        // This is a ref field - we need to deserialize the ManagedPtr from the field bytes
        // to get its actual origin, not use the parent's origin!
        // We must read the raw bytes and resolve the ManagedPtr directly.

        use dotnet_value::pointer::ManagedPtr as MP;

        let mut ptr_bytes = MP::serialization_buffer();
        // SAFETY: F10.RawMemoryAccessValid — `get_ptr_context` decoded the live parent origin, and `field_offset` and
        // `ptr_bytes` come from the resolved ManagedPtr field layout and serialization width.
        dotnet_vm_ops::vm_try!(unsafe {
            ctx.read_bytes(origin.clone(), field_offset, &mut ptr_bytes)
        });

        // Deserialize through the caller-owned cache. It retains only rooted
        // Heap handles; the VM still resolves a fresh storage base on every hit.
        // SAFETY: F1.GcHandleRooted; F10.RawMemoryAccessValid — the read copied the complete encoding
        // from a live ManagedPtr field, whose storage keeps its encoded Heap handle rooted.
        let info = match unsafe { ctx.read_managed_ptr_with_heap_cache(&ptr_bytes) } {
            Ok(i) => i,
            Err(e) => {
                return StepResult::internal_error(format!(
                    "ManagedPtr deserialization failed: {:?}",
                    e
                ));
            }
        };
        let managed_ptr = MP::from_info_full(info, target_type, false);

        ctx.push(StackValue::ManagedPtr(managed_ptr.into()));
    } else {
        // Resolve against the same origin moved into the pointer: a Transient
        // origin owns the snapshot containing this address. This retains no
        // additional storage guard or arena lease.
        let field_ptr = dotnet_vm_ops::vm_try!(ctx.resolve_address(&origin, field_offset));
        let info = ManagedPtrInfo {
            address: Some(field_ptr),
            offset: dotnet_value::pointer::PointerOffset::from_byte_offset(&origin, field_offset),
            origin,
        };
        ctx.push(StackValue::ManagedPtr(
            ManagedPtr::from_info_full(info, target_type, false).into(),
        ));
    }

    StepResult::Continue
}

#[dotnet_instruction(LoadStaticFieldAddress(param0))]
pub fn ldsflda(ctx: &mut VesContext<'_, '_>, param0: &FieldSource) -> StepResult {
    let (field, lookup): (_, GenericLookup) = dotnet_vm_ops::vm_try!(ctx.locate_field(*param0));
    let static_lookup = canonical_static_lookup(&field, &lookup);

    ctx.start_static_field_effect(StaticFieldAction {
        field,
        generics: static_lookup,
        kind: StaticFieldKind::Address,
    })
}

pub(crate) fn complete_static_field(
    ctx: &mut VesContext<'_, '_>,
    action: StaticFieldAction,
) -> StepResult {
    let input = match action.kind {
        StaticFieldKind::Load { volatile } => StaticFieldLeafInput::Load {
            field: action.field,
            generics: action.generics,
            volatile,
        },
        StaticFieldKind::Store { volatile } => {
            let value = vm_pop!(ctx);
            StaticFieldLeafInput::Store {
                field: action.field,
                generics: action.generics,
                volatile,
                value: Ok(Some(value)),
            }
        }
        StaticFieldKind::Address => StaticFieldLeafInput::Address {
            field: action.field,
            generics: action.generics,
        },
    };
    let result = static_field_leaf(ctx, input);
    complete_static_field_leaf(ctx, result)
}
