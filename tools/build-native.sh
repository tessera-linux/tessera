#!/bin/sh
# Builds the unix library the game loads (the real engine: console shaders and the window) and puts it where the live launcher
# looks: $W/tessera-native/tessera_native.so with libdxil-spirv-c-shared beside it (the library's rpath is $ORIGIN).
#
#   sh tools/build-native.sh            release build, then copy
#
# Refuses to build while a game runs (a build slows a run and spoils its numbers). Uses its own target directory so that
# `cargo build` of other work does not touch what a run loads.
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
W=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
if pgrep -af 'victory\.ex[e]' >/dev/null; then echo "a game runs; not building." >&2; exit 1; fi
export DXIL_SPIRV_DIR=${DXIL_SPIRV_DIR:-$W/tools/dxil-spirv-new/build}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$W/target-tessera-native}
cd "$repo"
nice cargo build -j "${JOBS:-5}" --release -p tessera-native --offline --locked --features dxil-spirv,window
out=$W/tessera-native
mkdir -p "$out"
cp -f "$CARGO_TARGET_DIR/release/libtessera_native.so" "$out/tessera_native.so.new"
mv -f "$out/tessera_native.so.new" "$out/tessera_native.so"
for f in "$DXIL_SPIRV_DIR"/libdxil-spirv-c-shared.so*; do cp -f "$f" "$out/"; done
echo "unix library: $out/tessera_native.so"
readelf -d "$out/tessera_native.so" | grep -E 'RUNPATH|RPATH|NEEDED' | sed 's/^ *//'
