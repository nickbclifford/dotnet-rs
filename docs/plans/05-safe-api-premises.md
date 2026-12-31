# Safe APIs whose soundness rests on unchecked caller premises

**Status:** Complete
**Outcome:** Typed fields check the requested slot. Decoding a reference and performing
a raw copy or fill require the caller to establish the safety conditions below.

## Enforced premises

1. [Typed field access](../GC_AND_MEMORY_SAFETY.md#field-access) checks reference kind and
   position, and rejects primitive ranges that overlap a reference. `FieldType` is sealed.
   Its raw decoder and the `FieldRef` reference methods are unsafe.
2. `Object::size_bytes` reads `FieldStorage::data_len` from the buffer descriptor.
   [Tracing](../GC_AND_MEMORY_SAFETY.md#tracing-reference-slots) borrows only individual slots.
3. [`RawMemoryOps::copy_retained_block`](../../crates/dotnet-vm-ops/src/ops.rs) and
   [`fill_one_chunk`](../../crates/dotnet-intrinsics-unsafe/src/mem_helpers.rs)
   require unsafe callers to supply valid ranges. A copy into traced storage also requires
   valid reference encodings and synchronization through publication.
4. [Owned range checks](../GC_AND_MEMORY_SAFETY.md#pointer-ownership-and-access) enforce
   storage bounds. The caller remains responsible for rooting and synchronization.
   For unmanaged addresses the caller must also establish the extent and lifetime.

## Refuted (do not re-raise)

- **SIMD length preconditions.** `dotnet_simd::copy_nonoverlapping` asserts equal lengths, and
  `&mut`/`&` exclude overlap; the architecture modules are reachable only through it.
- **Stop-the-world GC reading storage aliased by a parked writer.** A thread does not park while
  it holds a `ThreadSafeLock` write guard, and `request_stop_the_world` asserts the same
  (`request_stop_the_world_rejects_active_thread_safe_write_guard`). `FieldStorage` and static-map
  guards are held only in closures with no safepoint poll; that half is convention, stated in the
  `F1.StwParked` registry row.
- **`ThreadSafeLock::trace` in release** uses `try_read` and panics rather than aliasing.

## Out of scope

Safe byte writes into reference slots (`Vector::get_mut`, `FieldStorage::with_data_mut`,
`ObjectRef::with_data_mut`, and `ObjectPtr::with_data_mut`, which also skips the owner barrier)
are tracked under [shared raw-memory access](README.md#memory-safety-and-soundness).

## Checks

- Field-access regressions (wrong kind, interior offset, overflow, nested structs, arrays) and
  owned-origin bounds regressions through a real `VesContext`, in both feature configurations and
  under pinned Miri ([CI](../CI.md#miri)).
- `cargo test -p dotnet-value --doc` checks the sealed trait and the unsafe boundaries
  for raw decoding and reading object references and managed pointers.
- `bash scripts/check_doc_drift.sh`.
