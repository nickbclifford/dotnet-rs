# Reflection invocation slice: matched verification and performance

2026-12-10. The immediate predecessor is `251c8b93d3644523f046da57c46b1a61e4f6cd0e`; the Plan 28 baseline is `44b2efcb73b7fea7e2a4a36214f0b5bde0306e3b`. Candidate code/test/script patch SHA-256 (excluding this evidence file) is `c2d9217f5b8a360034b774d400fbb2e003622b567849ee94120d62cad53907ba`.

## Matched measurement method

Rust/Cargo 1.95.0, .NET SDK 10.0.114, stock `bench-fat`, ST (`--no-default-features`) and MT (`--features multithreading`). The host was an AMD Ryzen 9 9900X; measurements were pinned to CPU 8 with `RAYON_NUM_THREADS=4`, separate target/Criterion trees per source variant, and no concurrent benchmark runs. Every exact selector was prewarmed and asserted with `--bench <selector> --exact --test`; measurement captures used 30 samples, 3 s warmup and 15 s target, alternating predecessor–candidate–Plan 28 and Plan 28–candidate–predecessor order by workload. `perf stat -r 5 -e instructions:u` ran after timing, in the reverse order; all five fixed-work assertions per capture succeeded.

Three initial baseline timing captures were repeated with a 30 s target because Criterion warned that the original 15 s target could not complete 30 samples: ST `synchronized_uncontended` on all three variants and MT `stack` on all three variants. The candidate runtime was then rebuilt after removing the unused `CallTarget` API, which changed candidate binary hashes; all candidate timing and instruction rows below were retaken from those final binaries. Their ST `synchronized_uncontended` and MT `stack` captures also used a 30 s target. The predecessor and Plan 28 binaries were unchanged, so their already captured exact-selector rows and counters remain paired against the same workloads. No final measurement log reported an incomplete sample set.

The generated benchmark fixture source hashes match across the three trees. The fixtures are reflection `34113da55b12d399fbba8f7d848d201beaeae78b57cc9a4872cee06b4b9eaabe`, dispatch `f290790dae2192ca5b8de182f681cbc59bb645db6e3cebbf21c714723286b7ff`, stack `a0a23647b19b6420174785cdda64e7a70673b09538b78bf348a81b1c2c26c9f2`, GC `9e02a10d7e4a0461686d12ce131885423de37aa37c7e73c067f44d9fd206623c`, string `195430417ed6f10957fc91beee28dd93c8d5c8dcf5e6c91cecf283c40fda6a3a`, synchronized control `ebd39831d8d3670b8ace3cf29895024e09d24da0ef80f0e3caf8ce520ee96270`, and native-effect `21206dffbcb661abf5cf0395707a242630d2fc4dc88179e44024e5e2bed8523b`. Plan 28 predates the synchronized benchmark fixtures and `synchronized.rs`; its extracted benchmark tree received those unchanged fixture sources and the unchanged benchmark source from the predecessor/current tree solely to run the same workloads. `SingleFile.csproj`, the shared benchmark harness, and the `end_to_end` benchmark source match. ILSpy IL fingerprints, with only the module banner and method RVA lines removed, match predecessor/candidate/Plan 28 for all seven fixtures.

## Matched rows

Times are milliseconds, reported as mean [95% CI]. Instruction counts are the five-run process-wide `instructions:u` means in predecessor / final candidate / Plan 28 order. The final two columns show candidate wall-time change versus predecessor / Plan 28.

| Lane | Workload | Predecessor mean [95% CI] | Candidate mean [95% CI] | Plan 28 mean [95% CI] | Instructions P / C / 28 | Wall Δ P / 28 |
|---|---|---:|---:|---:|---:|---:|
| ST | reflection | 250.600 [250.090–251.160] | 250.090 [249.770–250.400] | 252.120 [251.220–253.290] | 12,964,122,002 / 12,963,974,388 / 12,961,627,725 | −0.20% / −0.80% |
| ST | dispatch | 357.630 [356.570–358.710] | 355.760 [355.260–356.260] | 352.490 [351.530–353.610] | 14,864,729,361 / 14,861,132,151 / 14,862,706,111 | −0.52% / +0.93% |
| ST | stack | 459.800 [458.480–461.450] | 465.650 [464.290–467.140] | 461.940 [460.920–463.010] | 17,781,914,699 / 17,710,321,478 / 17,697,910,602 | +1.27% / +0.80% |
| ST | GC | 250.990 [250.490–251.500] | 249.130 [248.740–249.530] | 246.690 [245.930–247.560] | 13,041,912,245 / 13,039,667,317 / 13,039,275,542 | −0.74% / +0.99% |
| ST | string control | 321.930 [320.490–323.290] | 322.210 [320.800–323.450] | 325.440 [323.820–327.360] | 19,144,182,578 / 19,144,223,993 / 19,142,624,398 | +0.09% / −0.99% |
| ST | synchronized uncontended control | 63.656 [63.555–63.740] | 63.814 [63.748–63.887] | 62.701 [62.645–62.762] | 1,486,171,766 / 1,485,324,193 / 1,485,933,673 | +0.25% / +1.77% |
| MT | reflection | 285.950 [285.080–286.870] | 282.990 [282.610–283.420] | 292.210 [290.840–293.940] | 13,348,889,656 / 13,348,854,758 / 13,349,157,725 | −1.03% / −3.16% |
| MT | dispatch | 391.730 [389.220–394.240] | 383.850 [382.460–385.250] | 389.890 [388.400–391.350] | 15,077,316,108 / 15,079,600,057 / 15,075,826,951 | −2.01% / −1.55% |
| MT | stack | 478.790 [476.000–481.650] | 474.840 [472.190–477.590] | 477.240 [474.930–479.660] | 17,865,314,786 / 17,864,544,492 / 17,877,501,730 | −0.83% / −0.50% |
| MT | GC | 272.610 [272.240–273.060] | 270.750 [269.160–272.750] | 272.080 [270.360–274.210] | 13,165,970,102 / 13,166,871,403 / 13,165,165,161 | −0.68% / −0.49% |
| MT | string control | 365.960 [365.040–367.000] | 363.120 [362.740–363.490] | 366.620 [364.970–369.380] | 19,240,950,277 / 19,238,320,146 / 19,239,363,295 | −0.78% / −0.95% |
| MT | synchronized uncontended control | 66.220 [66.141–66.317] | 65.951 [65.785–66.207] | 65.952 [65.852–66.058] | 1,506,398,597 / 1,506,550,773 / 1,506,324,477 | −0.41% / −0.00% |
| MT | synchronized contended native effect | 14.825 [14.797–14.856] | 15.313 [15.092–15.686] | 15.050 [14.987–15.113] | 909,447,848 / 909,644,429 / 909,780,781 | +3.29% / +1.75% |

