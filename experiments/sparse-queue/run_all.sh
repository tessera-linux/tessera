#!/bin/sh
# Runs every measurement of the README, in order, and prints raw output. About 5 minutes.
# Export OUT to the external build directory before running build.sh and run_all.sh.
B=${OUT:?set OUT to the directory containing the built sparse_queue executable}/sparse_queue
[ -x "$B" ] || { echo "no executable at $B. Run build.sh first." >&2; exit 1; }
export VK_LOADER_LAYERS_DISABLE='*'
r() { echo "## sparse_queue $*"; "$B" "$@" 2>&1 | grep -v Loader; }
echo "## queue families"; "$B" info 2>&1 | grep -v Loader
echo "## queue families with RADV_PERFTEST=transfer_queue (vulkaninfo)"; RADV_PERFTEST=transfer_queue vulkaninfo 2>/dev/null | grep -E "queueCount|queueFlags" | paste - - | sed 's/\t\t*/ /g'
echo; echo "# 1. cost per bind: residency x usage. Arguments: fam queue resid usage N pattern nmem prebound"
for c in "1 1" "1 0" "0 1" "0 0"; do set -- $c; r cost 0 0 $1 $2 4096 scat 1 0; done
echo; echo "# 1. patterns, memory objects, bindings alive, N"
for p in seq runs8 zero; do r cost 0 0 1 1 4096 $p 1 0; done
r cost 0 0 1 1 4096 scat 16 0
r cost 0 0 1 1 4096 scat 1 16384
for n in 1 16 256 1024; do r cost 0 0 1 1 $n scat 1 0; done
echo; echo "# one bind entry of N pages"
for n in 16384 4096 512; do r big 0 0 1 1 $n; done
r big 0 0 0 1 16384
echo; echo "# 2. which queue: bind call time on each queue (fam4 = sparse-only)"
for q in "0 0" "1 0" "1 1" "4 0"; do r cost $q 1 1 4096 scat 1 0 | grep -E "^##|^bind|^unbnd"; done
echo; echo "# 2. drawing rate on fam0/q0 alone and with 4096-bind bursts on the other queue"
for q in "4 0" "1 0"; do r conc $q 1 1 4096; done
echo; echo "# 2. the same, bursts sent in chunks with a sleep between"
for cg in "256 0" "64 0" "64 2000" "16 1000"; do r conc 4 0 1 1 4096 $cg | grep -E "^##|WITH"; done
echo; echo "# 2. bind cost when chunked, nothing else running"
for cg in "4096 0" "16 0" "16 1000" "64 2000" "1 0" "1 50" "1 1000"; do r chunks 4 0 1 1 1024 $cg | grep -E "^##|chunks"; done
echo; echo "# 3a. holes: GiB bound to one 1 GiB memory object"
r holes 0 1 256
r holes 1 1 64
echo; echo "# 6. fallback: copy N scattered pages (class S memory) vs one contiguous region"
for n in 64 512 4096; do r copy $n | grep -E "^##|copy"; done
echo; echo "# 1. ioctls: GEM_VA ioctl count (ioctl 0x64/0x48) difference between N=4096 and N=1024, 9 calls (bind, rebind, unbind x3)"
cnt() { strace -f -e trace=ioctl -o "$OUT/sq_strace.txt" "$B" cost 0 0 $1 $2 $3 $4 1 0 >/dev/null 2>&1; grep -c '0x64, 0x48' "$OUT/sq_strace.txt"; }
for c in "1 1 scat" "1 0 scat" "0 1 scat" "1 1 runs8"; do set -- $c; a=$(cnt $1 $2 1024 $3); b=$(cnt $1 $2 4096 $3); echo "resid=$1 usage=$2 $3: ioctls N=1024 $a, N=4096 $b, per entry-call $(( (b-a)*100 / (3072*9) ))/100"; done
