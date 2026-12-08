# Plan 30 corrected-runtime revalidation

**Revalidation date:** 2026-12-05 UTC

**Outcome:** The candidate passed the checks and measurements recorded below. The queued-redirect and destination-driven completion code was finished afterward and is covered by [step 11 evidence](30-enqueued-redirect-completion.md). The final runtime has since passed the shared-matrix and matched-performance revalidation recorded in [30-final-revalidation.md](30-final-revalidation.md), which is authoritative for final status and measurements.

This evidence supplements the Plan 30 implementation and baseline records in [30-invocation-completion.md](30-invocation-completion.md) and [30-invocation-baseline.md](30-invocation-baseline.md). The baseline timing data is the accepted pre-implementation baseline; this revalidation rebuilt and measured the corrected candidate ST/MT binaries against that retained baseline set, before the final redirect/completion change.

## Shared feature matrix

Ran the supervisor's exact check:

```sh
./check.sh --full
```

The first run found `clippy::collapsible_if` in `crates/dotnet-vm/src/stack/native_effects.rs` while the full matrix was starting. The nested restoration check was collapsed into a let-chain with identical predicate and error behavior. After that correction, the exact command passed in 890.5 seconds, including build-script regression probes, support-slot coverage, fixture build, every shared feature combination, and optional diagnostics guards. The complete output and start/finish metadata are retained at `/tmp/plan30-final-evidence/revalidation/verification/full-check.log` and `full-check.result`.

| Feature combination / guard | Result |
|---|---:|
| no features | 1,206 passed, 66 skipped |
| multithreading | 1,554 passed, 6 skipped |
| simd | 1,206 passed, 66 skipped |
| multithreading, simd | 1,554 passed, 6 skipped |
| generic-constraint-validation | 1,213 passed, 65 skipped |
| memory-validation | 1,211 passed, 66 skipped |
| metadata-validation | 1,206 passed, 66 skipped |
| multithreading, memory-validation | 1,562 passed, 6 skipped |
| multithreading, validation-all | 1,570 passed, 5 skipped |
| fuzzing | 912 passed, 185 skipped |
| bench-instrumentation | 1,560 passed, 6 skipped |
| heap-diagnostics | 1,553 passed, 6 skipped |
| deadlock-diagnostics | 435 passed, 4 skipped |

Clippy passed for every shared combination. All four build-script regression probes, support-slot verification, fixture build, and the final `All checks passed!` marker are in the full log. The final deadlock-diagnostics test binary contained 435 tests.

## Pinned Tree Borrows: interruption, destinations, and allocation controls

Used `nightly-2026-05-27`, Tree Borrows, disabled isolation, ignored leaks, and one Rayon/test thread. Exact command form in both configurations:

```sh
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' \
RAYON_NUM_THREADS=1 cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib \
  --no-default-features <selector> -- --exact --test-threads=1

# MT form substitutes:
MIRIFLAGS='-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' \
RAYON_NUM_THREADS=1 cargo +nightly-2026-05-27 miri test -p dotnet-vm --lib \
  --no-default-features --features multithreading <selector> -- --exact --test-threads=1
```

All nine selectors passed 1/1 in ST and MT (18/18 executions):

- `ordinary_managed_invocations_do_not_allocate_native_state`
- `committed_redirect_initializer_resumes_without_replay`
- `committed_sync_child_gc_resumes_without_replay`
- `native_capture_destination_does_not_match_a_stale_same_depth_frame`
- `native_capture_child_handler_returns_normally`
- `native_boundary_filter_search_precedes_cleanup`
- `native_activations_follow_nested_filter_segments`
- `native_child_tail_decline_returns_to_live_operation`
- `native_child_jmp_returns_to_native`

The committed sync-child test exercises a full GC after the synchronous child has delivered a rooted reply to its still-active native caller and verifies that resuming the caller does not replay the child; the initializer selector covers redirected target delivery after initialization. The destination/EH selectors cover same-depth stale callers, capture and child handlers, filter/cleanup ordering, parked segment siblings, and both replacement paths. Per-selector ST/MT Miri logs and the exact flags are retained under `/tmp/plan30-final-evidence/revalidation/verification/miri/`.

