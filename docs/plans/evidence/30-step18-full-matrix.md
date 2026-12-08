# Plan 30 step 18: full shared matrix

**Date:** 2026-12-07 UTC  
**Command:** `./check.sh --full`  
**Outcome:** Passed on the final source and isolated build-probe setup. The committed-invocation script was not run in this invocation.

## Run history and exact final source identity

The first invocation found Clippy `collapsible_match` in `call_ops_impl.rs:915` (exit 101). The nested segment-root check was converted into a guarded match arm with the same condition and error behavior. A full rerun then passed in 967.859 seconds. The supervisor's subsequent independent check reached the optional heap-diagnostics lane but was stopped at its 15-minute limit while 1,564/1,568 tests had completed; it reported no failing test.

To keep the complete full check under that limit without removing or skipping any probe, `scripts/check_build_script_regressions.sh` now runs its `cargo clean` probes in an isolated `target/build-script-probes/` target, and resolves generated artifacts from that target. The four clean-build and invalidation probes remain enabled; workspace build artifacts and performance traces are no longer removed as a side effect.

The exact requested command was rerun by itself on this final setup:

- Started `2026-12-07T19:30:41Z`; finished `2026-12-07T19:43:32Z`.
- Exit status `0`; elapsed `770919 ms` (12m 50.919s).
- Base commit `c836f2939866645e42c5ef7d6a18473f148c55ef`; base tree `52d074efb03038ebf1725e7ca00ee3322a268b49`.
- Tracked worktree patch SHA-256 before and after the check: `8f346e63691673dcda2f2c141ada64b04c4e3905cb1a02a174c174950fb49236`.
- Changed source SHA-256 before and after: `e4537c9855f41f37cb8589c281a26d7466e2e0eaa951e705250ebe4baeb89ae2` (`crates/dotnet-vm/src/stack/call_ops_impl.rs`).
- Changed probe-script SHA-256 before and after: `6e1ead8f1f971e477f72be47465f63a2a7e264044519fc9d2f414176b3d98d8e` (`scripts/check_build_script_regressions.sh`).
- The evidence note was present as an untracked file at run time; its start/end SHA-256 was `ea7732a4b174a51d49e042b112e2202a70c144a8f833bfd581fa69b98b84f464`.
- Worktree status and every changed-file hash matched before and after.
- Full output SHA-256: `5f80a163773977fb92645033ec1326218df4fc68ad9d0decc24b586f94fd0240`.

Complete output, start/end identity record, and earlier attempts are retained on the host at `~/.cache/plan30-step18/full-check.log`, `full-check.result`, `attempt-1-clippy-failure.log`, `attempt-1-clippy-failure.result`, `full-check-before-probe-isolation.log`, and `full-check-before-probe-isolation.result`. The final output is host-local and is not a portable artifact bundle. The supervisor's timed-out check output is at `/tmp/ilo-output-95c3c961-b341-418f-89bd-a8594cd3e82a/check-a36c2cfe.txt`.

## Results

All four build-script regression probes passed, support-slot verification found all 21 primary accessors, and .NET fixture generation completed. Clippy and nextest passed in each of the ten shared feature combinations:

| Feature combination | Tests passed | Skipped |
|---|---:|---:|
| no features | 1,221 | 66 |
| multithreading | 1,569 | 6 |
| simd | 1,221 | 66 |
| multithreading, simd | 1,569 | 6 |
| generic-constraint-validation | 1,228 | 65 |
| memory-validation | 1,226 | 66 |
| metadata-validation | 1,221 | 66 |
| multithreading, memory-validation | 1,577 | 6 |
| multithreading, validation-all | 1,585 | 5 |
| fuzzing | 927 | 185 |

All three optional feature guards passed:

| Guard | Tests passed | Skipped |
|---|---:|---:|
| bench-instrumentation | 1,575 | 6 |
| heap-diagnostics | 1,568 | 6 |
| deadlock-diagnostics | 450 | 4 |

The final full log ends with `All checks passed!`. `bash -n scripts/check_build_script_regressions.sh`, `cargo fmt --all -- --check`, and `git diff --check` passed.
