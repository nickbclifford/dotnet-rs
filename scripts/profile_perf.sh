#!/usr/bin/env bash

# Capture Linux perf traces for focused fixture or benchmark runs.
#
# The script builds the relevant Cargo target first, then profiles the produced
# test/bench executable directly so build work does not pollute perf.data.

set -euo pipefail

MODE=""
NAME=""
BENCH_TARGET="end_to_end"
BENCH_TARGET_SET=0
OUTPUT_DIR=""
FREQUENCY="3997"
# `perf record` defaults to cycles, but carrying it explicitly lets each trace state exactly
# which CPU event produced its weights and makes precise-event captures reproducible.
PERF_EVENT="cycles"
# Call-graph mode: "fp" (default) or "dwarf[,size]".
#
# fp:   reliable at any kernel.perf_event_mlock_kb setting because frame-pointer
#       unwinding requires no auxiliary locked memory.  All Rust code is compiled
#       with -Cforce-frame-pointers=yes so our frames unwind cleanly.  The gap:
#       system libraries (libc, ld.so) are shipped WITHOUT frame pointers, so when
#       a sample's leaf is inside libc the unwind STOPS at the libc boundary and
#       loses the Rust callers above it (you lose "who called malloc").  Use dwarf
#       when allocator attribution matters.  Remaining "[unknown] ([unknown])"
#       frames with ffffffffa… addresses are PMU interrupt-skid artefacts (the
#       hardware fires the counter during a user→kernel transition); they require
#       PEBS and cannot be resolved with any call-graph flag.
#
# NOTE on libc *symbol names* (a separate axis from unwinding): libc's internal
#      functions (_int_malloc, __memmove_avx512_unaligned_erms, …) live only in
#      the debuginfo .symtab, not the stripped on-disk .dynsym.  perf never pulls
#      those names from debuginfod — NOT in `perf script` and NOT even in `perf
#      report` — so they print as "[unknown]" or a raw offset regardless of call
#      graph mode.  resolve_perf_syms.py (run in postprocess) closes that gap with
#      +dsoff + addr2line against the debuginfod-cached debug file.
#
# dwarf: walks DWARF .eh_frame/.debug_frame instead of frame pointers, so it
#        unwinds cleanly through libc and keeps the allocator's Rust callers.
#        Requires kernel.perf_event_mlock_kb ≥ 8192 (default is 516).
#        One-time setup (persists until next boot):
#          sudo sysctl kernel.perf_event_mlock_kb=65536
#        Or permanently via /etc/sysctl.d/99-perf.conf:
#          kernel.perf_event_mlock_kb = 65536
#        dwarf,8192 captures 8 KiB of user stack per sample — enough for
#        ~250 frames at 32 bytes/frame, well above dotnet-rs stack depth.
#        dwarf,16384 is an option for deeply recursive test cases.
#
# auto: (set below) picks fp — dense and overflow-free, with libc leaf names recovered in
#       post-processing.  dwarf is opt-in (--call-graph dwarf,8192) for callchains through libc.
CALL_GRAPH="auto"
CARGO_PROFILE=""
FEATURES=""
NO_DEFAULT_FEATURES=0
SAMPLE_SIZE="30"
# Whether --frequency / --sample-size were given: the vm backend has its own defaults for both.
FREQUENCY_SET=0
SAMPLE_SIZE_SET=0
# Seconds of Criterion's profiling loop (`--profile-time`: no analysis, no saved results) instead
# of a measured --sample-size run.  Bench mode only; the vm backend defaults to 10.
PROFILE_TIME=""
# vm backend: mean bytes between allocation samples (DOTNET_RS_PROFILE_ALLOC_BYTES).
ALLOC_BYTES=""
# vm backend: the profiler lane's own target directory.  Its feature set and RUSTFLAGS would
# otherwise invalidate the default build, and its Criterion output stays apart from unprofiled
# results (CRITERION_HOME is set under it).
VM_TARGET_DIR="target/vm-profiler"
# vm backend: the dnprof executable built for this run.
DNPROF=""
PREWARM=1
# Capture backend: "auto" (default), "perf", "samply", or "vm".
#   samply: frame-pointer sampling profiler with a native Firefox Profiler backend.  The build
#           sets -Cforce-frame-pointers=yes, so it unwinds the full stack cheaply at every
#           sample — far denser captures than perf's throttled DWARF path, with near-zero empty
#           stacks, and it symbolicates libc/system libs via debuginfod itself.  Needs
#           kernel.perf_event_paranoid <= 1.
#   perf:   perf record → perf script → resolve_perf_syms.py → inferno.  Works at paranoid 2;
#           produces a self-contained perf.script text dump and a perf.data for other tools.
#   vm:     the VM's own profiler (docs/plans/36-vm-profiler.md): guest call stacks with the Rust
#           frames under them, VM activities, allocation samples, and cache-miss and type-load
#           events.  Builds with the `profiler` feature in its own target directory, records
#           through DOTNET_RS_PROFILE, and exports with dnprof.  Needs no perf permissions.
# auto picks samply when it is installed and paranoid allows it, else perf.  It never picks vm.
BACKEND="auto"
EXTRA_ARGS=()
RECORD_ONLY=0
# Pack the run directory when the capture ends (scripts/pack_artifacts.py); --no-pack keeps every
# file plain, for a driver that writes into the directory after this script returns.
PACK=1
# `perf record -z` when perf supports it (perf backend; set by run_perf).
PERF_COMPRESSION=()
# --list [<filter>]: print the selectable fixtures or Criterion cases and exit.
LIST=0
LIST_FILTER=""
RECORDING_MANIFEST=""
PERF_DATA=""
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
# Fixture sources.  dotnet-cli's build.rs turns <category>/<name>.cs into the generated test
# integration_tests_impl::fixtures::<category>_<name>.
FIXTURE_DIR="$SCRIPT_DIR/../crates/dotnet-cli/tests/fixtures"

