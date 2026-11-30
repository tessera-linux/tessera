#!/bin/sh
# Builds libtessera_native.so (cargo) and the PE test programs (mingw), all into target/wine-test/ of the
# workspace (ignored by git). Does not run anything. pool_test_old.exe has the alias read of run 1
# (see README.md).
set -e
cd "$(dirname "$0")"
ROOT=$(cd ../../../.. && pwd)
OUT=${OUT:-$ROOT/target/wine-test}
mkdir -p "$OUT"
(cd "$ROOT" && cargo build -p tessera-native)
cp "${CARGO_TARGET_DIR:-$ROOT/target}/debug/libtessera_native.so" "$OUT/tessera_native.so"
x86_64-w64-mingw32-gcc -O2 -o "$OUT/pool_test.exe" pool_test.c
x86_64-w64-mingw32-gcc -O2 -DOLD_READ=1 -o "$OUT/pool_test_old.exe" pool_test.c
x86_64-w64-mingw32-gcc -O2 -o "$OUT/fault_test.exe" fault_test.c
echo "built in $OUT"
