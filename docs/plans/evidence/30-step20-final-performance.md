# Plan 30 final matched performance and exit-gate review

**Date:** 2026-12-07 local / 2026-12-08 UTC. **Base:** `ee4e7722e50a0c2c85dbbb060459f26e9d01ac84`.

The subsequent isolated [MakeGenericType safepoint fix](30-make-generic-type-followup.md) received focused revalidation with the maintainer’s approval. This report remains the exact-tree measurement of commit `922bae1e`; no new full timing matrix is claimed.

## Exact-tree validation

The interrupted step 20 run completed 18 matched rows on the clean base commit, but its repeat runs confirmed small-substring instruction and wall-time regressions in both lanes and an MT string wall-time regression. Those measurements are retained under `~/.cache/plan30-step20/`. They do not validate the corrective runtime below.

The corrective runtime borrows the target during intrinsic classification, shares the actual decoded target signature between registry key construction and operand/result validation, and avoids passing a successful wide `StepResult` through a by-value completion adapter. Generated intrinsic metadata identifies native entry, whose synchronous fallback already retains the target on a late yield; the outer dispatcher no longer clones that descriptor a second time. Both driver hosts now park a selected synchronous backend on instruction-local `Yield`. The new `direct_sync_invocation_resumes_selected_backend` regression exercises a real IL call to `System.Type.GetGenericArguments`, stops after selection at a safepoint, collects with the operand in traced state, and verifies one selection, one driver IP advance and one array result. The existing destination, operand and result-shape checks remain enabled.

Source identity: the SHA-256 of `git diff --binary` against the base above, prior to adding this evidence document and changing plan prose, was `c668b20c60ff178d4fd2d70080195271f6bfa77fac83369eaa4cce9d7f91f593` (retained as `fourth-candidate.patch`). The same patch hash was recorded before and after the full matrix and committed-invocation script, and before the timing run. No runtime or test source changed between the accepted builds and checks.

- `./check.sh --full` exited 0 (00:29:20–00:52:08 UTC). All four build-script probes, fixture build, support-slot coverage, ten feature configurations and three optional guards passed. The no-features and MT suites passed 1,223 and 1,571 tests respectively; MT validation-all passed 1,587; the final deadlock guard passed 452. The full log SHA-256 is `d15f614e8e208b97acb8d25f0796754fb4ab23b157a6f4b12f13adf146b497ed`.
- `bash scripts/check_committed_invocations.sh` exited 0 (00:52:15–01:05:27 UTC): seven exact selectors in both ST and MT, each natively and under pinned nightly-2026-05-27 Tree Borrows (28/28). The direct IL regression is registered in both Miri lanes and enforced by the selector manifest. Script log SHA-256: `ecdfdab9ff0af19ca892baefd98eca865dd201f7644ebaed9f84fdc2a7d26f0e`.
- The exact native destination single-use and real-IL allocation selectors passed natively and under pinned Miri in both ST and MT (8/8). The allocation positive control still observes one future and one root set and the ordinary managed caller-to-callee call does not increase either count. Direct synchronous completion uses the live stack window without creating an owned continuation; only a yielded selected backend parks an owned packet. This is not a global allocator-count claim.
- CI Loom selectors passed ST STW (8), MT workers (10), MT shared tables (2) and the MT all-target check. VM-ops doctests passed 13/13 in each lane; the separate compile-fail diagnostic script validated all 13 expected diagnostics and its positive control. The full matrix includes the CLR differential harness. Test selector manifest, doc drift, formatting and diff checks passed.

## Matched matrix

The original retained baseline binary identities match [30-direct-path-attribution.md](30-direct-path-attribution.md). Current ST/MT binaries were rebuilt using the same stock `bench-fat` profile. Host AMD Ryzen 9 9900X, Rust/Cargo 1.95.0, .NET SDK 10.0.114, fixture hash `6174412876418838435`. Both sides ran with CPU 8 affinity, RAYON_NUM_THREADS=4, disk-backed TMPDIR, custom Rust flags unset, separate per-lane/build Criterion histories, and no concurrent builds. Prewarm all exact selectors first, then alternate baseline/current ordering for each pair:

