#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
build="${1:-build}"
if [[ $# -ge 1 ]]; then shift; fi
status=0
for graph in linear diamond; do
    for mode in none root middle leaf; do
        if ! (cd "$build/$graph" && "$@" ./guest "$graph" "$mode"); then
            printf 'failed graph=%s mode=%s\n' "$graph" "$mode" >&2
            status=1
        fi
    done
done
exit "$status"
