# Plan 29 final-build cost gate

**Disposition:** The final descriptor-corrected build has a small setup-inclusive process instruction-count increase in the repeated static-field control (+1.18% ST, +1.13% MT). The `gc` selector's fixed-work instruction counts changed +0.01% ST and +0.02% MT; cold setup and first-use process instruction counts changed by at most 0.19%. The final Criterion capture is retained in full but is **not accepted for before/after wall-time inference**: unrelated CPU-bound work saturated the shared host during the run, producing implausible and contradictory shifts. The earlier descriptor-corrected paired review remains the most interpretable wall-time comparison: it found sub-1% warm static-field changes with overlapping 95% CIs, and no reproducible cold first-use regression. No speedup or zero-cost claim is made. The cost gate is closed with this explicit limitation; the evidence does not establish a blanket “no material regression” bound.

The [merge-candidate recheck](#merge-candidate-fixed-work-recheck) below
reports separate fixed-work measurements after the final source review. The
original disposition above applies to the descriptor-corrected build, not the
rebuilt candidate.

## Builds and identities

The baseline executables are the retained optimized `bench-fat` binaries from baseline source commit `b6f29482679bf192df835df8b84b863f9699680b`. The corrected executables use the aligned storage-descriptor representation from the review build at `64fd4de1b77d789628da44083e46afd0ccae9472`; their hashes match the descriptor-corrected recheck documented in the [performance completion report](29-performance-completion.md#storage-descriptor-review-recheck). Every measurement below uses the exact retained executable listed here.

| Lane | Benchmark executable | Baseline SHA-256 / ELF build ID | Corrected SHA-256 / ELF build ID |
|---|---|---|---|
| ST | `static_fields` | `50f02a7c79a84a1974a98e27194d660dbaa0a6d41ab9fb709e795470fcc90111` / `e5c374782ecde76bff8bcf704bc07bfcc78e7ba2` | `dbcb4fc6ce005f5bd2f8e49251c915c052d472d7fbcbfec3ac440989ae65b70e` / `2cd3914f70a905e390019c0995d915a0ed9b08d2` |
| MT | `static_fields` | `14de5430d752957093ed67919661955d4deca42f4f643206d104ab8e6b525a7b` / `427de65e0e961ab1ce634e5073da329df372dedf` | `8e10d75b0b7a0b06eb2ec554e0f397409d55a2ee344503d11ee2f94ee6ef2844` / `27334a4e71f3eb96ef6c01e5f2465b8ec4b2f804` |
| ST | `end_to_end` (`gc`) | `59ced8bf4d2f04fd06e9607422359d713c77eccd2be64c62abcc9755c2cc1d36` / `31f174be2ef4ca626d385b2d533d284736a9910b` | `ab009cdfa36c9a8c940523a7ff1e8fe02fc0f7def330d1171736d3fdea8039d3` / `be01b6b54481de8ac94be97f15e84fcc52d3db3e` |
| MT | `end_to_end` (`gc`) | `9df9860e7998c2a30538865d867ac4cedbe72939f69f8bc8f4d64b3ff1ce87fd` / `30af71d5a036770d0a340fabbebc50071b050d8f` | `daab72b10344b933945bbae79d512cbb80ba8466a14f17018a9db0bb45591fbf` / `f8d90b7a1c1403609e9b9806d63385b89162706d` |
| ST | `static_fields_cold` | `08de04aa9aeb0bdde5b9d586145dccb9e9cfe92790804d3be12f196016225a68` / `37730a1f47d709e984883758c21df60402899d76` | `aca5e41b9568bc801f4a3728718e51710bacdd93d7c069cf046dd9ce25a0ef66` / `491cf56a9b8e62435bed5408b74d2c13f02a7ef4` |
| MT | `static_fields_cold` | `7dde1cd76e8810570c82ae938d57c70a6e9945e6f90f9ceb7e0d7644ddcb4a49` / `23bc1f820a5922bb39e81264cd9f5cc54724d4cb` | `f8c62020c9700b468af8b25ca4bbf7b892b214575934e14bedaf001b41f4ff42` / `92db4afe758a31b39ee4d5c778d8b6e891115e8b` |

## Host and capture method

The final matched captures ran on 2026-12-02, approximately 16:54–16:57 local time, on an AMD Ryzen 9 9900X (12 cores / 24 logical CPUs), Linux `7.3.6-arch1-2`, Rust/Cargo 1.95.0, .NET SDK 10.0.114 and `perf` 7.3.7. The host allowed CPUs 0–23; benchmark processes were pinned to CPU 8. `RAYON_NUM_THREADS=4`, `TMPDIR=target/perf-traces/plan29/final-build-cost/tmp`, unset `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS`, and the optimized `bench-fat` profile were used. Fixture builds were completed before measurement; every exact selector was prewarmed with its matching binary and fixture tree. Criterion histories were isolated by side and lane. No benchmark build or fixture compilation overlapped these timed samples.

The host was not otherwise idle. Host snapshots taken immediately before/after fixed-work and warm measurements show multiple unrelated CPU-bound `nopt_cli`, `cadical` and `anneal` processes running across most logical CPUs; the benchmark's pinned CPU was not isolated from sibling or migrating work. CPU pressure `some avg10` ranged from about 0.8% to 1.8% across the saved snapshots, and `avg300` remained about 7%–9%; CPU frequency scaling was enabled. Available memory stayed above 22 GiB. The retained `host-before.txt`, `fixed-work-before/after.txt`, and `warm-before/after.txt` contain full machine, pressure, memory and process snapshots. This activity is material: the observed wall-time shifts below are inconsistent with one another and with the prior paired results. The mean/CI values are still recorded verbatim, but they are not treated as attributable binary changes.

Exact Criterion selectors were `static_fields/static_fields`, `end_to_end/gc`, and `static_fields_cold/{cold_setup,cold_first_use}_{load,store,address}`. Warm controls used 15 samples, a 1 s warmup and requested 3 s measurement; each cold selector used 20 samples, 0.1 s warmup and requested 0.3 s measurement. The cold setup control and first-use entry point have separate Criterion measurements; setup is neither added to nor subtracted from first use. Tables use Criterion's `mean` estimate and 95% CI from `estimates.json`, not the console slope interval. All 16 exact lane/selector wall-time comparisons completed for both baseline and corrected binaries.

Fixed-work instructions used `perf stat -r 5 -e instructions:u` on one exact `--test` body per process. The capture contains 32 side/lane/selector groups (eight selectors × two lanes × two binaries); every group had five successful `Success` results and five measured runs. Counts include process startup, benchmark harness, loader/setup and teardown; they are not interpreter-loop counts or isolated field-operation counts. They are process-local instruction totals, not timing results.

## Retained final-window Criterion means and 95% CIs

These values are the final-build capture under the host conditions above. They are retained for reproducibility and context, **not accepted as quantitative change estimates**. The MT cold setup/first-use rows and the ST warm static-field row show particularly clear host interference: e.g. MT `cold_setup_store` is 36.422 µs baseline versus 25.021 µs corrected, MT `cold_setup_address` reverses that direction (25.183 versus 37.370 µs), and MT `cold_first_use_address` shifts from 263.595 to 43.404 µs. Such unrelated, very large opposite-direction shifts coincide with the captured competing workload and broad/outlier-heavy samples; interval overlap alone cannot make them causal evidence.

Warm times are milliseconds:

| Lane | Exact selector | Baseline mean (95% CI) | Corrected mean (95% CI) |
|---|---|---:|---:|
| ST | `static_fields` | 105.789 (102.276–108.780) | 86.836 (82.585–92.128) |
| MT | `static_fields` | 116.074 (114.232–117.937) | 119.024 (112.164–125.808) |
| ST | `gc` | 293.432 (274.433–315.399) | 275.700 (261.074–296.661) |
| MT | `gc` | 390.778 (363.344–414.087) | 364.281 (344.552–382.223) |

Cold setup and first-use times are microseconds; the setup and first-use values remain distinct:

| Lane | Exact selector | Baseline mean (95% CI) | Corrected mean (95% CI) |
|---|---|---:|---:|
| ST | `cold_setup_load` | 35.165 (34.923–35.384) | 35.064 (34.887–35.234) |
| ST | `cold_setup_store` | 35.905 (35.665–36.193) | 35.610 (35.392–35.838) |
| ST | `cold_setup_address` | 35.551 (35.325–35.774) | 36.113 (35.698–36.723) |
| ST | `cold_first_use_load` | 16.497 (16.262–16.761) | 16.609 (16.373–16.898) |
| ST | `cold_first_use_store` | 18.332 (18.096–18.593) | 19.169 (18.960–19.403) |
| ST | `cold_first_use_address` | 19.359 (16.959–22.534) | 17.858 (17.462–18.267) |
| MT | `cold_setup_load` | 36.393 (36.115–36.661) | 36.652 (36.344–37.028) |
| MT | `cold_setup_store` | 36.422 (36.110–36.747) | 25.021 (24.842–25.187) |
| MT | `cold_setup_address` | 25.183 (24.915–25.580) | 37.370 (37.190–37.581) |
| MT | `cold_first_use_load` | 54.303 (51.296–57.549) | 56.279 (51.225–64.848) |
| MT | `cold_first_use_store` | 206.077 (126.533–290.664) | 217.032 (146.743–288.904) |
| MT | `cold_first_use_address` | 263.595 (185.743–346.900) | 43.404 (38.969–50.730) |

## Five-run fixed-work `instructions:u`

Each value is the `perf stat -r 5` mean and observed spread. The change is corrected relative to baseline for the same lane and exact selector.

| Exact selector | ST baseline | ST corrected | ST change | MT baseline | MT corrected | MT change |
|---|---:|---:|---:|---:|---:|---:|
| `static_fields` | 1,332,389,529 (±1.18%) | 1,348,065,771 (±0.89%) | +1.18% | 1,338,985,017 (±0.45%) | 1,354,128,943 (±0.40%) | +1.13% |
| `gc` | 13,091,261,997 (±0.01%) | 13,093,220,429 (±0.01%) | +0.01% | 13,217,531,204 (±0.01%) | 13,219,523,972 (±0.01%) | +0.02% |
| `cold_setup_load` | 403,697,813 (±0.04%) | 403,326,976 (±0.05%) | −0.09% | 403,620,251 (±0.04%) | 403,424,655 (±0.01%) | −0.05% |
| `cold_setup_store` | 403,613,236 (±0.04%) | 403,933,018 (±0.07%) | +0.08% | 403,723,491 (±0.04%) | 403,778,561 (±0.04%) | +0.01% |
| `cold_setup_address` | 403,434,002 (±0.05%) | 403,498,950 (±0.02%) | +0.02% | 403,318,954 (±0.05%) | 403,857,351 (±0.05%) | +0.13% |
| `cold_first_use_load` | 404,125,416 (±0.03%) | 404,421,552 (±0.02%) | +0.07% | 404,520,989 (±0.03%) | 404,824,348 (±0.04%) | +0.07% |
| `cold_first_use_store` | 404,144,347 (±0.04%) | 404,932,299 (±0.06%) | +0.19% | 404,695,240 (±0.07%) | 404,552,232 (±0.04%) | −0.04% |
| `cold_first_use_address` | 404,361,640 (±0.04%) | 404,790,781 (±0.04%) | +0.11% | 404,461,834 (±0.04%) | 404,477,411 (±0.03%) | +0.00% |

The two warm static-field process means are about 1.1% higher; the ST delta is within its observed five-run spread, while the MT delta is larger than either individual spread. These are whole-process counts rather than repeated field-loop counts, so they indicate a small process-level cost but do not quantify an isolated instruction cost. The GC controls are effectively flat; every cold setup and first-use process count changes by at most 0.2%. No broad instruction-count increase appears outside the repeated static-field test.

## Performance disposition and limits

The noisy final-window Criterion run is not used to claim a speedup or regression. The earlier descriptor-corrected matched review (same corrected executable hashes) remains the usable wall-time evidence: `static_fields` was +0.4% ST and +0.6% MT with overlapping mean CIs; ST `gc` was +0.5% with overlapping CIs. MT `gc` had an unusually high and broad baseline interval and is inconclusive. In the corrected cold recheck, all first-use CIs overlapped the retained baseline except the initial ST address sample; its corrected/baseline/baseline/corrected repeat reversed direction and did not reproduce that increase. The exact means, CIs, repeat and outlier notes are retained in the [storage descriptor review recheck](29-performance-completion.md#storage-descriptor-review-recheck).

Together with the stable GC/cold fixed-work counts, these results support a **small, bounded static-field process cost**, not an improvement. The measured repeated-work instruction increase is consistent with a small cost but is not an isolated field-loop count. The final high-load Criterion capture cannot sharpen a wall-clock bound, and the aligned-storage allocation may have memory/latency effects that instruction counts do not measure. Thus the gate closes with a qualified disposition: no reproducible material regression was established by the descriptor-corrected A/B evidence, but zero cost and a blanket no-material-regression guarantee are not established.

Raw commands, per-selector prewarms, Criterion `estimates.json`, stdout, five-success logs, `perf stat` output, exact executable hashes and host snapshots are retained locally under ignored `target/perf-traces/plan29/final-build-cost/`. The executable paths and per-selector commands are recorded beside each measurement; the matching original baseline ledger is [here](29-static-field-baseline.md).

## Merge-candidate fixed-work recheck

The final review consolidated reflection field I/O into the shared leaf, preserved
wrapping observation of a rooted static byref for unmanaged pointer stores, and
put static byref atomic read-modify-write operations under the same storage
write guard as other static writes. Managed-address creation and static pointer
restoration take the snapshot with writable allocation provenance, under the
storage write guard but without borrowing the payload bytes.

The rebuilt ST/MT candidate used the same `bench-fat` profile, exact selectors,
retained baseline binaries, CPU 8, and five-run `perf stat -e instructions:u`
method described above on 2026-12-02. Every side/lane/selector combination
recorded five successful runs (32 groups). The counts include startup, setup,
and teardown even for the first-use selectors. No new elapsed-time inference is
made: the host still had unrelated CPU-bound work. Earlier interpretable paired
timings describe the earlier descriptor-corrected binaries only.

| Exact selector | ST baseline | ST candidate | ST change | MT baseline | MT candidate | MT change |
|---|---:|---:|---:|---:|---:|---:|
| `static_fields` | 1,331,681,651 (±1.17%) | 1,342,354,804 (±1.04%) | +0.80% | 1,333,821,769 (±0.11%) | 1,345,063,161 (±0.14%) | +0.84% |
| `gc` | 13,093,763,119 (±0.01%) | 13,094,116,939 (±0.01%) | +0.00% | 13,220,794,562 (±0.01%) | 13,223,880,048 (±0.01%) | +0.02% |
| `cold_setup_load` | 403,256,776 (±0.05%) | 403,582,472 (±0.05%) | +0.08% | 403,156,882 (±0.04%) | 403,407,444 (±0.04%) | +0.06% |
| `cold_setup_store` | 403,397,326 (±0.05%) | 403,255,959 (±0.03%) | -0.04% | 403,416,278 (±0.03%) | 403,497,122 (±0.04%) | +0.02% |
| `cold_setup_address` | 403,029,427 (±0.03%) | 403,419,035 (±0.04%) | +0.10% | 403,145,780 (±0.03%) | 403,347,887 (±0.02%) | +0.05% |
| `cold_first_use_load` | 404,052,419 (±0.02%) | 404,262,029 (±0.03%) | +0.05% | 404,058,608 (±0.01%) | 404,386,191 (±0.02%) | +0.08% |
| `cold_first_use_store` | 403,917,382 (±0.03%) | 404,304,117 (±0.05%) | +0.10% | 404,262,861 (±0.02%) | 404,415,498 (±0.02%) | +0.04% |
| `cold_first_use_address` | 404,022,743 (±0.02%) | 404,255,929 (±0.03%) | +0.06% | 404,030,265 (±0.03%) | 404,327,590 (±0.03%) | +0.07% |

The repeated-field whole-process means changed +0.80% ST and +0.84% MT; the
GC and cold counts differed by at most 0.10% across the two lanes. These
recorded process means and their spread are scoped fixed-work evidence, not
isolated instruction costs or a wall-time bound.

| Lane | Candidate executable | SHA-256 / ELF build ID |
|---|---|---|
| ST | `static_fields` | `121413a11415933acae11cb7d24158aafce77944620c251d5c66d0e9eb788486` / `fc01aabfb9eb878826de3c08876add9304d4480d` |
| ST | `end_to_end` | `dc517a16a138fd840a041cbe2bc5323bcd821a78c4a0bcd428723c9db69fd39e` / `f255f8c723962261ed7fd0c1b907bef0fce8eac4` |
| ST | `static_fields_cold` | `5e80b8b0a342dd47f77c11ba58e63990c5fa55254a739b005c5b9e153c38230e` / `c5ff1c22b2b8c70f8c9f6fb530f313baff7b9635` |
| MT | `static_fields` | `0935756ee0335c0ea6bfd90e041991ef5c54b429de4c6dd80980acb8cb468e30` / `5fb0d7d735a2e9d469486c5b29a4783f85332eeb` |
| MT | `end_to_end` | `123b9d38f9cb6a37d5db1961963bfc7623943582b2fae060991536f20d3bc076` / `e7e0f750637740b32e4ff28a8566171daf84ef69` |
| MT | `static_fields_cold` | `13a5b6d9be868ffd1c7b2c7fba16ccbe436f5b0c721957cddbe3e1ef39f3961a` / `629958e76f64d4235b8a47f388bbc406c2ed3071` |

Commands, source diff, retained candidate executables, hashes, and host snapshots
are under ignored `target/perf-traces/plan29/writable-base-recheck/`.