```sh
cargo bench --profile bench-fat -p dotnet-benchmarks --no-default-features [--features multithreading] --bench end_to_end --bench substring --no-run
taskset -c 8 "$bin" --bench "$selector" --exact --test
taskset -c 8 "$bin" --bench "$selector" --exact --sample-size 30 --warm-up-time 3 --measurement-time "$seconds" --noplot --save-baseline plan30-final-exact
taskset -c 8 perf stat -r 5 -e instructions:u -- "$bin" --bench "$selector" --exact --test
```

Measurement time was 240 seconds for reflection and GC, 60 for other workloads. The run completed 18 paired rows / 36 Criterion captures and 36 five-repeat counter commands (180 successful exact fixed-work bodies) from 01:10:30 to 02:35:42 UTC. Means and 95% mean CIs are in milliseconds; counts are process-wide means including setup. All counter commands returned zero; no sample warning was reported. Outlier detail and per-command host-load samples are retained in raw logs.

| Lane | Selector | Baseline mean [95% CI] ms | Final mean [95% CI] ms | Wall Δ | Fixed instructions baseline → final | Instr Δ |
|---|---|---:|---:|---:|---:|---:|
| ST | `dispatch` | 378.565 [378.249–378.883] | 352.708 [352.211–353.226] | -6.830% | 14,996,173,165 → 14,822,390,250 | -1.159% |
| ST | `stack` | 494.298 [493.641–495.033] | 463.883 [463.130–464.689] | -6.153% | 17,932,706,685 → 17,709,952,926 | -1.242% |
| ST | `reflection` | 255.070 [254.188–255.977] | 255.828 [255.090–256.545] | +0.297% | 13,000,215,175 → 12,950,700,681 | -0.381% |
| ST | `string` | 363.170 [361.795–364.268] | 324.734 [324.256–325.230] | -10.583% | 19,214,923,290 → 19,117,224,421 | -0.508% |
| ST | `alloc_throughput` | 349.968 [349.035–350.908] | 341.706 [340.717–342.668] | -2.361% | 14,143,531,503 → 14,085,319,703 | -0.412% |
| ST | `gc` | 253.698 [252.962–254.370] | 246.093 [245.713–246.467] | -2.997% | 13,092,158,984 → 13,036,227,514 | -0.427% |
| ST | `gc_cross_arena` | 88.745 [88.649–88.843] | 86.010 [85.876–86.145] | -3.082% | 11,292,873,466 → 11,267,016,433 | -0.229% |
| ST | `substring_empty_small` | 112.872 [112.189–113.599] | 114.251 [113.716–114.817] | +1.222% | 2,090,127,243 → 2,078,939,293 | -0.535% |
| ST | `substring_large` | 16.057 [15.426–16.684] | 15.742 [15.129–16.347] | -1.962% | 1,023,842,624 → 1,024,756,266 | +0.089% |
| MT | `dispatch` | 409.724 [408.676–410.768] | 386.545 [385.364–387.693] | -5.657% | 15,212,381,859 → 15,039,968,272 | -1.133% |
| MT | `stack` | 505.929 [504.519–507.345] | 470.631 [469.304–471.998] | -6.977% | 18,036,538,039 → 17,776,882,225 | -1.440% |
| MT | `reflection` | 289.883 [289.553–290.225] | 284.487 [283.606–285.420] | -1.862% | 13,374,146,175 → 13,332,609,959 | -0.311% |
| MT | `string` | 340.573 [340.199–340.949] | 363.090 [362.662–363.420] | +6.611% | 19,293,848,505 → 19,213,481,472 | -0.417% |
| MT | `alloc_throughput` | 367.956 [367.730–368.201] | 358.907 [358.320–359.667] | -2.459% | 14,290,662,358 → 14,225,834,977 | -0.454% |
| MT | `gc` | 272.893 [272.560–273.265] | 264.595 [264.307–264.937] | -3.041% | 13,215,463,083 → 13,156,229,131 | -0.448% |
| MT | `gc_cross_arena` | 98.221 [98.110–98.339] | 96.200 [95.925–96.578] | -2.058% | 11,357,367,932 → 11,335,220,567 | -0.195% |
| MT | `substring_empty_small` | 114.396 [114.283–114.509] | 115.372 [115.142–115.672] | +0.852% | 2,103,149,740 → 2,092,507,903 | -0.506% |
| MT | `substring_large` | 27.152 [27.039–27.262] | 26.921 [26.874–26.966] | -0.852% | 1,023,312,075 → 1,029,387,645 | +0.594% |

