# Plan 30 fresh invocation baseline

**Capture date:** 2026-12-03 UTC<br>
**Purpose:** Fresh ST/MT invocation baseline, collected before runtime edits for Plan 30. These results are independent of earlier plan evidence and are not a post-change comparison.

## Source, toolchain, fixtures, and host

The measured source was clean commit `edb7e906b5a44063f976f8970f8ece72782bcca2` (`supervised/smarter-dispatch`, tree `93fdb79311e64b11da5f2ddfa26068c956147697`). The working tree was clean at the start of fixture generation and both stock builds. The Cargo.lock SHA-256 is `cc89f4696e9a25d0206b710f051da06fd01694f69b1e4a18bdb43c25bbad5de2`.

- Host: AMD Ryzen 9 9900X, 12 cores / 24 logical CPUs; Linux `7.3.6-arch1-2`; CPUs 0–23 allowed, timed processes pinned to CPU 8; `perf 7.3.7-1`; `perf_event_paranoid=1`.
- Rust/Cargo: `rustc 1.95.0 (59807616e 2026-04-14)`, LLVM 22.1.2; `cargo 1.95.0 (f2d3ce0bd 2026-03-21)`.
- .NET: SDK 10.0.114 (MSBuild 18.0.36), host/runtime 10.0.14; SDK 8.0.133 is also installed.
- Fixture generation: `cargo run -p xtask -- fixtures build` succeeded with 0 errors and 245 SDK warnings. It produced 8,340 files under `target/debug/dotnet-fixtures`; `.fixtures_hash` contains `6174412876418838435` (file SHA-256 `a86b54fc037f512e6b38a876813bdccbffbc9c8bbd6accffd828a4dd9fe1465f`). SHA-256 hashes for all 35 tracked `dotnet-benchmarks` fixture source files are retained in the raw capture directory.
- Build and timed-run environment: `RAYON_NUM_THREADS=4`; disk-backed `TMPDIR=target/perf-traces/plan30/baseline/tmp` on the `/home` NVMe filesystem; `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS` unset. Full SDK output, Cargo metadata, fixture source hashes, host inventory and environment are retained in `target/perf-traces/plan30/baseline/`.

## Builds and executable identities

The stock executables were built with the requested optimized profile and benchmark targets. Each lane used an isolated `CARGO_TARGET_DIR`; builds were sequential and finished before any stock timing. Executable copies at the paths below were used for all prewarms, measurements and fixed-work runs.

```sh
cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --bench end_to_end --bench substring --no-run

cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --features multithreading \
  --bench end_to_end --bench substring --no-run
```

| Lane / target | Retained executable | SHA-256 | ELF build ID |
|---|---|---|---|
| ST `end_to_end` | `target/perf-traces/plan30/baseline/binaries/st/bench-fat/deps/end_to_end` | `ebe4a9bb51a3147a257dc4c0e62f9280ce62455c1d6d42775c86a8b4b06a1ccf` | `6e33608459bbd7df17bbb2359aaa951170b2d833` |
| ST `substring` | `target/perf-traces/plan30/baseline/binaries/st/bench-fat/deps/substring` | `2e8be63b8ee232c50b41a5330fe2c5d3d8062424291aaf20d7453585e2dec25b` | `b409c76877fb426716c28cd4c10a8c66a733008a` |
| MT `end_to_end` | `target/perf-traces/plan30/baseline/binaries/mt/bench-fat/deps/end_to_end` | `1b03a4e7e22a4a440b6e47c88ccee4fc0c9fb3bf841db5e79fbe4695760e476e` | `4b756f6a193b44590c400fd0ba408108d5ab5433` |
| MT `substring` | `target/perf-traces/plan30/baseline/binaries/mt/bench-fat/deps/substring` | `4c121fa915fb7c1d9522f084fbea29d042916782d47d113d6358834ebd753d8f` | `2362fa386febfca37b71670c11b8b5444bb5ce9f` |

Cargo build logs retain the original hash-suffixed executable paths and commands. `binary-identities.tsv` records the identities above.

## Exact selection and procedure

The exact selectors were `end_to_end/{dispatch,stack,reflection,string,alloc_throughput,gc,gc_cross_arena}` and `substring/{substring_empty_small,substring_large}` in both lanes. All selectors were prewarmed before measurement with the requested exact test-mode form:

```sh
taskset -c 8 "$bin" --bench "$selector" --exact --test
```

