#!/usr/bin/env bash
set -euxo pipefail
results="$1"
compile=(xcrun clang -arch x86_64 -mmacosx-version-min=11.0 -O1 -fno-builtin)
"${compile[@]}" -dynamiclib -Wl,-undefined,dynamic_lookup -Wl,-install_name,@loader_path/libhold.dylib hold.c -o "$results/libhold.dylib"
"${compile[@]}" -dynamiclib -Wl,-install_name,@loader_path/libindependent.dylib independent.c -o "$results/libindependent.dylib"
"${compile[@]}" -Wl,-export_dynamic guest.c -o "$results/guest"
