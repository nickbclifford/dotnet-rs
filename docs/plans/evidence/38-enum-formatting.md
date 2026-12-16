# Enum formatting seam measurement

All timings were taken on one x86_64 Linux host (AMD Ryzen 9 9900X, kernel 7.3.8) with the pinned .NET 10.0.14 runtime (SDK 10.0.114) for both builds and runs. Each VM was built with `cargo build -p dotnet-cli --no-default-features --profile bench-fat`, and every VM ran the same `enums/flags_format_42` fixture DLL with `DOTNET_RS_ENUM_BENCH=1`. That workload warms `Access.Write.ToString()` (a `[Flags]` `int` enum) 25,000 times, times 500,000 further calls and prints its checksum only after both loops. Each table row has seven process-wall samples, interleaved across the VMs in a session, with stdout discarded. The per-call column divides the median by the 500,000 timed calls, so it includes VM startup and the warmup loop.

## Shared CoreLib `Enum.ToString()`

With the `Enum.ToString()`, `ToStringInlined<TUnderlying, TStorage>` and `FormatFlagNames<TStorage>` intercepts removed, `ToString()` ran CoreLib's own body on top of the `GetEnumInfo<TStorage>` intercept:

| VM implementation | Seven process-wall samples (seconds) | Median | Median / 500,000 timed calls | Ratio |
|---|---|---:|---:|---:|
| Before the EnumInfo seam (`10030749`) | 2.194754, 2.231319, 2.197972, 2.201992, 2.220386, 2.203302, 2.209614 | 2.203302 s | 4.407 µs/call | 1.00× |
| Direct handler before alias parity (`fb8801ed`) | 2.197633, 2.222069, 2.188919, 2.182984, 2.192633, 2.186258, 2.177471 | 2.188919 s | 4.378 µs/call | 0.99× |
| Shared CoreLib `ToString()` | 14.867103, 14.783782, 14.755321, 14.807958, 14.861118, 14.752392, 14.900614 | 14.807958 s | 29.616 µs/call | 6.72× |

The shared path is 6.72× the pre-seam baseline, above the 2× limit. The profiler capture (`/tmp/enum-format-shared.json`, 14,805 samples, zero dropped samples, broken chains, native truncations, overflowed shadows, uncut roots, plumbing left, publication gaps, dropped markers/events or timer failures) put 81.9% of samples under `System.Enum::ToString()`. Of those, 48.6% were in `FormatFlagNames<uint>` → `GetSingleFlagsEnumNameForValue<uint>`, mostly the interpreter's `CallConstrained` (27.3%), `Call` (25.5%) and `CallVirtualConstrained` (11.6%) dispatch for the generic-math operators. The `GetEnumInfo<uint>` intercept itself was 1.0%. Without `FormatFlagNames`, the remaining shared path would still be about 3.4×.

**Maintainer decision (2026-12-16):** keep a direct `Enum.ToString()` handler on the `GetEnumInfo` metadata cache, matched to CoreLib's member selection, with fixture coverage proving alias parity. Every other format (`"G"`, `"F"`, `"D"`, `"X"`, interpolation, `TryFormat`) and every parse path runs shared CoreLib code. The `ToStringInlined` and `FormatFlagNames` intercepts stay removed.

## Final direct handler

`EnumInfoCacheEntry::format_value` follows CoreLib. For `[Flags]` enums it uses `GetSingleFlagsEnumNameForValue`/`TryFindFlagsNames`. Otherwise it uses `GetNameInlined`/`FindDefinedIndex`: sequential indexing, `IndexOf` up to 32 values, and `SpanHelpers.BinarySearch` above that. Unnamed values fall back to CoreLib's decimal formatting so the current culture's negative sign is preserved. The timed named-value workload does not take this fallback. CoreCLR's `Enum_GetValuesAndNames` returns fields in metadata order. The cache follows CoreLib's [`EnumInfo<TStorage>` constructor](https://github.com/dotnet/runtime/blob/v10.0.14/src/libraries/System.Private.CoreLib/src/System/Enum.EnumInfo.cs): it preserves already ordered values, otherwise it uses the unstable paired introsort in [`GenericArraySortHelper<TKey, TValue>`](https://github.com/dotnet/runtime/blob/v10.0.14/src/libraries/System.Private.CoreLib/src/System/Collections/Generic/ArraySortHelper.cs). This order decides which duplicate-valued name each search returns.

| VM implementation | Seven process-wall samples (seconds) | Median | Median / 500,000 timed calls | Ratio |
|---|---|---:|---:|---:|
| Before the EnumInfo seam (`10030749`) | 2.194571, 2.180833, 2.176488, 2.211880, 2.188107, 2.204178, 2.188257 | 2.188257 s | 4.377 µs/call | 1.00× |
| Direct handler before alias parity (`fb8801ed`) | 2.149680, 2.160092, 2.149548, 2.160122, 2.147892, 2.167542, 2.157368 | 2.157368 s | 4.315 µs/call | 0.99× |
| Final direct handler | 2.209798, 2.163495, 2.154906, 2.159718, 2.163846, 2.161623, 2.192670 | 2.163495 s | 4.327 µs/call | 0.99× |

The final capture (`/tmp/enum-format-final-direct.json`, 2,180 samples) had the same zero health counters. It attributed 95.2% inclusive to `Program::RunToStringWorkload` and 8.2% self to the `System.Enum::ToString()` intrinsic. The original pre-seam capture (`/tmp/enum-format-before.json`, 2,219 samples) had `text_ops::enum_to_string` at about 6.6%.

## Profiler commands

```sh
CARGO_TARGET_DIR=target/vm-profiler \
RUSTFLAGS=-Cforce-frame-pointers=yes \
cargo build -p dotnet-cli --no-default-features --profile profiling --features profiler
DOTNET_RS_ENUM_BENCH=1 \
DOTNET_RS_PROFILE=/tmp/enum-format-final-direct.json \
target/vm-profiler/profiling/dotnet-rs \
  target/debug/dotnet-fixtures/enums/flags_format_42/SingleFile.dll

target/vm-profiler/profiling/dnprof summary --top 60 /tmp/enum-format-final-direct.json
target/vm-profiler/profiling/dnprof folded --vm-only /tmp/enum-format-final-direct.json
```

Profiler captures are diagnostic only. The timings above come from the unprofiled `bench-fat` builds.
