# Shared raw-memory access

## Reproductions before slice 1

Three tests in the `tests` module of
[`access.rs`](../../../crates/dotnet-runtime-memory/src/access.rs), run on `e95c5e66`
with nightly-2026-05-27 and Tree Borrows. Two of them failed there.
[Slice 1](../46-shared-memory-access.md#slices) fixed the races and committed the
tests as regressions, with a fourth for `write_bytes`; all pass after it.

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

## Slice 1 cost

Whole processes, the release CLI built from `ae4025b5` against the same commit with
slice 1 applied, `multithreading` build, alternating with the order within a pair
swapped each time, 20 pairs per program. Medians of user plus system CPU time in
milliseconds. "Pair" is the median and the range of the change within a pair. The load
average was 2.2 at the start and 2.4 at the end.

| Program | Before | After | Change | Pair | Slower |
|---|---:|---:|---:|---:|---:|
| `heap_access` | 313.9 | 314.2 | +0.1% | +0.2% (−3.3 to +5.4) | 12 |
| `memory` | 259.2 | 260.0 | +0.3% | +0.4% (−3.2 to +3.6) | 11 |
| `unsafe_buffer` | 224.7 | 226.1 | +0.6% | +0.6% (−2.9 to +3.8) | 13 |
| `linq_pipeline` | 281.0 | 279.3 | −0.6% | −0.9% (−3.7 to +2.0) | 6 |
| `ef_inmemory` | 1409.4 | 1409.8 | +0.0% | −0.2% (−3.1 to +6.5) | 8 |
| `span` | 177.8 | 179.7 | +1.1% | +0.5% (−5.7 to +4.3) | 12 |
| `stack` | 375.0 | 372.3 | −0.7% | −0.7% (−4.4 to +2.4) | 8 |
| `threading` | 72.2 | 72.4 | +0.3% | +0.4% (−6.2 to +12.9) | 12 |

CPU time stands in for wall time here. Wall time of these processes moves in steps of
50 ms (314.8, 264.7, 214.6, 164.4 and 64.4 ms for five of them), so it cannot show a
change smaller than a step; in 20 wall-time pairs every program but `ef_inmemory`
(−3.8%) changed by less than 0.1%. `static_fields` is a Criterion benchmark with no
fixture process and was not measured.

## Miri stops on mixed-width atomic stores

With slice 1, `safe_api_tests::owned_origin_typed_access_checks_complete_range` makes
Miri from nightly-2026-05-27 panic with `cannot have partially overlapping store
buffer when previous write was atomic` (`weak_memory.rs:239`). The test stores one
byte and then a 4-byte integer over it, both now atomic. The panic is in Miri, not a
reported error in the program: this standalone program reproduces it only while a
second thread is alive, and no two accesses in it race.

```rust
let mut word = [0u64; 2];
let p = (&raw mut word).cast::<u8>();
// with another thread parked on a channel:
AtomicU32::from_ptr(p.cast()).store(1, Relaxed);
AtomicU32::from_ptr(p.add(4).cast()).store(1, Relaxed);
AtomicU64::from_ptr(p.cast()).store(42, Relaxed);
```

The same program passes on nightly-2026-12-29 (rustc 543beefeb, 2026-12-28) and on
nightly-2026-05-27 with `-Zmiri-disable-weak-memory-emulation`. The pinned nightly
moved to nightly-2026-12-29 with slice 1.

Run locally on nightly-2026-12-29 with slice 1 applied, all passing:

- every command of the `miri-value`, `miri-frame-blocks`, `miri-owner-retention` and
  `miri-runtime-memory` jobs;
- pointer batches 1 to 4 in both feature configurations
  (`scripts/pointer_provenance.sh batch`);
- the two `safe_api_tests` and the two `volatile_dispatch_tests` in `dotnet-vm` with
  default features;
- the provenance lints and the corpus replay of all four fuzz targets, which use the
  same nightly.

Not run locally: the `miri-cross-arena` shards, the 90 `miri-pointer-controls` shards
and the advisory `miri.yml` jobs.
