# Plan 29 static-field leaf baseline

## Scope and provenance

The baseline runtime is clean source commit `b6f29482679bf192df835df8b84b863f9699680b` on
`supervised/vm-async-ops`. All stock measurements and the cold-field harness were built before any
runtime source change. The tracked changes present during the cold-field capture were limited to the
new benchmark target and its three measurement fixtures. The baseline binaries and raw logs are
retained locally under ignored `target/perf-traces/plan29/baseline/`; this ledger records their
identities and summarizes the accepted results.

Host: AMD Ryzen 9 9900X (12 cores / 24 logical CPUs), Linux
`7.3.6-arch1-2`, `perf 7.3.7-1`, rustc/Cargo 1.95.0, .NET SDK 10.0.114. The measured benchmark
processes inherited `taskset -c 8`; the host allowed CPUs 0–23. `RAYON_NUM_THREADS=4`,
`perf_event_paranoid=2`, disk-backed `TMPDIR=target/perf-traces/plan29/baseline/tmp`,
`RUSTFLAGS` unset and `CARGO_ENCODED_RUSTFLAGS` unset. The user event was `instructions:u`.
Load and process snapshots are retained beside each measurement. No build/fixture-compilation
process overlapped a timed sample; fixture compilers were idle after prewarming.

## Fixtures and exact selection

`cargo run -p xtask -- fixtures build` completed successfully (0 errors; the SDK reported 244
warnings). Each benchmark binary was then run unprofiled in exact test mode once per selector before
measurement. This compiled/warmed its profile-local fixture DLLs. The captured full lists contain
25 end-to-end cases, the one `static_fields` case, and the two substring cases. The prewarm script
verified every requested name occurs exactly once and every body printed `Success` in both feature
lanes.

Selectors, all exact:

- `static_fields/static_fields`
- `end_to_end/{dispatch,stack,reflection,string,alloc_throughput,gc,gc_cross_arena}`
- `substring/{substring_empty_small,substring_large}`

The MT lane uses Cargo's `multithreading` feature; ST uses `--no-default-features`. All binaries use
the optimized `bench-fat` profile. Retained copies are placed under a `bench-fat/deps` path so the
benchmark harness resolves the same profile-local fixture directory as an ordinary Cargo-built
binary.

| Lane / target | Retained executable | SHA-256 | ELF build ID |
|---|---|---|---|
| MT `end_to_end` | `target/perf-traces/plan29/baseline/binaries/mt/bench-fat/deps/end_to_end` | `9df9860e7998c2a30538865d867ac4cedbe72939f69f8bc8f4d64b3ff1ce87fd` | `30af71d5a036770d0a340fabbebc50071b050d8f` |
| MT `static_fields` | `target/perf-traces/plan29/baseline/binaries/mt/bench-fat/deps/static_fields` | `14de5430d752957093ed67919661955d4deca42f4f643206d104ab8e6b525a7b` | `427de65e0e961ab1ce634e5073da329df372dedf` |
| MT `substring` | `target/perf-traces/plan29/baseline/binaries/mt/bench-fat/deps/substring` | `49eb6cfbc635ad7ccd3022cc512120ec759909c1fac3a73785b698e93499d9cb` | `00f044760ebe4fc57d6efca53af015af4c7c7dc2` |
| ST `end_to_end` | `target/perf-traces/plan29/baseline/binaries/st/bench-fat/deps/end_to_end` | `59ced8bf4d2f04fd06e9607422359d713c77eccd2be64c62abcc9755c2cc1d36` | `31f174be2ef4ca626d385b2d533d284736a9910b` |
| ST `static_fields` | `target/perf-traces/plan29/baseline/binaries/st/bench-fat/deps/static_fields` | `50f02a7c79a84a1974a98e27194d660dbaa0a6d41ab9fb709e795470fcc90111` | `e5c374782ecde76bff8bcf704bc07bfcc78e7ba2` |
| ST `substring` | `target/perf-traces/plan29/baseline/binaries/st/bench-fat/deps/substring` | `11ac2d6056d6137c0ae338e2150dd7dcaa33679e9a6facc9a09fae5a0619abf6` | `c0d3e9cd0949931c52b99eaf857d2242b7c28b4a` |

Build JSON, Cargo output, binary source paths, full lists, exact prewarm logs, per-run commands,
host snapshots, Criterion artifacts, and perf output are under the same ignored baseline directory.
The stock Criterion artifacts are in `criterion-data-n60/{mt,st}/criterion/`,
`criterion-data-n240/{mt,st}/criterion/`, and `criterion-data-recheck/st/criterion/`. The ST
dispatch value in the table uses the later `measurements-recheck/st/end_to_end__dispatch/` capture;
an earlier capture overlapped a high-CPU Python process on other CPUs and is retained but excluded
under `attempt-highcpu/`.

