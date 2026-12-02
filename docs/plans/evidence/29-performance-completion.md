# Plan 29 performance and completion evidence

**Disposition:** Sections through the initial post-change comparison retain measurements from before the storage descriptor correction. The completed descriptor-corrected final-build cost gate, including matched ST/MT warm controls, separate cold setup/first-use measurements, binary identities, fixed-work repetitions and the timing-noise disposition, is recorded in the [final-build cost evidence](29-final-build-cost.md). No speedup is claimed.

## Compared binaries and method

The retained baseline was built at clean source commit `b6f29482679bf192df835df8b84b863f9699680b`; the post-change benchmark binaries were built from runtime commit `9a4292e24aa2f7ab3325014d1b3c356e33c7c191` before this documentation update. Both sets are the optimized `bench-fat` profile on the same AMD Ryzen 9 9900X (24 logical CPUs), Linux `7.3.6-arch1-2`, Rust/Cargo 1.95.0, .NET SDK 10.0.114 host. Timed processes were pinned with `taskset -c 8`, used `RAYON_NUM_THREADS=4`, a disk-backed `TMPDIR`, and unset `RUSTFLAGS` and `CARGO_ENCODED_RUSTFLAGS`. Fixture compilation and benchmark builds were outside timed intervals. The executable identities and raw capture commands/snapshots remain under ignored `target/perf-traces/plan29/{baseline,after}/`.

The exact stock selectors are `static_fields/static_fields`; `end_to_end/{dispatch,stack,reflection,string,alloc_throughput,gc,gc_cross_arena}`; and `substring/{substring_empty_small,substring_large}`. ST uses `--no-default-features`; MT uses the `multithreading` feature. Criterion used 30 samples and a 3-second warmup; `reflection` and `gc` used a requested 240-second measurement and the other cases 60 seconds. The table uses each Criterion `mean` estimate and its 95% CI, not Criterion's median console interval or change heuristic. Each fixed-work `instructions:u` value is `perf stat -r 5` for one exact `--test` body per process; all five bodies succeeded. Those counts include process, harness, loader, and teardown work and are not interpreter-loop counts.

- Baseline estimates and binary hashes are indexed in the [Plan 29 static-field baseline](29-static-field-baseline.md).
- Post-change ST estimates are in `after/criterion-data-n60/st` and `after/criterion-data-n240/st`; MT estimates are in `after/criterion-data-n/mt`. All 20 lane/selector `plan29-after` histories contain the 30-sample dataset.
- Post-change fixed-work outputs and five-success logs are in `after/measurements-n60`, `after/measurements-n240`, and `after/fixed-work`.
- Repeated matched baseline/current checks of `static_fields` and `dispatch` are in `target/perf-traces/plan29/recheck/{st,mt}`. A final noisy static-field recheck is retained separately in `final-recheck`; the broad, high-severe-outlier intervals there are not substituted for the complete stock dataset.

Post-change executable identities (SHA-256 / ELF build ID):

| Lane | `static_fields` | `end_to_end` | `substring` |
|---|---|---|---|
| MT | `fb91161ee50ef4a67ba9b450c6fca3558c1d64e39f05c86031743a5f6e381be1` / `2c4dd03c29efe2e990907fddf870a7c341ea6b63` | `01d2d6a29e1e778b2d04b501877cee9f59f9a8a037a80ee6bfa5d2a04e3dd783` / `80af702cef5b466c96b5816593a161989262cfea` | `45e9d407e2b2c42298225adc8994630208de0e68f47dbfeb90c8da767656da3d` / `5a5e265f31bd1b169270cdeb3be9e1d352d6874c` |
| ST | `a0fda28bdbac5362107096478133dd5134bdd6a990b5c1d2345f1a6bfba99785` / `7c670735e7b0c22dc796d46601ec45a1af58f664` | `a0e02d726ee00da7c0544d9b229ec5e452430d45367643ce9735f194231ee6f8` / `6a4407357a1a66c3812da7ba698c3892f22543df` | `873933d3876297468a5833b6e7726b7ee8eddf49080f92d4228a29faed0212aa` / `aa88ea6609c2efa028aea4a3e87c9c762d7886fd` |

The post-change cold-benchmark executables are `28686de70c73a1e4b3c3ced3f7ff7926c972ee435f9c285e3fed5fcfbe3bff6f` (MT, build ID `4d54966c1cc2ef3b8108c026c144af234a4e8de5`) and `47d11796da943804ce36178edfe78ba6688860f417c898524305c264f5da7a39` (ST, build ID `703bc72822ec45b219752d901b93272506836c02`).

