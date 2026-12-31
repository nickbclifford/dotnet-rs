# Collector reference slots

## Concurrent writes

Miri reported a data race in each of seven cases with the old collector. A shared slice
retag read the byte that another thread wrote. The table gives the byte offset in the
payload on x86-64. The first six reports list the read first. The VM test lists the write first.

| Storage | Offset | What the test checks after the change |
|---|---:|---|
| Field with an aligned object reference | 8 | One target traced |
| Field with an unaligned object reference | 9 | One target traced |
| Managed pointer | 24 | One owner traced |
| Field without a reference | 0 | No target traced |
| Array of structures | 20 | Both elements traced |
| Frame homes | 8 | One target traced |
| Arena lent during a native call | 8 | The targets in a pinned object and a pinned array survive collection |

The VM run stopped in `FieldStorage::raw_data_unsynchronized` on the old collector.
The separate vector test reproduced the array race. The VM test uses weak handles to
detect a lost target. The smaller tests count traced references.

Local runs used nightly-2026-05-27 with Tree Borrows. Run a single test by name to
see each old failure, since Miri stops at the first race. With the new collector,
all five value tests and all three frame-home tests passed both with default features
and with `--no-default-features`. The VM test passed with multithreading.

```sh
export MIRIFLAGS="-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks"
cargo +nightly-2026-05-27 miri test --locked -p dotnet-value --lib trace_tests:: -- --test-threads=1
cargo +nightly-2026-05-27 miri test --locked -p dotnet-vm-data --lib frame_homes:: -- --test-threads=1
cargo +nightly-2026-05-27 miri test --locked -p dotnet-vm --lib a_lent_arena_is_swept -- --test-threads=1
```

Native writers must leave reference slots intact. These tests exercise writes to other
bytes in the same allocation. The remaining limits on managed and native access are in
[the memory safety queue](../README.md#memory-safety-and-soundness).