All other direct end-to-end workloads apart from ST reflection (+0.30%, overlapping mean CIs) improved in wall time except MT string. The small-substring instruction regression of +1.2–1.3% on the interrupted base tree is eliminated in both lanes; measured wall time is still +1.22% ST and +0.85% MT. Large substring is not an ordinary direct path; both wall means improved with +0.09% ST and +0.59% MT setup-inclusive instructions. The MT string wall mean is +6.61% despite −0.42% fixed-work instructions. These are measured results, not an assertion of wall-time neutrality.

### Artifact identities

| Lane | Variant | Target | SHA-256 | ELF build ID |
|---|---|---|---|---|
| ST | baseline | end_to_end | `8ee44058e687524803482ff224012c127e3f956e9c834d01b9bf0194c99048ea` | `1d3e18022b8dd4cf5849971b3a6ecbea443fad88` |
| ST | baseline | substring | `ae35ccdf1cb96a6c73a68a5f50d92df200d56f554458b5276366d3cff6e76ffe` | `4be5d25aa6b4ee1d743d9bea8b4b5e9a488f8b3e` |
| ST | current | end_to_end | `d6094738dc3198ed8556b88ecf290cd1371f19346b5d687675ae20123e609329` | `d65d07cb1c35dd45b2954db61d55e3e5e9db505c` |
| ST | current | substring | `58ae243782963f3124f7a777b66df4dd285da67a0ef6aa47297c1dd2b0459d96` | `ac1fd306744ff29e91f788fa152ea00e7a66aa86` |
| MT | baseline | end_to_end | `e2b7099ca5e227265293f6e80931a1e366bc948eb5f57641fcdafb410608d240` | `ace0b4651d59ab19f46696091a89d13b45cdd3ca` |
| MT | baseline | substring | `2fceaff6e05de5dc511a80b6b53be36b2cb6230ff3a265a518f0739d2f880949` | `c11875436ff7f47cce27ace76c6f9acb733da9ee` |
| MT | current | end_to_end | `b6795bdf74bbcb8c309dfdbf8606995b353b459ba04ffadda06c39bd8734bcda` | `31fc3c2193108d1d7c5079f5a84376a9c91f36ef` |
| MT | current | substring | `43bf2df805edf4161150885fe43fe42fa5a5143e3640d4ed9dc63e351b053cf8` | `97bc9eacb38ef087d8a98bb7a23e3f2b4f2aeb81` |

Host-local raw artifact directory: `.refactor-orchestrator/plan30-final-artifacts/` (outside `target/`, ignored by git). `final-provenance.txt`, `fourth-candidate.patch`, `build/{st,mt}/`, `measurements/`, `criterion/`, `matched-summary.csv`, `validation/` and `final-profiles/` retain the exact binaries, commands, estimates, raw counters, profiles, proof outputs and source provenance. The previous interrupted run and earlier retained baseline are referenced above. The historical Callgrind counts whose raw captures were deleted before this work remain historical, not reprocessed evidence.
## Attribution

### Small synchronous substring path

The interrupted base tree's MT fixed-work Callgrind count was 2,196,533,831 process-wide instructions versus 2,165,987,302 on the retained baseline. Those before-fix captures were re-collected in this work and are retained under `profiles/mt/substring_empty_small/`. The exact final-tree capture under `final-profiles/mt/substring_empty_small/` is 2,155,765,540 versus 2,167,330,851 in its paired baseline. Callgrind includes setup and is not identical to the native PMU event. Self instruction counts in the named functions demonstrate the changed work:

| MT function | Baseline Ir | Final Ir |
|---|---:|---:|
| `MethodDescription::signature` | 20,160,072 | 16,320,072 |
| `Resolution::method_signature` | 23,520,140 | 19,040,140 |
| `MethodDescription::index_for` | 18,080,124 | 14,560,124 |
| `start_native_inner` | 4,640,429 | 5,480,460 |
| `complete_immediate_dispatch` | not present | 4,160,000 |

