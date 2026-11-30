#!/bin/sh
# Builds the unix library (Rust cdylib) and the PE test program (C, mingw). Output: $OUT (default ./out).
set -e
cd "$(dirname "$0")"
OUT=${OUT:-$PWD/out}
mkdir -p "$OUT"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$OUT/target}
cargo build --release --offline
cp "$CARGO_TARGET_DIR/release/libwine_window.so" "$OUT/wine_window.so"
x86_64-w64-mingw32-gcc -O2 -o "$OUT/window_test.exe" pe/window_test.c -lgdi32 -luser32
echo built in $OUT
