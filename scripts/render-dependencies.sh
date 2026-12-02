#!/bin/sh
set -eu

case "${1:-}" in
    -h|--help)
        printf '%s\n' 'Usage: scripts/render-dependencies.sh [OUTPUT_DIR] [--data-only]'
        exit 0
        ;;
esac

repo_root=$(CDPATH= cd "$(dirname "$0")/.." && pwd)
out="$repo_root/target/dependency-graph/combined"
if [ "$#" -gt 0 ] && [ "$1" != --data-only ]; then
    out=$1
    shift
fi
case "$out" in
    /*) ;;
    *) out="$PWD/$out" ;;
esac

cd "$repo_root"
if [ -n "${REMUDA_DEPENDENCY_GRAPH_BIN:-}" ]; then
    exec "$REMUDA_DEPENDENCY_GRAPH_BIN" "$out" --combined "$@"
fi
exec cargo run --locked --manifest-path tools/dependency-graph/Cargo.toml -- "$out" --combined "$@"
