#!/bin/sh
# Builds live_selftest.exe beside tessera_shim.dll (sh tools/build-windows.sh shim first) and puts tessera_native.so with its
# converter library there too (sh tools/build-native.sh first). Does not run anything.
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
target=$work/target-tessera-shim/x86_64-pc-windows-msvc/debug
if pgrep -af 'victory\.ex[e]' >/dev/null; then echo 'a game runs; not building.' >&2; exit 1; fi
test -f "$target/tessera_shim.dll" || { echo "no $target/tessera_shim.dll: sh tools/build-windows.sh shim" >&2; exit 1; }
test -f "$work/tessera-native/tessera_native.so" || { echo "no tessera_native.so: sh tools/build-native.sh" >&2; exit 1; }
x86_64-w64-mingw32-gcc -std=gnu11 -Wall -Wextra -Werror -O2 "$here/live_selftest.c" -o "$target/live_selftest.exe" -luser32 -lgdi32
echo "built $target/live_selftest.exe"
