# Synchronized entry slice: matched performance and verification

2026-12-08 UTC. The immediate predecessor is `0fe340aaffa6ec5124e27760e0c8e228f5d61cca`; Plan 28b runtime is `44b2efcb73b7fea7e2a4a36214f0b5bde0306e3b`. Both were rebuilt from source with the candidate. Rust 1.95.0, .NET 10.0.114, stock `bench-fat`, ST and multithreading. CPU 8 affinity, four Rayon threads, isolated Criterion homes, exact prewarm, alternating predecessor–candidate–Plan 28 order, 30 samples, three-second warmup and fifteen-second measurement target. Fixed work was counted with `perf stat -r 5 -e instructions:u --bench <selector> --exact --test`; all five workload assertions passed per capture.

The synchronized-entry benchmark covers dispatch and stack controls, 10,000 uncontended instance/static synchronized calls, and a four-worker contended monitor/native-effect workload with 1,000 calls. Fixture source hashes match across the three trees: `UncontendedEntry_0.cs` `ebd39831d8d3670b8ace3cf29895024e09d24da0ef80f0e3caf8ce520ee96270`; `ContendedNativeEffect_0.cs` `21206dffbcb661abf5cf0395707a242630d2fc4dc88179e44024e5e2bed8523b`. ILSpy method signatures and IL for `Gate` and `Program` match across predecessor, candidate, and Plan 28b for both workloads. The CLI differential fixture is `synchronized_entry_single_42.cs` (SHA-256 `1c39127b79415a6bee0b63c5beec4f4a22c135aec59cf1ad7325a9749675bf50`). Build logs, fixture IL, hashes, raw samples, and counters are in `/tmp/synchronized-perf/`; the six synchronized benchmark binary hashes are recorded below.

| Lane | Workload | Predecessor mean [95% CI] ms | Candidate mean [95% CI] ms | Plan 28b mean [95% CI] ms | Fixed instructions (predecessor / candidate / Plan 28b) |
|---|---|---:|---:|---:|---:|
| ST | `dispatch` | 351.264 [350.903–351.651] | 351.736 [350.683–353.560] | 387.957 [387.451–388.667] | 14,818,749,264 / 14,856,138,872 / 15,031,872,993 |
| ST | `stack` | 459.985 [459.058–461.013] | 458.976 [458.058–460.075] | 522.945 [521.779–524.224] | 17,719,860,192 / 17,706,239,823 / 18,055,890,681 |
| ST | `synchronized_uncontended` | 68.334 [68.216–68.459] | 62.285 [62.235–62.336] | 69.888 [69.615–70.251] | 1,598,465,971 / 1,486,483,406 / 1,596,222,905 |
| MT | `dispatch` | 383.081 [381.330–384.902] | 384.907 [382.714–387.764] | 422.999 [420.722–425.336] | 15,035,141,213 / 15,073,774,121 / 15,249,584,922 |
| MT | `stack` | 469.138 [467.441–471.057] | 471.449 [469.463–473.644] | 519.017 [516.894–521.255] | 17,782,778,379 / 17,870,428,866 / 18,095,393,150 |
| MT | `synchronized_uncontended` | 73.488 [73.419–73.557] | 65.549 [65.488–65.620] | 74.533 [74.426–74.669] | 1,621,799,957 / 1,508,755,234 / 1,621,468,180 |
| MT | `synchronized_contended_native_effect` | 15.566 [15.534–15.598] | 14.942 [14.887–14.997] | 16.011 [15.977–16.057] | 927,147,160 / 909,654,254 / 929,336,479 |

No measured row regressed by more than 5% against either baseline. The candidate has effectively unchanged dispatch/stack performance and lower fixed work in the synchronized workloads.

Synchronized benchmark binary SHA-256:

| Source | ST | MT |
|---|---|---|
| Predecessor | `9d04136ab16d46c6fbb1320248507efe7ce036dcf260063be326a46d81d4dff2` | `b6ea136112ad3db2e4ea71c376dfa4c360ad6e228045caa7202f0530ff8babb9` |
| Candidate | `59a6256d1fb9d48fb41827aebe258cff3fc8f515d5e73ed8eba02318ad0cc348` | `036e48e97fd3f9fa1cf7f2fecb80f5b0a1b53a51cbd35d037b34ad54827d1b86` |
| Plan 28b | `32909b58644bdcce2e9bba8c8886075890450f082a4fbb5ef29e957a3f0bf493` | `9468104d98ca168b4c338a03877caea0932dcaa2afa20704aa826f8af2694134` |

## Focused correctness

`bash scripts/check_async_vm_workflows.sh synchronized` exited zero in 55 seconds. It covers original-offset synchronized method entry, static closed generic type identity, recursive ownership and cleanup, method-body exception handlers, tail/jmp/condition behavior, finalizer behavior, pending and acquired cancellation, wrong logical owner, contended MT acquisition, and GC while contended. The exact ownership-publication native test also passed under nightly-2026-05-27 Tree Borrows. Documented Loom lanes passed: VM `loom_stw` (8), VM `loom_workers` with MT (10), runtime-memory `loom_shared_tables` with MT (2), and `cargo check -p dotnet-vm --features multithreading --all-targets`. The gate and Loom invocations use the commands documented in `scripts/check_async_vm_workflows.sh` and `docs/CI.md`.