The ordinary-call selector is also an explicit allocation positive/negative control. Test-only counters first observe one future and one `DynamicRootSet` for a real native call (`(1, 1)`), then observe no counter increase while a real IL managed caller executes `Call` to a managed callee and returns `7`. The native and managed assertions passed directly in ST and MT (`verification/allocation-controls/{st,mt}.log`) and under the pinned Tree Borrows runs. The counters are test-only; this claim is limited to the exercised ordinary managed dispatch path and does not assert that existing frame/home allocation or all Rust allocation is absent.

## Loom

Ran the Loom CI configurations with `DOTNET_SKIP_BUILD=1` and `RUSTFLAGS='--cfg loom'`:

```sh
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo nextest run -p dotnet-vm --test loom_stw --no-default-features
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo nextest run -p dotnet-vm --test loom_workers --features multithreading
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo check -p dotnet-vm --features multithreading --all-targets
DOTNET_SKIP_BUILD=1 RUSTFLAGS='--cfg loom' cargo nextest run -p dotnet-runtime-memory --test loom_shared_tables --features multithreading
```

Results: STW 8/8, MT workers 10/10, multithreaded all-target check passed, shared tables 2/2. The shared-table integration test is owned by `dotnet-runtime-memory`. Raw output is under `/tmp/plan30-final-evidence/revalidation/verification/loom/`.

## CLR differential comparisons

The current source passed all 28 lane-specific selected CLR comparisons: 14 ST and 14 MT, each 1/1. Each invocation used the exact test form below with `DOTNET_USE_PREBUILT_FIXTURES=1`:

```sh
cargo test -p dotnet-cli --test integration_tests --no-default-features \
  integration_tests_impl::diff_harness::<selector> -- --exact
cargo test -p dotnet-cli --test integration_tests --no-default-features \
  --features multithreading integration_tests_impl::diff_harness::<selector> -- --exact
```

Coverage includes `.cctor` fields/filters/waits, multicast delegate return/byref/filter/GC, reflection collection and byrefs, dynamic `calli`, constrained tail dispatch, and exception-filter replacement. The MT lane includes `.cctor` wait success/failure and foreign-owner byref cases; ST uses its applicable `.cctor` field/`RunClassConstructor` and reference-byref alternatives. Lane-specific logs are in `verification/clr-differential/{st,mt}/`; each recorded log corresponds to one passing selected test, and no zero-test selector is counted.

## VM-ops doctests and diagnostics

Commands:

```sh
cargo test --doc -p dotnet-vm-ops --no-default-features
cargo test --doc -p dotnet-vm-ops --no-default-features --features multithreading
python3 scripts/check_vm_effects_compile_fail.py
```

Both doctest lanes passed all 13 compile-fail examples. The diagnostics checker validated all 13 expected compile-fail examples and compiled its positive facade-types control in both feature configurations. Raw output is in `verification/vm-ops/`.

## Matched ST/MT benchmark and fixed-work refresh

### Sources, executables, and capture procedure

The pre-change baseline binaries and accepted baseline measurements are retained under `/tmp/plan30-final-evidence/completion/baseline/`. Their source/provenance and original matched procedure are described in [30-invocation-baseline.md](30-invocation-baseline.md) and the matched comparison in [30-invocation-completion.md](30-invocation-completion.md). This refresh rebuilt the corrected current tree after the Clippy fix; baseline binaries and benchmark data were not instrumented.

The corrected-current binaries were rebuilt in separate targets with the fresh `bench-fat` profile:

```sh
CARGO_TARGET_DIR=target/perf-traces/plan30/revalidation/perf/build/current/st \
  cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --bench end_to_end --bench substring --no-run
CARGO_TARGET_DIR=target/perf-traces/plan30/revalidation/perf/build/current/mt \
  cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --features multithreading \
  --bench end_to_end --bench substring --no-run
```

Host/toolchain were Rust/Cargo 1.95.0, .NET SDK 10.0.114, Ryzen 9 9900X (24 logical CPUs), and `perf` 7.3.7. The fixture hash was `6174412876418838435`, matching the retained baseline fixtures. `RAYON_NUM_THREADS=4`, custom Rust flags unset, disk-backed `TMPDIR` on `/home`, all builds completed before timing, all selectors were prewarmed with `taskset -c 8 <binary> --bench <selector> --exact --test`, and .NET build servers were shut down before the capture. Current binaries remained in their `bench-fat/deps` locations so the benchmark harness resolved its profile directory correctly.

