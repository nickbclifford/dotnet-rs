#!/usr/bin/env bash
# Fetch runtime assemblies for metadata audits, not for fixture execution.
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: $0 EMPTY_OUTPUT_DIRECTORY" >&2
    exit 2
fi
output=$1
mkdir -p "$output"
if [ -n "$(ls -A "$output")" ]; then
    echo "output directory must be empty: $output" >&2
    exit 1
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
package="$tmp/runtime.nupkg"
curl --fail --location --retry 3 --output "$package" \
    https://api.nuget.org/v3-flatcontainer/microsoft.netcore.app.runtime.linux-x64/11.0.0/microsoft.netcore.app.runtime.linux-x64.11.0.0.nupkg
echo "458f0a7e0de107e4c08b3f375b920cd9427bbb5463870187b5f8afff0eb8664f  $package" | sha256sum --check
unzip -q -j "$package" 'runtimes/linux-x64/lib/net11.0/*.dll' -d "$output"
for name in System.Private.CoreLib System.Linq.Expressions System.Text.Json; do
    test -f "$output/$name.dll" || { echo "missing $name.dll in runtime pack" >&2; exit 1; }
done
echo "Extracted .NET 11.0.0 runtime metadata DLLs to $output"