print_usage() {
  cat <<USAGE
Usage:
  $0 fixture [options] [-- <extra libtest args>]
  $0 bench [options] [-- <extra Criterion args>]
  $0 fixture|bench --list [<filter>] [--bench-target <target>]
  $0 process --manifest <recording.json> --output-dir <fresh-directory>

Modes:
  fixture                 Profile a generated dotnet-cli integration fixture test.
  bench                   Profile a dotnet-benchmarks Criterion case.

Common options:
  --name <name>           Fixture: a substring of exactly one fixture's name, or <category>/<name>
                          for an exact fixture. Bench: the Criterion case filter.
                          (default: system_text_json for fixture, json for bench)
  --list [<filter>]       Print the fixtures as <category>/<name> (read from the source tree, no
                          build) or the bench target's Criterion cases (builds the target), only
                          those containing <filter> if given, and exit
  --bench-target <target> Cargo bench target, bench mode only (default: end_to_end)
  --output-dir <path>     Output directory (default: target/perf-traces/bench-<target>-<name>/<timestamp> for bench)
                          Fixture default: target/perf-traces/fixture-<name>/<timestamp>
  --frequency <hz>        Sampling frequency for perf or samply (default: 3997); for vm, CPU-time
                          samples per second per thread (default: 1000, the kernel tick caps it)
  --event <event>         perf sampling event (default: cycles; perf backend only)
  --call-graph <mode>     perf call graph mode (default: fp; perf backend only)
  --features <features>   Cargo features to enable
  --no-default-features   Disable Cargo default features
  --profile <profile>     Cargo profile (default: profiling — full debug info + bench-fat opts)
  --sample-size <n>       Criterion sample size for bench mode (default: 30)
  --profile-time <s>      Bench mode: run Criterion's profiling loop for about <s> seconds (no
                          analysis, no saved results) instead of a --sample-size measurement.
                          Default for --backend vm: 10
  --backend <name>        Capture backend: auto (default), perf, samply, or vm. auto prefers
                          samply (denser, fully-symbolicated, native Firefox Profiler) when
                          it is installed and kernel.perf_event_paranoid <= 1, else perf.
                          vm uses the VM's own profiler: guest stacks with Rust frames,
                          activities, allocations and cache misses (never chosen by auto)
  --alloc-bytes <n>       vm only: mean bytes between allocation samples (default: 16384; 0 off)
  --record-only           Record perf.data and recording.json without processing (perf only)
  --no-pack               Leave the run directory unpacked. By default scripts/pack_artifacts.py
                          compresses it when the capture ends: perf.script and *.firefox.json
                          become .gz (Firefox Profiler opens them), other large files .zst, and
                          artifacts.json records each original's SHA-256
  --manifest <path>       Completed recording manifest for process mode
  --no-prewarm            Skip the untraced warm-up run (which builds the fixture DLL and
                          warms caches OUTSIDE the trace; without it, a first-time dotnet
                          build subprocess pollutes the capture — usually keep it on)
  --extra-args [--] ...   Forward remaining args to the test/bench executable
  -h, --help              Show this message

Examples:
  $0 fixture --name system_text_json
  $0 bench --name json --sample-size 30
  $0 bench --name json -- --measurement-time 5
  $0 bench --bench-target metadata_load --name load_corlib/lazy -- --exact
  $0 bench --backend vm --name ef_inmemory --profile-time 12 -- --exact
USAGE
}

fail() {
  echo "error: $*" >&2
  exit 1
}

append_rustflag() {
  local current="$1"
  local extra="$2"
  if [[ -n "$current" ]]; then
    printf '%s %s' "$current" "$extra"
  else
    printf '%s' "$extra"
  fi
}

parse_args() {
  [[ $# -gt 0 ]] || {
    print_usage >&2
    exit 2
  }

  MODE="$1"
  shift
  case "$MODE" in
    fixture|bench|process) ;;
    -h|--help)
      print_usage
      exit 0
      ;;
    *)
      fail "unknown mode: $MODE"
      ;;
  esac

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --record-only)
        RECORD_ONLY=1
        shift
        ;;
      --no-pack)
        PACK=0
        shift
        ;;
      --manifest)
        [[ $# -ge 2 && -n "$2" ]] || fail "--manifest requires a path"
        RECORDING_MANIFEST="$2"
        shift 2
        ;;
      --name|--case)
        NAME="$2"
        shift 2
        ;;
      --list)
        LIST=1
        if [[ $# -ge 2 && "$2" != -* ]]; then
          LIST_FILTER="$2"
          shift
        fi
        shift
        ;;
      --bench-target)
        [[ $# -ge 2 && -n "$2" && "$2" != -* ]] || fail "--bench-target requires a target name"
        BENCH_TARGET="$2"
        BENCH_TARGET_SET=1
        shift 2
        ;;
      --output-dir)
        OUTPUT_DIR="$2"
        shift 2
        ;;
      --frequency)
        FREQUENCY="$2"
        FREQUENCY_SET=1
        shift 2
        ;;
      --event)
        PERF_EVENT="$2"
        shift 2
        ;;
      --call-graph)
        CALL_GRAPH="$2"
        shift 2
        ;;
      --features)
        FEATURES="$2"
        shift 2
        ;;
      --no-default-features)
        NO_DEFAULT_FEATURES=1
        shift
        ;;
      --profile)
        CARGO_PROFILE="$2"
        shift 2
        ;;
      --sample-size)
        SAMPLE_SIZE="$2"
        SAMPLE_SIZE_SET=1
        shift 2
        ;;
      --profile-time)
        PROFILE_TIME="$2"
        shift 2
        ;;
      --alloc-bytes)
        ALLOC_BYTES="$2"
        shift 2
        ;;
      --backend)
        BACKEND="$2"
        shift 2
        ;;
      --no-prewarm)
        PREWARM=0
        shift
        ;;
      --extra-args)
        shift
        if [[ $# -gt 0 && "$1" == "--" ]]; then
          shift
        fi
        EXTRA_ARGS=("$@")
        break
        ;;
      --)
        shift
        EXTRA_ARGS=("$@")
        break
        ;;
      -h|--help)
        print_usage
        exit 0
        ;;
      *)
        fail "unknown option: $1"
        ;;
    esac
  done

  if [[ "$BENCH_TARGET_SET" -eq 1 && "$MODE" != "bench" ]]; then
    fail "--bench-target is only valid in bench mode"
  fi
  if [[ ! "$BENCH_TARGET" =~ ^[a-zA-Z0-9_][a-zA-Z0-9_-]*$ ]]; then
    fail "invalid bench target: $BENCH_TARGET"
  fi
}

cargo_feature_args() {
  if [[ "$NO_DEFAULT_FEATURES" -eq 1 ]]; then
    printf '%s\n' "--no-default-features"
  fi
  if [[ -n "$FEATURES" ]]; then
    printf '%s\n' "--features"
    printf '%s\n' "$FEATURES"
  fi
}

ensure_tools() {
  command -v cargo >/dev/null 2>&1 || fail "cargo not found on PATH"
  if [[ "$PACK" -eq 1 ]]; then
    command -v python3 >/dev/null 2>&1 || fail "python3 is required to pack the run directory (or pass --no-pack)"
  fi
  if [[ "$MODE" == "bench" ]]; then
    command -v python3 >/dev/null 2>&1 || fail "python3 is required to select a Cargo bench artifact"
  fi
  if [[ "$BACKEND" == "samply" ]]; then
    command -v samply >/dev/null 2>&1 || fail "samply not found on PATH (cargo install samply)"
  elif [[ "$BACKEND" == "vm" ]]; then
    # The recorder is compiled into the workload and dnprof is built from the workspace.
    :
  else
    command -v perf >/dev/null 2>&1 || fail "perf not found on PATH"
    command -v python3 >/dev/null 2>&1 || fail "python3 is required for recording manifests"
    command -v readelf >/dev/null 2>&1 || fail "readelf is required to verify symbol build IDs"
  fi
}

make_run_dir() {
  local label="$1"
  if [[ -z "$OUTPUT_DIR" ]]; then
    local stamp
    stamp="$(date +%Y%m%d-%H%M%S)"
    OUTPUT_DIR="target/perf-traces/${MODE}-${label}/${stamp}"
  fi
  mkdir -p "$OUTPUT_DIR"
}

extract_executable() {
  local json_file="$1"
  local pattern="$2"
  sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' "$json_file" | grep "$pattern" | tail -n 1
}

