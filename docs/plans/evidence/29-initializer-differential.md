# Plan 29 field and initializer differential gates

The initializer-failure and circular-initialization fixtures are now part of the
CLR differential harness. The single-thread fixtures use the standard exact
exit-code/stdout comparison. The cross-thread fixture uses a CLR driver that
loads the existing fixture assembly by file path and calls its `Program.Main`
from two threads in one process; this preserves the fixture's shared type
initialization state and matches the VM's two-entry multi-arena execution. The
CLR driver reports both entry-point results, and the VM control checks both
entries return 42.

## Results

All listed tests passed, with no ignored tests in these selectors.

| Control | ST (`--no-default-features`) | MT (`--features multithreading`) |
|---|---:|---:|
| `static_fields_complete_without_activation` (initialized and recursive paths) | 2 passed | 2 passed |
| `static_store_operand_` (success/collection and abandonment) | 2 passed | 2 passed |
| `cold_static_field_operations_complete_on_typed_backend` | 1 passed | 1 passed |
| VM tests matching `initializer` | 15 passed | 21 passed |
| CLR field-operation differential | 1 passed | 1 passed |
| CLR initializer-failure differential | 1 passed | 1 passed |
| CLR same-thread circular-initialization differential | 1 passed | 1 passed |
| CLR cross-thread circular-initialization differential | — | 1 passed |
| **CLR differential total** | **3/3 passed** | **4/4 passed** |

The field-operation fixture, initializer-failure fixture, and same-thread
circular fixture all exited 42 under both CLR and VM and had identical stdout.
The failure fixture verified the expected `TypeInitializationException`
behavior on both first and repeated field access; the recursive circular
fixture verified `A.x == 2` and `B.y == 1`. In the cross-thread control, the CLR
driver exited 42 and printed `42,42\n`; the VM ran two concurrent entries in
its shared multi-arena harness and both returned 42.

The broader `integration_tests_impl::diff_harness::statics_` selection also
passed 14/14 in ST and 19/19 in MT, including the filter, recursive-trigger,
generic-handle and MT wait comparisons. The expanded exact field-operation
fixture passed again 1/1 under both configurations: it clears the source static
and collects before dereferencing the cold reference-load result, and updates
and compares byrefs from two cold closed generic thread-static slots.

The statics suite was rerun on the merge candidate with the same 14/14 ST
and 19/19 MT results. The reflection static-field and Interlocked comparisons
also passed in both configurations, and the MT thread-static reflection
comparison passed. These separately exercise reflection's use of the shared
storage leaf and atomic operations through static byrefs.

## Reproduction

Run the VM controls in both configurations:

```sh
for features in '' multithreading; do
  cargo test -p dotnet-vm --lib --no-default-features --features "$features" \
    static_fields_complete_without_activation -- --test-threads=1
  cargo test -p dotnet-vm --lib --no-default-features --features "$features" \
    static_store_operand_ -- --test-threads=1
  cargo test -p dotnet-vm --lib --no-default-features --features "$features" \
    executor::native_substring_tests::cold_static_field_operations_complete_on_typed_backend \
    -- --exact --test-threads=1
  cargo test -p dotnet-vm --lib --no-default-features --features "$features" \
    initializer -- --test-threads=1
done
```

Run the exact CLR comparisons in both configurations; the MT-only comparison
runs inside the multithreading lane:

```sh
for features in '' multithreading; do
  for selector in \
    statics_cctor_field_operations_matches_dotnet \
    statics_cctor_failure_matches_dotnet \
    statics_circular_init_matches_dotnet; do
    DOTNET_USE_PREBUILT_FIXTURES=1 cargo test -p dotnet-cli --test integration_tests \
      --no-default-features --features "$features" \
      "integration_tests_impl::diff_harness::$selector" -- --exact --test-threads=1
  done
  if [ "$features" = multithreading ]; then
    DOTNET_USE_PREBUILT_FIXTURES=1 cargo test -p dotnet-cli --test integration_tests \
      --no-default-features --features "$features" \
      integration_tests_impl::diff_harness::statics_circular_init_mt_matches_dotnet \
      -- --exact --test-threads=1
  fi
done
```
