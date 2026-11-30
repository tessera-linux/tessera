#!/bin/sh
# Builds the unix library (Rust) and the PE caller (C, mingw). Output goes to $OUT (default: ./out).
set -e
cd "$(dirname "$0")"
OUT=${OUT:-$PWD/out}
mkdir -p "$OUT"
CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$OUT/target} cargo build --release
cp "${CARGO_TARGET_DIR:-$OUT/target}/release/libtessera_probe.so" "$OUT/tessera_probe.so"
x86_64-w64-mingw32-gcc -O2 -o "$OUT/probe.exe" pe/probe.c
echo built in $OUT