## Stock ST/MT comparison

Times are milliseconds. Each cell includes the mean and 95% CI. The signed change is the post-change mean relative to the retained baseline mean.

| Lane | Exact selector | Baseline mean (95% CI) | Plan 29 mean (95% CI) | Change |
|---|---|---:|---:|---:|
| MT | `static_fields` | 82.212 (81.771–82.692) | 83.405 (83.064–83.778) | +1.45% |
| MT | `dispatch` | 410.927 (409.972–411.806) | 415.153 (412.649–418.038) | +1.03% |
| MT | `stack` | 502.982 (501.696–504.270) | 505.248 (503.321–507.159) | +0.45% |
| MT | `reflection` | 289.332 (289.101–289.582) | 289.308 (288.729–289.927) | −0.01% |
| MT | `string` | 373.400 (373.047–373.661) | 353.798 (352.194–355.454) | −5.25% |
| MT | `alloc_throughput` | 370.914 (370.237–371.609) | 367.874 (367.651–368.145) | −0.82% |
| MT | `gc` | 272.756 (272.657–272.888) | 272.686 (272.462–272.943) | −0.03% |
| MT | `gc_cross_arena` | 98.319 (98.142–98.501) | 98.532 (98.410–98.660) | +0.22% |
| MT | `substring_empty_small` | 115.530 (115.243–115.823) | 114.860 (114.767–114.990) | −0.58% |
| MT | `substring_large` | 27.039 (26.942–27.137) | 27.052 (26.969–27.136) | +0.05% |
| ST | `static_fields` | 77.753 (77.669–77.836) | 78.798 (78.742–78.853) | +1.34% |
| ST | `dispatch` | 381.570 (381.070–382.220) | 377.799 (377.431–378.194) | −0.99% |
| ST | `stack` | 491.089 (490.567–491.637) | 503.267 (502.426–504.192) | +2.48% |
| ST | `reflection` | 255.106 (254.433–255.785) | 254.717 (254.016–255.460) | −0.15% |
| ST | `string` | 360.254 (359.439–360.916) | 369.156 (362.631–379.127) | +2.47% |
| ST | `alloc_throughput` | 349.164 (348.187–350.118) | 347.655 (346.148–349.413) | −0.43% |
| ST | `gc` | 253.163 (252.182–254.211) | 277.205 (264.889–290.811) | +9.50% |
| ST | `gc_cross_arena` | 90.078 (88.872–92.360) | 90.209 (89.595–90.951) | +0.15% |
| ST | `substring_empty_small` | 112.117 (111.632–112.640) | 113.795 (112.832–114.838) | +1.50% |
| ST | `substring_large` | 15.688 (15.095–16.271) | 16.211 (15.615–16.806) | +3.34% |

The fixed-work instruction-count changes provide a cross-check on added work. The process-wide counts for the unaffected selectors stay within ±0.28%; the static-field row is +1.04% in ST and −0.53% in MT.

| Exact selector | ST `instructions:u` change | MT `instructions:u` change |
|---|---:|---:|
| `static_fields` | +1.04% | −0.53% |
| `dispatch` | +0.02% | −0.12% |
| `stack` | −0.28% | −0.05% |
| `reflection` | −0.01% | −0.12% |
| `string` | +0.00% | −0.08% |
| `alloc_throughput` | +0.04% | −0.08% |
| `gc` | +0.03% | −0.11% |
| `gc_cross_arena` | +0.02% | −0.15% |
| `substring_empty_small` | −0.09% | −0.11% |
| `substring_large` | +0.24% | −0.26% |

The repeated `static_fields` A/B captures show a small ST-side timing cost of about 1–2% in one paired recheck; that post-change sample had high-severe outliers. The two MT rechecks were about 0.1–0.3%. The complete hot-loop measurements differ by 1.34% ST and 1.45% MT. This is reported as a bounded cost, not an improvement claim. The initialized/current-owner path still completes synchronously without an activation, and the fixed-work counts show no broad extra work across the unaffected controls. The separate ST `stack` and `string` wall-time shifts do not reproduce as instruction-count increases and move in different directions by lane; they are not attributed to static field access.

The ST `gc` wall-time estimate is the exception to otherwise flat GC controls: its mean is +9.50% with a broad 264.889–290.811 ms CI, while its fixed-work instruction count is +0.03%. The retained `host-before`/`host-after` snapshots show a memory-pressure change during that capture: free memory fell from about 16 GiB to 0.7 GiB and a CPU-saturating Lean `checklemma` process was active by the end. MT `gc` changed −0.03%, and both `gc_cross_arena` lanes changed under +0.3%. Host interference makes that row inconclusive. Unchanged instruction counts do not rule out memory stalls or other runtime costs.

