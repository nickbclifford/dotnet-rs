#!/usr/bin/env python3
"""Resolve stripped system-library symbols in `perf script` output and report trace quality.

`perf script` names frames from a DSO's on-disk symbol table only. System libraries on
Arch (libc, ld-linux, libstdc++, ...) ship stripped: their internal functions
(`_int_malloc`, `__memmove_avx512_unaligned_erms`, `__spawni_child`, ...) live only in the
separate debuginfo `.symtab`, so they appear as `[unknown]`. perf does NOT pull those names
from debuginfod even when the debug file is cached locally. This tool closes that gap:

  perf script -F +pid,+dsoff ...   →   frames carry `(<dso>+0x<offset>)`
  perf buildid-list                →   maps each DSO to its build-id
  debuginfod-find debuginfo <id>   →   locates the cached debug file (honours DEBUGINFOD_URLS)
  eu-addr2line / addr2line         →   offset → function name

Resolved frames have `[unknown]` replaced with the real name; the `+0x<offset>` suffix is
stripped from every DSO so the output stays in standard `perf script` form (Firefox Profiler
and inferno both parse it). Everything is best-effort: if a tool or debug file is missing the
frame is passed through unchanged.

A period-weighted quality summary is written to stderr so a caller can judge — without opening
the trace — whether the capture is dominated by real work or by startup/idle/subprocess noise.

Usage:
  perf script -i perf.data -F +pid,+dsoff --no-inline \
    | resolve_perf_syms.py --perf-data perf.data --target-comm end_to_end > perf.script

`--header-digest PATH` writes the count and SHA-256 of the sample header lines. Two passes over
the same recording (with and without inline expansion, or in time slices) emit identical headers,
so profile_perf.sh compares digests instead of keeping both outputs.
"""

import argparse
import gzip
import hashlib
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile
from collections import defaultdict

# A stack frame line, e.g. "\t    7f50.. [unknown] (/usr/lib/libc.so.6+0x104ce4)".
FRAME_RE = re.compile(r"^(\s+)([0-9a-fA-F]+)\s+(.*?)\s+\((.*)\)\s*$")
# A sample header line, e.g. "comm  1234/1234  987.65:  4200 cpu/cycles/Pu:".
HEADER_RE = re.compile(
    r"^(\S.*?)\s+(\d+)(?:/(\d+))?\s+\d+\.\d+:\s+(\d+)\s+\S"
)
DSOFF_RE = re.compile(r"^(.*)\+0x[0-9a-fA-F]+$")


def tool(*names):
    for n in names:
        p = shutil.which(n)
        if p:
            return p
    return None


def build_id_map(perf_data):
    """Map DSO path -> build-id from the trace itself (more correct than reading on-disk files)."""
    exe = tool("perf")
    if not exe or not perf_data:
        return {}
    try:
        out = subprocess.run(
            [exe, "buildid-list", "-i", perf_data],
            capture_output=True, text=True, check=False,
        ).stdout
    except OSError:
        return {}
    mapping = {}
    for line in out.splitlines():
        parts = line.split(None, 1)
        if len(parts) == 2 and parts[1].startswith("/"):
            mapping[parts[1].strip()] = parts[0].strip()
    return mapping