# Cargo can emit artifacts for dependencies and other targets with similar filenames.
# Select the single executable identified by the requested package and bench target.
extract_bench_executable() {
  python3 - "$1" "$2" <<'PYCODE'
import json
import sys

path, target = sys.argv[1:]
matches = set()
with open(path, encoding="utf-8") as stream:
    for line in stream:
        message = json.loads(line)
        package = message.get("package_id", "")
        info = message.get("target", {})
        if (message.get("reason") == "compiler-artifact"
                and (package.split("#", 1)[0].rstrip("/").endswith("/dotnet-benchmarks")
                     or package.rsplit("#", 1)[-1].startswith("dotnet-benchmarks@")
                     or package.startswith("dotnet-benchmarks "))
                and info.get("name") == target and "bench" in info.get("kind", [])
                and message.get("executable")):
            matches.add(message["executable"])
if len(matches) != 1:
    sys.exit(f"expected one executable for bench target {target}, found {len(matches)}")
print(matches.pop())
PYCODE
}

write_metadata() {
  local exe="$1"
  local target_name="$2"
  local metadata="$OUTPUT_DIR/command.txt"
  local profiler_artifact
  local raw_artifact
  local recorder_version
  local perf_paranoid="<unavailable>"
  local perf_mlock_kb="<unavailable>"
  local perf_max_sample_rate="<unavailable>"
  local cpu_model="<unavailable>"
  local perf_event="<not applicable>"
  local call_graph="<not applicable>"

  if [[ "$BACKEND" == "perf" ]]; then
    raw_artifact="perf.data"
    profiler_artifact="perf.script"
    recorder_version="$(perf --version 2>&1 || true)"
    perf_event="$PERF_EVENT"
    call_graph="$CALL_GRAPH"
  elif [[ "$BACKEND" == "vm" ]]; then
    # One capture per recording process; several are kept as capture-<pid>.json.
    raw_artifact="capture.json"
    profiler_artifact="capture.firefox.json"
    recorder_version="dotnet-profiler at $(source_revision)"
  else
    raw_artifact="profile.json.gz"
    profiler_artifact="profile.json.gz"
    recorder_version="$(samply --version 2>&1 || true)"
  fi
  [[ -r /proc/sys/kernel/perf_event_paranoid ]] && perf_paranoid="$(< /proc/sys/kernel/perf_event_paranoid)"
  [[ -r /proc/sys/kernel/perf_event_mlock_kb ]] && perf_mlock_kb="$(< /proc/sys/kernel/perf_event_mlock_kb)"
  [[ -r /proc/sys/kernel/perf_event_max_sample_rate ]] && perf_max_sample_rate="$(< /proc/sys/kernel/perf_event_max_sample_rate)"
  if [[ -r /proc/cpuinfo ]]; then
    cpu_model="$(awk -F '[[:space:]]*: ' '$1 == "model name" { print $2; exit }' /proc/cpuinfo 2>/dev/null || true)"
    [[ -n "$cpu_model" ]] || cpu_model="<unavailable>"
  fi

  {
    echo "format: dotnet-rs trace metadata v1"
    echo "mode: $MODE"
    echo "name: $target_name"
    if [[ "$MODE" == "bench" ]]; then
      echo "bench_target: $BENCH_TARGET"
    fi
    echo "executable: $exe"
    echo "backend: $BACKEND"
    echo "recorder_version: ${recorder_version:-<unavailable>}"
    echo "raw_artifact: $raw_artifact"
    echo "firefox_profiler_artifact: $profiler_artifact"
    echo "recorder_log: record.log"
    echo "frequency: $FREQUENCY"
    echo "perf_event: $perf_event"
    echo "call_graph: $call_graph"
    if [[ "$BACKEND" == "perf" ]]; then
      echo "callchain_scope: user (--user-callchains)"
      echo "perf_data_compression: ${PERF_COMPRESSION[*]:-<none>}"
    fi
    echo "features: ${FEATURES:-<default>}"
    echo "no_default_features: $NO_DEFAULT_FEATURES"
    echo "cargo_profile: ${CARGO_PROFILE:-<default>}"
    echo "rustflags: $(append_rustflag "${RUSTFLAGS:-}" "-Cforce-frame-pointers=yes")"
    echo "extra_args: ${EXTRA_ARGS[*]:-<none>}"
    echo "kernel: $(uname -srmo)"
    echo "cpu_model: $cpu_model"
    echo "kernel.perf_event_paranoid: $perf_paranoid"
    echo "kernel.perf_event_mlock_kb: $perf_mlock_kb"
    echo "kernel.perf_event_max_sample_rate: $perf_max_sample_rate"
    if [[ "$BACKEND" == "vm" ]]; then
      echo "profile_time: ${PROFILE_TIME:-<none>}"
      echo "alloc_interval_bytes: ${ALLOC_BYTES:-${DOTNET_RS_PROFILE_ALLOC_BYTES:-<default>}}"
      echo "sample_cap_seconds: ${DOTNET_RS_PROFILE_SECONDS:-<default>}"
      echo "cargo_target_dir: $CARGO_TARGET_DIR"
      echo "criterion_home: $CRITERION_HOME"
      echo "dnprof: $DNPROF"
    fi
  } > "$metadata"
}

# The workspace commit the recorder was built from, marked dirty when tracked files differ from it:
# the capture itself does not record it.
source_revision() {
  local revision
  revision="$(git -C "$SCRIPT_DIR" rev-parse HEAD 2>/dev/null)" || {
    echo "<unavailable>"
    return
  }
  if [[ -n "$(git -C "$SCRIPT_DIR" status --porcelain --untracked-files=no 2>/dev/null)" ]]; then
    revision+="-dirty"
  fi
  echo "$revision"
}

# Emit `perf script` for $1 (perf.data) with the fields we need, falling back gracefully on
# older perf that lacks `+dsoff`.  Remaining args (e.g. --no-inline) are forwarded.
#  +pid    — the pid field the Firefox Profiler importer requires.
#  +dsoff  — each frame's DSO-relative offset, so resolve_perf_syms.py can recover stripped
#            system-library symbol names (libc/ld.so internals) from debuginfod.  perf itself
#            never pulls those names from debuginfod — not in `perf script` and not even in
#            `perf report` — so without this they stay `[unknown]`.
emit_perf_script() {
  local data="$1"
  shift
  DEBUGINFOD_URLS="${DEBUGINFOD_URLS-https://debuginfod.archlinux.org}" \
    perf script -i "$data" -F +pid,+dsoff "$@" 2>> "$OUTPUT_DIR/perf-script.stderr" && return 0
  DEBUGINFOD_URLS="${DEBUGINFOD_URLS-https://debuginfod.archlinux.org}" \
    perf script -i "$data" -F +pid "$@" 2>> "$OUTPUT_DIR/perf-script.stderr"
}

# Compress a stream for a temporary file in $TMPDIR (often tmpfs, so RAM), and read such files
# back in order.  zstd when installed, else gzip; level 1 either way, since the files are
# short-lived.
spool_compress() {
  if command -v zstd >/dev/null 2>&1; then zstd -q -1 -c; else gzip -1 -c; fi
}
spool_cat() {
  if command -v zstd >/dev/null 2>&1; then zstd -q -dc -- "$@"; else gzip -dc -- "$@"; fi
}