Every prewarm log contains the selected test and `Success`. The .NET build servers were shut down after prewarming. Each stock timing used the exact requested Criterion arguments, with a 240-second requested measurement for `reflection` and `gc`, and 60 seconds for every other selector:

```sh
taskset -c 8 "$bin" --bench "$selector" --exact \
  --sample-size 30 --warm-up-time 3 --measurement-time "$seconds" \
  --noplot --save-baseline plan30-before
```

Each fixed-work run used:

```sh
taskset -c 8 perf stat -r 5 -e instructions:u -- \
  "$bin" --bench "$selector" --exact --test
```

`RAYON_NUM_THREADS`, `TMPDIR`, and the unset custom Rust flags applied to all timed invocations. Criterion histories are isolated under `target/perf-traces/plan30/baseline/criterion-data/{st,mt}/criterion/`, so ST and MT cannot overwrite one another. There were no concurrent builds or fixture compilations during stock timing. Every one of the 18 stock Criterion runs exited successfully with 30 samples; every one of the 18 `perf stat` commands exited successfully and recorded five `Success` bodies.

## Stock results

Times are milliseconds. Each time is Criterion's `mean` point estimate with its 95% confidence interval from `estimates.json`; it is not the console's median/slope triplet. Instructions are the `perf stat -r 5` mean and reported spread for one exact `--test` body per process. These instruction counts include process startup, harness/loader work and teardown; they are not interpreter-loop-only counts.

| Lane | Exact selector | Mean (95% CI), ms | `instructions:u` mean (spread) | Fixed-work bodies |
|---|---|---:|---:|---:|
| ST | `dispatch` | 380.458 (380.201–380.736) | 14,994,546,569 (±0.00%) | 5/5 |
| ST | `stack` | 496.054 (495.537–496.618) | 17,889,583,296 (±0.10%) | 5/5 |
| ST | `reflection` | 254.717 (253.910–255.533) | 12,998,342,754 (±0.01%) | 5/5 |
| ST | `string` | 362.555 (361.871–363.655) | 19,214,384,582 (±0.00%) | 5/5 |
| ST | `alloc_throughput` | 347.169 (346.195–348.125) | 14,141,085,541 (±0.01%) | 5/5 |
| ST | `gc` | 252.198 (251.522–252.860) | 13,088,029,080 (±0.01%) | 5/5 |
| ST | `gc_cross_arena` | 89.436 (89.346–89.528) | 11,292,886,025 (±0.02%) | 5/5 |
| ST | `substring_empty_small` | 113.020 (112.321–113.789) | 2,089,968,755 (±0.02%) | 5/5 |
| ST | `substring_large` | 15.654 (15.050–16.246) | 1,024,711,283 (±0.11%) | 5/5 |
| MT | `dispatch` | 411.015 (409.469–412.448) | 15,210,463,700 (±0.01%) | 5/5 |
| MT | `stack` | 502.058 (500.848–503.368) | 18,037,591,532 (±0.04%) | 5/5 |
| MT | `reflection` | 288.711 (288.488–288.917) | 13,370,672,443 (±0.01%) | 5/5 |
| MT | `string` | 340.742 (340.444–341.032) | 19,293,687,420 (±0.00%) | 5/5 |
| MT | `alloc_throughput` | 368.253 (367.847–368.721) | 14,291,063,631 (±0.01%) | 5/5 |
| MT | `gc` | 272.437 (272.342–272.527) | 13,217,583,331 (±0.01%) | 5/5 |
| MT | `gc_cross_arena` | 97.434 (97.378–97.490) | 11,355,372,637 (±0.02%) | 5/5 |
| MT | `substring_empty_small` | 114.001 (113.912–114.093) | 2,104,298,608 (±0.03%) | 5/5 |
| MT | `substring_large` | 27.218 (27.096–27.335) | 1,022,662,814 (±0.23%) | 5/5 |

Criterion reported outliers, retained with full classifications in each raw stdout log: ST `dispatch` 3/30 high mild; ST `string` 1/30 high severe; ST `gc` 10/30 (3 low severe, 4 low mild, 1 high mild, 2 high severe); MT `dispatch` 1/30 low mild; MT `stack` 2/30 high mild; MT `reflection` 7/30 (1 low severe, 2 low mild, 4 high mild); MT `alloc_throughput` 3/30 high mild. The other 11 rows reported no outliers. All 18 runs completed the full 30-sample set without a short-sample warning.

## Host load and noise disposition

