#!/bin/sh
set -e
cd "$(dirname "$0")"
OUT=${OUT:-$PWD/out}
mkdir -p "$OUT"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$OUT/target}
cargo build --release
cp "$CARGO_TARGET_DIR/release/libvk_placed_map.so" "$OUT/vk_placed_map.so"
cp "$CARGO_TARGET_DIR/release/native" "$OUT/native"
x86_64-w64-mingw32-gcc -O2 -o "$OUT/run.exe" pe/run.c
echo built in $OUT