class Resolver:
    """Lazily locates debug files and batch-resolves offsets per DSO."""

    def __init__(self, perf_data):
        self.buildids = build_id_map(perf_data)
        self.addr2line = tool("eu-addr2line", "addr2line")
        self.find = tool("debuginfod-find")
        self._debug_file = {}          # dso -> debug file path or None
        self._pending = defaultdict(set)   # dso -> {offset ints}
        self._resolved = {}            # (dso, offset) -> name

    def note(self, dso, off_hex):
        """Record an offset that needs resolving for a later batch pass."""
        if self._debug_file_for(dso) is None:
            return
        try:
            self._pending[dso].add(int(off_hex, 16))
        except ValueError:
            pass

    def _debug_file_for(self, dso):
        if dso in self._debug_file:
            return self._debug_file[dso]
        path = None
        bid = self.buildids.get(dso)
        if bid and self.find and self.addr2line:
            try:
                res = subprocess.run(
                    [self.find, "debuginfo", bid],
                    capture_output=True, text=True, check=False,
                )
                cand = res.stdout.strip()
                if cand and os.path.exists(cand):
                    path = cand
            except OSError:
                path = None
        self._debug_file[dso] = path
        return path

    def run_batches(self):
        """Resolve noted offsets without creating an argv too large for addr2line."""
        for dso, offsets in self._pending.items():
            dbg = self._debug_file.get(dso)
            if not dbg or not offsets:
                continue
            ordered = sorted(offsets)
            # Limit each invocation so a trace with many distinct system-library offsets
            # cannot exceed the kernel's exec argument-size limit.
            for start in range(0, len(ordered), 4096):
                batch = ordered[start:start + 4096]
                args = [self.addr2line, "-f", "-e", dbg] + [hex(o) for o in batch]
                try:
                    out = subprocess.run(
                        args, capture_output=True, text=True, check=False,
                    ).stdout.splitlines()
                except OSError:
                    continue
                # eu-addr2line/addr2line with -f emit two lines per address: name, then file:line.
                names = [out[i] for i in range(0, len(out), 2)]
                for off, name in zip(batch, names):
                    name = name.strip()
                    if name and name not in ("??", ""):
                        self._resolved[(dso, off)] = name

    def name_for(self, dso, off_hex):
        try:
            return self._resolved.get((dso, int(off_hex, 16)))
        except ValueError:
            return None