For each exact selector, the corrected-current command was:

```sh
taskset -c 8 <binary> --bench <selector> --exact \
  --sample-size 30 --warm-up-time 3 --measurement-time <60-or-240> \
  --noplot --save-baseline plan30-revalidation-current
taskset -c 8 perf stat -r 5 -e instructions:u -- \
  <binary> --bench <selector> --exact --test
```

The measurement window was 240 seconds for `reflection` and `gc`, 60 seconds for the other seven selectors, in both ST and MT. Each lane had 9/9 successful 30-sample Criterion runs and 9/9 successful five-repeat fixed-work commands (45 successful `--test` bodies per lane). Current ST capture took 1,338.7 seconds; current MT took 1,160.7 seconds. Exact commands, statuses, prewarms, estimates/sample JSON, perf output, per-selector host snapshots, and `vmstat` streams are retained under `/tmp/plan30-final-evidence/revalidation/perf/runs/current/{st,mt}/`. The complete side-by-side CSV is `/tmp/plan30-final-evidence/revalidation/perf/matched-summary.csv`.

Corrected-current binary SHA-256 / ELF build IDs:

| Lane | Target | SHA-256 | Build ID |
|---|---|---|---|
| ST | `end_to_end` | `3cbb936e03895b8ea81dfbf19b559fb3727de4894bc99a16549de6aaf4812d1d` | `fec471d23ffa4dfe4d4c42eb188f0dc693779898` |
| ST | `substring` | `7708fda4e1e475d665be16c2ad6434166622820c9bf39a06f3afed708bb0a3b0` | `27a4f6f80464e83db61b2dd6e157a2b219d1596a` |
| MT | `end_to_end` | `fc485c1d0e023aac5ac10ba1304fd8df916850441fb226b9a2564fe60cebfe25` | `8d69ce800a3960974803bdebc821b27957137c22` |
| MT | `substring` | `d5b23f4ccf924f73b37f6d22a70bb1cf3f340e13291cd46dee8a160a601e0752` | `e915c7dddd6fd425ed5eb1469a2d157dbf215a4d` |

Retained baseline binary identities are ST `end_to_end` `ea186c045e2718197f5b7339a7d0a3de5bb675f81d12e53442d0000e60155746` / build ID `0db07c12fd870311e201ff342bbd2356411dd8e8`, ST `substring` `8404be8b8ccd265c68dcce40e0ee2a0250e7b48ce1022a23e76f6c525fc33117` / `5a1c645067435f3470bbd91296cdafc7172dff5b`, MT `end_to_end` `8bf644ec28967d46194edd650ae76acde908ccdabfc8140d1dec6bb5c2018e97` / `9b446db220d77f4a6107806dce419a1a13714460`, and MT `substring` `85241424cca3b140df9e0bd905425cdf1bda25730391ca52b12601146283b7c3` / `d477eddef4dcec84540413cd01f0915de3c3a25a`.

### Baseline versus corrected-current results

Times are Criterion mean milliseconds with 95% confidence intervals from each capture's `estimates.json`; fixed-work deltas are the process-wide five-repeat `instructions:u` means. Negative deltas are lower for corrected current. All exact instruction counts and spreads are in `matched-summary.csv`.