## Stock Criterion and fixed-work instruction results

Each stock Criterion run used 30 samples and a 3 s warm-up. The requested measurement time was
60 s for all rows except `reflection` and `gc`, which used 240 s in both lanes to complete the
sample set without a Criterion warning. The table reports the mean and its 95% confidence interval
from Criterion's `mean` estimate, not the console change comparison. Each instruction result is one
`perf stat -r 5 -e instructions:u` exact `--test` body per process; every one of the five bodies
printed `Success`. Instructions include process/harness setup, loader work, and teardown; they are
not counts for just the interpreter loop.

| Exact selector | MT mean (95% CI), ms | MT instructions:u mean (spread) | ST mean (95% CI), ms | ST instructions:u mean (spread) |
|---|---:|---:|---:|---:|
| `static_fields` | 82.212 (81.771–82.692) | 1,351,060,471 (±1.07%) | 77.753 (77.669–77.836) | 1,322,778,671 (±0.28%) |
| `dispatch` | 410.927 (409.972–411.806) | 15,215,556,498 (±0.01%) | 381.570 (381.070–382.220) | 14,996,980,351 (±0.00%) |
| `stack` | 502.982 (501.696–504.270) | 18,026,059,932 (±0.08%) | 491.089 (490.567–491.637) | 17,942,555,833 (±0.04%) |
| `reflection` | 289.332 (289.101–289.582) | 13,373,606,258 (±0.00%) | 255.106 (254.433–255.785) | 13,002,585,684 (±0.00%) |
| `string` | 373.400 (373.047–373.661) | 19,295,722,641 (±0.00%) | 360.254 (359.439–360.916) | 19,215,917,510 (±0.00%) |
| `substring_empty_small` | 115.530 (115.243–115.823) | 2,105,561,281 (±0.03%) | 112.117 (111.632–112.640) | 2,091,446,990 (±0.02%) |
| `substring_large` | 27.039 (26.942–27.137) | 1,026,392,161 (±0.15%) | 15.688 (15.095–16.271) | 1,023,257,644 (±0.07%) |
| `alloc_throughput` | 370.914 (370.237–371.609) | 14,289,957,667 (±0.01%) | 349.164 (348.187–350.118) | 14,141,455,263 (±0.00%) |
| `gc` | 272.756 (272.657–272.888) | 13,217,155,027 (±0.01%) | 253.163 (252.182–254.211) | 13,090,883,446 (±0.01%) |
| `gc_cross_arena` | 98.319 (98.142–98.501) | 11,358,924,677 (±0.01%) | 90.078 (88.872–92.360) | 11,295,610,605 (±0.02%) |

The existing `static_fields` fixture repeats 30,000 load/store/address operations in each fresh VM;
it is the stock regression floor, not an isolated first-use measurement. The extra cold workload
below gives a separate one-access measurement and an explicit setup control.

## Cold first-use load, store, and address workload

The measurement-only target is `static_fields_cold`; its implementation and fixtures are retained
in the repository so both revisions use identical workload code. `ColdLoad_0.cs`'s `Main` first
reads `ColdLoadCell.Value`; `ColdStore_0.cs` first writes `ColdStoreCell.Value`; and
`ColdAddress_0.cs` first takes a managed reference to `ColdAddressCell.Value`. Each declaring type
has an explicit static constructor that initializes only the separate `Initialized` sentinel. Thus
the selected field instruction is the caller's first access to that type. The address case then reads
the byref. All three fixture entries exit successfully.

For each Criterion iteration, `prepare_repeated` creates a new executor and new managed static
state while reusing the already prepared fixture/loader. `cold_setup_<operation>` measures that VM
and entrypoint setup without executing the fixture. `cold_first_use_<operation>` performs the same
setup before starting its timer, then times only `Main`, including the static constructor and the
first field instruction; executor teardown is outside the timed interval. Each iteration therefore
starts with fresh initialization state. Setup and field-access intervals are not added or subtracted.

The custom workload used 20 samples, 0.1 s warm-up, and a requested 0.3 s measurement. These shorter
settings keep repeated fresh-VM construction below the runtime's finite managed-thread-ID space
while still collecting independent Criterion samples. The `mean` estimates and 95% CIs are retained
under `criterion-data-cold-final/{mt,st}/criterion/`. Fixed-work counts use five exact `--test`
process repetitions per selector, each successful. As with the stock rows, their instructions
include process startup and benchmark harness/loader work, unlike the timer that excludes VM setup.

