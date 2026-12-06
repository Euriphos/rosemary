#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
out="${1:-build}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
cc=(clang -target x86_64-apple-macos11 -O1 -fno-builtin -Wl,-fixup_chains)
system=(-lSystem)
if [[ "$(uname -s)" != Darwin ]]; then
    cc+=(-fuse-ld=lld -nostdlib)
    "${cc[@]}" -dynamiclib -Wl,-install_name,/usr/lib/libSystem.B.dylib system-stub.c -o "$out/link-only-libSystem.dylib"
    system=("$out/link-only-libSystem.dylib")
fi
for version in 1 2; do
    "${cc[@]}" -dynamiclib -Wl,-undefined,dynamic_lookup -Wl,-install_name,@loader_path/reload-current.dylib \
        -DVERSION="$version" library.c "${system[@]}" -o "$out/reload-$version.dylib"
done
"${cc[@]}" -Wl,-e,_main -Wl,-export_dynamic guest.c "${system[@]}" -o "$out/guest"
