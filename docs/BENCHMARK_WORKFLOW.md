# Benchmark Workflow

This document defines local benchmark execution paths for `dotnet-rs`, including an optional two-pass PGO flow for benchmark binaries.

## Matched Trace and Timing Captures

The quick-validation commands below are not paired performance evidence. For matched captures,
follow the exact-selector, host-quality, and artifact-reporting pattern in the
[28b evidence ledger](plans/evidence/28b-remediation.md); the Plan 29 settings and results are
recorded in its [performance completion report](plans/evidence/29-performance-completion.md), with
the descriptor-corrected capture and rebuilt candidate's fixed-work recheck in its
[final cost evidence](plans/evidence/29-final-build-cost.md).
Keep the `profile_perf.sh` trace separate from the unprofiled Criterion mean/95% CI and fixed-work
instruction repetitions; a Criterion summary emitted during a trace is not the unprofiled timing
result.

## Standard Benchmark Profiles

Use workspace benchmark profiles from the root `Cargo.toml`:

- `bench-thin`: faster turnaround (`lto = "thin"`)
- `bench-fat`: stronger optimization baseline (`lto = "fat"`, `codegen-units = 1`)

Recommended quick validation command:

```bash
cargo bench --profile bench-fat -p dotnet-benchmarks --bench end_to_end -- --sample-size 10
```

Other bench targets in `crates/dotnet-benchmarks/Cargo.toml` are `cold_start`, `metadata_load`,
`static_fields`, `static_fields_cold`, `substring`, `runtime_type`, `runtime_primitives`,
`managed_ptr_serde` and `synchronized`.

To isolate the cost of visiting reference slots, filter
[`runtime_primitives`](../crates/dotnet-benchmarks/benches/runtime_primitives.rs) by `_trace_`.
The reference cases count targets without running a full collection. The primitive array
measures the early return when there are no references.

```bash
cargo bench --profile bench-fat -p dotnet-benchmarks --bench runtime_primitives -- _trace_
```

