#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
repo=$(CDPATH= cd -- "$here/../../../.." && pwd)
out=${OUT:-$repo/target/wine-store-bench}
mkdir -p "$out"

cc -std=c11 -Wall -Wextra -Werror -O2 -shared -fPIC "$here/store_bench.c" -o "$out/store_bench.so"
# Clang's asynchronous exception mode keeps SEH for faults at optimized store instructions.
clang --target=x86_64-w64-windows-gnu --sysroot=/usr/x86_64-w64-mingw32 \
    -fms-extensions -Xclang -fasync-exceptions -std=c11 -Wall -Wextra -Werror -O2 \
    -c "$here/store_bench.c" -o "$out/store_bench.o"
x86_64-w64-mingw32-gcc "$out/store_bench.o" -o "$out/store_bench.exe"