The added completion/destination validation remains executable work; redundant signature reads and descriptor ownership transfers are removed. The result no longer has the original +1.2–1.3% fixed-work instruction cost. Five-repeat cycle/instruction captures after the full timing matrix gave ST 1,014,559,813 → 1,025,051,946 cycles (+1.03%) and 2,090,306,878 → 2,076,323,611 instructions (−0.67%); MT 1,025,028,023 → 1,029,164,806 cycles (+0.40%) and 2,104,781,806 → 2,092,420,526 instructions (−0.59%). The small remaining wall-time delta cannot be attributed to a specific instruction or placement by these measurements alone.

### MT string workload

The bulk Unicode whitespace loop is a code-placement-sensitive hotspot, distinct from ordinary invocation. The exact baseline and current `intrinsic_string_is_null_or_white_space` each executed **6,180,196,000 self instructions** under Callgrind. The entire fixed-work process ran 19,992,656,697 → 19,920,497,039 Callgrind instructions; native PMU counts likewise decreased. The normalized disassembly of the hot Unicode loop (function offsets 0x425–0x4cd, 49 decoded lines, relocation and branch-target addresses normalized) is identical; the function moved from 0x5107c0 to 0x4dd9a0. Both unmodified stock binaries succeeded in the fixed-work run. Warm cycle sampling (`perf record -e cycles:u -F 999 -- ... --bench string --exact --profile-time 12`) gave 46.09% → 51.87% of cycles at this function (5,573 → 6,522 samples in its annotation; no lost samples). The hot `xor` at offset 0x463 rises from 21.18% to 32.16% of that function's sampled cycles. These shares localize the wall-time difference to the unchanged bulk loop; shares are not themselves per-iteration timing.

Two retained intermediate builds further demonstrate sensitivity: the second candidate's loop at 0x4df2b0 had short interleaved warm means near 333–334 ms versus 342 ms baseline; the third candidate's loop at 0x4de9a0 had means near 361–363 ms versus 339–342 ms baseline. The loop's implementation was not changed by any of these invocation edits. The fourth/final candidate again measures 363.090 ms; it is not a wall-time improvement. This is evidence of layout-dependent cycle cost rather than increased loop instructions or added direct-call work, not proof of a particular frontend or cache-alignment microarchitectural cause. No arbitrary padding, profile alignment flag or unrelated string algorithm change was incorporated into the production build.

All raw `perf.data`, `callgrind.out`, selected disassemblies, normalized loops, annotated profiles and counters are retained in the artifact directory. The screening runs use ten samples and ten-second measurement targets only to compare intermediate layouts; the final matrix uses the required 30 samples and original time targets. The per-run host monitor collected 992 five-second samples, median CPU idle 92%, no swap-in/out, with transient I/O wait up to 26%; the raw samples and per-row load/outlier logs are retained. The final counter log hashes all verified.

### Reverse-order repeat and disposition

The ST small-substring repeat (baseline first, opposite the matrix order) gave mean 113.569 ms [112.364, 114.925] → 114.811 ms [113.886, 115.984], +1.09%, with overlapping intervals. Its fixed instruction mean again fell, 2,089,480,816 → 2,077,203,622. Host load increased during the later repeats, so those cycle counts are not accepted as a matched cycle comparison. The supplemental MT reverse-order repeat is rejected for timing: load rose from 9.30 to 53.82 while the baseline was running, the baseline mean CI widened to 130.670–1,793.744 ms, and Criterion warned that the current capture could not complete the sample set in its nominal 60-second target. Both raw runs and their counters are retained under `repeat-final/`; neither is used to replace the earlier clean paired MT estimates. The clean main matrix and separate fixed-work captures agree on a below-baseline MT instruction count. The residual roughly one-percent wall-time variation on the small path has no established architectural cause; it is not asserted to be strictly zero.

The architectural direct-path cost from the late-yield handoff has been removed without dropping the destination or result checks. The direct-path allocation and safety gates pass; the complete production matrix is retained rather than replacing the sensitive workload numbers with favorable intermediate layouts. The repeatable MT bulk-string wall penalty is an observed code-placement-sensitive cost in unchanged string code, with raw evidence above, not deferred architectural invocation work. A specific microarchitectural cause is not established. The layout-sensitive workload remains useful for future tracing but does not justify a compiler alignment policy or a change to the synchronous intrinsic facade here.