A shorter ST recheck interleaved the same retained binaries in baseline/after/after/baseline order, pinned to CPU 8, with identical `gc --exact --bench --sample-size 15 --warm-up-time 1 --measurement-time 8 --noplot` settings and separate Criterion histories. The baseline means (95% CIs) were 250.397 (250.051–250.726) and 250.919 (250.498–251.323) ms; candidate means were 254.387 (251.229–258.431) and 252.434 (251.242–254.084) ms. This does not reproduce a 9.5% slowdown, but it neither establishes zero cost nor pinpoints the cause of the original result. Logs and memory snapshots are under `target/perf-traces/plan29/review/st-gc/`.

## Fresh-state cold load/store/address

`static_fields_cold` uses identical hashed fixtures on both binaries. Each benchmark iteration constructs a new executor/static state. `cold_setup_{load,store,address}` measures that setup control; `cold_first_use_{load,store,address}` runs setup before starting the timer and then includes the first field access and its explicit type initializer. Setup and first-use times are not added or subtracted. The final recheck on 2026-12-02 interleaved exact baseline and current binaries for each operation and lane, using a separate Criterion history per binary, 20 samples, 0.1-second warmup and requested 0.3-second measurement. All 24 exact selector prewarms succeeded. Raw commands, environments, logs and host snapshots are under `target/perf-traces/plan29/completion/cold-paired/`.

Times are microseconds; each cell is mean (95% CI). “Plan 29” reports the fresh current-binary recheck; the baseline column is the retained fresh-state baseline from the [baseline ledger](29-static-field-baseline.md).

| Lane | Operation | Baseline setup | Plan 29 setup | Baseline first use | Plan 29 first use | First-use change |
|---|---|---:|---:|---:|---:|---:|
| ST | load | 21.892 (21.763–22.022) | 21.561 (21.491–21.630) | 8.007 (7.672–8.458) | 7.925 (7.723–8.141) | −1.0% |
| ST | store | 22.750 (22.593–22.908) | 21.981 (21.914–22.049) | 9.333 (9.100–9.582) | 9.549 (9.361–9.773) | +2.3% |
| ST | address | 22.608 (22.437–22.769) | 21.741 (21.691–21.797) | 8.487 (8.339–8.630) | 8.499 (8.421–8.576) | +0.1% |
| MT | load | 22.950 (22.695–23.328) | 22.196 (22.120–22.291) | 19.833 (19.398–20.371) | 20.102 (19.903–20.343) | +1.4% |
| MT | store | 23.685 (23.523–23.852) | 22.949 (22.882–23.013) | 21.959 (21.644–22.329) | 22.574 (22.252–22.940) | +2.8% |
| MT | address | 23.908 (23.765–24.044) | 22.799 (22.710–22.884) | 21.694 (20.755–22.958) | 21.571 (21.269–22.020) | −0.6% |

Every current first-use CI overlaps its retained baseline interval. A same-day baseline rerun is also retained; the MT load baseline body had a high-severe outlier and a much wider interval, so its noisy mean is not substituted for the accepted retained baseline. The current five-run fixed-work instruction means differ from the retained setup/first-use counts by at most 0.14% across all six operations in both feature lanes; every exact body printed `Success` in all five repetitions.

## Storage descriptor review recheck

The corrected ST and MT binaries were built from the review working tree with
`cargo bench --profile bench-fat -p dotnet-benchmarks --no-default-features
--features "$features" --bench static_fields --bench static_fields_cold --bench
end_to_end --no-run`. Retained baseline and corrected binaries ran on CPU 8 in
pairs. The exact stock selectors used 15 samples, 1 s warm-up and a requested
3 s measurement; fresh-state selectors used 20 samples, 0.1 s warm-up and 0.3 s
measurement. All exact `--test` prewarms passed. Logs, binary hashes, memory
snapshots and Criterion means/95% CIs are under
`target/perf-traces/plan29/review/rebuilt/`.

