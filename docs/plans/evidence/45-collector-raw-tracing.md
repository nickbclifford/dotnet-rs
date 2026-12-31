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
These counts describe the collector revision. The [current selector](../../CI.md#miri)
also exercises field access during native writes and atomic reference round trips.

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
It excludes the later changes to inline arrays, field access, memory validation and bulk copies.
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

### CPU samples and code placement

The original binaries still differed when restricted to CPUs 3–5 on a Ryzen 9 9900X.
In 36 interleaved triples, `perf stat` measured a median paired increase of 2.80%
in user cycles and 0.01% in retired instructions. Wall time rose 2.52% against
0.83% control variation. Without pinning, another 36 triples gave +1.97% cycles
and −0.01% instructions.

A separate profile sampled every 127,921 user cycles in 24 triples on the same
three CPUs. These are mean millions of cycles estimated from samples attributed
to the named functions. Inlined work counts toward its containing symbol.
The groups omit unresolved symbols and do not measure inclusive call time.

| Sampled symbols | Old | Old copy | New |
|---|---:|---:|---:|
| `gc_arena`, VM GC, tracing and sweeping | 0.35 | 0.28 | 0.42 |
| Named allocation functions, `newobj` and `new_object` | 9.58 | 9.76 | 9.79 |
| Field instructions, field layout lookup, `FieldStorage` and runtime memory | 96.38 | 94.92 | 99.47 |
| VM dispatch | 55.70 | 54.65 | 58.15 |
| Entire process | 847.74 | 839.52 | 856.79 |

The samples show little time in the collector. The two builds also place
unrelated hot functions at different addresses. For example, `stloc` moved
from 0x4931a0 to 0x3d1360. Two experiments tested sensitivity to the build.

- Relink both revisions with the same list of Rust symbols, first in the old
  binary's address order and then in the new one's. The lists used the first
  occurrence of each `dotnet_` text symbol from `nm -n`, excluding LLVM suffixes,
  passed to lld with `--symbol-ordering-file`. In 24 interleaved rounds the
  paired changes were −0.67% and −2.08%, while the original binaries in those
  rounds differed by +2.52%. A list constrains order, not exact addresses.
- Rebuild both revisions in each of two fresh directories with ordinary release
  settings. Across 36 interleaved rounds the paired changes were −1.85% and
  +0.45%. The two rebuilds of the **old** revision alone took 3.02% and 1.91%
  longer than the original old binary.

### Holding the executable fixed

A temporary diagnostic build of `38997457` also included the three old layout
trace methods and the old field, vector and frame-home trace bodies from
`78ab6ab6`. A process-wide `LazyLock<bool>` selected the path at those three
entry points. Two selector values used the old path and one used the new path.
This kept the program, link layout and selector overhead common to all runs.
The old path was used only for this experiment on fixtures without concurrent
native writes.

On CPUs 3–5, 48 triples of `AllocationPressure` gave +0.44% wall time against
1.70% control variation and +0.38% user cycles against 1.64%. The following
whole-program run used normal CPU scheduling and 24 fresh-process triples per
fixture. Each order occurred four times. After an interrupted round, the last
two rounds ran after another warm-up. Only complete rounds count. Other tests
ran on the host during these measurements.

| Program | Old (ms) | Control (ms) | New (ms) | Paired change | Control variation | Slower pairs |
|---|---:|---:|---:|---:|---:|---:|
| `AllocationPressure` | 189.8 | 192.8 | 190.7 | +0.72% | 2.14% | 13 |
| `AllocationThroughput` | 227.1 | 226.2 | 227.2 | −0.69% | 1.63% | 8 |
| `CrossArenaGcPressure` | 106.6 | 105.8 | 105.2 | −0.83% | 1.11% | 9 |
| `ConditionalWeakTableOps` | 839.5 | 838.3 | 847.6 | +0.83% | 2.34% | 14 |
| `LinqPipelineBenchmark` | 270.5 | 274.4 | 270.1 | −0.07% | 1.02% | 11 |
| `EfInMemory` | 1400.9 | 1393.2 | 1403.0 | +0.26% | 1.53% | 13 |

All six paired changes fell within control variation. The original release
binaries still show a difference, but it changes sign with code placement and
does not persist when both collectors share an executable. The measurements
cannot identify a particular processor stall or guarantee the timing of a
future link. Keep the collector fix and accept the measured small-object cost
under the maintainer's whole-program condition.
