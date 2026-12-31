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

## Trace time

The comparison isolates the collector change between `78ab6ab6` and `38997457`.
It excludes the later changes to inline arrays, field access and memory validation.
The baseline already includes the benchmark code and removal of the unused resurrection walk.

Criterion ran the four `runtime_primitives` trace benchmarks on CPU 6 with the
`bench-fat` profile. Each feature configuration had four pairs of runs, swapping
the build order each time, with 30 samples, 250 ms warm-up and 700 ms measurement
per case. Each array contains 65,536 elements. The object contains a reference and
an integer. The reference cases count targets without running a collection.

Before and after are medians of Criterion point estimates. Paired change is the median
of the within-pair percentage changes. It can differ from the ratio of the two medians,
especially when a run is interrupted.

| Features | Trace | Before | After | Paired change |
|---|---|---:|---:|---:|
| Default | `int[]` | 1.34 ns | 1.25 ns | −6.7% |
| Default | `object[]` | 88.48 µs | 88.30 µs | −0.1% |
| Default | Array of structures | 220.13 µs | 212.82 µs | −3.4% |
| Default | One object | 3.97 ns | 4.18 ns | +5.0% |
| No default features | `int[]` | 1.43 ns | 1.47 ns | +4.1% |
| No default features | `object[]` | 42.68 µs | 32.99 µs | −21.5% |
| No default features | Array of structures | 216.82 µs | 209.89 µs | −3.9% |
| No default features | One object | 3.90 ns | 4.42 ns | +4.2% |

The first implementation built the block before testing the element layout.
Restoring the early return for primitive arrays avoids that work. The final slot
check subtracts the fixed slot width from the block length with `checked_sub`
before comparing the offset. That lets the compiler move the subtraction outside
the array loop.

### Small objects

The object case was close to the plan's 5% threshold. Six more alternating pairs
per configuration used 60 samples, 400 ms warm-up and 1.5 s measurement. The last
column counts pairs in which the new estimate was slower by more than 5% and the
Criterion confidence intervals were disjoint.

| Features | Before | After | Paired change | Pairs over threshold |
|---|---:|---:|---:|---:|
| Default | 4.07 ns | 4.23 ns | +5.95% | 4 of 6 |
| No default features | 3.79 ns | 4.03 ns | +6.46% | 5 of 6 |

The increase is about 0.2 ns per trace in this case. The measurements do not
isolate the cost of any particular instruction.

## Whole programs

Each program ran as a fresh process under the release CLI with default features.
One warm-up round preceded 20 measured rounds. Each round ran the old binary,
a byte-identical copy as a control, and the new binary, reversing the order on
alternate rounds. Times include process startup. The control column for variation
is the median absolute percentage difference between the two old runs in each
round. A positive paired change means the new build took longer.

| Program | Before (ms) | Control (ms) | After (ms) | Paired change | Control variation | Slower pairs |
|---|---:|---:|---:|---:|---:|---:|
| `AllocationPressure` | 184.5 | 182.9 | 194.5 | +3.54% | 2.04% | 15 |
| `AllocationThroughput` | 228.6 | 231.6 | 225.1 | +1.09% | 2.80% | 13 |
| `CrossArenaGcPressure` | 106.5 | 106.6 | 107.1 | +1.20% | 2.96% | 12 |
| `ConditionalWeakTableOps` | 836.4 | 835.0 | 881.5 | +1.40% | 2.98% | 12 |
| `LinqPipelineBenchmark` | 269.1 | 272.2 | 274.4 | +1.10% | 2.91% | 12 |
| `EfInMemory` | 1344.0 | 1348.2 | 1378.9 | +0.18% | 1.71% | 11 |

Five paired changes fell within the differences between copies of the old build.
`AllocationPressure` exceeded that range. An earlier build, before the last change
to the slot bounds check, also took longer on that program (+2.06% in 20 pairs
with 1.38% control variation). The original report reversed the two builds by
using their first appearance in the file. The results here group by binary name
within each round and were checked independently against the logged times.

### Allocation repeat

A separate run of the same release binaries used 24 more rounds after one warm-up.
Each of the six possible orders occurred four times. This moves the control between
all three positions. `AllocationPressure` builds linked lists of nodes with an
integer and a reference. `AllocationThroughput` allocates objects with four integers
and no references.

| Program | Before (ms) | Control (ms) | After (ms) | Paired change | Control variation | Slower pairs |
|---|---:|---:|---:|---:|---:|---:|
| `AllocationPressure` | 177.2 | 176.3 | 181.2 | +2.17% | 2.16% | 17 |
| `AllocationThroughput` | 209.6 | 208.0 | 210.5 | +0.20% | 2.17% | 13 |

The collector build took longer on `AllocationPressure` in 32 of the 44 measured
pairs across both runs. In the repeat the difference was close to control variation.

### How often the object trace runs

Three separate runs of each binary with `DOTNET_TRACE_GC_PTR_READ=1` all logged
165 calls to `FieldStorage::trace`, 102 aligned reference visits and 39 traces of
`Program/Node`. The fixture allocates 45,000 nodes.

At 0.2 ns extra per node trace, 39 visits would add about 8 ns. That estimate
cannot explain a difference of several milliseconds. Logging changes execution
timing, so these separate runs establish counts only. The cause of the wall-time
difference remains unknown.

The maintainer's acceptance of the small-object cost depended on the whole programs
staying within control variation. Keep the performance decision open. Compare
time spent allocating and accessing fields against time spent collecting before
changing the trace loop.
