#!/bin/bash
set -euo pipefail
src="$(cd "$(dirname "$0")" && pwd)"
dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
dir="$(cd "$dir" && pwd -P)"
mkdir -p "$dir/absolute" "$dir/plugin" "$dir/unrelated"

leaf="$dir/libVisibilityLeaf632831.dylib"
parent="$dir/libVisibilityParent632831.dylib"
clang -arch x86_64 -dynamiclib "$src/leaf.c" -install_name "$leaf" -o "$leaf"
clang -arch x86_64 -dynamiclib "$src/parent.c" "$leaf" -install_name "$parent" -o "$parent"
clang -arch x86_64 -Wall -Wextra -Werror -Wno-deprecated-declarations "$src/probe.c" -o "$dir/probe"
otool -L "$parent"
for scope in local global prelocal prelocal-global; do
    for query in none zero loaded-only; do
        status=0
        "$dir/probe" visibility "$scope" "$query" "$parent" "$leaf" || status=$?
        printf 'fresh process scope=%s query=%s exit=%s\n' "$scope" "$query" "$status"
    done
done

rleaf="$dir/absolute/libRPathLeaf632831.dylib"
rparent="$dir/plugin/libRPathParent632831.dylib"
clang -arch x86_64 -dynamiclib "$src/leaf.c"     -install_name @rpath/libRPathLeaf632831.dylib -o "$rleaf"
clang -arch x86_64 -dynamiclib "$src/parent.c" "$rleaf"     -install_name "$rparent" -Wl,-rpath,"$dir/unrelated" -o "$rparent"
echo 'ordinary two-level plugin load commands:'
otool -hv "$rparent"
otool -L "$rparent"
otool -l "$rparent" | grep -A2 LC_RPATH
for search in absent present; do
    for scope in none local global; do
        status=0
        if [[ "$search" == absent ]]; then
            (unset DYLD_LIBRARY_PATH; "$dir/probe" rpath "$scope" "$rparent" "$rleaf") || status=$?
        else
            DYLD_LIBRARY_PATH="$dir/absolute" "$dir/probe" rpath "$scope" "$rparent" "$rleaf" || status=$?
        fi
        printf 'fresh process DYLD_LIBRARY_PATH=%s preopen=%s exit=%s\n' "$search" "$scope" "$status"
    done
done
