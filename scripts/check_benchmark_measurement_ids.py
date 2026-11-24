#!/usr/bin/env python3
"""Exercise the instrumented end-to-end runner's measurement identity and storage.

Pass the instrumented end_to_end executable produced by cargo bench --no-run. This
runs real fixtures and Criterion measurements; TMPDIR should have disk space for
Criterion's output. An unobserved pause is reported without a Criterion estimate.
"""

import collections
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main():
    if len(sys.argv) != 2:
        raise SystemExit("usage: check_benchmark_measurement_ids.py INSTRUMENTED_BENCH_EXE")
    exe = Path(sys.argv[1]).resolve(strict=True)
    env = os.environ.copy()
    env.setdefault("RAYON_NUM_THREADS", "4")
    ids = ("gc", "gc_cross_arena", "gc_pause_p99/gc", "gc_pause_p99/gc_cross_arena")

    def run(*args):
        result = subprocess.run([str(exe), *args], env=env, text=True, capture_output=True)
        if result.returncode:
            raise RuntimeError(f"{args}: exit {result.returncode}\n{result.stdout}\n{result.stderr}")
        return result.stdout + result.stderr

    def listed(output):
        return [line.removesuffix(": benchmark") for line in output.splitlines()
                if line.endswith(": benchmark")]

    full = listed(run("--list"))
    duplicates = [name for name, count in collections.Counter(full).items() if count != 1]
    assert not duplicates, f"duplicate benchmark IDs: {duplicates}"
    snapshot_dir = exe.parent.parent / "dotnet-bench-metrics"
    snapshots = ("gc.json", "gc_cross_arena.json", "gc_gc_pause_p99.json",
                 "gc_cross_arena_gc_pause_p99.json")
    for name, snapshot in zip(ids, snapshots, strict=True):
        assert full.count(name) == 1, (name, full)
        assert listed(run(name, "--exact", "--list")) == [name], name
        paths = [snapshot_dir / item for item in snapshots]
        before = {path: path.stat().st_mtime_ns if path.exists() else None for path in paths}
        output = run("--bench", name, "--exact", "--test")
        assert "zero time per iteration" not in output, output
        assert "Success" in output or (name.startswith("gc_pause_p99/") and
                                        "No estimate for " + name in output), output
        expected = snapshot_dir / snapshot
        assert expected.is_file() and expected.stat().st_mtime_ns != before[expected], name
        for other in paths:
            if other != expected:
                assert (other.stat().st_mtime_ns if other.exists() else None) == before[other], name

    with tempfile.TemporaryDirectory(prefix="benchmark-identities-") as temp:
        home = Path(temp)
        env["CRITERION_HOME"] = str(home)
        # Simulate a legacy, potentially cross-unit estimate. New runs must not
        # read or rewrite it, even for the unchanged ordinary ID.
        legacy = home / "gc" / "base" / "estimates.json"
        legacy.parent.mkdir(parents=True)
        legacy.write_text("legacy mixed-unit estimate\n")
        root = home / "end_to_end-instrumented"
        common = ("--exact", "--sample-size", "10", "--warm-up-time", "1", "--measurement-time", "1")
        wall = run("--bench", "gc", *common)
        wall_estimate = root / "gc" / "new" / "estimates.json"
        assert wall_estimate.is_file(), wall
        assert "gc_pause_p99_us" not in wall and "change:" not in wall, wall
        wall_hash = hashlib.sha256(wall_estimate.read_bytes()).digest()
        pause = run("--bench", "gc_pause_p99/gc", *common)
        gc_snapshot = json.loads((snapshot_dir / "gc_gc_pause_p99.json").read_text())
        bench = gc_snapshot["bench"]
        assert bench["gc_pause_samples"] > 0, gc_snapshot
        assert 0 <= bench["gc_pause_p99_us"] <= bench["gc_pause_max_us"], bench
        assert bench["gc_pause_p99_us"] < 250_000, bench
        assert gc_snapshot["gc_pause_samples"] == bench["gc_pause_samples"]
        assert gc_snapshot["gc_pause_p99_us"] == bench["gc_pause_p99_us"]
        pause_estimate = root / "gc_pause_p99" / "gc" / "new" / "estimates.json"
        assert pause_estimate.is_file(), pause
        assert "gc_pause_p99_us" in pause and "change:" not in pause, pause
        assert hashlib.sha256(wall_estimate.read_bytes()).digest() == wall_hash
        pause_hash = hashlib.sha256(pause_estimate.read_bytes()).digest()
        wall_again = run("--bench", "gc", *common)
        assert "change:" in wall_again and "gc_pause_p99_us" not in wall_again, wall_again
        assert hashlib.sha256(pause_estimate.read_bytes()).digest() == pause_hash
        pause_again = run("--bench", "gc_pause_p99/gc", *common)
        assert "gc_pause_p99_us" in pause_again and "change:" in pause_again, pause_again
        # An unavailable run preserves old history outside the active ID.
        cross = root / "gc_pause_p99" / "gc_cross_arena"
        stale = cross / "new" / "estimates.json"
        stale.parent.mkdir(parents=True)
        stale.write_text("retained pause history\n")
        output = run("--bench", "gc_pause_p99/gc_cross_arena", *common)
        assert "zero time per iteration" not in output, output
        snapshot = json.loads((snapshot_dir / "gc_cross_arena_gc_pause_p99.json").read_text())
        if snapshot["bench"]["gc_pause_samples"] == 0:
            assert "No estimate for gc_pause_p99/gc_cross_arena" in output, output
            assert not cross.exists(), cross
            archived = list((root / "unavailable-history").glob("gc_cross_arena-*/new/estimates.json"))
            assert len(archived) == 1 and archived[0].read_text() == "retained pause history\n"
        else:
            assert "gc_pause_p99_us" in output or "No estimate for gc_pause_p99/gc_cross_arena" in output, output
        assert legacy.read_text() == "legacy mixed-unit estimate\n"
        # A genuinely observed p99 still enforces the strict microsecond bound.
        bounded_env = dict(env, DOTNET_GC_PAUSE_P99_MAX_US="0")
        bounded = subprocess.run([str(exe), "--bench", "gc_pause_p99/gc", "--exact", "--test"],
                                 env=bounded_env, text=True, capture_output=True)
        assert bounded.returncode != 0 and "exceeded bound" in bounded.stderr, bounded
    print("instrumented benchmark IDs, exact execution, units and independent histories: OK")


if __name__ == "__main__":
    main()
