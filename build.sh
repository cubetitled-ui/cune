#!/usr/bin/env bash
# Unified release build for cune: runtime + cunec + cune CLI.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
JOBS="${CUNE_JOBS:-1}"
CARGO="${CARGO:-cargo}"

echo "==> building runtime (release)"
"$CARGO" build --manifest-path "$ROOT/runtime/Cargo.toml" --release -j "$JOBS"

echo "==> building compiler (release)"
"$CARGO" build --manifest-path "$ROOT/compiler/Cargo.toml" --release -j "$JOBS"

echo "==> building cune CLI (release)"
"$CARGO" build --manifest-path "$ROOT/cune/Cargo.toml" --release -j "$JOBS"

echo "==> built:"
echo "    runtime:  $ROOT/runtime/target/release/libcune_rt.a"
echo "    compiler: $ROOT/compiler/target/release/cunec"
echo "    cli:      $ROOT/cune/target/release/cune"
