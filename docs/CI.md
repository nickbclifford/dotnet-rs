# CI and Local Validation

When to run what locally is in [CONTRIBUTING](../CONTRIBUTING.md#run-the-project-checks).

The workflow YAML under `.github/workflows/` is the source of truth for what runs. This document
explains the structure and how to reproduce a job locally; it does not restate test lists or
counts.

## Test hierarchy and migration

CI has three layers. Each answers a different question, and a later layer does not replace an
earlier one.

| Layer | When it runs | What it covers |
|---|---|---|
| Fast core | Every push and PR to `main`/`master` | Source policy and doc lint, format, provenance lints, the Loom models, clippy and native tests over the shared feature matrix, the net11.0 runtime-async fixtures (`test-net11`), release-profile clippy (`clippy-release`), build-script probes, fixtures, and the library Miri jobs (`miri-value`, `miri-frame-blocks`, `miri-owner-retention`, `miri-runtime-memory`). The `fast-core` job aggregates them. |
| Selected deep | Push and PR, after `fast-core` succeeds, only for lanes `select-deep` chooses | VM Miri (`miri-cross-arena`, pointer controls) and `fuzz-corpus-replay`. The `deep-safety` job aggregates them. |
| Full sweep | `ci.yml` nightly cron and `workflow_dispatch` with `full: true`; the advisory workflows on their own schedules | Every deep lane, the pointer controls as singletons, plus the advisory Miri, fuzz and Valgrind workflows. |

`select-deep` runs `scripts/ci_select.py` over the changed paths (PR: `base...head`; push:
`before..head`) and publishes per-lane booleans, the fuzz target matrix, `pointer_mode` and a
reason for each lane in the job summary. The path families and crate dependency closures live in
that script; `scripts/tests/test_ci_select.py` recomputes the closures from the `Cargo.toml`
files and fails on drift.

### Selection and merge policy

- Ambiguity selects more. An unrecognized path, a missing base, a git error, an empty diff or a
  selector failure selects every lane (`mode=full`), and `select-deep` publishes full-sweep
  fallback outputs before running the selector.
- A deep job is skipped only when its lane output is explicitly `false`; a missing output runs it.
- `deep-safety` passes a lane that was not selected and is `skipped`; a selected lane must be
  `success`. If `fast-core` did not succeed, `deep-safety` reports the deep layer as not executed,
  which is distinct from a deep job that ran and failed.
- A zero-match filter, an unexpected ignore, a timeout or a failed setup fails the job. The
  guards in `scripts/ci_diagnostics.py`, `scripts/pointer_provenance.sh` and
  `scripts/miri_advisory.py` enforce exact pass counts.
- Full sweeps supplement selection. Do not defer an unsafe change's relevant deep lane to the
  nightly run.
- "Blocking" below means the job fails the workflow. Which checks are required for merging is a
  branch-protection setting.

## Workflows

| File | Trigger | Blocking | Purpose |
|---|---|---|---|
| `ci.yml` | push/PR to `main`/`master`; nightly 06:00 UTC full sweep; `workflow_dispatch` (`full`, default true) | Yes | Fast core and selected deep layers |
| `miri.yml` | daily 02:00 UTC; `workflow_dispatch` | No (except `advisory-discovery`, whose manifest guard can fail the run) | Advisory Miri: `dotnet-utils` suite, assembly and VM singleton manifest |
| `fuzz.yml` | daily 00:00 UTC; `workflow_dispatch` | No | Duration-based fuzz campaigns and crash minimization |
| `valgrind.yml` | daily 04:00 UTC; `workflow_dispatch` | No | Native leak and uninitialized-memory checks on curated integration tests |
| `self-hosted-probe.yml` | `workflow_dispatch` | No | One pointer batch on the self-hosted runner, reporting wall time and memory peak |

## Jobs and their sources of truth

| Job | Source of truth |
|---|---|
| `doc-lint` | Its steps in `ci.yml`: `xtask verify-slots`, the pointer, selector, aggregate, cross-arena manifest, build-invocation and profiling capture guard script tests, `pointer_provenance.sh verify-batches`, `scripts/check_doc_drift.sh`, and the intra-doc-link check |
| `matrix-definitions` | Emits `SHARED_FEATURE_MATRIX` for the `clippy` and `test` jobs |
| `format`, `clippy`, `test` | `cargo fmt`; `SHARED_FEATURE_MATRIX` in `xtask/src/main.rs` (`cargo run -p xtask -- matrix test-features`). The `test` job also runs native-effects and FieldType compile-fail doctests with diagnostic checking through `scripts/check_vm_effects_compile_fail.py` (the `field-types` mode selects FieldType) in no-features and multithreading, and the multithreading hang-probe filters listed in its YAML step. |
| `clippy-release` | No features and `multithreading` with `--release`, so code under `cfg(not(debug_assertions))` is linted |
| `provenance-lints` | `scripts/check_provenance_lints.sh` |
| `loom` | `crates/dotnet-vm/tests/loom_stw.rs`, `crates/dotnet-vm/tests/loom_workers.rs` and `crates/dotnet-runtime-memory/tests/loom_shared_tables.rs` |
| `build-script-regression` | `scripts/check_build_script_regressions.sh` |
| `build-fixtures` | `xtask fixtures` (output path and cache key) |
| `test-net11` | `crates/dotnet-cli/tests/fixtures_net11/` and `NET11_FIXTURE_LANE` in `crates/dotnet-build-tools/src/lib.rs`; the job builds the lane with `xtask fixtures build-net11` and runs the `net11_` tests in the multithreading and no-features builds. It is the only job with the 11.x SDK; elsewhere those tests are ignored |
| `miri-value`, `miri-frame-blocks`, `miri-owner-retention`, `miri-runtime-memory` | Selectors and `--require` counts in the job steps in `ci.yml` |
| `miri-cross-arena` | The job's `include` list in `ci.yml`; `scripts/tests/test_ci_cross_arena_manifest.py` checks it |
| `miri-pointer-batches`, `miri-pointer-controls` | `expected_controls` in `scripts/pointer_provenance.sh` (`bash scripts/pointer_provenance.sh list`) |
| `fuzz-corpus-replay` | Tracked corpora and `scripts/replay_fuzz_corpus.py`; see [FUZZING.md](FUZZING.md#blocking-corpus-regression) |
| `select-deep`, `fast-core`, `deep-safety` | `scripts/ci_select.py` and the aggregate steps in `ci.yml`; `scripts/tests/test_ci_aggregates.py` exercises them |
| `miri.yml` advisory shards | `scripts/miri_advisory_manifest.json`, driven by `scripts/miri_advisory.py` |
| `valgrind.yml` | The test list in its steps; `valgrind.supp` |

## Budgets

`timeout-minutes` values are caps sized from hosted samples, not expected runtimes. The Miri and
fuzz-replay jobs set `CI_DIAG_DEADLINE` to the job timeout minus three minutes so
diagnostics can still upload. Historical measurements are in git (see
[Where things are decided](../CONTRIBUTING.md#where-things-are-decided)); they are dated
observations, not runtime guarantees.

| Job | Timeout | Rationale |
|---|---|---|
| `select-deep`, `fast-core`, `deep-safety` | 5 min | Git diff and result aggregation only |
| `loom`, `clippy`, `miri-value`, `miri-frame-blocks`, `miri-owner-retention`, `fuzz-corpus-replay` | 15 min | Small library suites or `-runs=0` replays |
| `build-script-regression` | 20 min | Several clean builds |
| `miri-runtime-memory` | 20 min | Small library suite whose build graph runs the `dotnet-assemblies` build script; no hosted sample yet |
| `clippy-release` | 20 min | Release-profile workspace build per configuration |
| `provenance-lints` | 30 min | Whole-workspace builds per configuration |
| `test-net11` | 30 min | Two `dotnet-cli` test builds and 41 short fixtures |
| `test` | 45 min, test step 30 min | Whole-workspace build per configuration; multithreading test steps took 8–20 min on hosted runners for the same code (2026-12-17) |
| `miri-cross-arena` | 30 min library, 45 min VM and native bridge | Exact guarded singletons, 1800 s per VM or bridge invocation |
| `miri-pointer-controls` | 45 min | One VM Miri process per control |
| `miri-pointer-batches` | 60 min | One support-library parse plus one batch of controls in sequence |
| `miri.yml` `miri` | 30 min | The `dotnet-utils` suite |
| `miri.yml` advisory shards | 70 min | Cold-cache assembly and VM singletons |
| `miri.yml` `advisory-discovery`, `advisory-matrix` | 30 min, 5 min | Selection guard per configuration; matrix from the manifest |
| `valgrind.yml`, `self-hosted-probe.yml` | 30 min, 60 min | Curated Valgrind runs; one pointer batch plus compile |

## Blocking `miri-pointer-controls` lane

The pointer lane runs the enabled VM pointer controls under Miri in no-features and
multithreading configurations. It is not a full VM Miri suite.

- `pointer_mode=batched` (selected push/PR runs): `miri-pointer-batches` runs each batch as one
  Miri process that calls its controls in sequence and prints `batch-control ok <name>` lines.
  Batches are `pointer_provenance_tests::batches::batch_N`.
- `pointer_mode=singleton` (every full sweep, including selector fallback):
  `miri-pointer-controls` runs one Miri process per control shard.
- If a batch fails, the singleton jobs re-run to attribute it. The lane still fails: a batch
  failure with all singletons passing indicates an interaction between controls or a flake.

Batch membership is authored once, in the third column of `expected_controls` in
`scripts/pointer_provenance.sh`. `verify-batches` checks the Rust batch lists against it, and
`verify-controls` checks native discovery, so an `#[ignore]`d control fails before Miri runs.
The ignored probes are diagnostic-only and never run in CI.

## Running checks locally

### Toolchains and Miri flags

The stable toolchain is set in `rust-toolchain.toml`. Miri, fuzz targets and provenance lints use
the nightly pinned in the workflows, **`nightly-2026-12-29`**. The commands below and in
[FUZZING.md](FUZZING.md) use it through `$NIGHTLY`:

```bash
NIGHTLY=nightly-2026-12-29
rustup toolchain install "$NIGHTLY" --component miri
export MIRIFLAGS="-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks"
```

Every Miri job uses these flags. The isolated library transport and live-pointer offset controls
add `-Zmiri-strict-provenance`.

### `check.sh`

`./check.sh` defaults to `--fast` (`CHECK_FULL=1` or `--full` selects full mode). Both modes run
`xtask verify-slots`, build fixtures once, run clippy and `cargo nextest run` per feature
configuration.

- `--fast`: three configurations (no features, `multithreading`, `multithreading,validation-all`).
- `--full`: the whole shared feature matrix, plus the build-script probes and the
  `bench-instrumentation`, `heap-diagnostics`, `deadlock-diagnostics` and `profiler` guards. The
  `profiler` guard compiles the recorder and runs its unit tests; it does not record, because
  `DOTNET_RS_PROFILE` is unset.

Neither mode runs Miri, Loom, doc lint or fuzz replay, and neither selects by changed paths.
Run feature configurations sequentially, or give concurrent runs separate `CARGO_TARGET_DIR`
directories. CLI subprocess tests use Cargo's executable path; different feature builds sharing
that directory can replace the executable while another configuration is testing it.
In the fuzzing configuration, fixture cases that require native interop, including the
console-writing multicast, nested-filter, substring and weak-reference cases, are ignored because the fuzzing
sandbox denies P/Invoke.

### .NET boundary metadata

The test matrix uses the .NET 10 SDK and runtime for the VM, support library and fixtures. In the
Linux no-features job only, `scripts/fetch_dotnet11_boundary.sh` downloads the NuGet
`microsoft.netcore.app.runtime.linux-x64` 11.0.0 runtime pack, checks its pinned SHA-256, and
extracts the `runtimes/linux-x64/lib/net11.0/` DLLs into a separate directory. The two boundary
audits then check .NET 10 and .NET 11 metadata; their successful output identifies both directories
and versions. The support InternalCall audit and the fixtures of the test matrix remain on .NET 10, and no
.NET 11 host or SDK is installed or added to `PATH` there. The `test-net11` job is separate: it
installs the 11.x SDK and runs the `fixtures_net11/` programs.

To reproduce on Linux with .NET 10 selected by `DOTNET_ROOT` and `PATH`:

```bash
bash scripts/fetch_dotnet11_boundary.sh /tmp/dotnet-boundary-net11 # directory must be empty
export DOTNET_BOUNDARY_SECONDARY_DIR=/tmp/dotnet-boundary-net11
cargo nextest run -p dotnet-vm --lib --no-default-features --success-output immediate \
  -E 'test(registration_keys_resolve) | test(non_runnable_public_intrinsics_are_handled)'
```

The audits normally use only the framework selected by `find_dotnet_app_path`. If
`DOTNET_BOUNDARY_SECONDARY_DIR` is set (even to an empty value), it must name a readable DLL
set with .NET 11 assembly identities for CoreLib, System.Linq.Expressions and System.Text.Json;
missing or mismatched metadata fails the audit rather than falling back to an installed framework.
This metadata check does not establish second-major fixture parity.

### Miri

Reproduce a library job with its selector from `ci.yml`, for example:

```bash
cargo +"$NIGHTLY" miri test -p dotnet-value -- --test-threads=1
cargo +"$NIGHTLY" miri test -p dotnet-value --lib --no-default-features trace_tests:: -- --test-threads=1
cargo +"$NIGHTLY" miri test -p dotnet-vm-data --lib --no-default-features frame_alloc:: -- --test-threads=1
```

The [value tests](../crates/dotnet-value/src/trace_tests.rs) exercise writes beside traced
slots and managed field accesses, plus reference round trips through atomic storage.
For the VM paths, run these focused checks locally with the [Miri flags](#toolchains-and-miri-flags)
above. Repeat with `--no-default-features` after `--lib` to exercise single-threaded storage.

```bash
cargo +"$NIGHTLY" miri test -p dotnet-vm --lib static_reference_field_round_trip_and_trace -- --test-threads=1
cargo +"$NIGHTLY" miri test -p dotnet-vm --lib bulk_reference_copy_publishes_to_a_marked_destination -- --test-threads=1
```

The `miri-cross-arena` matrix runs exact singletons, one configuration per `include` row in `ci.yml`.
Rows of the `native-bridge` (`dotnet-vm-ops`), `vm-native` and `vm-teardown` (`dotnet-vm`) groups carry
their selector; the `library`, `vm-collection`, `vm-stress` and `vm-transfer` selectors are listed
in the job's "Execute guarded singletons" step. Each `vm-transfer` row runs the
`executor::shared_transfer_tests` singletons of one storage kind: two threads on the same bytes,
one through a byref and one through an integer address.

Reproduce one cross-arena row with its selector from the `miri-cross-arena` `include` list:

```bash
cargo +"$NIGHTLY" miri test -p dotnet-vm --lib --no-default-features --features multithreading \
  SELECTOR -- --exact --test-threads=1
```

Reproduce one advisory shard with the same guard as CI:

```bash
python3 scripts/miri_advisory.py execute --configuration no-features --shard V01
```

### Pointer lane

`scripts/pointer_provenance.sh` pins the toolchain and flags itself. Add `--dry-run` to print
commands without running Cargo.

```bash
bash scripts/pointer_provenance.sh list
bash scripts/pointer_provenance.sh verify-controls --configuration no-features
bash scripts/pointer_provenance.sh batch --configuration multithreading --batch 2
bash scripts/pointer_provenance.sh controls --configuration no-features --shard 1
```

Ignored probes run only through the diagnostic entrypoint, one probe per process. Native
diagnostics require explicit catalog permission; the remaining diagnostic-only probes use Miri.

```bash
bash scripts/pointer_provenance.sh diagnostic --configuration no-features --probe p12_ldsflda_convu_stind_static
```

### Loom

```bash
DOTNET_SKIP_BUILD=1 RUSTFLAGS="--cfg loom" \
  cargo nextest run -p dotnet-vm --test loom_stw --no-default-features
```

Loom is a rustc `cfg`, not a Cargo feature. The stop-the-world handoff scenarios are exhaustive at three
threads (the collector and two mutators); the other scenarios in `loom_stw` set their own thread and
preemption bounds.

The production worker registry is compiled verbatim into its own suite, using Loom threads,
completion mutex/condition variable and scheduler yields in place of OS operations. Its models
cover completion publication and waiting, stable indices and once-only handle reaping, abort and
finalization, empty-arena release against collection and shutdown, and shutdown under a modeled
collection-exclusion lock. Releasing guards preserve a stable terminal result if an unwind races
the transition. Each explores up to three threads and two preemptions, with a 20,000-branch limit
and no permutation or duration cutoff. Loom does not model timed waits; the completion model
provides a notification. The collection lock and retired-owner wake are protocol adapters, not a
model of gc-arena mark colors or the full executor.

```bash
DOTNET_SKIP_BUILD=1 RUSTFLAGS="--cfg loom" \
  cargo nextest run -p dotnet-vm --test loom_workers --no-default-features --features multithreading
DOTNET_SKIP_BUILD=1 RUSTFLAGS="--cfg loom" \
  cargo check -p dotnet-vm --features multithreading --all-targets
```

The production shared tables are driven by a separate suite:

```bash
DOTNET_SKIP_BUILD=1 RUSTFLAGS="--cfg loom" \
  cargo nextest run -p dotnet-runtime-memory --test loom_shared_tables --features multithreading
```

`loom_shared_tables.rs` runs the real `SharedGcHandles` (concurrent alloc/set/free, then
owner-partitioned `clear_dead` and tracing on two arenas, each on its own loom thread) and the
real `Finalizers` queue (`dotnet-vm/src/finalizers.rs`, compiled verbatim with `#[path]`) with a
finalizer-thread safepoint model: a worker parked mid-call keeps its claimed and pending objects
rooted through a stop-the-world collection. Both use a preemption bound of 3. Under
`cfg(loom)` the managed thread id and `RwLock` are loom-aware in `dotnet_utils::sync`, because
loom threads share one OS thread. The models avoid strings, whose global interner would outlive
one loom execution.

### Source policy and docs

```bash
cargo run -p xtask -- verify-slots
bash scripts/check_doc_drift.sh
DOTNET_SKIP_BUILD=1 RUSTDOCFLAGS="-D rustdoc::broken_intra_doc_links" cargo doc --no-deps --no-default-features
bash scripts/check_build_script_regressions.sh
for t in scripts/tests/test_*.py; do python3 "$t"; done
```

### Fixtures and build environment

```bash
cargo run -p xtask -- fixtures build             # writes .fixtures_hash next to the fixtures
DOTNET_USE_PREBUILT_FIXTURES=1 cargo nextest run
cargo run -p xtask -- fixtures build --output-dir /tmp/fx
DOTNET_FIXTURES_BASE=/tmp/fx DOTNET_USE_PREBUILT_FIXTURES=1 cargo nextest run
cargo run -p xtask -- fixtures output-dir [--profile P] [--target T]
cargo run -p xtask -- fixtures cache-key --profile debug
cargo run -p xtask -- fixtures build-net11      # only fixtures_net11/; needs a .NET 11 SDK
```

| Variable | Effect |
|---|---|
| `DOTNET_SKIP_BUILD=1` | `dotnet-assemblies` and `dotnet-cli` build scripts skip dotnet restore/build and use stub or metadata-only paths. Auto-enabled under `cargo clippy`. |
| `DOTNET_USE_PREBUILT_FIXTURES=1` | `dotnet-cli/build.rs` never builds fixtures. It validates `.fixtures_hash` and fails on stale or missing artifacts. Takes priority over the other variables. |
| `DOTNET_FIXTURES_BASE=/path` | Fixture artifacts live at this path instead of `target/<profile>/dotnet-fixtures`. |
| `DOTNET_REQUIRE_NET11_FIXTURES=1` | `dotnet-cli/build.rs` fails when the `fixtures_net11/` assemblies are missing or stale, where it would otherwise mark their tests ignored. |
| `DOTNET_TEST_FILTER=<substring>` | Generate fixture tests only for matching fixture paths. |
| `DOTNET_TEST_TIMEOUT_SECS` | Per-fixture-test timeout used by the integration tests. |
| `DOTNET_BOUNDARY_SECONDARY_DIR=/path` | Explicit .NET 11 runtime DLL directory for the registry and public intrinsic metadata audits only; invalid or incomplete input fails. |

### Valgrind

```bash
cargo test -p dotnet-cli --test integration_tests --no-run --no-default-features
BINARY=$(ls -t target/debug/deps/integration_tests-* | grep -v '\.d$' | head -1)
valgrind --suppressions=valgrind.supp --error-exitcode=1 --leak-check=full \
  --show-leak-kinds=all -s "$BINARY" --test-threads=1 --exact TEST
```

Take `TEST` and the feature legs from `valgrind.yml`.

### Hosted runs

Dispatch only when authorized: `gh workflow run ci.yml --ref "$BRANCH"` (likewise `miri.yml`,
`fuzz.yml`, `valgrind.yml`). `gh run rerun RUN --job JOB` repeats a job on that run's original
SHA. A new push to the same ref cancels the older `ci.yml` run. Advisory success alone does not
show that tests ran; check the job logs.

## Policy notes

### Strict provenance

The isolated cross-arena transport and live-pointer offset controls run with
`-Zmiri-strict-provenance`. The VM still exposes and reconstructs provenance for unmanaged addresses. The
`provenance-lints` job makes every such cast explicit (`expose_provenance` /
`with_exposed_provenance*`); it is a source-level check, not Miri evidence.

### `valgrind.supp`

Suppress only false positives whose allocation stack originates outside `dotnet-rs` crates (Rust
runtime, test harness, external dependencies). Never suppress a leak that originates in a
`dotnet-rs` crate. Run with `-s`, inspect the stack, and give each suppression a comment naming
its source.

### Self-hosted runners

`miri-cross-arena`, `miri-pointer-batches` and `miri-pointer-controls` in `ci.yml`, and
`advisory-discovery` and `advisory-shards` in `miri.yml`, select the labels
`[self-hosted, linux, x64, miri]` only when all of these hold:

- the repository is `nickbclifford/dotnet-rs`;
- the ref is `main` or `master`;
- the event is `push`, `schedule` or `workflow_dispatch`;
- `vars.SELF_HOSTED_MIRI == 'on'`.

Otherwise the job runs on `ubuntu-latest`. The routing expression only schedules jobs. The runner's
own admission gate rejects PR and feature-branch jobs. Self-hosted jobs skip toolchain, cache and
setup steps. A `dotnet-rs-check-pins` step fails the job if the image's pinned toolchains differ
from the checkout. Budgets stay sized for hosted runners, and `CI_DIAG_CACHE` records the runner
so self-hosted timings are not mixed with hosted samples. The host and image live in the separate
`dotnet-rs-runner` repository.

## See also

- [Validation Features](VALIDATION_FEATURES.md)
- [Fuzzing](FUZZING.md)
- [Benchmark Workflow](BENCHMARK_WORKFLOW.md)