Compare a change in these timings with whole-program runs. When a small difference
persists across runs of the same binaries, check whether it survives a fresh link.
The [collector comparison](plans/evidence/45-collector-raw-tracing.md#holding-the-executable-fixed)
shows how to hold code placement fixed when comparing two implementations.

`static_fields` is the repeated load/store/address workload. `static_fields_cold` separates VM setup
from one first-use load, store or address operation. Each Criterion iteration starts a fresh executor
(and static-initialization state); `cold_setup_{load,store,address}` measures the matching setup,
while `cold_first_use_{load,store,address}` times the fixture entry point after setup. Run one exact
selector in each feature lane, prewarming its fixture first with `--test`:

```bash
CARGO_TARGET_DIR=target/plan29-cold-mt cargo bench --profile bench-fat -p dotnet-benchmarks \
  --bench static_fields_cold -- cold_first_use_load --exact --test
CARGO_TARGET_DIR=target/plan29-cold-mt cargo bench --profile bench-fat -p dotnet-benchmarks \
  --bench static_fields_cold -- cold_first_use_load --exact \
  --sample-size 20 --warm-up-time 0.1 --measurement-time 0.3

CARGO_TARGET_DIR=target/plan29-cold-st cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --bench static_fields_cold -- cold_first_use_load --exact --test
CARGO_TARGET_DIR=target/plan29-cold-st cargo bench --profile bench-fat -p dotnet-benchmarks \
  --no-default-features --bench static_fields_cold -- cold_first_use_load --exact \
  --sample-size 20 --warm-up-time 0.1 --measurement-time 0.3
```

The short cold-target sample window keeps repeated fresh-VM setup inside the process's managed
thread-ID bound; use the same workload, settings and setup controls on both sides of a comparison.
See the [Plan 29 static-field baseline](plans/evidence/29-static-field-baseline.md) for the retained
fixture semantics, exact selectors, capture settings and baseline artifacts.

End-to-end case names are the `name:` fields of `BENCHMARK_CASES` in
`crates/dotnet-benchmarks/src/lib.rs` (except `load_dominated`, which `cold_start` runs);
fixtures live under `crates/dotnet-benchmarks/fixtures/`.
The suite includes both focused runtime loops and heavier framework workloads. Cases whose
behavior is not obvious from the name:

- `exception_messages`: thrown default aggregate and cancellation exceptions and message lookup
  in a fresh VM (the comparison baseline).
- `resource_cold_load`: a fresh VM and the first lookup of each of those two messages; the
  prepared loader and compiled fixture are reused, but managed static state is not.
- `resource_warm_lookup`: the same 128-exception loop after an untimed priming run, reentering
  a void entry point in the same VM. Each iteration includes entrypoint and exception overhead,
  not only dictionary lookup; it excludes VM creation and the first resource load.
- `async_await`: repeated `TaskCompletionSource<T>` awaits that are completed synchronously by
  the caller, plus already-completed `ValueTask<T>` awaits.
- `event_ready`: 128 fixed-work auto-reset Set/WaitOne(0) ready-path operations; this is available
  in ST and MT and does not measure a host block.
- `event_handoff` (MT only): four fixed-work managed-worker event handoffs with bounded test deadlines.
- `worker_join` (MT only): eight fixed-work managed worker dispatches, 1 ms worker sleeps and Join.
- `canonical_objects`: repeated Type, MethodInfo and FieldInfo lookup/reference-identity checks over
  one canonical target type.
- `json_dom`: repeated `System.Text.Json` DOM parse and property traversal.
- `linq_pipeline`: filtering, projection, grouping, ordering, and aggregation over an in-memory dataset.
- `ef_inmemory`: EF Core InMemory model discovery, change tracking, save, and translated query execution.
- `gc_handle_ops`, `weak_reference_get`, `conditional_weak_table_ops`: `GCHandle`,
  `WeakReference<T>` and `ConditionalWeakTable` operations (`fixtures/gc_handles/`).

For current warm-resource and cross-suite ownership evidence, see
[Performance Trace Findings](TRACING_FINDINGS.md#legacy-reconciliation). Its 128-operation
primed-VM case is not an isolated resource lookup.

With `--features bench-instrumentation`, `end_to_end` registers ordinary wall IDs `gc` and
`gc_cross_arena` and custom IDs `gc_pause_p99/gc` and `gc_pause_p99/gc_cross_arena`. The custom
unit `gc_pause_p99_us` is the mean of per-run p99 observations, not wall time or a pooled p99.
When any fixture iteration has no observed pauses, the custom run reports `No estimate` and
stops before Criterion analyzes that incomplete sample. An observed p99 of zero microseconds is distinct:
it is retained in the snapshot, but a Criterion sample whose total is zero also reports no estimate
because Criterion 0.8 cannot estimate it. A mixed sample containing observed zeros and positive
values remains valid; missing observations never contribute a fabricated zero. The strict
`DOTNET_GC_PAUSE_P99_MAX_US` bound still applies to each observed p99. See the
[instrumentation limitations](TRACING_FINDINGS.md#instrumentation-limits) before interpreting results.

Instrumented end-to-end estimates use `end_to_end-instrumented/` beneath Criterion's home
(`CRITERION_HOME`, or `CARGO_TARGET_DIR/criterion`, or the executable's Cargo target
`criterion/` directory). The group has separate `gc_pause_p99/<case>/` directories; ordinary
wall IDs retain their names. This fresh root avoids comparing the first new wall run to old
mixed-unit histories. Archive the old `gc` and `gc_cross_arena` estimates before removing or
rebaselining them; do not migrate them to the new root. Use separate `CRITERION_HOME` paths for
different feature lanes; do not compare instrumented results against default or ST measurements.
Default and ST uninstrumented outputs are unchanged. Metrics snapshots remain `<case>.json` and
`<case>_gc_pause_p99.json` in the
profile's `dotnet-bench-metrics/` directory and represent the latest completed run only. Check
`gc_pause_samples` before interpreting percentile fields: empty snapshots use zero-valued fields
for compatibility, not an observed zero p99. If a custom estimate is unavailable, its previous
active Criterion directory is moved intact to `end_to_end-instrumented/unavailable-history/`
(with a unique timestamp) so stale results do not masquerade as the current measurement. Archive
or rebaseline those histories deliberately; wall estimates are not moved.

```bash
cargo bench --profile bench-fat -p dotnet-benchmarks --features bench-instrumentation --bench end_to_end
# Each exact selector runs only its own measurement:
cargo bench --profile bench-fat -p dotnet-benchmarks --features bench-instrumentation --bench end_to_end -- gc --exact
cargo bench --profile bench-fat -p dotnet-benchmarks --features bench-instrumentation --bench end_to_end -- gc_pause_p99/gc --exact
```

To regression-check the real instrumented executable, build it with
`cargo bench --profile bench-fat -p dotnet-benchmarks --features bench-instrumentation --bench end_to_end --no-run --message-format=json`,
take the `end_to_end` executable path from that output (as in the
[samply section](#alternative-samply-native-firefox-profiler-backend)), and run
`python3 scripts/check_benchmark_measurement_ids.py "$EXE"`. The guard executes
both exact IDs for both fixtures and checks uniqueness, units and independent histories with a
simulated legacy artifact. It also checks the unavailable cross-arena reporter, preserved history,
snapshot count and the positive-pause bound; it never treats absence as a zero estimate.

Run one case by passing its name after `--`:

```bash
cargo bench --profile bench-fat -p dotnet-benchmarks --bench end_to_end -- ef_inmemory --sample-size 10
```

Most fixtures are single source files. `ef_inmemory` is intentionally a self-contained project
with a pinned `Microsoft.EntityFrameworkCore.InMemory` package reference. The benchmark harness
builds it into the normal fixture cache and uses its `.runtimeconfig.json`/`.deps.json` files to
register package assemblies with the loader.

### Release Overflow-Checks Policy

The root `[profile.release]` enables `overflow-checks = true` as a correctness backstop; the
setting also reaches `bench-fat` through Cargo's bench/release profile inheritance. A 30-sample
`dispatch` measurement compared this policy with Cargo's unchecked release default. The unchecked
baseline median was **392.09 ms** (95% CI **390.86–393.41 ms**) and the checked median was
**387.87 ms** (95% CI **386.94–388.84 ms**). Criterion reported
`[-0.4271% +0.0373% +0.5034%]` with `p = 0.88`, so it detected no performance change in this
workload. This result supports the checked-release policy; it is a recorded workload-specific
measurement, not a claim that overflow checks are universally free.

The related newtype arithmetic and underflow policy is documented in `CONTRIBUTING.md`.

## Metadata-Load Parallelism (`RAYON_NUM_THREADS`)

dotnetdll uses rayon to parallelize per-assembly metadata decoding. On many-core machines the
fork/join and work-stealing overhead can dominate actual decode work. `dotnet-cli` caps the global
rayon pool at `min(available_parallelism, 4)` by default — measured optimum on a 24-core machine
(§ measured results below). Override with `RAYON_NUM_THREADS` to test other values.

**Measured thread-count sweep (24-core, `load_framework_set/lazy`):**

| threads | 1 | 2 | 4 (default) | 8 | 24 |
|---------|---|---|-------------|---|----|
| parse time | 34.5 ms | 30.6 ms | **28.1 ms** | 28.6 ms | 32.5 ms |

All-cores default is ~12% slower than 4–8; single-thread is ~20% slower (corlib is large enough to
benefit from a few threads).

### Compare thread counts in cold start

`cold_start/load_dominated` exercises a framework working set. At the historical capture commit its
repeated Criterion warm-up stalled under memory reclaim, so no valid profile or Criterion CI was
available for either mode; a fixed-work test did not substitute for a timed run. The current
fresh-child runner now completes both modes with warning-free timed/profile captures; see the
[historical failure and repair](TRACING_FINDINGS.md#cold-start-load-dominated-criterion-memory)
and [current evidence](plans/evidence/28b-remediation.md#fresh-loader-lifetime-investigation).
Cold minus warm is not a pure metadata cost: loader, VM lifetime, execution and teardown differ.
The historical sweep above is not a current A/B:

Each fresh cold-start iteration runs in a child process, so its timing includes process launch
and exit. The runner passes its selected `ReadOptions` to the loader before support-contract
validation; support, the CoreLib loaded during validation, and subsequent dependencies therefore
use the requested body/attribute mode. Support method signatures remain eager for validation.
Historical eager captures initialized support and CoreLib with lazy defaults before applying the
override, so they are not equivalent whole-graph eager measurements. Ordinary end-to-end
iterations shut down their VM workers before returning. See the
[cold-option evidence](plans/evidence/28b-remediation.md#cold-read-options-before-loader-initialization)
and [fresh-loader evidence](plans/evidence/28b-remediation.md#fresh-loader-lifetime-investigation)
for measured scopes and limits.

```bash
# `cold_start` does not run the CLI's pool setup, so set the thread count explicitly.
# The CLI's cap on a host with 4 or more cores
RAYON_NUM_THREADS=4 cargo bench -p dotnet-benchmarks --bench cold_start -- 'load_dominated/lazy'

# All cores (rayon's default when the variable is unset)
cargo bench -p dotnet-benchmarks --bench cold_start -- 'load_dominated/lazy'

# Single thread
RAYON_NUM_THREADS=1 cargo bench -p dotnet-benchmarks --bench cold_start -- 'load_dominated/lazy'
```

### Raw parse thread sweep

Isolates the dotnetdll decode pipeline (no I/O, no execution):

```bash
# Unset = rayon's default (all cores), not the CLI's cap of 4
cargo bench -p dotnet-benchmarks --bench metadata_load -- --warm-up-time 2 --measurement-time 4

# Sweep a specific thread count and filter to the load-sensitive case
RAYON_NUM_THREADS=4  cargo bench -p dotnet-benchmarks --bench metadata_load -- --warm-up-time 1 --measurement-time 3 'load_framework_set/lazy'
RAYON_NUM_THREADS=8  cargo bench -p dotnet-benchmarks --bench metadata_load -- --warm-up-time 1 --measurement-time 3 'load_framework_set/lazy'
RAYON_NUM_THREADS=24 cargo bench -p dotnet-benchmarks --bench metadata_load -- --warm-up-time 1 --measurement-time 3 'load_framework_set/lazy'
```

Note: `metadata_load` does **not** respect the `dotnet-cli` pool cap — it calls `Resolution::parse`
directly. Use `RAYON_NUM_THREADS` explicitly to control thread count in that bench.

## Pick the right target: `bench`, not `fixture`

**For flamegraphs, profile the `bench` target, not the `fixture`.** A fixture is a one-shot
correctness test that starts, runs for ~50 ms, and exits — the capture is dominated by process
startup (`ld.so`), the dynamic linker, and teardown, with only a handful of usable samples of
actual interpreter work. DWARF mode further caps the rate at 299 Hz, so a 50 ms run yields
~14 usable samples. The Criterion `bench` runs the workload in a steady-state loop for seconds,
giving thousands of dense, unwindable samples.

`profile_perf.sh` prints a `[quality]` summary after every capture (also saved to
`quality.txt`) and **warns** when a trace is too short, idle-dominated, or polluted by another
process. Use `fixture` mode only to inspect a specific correctness test, and expect the warning.

## Subprocess pollution (the dominant cause of "empty frames")

The benchmark harness lazily runs a one-time `dotnet build` to compile each fixture `.cs` into a
DLL on its first iteration. If that build lands inside `perf record`, the entire MSBuild / Roslyn
(`VBCSCompiler`) / CoreCLR process tree is captured — dozens of managed threads that DWARF cannot
unwind — and it can be **70%+ of the samples**, drowning the real signal and showing as empty or
`[unknown]` stacks.

`profile_perf.sh` uses an **untraced pre-warm run** before recording so fixture compilation
normally stays outside the trace. (`--no-prewarm` opts out; prewarm failures are suppressed.)
Cold-start iterations intentionally launch benchmark children even after prewarm. The `[quality]`
line reports `foreign-process=N%`; inspect process identities and the trace when interpreting it.

## Resolving `[unknown]` frames in perf traces

Three categories of `[unknown]` appear in `perf script` output; each has a different cause:

### 1. Libc internal symbol names — resolved automatically

**Cause:** libc's internal functions (`_int_malloc`, `__memmove_avx512_unaligned_erms`,
`__libc_malloc2`, …) live only in the debuginfo `.symtab`, not in the stripped on-disk
`.dynsym`. perf never pulls these names from debuginfod — **not in `perf script`, and not even in
`perf report`** (a common misconception: `perf report` resolves *exported* libc symbols like
`malloc`/`free`, but internal ones still show as raw offsets). This is independent of frame-pointer
vs DWARF unwinding.

**Resolution:** `profile_perf.sh` post-processes with `scripts/resolve_perf_syms.py` using
`perf script` with `+dsoff` (DSO-relative offsets), build IDs, `debuginfod-find` and
`addr2line`/`eu-addr2line`. Resolved names replace `[unknown]` in both `perf.script` and the
folded stacks where matching debug files are available. Perf recording and replay look up and
verify the existing symbol cache with `DEBUGINFOD_URLS` empty; replay stays offline rather than
fetching missing files. Populate the cache before recording if system debug symbols are needed.
Resolution is best-effort, so inspect the quality report for unresolved leaves.

Separately, if you want libc's *Rust callers* preserved when a sample's leaf is inside libc (e.g.
"who called `malloc`"), pass `--call-graph dwarf,8192` — frame-pointer mode stops at the libc
boundary. This is opt-in (fp is the default; see "Call graph" above) and trades away most of the
sample density. DWARF requires `kernel.perf_event_mlock_kb ≥ 8192` (default is 516):

```bash
sudo sysctl kernel.perf_event_mlock_kb=65536          # until reboot
# or permanently in /etc/sysctl.d/99-perf.conf:  kernel.perf_event_mlock_kb = 65536
```

(The samply backend sidesteps this entirely — it keeps libc callers *and* stays dense.)

### 2. PMU interrupt-skid frames (~7% of samples)

**Cause:** The hardware PMU counter fires the overflow interrupt during a user→kernel
transition (syscall entry / interrupt return). The CPU records the current instruction
pointer which lands just inside kernel text (`ffffffffa…`). These appear as
`[unknown] ([unknown])` because perf cannot associate the address with any DSO or symbol.

**Fix:** Requires PEBS (Precise Event-Based Sampling), an Intel hardware feature that
latches the exact retired instruction rather than the interrupted instruction. Not
configurable from software without hardware support. On supported CPUs:
```bash
./scripts/profile_perf.sh fixture --name system_text_json \
  --backend perf --call-graph dwarf,8192 --event cpu/cycles/ppp  # 'ppp' = PEBS precise level 3
```

**Reality:** ~7% of main-thread cycles are in syscalls (mmap/mprotect from Vec growth
hitting the allocator). This is expected allocation pressure; the skid frames are an
artefact of measuring it with a regular PMU, not a real cost to fix.

## Optional Firefox Profiler Traces

Use `scripts/profile_perf.sh` on Linux to capture a profile for focused runtime analysis. The
script builds the selected target first, then profiles the test or benchmark executable directly
so build work does not pollute the trace.

The primary output is a Firefox-Profiler-importable trace, not the generated SVG. For the perf
backend, drag `perf.script.gz` (`perf.script` with `--no-pack`) into
[profiler.firefox.com](https://profiler.firefox.com); it keeps the captured instruction addresses,
process/thread identity, and resolved symbols. The script prints the path when it finishes. The
SVG is a secondary quick-look export for tools that prefer folded stacks.

Both modes build with the dedicated `profiling` Cargo profile (inherits `bench-fat`, adds
`debug = "full"` and `strip = false`) and force frame pointers via
`RUSTFLAGS=-Cforce-frame-pointers=yes`, so every dotnet-rs frame — including inlined ones —
unwinds on optimized code.

### Backend: samply (default) or perf

`--backend auto` (the default for `profile_perf.sh`; `bench.fish` defaults to `perf`) picks **samply** when it is installed and
`kernel.perf_event_paranoid ≤ 1`, otherwise the **perf** path. On a dense `bench json` both now
capture ~44k clean main-thread samples; samply additionally symbolicates libc/system libraries
itself and serves the Firefox Profiler natively (see the samply section below). Force a backend
with `--backend perf` / `--backend samply`.

Every capture writes a `command.txt` manifest and `record.log`. The manifest records the selected
backend, recorder version, input event, sampling rate, call-graph mode, Cargo configuration,
kernel/CPU details, and Firefox Profiler artifact path. Keep this file with any trace shared for
comparison; `auto` can select a different backend on another host. Samply manifests mark the
perf-only event and call-graph fields as not applicable.

The perf recorder uses `--user-callchains` to capture user-space callchains without requesting
kernel stacks, including on hosts with `kernel.perf_event_paranoid=2`. The manifest records
this scope. This does not establish unwind completeness for prebuilt std or system libraries.

### Backend: vm

`--backend vm` records with the VM's own profiler ([plan 36](plans/36-vm-profiler.md)) instead of
perf or samply. Each sample carries the guest (C#) call stack, the VM activity in progress, the run
phase and the Rust frames under them. The capture also holds allocation samples and cache-miss and
type-load events. It needs no perf permissions, and `auto` never selects it.

```bash
./scripts/profile_perf.sh bench --backend vm --name linq_pipeline -- --exact
./scripts/profile_perf.sh bench --backend vm --name ef_inmemory --profile-time 20 -- --exact
./scripts/profile_perf.sh fixture --backend vm --name system_text_json
```

- **Lane.** The build adds `profiler` to `--features` and uses its own target directory,
  `target/vm-profiler`, with `CRITERION_HOME=target/vm-profiler/criterion`. It neither invalidates
  the default build nor mixes its timings into unprofiled Criterion results. `dnprof` is built in
  the same directory.
- **Length.** Bench mode runs Criterion's `--profile-time 10` loop, which does no analysis and saves
  nothing, unless `--profile-time` or `--sample-size` is given.
- **Rates.** `--frequency` sets `DOTNET_RS_PROFILE_HZ`, CPU-time samples per second per thread
  (default 1000; the kernel's `CONFIG_HZ` caps the delivered rate). `--alloc-bytes` sets the mean
  bytes allocated between allocation samples (default 16384; 0 disables them).
  `DOTNET_RS_PROFILE_SECONDS` (default 60) passes through from the environment.
- **Rejected options.** `--record-only`, `--call-graph` and `--event` belong to perf.

A run writes:

- `capture.json`: the raw capture.
- `capture.firefox.json`: the [Firefox Profiler](https://profiler.firefox.com) import.
- `summary.txt`: `dnprof summary`'s tables.
- `stacks-vm.folded` and `flamegraph-vm.svg`: CPU microseconds over guest frames only, that is
  managed methods with VM activities and opcodes as leaves. This is the quick look at where guest
  code spends time.
- `stacks.folded` and `flamegraph.svg`: the same with the Rust frames under each guest frame.
- The SVGs are written only when Inferno or `flamegraph.pl` is installed.
- `quality.txt`: the summary's capture and quality lines.
- `command.txt` and `record.log`, as for the other backends. The manifest adds the workspace commit
  the recorder was built from, which the capture does not record, and the lane's settings.

Packing (see [Packed artifacts](#packed-artifacts)) then stores `capture.json` as
`capture.json.zst` and `capture.firefox.json` as `capture.firefox.json.gz`, which Firefox Profiler
opens as is.

When several processes record, each keeps its own `capture-<pid>.json` and exports carry that
prefix. The `cold_start` workers do this, one runtime per iteration. Other views come from `dnprof`
directly, which reads plain, zstd and gzip captures alike: for example
`target/vm-profiler/release/dnprof folded --weight alloc capture.json.zst` for allocated bytes by
type or `dnprof summary --top 40 capture.json.zst`.

### Call graph: fp (default) vs dwarf — perf backend

The perf path defaults to **`fp`** (frame-pointer) unwinding. This is the right default: our
frames all unwind (forced frame pointers), fp samples are tiny so the ring buffer never overflows
even on a dense benchmark (measured **0% empty stacks** at 3997 Hz), and libc/system leaf names
are recovered in post-processing. **DWARF is *not* the default** — its 8 KiB-per-sample stack
dumps force a low rate and drop most stacks on a real workload (measured **80% empty / 87%
unresolved** on `bench json`). Use `--call-graph dwarf,8192` only when you specifically need the
call tree *through* libc (e.g. who-called-`malloc`), and accept the density hit; it needs
`kernel.perf_event_mlock_kb ≥ 8192` (`sudo sysctl kernel.perf_event_mlock_kb=65536`).

### System.Text.Json Fixture Trace

The CLI integration fixture is useful only to **inspect** the exact correctness test for
`System.Text.Json` — it is a one-shot run and a poor flamegraph target (expect the low-sample
`[quality]` warning; use the bench for flamegraphs):

```bash
./scripts/profile_perf.sh fixture --name system_text_json
```

Default behavior:

- Builds `dotnet-cli` integration tests (`profiling` profile) with `DOTNET_TEST_FILTER=system_text_json`.
- Discovers the generated `integration_tests-*` executable from Cargo JSON output.
- Runs only `integration_tests_impl::fixtures::basic_system_text_json_42`.
- Writes artifacts under `target/perf-traces/fixture-system_text_json/<timestamp>/`.

Selecting a fixture:

- `--list [<filter>]` prints every fixture as `<category>/<name>`, read from
  `crates/dotnet-cli/tests/fixtures` without building. A filter keeps the names that contain it.
- `--name` takes a substring that matches exactly one fixture, or `<category>/<name>` from the
  list for an exact selection. The exact form is the only way to select a fixture whose name is
  contained in another's: `basic_42` also matches `threading/event_basic_42`, so use
  `--name basic/basic_42`.
- `build.rs` marks some fixtures `#[ignore]`: those whose DLL is missing, and those that need a
  feature the build lacks (multithreaded fixtures under `--no-default-features`,
  `generic_constraints_fail_0` without `generic-constraint-validation`). The script refuses an
  ignored test, which would otherwise run nothing, unless `-- --include-ignored` is passed.

```bash
./scripts/profile_perf.sh fixture --list linq
./scripts/profile_perf.sh fixture --backend vm --name basic/basic_42
```

### JSON Benchmark Trace

The Criterion benchmark is the **recommended** steady-state target for flamegraph analysis:

```bash
./scripts/profile_perf.sh bench --name json --sample-size 30
```

Default behavior:

- Builds `dotnet-benchmarks` `end_to_end` with the `profiling` profile.
- Pre-warms untraced so the fixture's `dotnet build` stays out of the trace.
- Profiles only the benchmark process, not compilation.
- Runs Criterion with the `json` filter.
- Writes artifacts under `target/perf-traces/bench-end_to_end-json/<timestamp>/`.

Select another registered Criterion target with `--bench-target`; `--name` is its Criterion
filter, not the Cargo target name. `--list [<filter>]` builds the target and prints its cases
(`bench --bench-target metadata_load --list`). For an exact case, forward `--exact`:

```bash
./scripts/profile_perf.sh bench --bench-target metadata_load --name load_corlib/lazy \
  -- --exact --warm-up-time 3 --measurement-time 10
```

The script selects the exact package and bench target executable from Cargo JSON, passes feature
flags to that build, and records `bench_target` and executable in `command.txt`. Default output
directory names include the target and a sanitized case name; `--output-dir` overrides this.
Prewarm is an untraced, failure-suppressed test-mode invocation, not a measured Criterion loop.
Verify the selected ID with `--list` and inspect quality before using a trace.

### Record and replay separately

The perf backend normally records and processes in one invocation. To defer processing, use
`--record-only`, then replay its manifest into a fresh output directory:

```bash
./scripts/profile_perf.sh bench --backend perf --name json --record-only --output-dir target/perf-traces/json-record -- --exact
./scripts/profile_perf.sh process --manifest target/perf-traces/json-record/recording.json --output-dir target/perf-traces/json-replay
```

Recording writes `perf.data`, `recording.json` and content-addressed symbol copies, and packs the
copies. Replay checks raw data, the executable, live symbol paths and retained copies (through
`artifacts.json` when packed) before processing offline; copies are for recovery and are not
substituted automatically. Restore the recorded paths and matching
cache when needed. Each replay needs a new directory and writes `process.log` and `processed.json`;
a successful recording alone is not a quality-reviewed profile. Use the host-quality and
artifact-retention guidance in the [28b evidence ledger](plans/evidence/28b-remediation.md) when
scheduling captures; `--record-only` is not supported by samply.

### Trace Artifacts

A combined run writes the applicable artifacts below; record-only and replay split them between
the recording and replay directories:

- `perf.data` (perf backend): raw perf profile for external tooling. It is recorded with
  `perf record -z` (zstd, level 1, about a fifth of the uncompressed size) when
  `perf version --build-options` shows `zstd: [ on ]`; `perf script` and `perf report` read it
  unchanged. `command.txt` records whether it was.
- `perf.script`: symbol-resolved text dump (`perf script -F +pid,+dsoff --no-inline` piped
  through `resolve_perf_syms.py`), the primary perf artifact for
  [Firefox Profiler](https://profiler.firefox.com). System-library internals (libc/ld.so) are
  resolved to real names rather than `[unknown]`.
- The inline-expanded perf script that feeds the folded stacks is streamed into the collapse
  tool and never written. The physical and inline passes run concurrently after recording. Set
  `PROFILE_PERF_INLINE_JOBS=4` to split inline expansion into four time slices, spooled through
  zstd (or gzip) in `$TMPDIR`; the script checks their ordered sample headers against the
  physical pass and retries sequentially if slicing fails or changes the sample sequence. Without
  a collapse tool the inline pass is skipped. `PROFILE_PERF_PRE_CAPTURE_HOOK` may point to an
  executable idle check; it runs after build and prewarm and must succeed before recording
  begins.
- `profile.json.gz` (samply backend): self-contained Firefox Profiler profile; open it with
  `samply load profile.json.gz` to serve symbols from the capture machine.
- `stacks.folded` and `flamegraph.svg`: generated from the inline-expanded stacks via Inferno (or
  Brendan Gregg tools). These are secondary quick-look exports; their width is labeled with the
  selected perf event rather than the generic “samples”. Install with `cargo install inferno` if
  absent.
- `quality.txt`: for perf, sample count plus period-weighted unresolved-leaf, foreign-process,
  and single-frame percentages, with the busiest process/thread identities. For samply, it records
  the capture mode and points at the Firefox Profiler artifact; perf-only percentages are not
  fabricated. For vm, it holds `dnprof summary`'s capture and quality lines.
- `capture.json`, `capture.firefox.json`, `summary.txt` (vm backend): see
  [Backend: vm](#backend-vm).
- `command.txt`: the trace manifest, including the discovered executable path, host/kernel and
  recorder data, and the artifact intended for Firefox Profiler import.
- `record.log`: unfiltered recorder output, retained to diagnose recorder warnings or sample loss.
- `artifacts.json`: written when the run directory is packed; see below.

Common options:

```bash
./scripts/profile_perf.sh bench --name json --frequency 3997 --call-graph fp
./scripts/profile_perf.sh bench --name json --backend perf --event cycles
./scripts/profile_perf.sh bench --name ef_inmemory --sample-size 10
./scripts/profile_perf.sh fixture --name system_text_json --features validation-all
./scripts/profile_perf.sh bench --name json -- --measurement-time 5
./scripts/profile_perf.sh bench --name json --no-prewarm   # opt out of the warm-up run
```

If `perf record` fails with a permissions error, check the local
`kernel.perf_event_paranoid` setting or run the script in an environment where
perf events are permitted.

### Packed artifacts

When a capture ends, `profile_perf.sh` compresses its run directory in place with
`scripts/pack_artifacts.py` ([plan 37](plans/37-compact-artifacts.md)); `--no-pack` skips this.
Each file is handled by the first rule that matches it:

| Rule | Matches | Stored as |
|---|---|---|
| `raw-perf-recording` | `perf.data` | unchanged (replay hashes it; `-z` already compressed it) |
| `index` | `recording.json`, `processed.json`, `command.txt`, `artifacts.json`, `*.tsv` | unchanged |
| `browser` | `*.svg`, `*.html` | unchanged |
| `report` | `quality.txt`, `summary.txt`, `*.summary.txt` | unchanged |
| `compressed` | already compressed files (`*.gz`, `*.zst`, `*.xz`, `*.png` and similar) | unchanged |
| `firefox-profiler` | `perf.script`, `*.firefox.json`, 64 KiB or more | `.gz`, which Firefox Profiler opens; it does not read zstd |
| `criterion-home` | directories `criterion`, `criterion.*`, `criterion-*` | one `.tar.zst` |
| `large` | any other file of 64 KiB or more | `.zst`, level 12 |

zstd comes from the `zstd` command; without it every rule falls back to gzip. A 3 s perf
capture of `json` packed from 182 MiB to 21.6 MiB, most of it the retained 98 MiB executable
(18.7 MiB packed); `perf.script` went from 72 MiB to 1.8 MiB. A 5 s VM capture of the same
benchmark packed from 2.7 MiB to 194 KiB. `artifacts.json` maps each logical name to its stored file with
the original's SHA-256, size, mode and modification time. `command.txt`, `recording.json` and
`processed.json` keep logical names, and `processed.json` is written before packing, so its
digests are of the originals. A directory that holds an `artifacts.json` is a unit of its own and
is skipped when its parent is packed.

```bash
python3 scripts/pack_artifacts.py inventory                    # sizes under target/perf-traces
python3 scripts/pack_artifacts.py pack target/perf-traces/run   # pack an older or --no-pack run
python3 scripts/pack_artifacts.py verify target/perf-traces     # decode every stored copy, check digests
python3 scripts/pack_artifacts.py locate target/perf-traces/run perf.script   # path of the stored file
python3 scripts/pack_artifacts.py unpack target/perf-traces/run stacks.folded # restore one (or all)
zstd -dc target/perf-traces/run/stacks.folded.zst | inferno-flamegraph > flame.svg
```

Packing writes each copy beside its original, decodes it to check the digest, and only then
removes the original, so an interrupted pack leaves every file readable; rerunning it finishes the
job. Packing an already packed directory changes nothing, and it refuses to replace a stored copy
with an original that no longer matches it.

### Capturing a trace corpus (`bench.fish`)

`./bench.fish [options] [benchmark ...]` (repo root) captures one trace per `end_to_end` case
through `profile_perf.sh`, into a new corpus directory with a `runs.tsv` index. Without
positional arguments it captures its default case list (see the script), sampling slow cases at a
lower frequency. `--resume` skips cases already marked ok, and `--standard-baseline NAME` also
saves a clean, unprofiled `bench-fat` Criterion baseline, first moving the existing
`target/criterion` into the corpus as `criterion.pre-baseline-<time>`. Each case directory is
packed when its capture ends and the corpus root when the run ends. `--resume` unpacks the root
first, because a resumed run rewrites `session.log` and the other root files; `--no-pack` leaves
everything unpacked.
`./bench.fish --help` lists the options and their `TRACE_*` environment equivalents.

## Alternative: samply (native Firefox Profiler backend)

[`samply`](https://github.com/mstange/samply) (`cargo install samply`) is a Rust sampling profiler
that records and serves the Firefox Profiler UI directly, and symbolicates system libraries from
debuginfod out of the box — so it needs neither `perf script` conversion nor `resolve_perf_syms.py`.
It is a good cross-check against the perf path.

```bash
# build first (reuse the profiling profile + frame pointers), then record the bench binary:
RUSTFLAGS=-Cforce-frame-pointers=yes cargo bench --profile profiling -p dotnet-benchmarks \
  --bench end_to_end --no-run --message-format=json > target/samply-bench-build.json
EXE=$(python3 -c '
import json
with open("target/samply-bench-build.json") as f:
    artifacts = [json.loads(line) for line in f]
paths = {a["executable"] for a in artifacts if a.get("reason") == "compiler-artifact"
         and a.get("target", {}).get("name") == "end_to_end"
         and "bench" in a["target"].get("kind", []) and a.get("executable")}
if len(paths) != 1:
    raise SystemExit("expected exactly one end_to_end bench executable")
print(paths.pop())
')
# pre-build the fixture untraced (same reason as profile_perf.sh's pre-warm), then record:
"$EXE" json --warm-up-time 0.3 --measurement-time 0.3 --sample-size 10 >/dev/null 2>&1
samply record -- "$EXE" --bench json --measurement-time 4
```

Caveat: samply needs `kernel.perf_event_paranoid ≤ 1` (the perf path here works at the default
`2`). One-time: `echo 1 | sudo tee /proc/sys/kernel/perf_event_paranoid`. The same
fixture-pre-build and target-choice guidance applies (record the bench, not the fixture).

## Optional Two-Pass PGO Workflow

Use `scripts/bench_pgo.sh` to run a scripted two-pass PGO flow:

1. **Generate profile data** with `-Cprofile-generate=<dir>` by running the selected benchmark.
2. **Merge** `.profraw` files into a single `.profdata` using `llvm-profdata`.
3. **Use merged profile** with `-Cprofile-use=<file>` for a validation test build and a second benchmark run.

### Default Runbook

From repo root:

```bash
rustup component add llvm-tools-preview
./scripts/bench_pgo.sh
```

Default behavior:

- Bench target: `-p dotnet-benchmarks --bench end_to_end`
- Cargo profile: `bench-fat`
- Criterion args: `--sample-size 10`
- PGO target dir: `target/pgo-bench/`
- Includes a PGO-use validation build/test step:
  - `cargo test -p dotnet-benchmarks --no-run`

### Common Variants

Use `bench-thin` instead:

```bash
./scripts/bench_pgo.sh --profile bench-thin
```

Increase sample size:

```bash
./scripts/bench_pgo.sh --sample-size 20
```

Forward extra Criterion arguments after `--`:

```bash
./scripts/bench_pgo.sh -- --measurement-time 5
```

Skip the PGO-use test build step:

```bash
./scripts/bench_pgo.sh --no-tests
```

### Notes

- `scripts/bench_pgo.sh` expects toolchain-matched `llvm-profdata` from `llvm-tools-preview`.
- The script stores generated/merged artifacts under the selected `--target-dir` and rewrites stale profile files for repeatable runs.
- Keep this PGO path optional; ordinary timing comparisons still use standard `bench-thin`/`bench-fat` commands.

Historical comparisons are retained in git (see
[Where things are decided](../CONTRIBUTING.md#where-things-are-decided)). Current plans retain
accepted performance costs and unresolved measurement limits; local `target/` artifacts and
`/tmp` logs are volatile and are not preserved by git.

### 28b retained Criterion baselines

The 28b closure saved `28b-final` in separate `final/mt/criterion`,
`final/st/criterion`, and `instrumented/criterion` directories under the
retained closure run. The MT root covers all 25 end-to-end and six cold-start
IDs. The ST root covers all 25 end-to-end IDs. The instrumented root preserves
the two GC wall baselines and the positive GC pause baseline. Cross-arena
GC emitted zero pause observations, so its custom baseline is unavailable.

To reproduce a lane, use a fresh `CRITERION_HOME` and the exact selectors,
feature flags, and durations from the closure command log. Use
`--baseline 28b-final` only within the matching lane, measurement unit,
and benchmark configuration. The historical eager cold cases used
different loader initialization options. Use the 28b row evidence when
interpreting changes in cold-start behavior.
The standard `bench-fat` end-to-end baseline is `28b-final-bench-fat`
under its own `bench-fat/criterion` root. It uses the unprofiled flow
documented above and is archived with its run log and command.
[Closure artifact index](plans/evidence/28b-remediation.md#closure-artifact-index)
