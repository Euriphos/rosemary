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

middle="$dir/libNSAddImageMiddle.dylib"
root="$dir/libNSAddImageRoot.dylib"
alias="$dir/libNSAddImageAlias.dylib"
ln -s "$lib" "$alias"
clang -dynamiclib "$src/companion.c" -install_name "$middle" -Wl,-reexport_library,"$lib" -o "$middle"
clang -dynamiclib "$src/consumer.c" -install_name "$root" "$middle" -o "$root"
clang -Wno-deprecated-declarations "$src/nested.c" -o "$dir/nested"
"$dir/nested" "$root" "$middle" "$lib" "$alias"

clang -Wno-deprecated-declarations "$src/lifetime.c" -o "$dir/lifetime"
for mode in none root middle leaf; do
    "$dir/lifetime" "$mode" "$root" "$middle" "$lib"
done
