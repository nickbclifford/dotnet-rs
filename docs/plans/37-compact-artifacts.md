# Compact benchmark and profiling artifacts

**Status:** Complete apart from the [build-tree options](#build-tree-options-for-the-maintainer),
which are recorded for the maintainer and not planned. Steps 1 to 5 were committed in 2a4e06f9
(2026-12-14); CI has not yet run the script tests. Every [done-when](#done-when) check passes
locally: both test files pass under Python 3.12, with and without `zstd` on `PATH`. A real perf
capture of `json` packed from 182 MiB to 21.6 MiB and a VM capture from 2.7 MiB to 194 KiB. Both
verified, unpacked to their recorded digests and repacked byte for byte. The packed perf recording
replayed to identical `perf.script` and `stacks.folded`, and both Firefox files loaded in Firefox
Profiler. A two-case `bench.fish` run and a resume over a packed root also completed.
[Step 6](#6-plan-36-closeout-baseline) packed plan 36's closeout records.

**Outcome:** Trace and baseline directories keep every result at a fraction of today's size, and
`/tmp` (tmpfs, RAM) holds only compressed intermediates. A packed directory states, in one
manifest, which file holds each original and its SHA-256.

## Problem

Each `profile_perf.sh` perf capture wrote two text dumps that made up 97% of its directory. The
measurements below come from the 2026-11-18 plan 30 preflight capture (`end_to_end`, 3997 Hz),
which has since been deleted:

| File | Size | gzip -6 | zstd -3 | zstd -19 |
|---|---|---|---|---|
| `perf.inline.script` | 435 MB | 46× | 203× (2.1 MB) | 322× |
| `perf.script` | 191 MB | 53× | 126× (1.5 MB) | 170× |
| `perf.data` | 16.3 MB | 13× | 14× | 18× |
| `stacks.folded` | 6.5 MB | 51× | 81× | 130× |

`perf.inline.script` existed only to feed `inferno-collapse-perf` and the time-slice check.
During post-processing `resolve_perf_syms.py` spooled each pass to an uncompressed temporary file
in `$TMPDIR`. `PROFILE_PERF_INLINE_JOBS=4` also wrote four uncompressed slices there. On this
host `/tmp` is tmpfs, so that was about 1 GB of RAM per capture.

Nothing removed old results either. Before this plan, 8.6 GB of plan 30 archives sat in
`~/.cache` and 1.6 GB in `.refactor-orchestrator`, where nothing listed them.

## Decisions

- **No trained zstd dictionary.** Each set below was trained on half its files and tested on the
  other half:

  | Set | Per-file zstd -3 | With dictionary | Whole set as one stream |
  |---|---|---|---|
  | VM captures (43 fixtures, 50–770 KB) | 4.8× | 5.1× | 5.1× |
  | Same at -19 | 6.4× | 7.3× | 7.7× |
  | Criterion files (288, median 780 B, 1.6 MB total) | 2.3× | 2.1× | 8.3× |

  A dictionary only pays when many small, similar files must stay individually compressed. The
  large files already compress 100–300× without one. The small ones either total almost nothing
  or gain less than archiving the set as one stream.
- **No custom codec.** zstd -3 already removes 99.2% of `perf.script`, and what remains is smaller
  than `perf.data`.
- **zstd level 12 by default.** On the 191 MB `perf.script`, with `-T0`:

  | Level | Size | Time |
  |---|---|---|
  | 3 | 1484 KiB | 33 ms |
  | 9 | 1142 KiB | 53 ms |
  | 12 | 1097 KiB | 75 ms |
  | 15 | 1065 KiB | 212 ms |
  | 19 | 1098 KiB | 1073 ms |
  | gzip -6 | 3529 KiB | 294 ms |

- **gzip for files Firefox Profiler opens.** On 2026-12-14 profiler.firefox.com loaded a gzipped
  `perf.script` (75,206 samples) and a gzipped `dnprof firefox` export, both from "Load a profile
  from file". Firefox Profiler does not decode zstd, so `perf.script` and `*.firefox.json` are
  gzipped: about 3× larger than zstd, but they still load directly.
- **`perf.data` stays as recorded.** `recording.json` hashes it, and replay verifies that hash.
  `perf record -z` compresses it at record time instead, when `perf version --build-options`
  reports zstd. A 3 s `json` capture went from 1.47 MB to 0.29 MB. `perf script` decoded every
  sample, and the build IDs and per-DSO frame counts matched an uncompressed capture.
- **Criterion homes are archived whole.** A retained Criterion directory becomes one `.tar.zst`
  (8.3× against 2.3× per file, and one file instead of hundreds). Live homes that Criterion
  compares against are never packed.
- **The manifest records storage, not provenance.** `command.txt`, `recording.json` and
  `processed.json` keep the logical names (`perf.script`, `capture.json`). `processed.json`
  digests the outputs before they are packed, so it is the same whether or not a directory is
  packed later. `artifacts.json` maps each logical name to the file that now holds it.

## 1. `scripts/pack_artifacts.py`

A stdlib-only tool. Python 3.12 is supported because CI runs it on the runner's system
interpreter, so it cannot use `compression.zstd`. It prefers the `zstd` CLI and falls back to
gzip.

- `pack DIR…` compresses each directory in place by an ordered rule table:

  | Rule | Files | Stored as |
  |---|---|---|
  | `raw-perf-recording` | `perf.data` | unchanged |
  | `index` | `recording.json`, `processed.json`, `command.txt`, `artifacts.json`, `*.tsv` | unchanged |
  | `browser` | `*.svg`, `*.html` | unchanged |
  | `report` | `quality.txt`, `summary.txt`, `*.summary.txt` | unchanged |
  | `compressed` | `*.gz`, `*.zst`, `*.xz` and other compressed formats | unchanged |
  | `firefox-profiler` | `perf.script`, `*.firefox.json` (at least 64 KiB) | gzip |
  | `criterion-home` | directories named `criterion`, `criterion.*` or `criterion-*` | one tar, zstd |
  | `large` | any other file of at least 64 KiB | zstd |
  | `small` | any other file | unchanged |

  It keeps an original until its stored copy decodes to the same SHA-256. A subdirectory with its
  own `artifacts.json` is a separate unit and is skipped. Running `pack` again changes nothing.
- `verify DIR…` decodes every stored copy in every manifest under DIR and checks it against the
  recorded size and SHA-256.
- `unpack DIR [NAME…]` restores the originals.
- `locate DIR NAME` prints the file that holds NAME now.
- `inventory [ROOT…]` lists each directory under the evidence roots (default
  `target/perf-traces`), with its size, its newest change and the bytes `pack` would compress.

## 2. Stream and compress the perf pipeline

In `profile_perf.sh`:

- Pipe the inline-expanded pass straight into the collapse tool. Skip it entirely when no collapse
  tool is installed.
- Have `resolve_perf_syms.py --header-digest` record the count and SHA-256 of the sample headers
  in each pass. The four-slice mode compares the two digests where it previously compared two
  files. On a mismatch it retries sequentially, and if that also fails it collapses the physical
  stacks.
- Compress the slice files in `$TMPDIR`. The resolver spools its input through gzip level 1.
- Record with `perf record -z` when perf supports it.
- Pack the run directory at the end of every backend, after `processed.json`. `--no-pack` keeps the
  files plain. `perf_recording.py verify` reads retained symbols through the manifest, so it can
  replay a packed recording.

## 3. `dnprof` reads compressed captures

`Loaded::read` detects the zstd and gzip magic bytes and decodes the capture with `ruzstd` or
`flate2`. Both were already in the dependency graph through `object`. Like `zstd -d` and
`gzip -d`, it reads every frame or member of a concatenated stream, skips zstd skippable frames
and checks each zstd frame's content checksum; ruzstd's `StreamingDecoder` stops after the first
frame and does not check. The default output name strips `.json.zst` and `.json.gz`, so
`dnprof firefox capture.json.zst` writes `capture.firefox.json`.

## 4. `bench.fish` packs its corpus

Each case runs `profile_perf.sh --no-pack`, because `bench.fish` itself still writes
`workflow.log` into the case directory. `bench.fish` packs the case once the case ends. With
`--standard-baseline`, the previous `target/criterion` moves into the corpus as
`criterion.pre-baseline-<time>`, and the final pack archives it. `--resume` first unpacks the corpus root,
because a resumed run rewrites the root's files and packing refuses an original that differs
from its stored copy. `--no-pack` keeps everything plain.

## 5. Documentation

Update the [benchmark workflow](../BENCHMARK_WORKFLOW.md) sections on trace artifacts and on
`bench.fish`. Document packing, inventory and how to regenerate each derived file.

## 6. Plan 36 closeout baseline

The complete benchmark baseline and the VM-profiler run over every relevant fixture both use these
tools. Each run's Criterion home is archived after its estimates are summarized. The records live
under `target/perf-traces/36/`.

**Results (2026-12-15).** The baseline's 242 Criterion homes packed from 7.1 MiB to 237 KiB; the
baseline directory is 140 MB, 133 MB of it the benchmark binaries kept for A/B runs. The 47 VM
captures packed from 1,701 MiB to 165 MiB, plus 116 MiB of flamegraph SVGs that the `browser`
rule keeps as they are. One rule was added: a cold-start run writes a summary per process and a
`quality.txt` with a line per process (126 KiB in one case), which the size floor had sent to
zstd, so the `report` rule keeps `quality.txt`, `summary.txt` and `*.summary.txt` readable with
`cat`. `profile_perf.sh` now also reports the per-process Firefox profiles of such a run. The
[closeout review](evidence/36-closeout-review.md) describes the records.

## Build-tree options for the maintainer

`target` was 63 GB on 2026-12-14. `target/debug` held 47 GB of it:

- 27 GB of incremental sessions;
- 12.5 GB of test and binary executables;
- 5 GB of rlibs.

More than 95% of it had been written in the previous 24 hours by the `check.sh` feature matrix.
Garbage collection would therefore reclaim little, and rustc reads these files directly, so they
cannot be compressed in place.

A from-scratch `dotnet-vm` unit-test build, without incremental compilation:

| Debuginfo | Deps | Test binary | Build time |
|---|---|---|---|
| `full` (current) | 608 MB | 143 MB | 13 s |
| `line-tables-only` | 415 MB | 66 MB | 12 s |
| `full` with linker `--compress-debug-sections=zlib` | 493 MB | 65 MB | 16 s |

None of these is planned. Each is a maintainer decision:

- **`line-tables-only` for dev and test builds**, or for dependencies only. It removes local
  variable information from debuggers.
- **zlib debug-section compression.** Rust 1.95 std panic backtraces lose `file:line` with
  zstd-compressed sections but keep it with zlib, so test builds would have to use zlib.
- **`-p:UseAppHost=false` for fixture builds.** Each fixture directory carries an identical 98 KB
  `SingleFile` apphost that nothing runs, 446 copies per fixture cache.
- **A btrfs volume mounted with `compress=zstd:1` for `target`.** Compressing 128 KiB extents the
  way btrfs does gives an estimated 3.4× for a test binary, 5.0× for an rlib and 3.3× for an
  incremental session.
- **Delete `target/loom-35-park`** (2.8 GB), the lane of the finished plan 35.

## Done when

- `python3 scripts/tests/test_pack_artifacts.py` and `python3 scripts/tests/test_profile_perf.py`
  pass in CI's doc-lint job, with and without the `zstd` CLI.
- A real perf capture and a real VM capture each pack, verify and unpack to byte-identical
  originals, and the packed `perf.script.gz` and `capture.firefox.json.gz` open in Firefox
  Profiler.
- A packed recording replays through `profile_perf.sh process`.
- `cargo test -p dotnet-profiler-cli` covers reading zstd and gzip captures.