def split_dsoff(dso_field):
    """'/usr/lib/libc.so.6+0x104ce4' -> ('/usr/lib/libc.so.6', '104ce4'); else (field, None)."""
    m = DSOFF_RE.match(dso_field)
    if m:
        return m.group(1), dso_field[len(m.group(1)) + 3:]
    return dso_field, None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--perf-data", default="")
    ap.add_argument("--target-comm", default="", help="process comm prefix considered 'signal'")
    ap.add_argument("--input", default="-")
    ap.add_argument("--header-digest", default="",
                    help="write '<count> <sha256>' of the sample header lines to this path")
    args = ap.parse_args()

    resolver = Resolver(args.perf_data)

    # A resolution pass must see all unknown offsets before it can rewrite the trace.  Spool
    # stdin to a temporary file, then make two streaming passes over that file.  Holding the
    # raw trace, split lines, and rewritten output in lists previously multiplied the memory
    # footprint of long Criterion captures into the multi-gigabyte range.  The spool is gzip
    # level 1: $TMPDIR is often tmpfs, and a trace text compresses about 30x.
    spool = tempfile.TemporaryFile() if args.input == "-" else None
    source = None
    try:
        if spool is not None:
            with io.TextIOWrapper(gzip.GzipFile(fileobj=spool, mode="wb", compresslevel=1,
                                                mtime=0), encoding="utf-8") as writer:
                for line in sys.stdin:
                    writer.write(line)
                    m = FRAME_RE.match(line)
                    if m and m.group(3) == "[unknown]":
                        dso, off = split_dsoff(m.group(4))
                        if dso.startswith("/") and off is not None:
                            resolver.note(dso, off)
            spool.seek(0)
            source = io.TextIOWrapper(gzip.GzipFile(fileobj=spool, mode="rb"), encoding="utf-8")
        else:
            source = open(args.input, encoding="utf-8")
            for line in source:
                m = FRAME_RE.match(line)
                if m and m.group(3) == "[unknown]":
                    dso, off = split_dsoff(m.group(4))
                    if dso.startswith("/") and off is not None:
                        resolver.note(dso, off)

        resolver.run_batches()
        if spool is None:
            source.seek(0)

        # Pass 2: rewrite frames (strip +0x.. suffix; fill in resolved names) and gather stats.
        total_samples = empty_samples = single_frame_samples = 0
        total_period = 0
        unresolved_period = 0          # cycles whose leaf frame stayed [unknown]/kernel
        single_frame_period = 0        # shallow stacks: useful signal for unwind truncation
        comm_period = defaultdict(int)
        thread_period = defaultdict(int)
        cur_period = 0
        cur_comm = ""
        cur_leaf_unresolved = None
        cur_frame_count = 0
        headers = hashlib.sha256()

        def flush_sample():
            nonlocal empty_samples, single_frame_samples, unresolved_period, single_frame_period
            if not cur_comm:
                return
            if cur_frame_count == 0:
                empty_samples += 1
                unresolved_period += cur_period
            elif cur_leaf_unresolved:
                unresolved_period += cur_period
            if cur_frame_count == 1:
                single_frame_samples += 1
                single_frame_period += cur_period

        for line in source:
            h = HEADER_RE.match(line)
            if h:
                # finalize previous sample
                if cur_comm:
                    flush_sample()
                cur_comm = h.group(1).strip()
                pid = h.group(2)
                tid = h.group(3) or pid
                cur_period = int(h.group(4))
                total_samples += 1
                total_period += cur_period
                comm_period[cur_comm] += cur_period
                thread_period[(cur_comm, tid)] += cur_period
                cur_leaf_unresolved = None
                cur_frame_count = 0
                headers.update(line.encode("utf-8"))
                sys.stdout.write(line)
                continue

            m = FRAME_RE.match(line)
            if not m:
                sys.stdout.write(line)
                continue

            indent, ip, sym, dso_field = m.groups()
            dso, off = split_dsoff(dso_field)
            new_sym = sym
            if sym == "[unknown]" and off is not None and dso.startswith("/"):
                r = resolver.name_for(dso, off)
                if r:
                    new_sym = r
            # leaf frame (first frame after header) determines sample resolution
            if cur_leaf_unresolved is None:
                cur_leaf_unresolved = new_sym == "[unknown]"
            cur_frame_count += 1
            newline = "\n" if line.endswith("\n") else ""
            sys.stdout.write(f"{indent}{ip} {new_sym} ({dso}){newline}")

        if cur_comm:
            flush_sample()
        if args.header_digest:
            with open(args.header_digest, "w", encoding="utf-8") as digest:
                digest.write(f"{total_samples} {headers.hexdigest()}\n")
    finally:
        if source is not None:
            source.close()
        if spool is not None:
            spool.close()

    # ---- quality summary (stderr) ----
    if total_period == 0:
        print("[quality] no samples captured", file=sys.stderr)
        return

    foreign_period = 0
    if args.target_comm:
        for comm, p in comm_period.items():
            if not comm.startswith(args.target_comm[:15]):  # perf truncates comm to 15 chars
                foreign_period += p

    def pct(x):
        return 100.0 * x / total_period

    print(f"[quality] samples={total_samples} "
          f"empty_stacks={empty_samples} ({100.0*empty_samples/total_samples:.0f}% of count) "
          f"single_frame={single_frame_samples} ({100.0*single_frame_samples/total_samples:.0f}% of count)",
          file=sys.stderr)
    print(f"[quality] period-weighted: unresolved-leaf={pct(unresolved_period):.1f}%  "
          f"foreign-process={pct(foreign_period):.1f}%  "
          f"single-frame={pct(single_frame_period):.1f}%", file=sys.stderr)
    if len(comm_period) > 1:
        top = sorted(comm_period.items(), key=lambda kv: -kv[1])[:4]
        summary = ", ".join(f"{c}={pct(p):.0f}%" for c, p in top)
        print(f"[quality] processes by cycles: {summary}", file=sys.stderr)
    if len(thread_period) > 1:
        top = sorted(thread_period.items(), key=lambda kv: -kv[1])[:4]
        summary = ", ".join(f"{comm}/{tid}={pct(p):.0f}%" for (comm, tid), p in top)
        print(f"[quality] threads by cycles: {summary}", file=sys.stderr)

    warnings = []
    if args.target_comm and pct(foreign_period) > 20:
        warnings.append(
            f"{pct(foreign_period):.0f}% of cycles are in OTHER processes (subprocess "
            f"pollution — e.g. a `dotnet build`); pre-build fixtures before recording")
    if pct(unresolved_period) > 40:
        warnings.append(
            f"{pct(unresolved_period):.0f}% of cycles have an unresolved leaf frame "
            f"(short/idle-dominated capture or missing debuginfo)")
    if pct(single_frame_period) > 30:
        warnings.append(
            f"{pct(single_frame_period):.0f}% of cycles have only one stack frame "
            f"(shallow or truncated call chains; frame-pointer unwinding stops at libraries "
            f"without frame pointers)")
    if total_samples < 200:
        warnings.append(
            f"only {total_samples} samples — too few for a meaningful flamegraph; "
            f"profile the `bench` target (steady-state), not a one-shot fixture")
    for w in warnings:
        print(f"[quality] WARNING: {w}", file=sys.stderr)
    if not warnings:
        print("[quality] OK: trace is dominated by resolved in-process work", file=sys.stderr)


if __name__ == "__main__":
    main()
