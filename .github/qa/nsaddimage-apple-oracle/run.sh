#!/bin/bash
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
lib="$dir/libNSAddImageProbe.dylib"
clang -dynamiclib "$src/library.c" -install_name "$lib" -o "$lib"
clang -Wno-deprecated-declarations -DLAUNCH_LINKED=0 "$src/oracle.c" -o "$dir/dynamic"
clang -Wno-deprecated-declarations -DLAUNCH_LINKED=1 "$src/oracle.c" "$lib" -o "$dir/launch"
"$dir/dynamic" "$lib"
"$dir/launch" "$lib"