| Lane | Selector | Baseline mean (95% CI) | Corrected mean (95% CI) | Change |
|---|---|---:|---:|---:|
| ST | `static_fields` (ms) | 79.882 (78.332–82.072) | 80.176 (78.701–82.239) | +0.4% |
| MT | `static_fields` (ms) | 84.597 (84.105–85.036) | 85.131 (84.965–85.279) | +0.6% |
| ST | `gc` (ms) | 253.571 (251.768–255.720) | 254.959 (253.562–256.416) | +0.5% |
| MT | `gc` (ms) | 301.249 (289.938–312.806) | 276.491 (273.015–281.034) | −8.2% |
| ST | `cold_first_use_load` (µs) | 8.400 (8.106–8.714) | 8.283 (8.107–8.462) | −1.4% |
| ST | `cold_first_use_store` (µs) | 11.064 (10.441–11.687) | 10.554 (10.114–10.962) | −4.6% |
| ST | `cold_first_use_address` (µs) | 8.836 (8.682–8.985) | 9.789 (9.545–10.042) | +10.8% |
| MT | `cold_first_use_load` (µs) | 25.066 (22.178–29.209) | 22.481 (21.616–23.500) | −10.3% |
| MT | `cold_first_use_store` (µs) | 23.389 (22.447–24.763) | 23.379 (22.727–24.285) | <0.1% |
| MT | `cold_first_use_address` (µs) | 22.524 (21.920–23.360) | 22.461 (21.649–23.601) | −0.3% |

The ST address result did not hold up in a corrected/baseline/baseline/corrected
repeat: the corrected means were 8.675 and 9.024 µs and the baseline means were
8.993 and 10.387 µs. Raw data are in
`target/perf-traces/plan29/review/cold-address-repeat/`. The review rechecks are
short wall-time runs only; neither the large negative deltas nor the initial
ST address increase establish a reproducible performance change. The final
matched setup, warm-control and five-repeat fixed-work captures are recorded in
[final-build cost evidence](29-final-build-cost.md); the latter's final Criterion
window is explicitly excluded from wall-time inference because of host contention.

## Completion and architecture checks

The production runtime has one slow static-field entry: `start_static_field_effect` selects the generic `NativeEntry::Operation` after the initialized/current-owner acquire check. Its body awaits the existing initializer effect and performs the synchronous shared `static_field_leaf` through the current poll's typed, exclusive access. The fast wrapper and operation use the same leaf. The driver has no field-specific post-ready action.

`NativeCompletion` retains only normal, retry, dispatch, and return-to-parent cases for unmigrated workflows. `NativeCompletion::StaticField` and `InstructionCompletion` have no references in `crates/dotnet-vm/src`; the only production operation-body construction is the static-field slow path. No second poll adapter or alternate field continuation was introduced. `NativeRegion::new_family` projects the current exclusive backend borrow under the entered guard; it does not cache a second pointer or change the VM context layout.

The existing initialized/recursive no-activation controls cover all three operations and pass 2/2 in ST and MT. The CLR static-field differential and the initializer failure/circular-initialization differentials pass as recorded in [initializer differential evidence](29-initializer-differential.md). Static-store ownership, abandonment, panic/reset, collection, activation collection, and scoped typed access pass the exact Tree Borrows matrix recorded with the [bridge and alignment evidence](29-static-field-bridge.md). The CI manifest guard and compile-fail tests pass in both feature lanes.

The live safety claims remain scoped: cite `F6.NativePollAdapter` and `F6.NativeBackendFamily` for poll/access projection, preserve `F6.NativeRootTransfer` and `F6.NativePointerDescriptor`, and retain the documented ObjectRef-only static pointer-atomic transport limitation. Tree Borrows results do not establish strict provenance, nor do they expand support for unresolved static-storage raw-address behavior.

## Reproduction and interpretation

The stock commands and original binary/fixture provenance are in the [baseline ledger](29-static-field-baseline.md). For each exact selector, use its retained ST/MT executable under `after/binaries/<lane>/bench-fat/deps/` with the matching arguments in the table and `taskset -c 8`. The fresh-state commands and exact binary paths are retained per selector under `completion/cold-paired/{baseline,after}/{st,mt}/`; use the paired `criterion-*` histories and do not combine setup with first-use. The work captures no profiler trace and makes no warm-loop instruction claim.

The repeated static-field workloads show a small timing cost, and the cold samples do not resolve a clear first-use regression at the reported precision. These results do not establish a blanket “no material regression” finding. The candidate binaries in this earlier section predate the explicit storage descriptor, which preserves the in-struct footprint but adds an allocation on creation of aligned storage. The [final-build cost gate](29-final-build-cost.md) uses the descriptor-corrected executable identities, adds matched setup/warm/fixed-work evidence, and records why its last Criterion timing window is not causal evidence. Plan 29 may close only with the remaining limitations kept explicit; this cost gate does not claim zero overhead.
