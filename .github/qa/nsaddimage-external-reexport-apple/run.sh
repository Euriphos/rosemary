#!/bin/bash
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
leaf="$dir/leaf.dylib"; middle="$dir/middle.dylib"; root="$dir/root.dylib"
clang -dynamiclib "$src/leaf.c" -Wl,-install_name,"$leaf" -o "$leaf"
clang -dynamiclib "$src/middle.c" -Wl,-install_name,"$middle" -Wl,-reexport_library,"$leaf" -o "$middle"
python3 "$src/patch-alias.py" "$middle" "$leaf" _aliased_value _external_value
codesign --force --sign - "$middle"
clang -dynamiclib "$src/root.c" -Wl,-install_name,"$root" -Wl,-needed_library,"$middle" -o "$root"
clang -Wno-deprecated-declarations "$src/native.c" -o "$dir/probe"
"$dir/probe" "$leaf" "$root" "$middle" local
"$dir/probe" "$leaf" "$root" "$middle" global

# Each potentially non-returning call has its own fresh process.
for visibility in local global; do
    for options in 0 1 2 3; do
        for symbol in _aliased_value _external_value _root_value; do
            status=0
            "$dir/probe" "$leaf" "$root" "$middle" "$visibility" "$options" "$symbol" || status=$?
            printf 'isolated status visibility=%s options=%s symbol=%s exit=%s\n' "$visibility" "$options" "$symbol" "$status"
        done
    done
done
