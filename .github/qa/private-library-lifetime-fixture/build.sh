#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
out="${1:-build}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
cc=(clang -target x86_64-apple-macos11 -O1 -fno-builtin -Wl,-fixup_chains)
system=()
if [[ "$(uname -s)" != Darwin ]]; then
    cc+=(-fuse-ld=lld -nostdlib)
    "${cc[@]}" -dynamiclib -Wl,-install_name,/usr/lib/libSystem.B.dylib system-stub.c -o "$out/link-only-libSystem.dylib"
    system=("$out/link-only-libSystem.dylib")
fi

for graph in linear diamond; do
    dir="$out/$graph"
    mkdir -p "$dir"
    library() {
        local name="$1" slot="$2"
        shift 2
        "${cc[@]}" -dynamiclib -Wl,-undefined,dynamic_lookup \
            -Wl,-install_name,"@loader_path/lifetime-$name.dylib" \
            -DSLOT="$slot" node.c "$@" ${system[@]+"${system[@]}"} -o "$dir/lifetime-$name.dylib"
        ln -sfn "lifetime-$name.dylib" "$dir/alias-$name.dylib"
    }
    library leaf 3
    library middle 1 "$dir/lifetime-leaf.dylib"
    if [[ "$graph" == diamond ]]; then
        library side 2 "$dir/lifetime-leaf.dylib"
        library other 4 "$dir/lifetime-leaf.dylib"
        library root 0 "$dir/lifetime-middle.dylib" "$dir/lifetime-side.dylib"
    else
        library root 0 -DLINEAR "$dir/lifetime-middle.dylib"
    fi
    "${cc[@]}" -Wl,-e,_main -Wl,-export_dynamic guest.c ${system[@]+"${system[@]}"} -o "$dir/guest"
done
