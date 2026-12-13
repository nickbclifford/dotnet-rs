# Plan 34: post-33 operation and scheduler evidence

## Source and decision

The maintainer accepted the affinity-dependent Plan 33 contention tradeoff and authorized proceeding; the measured regression remains unresolved, not repaired. See the [Plan 33 gate disposition](33-scheduling-exit.md#maintainer-disposition) for the comparison, correctness evidence and limits. The frozen implementation is `3641de81b8434789b691206a5ee66133564e2e39`, archive SHA-256 `3cf90e96d0075d4c6090374554e1fd5fe56ef7014ef5f313b5b61f3b3142202e`. The detached build source was checked against all 1,572 files in that archive by content; none differed. `Cargo.lock` SHA-256 is `2e617b744f270314ef9aa38f923b21c742509d312ef867d18bf93194284b218d`.

## Matched baseline capture

The uninstrumented executables were the same `bench-fat` binaries rebuilt for the [Plan 33 recheck](33-scheduling-exit.md#source-and-archive-freeze): no-default-features ST and default-feature MT. Rust/Cargo were 1.95.0, .NET SDK/runtime 10.0.114/10.0.14, and perf 7.3.8-1. The host was an AMD Ryzen 9 9900X, Linux 7.3.8, CPU 8 affinity, `RAYON_NUM_THREADS=4`, governor `powersave`, and `perf_event_paranoid=2`. The selected binary SHA-256 values, ELF binaries, build logs, archive and environment are in ignored `target/perf-traces/34/baseline/inputs/` and `bin/`. Embedded `support.dll` SHA-256 is `d12de4a6a4c5a5e949a4e8de6dd125cc859cde0c434f7b4c9f850ada90c11cc5`; its exact bytes were found in all six executables. Runtime CoreLib SHA-256 is `2c4be610943dd0bf7c161e2b91cf07313a9633e7b208262a2de8210c7f991527`.

The ST and MT binaries ran against the **same** actual prewarmed fixture output directory, including EF package dependencies, not separately presumed-equivalent DLLs. Exact fixture DLL/dependency hashes before capture and successful post-capture verification are in `inputs/fixtures-before.sha256` and `inputs/fixtures-verification.txt`; the tracked source and project identities are in `inputs/git-input-tree.txt`. The source paths embedded in the executables refer to `/tmp/plan33-recheck/r33`; reconstruct that path from the retained archive if rerunning after `/tmp` is cleared. Exact lists and prewarm logs record 63 successful supported lane/ID bodies: 27 ordinary ST and 29 ordinary MT `end_to_end` IDs, the two substring IDs in each lane, and synchronized-uncontended in each plus MT-only synchronized contention. `load_dominated` is cold-start only. `resource_warm_lookup` uses an already-primed reused VM; the other ordinary cases create a fresh VM per body.

The command was `taskset -c 8 <exe> --bench <ID> --exact --sample-size 10 --warm-up-time 2 --measurement-time <seconds> --noplot`, with a fresh `CRITERION_HOME` for each run. Each common ID has two ST and two MT runs in ST/MT, MT/ST order; MT-only IDs have two MT runs. The 126 selected captures printed the exact ID, used checked fixture exit codes, and have no Criterion duration warnings. The target was 12 s except 24 s for arithmetic, GC, allocation throughput, dispatch, memory, heap access, unsafe buffer, string, reflection and JSON DOM; 84 s for conditional weak tables, 149 s for generics, and 40 s for EF. Requested duration is not necessarily effective collection duration. Warning-bearing short attempts remain in `logs/` and are excluded. Ten-sample estimates are a baseline screen, not proof of a small difference; future candidates require longer, interleaved same-feature A/B repetitions.

A separate graphics workload saturated the host during an EF attempt. That interrupted attempt and subsequent potentially affected async attempts were excluded. The four selected EF runs were recaptured after the workload stopped, but before continuous monitoring began. The first 80 selected rows also predate the monitor; their recorded one-minute start loads range up to 4.88. The remaining 42 selected rows followed quiet-host checks, with five-second whole-host CPU sampling and interruption/retry above 35% busy. The first 84 rows are provisional for fine-grained comparisons: their Criterion confidence intervals do not account for host interference. Recheck them under monitored, interleaved conditions before attributing small changes to the VM. No Cargo build, VM test, or other benchmark ran in the selected timing windows; lightweight documentation/inspection commands did run. The rejected attempts, host snapshots and monitor values are retained rather than silently substituted. The largest same-lane repeat-mean shifts were MT span -3.48% and MT memory +3.33%; neither is a candidate comparison.

The full per-run mean/95% CI table is below; all estimates, raw samples, exact commands, times, Criterion homes and logs are retained in `timing-manifest.json`, `timing-summary.csv`, `criterion/`, and `logs/`. ST and MT are distinct feature baselines, not an interleaved before/after optimization comparison. Original histories are untouched; the separate new homes deliberately establish the post-33 baseline without overwriting them.

## Substring and wake interpretation

The earlier clean archive replay normalized each Criterion sample by its actual iteration count and compared both Flat and Linear sampling, early and late samples, and retained-loader bodies with a fresh VM per body. The MT large-substring time reduction persisted, with a latest paired median of 49.26% versus Plan 32. Both sides executed 80 asynchronous selections, 240 chunks, 12,000,000 copied UTF-16 units, 20 GC stops and 40 fixed-point cycles per body. In a separate 60-body instrumented diagnostic, STW time fell from 11.62 ms to 0.111 ms and GC pause time from 16.22 ms to 4.64 ms. These times and the canonical-service idle waits overlap; their reductions are not additive. The supported explanation is wakeable GC-stop/service rendezvous, not fewer copies or collections. The independent repeated-body, sampling and diagnostic methods, raw artifact availability and other limitations are recorded in [Plan 33 evidence](33-scheduling-exit.md#clean-detached-archive-replay-and-attribution).

The synchronized result is different: the latest paired single-core median is +5.67% versus Plan 32 while four physical cores show -12.13%. About 2,993 parked/reprobed actions, 3,024 endpoint fanouts and 6,975 monitor attempts per body were observed in a separate instrumented candidate lane, but fanout, source/endpoint locking, retired-owner servicing and single-core scheduling are not causally separated. The scoped lock timings include instrumentation overhead. Replacing the required zero-to-zero release RMW with a load, skipping subscriber notifications, or reviving polling were ruled out on ordering and progress grounds; none was tested. The historical quiet-window controls showed 24 periodic returns plus one deadline versus one deadline return, and 25 periodic returns versus one notified return for the respective 250 ms windows. These are scoped observations, not a claim of a general wake-latency improvement.

## Admission decisions

No production experiment was admitted. A known cost, a sample in a broad profile, or a source location alone is not evidence that a specific safe operation is redundant. The decisions below are skips, not demonstrations that these paths are free or that no future optimization exists.

| Conditional slice | Disposition and measurement limit |
|---|---|
| Immediate completion | Skipped. `start_native_inner` already takes the selected synchronous fallback before creating an async activation and checks the operand/result shape; the small-substring control exercises that path. There is no measured, reproducible redundant ready-result poll/reply in the enabled operation path to remove. This does not establish that every ready native operation is free of setup. |
| Activation allocation | Skipped. The [Plan 30 real-IL positive/negative control](30-invocation-completion.md#allocation-and-root-activity) observes one future/root set for its native positive control and no extra native future/root set for its ordinary managed call. It is not total allocator traffic, native nesting frequency, retained memory, or a proof that native allocations are unavoidable. No repeated auxiliary allocation with a demonstrated removable origin was measured in the frozen baseline. |
| Root storage | Skipped. `RootCell` can contain a managed value or a validated, re-resolvable pointer descriptor, and retained operands must remain discoverable across collection. No unnecessary cell allocation, clone, or scan was independently quantified on a relevant enabled call. The selected pressure metrics are not a total allocation profile and their absence is not zero traffic. |
| Access grants | Skipped. The operation control owns scoped access and a bounded per-turn grant budget (`VM_ACCESS_QUANTUM` is 32). No measured grant/transition count identifies compatible accesses whose grouping would reduce cost without changing safepoint responsiveness or access lifetime. The guest `async_await` control is not a host-future benchmark. |
| Dispatch | Skipped. Initialized type paths already return before retaining an invocation in `prepare_method_initialization`; unresolved initialization retains its actual target and destination. Plan 30 removed measured duplicate signature/descriptor work and validated the committed path, but those historical results do not measure a remaining redundant preparation in this frozen revision. No safe redundant descriptor movement or lookup is isolated here. |
| Parking | Skipped. Real contention and endpoint fanout are observed, but the source, endpoint and scheduling contributions are coupled and their safe removable portion is not measured. The release RMW, subscription/recheck, authoritative probes, detach handoff and absolute deadlines cannot be removed as an ablation. The maintainer's acceptance of the contention tradeoff is not a finding that its cause has been repaired. |

The historical [28a trace](28a-capture-manifest.md) and [28b remediation ledger](28b-remediation.md) provide cumulative context, not a matched candidate comparison. Plan 31 includes a same-work Plan 28 reference for selected controls, but its runtime and harness predate the final wait implementation; the post-33 measurements here are the control for any future candidate. Earlier exit reviews also documented repeatable, layout-sensitive `string` wall costs despite essentially unchanged instruction work: [Plan 30 MT](30-step20-final-performance.md#mt-string-workload) and [Plan 32 ST](32-scheduling-exit.md#repeatable-performance-finding-and-scheduling-counts). Those historical tradeoffs are not attributed to a new operation cost or erased by this baseline. No candidate was combined, no safety premise or runtime source changed, and there is no optimization speedup to retain or rebaseline against a changed implementation.

## Fixed-work counters

The separate counter lane ran `taskset -c 8 perf stat -r 5 -e instructions:u -- <exe> --bench <ID> --exact --test` for all 63 supported lane/ID combinations. Each command printed five successful exact bodies; its process-wide count includes process startup, the harness, loader, fixture work and teardown. `stat-manifest.json`, `stat-summary.csv`, per-command logs and sampled host activity are retained under the baseline directory. These are not per-operation counts; the current expanded end-to-end registry also changes process setup relative to older harnesses. Representative means are:

| Exact selector | ST instructions/process | MT instructions/process |
|---|---:|---:|
| `dispatch` | 15,714,643,780 | 16,720,640,575 |
| `span` | 13,593,819,595 | 14,513,255,924 |
| `reflection` | 13,776,244,350 | 14,962,508,907 |
| `gc` | 13,861,840,115 | 14,783,852,220 |
| `gc_cross_arena` | 12,085,744,401 | 12,949,927,441 |
| `async_await` | 11,227,597,350 | 12,037,923,590 |
| `substring_empty_small` | 2,093,932,270 | 2,103,064,711 |
| `substring_large` | 1,023,187,243 | 1,030,104,491 |
| `synchronized_contended_native_effect` | MT only | 913,297,958 |

## Baseline means and confidence intervals

Each cell is one independent Criterion mean and its 95% confidence interval, in milliseconds. The two repeats are not pooled and are not candidate/control deltas. `MT only` means the fixture is not supported by the ST feature lane.

| Target / exact ID | ST r1 | ST r2 | MT r1 | MT r2 |
|---|---:|---:|---:|---:|
| `end_to_end/json` | 172.251 [172.061, 172.492] | 172.206 [171.870, 172.570] | 175.002 [174.357, 175.781] | 174.325 [174.158, 174.511] |
| `end_to_end/arithmetic` | 222.198 [221.851, 222.593] | 222.871 [222.578, 223.215] | 228.442 [227.055, 229.252] | 226.168 [225.272, 227.182] |
| `end_to_end/gc` | 250.318 [249.040, 251.699] | 247.680 [246.514, 248.979] | 262.265 [261.876, 262.716] | 264.545 [263.856, 265.369] |
| `end_to_end/alloc_throughput` | 345.172 [343.559, 346.796] | 346.231 [345.126, 347.407] | 362.240 [361.525, 362.806] | 362.290 [361.289, 363.501] |
| `end_to_end/gc_cross_arena` | 86.582 [86.517, 86.649] | 87.806 [87.194, 88.608] | 94.912 [94.753, 95.089] | 96.107 [95.321, 96.988] |
| `end_to_end/gc_handle_ops` | 455.027 [454.260, 455.822] | 452.545 [451.411, 453.765] | 457.687 [455.355, 460.408] | 458.461 [456.693, 460.522] |
| `end_to_end/weak_reference_get` | 80.675 [80.436, 80.993] | 80.574 [80.388, 80.780] | 83.826 [83.455, 84.211] | 83.840 [83.456, 84.203] |
| `end_to_end/conditional_weak_table_ops` | 4485.972 [4453.631, 4529.032] | 4531.536 [4504.303, 4556.592] | 4839.462 [4806.044, 4875.486] | 4813.401 [4785.022, 4844.037] |
| `end_to_end/dispatch` | 360.375 [358.137, 364.470] | 361.725 [359.079, 365.371] | 381.949 [380.250, 383.761] | 384.286 [381.106, 387.607] |
| `end_to_end/generics` | 9422.112 [9360.929, 9513.533] | 9447.354 [9412.092, 9483.009] | 10231.980 [10189.747, 10293.057] | 10157.951 [10093.747, 10244.407] |
| `end_to_end/stack` | 463.875 [462.066, 465.924] | 466.021 [464.715, 467.199] | 463.676 [461.177, 466.301] | 468.755 [467.224, 470.444] |
| `end_to_end/span` | 153.609 [153.289, 154.029] | 153.212 [152.833, 153.652] | 166.727 [165.364, 167.534] | 160.922 [160.458, 161.583] |
| `end_to_end/span_equality` | 186.907 [186.671, 187.146] | 186.701 [186.505, 186.889] | 199.808 [199.535, 200.085] | 200.421 [199.999, 200.992] |
| `end_to_end/memory` | 319.444 [319.018, 319.854] | 318.656 [318.188, 319.111] | 332.141 [330.871, 333.632] | 343.206 [341.935, 344.171] |
| `end_to_end/heap_access` | 422.623 [421.225, 424.118] | 422.817 [421.834, 423.751] | 440.177 [439.496, 440.852] | 441.355 [439.476, 442.734] |
| `end_to_end/unsafe_buffer` | 260.556 [259.985, 261.096] | 260.624 [260.148, 261.173] | 275.209 [273.436, 276.326] | 267.904 [267.122, 268.992] |
| `end_to_end/string` | 328.129 [326.681, 329.573] | 328.591 [328.201, 329.006] | 345.270 [343.146, 347.726] | 342.280 [340.825, 343.853] |
| `end_to_end/reflection` | 254.020 [253.294, 254.763] | 253.266 [252.250, 254.168] | 280.078 [279.255, 280.798] | 281.233 [280.452, 281.911] |
| `end_to_end/json_dom` | 236.184 [235.306, 237.183] | 236.565 [235.585, 237.654] | 239.574 [238.665, 240.506] | 240.501 [239.646, 241.413] |
| `end_to_end/linq_pipeline` | 506.072 [505.496, 506.710] | 507.575 [506.900, 508.240] | 529.774 [529.215, 530.374] | 528.108 [527.622, 528.644] |
| `end_to_end/ef_inmemory` | 1726.593 [1722.335, 1730.527] | 1751.444 [1737.259, 1766.479] | 1852.200 [1850.860, 1853.797] | 1875.209 [1867.512, 1882.434] |
| `end_to_end/async_await` | 35.320 [35.148, 35.616] | 35.393 [35.335, 35.459] | 36.945 [36.882, 37.014] | 36.923 [36.894, 36.950] |
| `end_to_end/event_ready` | 12.629 [12.599, 12.667] | 12.535 [12.511, 12.560] | 12.800 [12.786, 12.815] | 12.775 [12.745, 12.820] |
| `end_to_end/canonical_objects` | 1.325 [1.311, 1.346] | 1.322 [1.319, 1.325] | 1.479 [1.477, 1.482] | 1.486 [1.483, 1.490] |
| `end_to_end/event_handoff` | MT only | MT only | 5.832 [5.827, 5.839] | 5.833 [5.811, 5.873] |
| `end_to_end/worker_join` | MT only | MT only | 9.025 [9.017, 9.033] | 9.041 [9.030, 9.054] |
| `end_to_end/exception_messages` | 34.298 [34.132, 34.459] | 34.498 [34.257, 34.754] | 35.606 [35.542, 35.668] | 35.787 [35.701, 35.881] |
| `end_to_end/resource_cold_load` | 5.964 [5.937, 5.990] | 5.911 [5.900, 5.922] | 6.444 [6.424, 6.465] | 6.494 [6.472, 6.516] |
| `end_to_end/resource_warm_lookup` | 28.396 [28.353, 28.436] | 28.649 [28.490, 28.838] | 29.627 [29.438, 29.890] | 29.770 [29.669, 29.884] |
| `substring/substring_empty_small` | 113.501 [113.131, 113.923] | 114.418 [113.817, 114.996] | 114.518 [114.223, 114.729] | 113.899 [113.553, 114.167] |
| `substring/substring_large` | 14.518 [14.212, 14.803] | 14.230 [13.875, 14.600] | 13.647 [13.608, 13.696] | 13.674 [13.625, 13.721] |
| `synchronized/synchronized_uncontended` | 63.599 [63.243, 64.041] | 63.076 [62.914, 63.243] | 65.256 [65.170, 65.365] | 65.343 [65.250, 65.439] |
| `synchronized/synchronized_contended_native_effect` | MT only | MT only | 16.060 [15.990, 16.133] | 16.050 [15.991, 16.105] |

## Separate profiles and validation

The symbol-bearing builds used the `profiling` profile and forced frame pointers in a separate Cargo target and Criterion homes; they are not the unprofiled `bench-fat` timing binaries. `scripts/profile_perf.sh bench` used CPU 8, Rayon 4, exact selectors, prewarmed fixtures, sample size 10, 2 s warmup, and a 24 s target for ST/MT `end_to_end/dispatch` (20 s for MT contention). The two dispatch traces used `cycles:u`, 99 Hz, and user frame-pointer callchains. Their quality reports show 4,126/4,044 samples, zero lost samples, 5.0%/7.7% period-weighted unresolved leaves and 0% foreign-process weight (ST/MT); both report quality OK. In flat reports, ST/MT dispatch `pop_safe` accounts for 17.73%/16.44%, `push` 14.16%/12.47%, and `MethodDescription` drop 7.49%/6.87% of the recorded cycle periods. These are whole-profile self shares including setup, warmup and teardown, not removable or additive time. The traces establish reach of stack and descriptor work but not a redundant operation.

The first MT synchronized-contention `cycles:u` trace recorded only five startup samples with 100% unresolved weight and is unusable. A separate retry at 499 Hz using `instructions:u` captured 10,059 samples with zero reported lost samples and quality OK, but 22.9% weighted unresolved leaves. It includes many short-lived worker threads and does not measure time blocked or explain the single-core slowdown; instruction-period shares are not comparable to the dispatch cycle-period shares. The failed and retry captures, logs, quality reports, flat reports, symbol-bearing executable hashes and raw data are retained under `target/perf-traces/34/profiles/`; no profiled timing is used in the baseline table. No profile establishes a safe isolated wake, root, grant or invocation optimization.

After the source freeze, `./check.sh --fast` passed: no-features 1,249/1,249 (66 skipped), MT 1,617/1,617 (6 skipped), and MT `validation-all` 1,633/1,633 (5 skipped); log `baseline/check-fast.log`. The frozen source's earlier Plan 33 recheck also passed its synchronized CLR workflow, Loom STW/worker/shared-table suites and six exact pinned Tree Borrows rooted-wait controls as documented in the [Plan 33 correctness evidence](33-scheduling-exit.md#correctness-and-feature-validation). These are validation of the unchanged source, not new measurements of a candidate. No invocation, GC, wait or test source changed in this closure.

The host-local artifact index `target/perf-traces/34/baseline/artifact-index.sha256` has SHA-256 `167d8ae3497da221450ee01c3987919b2601e514cf5805aa7c4a54d933da8e17`. It indexes the archive, executable and fixture manifests, selected raw timing/counter manifests and summaries, fast-check log, and profile quality reports. Raw artifacts are ignored local files, not portable committed evidence; the checked-in table and prior Plan 33 explanation remain available if those host files are removed.
