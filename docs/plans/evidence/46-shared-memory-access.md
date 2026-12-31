# Shared raw-memory access

## Reproductions before slice 1

Three temporary tests in the `tests` module of
[`access.rs`](../../../crates/dotnet-runtime-memory/src/access.rs), run on `e95c5e66`
with nightly-2026-05-27 and Tree Borrows. They are not committed: two of them fail until
[slice 1](../46-shared-memory-access.md#slices), which adds them as regressions.

```sh
export MIRIFLAGS="-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks"
cargo +nightly-2026-05-27 miri test -p dotnet-runtime-memory --lib plan46_ -- --test-threads=1
cargo +nightly-2026-05-27 miri test -p dotnet-runtime-memory --lib --no-default-features plan46_read_bytes -- --test-threads=1
```

Run one test by name to see each failure, since Miri stops at the first race.

| Test | Features | Result |
|---|---|---|
| `plan46_read_bytes_during_adjacent_native_write` | default | `Data race detected between (1) non-atomic write on thread unnamed-2 and (2) retag read of type [u8]` |
| `plan46_read_bytes_during_adjacent_native_write` | none | `Data race detected between (1) retag read and (2) non-atomic write on thread unnamed-2` |
| `plan46_owner_atomic_load_during_atomic_store` | default | `Data race detected between (1) atomic store on thread unnamed-2 and (2) retag read of type [u8]` |
| `plan46_ptr_atomic_load_during_atomic_store` | default | Passed |

In each failure the retag is `Vec::as_slice` in `FieldBytes::payload`, called from
`FieldStorage::with_data` through `ObjectRef::with_data` and `MemoryOwner::with_data`.
The caller is `RawMemoryAccess::read_bytes` (`access.rs:484`) in the first test and
`RawMemoryAccess::load_atomic` (`access.rs:815`) in the second.

The writer in the two atomic tests calls `store_atomic_with_unaligned_fallback`, the
function `store_atomic_ptr` wraps, so that the second thread needs no `RawMemoryAccess`
of its own. The two atomic tests were not run without `multithreading`.

Insert the tests after `owner_atomic_load_rejects_offset_past_allocation`. Add `SAFETY`
comments before committing them; the source lints require one on each `unsafe` block.

```rust
    fn plan46_object(
        f: impl for<'gc> FnOnce(
            &super::RawMemoryAccess<'_, 'gc>,
            dotnet_value::object::ObjectRef<'gc>,
            *mut u8,
        ),
    ) {
        use dotnet_types::{TypeDescription, generics::GenericLookup};
        use dotnet_utils::{gc::GCHandle, sync::Arc};
        use dotnet_value::object::{HeapStorage, Object, ObjectRef};
        use dotnet_value::storage::FieldStorage;

        type TestRoot = Rootable![()];
        let arena = Arena::<TestRoot>::new(|_| ());
        let _arena_id = dotnet_utils::sync::get_current_thread_id();
        #[cfg(feature = "multithreading")]
        let arena_handle = Box::into_raw(Box::new(ArenaHandle::new(_arena_id)));
        arena.mutate(|mc, _| {
            let gc = GCHandle::new(
                mc,
                #[cfg(feature = "multithreading")]
                unsafe {
                    (&*arena_handle).as_inner()
                },
                #[cfg(feature = "memory-validation")]
                _arena_id,
            );
            let layout = Arc::new(FieldLayoutManager {
                fields: Default::default(),
                total_size: 8,
                alignment: 8,
                gc_desc: GcDesc::default(),
                has_ref_fields: false,
            });
            let storage = FieldStorage::new_aligned(layout, vec![0; 8]);
            let base = storage.observe_data_base_for_pointer();
            let obj = ObjectRef::new(
                gc,
                HeapStorage::Obj(Box::new(Object::new(
                    TypeDescription::NULL,
                    GenericLookup::default(),
                    storage,
                ))),
            );
            let heap = crate::heap::HeapManager::new();
            let memory = super::RawMemoryAccess::new(&heap);
            f(&memory, obj, base);
        });
        #[cfg(feature = "multithreading")]
        unsafe {
            drop(Box::from_raw(arena_handle))
        };
    }

    #[test]
    fn plan46_read_bytes_during_adjacent_native_write() {
        use std::sync::atomic::{AtomicPtr, Ordering};
        plan46_object(|memory, obj, base| {
            let slot = AtomicPtr::new(base.wrapping_add(4));
            std::thread::scope(|scope| {
                scope.spawn(|| unsafe { slot.load(Ordering::Relaxed).write(7) });
                let mut dest = [0u8; 4];
                unsafe {
                    memory
                        .read_bytes(
                            Some(crate::MemoryOwner::Local(obj)),
                            dotnet_utils::ByteOffset::new(0),
                            &mut dest,
                        )
                        .unwrap()
                };
                assert_eq!(dest, [0; 4]);
            });
        });
    }

    #[test]
    fn plan46_owner_atomic_load_during_atomic_store() {
        use std::sync::atomic::{AtomicPtr, Ordering};
        plan46_object(|memory, obj, base| {
            let slot = AtomicPtr::new(base);
            std::thread::scope(|scope| {
                scope.spawn(|| unsafe {
                    store_atomic_with_unaligned_fallback(
                        slot.load(Ordering::Relaxed),
                        4,
                        7,
                        dotnet_utils::sync::Ordering::Release,
                    )
                });
                let v = unsafe {
                    memory
                        .load_atomic(
                            Some(crate::MemoryOwner::Local(obj)),
                            dotnet_utils::ByteOffset::new(0),
                            4,
                            dotnet_utils::sync::Ordering::Acquire,
                        )
                        .unwrap()
                };
                assert!(v == 0 || v == 7);
            });
        });
    }

    #[test]
    fn plan46_ptr_atomic_load_during_atomic_store() {
        use std::sync::atomic::{AtomicPtr, Ordering};
        plan46_object(|memory, _obj, base| {
            let slot = AtomicPtr::new(base);
            std::thread::scope(|scope| {
                scope.spawn(|| unsafe {
                    store_atomic_with_unaligned_fallback(
                        slot.load(Ordering::Relaxed),
                        4,
                        7,
                        dotnet_utils::sync::Ordering::Release,
                    )
                });
                let v = unsafe {
                    memory
                        .load_atomic_ptr(
                            std::ptr::NonNull::new(base).unwrap(),
                            4,
                            dotnet_utils::sync::Ordering::Acquire,
                        )
                        .unwrap()
                };
                assert!(v == 0 || v == 7);
            });
        });
    }
```