No measured wall-time delta exceeds 3.29% against either baseline; fixed-work instructions remain within 0.40% of both baselines on every row. The synchronized uncontended rows are synchronous controls for the contended native-effect workload; dispatch, stack, GC, and string provide additional non-reflection controls.

## Correctness checks

The final `bash scripts/check_async_vm_workflows.sh reflection && bash scripts/check_committed_invocations.sh` gate passed in 1,040.8 seconds. It covers the ST/MT native selectors, exact Tree Borrows root-transfer/byref/failure probes, reflection/Activator/DynamicInvoke/cctor/canonical fixtures, and committed-invocation regressions. The retained synchronous invocation after initializer collection remains an exact native selector in the reflection lane; retained-root Miri coverage runs in the committed-invocation lane. After removing the unused resolved-target adapter, complete VM library suites passed 299 ST and 462 MT tests (four ignored per lane); the reflection intrinsic library passed all three tests in each feature mode. Formatting, shell syntax, and `git diff --check` passed.

### Supervisor deadline recheck (2026-12-10)

The previous supervisor check exited nonzero at 900,013 ms, matching ilo's 900-second whole-step deadline; its logs showed passing selectors until the serial Miri run was interrupted. The committed-invocation gate now runs at most four independent exact native/Miri selector pairs at once, with separate logs, bounded per-command timeouts, and explicit aggregation of worker failures. The selector set, ST/MT features, pinned nightly, Tree Borrows flags, singleton/zero-ignore assertions, and `--test-threads=1` are unchanged.

The complete unchanged step check command was rerun successfully in approximately 384 seconds (exit 0): 38 reflection checks and 32 committed-invocation checks, each reporting exactly one passed test, zero failed, zero ignored. This is comfortably below the supervisor's deadline. Full VM library suites were rerun independently (299 ST and 462 MT passed, four existing ignores per lane), along with both reflection intrinsic library suites (3 passed each). A shell-level mock additionally verified that the parallel gate rejects a zero-match selector and a nonzero Cargo exit. Formatting, shell syntax and whitespace checks passed again. Raw rerun logs are `/tmp/ilo-reflection-check.log`, `/tmp/ilo-committed-check.log`, `/tmp/ilo-vm-{st,mt}.log` and `/tmp/ilo-reflection-lib-{st,mt}.log`.

The candidate patch SHA-256 including this gate-only change (excluding this evidence file) is `98e31ecefd3affa6e2406cbcefe0c2addf6cc65789a2a5f82b2269fd91e48c76`. Excluding `scripts/check_committed_invocations.sh`, the patch still hashes to the original measured candidate digest above; no runtime or benchmark workload was changed during the deadline fix. All twelve archived benchmark executable hashes were independently checked against the table below and matched.

## Binary identities

SHA-256 for each `bench-fat` executable used above:

| Lane | Workload binary | Predecessor | Candidate | Plan 28 |
|---|---|---|---|---|
| ST | `end_to_end` | `00ec640cdc025914285cb3b021d3db6fba6c845304cae7688904b99d89e4e8ca` | `8fd3401612094140c2be004b06aa9b2d81db5b4fd11d6443dda6ffe8e1a21fb1` | `965fe37c906f033326f8804c585c9aa6ea8540b6fa9a414ac8d7d21d6ff81d5b` |
| MT | `end_to_end` | `cb26fd7ca9a464da0565d9744966e3a35b7d63b99ddbee0b1122d16d93053a78` | `c4755664c7fd4e5641fe6bd99417f7ca929d1aca358093f0164fbf319694b01a` | `526c683721b939bc585050474317669615a4bccad92f3851b255c5086ee45ad9` |
| ST | `synchronized` | `dad4540501ec5328cc403e3793670b9facb81c85e8da5795de6d6e40436c4efd` | `7cb1a7cf1e2732ba27c615e6c14ad6812f06dd654a9ec062520cd3f35dae55d8` | `7b69d6a110c0f2f4643befd436bce952c3aacbc009732717f3ad3616b25df833` |
| MT | `synchronized` | `4587389b377737b4af91d8fe0fc2150a271427b2b9118d48327f2674cb571548` | `014b1a1d3fb44d5b3c1efebb816733391d620f62591bfc15aeb5cc26868e44f2` | `6f935470daedf2f0f22a864451d4c191ec0b3bf8abedb1e2f34fe8ce5a928741` |

Raw builds, source archives, fixture DLLs, exact commands, Criterion output and all five-repeat counter logs are retained under `/tmp/plan31-reflection-performance/` for this run.
