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

## Lock policy measurement

Throwaway builds of `cf256b52`, not committed. Whole processes of the release CLI,
`multithreading` build, four binaries interleaved with the order rotated each round, 20
rounds per program. The four are the unmodified build, a second copy of it as the
repeat baseline, policy A and policy B.

- **A** takes one global `parking_lot::Mutex` around the byte transfer in the heap,
  unmanaged, static and frame-home arms of `read_unaligned` and `write_unaligned`, in
  `load_home`, `store_home` and the static leaf. Transient storage takes none.
- **B** adds an `exposed` flag to each object, static block and home block, set only by
  `conv.u`. Unexposed storage reads the flag and takes no mutex; exposed storage and
  every `Unmanaged` address take it. B's mutex is held from before the bounds checks
  to after the decode, longer than A's.

Interlocked operations and block copies take no lock in either build.

The programs are the process fixtures of `heap_access`, `memory`, `unsafe_buffer`,
`linq_pipeline` and `ef_inmemory`, and seven written for this measurement:

| Program | What it runs |
|---|---|
| `StaticLoop` | 1,000,000 iterations of a static `int` load and store and a `long` add. It stands in for `static_fields`, which has no fixture process |
| `HomedRef` | 2,000,000 iterations on a local passed once by `ref`: homed, never exposed |
| `HomedPtr` | 2,000,000 iterations reading `*p` and writing `x` after `int* p = &x`: exposed |
| `Workers1`, `2`, `4` | That many threads, each with its own `int[64]`, 2,000,000 element reads and writes each |
| `Workers4Exposed` | `Workers4` with one `fixed` block on each array first, so B's flag is set |

Change in median wall time against the unmodified build, then the median and range of
the change within a round. The change in CPU time is within 1.0 point of the
wall-time change in every cell but B on `Workers4Exposed` (+97.3% CPU). The load average was 1.4 at the start and 5.5 at the end; another
project's build was running.

| Program | Base ms | Repeat | A | B |
|---|---:|---:|---:|---:|
| `heap_access` | 294.0 | −0.1%, −0.4% (−6.2 to +2.3) | +1.8%, +1.6% (−2.2 to +3.9) | +0.6%, +0.7% (−3.3 to +4.7) |
| `memory` | 234.9 | −0.2%, −0.6% (−4.7 to +3.9) | +2.5%, +2.0% (−1.4 to +6.3) | +0.4%, +0.3% (−3.1 to +2.9) |
| `unsafe_buffer` | 201.5 | −0.5%, +0.5% (−2.4 to +8.4) | +2.2%, +0.9% (−1.1 to +5.8) | +0.9%, +0.3% (−1.3 to +7.5) |
| `linq_pipeline` | 267.8 | +0.5%, +0.1% (−3.6 to +9.9) | +2.3%, +2.3% (−1.7 to +7.2) | −1.5%, −1.9% (−5.3 to +3.6) |
| `ef_inmemory` | 1428.8 | +1.1%, +0.5% (−7.1 to +17.5) | +5.4%, +1.6% (−1.9 to +14.4) | +0.3%, +0.6% (−10.2 to +12.0) |
| `StaticLoop` | 1476.0 | +3.1%, +3.3% (−1.2 to +5.2) | +1.6%, +1.4% (−3.6 to +2.7) | +0.3%, +0.3% (−3.9 to +2.2) |
| `HomedRef` | 695.5 | −0.9%, −1.0% (−7.4 to +1.6) | +2.9%, +2.7% (−3.4 to +11.0) | +0.1%, −0.0% (−6.0 to +13.1) |
| `HomedPtr` | 732.1 | −0.3%, −0.2% (−4.1 to +10.1) | +3.2%, +3.1% (−1.1 to +8.8) | +1.7%, +2.2% (−1.4 to +7.7) |
| `Workers1` | 1174.1 | −0.6%, −0.5% (−1.7 to +1.6) | +3.2%, +3.6% (+0.6 to +6.0) | +1.6%, +1.8% (−1.2 to +4.1) |
| `Workers2` | 1270.7 | −0.5%, −0.5% (−4.2 to +1.4) | +4.4%, +4.7% (+3.4 to +8.3) | −0.9%, −1.3% (−4.8 to +0.2) |
| `Workers4` | 1425.2 | −0.8%, −0.5% (−12.9 to +4.4) | +19.3%, +20.3% (+3.4 to +22.9) | +0.5%, +0.9% (−7.8 to +9.3) |
| `Workers4Exposed` | 1392.0 | +0.4%, +0.4% (−1.8 to +3.1) | +21.0%, +20.9% (+17.3 to +23.9) | +102.2%, +102.1% (+98.6 to +107.3) |

The repeat baseline of `StaticLoop` is 3% slower than the first copy of the same
binary in this run and in an earlier one (+3.8%), so that program cannot show a change
below about 4%.