| Lane | Selector | Baseline mean ms (95% CI) | Corrected mean ms (95% CI) | Wall delta | Fixed instructions delta |
|---|---|---:|---:|---:|---:|
| ST | `dispatch` | 376.817 (376.397–377.282) | 353.131 (352.904–353.373) | −6.29% | −0.12% |
| ST | `stack` | 497.944 (497.577–498.315) | 455.772 (454.781–456.937) | −8.47% | +0.11% |
| ST | `reflection` | 252.938 (252.265–253.624) | 249.993 (249.151–250.904) | −1.16% | −0.05% |
| ST | `string` | 359.175 (357.284–360.732) | 347.616 (347.253–347.978) | −3.22% | −0.08% |
| ST | `alloc_throughput` | 348.628 (347.583–349.668) | 339.917 (339.027–340.781) | −2.50% | +0.02% |
| ST | `gc` | 252.555 (251.783–253.282) | 246.222 (245.725–246.667) | −2.51% | +0.01% |
| ST | `gc_cross_arena` | 88.479 (88.397–88.564) | 85.376 (85.175–85.619) | −3.51% | ~0.00% |
| ST | `substring_empty_small` | 113.172 (112.486–113.896) | 111.591 (111.149–112.053) | −1.40% | +0.02% |
| ST | `substring_large` | 16.061 (15.469–16.650) | 15.569 (14.944–16.190) | −3.06% | +0.06% |
| MT | `dispatch` | 412.912 (411.536–414.218) | 389.851 (388.571–391.093) | −5.58% | +0.06% |
| MT | `stack` | 507.327 (505.593–509.102) | 467.470 (465.597–469.383) | −7.86% | +0.18% |
| MT | `reflection` | 287.979 (287.288–288.556) | 282.398 (282.090–282.744) | −1.94% | +0.05% |
| MT | `string` | 340.399 (340.110–340.690) | 331.167 (330.675–331.568) | −2.71% | +0.10% |
| MT | `alloc_throughput` | 367.019 (366.851–367.180) | 358.455 (358.188–358.786) | −2.33% | ~0.00% |
| MT | `gc` | 271.801 (271.474–272.022) | 263.914 (263.585–264.209) | −2.90% | −0.01% |
| MT | `gc_cross_arena` | 98.015 (97.842–98.207) | 94.603 (94.552–94.656) | −3.48% | +0.05% |
| MT | `substring_empty_small` | 113.168 (113.125–113.209) | 113.715 (113.505–113.926) | +0.48% | +0.16% |
| MT | `substring_large` | 27.196 (27.068–27.324) | 26.890 (26.843–26.933) | −1.13% | +0.52% |

All fixed-work instruction changes are between −0.12% and +0.52%. These counts include process startup, loader, harness, and teardown, not just VM execution. Current Criterion outliers are fully classified in each raw log: ST dispatch 1 high mild; stack 1 high severe; reflection 1 high mild; GC 2 low mild; cross-arena GC 1 high mild and 3 high severe. MT dispatch 1 low mild; reflection 1 high mild; string 1 low severe and 2 low mild; allocation throughput 2 high severe; GC 1 low mild; large substring 1 low mild. The other current rows had no outliers; all 18 completed 30 samples without short-sample warnings.

### Timing and interpretation limits

This refresh uses the retained matched baseline measurements and binaries from the earlier accepted capture, while corrected-current measurements were made on 2026-12-05; it is not a simultaneous/interleaved A/B run. Current capture load averages ranged 1.15–1.95 (ST) and 1.25–1.89 (MT). Excluding `vmstat`'s initial since-boot line, global CPU idle averaged 95.7% (range 92–97%) for ST and 96.1% (range 92–98%) for MT. The benchmark was pinned to CPU 8; per-run top-process snapshots showed no CPU-8 process among the sampled top 25. These observations do not identify a source for the between-capture wall-time shifts.

In particular, the refreshed ST dispatch/stack wall deltas (−6.29%/−8.47%) are much larger than their fixed-work instruction changes (−0.12%/+0.11%). They are therefore not presented as causal speedups. The MT empty-small substring row remains sensitive: this refresh is +0.48% in wall mean with a +0.16% setup-inclusive instruction delta. Its baseline/current confidence intervals do not overlap, but earlier interleaved ABBA reruns in `30-invocation-completion.md` showed substantial within-selector drift and no stable added-work conclusion. Preserve both the present result and that prior limitation; neither timing window alone proves a broad regression or improvement.

Stock timings used uninstrumented binaries. Allocation/root safety is established by the separate positive/negative test counters, not by Criterion pressure metrics. The baseline source checkout and all raw prior baseline binaries/measurements live under `/tmp/plan30-final-evidence/`; current revalidation logs, binaries, Criterion data, fixed-work output, and host traces are under `/tmp/plan30-final-evidence/revalidation/`. These host-local paths are not a portable artifact bundle.

## Prior candidate disposition

The measured candidate passed the supervisor's exact full check, pinned Tree Borrows interruption/destination and allocation controls, Loom, CLR differential comparisons, VM-ops doctests/diagnostics, and the matched ST/MT Criterion/fixed-work matrix. No safety predicate, sync facade, or benchmark gate was weakened. Its performance evidence records timing uncertainty rather than asserting a universal speedup. The final redirect/completion code was subsequently revalidated; see [30-final-revalidation.md](30-final-revalidation.md) for final-tree results and the updated MT empty-small substring instruction and timing analysis.
