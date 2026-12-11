# Construction slice: matched performance

2026-12-08 UTC. Predecessor `b20c0e16df341999b672bc44d4a99da3f9d7b0de`; Plan 28b runtime `44b2efcb73b7fea7e2a4a36214f0b5bde0306e3b`. Both rebuilt from source. The candidate build used patch SHA-256 `afa0773121e6c4a08ebe1f77a676af3c07bc86fcbbe26d4d92c50c5658ce57be`; subsequent test-only sampling and gate changes do not enter the benchmark binaries.

Rust 1.95.0, .NET 10.0.114, stock `bench-fat`, no-default-features and multithreading. CPU 8 affinity, four Rayon threads, separately prewarmed exact workloads and isolated Criterion homes. Alternated predecessor–candidate–Plan 28 with the reverse order. Thirty samples, three-second warmup and fifteen-second measurement target. Fixed work used `perf stat -r 5 -e instructions:u` and `--bench <selector> --exact --test`, with five successful workload assertions per capture.

Raw commands, binary SHA-256 manifests, source hashes, fixture verification and measurements are under `/tmp/construction-perf/`. The eight measured fixture sources match across the three trees. Generated whole-file hashes differ; method signature, IL, locals and EH fingerprints match across all six builds (`fixture-method-hashes.txt`).

| Lane | Workload | Predecessor mean [95% CI] ms | Candidate mean [95% CI] ms | Plan 28 mean [95% CI] ms | Fixed instructions (predecessor / candidate / Plan 28) |
|---|---|---:|---:|---:|---:|
| ST | `alloc_throughput` | 341.485 [340.675–342.305] | 341.336 [339.646–343.466] | 351.659 [350.442–353.370] | 14,086,958,276 / 14,082,875,457 / 14,158,033,359 |
| ST | `gc` | 245.290 [244.636–246.033] | 246.759 [246.231–247.354] | 254.082 [253.864–254.334] | 13,037,812,749 / 13,026,073,256 / 13,102,984,360 |
| ST | `dispatch` | 352.165 [351.093–353.382] | 352.037 [351.638–352.463] | 388.127 [387.462–388.824] | 14,823,360,277 / 14,819,920,843 / 15,031,982,947 |
| ST | `stack` | 463.909 [461.101–467.135] | 456.429 [454.704–458.777] | 514.303 [512.866–515.881] | 17,673,293,132 / 17,699,178,881 / 18,042,640,868 |
| ST | `string` | 324.198 [323.199–325.037] | 323.087 [320.904–325.694] | 360.543 [357.730–363.186] | 19,118,130,946 / 19,117,831,944 / 19,257,072,312 |
| ST | `substring_empty_small` | 112.619 [111.944–113.482] | 113.183 [112.987–113.374] | 112.113 [111.918–112.326] | 2,080,524,458 / 2,076,358,910 / 2,087,656,888 |
| ST | `substring_large` | 14.724 [14.286–15.199] | 14.878 [14.589–15.181] | 14.496 [14.146–14.881] | 1,023,563,839 / 1,019,173,819 / 1,023,327,191 |
| ST | `static_fields` | 77.366 [77.147–77.681] | 77.178 [77.123–77.236] | 79.071 [78.978–79.163] | 1,314,160,049 / 1,333,501,231 / 1,324,097,711 |
| MT | `alloc_throughput` | 358.383 [358.104–358.796] | 365.464 [363.611–367.915] | 376.142 [375.937–376.388] | 14,226,395,483 / 14,223,361,942 / 14,305,782,927 |
| MT | `gc` | 282.786 [278.745–287.142] | 266.665 [265.898–267.564] | 279.375 [279.037–279.780] | 13,159,441,091 / 13,152,534,273 / 13,230,513,470 |
| MT | `dispatch` | 405.669 [394.861–419.030] | 397.800 [391.612–406.224] | 429.397 [424.994–436.570] | 15,042,491,419 / 15,038,738,440 / 15,253,711,205 |
| MT | `stack` | 472.064 [469.732–474.568] | 472.266 [470.131–474.533] | 523.794 [521.869–525.909] | 17,805,295,031 / 17,827,953,514 / 18,163,334,847 |
| MT | `string` | 363.759 [362.694–364.849] | 368.689 [366.955–370.562] | 372.845 [367.983–379.801] | 19,216,370,547 / 19,215,854,643 / 19,336,150,753 |
| MT | `substring_empty_small` | 116.064 [115.604–116.587] | 116.234 [115.948–116.535] | 117.005 [116.641–117.449] | 2,093,491,076 / 2,092,442,066 / 2,101,953,733 |
| MT | `substring_large` | 26.865 [26.790–26.932] | 26.884 [26.802–26.958] | 27.011 [26.933–27.085] | 1,026,127,162 / 1,021,517,657 / 1,022,728,833 |
| MT | `static_fields` | 81.441 [81.150–81.750] | 81.880 [81.583–82.209] | 84.296 [83.892–84.715] | 1,328,372,910 / 1,328,377,651 / 1,348,901,285 |

No row regressed by more than 5% against either baseline. The largest candidate increase against its predecessor was MT allocation throughput wall time (+1.98%), with unchanged fixed work (-0.02%). The ST static-field control instructions rose 1.47% with a flat mean (-0.24%).

## Focused correctness

`bash scripts/check_async_vm_workflows.sh construction` exited zero: 13 ST and 19 MT exact VM selectors each passed natively and under pinned nightly-2026-05-27 Tree Borrows (64 singleton executions). Seven ST and eleven MT CLI filters each matched two passing tests with zero ignored. The separate native VM unit suites passed 299 ST and 457 MT tests, with four existing ignores per lane. Logs: `/tmp/construction-gate-short.log` and `/tmp/construction-vm-suites.log`.