How long the mutex is held decides the contended cost. Two other builds of A, 20 and
12 rounds:

| Build of A | `Workers2` | `Workers4` |
|---|---:|---:|
| Lock and unlock before the access, nothing held | +6.5% | +6.3% |
| Held around the byte transfer (the table above) | +4.4% | +19.3% |
| Held from before the bounds checks to after the decode | +6.3%, +7.5% | +97.3%, +97.1% |

B's `Workers4Exposed` figure comes from the widest hold. With the hold A uses it should
cost what A does on that program, about 21%; that build was not made.

**Result: policy B.** B is within the 20% budget on every workload the plan lists. A
held around the byte transfer only is at the limit with four workers (+19.3% by
medians, +20.3% by rounds), and the step from two workers to four (+4.4% to +19.3%)
says it is over with more. Storage that is exposed and written by four threads costs
the same under B as under A.

Limits of the measurement:

- B's flag is set only by `conv.u`. Pinned handles, marshalled arguments, spans and
  CoreLib's own `fixed` blocks do not set it here, so the real policy will lock more
  storage than this build did. How much more is not measured.
- B looks up the frame a second time for each byref access to a frame home.
- The five fixtures are Debug IL and the seven new programs Release IL.
- A first build of the narrow A deadlocked: `store_home` held the mutex and called
  `write_to_unmanaged`, which took it again. The guard in slice 2 must be acquired at
  one level only.

## Slice 2 cost

The slice 2 working tree against `cf256b52`, measured the same way as the
[lock policy measurement](#lock-policy-measurement): the same twelve programs, three
binaries (the baseline, a second copy of it, slice 2), 20 rounds. The load average was
5.7 at the start and 4.2 at the end, after a test run that had just finished.

Change in median wall time, then the median and range of the change within a round,
then the change in median CPU time.

| Program | Base ms | Repeat | Slice 2 | Slice 2, CPU |
|---|---:|---:|---:|---:|
| `heap_access` | 297.4 | +1.8%, +0.5% (−1.9 to +7.1) | +2.5%, +1.9% (−2.6 to +10.6) | +2.3% |
| `memory` | 238.6 | +0.2%, −0.1% (−6.2 to +5.2) | +2.4%, +1.9% (−6.0 to +9.6) | +2.1% |
| `unsafe_buffer` | 209.7 | +0.0%, −0.1% (−5.4 to +21.3) | +2.8%, +2.4% (−2.4 to +6.8) | +2.4% |
| `linq_pipeline` | 268.2 | −0.8%, −0.2% (−5.2 to +5.1) | −0.3%, −0.6% (−4.2 to +3.6) | −0.7% |
| `ef_inmemory` | 1383.7 | −1.1%, −1.1% (−4.0 to +3.2) | −0.9%, −0.5% (−7.1 to +10.7) | −1.0% |
| `StaticLoop` | 1412.3 | −0.0%, −0.1% (−1.2 to +2.3) | +3.0%, +2.7% (+1.5 to +6.6) | +3.0% |
| `HomedRef` | 652.2 | −0.3%, −0.5% (−9.9 to +10.4) | +1.2%, +0.7% (−9.1 to +3.0) | +1.4% |
| `HomedPtr` | 688.8 | −0.9%, −1.1% (−3.6 to +2.2) | +4.9%, +4.8% (+2.5 to +13.5) | +4.9% |
| `Workers1` | 1107.0 | −0.0%, −0.1% (−2.5 to +2.9) | +1.6%, +1.4% (−0.3 to +3.0) | +1.6% |
| `Workers2` | 1222.8 | +0.2%, +0.2% (−1.9 to +7.5) | +1.5%, +1.4% (−0.7 to +4.0) | +1.5% |
| `Workers4` | 1392.0 | +0.6%, +1.1% (−3.1 to +3.4) | −0.5%, −1.0% (−3.7 to +3.7) | −0.4% |
| `Workers4Exposed` | 1396.0 | +0.8%, +0.8% (−3.3 to +4.5) | +11.6%, +11.2% (+6.6 to +15.0) | +12.0% |

Every program is within the 20% budget. `Workers4Exposed`, four threads on exposed
arrays, costs +11.6% wall and +12.0% CPU; the throwaway build that held the mutex
across the bounds checks and the decode cost +102.2%. Slice 2 acquires the guard in the
leaf, around the byte transfer only.

`StaticLoop`, `HomedPtr` and `Workers4Exposed` are the three programs whose range
within a round excludes zero. `StaticLoop` and the unexposed worker programs take no
mutex, so their change should be the flag read and the permit passed down to the leaf;
no profile was taken to confirm it.
`HomedPtr` takes the uncontended mutex on each access.

The limits listed for the policy measurement still hold, except that the flag is now
set at every site in the plan's escape rule and not only by `conv.u`.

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