| Lane | Operation | Setup mean (95% CI), µs | First-use mean (95% CI), µs |
|---|---|---:|---:|
| MT | load | 22.950 (22.695–23.328) | 19.833 (19.398–20.371) |
| MT | store | 23.685 (23.523–23.852) | 21.959 (21.644–22.329) |
| MT | address | 23.908 (23.765–24.044) | 21.694 (20.755–22.958) |
| ST | load | 21.892 (21.763–22.022) | 8.007 (7.672–8.458) |
| ST | store | 22.750 (22.593–22.908) | 9.333 (9.100–9.582) |
| ST | address | 22.608 (22.437–22.769) | 8.487 (8.339–8.630) |

| Lane | Operation | Setup instructions:u mean (spread) | First-use instructions:u mean (spread) |
|---|---|---:|---:|
| MT | load | 403,363,657 (±0.02%) | 404,341,303 (±0.05%) |
| MT | store | 403,914,688 (±0.04%) | 404,425,981 (±0.02%) |
| MT | address | 403,808,123 (±0.03%) | 404,495,161 (±0.04%) |
| ST | load | 403,640,178 (±0.02%) | 404,505,602 (±0.04%) |
| ST | store | 403,585,575 (±0.07%) | 404,894,579 (±0.04%) |
| ST | address | 403,770,303 (±0.04%) | 404,448,498 (±0.03%) |

Cold target identities:

| Lane | Retained executable | SHA-256 | ELF build ID |
|---|---|---|---|
| MT | `target/perf-traces/plan29/baseline/cold-binaries/mt/bench-fat/deps/static_fields_cold` | `7dde1cd76e8810570c82ae938d57c70a6e9945e6f90f9ceb7e0d7644ddcb4a49` | `23bc1f820a5922bb39e81264cd9f5cc54724d4cb` |
| ST | `target/perf-traces/plan29/baseline/cold-binaries/st/bench-fat/deps/static_fields_cold` | `08de04aa9aeb0bdde5b9d586145dccb9e9cfe92790804d3be12f196016225a68` | `37730a1f47d709e984883758c21df60402899d76` |

The identical cold target source hash is `2e9e0d654c590ef2157842ed169c07757cf10fe6783dda95e79942e4a4884e99`; fixture hashes and full
commands are retained in the prewarm/build artifacts and the Git tree. Exact cold prewarm results
and the command/environment/host snapshot for every measurement are under
`cold-prewarm/{mt,st}/` and `cold-measurements-final/{mt,st}/`.

## Reproduction commands

The stock time command for each exact selector is (use `N=240` for `reflection` and `gc`, otherwise
`N=60`; the benchmark ID is the exact ID in the table):

```sh
taskset -c 8 target/perf-traces/plan29/baseline/binaries/mt/bench-fat/deps/end_to_end \
  --bench dispatch --exact --sample-size 30 --warm-up-time 3 --measurement-time 60 \
  --save-baseline plan29-before
```

Use the corresponding ST executable under `binaries/st/`; change the target to `static_fields` or
`substring` for those IDs. `CARGO_TARGET_DIR` is set to the lane's `criterion-data-n60/<lane>` or
`criterion-data-n240/<lane>` so histories cannot collide. The fixed-work command is:

```sh
taskset -c 8 perf stat -r 5 -e instructions:u -- \
  target/perf-traces/plan29/baseline/binaries/mt/bench-fat/deps/end_to_end \
  --bench dispatch --exact --test
```

The cold exact time selectors are run on `cold-binaries/<lane>/bench-fat/deps/static_fields_cold`
with `--sample-size 20 --warm-up-time 0.1 --measurement-time 0.3 --save-baseline
plan29-before-fixed`; fixed-work repetitions use the same `perf stat -r 5` command and exact selector
with `--test`. Each actual command and environment is archived per measurement.

The initial short captures that exposed insufficient collection duration, the ST dispatch timing
that overlapped a four-core Python workload, and the first incorrect cold iteration experiment
that exhausted managed thread IDs during warm-up are retained under `attempt-n45-partial/`,
`attempt-highcpu/`, and `attempt-cold-one-off/`; they are excluded from the tables. The ST dispatch
row was recaptured after the competing workload exited. Accepted runs are the complete exact
captures described above. These data are baseline measurements, not a post-change comparison or a
speedup claim. The matched post-change comparison and fresh-state recheck are in the
[Plan 29 performance completion record](29-performance-completion.md).

## Shared-leaf slice verification

After extracting the shared static-field leaf, the exact CLR differential
`integration_tests_impl::diff_harness::statics_cctor_field_operations_matches_dotnet` passed with
one matched test in ST and one in MT, using prebuilt fixtures. The no-activation selector
`static_fields_complete_without_activation` passed both tests (initialized and recursive) in ST and
both in MT. These checks cover nonzero exact matches and preserve the initialized/recursive fast
path; they do not establish the later async-operation slice.
