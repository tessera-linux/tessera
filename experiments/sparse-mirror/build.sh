#!/bin/sh
# Builds into the external directory named by OUT.
set -e
: "${OUT:?set OUT to an output directory outside the repository}"
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$OUT"
glslc -mfmt=c -o "$OUT/probe.spv.inc" "$HERE/probe.comp"
gcc -O2 -I"$OUT" -DSPV_INC='"probe.spv.inc"' -o "$OUT/sparse_mirror" "$HERE/sparse_mirror.c" -lvulkan
echo "built $OUT/sparse_mirror"
