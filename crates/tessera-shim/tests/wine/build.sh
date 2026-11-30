#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
target=$work/target-tessera-shim/x86_64-pc-windows-msvc/debug

while pgrep -f '(diag|release)/victory.exe run'; do
    echo 'VIctory is running. Waiting to build the Wine self-test.' >&2
    sleep 10
done
test -f "$target/tessera_shim.dll"
mkdir -p "$work/tessera-traces/shim-selftest"
exec x86_64-w64-mingw32-gcc -std=c11 -Wall -Wextra -Werror -O2 \
    "$here/selftest.c" -o "$target/shim-selftest.exe"