Per-selector host snapshots and five-second `vmstat` streams are retained beside each measurement. The one-minute load averages at the Criterion starts ranged from 0.80 to 2.68 in ST and 0.90 to 1.74 in MT on this 24-logical-CPU host. Excluding each `vmstat` stream's initial since-boot average row, measured global CPU idle averaged 95.2% for ST (range 90–96%) and 96.1% for MT (range 95–98%). Pre-run process snapshots showed no competing user process on CPU 8; the benchmark was pinned there. These host observations do not indicate a noisy capture, so no timing repeat was needed. Criterion outliers remain explicitly reported above and in the raw logs; the outlier-heavy ST `gc` and MT `reflection` rows should be treated with their recorded uncertainty rather than as point-only comparisons.

The first batch command reached its tool time limit after completing ST `gc_cross_arena`; an incomplete ST `substring_empty_small` attempt (44 seconds, no accepted Criterion result and no fixed-work run) is archived under `incomplete-attempts/`. It is excluded. The complete ST substring capture was rerun and is the accepted row above.

## Separate allocation and runtime diagnostics

These are separate, instrumented diagnostic runs, not stock timing data. Fresh ST and MT `end_to_end` executables were built after all stock timings with `bench-instrumentation` enabled, then each named selector was run once with exact `--test`; all 14 diagnostic bodies succeeded. The build commands were:

```sh
cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --features bench-instrumentation \
  --bench end_to_end --no-run

cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --features multithreading,bench-instrumentation \
  --bench end_to_end --no-run
```

The instrumented executable identities are retained in `instrumented-binary-identities.tsv`; their SHA-256 values are `c4cf4292e00d505c90c7034124f76850f3c48f380b3b313c96d851a2482cddd4` (ST) and `4ba1b686a2137a5a47a5fad8c5c9ba02c49e604eeb4677aad707eecb4e76e4e8` (MT). Raw metrics JSON for each diagnostic body is in `diagnostics/{st,mt}/<selector>/metrics.json`.

The instrumentation exposes allocation-pressure charges/bytes only in the MT configuration: the charging call sites are gated on `multithreading` (for example `dotnet-value/src/object/mod.rs`). ST's zero-valued pressure counters are therefore **unavailable**, not evidence that ST allocations are zero. MT's one-body snapshots report:

| Selector | MT tracked pressure charges / bytes | Detail by source with nonzero charges |
|---|---:|---|
| `dispatch` | 6 / 936 | object 5 / 760 B; vector 1 / 176 B |
| `stack` | 0 / 0 | none |
| `reflection` | 72,000 / 8,288,000 | string 40,000 / 3,328,000 B; vector 32,000 / 4,960,000 B |
| `string` | 9 / 1,180,440 | string 6 / 786,816 B; vector 3 / 393,624 B |
| `alloc_throughput` | 50,000 / 9,200,000 | object 50,000 / 9,200,000 B |
| `gc` | 45,000 / 7,560,000 | object 45,000 / 7,560,000 B |
| `gc_cross_arena` | 2,401 / 413,448 | object 1,200 / 211,200 B; vector 1,201 / 202,248 B |

These are selected runtime allocation-pressure charges, not Rust allocator-call counts, total heap allocation, or a proof about future/root-set allocations. The JSON snapshots additionally retain frame-pool, cache, opcode, GC-pause and fixed-point counters. All per-source values and both lane snapshots are summarized in `allocation-diagnostics.csv`; the complete JSON is authoritative. The instrumented build and execution costs are not included in the stock baseline table.

## Raw artifact index

All raw, ignored artifacts are retained under `target/perf-traces/plan30/baseline/`:

- `provenance.txt`, `measurement-environment.txt`, `cargo-metadata.json`, fixture build output and 35 fixture source hashes;
- `build/{st,mt}/` Cargo output and exact source executable paths; `binaries/{st,mt}/` retained stock executables; `binary-identities.tsv`;
- `prewarm/{st,mt}/<selector>/` exact command, stdout, stderr and pass metadata;
- `measurements/{st,mt}/<selector>/` exact Criterion/perf commands, raw stdout/stderr, per-run host snapshots, `vmstat` and status metadata;
- `criterion-data/{st,mt}/criterion/<selector>/plan30-before/{estimates.json,sample.json,benchmark.json,tukey.json}` for every accepted row;
- `build-instrumented/`, `instrumented-binary-identities.tsv`, and `diagnostics/{st,mt}/` for the separate instrumentation build and snapshots;
- `summary.csv`, `allocation-diagnostics.csv`, and the excluded partial capture under `incomplete-attempts/`.
