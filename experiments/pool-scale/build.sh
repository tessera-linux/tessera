#!/bin/sh
# Builds into the external directory named by OUT.
set -e
: "${OUT:?set OUT to an output directory outside the repository}"
HERE=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$OUT"
gcc -O2 -o "$OUT/pool_scale" "$HERE/pool_scale.c" -lvulkan -lpthread
echo "built $OUT/pool_scale"