# Emit the inline-expanded `perf script` for $1 (perf.data).  With $2 = 4, split the expensive
# expansion into four time slices run in parallel from the same immutable recording, and
# concatenate them in time order.  The caller checks the slices against the physical pass.
emit_inline_perf_script() {
  local data="$1"
  local jobs="$2"
  if [[ "$jobs" != 4 ]]; then
    emit_perf_script "$data"
    return
  fi
  local tmp slice pid failed=0
  local -a pids=()
  tmp="$(mktemp -d "${TMPDIR:-/tmp}/perf-inline.XXXXXXXX")" || return 1
  for slice in 1 2 3 4; do
    (emit_perf_script "$data" --time "25%/$slice" | spool_compress > "$tmp/$slice") &
    pids+=("$!")
  done
  for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
  if (( failed == 0 )); then
    spool_cat "$tmp/1" "$tmp/2" "$tmp/3" "$tmp/4" || failed=1
  fi
  rm -rf "$tmp"
  return "$failed"
}

postprocess_perf_data() {
  local perf_data="${PERF_DATA:-$OUTPUT_DIR/perf.data}"
  local perf_script="$OUTPUT_DIR/perf.script"
  local folded="$OUTPUT_DIR/stacks.folded"
  local svg="$OUTPUT_DIR/flamegraph.svg"
  local resolver
  resolver="$(dirname "$0")/resolve_perf_syms.py"

  # Resolution + quality reporting is a best-effort filter: if python3 or the resolver is
  # missing we fall back to writing raw `perf script` output unchanged.
  local resolve=("cat")
  if command -v python3 >/dev/null 2>&1 && [[ -f "$resolver" ]]; then
    resolve=(python3 "$resolver" --perf-data "$perf_data" --target-comm "${TARGET_COMM:-}")
  fi

  # The inline-expanded pass exists only to be collapsed into folded stacks, so it streams
  # straight into the collapse tool and is skipped when none is installed.
  local collapse=() render=()
  if command -v inferno-collapse-perf >/dev/null 2>&1; then
    collapse=(inferno-collapse-perf)
    command -v inferno-flamegraph >/dev/null 2>&1 && render=(inferno-flamegraph)
  elif command -v stackcollapse-perf.pl >/dev/null 2>&1; then
    collapse=(stackcollapse-perf.pl)
    command -v flamegraph.pl >/dev/null 2>&1 && render=(flamegraph.pl)
  fi

  # Time slices are checked by comparing the resolver's digests of the sample headers in the two
  # passes, so they need the resolver.
  local inline_jobs="${PROFILE_PERF_INLINE_JOBS:-1}"
  [[ "${resolve[0]}" != cat ]] || inline_jobs=1
  local digests="" physical_resolve=("${resolve[@]}") inline_resolve=("${resolve[@]}")
  if [[ "$inline_jobs" == 4 ]]; then
    digests="$(mktemp -d "${TMPDIR:-/tmp}/perf-headers.XXXXXXXX")" || return 1
    physical_resolve+=(--header-digest "$digests/physical")
    inline_resolve+=(--header-digest "$digests/inline")
  fi

  # `--no-inline` keeps one physical frame per line: with fat LTO every physical frame sits
  # inside inlined code, so the default expansion produces only `(inlined)` entries with no
  # root frame to anchor them in Firefox Profiler.  Stats (the [quality] lines) are printed
  # to the terminal from this pass.
  # Both passes read the completed recording independently. Run them together, but wait for
  # both before producing the flamegraph or returning to a subsequent measurement.
  (emit_perf_script "$perf_data" --no-inline | "${physical_resolve[@]}" > "$perf_script" 2> "$OUTPUT_DIR/quality.txt") &
  local physical_pid=$!
  local inline_pid=""
  if (( ${#collapse[@]} > 0 )); then
    (emit_inline_perf_script "$perf_data" "$inline_jobs" | "${inline_resolve[@]}" 2>> "$OUTPUT_DIR/inline-quality.txt" | "${collapse[@]}" > "$folded") &
    inline_pid=$!
  fi
  local physical_ok=0 inline_ok=0
  wait "$physical_pid" || physical_ok=$?
  if [[ -n "$inline_pid" ]]; then
    wait "$inline_pid" || inline_ok=$?
  fi
  if (( physical_ok == 0 )); then
    [[ -s "$OUTPUT_DIR/quality.txt" ]] && cat "$OUTPUT_DIR/quality.txt" >&2
    echo "[perf] wrote $perf_script (symbol-resolved; Firefox Profiler loads it: https://profiler.firefox.com)"
  else
    [[ -z "$digests" ]] || rm -rf "$digests"
    echo "[perf] perf script failed" >&2
    return "$physical_ok"
  fi

  if (( ${#collapse[@]} == 0 )); then
    echo "[perf] no flamegraph tool found — install one for an SVG: cargo install inferno"
    echo "[perf]   (perf.script already loads in the Firefox Profiler without it)"
    return 0
  fi

  # A time-slice boundary must neither omit nor repeat a sample. Compare the ordered sample
  # headers, not frame lines (which intentionally differ between physical and inline streams).
  if [[ -n "$digests" ]]; then
    if (( inline_ok != 0 )) || ! cmp -s "$digests/physical" "$digests/inline"; then
      echo "[perf] time-slice processing failed or sample mismatch; retrying inline expansion sequentially" >&2
      inline_ok=0
      (emit_perf_script "$perf_data" | "${resolve[@]}" 2>> "$OUTPUT_DIR/inline-quality.txt" | "${collapse[@]}" > "$folded") || inline_ok=$?
    fi
    rm -rf "$digests"
  fi

  # The inline expansion gives richer folded stacks and finer flamegraphs.  Without it, collapse
  # the physical stacks.
  if (( inline_ok == 0 )); then
    echo "[perf] wrote $folded (inline-expanded)"
  else
    echo "[perf] inline-expanded perf script failed; using physical stacks" >&2
    "${collapse[@]}" < "$perf_script" > "$folded" || return 1
    echo "[perf] wrote $folded (physical stacks)"
  fi

  if (( ${#render[@]} > 0 )); then
    "${render[@]}" --countname "$PERF_EVENT" "$folded" > "$svg" || return 1
    echo "[perf] wrote $svg"
  fi
}

# Compress the run directory in place.  Logical names stay in command.txt, recording.json and
# processed.json; artifacts.json maps each one to the file that now holds it.
pack_outputs() {
  [[ "$PACK" -eq 1 ]] || return 0
  python3 "$SCRIPT_DIR/pack_artifacts.py" pack "$OUTPUT_DIR" || fail "packing $OUTPUT_DIR failed"
}

# Name the file to open in Firefox Profiler, wherever packing put it: report_firefox_artifact name.
report_firefox_artifact() {
  local found="$OUTPUT_DIR/$1"
  if [[ "$PACK" -eq 1 ]]; then
    found="$(python3 "$SCRIPT_DIR/pack_artifacts.py" locate "$OUTPUT_DIR" "$1")" || return 0
  fi
  [[ -e "$found" ]] && echo "[profile] Firefox Profiler: load $found at https://profiler.firefox.com (Load a profile from file)"
  return 0
}

process_recording_inner() {
  local manifest="$1" info
  info="$(DEBUGINFOD_URLS= python3 "$SCRIPT_DIR/perf_recording.py" verify "$manifest")" || return 1
  mapfile -t fields <<< "$info"
  PERF_DATA="${fields[0]}"
  TARGET_COMM="${fields[1]}"
  PERF_EVENT="${fields[2]}"
  # The symbol cache checked above must remain offline throughout processing.
  export DEBUGINFOD_URLS=""
  postprocess_perf_data
}

# processed.json digests the outputs before packing, so it reads the same whether or not this
# directory is packed now or by a driver later.
process_recording() {
  process_recording_inner "$1" 2>&1 | tee "$OUTPUT_DIR/process.log" >&2 || return 1
  python3 "$SCRIPT_DIR/perf_recording.py" processed "$1" "$OUTPUT_DIR"
  pack_outputs
  report_firefox_artifact perf.script
}

# perf compresses its event stream with zstd (`perf record -z`) when it was built with zstd
# support; perf script, report and buildid-list decode it transparently.
perf_compression_args() {
  if perf version --build-options 2>/dev/null | grep -Eq 'zstd: \[ on'; then
    printf '%s\n' -z
  fi
}

run_perf() {
  local exe="$1"
  shift
  local target_name="$1"
  shift
  local perf_data="$OUTPUT_DIR/perf.data"
  local record_log="$OUTPUT_DIR/record.log"

  # The process comm perf records; resolve_perf_syms.py uses it to flag samples that landed
  # in OTHER processes (subprocess pollution).  perf truncates comm to 15 chars.
  TARGET_COMM="$(basename "$exe")"

  [[ ! -e "$OUTPUT_DIR/recording.json" && ! -e "$perf_data" ]] || fail "recording output already exists"
  mapfile -t PERF_COMPRESSION < <(perf_compression_args)
  write_metadata "$exe" "$target_name"

  echo "[perf] output: $OUTPUT_DIR"
  echo "[perf] executable: $exe"
  echo "[perf] target: $target_name"

  # fp mode: 128-page (512 KiB) ring buffer is sufficient at 3997 Hz.
  # dwarf mode: 8192 bytes/sample × 299 Hz × ~6 threads ≈ 14 MB/s; a 256-page
  # (1 MiB) ring buffer holds ~70 ms of burst before the consumer catches up.
  # mlock budget: 2 × 1 MiB × ~6 CPUs = 12 MiB — well within 64 MiB budget.
  local mmap_pages=128
  if [[ "$CALL_GRAPH" == dwarf* ]]; then
    mmap_pages=256
  fi

  local started
  started="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  # Kernel callchains require extra privileges even for user-only events on some hosts.
  # These profiles attribute user-space work, so request only user callchains.
  local record=(
    perf record
    -o "$perf_data"
    "${PERF_COMPRESSION[@]}"
    -e "$PERF_EVENT"
    -F "$FREQUENCY"
    -m "$mmap_pages"
    --call-graph "$CALL_GRAPH"
    --user-callchains
    -- "$exe" "$@"
  )
  if ! "${record[@]}" 2>&1 | tee "$record_log"; then
    fail "perf record failed; see $record_log"
  fi

  echo "[perf] wrote $perf_data"
  python3 "$SCRIPT_DIR/perf_recording.py" record "$OUTPUT_DIR" "$exe" "$TARGET_COMM" "$PERF_EVENT" "$started" "${record[@]}"
  if [[ "$RECORD_ONLY" -eq 0 ]]; then
    process_recording "$OUTPUT_DIR/recording.json"
  else
    # The retained symbols are the bulk of a recording; replay reads them through the manifest.
    pack_outputs
  fi
}

write_samply_quality() {
  local profile="$1"
  local quality="$OUTPUT_DIR/quality.txt"

  {
    echo "[quality] backend=samply"
    echo "[quality] Firefox Profiler artifact: $profile"
    echo "[quality] recorder log: $OUTPUT_DIR/record.log"
    echo "[quality] sampling: ${FREQUENCY} Hz, frame-pointer unwinding"
    echo "[quality] note: unresolved-leaf and foreign-process percentages are available only for perf.script captures"
  } > "$quality"
  cat "$quality" >&2
}

run_samply() {
  local exe="$1"
  shift
  local target_name="$1"
  shift
  local profile="$OUTPUT_DIR/profile.json.gz"
  local record_log="$OUTPUT_DIR/record.log"

  TARGET_COMM="$(basename "$exe")"
  write_metadata "$exe" "$target_name"

  echo "[samply] output: $OUTPUT_DIR"
  echo "[samply] executable: $exe"
  echo "[samply] target: $target_name"

  # samply unwinds with frame pointers (the build sets -Cforce-frame-pointers=yes), so it
  # needs no call-graph / mlock / ring-buffer tuning and short-lived threads still unwind
  # cleanly.  --save-only writes a self-contained profile; symbolication (binary debuginfo +
  # libc/system libs via debuginfod) happens lazily when the profile is loaded in the UI.
  if ! DEBUGINFOD_URLS="${DEBUGINFOD_URLS-https://debuginfod.archlinux.org}" \
    samply record --save-only -o "$profile" --rate "$FREQUENCY" -- "$exe" "$@" 2>&1 | tee "$record_log"; then
    fail "samply record failed; see $record_log"
  fi

  echo "[samply] wrote $profile"
  echo "[samply] view it (opens the Firefox Profiler, symbolicates on load): samply load $profile"
  write_samply_quality "$profile"
  pack_outputs
}

# The profiler lane's build: the `profiler` feature, in its own target directory and Criterion
# home.
use_vm_lane() {
  FEATURES="${FEATURES:+$FEATURES,}profiler"
  mkdir -p "$VM_TARGET_DIR"
  CARGO_TARGET_DIR="$(cd "$VM_TARGET_DIR" && pwd)"
  CRITERION_HOME="$CARGO_TARGET_DIR/criterion"
  export CARGO_TARGET_DIR CRITERION_HOME
}

# Build dnprof in the lane's target directory.  Runs before the workload build so nothing compiles
# between the pre-capture hook and the recording.
build_dnprof() {
  local cargo_json="$OUTPUT_DIR/cargo-dnprof.json"
  echo "[vm] building dnprof"
  cargo build --release -p dotnet-profiler-cli --message-format=json > "$cargo_json"
  DNPROF="$(extract_executable "$cargo_json" '/dnprof$')"
  [[ -n "$DNPROF" && -x "$DNPROF" ]] || fail "could not discover the dnprof executable from $cargo_json"
}

# Export one capture.  `prefix` is empty for a run's only capture and `capture-<pid>.` when
# several processes recorded.
export_vm_capture() {
  local capture="$1"
  local prefix="$2"
  local summary="$OUTPUT_DIR/${prefix}summary.txt"

  "$DNPROF" summary "$capture" > "$summary" || fail "dnprof summary failed for $capture"
  echo "[vm] wrote $summary"
  # Written next to the capture as <capture>.firefox.json; dnprof reports the path.
  "$DNPROF" firefox "$capture" || fail "dnprof firefox failed for $capture"
  # Two quick-look views: guest frames with the Rust frames under them, and guest frames alone
  # (methods, activities and opcode leaves).
  export_vm_flamegraph "$capture" "${prefix}stacks.folded" "${prefix}flamegraph.svg" \
    "mixed stacks (guest and Rust frames)"
  export_vm_flamegraph "$capture" "${prefix}stacks-vm.folded" "${prefix}flamegraph-vm.svg" \
    "VM stacks (guest frames, activities, opcodes)" --vm-only

  # The summary opens with its capture and quality lines, ended by a blank line.
  {
    echo "[quality] backend=vm capture=$capture"
    awk 'NF == 0 { exit } { print "[quality] " $0 }' "$summary"
  } >> "$OUTPUT_DIR/quality.txt"
}

# Write CPU-microsecond folded stacks, and an SVG from them when a flamegraph renderer is
# installed: export_vm_flamegraph capture folded-name svg-name title [dnprof folded options…].
export_vm_flamegraph() {
  local capture="$1"
  local folded="$OUTPUT_DIR/$2"
  local svg="$OUTPUT_DIR/$3"
  local title="$MODE $DEFAULT_LABEL: $4"
  [[ "$(basename "$capture")" == capture.json ]] || title+=", $(basename "$capture")"
  shift 4

  "$DNPROF" folded "$@" "$capture" -o "$folded" || fail "dnprof folded failed for $capture"
  echo "[vm] wrote $folded"
  if [[ ! -s "$folded" ]]; then
    # A run shorter than one sampling period records no CPU samples.
    echo "[vm] no CPU samples; skipping $svg"
    return
  fi
  local renderer
  for renderer in inferno-flamegraph flamegraph.pl; do
    if command -v "$renderer" >/dev/null 2>&1; then
      "$renderer" --countname µs --title "$title" "$folded" > "$svg" || fail "$renderer failed"
      echo "[vm] wrote $svg"
      return
    fi
  done
}

postprocess_vm_captures() {
  local captures=()
  mapfile -t captures < <(compgen -G "$OUTPUT_DIR/capture-*.json" | sort)
  (( ${#captures[@]} > 0 )) || fail "no capture was written: the run must start a VM runtime (see $OUTPUT_DIR/record.log)"
  if (( ${#captures[@]} == 1 )); then
    mv "${captures[0]}" "$OUTPUT_DIR/capture.json"
    export_vm_capture "$OUTPUT_DIR/capture.json" ""
  else
    # Cold-start benchmarks run each iteration in a child process, and each child records.
    echo "[vm] ${#captures[@]} processes recorded; exporting each capture"
    local capture
    for capture in "${captures[@]}"; do
      export_vm_capture "$capture" "$(basename "${capture%.json}")."
    done
  fi
  cat "$OUTPUT_DIR/quality.txt" >&2
}

run_vm() {
  local exe="$1"
  shift
  local target_name="$1"
  shift
  local record_log="$OUTPUT_DIR/record.log"
  local output_abs
  output_abs="$(cd "$OUTPUT_DIR" && pwd)"
  write_metadata "$exe" "$target_name"

  echo "[vm] output: $OUTPUT_DIR"
  echo "[vm] executable: $exe"
  echo "[vm] target: $target_name"

  # `{pid}` keeps each recording process's capture apart.
  local profile_env=(
    "DOTNET_RS_PROFILE=$output_abs/capture-{pid}.json"
    "DOTNET_RS_PROFILE_HZ=$FREQUENCY"
  )
  if [[ -n "$ALLOC_BYTES" ]]; then
    profile_env+=("DOTNET_RS_PROFILE_ALLOC_BYTES=$ALLOC_BYTES")
  fi
  if ! env "${profile_env[@]}" "$exe" "$@" 2>&1 | tee "$record_log"; then
    fail "the profiled run failed; see $record_log"
  fi
  postprocess_vm_captures
  pack_outputs
  # One capture.firefox.json, or one capture-<pid>.firefox.json per recording process; packed
  # or not.
  local profiles=()
  mapfile -t profiles < <(compgen -G "$OUTPUT_DIR/capture*.firefox.json*" | sort)
  if (( ${#profiles[@]} == 1 )); then
    echo "[profile] Firefox Profiler: load ${profiles[0]} at https://profiler.firefox.com (Load a profile from file)"
  elif (( ${#profiles[@]} > 1 )); then
    echo "[profile] Firefox Profiler: ${#profiles[@]} profiles, one per process, in $OUTPUT_DIR; load one at https://profiler.firefox.com (Load a profile from file)"
  fi
}

# Dispatch to the selected capture backend.  Every implementation takes (exe, target_name, args…).
run_capture() {
  # Optional executable for an idle-host check after build and prewarm, immediately before
  # starting the recorder. A failed check aborts the capture.
  if [[ -n "${PROFILE_PERF_PRE_CAPTURE_HOOK:-}" ]]; then
    "$PROFILE_PERF_PRE_CAPTURE_HOOK" 2>&1 | tee "$OUTPUT_DIR/pre-capture-hook.log"
  fi
  case "$BACKEND" in
    samply) run_samply "$@" ;;
    vm) run_vm "$@" ;;
    *) run_perf "$@" ;;
  esac
}

# Every fixture as <category>/<name>, the exact form --name accepts.
list_fixtures() {
  (cd "$FIXTURE_DIR" && find . -name '*.cs') | sed 's|^\./||; s|\.cs$||' | LC_ALL=C sort
}

# Prints the selectable fixtures or Criterion cases, keeping those containing LIST_FILTER.
list_targets() {
  local names
  if [[ "$MODE" == "fixture" ]]; then
    names="$(list_fixtures)"
  else
    local cargo_json exe
    cargo_json="$(mktemp)"
    exe="$(build_bench_executable "$cargo_json")" || exit 1
    rm -f "$cargo_json"
    # Criterion prints `<id>: benchmark` for each case.
    names="$("$exe" --bench --list | sed -n 's/: benchmark$//p')"
  fi
  if [[ -n "$LIST_FILTER" ]]; then
    names="$(grep -F -- "$LIST_FILTER" <<<"$names" || true)"
  fi
  [[ -n "$names" ]] || fail "nothing to list${LIST_FILTER:+ containing '$LIST_FILTER'}"
  printf '%s\n' "$names"
}

run_fixture_mode() {
  local fixture_name="${NAME:-system_text_json}"
  local cargo_json="$OUTPUT_DIR/cargo-test-no-run.json"
  local feature_args=()
  mapfile -t feature_args < <(cargo_feature_args)

  # DOTNET_TEST_FILTER keeps the fixtures whose absolute source path (build.rs) and whose
  # <category>/<name> (BatchFixtures.csproj, which compiles the DLLs) contain it.  A bare name is
  # a substring of both and of the test name.  <category>/<name> is too, and its test is then
  # matched exactly, so it selects a fixture whose name is contained in another's.
  local exact_test=""
  if [[ "$fixture_name" == */* ]]; then
    fixture_name="${fixture_name%.cs}"
    [[ -f "$FIXTURE_DIR/$fixture_name.cs" ]] || fail "no fixture $fixture_name (--list shows them)"
    exact_test="integration_tests_impl::fixtures::${fixture_name//\//_}"
  fi

  local cargo_args=(
    test
    -p dotnet-cli
    --no-run
    --profile "$CARGO_PROFILE"
    --message-format=json
  )
  cargo_args+=("${feature_args[@]}")

  echo "[perf] building integration test binary"
  DOTNET_TEST_FILTER="$fixture_name" \
  RUSTFLAGS="$(append_rustflag "${RUSTFLAGS:-}" "-Cforce-frame-pointers=yes")" \
  cargo "${cargo_args[@]}" > "$cargo_json"

  local exe
  exe="$(extract_executable "$cargo_json" "integration_tests")"
  [[ -n "$exe" && -x "$exe" ]] || fail "could not discover integration_tests executable from $cargo_json"

  local listed tests
  listed="$("$exe" --list | sed -n 's/: test$//p')"
  if [[ -n "$exact_test" ]]; then
    tests="$(grep -Fx -- "$exact_test" <<<"$listed" || true)"
    [[ -n "$tests" ]] || fail "no generated test $exact_test; build.rs registers a few fixtures under other names"
  else
    tests="$(grep -F -- "$fixture_name" <<<"$listed" || true)"
    [[ -n "$tests" ]] || fail "no generated tests matched '$fixture_name' (--list shows the fixtures)"
  fi

  local count
  count="$(printf '%s\n' "$tests" | sed '/^$/d' | wc -l | tr -d ' ')"
  [[ "$count" == "1" ]] || fail "expected one test matching '$fixture_name', found $count:
$tests
Select one exactly with --name <category>/<name> (--list shows them)."

  local test_name
  test_name="$tests"

  # An ignored test does not run without --ignored or --include-ignored, so the capture would
  # record nothing.
  local arg runs_ignored=0
  for arg in "${EXTRA_ARGS[@]}"; do
    if [[ "$arg" == --ignored || "$arg" == --include-ignored ]]; then
      runs_ignored=1
    fi
  done
  if [[ "$runs_ignored" -eq 0 ]] \
    && grep -Fxq -- "$test_name" < <("$exe" --list --ignored | sed -n 's/: test$//p'); then
    fail "$test_name is #[ignore] in this build: crates/dotnet-cli/build.rs ignores a fixture whose DLL is missing or that needs a feature this build lacks (multithreaded fixtures under --no-default-features; generic_constraints_fail_0 without generic-constraint-validation). Pass -- --include-ignored to run it anyway."
  fi

  # In DWARF mode, cap rayon's global pool to match what the production CLI does
  # via P1 (run_cli init).  The integration-test binary bypasses run_cli, so
  # without this all cores are used — multiplying the DWARF sample data rate by
  # 24× and causing massive ring buffer overflow.  Set here, not in the binary,
  # to avoid hardcoding a production-only env var in test code.
  if [[ "$CALL_GRAPH" == dwarf* ]]; then
    export RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-4}"
  fi

  # Warm up untraced: materialize on-demand fixture DLLs and warm the file cache so the
  # traced run does not pay (and record) a one-time `dotnet build` or cold-cache I/O.
  if [[ "$PREWARM" -eq 1 ]]; then
    echo "[profile] pre-warming (untraced) so fixture build / cold I/O stays out of the trace"
    "$exe" "$test_name" --exact --nocapture --test-threads=1 "${EXTRA_ARGS[@]}" >/dev/null 2>&1 || true
  fi

  run_capture "$exe" "$test_name" "$test_name" --exact --nocapture --test-threads=1 "${EXTRA_ARGS[@]}"
}

# Build the selected bench target, writing Cargo's JSON to $1, and print its executable.
build_bench_executable() {
  local cargo_json="$1"
  local feature_args=()
  mapfile -t feature_args < <(cargo_feature_args)

  echo "[perf] building benchmark binary" >&2
  RUSTFLAGS="$(append_rustflag "${RUSTFLAGS:-}" "-Cforce-frame-pointers=yes")" \
  cargo bench \
    --profile "$CARGO_PROFILE" \
    -p dotnet-benchmarks \
    --bench "$BENCH_TARGET" \
    --no-run \
    --message-format=json \
    "${feature_args[@]}" > "$cargo_json"

  local exe
  exe="$(extract_bench_executable "$cargo_json" "$BENCH_TARGET")" || fail "could not discover $BENCH_TARGET benchmark executable from $cargo_json"
  [[ -n "$exe" && -x "$exe" ]] || fail "could not discover $BENCH_TARGET benchmark executable from $cargo_json"
  echo "$exe"
}

run_bench_mode() {
  local bench_case="${NAME:-json}"
  local exe
  exe="$(build_bench_executable "$OUTPUT_DIR/cargo-bench-no-run.json")" || exit 1

  # Warm up untraced.  The harness lazily runs a one-time `dotnet build` to compile the
  # fixture .cs into a DLL on the first iteration; if that lands inside `perf record` the
  # whole MSBuild/Roslyn/CoreCLR process tree is captured (dozens of unwindable managed
  # threads) and drowns the actual interpreter signal.  Running the case briefly here builds
  # the DLL to its on-disk cache so the traced run finds it fresh and never shells out.
  if [[ "$PREWARM" -eq 1 ]]; then
    echo "[profile] pre-warming (untraced) so the fixture's dotnet build stays out of the trace"
    "$exe" "$bench_case" --warm-up-time 0.3 --measurement-time 0.3 --sample-size 10 >/dev/null 2>&1 || true
  fi

  # `--bench` is essential: run directly without it, a Criterion binary executes in libtest
  # "test mode" (one iteration per case, to support `cargo test`) and barely runs the workload
  # — yielding a sparse, startup-dominated trace.  `cargo bench` passes `--bench` for us; when
  # we exec the binary ourselves we must pass it explicitly to get the real measurement loop.
  local criterion_args=(--bench "$bench_case")
  if [[ -n "$PROFILE_TIME" ]]; then
    criterion_args+=(--profile-time "$PROFILE_TIME")
  else
    criterion_args+=(--sample-size "$SAMPLE_SIZE")
  fi
  run_capture "$exe" "$bench_case" "${criterion_args[@]}" "${EXTRA_ARGS[@]}"
}

parse_args "$@"
if [[ "$MODE" == "process" ]]; then
  [[ -n "$RECORDING_MANIFEST" && -n "$OUTPUT_DIR" ]] || fail "process requires --manifest and --output-dir"
  [[ "$RECORD_ONLY" -eq 0 ]] || fail "--record-only is not valid for process"
  [[ "$LIST" -eq 0 ]] || fail "--list is not valid for process"
  mkdir "$OUTPUT_DIR" || fail "process output directory must be fresh"
  process_recording "$RECORDING_MANIFEST"
  exit
fi
[[ -z "$RECORDING_MANIFEST" ]] || fail "--manifest is only valid for process"
case "$BACKEND" in
  auto|perf|samply|vm) ;;
  *) fail "unknown backend: $BACKEND (expected auto, perf, samply, or vm)" ;;
esac
if ! [[ "$FREQUENCY" =~ ^[0-9]+$ ]]; then
  fail "--frequency must be an integer"
fi
if ! [[ "$SAMPLE_SIZE" =~ ^[0-9]+$ ]]; then
  fail "--sample-size must be an integer"
fi
if [[ -n "$PROFILE_TIME" ]]; then
  [[ "$PROFILE_TIME" =~ ^[0-9]+(\.[0-9]+)?$ ]] || fail "--profile-time must be a number of seconds"
  [[ "$MODE" == "bench" ]] || fail "--profile-time is only valid in bench mode"
  [[ "$SAMPLE_SIZE_SET" -eq 0 ]] || fail "--profile-time and --sample-size are exclusive"
fi
if [[ -n "$ALLOC_BYTES" ]]; then
  [[ "$BACKEND" == "vm" ]] || fail "--alloc-bytes applies only to --backend vm"
  [[ "$ALLOC_BYTES" =~ ^[0-9]+$ ]] || fail "--alloc-bytes must be an integer"
fi
if [[ "$BACKEND" == "vm" && "$CALL_GRAPH" != "auto" ]]; then
  fail "--call-graph applies only to the perf backend"
fi
CARGO_PROFILE="${CARGO_PROFILE:-profiling}"

# --list needs no recorder.  It reads the fixture tree, or builds the bench target as a capture
# would, in the profiler lane for --backend vm so the capture reuses the build.
if [[ "$LIST" -eq 1 ]]; then
  [[ -z "$NAME" ]] || fail "--list takes its filter as its own argument (--list <filter>), not --name"
  if [[ "$BACKEND" == "vm" ]]; then
    use_vm_lane
  fi
  list_targets
  exit 0
fi

# Resolve "auto" backend before ensure_tools so we verify the recorder we will actually use.
# Prefer samply (frame-pointer unwinding → far denser, fully-symbolicated captures) when it is
# installed and perf_event_paranoid allows it; otherwise fall back to the perf path.
if [[ "$BACKEND" == "auto" ]]; then
  paranoid="$(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo 2)"
  if command -v samply >/dev/null 2>&1 && [[ "$paranoid" =~ ^-?[0-9]+$ && "$paranoid" -le 1 ]]; then
    BACKEND="samply"
    echo "[profile] backend=samply (frame-pointer unwinding, native Firefox Profiler; paranoid=$paranoid)"
  else
    BACKEND="perf"
    if command -v samply >/dev/null 2>&1; then
      echo "[profile] backend=perf — samply needs kernel.perf_event_paranoid<=1 (currently ${paranoid})"
      echo "[profile]   make it permanent: echo 'kernel.perf_event_paranoid=1' | sudo tee /etc/sysctl.d/99-perf.conf"
    else
      echo "[profile] backend=perf — install samply for a denser, fully-symbolicated capture: cargo install samply"
    fi
  fi
fi

if [[ "$RECORD_ONLY" -eq 1 && "$BACKEND" != "perf" ]]; then
  fail "--record-only requires the perf backend"
fi

if [[ "$BACKEND" != "perf" && "$PERF_EVENT" != "cycles" ]]; then
  fail "--event applies only to the perf backend; use --backend perf for '$PERF_EVENT'"
fi

ensure_tools

# Call-graph resolution (perf backend only).
if [[ "$BACKEND" == "perf" ]]; then
  # auto → fp.  Frame-pointer unwinding is the right default: the build sets
  # -Cforce-frame-pointers=yes so every dotnet-rs frame unwinds, fp samples are tiny (~200 B)
  # so the ring buffer never overflows even on a dense bench (measured 0% empty stacks at
  # 3997 Hz), and resolve_perf_syms.py names libc/system leaves afterward.  DWARF only adds the
  # ability to unwind the Rust callers ABOVE a libc-internal leaf, but its 8 KiB/sample stack
  # dumps force a low rate and overflow on dense workloads — measured 80% empty / 87%
  # unresolved on `bench json`.  So DWARF is opt-in, not the default.
  if [[ "$CALL_GRAPH" == "auto" ]]; then
    CALL_GRAPH="fp"
    echo "[perf] call-graph=fp (dense, no ring-buffer loss; libc leaves named in post-processing)"
    echo "[perf]   (pass --call-graph dwarf,8192 to unwind callchains THROUGH libc — much lower density)"
  fi
  # When DWARF is explicitly requested, keep it usable: it needs a large mlock budget and a low
  # sample rate or it drops most stacks.
  if [[ "$CALL_GRAPH" == dwarf* ]]; then
    mlock_kb="$(cat /proc/sys/kernel/perf_event_mlock_kb 2>/dev/null || echo 516)"
    if [[ "$mlock_kb" -lt 8192 ]]; then
      echo "[perf] WARNING: DWARF needs kernel.perf_event_mlock_kb>=8192 (currently ${mlock_kb}); stacks will be truncated"
      echo "[perf]   sudo sysctl kernel.perf_event_mlock_kb=65536"
    fi
    if [[ "$FREQUENCY" == "3997" ]]; then
      FREQUENCY="299"
      echo "[perf] DWARF mode: lowering frequency 3997→299 Hz to limit ring-buffer overflow (--frequency overrides)"
    fi
    echo "[perf] call-graph=${CALL_GRAPH} — note: still expect heavy sample loss on dense workloads"
  fi
fi

# The VM profiler lane: its own target directory and Criterion home, the `profiler` feature, and
# the profiler's defaults for rate and bench length.
if [[ "$BACKEND" == "vm" ]]; then
  [[ "$FREQUENCY_SET" -eq 1 ]] || FREQUENCY="1000"
  if [[ "$MODE" == "bench" && -z "$PROFILE_TIME" && "$SAMPLE_SIZE_SET" -eq 0 ]]; then
    PROFILE_TIME="10"
  fi
  use_vm_lane
  # Only the traced run records: the prewarm must not, whatever the caller's environment says.
  unset DOTNET_RS_PROFILE
  echo "[vm] target dir=$CARGO_TARGET_DIR, ${FREQUENCY} Hz per thread${PROFILE_TIME:+, Criterion --profile-time $PROFILE_TIME}"
fi

DEFAULT_LABEL="${NAME:-}"
if [[ -z "$DEFAULT_LABEL" ]]; then
  if [[ "$MODE" == "fixture" ]]; then
    DEFAULT_LABEL="system_text_json"
  else
    DEFAULT_LABEL="json"
  fi
fi
# Criterion IDs and <category>/<name> fixtures contain slashes; keep the default output in one
# directory per case.
DEFAULT_LABEL="${DEFAULT_LABEL//[^a-zA-Z0-9_.-]/_}"
if [[ "$MODE" == "bench" ]]; then
  DEFAULT_LABEL="${BENCH_TARGET}-${DEFAULT_LABEL}"
fi
make_run_dir "$DEFAULT_LABEL"
if [[ "$BACKEND" == "perf" ]]; then
  [[ ! -e "$OUTPUT_DIR/perf.data" && ! -e "$OUTPUT_DIR/recording.json" && ! -e "$OUTPUT_DIR/cargo-bench-no-run.json" && ! -e "$OUTPUT_DIR/cargo-test-no-run.json" ]] || fail "recording output already exists"
fi
if [[ "$BACKEND" == "vm" ]]; then
  if compgen -G "$OUTPUT_DIR/capture*.json*" >/dev/null; then
    fail "recording output already exists"
  fi
  build_dnprof
fi

case "$MODE" in
  fixture) run_fixture_mode ;;
  bench) run_bench_mode ;;
esac
