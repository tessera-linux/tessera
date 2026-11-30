#!/bin/sh
# Memory sampler for a live run. It only reads /proc and /sys/fs/cgroup; it sends no signal and attaches to nothing, so it
# needs no rebuild of the game binaries and can run beside the launcher.
#
#   sh tools/mem-sample.sh                       wait for the game, sample every 2 s, stop when it is gone, print a summary
#   sh tools/mem-sample.sh --summary <file.tsv>  summary of an existing file
#   FROM=30 TO=90 sh tools/mem-sample.sh --summary <file.tsv>    only rows with 30 <= seconds-since-start <= 90
#
# Options (environment):
#   RUN=<name>        name used in the output file name (default live, as the launcher)
#   OUT=<file>        output file (default $TESSERA_WORK/poc/mem-<RUN>-<HHMMSS>.tsv)
#   INTERVAL=<s>      seconds between samples (default 2)
#   TIMEOUT=<s>       seconds to wait for the game process to appear (default 60)
#   MAPS=1            also count the lines of /proc/<pid>/maps (default 0; column maps is "-" when off)
#   SMAPS=1           also read /proc/<pid>/smaps_rollup (default 0; columns pss_anon, pss_file, pss_shmem, "-" when off)
#
# The game process is found as the launcher finds it: pgrep -f '(diag|release)/victory\.exe run'. With several matches the one
# with the largest VmRSS is used. The scope is the cgroup (v2, the line "0::" of /proc/<pid>/cgroup) of that process; the
# scope's counters (memory.current, memory.stat, memory.events) are read from /sys/fs/cgroup<that path>. The Wine server is the
# process called wineserver in the same cgroup, else the first wineserver of this user.
# Columns: values in MiB with one decimal, except counts. ev_* are the cumulative counters of memory.events. A value that
# could not be read is "-". Lines starting with # are notes.
# state is the process state letter of the game process; the sampler stops when it is Z or the process is gone.
# The summary reads columns by name, so added columns do not break it.

PATTERN='(diag|release)/victory\.exe run'

COLS="time	t	cg_cur	cg_peak	cg_swap	cg_anon	cg_file	cg_shmem	cg_filemapped	cg_kernel	cg_slab	cg_pagetables	cg_sock	ev_max	ev_oom	ev_oom_kill	cg_procs	pid	rss	rssanon	rssfile	rssshmem	vmswap	vmsize	vmdata	threads	maps	ws_rss	mem_avail	cached	shmem	swapfree	vram_used	gtt_used	pss_anon	pss_file	pss_shmem	state"

summary() {
  f=$1
  [ -r "$f" ] || { echo "cannot read $f" >&2; return 1; }
  awk -F'\t' -v from="${FROM:-}" -v to="${TO:-}" -v file="$f" '
  function isnum(s) { return s ~ /^-?[0-9]+(\.[0-9]+)?$/ }
  function slope(c, lo,   i, n, sx, sy, sxx, sxy, d) {
    n = 0; sx = sy = sxx = sxy = 0
    for (i = 1; i <= nr; i++) {
      if (T[i] < lo || !isnum(V[i, c])) continue
      n++; sx += T[i]; sy += V[i, c]; sxx += T[i] * T[i]; sxy += T[i] * V[i, c]
    }
    d = n * sxx - sx * sx
    if (n < 2 || d == 0) return "-"
    return sprintf("%.3f", (n * sxy - sx * sy) / d)
  }
  function stat(c,   i, first, last, peak, have, v, pt) {
    have = 0
    for (i = 1; i <= nr; i++) {
      v = V[i, c]; if (!isnum(v)) continue
      v += 0
      if (!have) { first = v; peak = v; pt = T[i]; have = 1 }
      last = v
      if (v > peak) { peak = v; pt = T[i] }
    }
    if (!have) { printf "%-14s %10s %10s %10s %10s %12s %12s\n", c, "-", "-", "-", "-", "-", "-"; return }
    printf "%-14s %10.1f %10.1f %10.1f %10s %12s %12s\n", c, first, last, peak, pt, slope(c, -1e18), slope(c, half)
  }
  $1 == "time" { for (i = 1; i <= NF; i++) col[$i] = i; next }
  /^#/ { next }
  !isnum($2) { next }
  {
    ae++; AT[ae] = $2 + 0; AM[ae] = $(col["ev_max"]); AK[ae] = $(col["ev_oom_kill"]); AO[ae] = $(col["ev_oom"])
    if (from != "" && $2 + 0 < from + 0) next
    if (to != "" && $2 + 0 > to + 0) next
    nr++; T[nr] = $2 + 0
    n = split("cg_cur cg_anon cg_file cg_shmem cg_swap rssanon rssshmem rss ws_rss", names, " ")
    for (k = 1; k <= n; k++) V[nr, names[k]] = (names[k] in col) ? $(col[names[k]]) : "-"
    if (!tfirst_set) { tfirst = T[nr]; tfirst_set = 1 }
    tlast = T[nr]
  }
  END {
    if (nr == 0) { print "no samples in " file " (FROM=" from " TO=" to ")"; exit 1 }
    half = tfirst + (tlast - tfirst) / 2
    printf "file %s\nsamples %d, from t=%s s to t=%s s, duration %s s; last half starts at t=%.1f s\n", file, nr, tfirst, tlast, tlast - tfirst, half
    printf "MiB; slopes in MiB per second (least squares over the selected rows)\n"
    printf "%-14s %10s %10s %10s %10s %12s %12s\n", "metric", "first", "last", "peak", "peak_at_s", "slope_all", "slope_half"
    stat("cg_cur"); stat("cg_anon"); stat("cg_file"); stat("cg_shmem"); stat("cg_swap"); stat("rssanon"); stat("rssshmem"); stat("rss"); stat("ws_rss")
    hit = 0
    for (i = 1; i <= ae; i++) {
      if (AM[i] + 0 > 0 && !mx) { mx = 1; printf "memory.events max above 0 first at t=%s s (count %s)\n", AT[i], AM[i]; hit = 1 }
      if (AK[i] + 0 > 0 && !ok) { ok = 1; printf "memory.events oom_kill above 0 first at t=%s s (count %s)\n", AT[i], AK[i]; hit = 1 }
      if (AO[i] + 0 > 0 && !oo) { oo = 1; printf "memory.events oom above 0 first at t=%s s (count %s)\n", AT[i], AO[i]; hit = 1 }
    }
    if (!hit) print "memory.events max, oom and oom_kill stayed 0 in every sample"
  }' "$f"
}

if [ "${1:-}" = "--summary" ]; then
  [ -n "$2" ] || { echo "usage: mem-sample.sh --summary <file.tsv>" >&2; exit 2; }
  summary "$2"
  exit $?
fi

INTERVAL=${INTERVAL:-2}
TIMEOUT=${TIMEOUT:-60}
MAPS=${MAPS:-0}
SMAPS=${SMAPS:-0}
N=${RUN:-live}
OUT=${OUT:-${TESSERA_WORK:?set TESSERA_WORK or OUT}/poc/mem-$N-$(date +%H%M%S).tsv}
OUT=$(realpath -m -- "$OUT") || exit 1
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd -P) || exit 1
clones=${TESSERA_CLONES:-$repo}
clones=$(realpath -m -- "$clones") || exit 1
case "$OUT" in
  "$repo"/*|"$clones"/*) echo "OUT=$OUT must be outside the repository and clones directory." >&2; exit 2;;
esac
mkdir -p "$(dirname "$OUT")" || exit 1

# The game pid: among the matches of the launcher's pattern the one with the largest VmRSS (this script's own pid excluded).
find_game() {
  best=; bestrss=-1
  for p in $(pgrep -f "$PATTERN" 2>/dev/null); do
    [ "$p" = "$$" ] && continue
    r=0
    while read -r k v _; do [ "$k" = "VmRSS:" ] && { r=$v; break; }; done < "/proc/$p/status" 2>/dev/null
    [ -d "/proc/$p" ] || continue
    if [ "$r" -gt "$bestrss" ]; then best=$p; bestrss=$r; fi
  done
  [ -n "$best" ]
}

echo "mem-sample: waiting up to ${TIMEOUT} s for a process matching $PATTERN"
waited=0
until find_game; do
  if [ "$waited" -ge "$TIMEOUT" ]; then echo "mem-sample: no game process after ${TIMEOUT} s" >&2; exit 3; fi
  sleep 1; waited=$((waited + 1))
done
pid=$best
cgrel=$(awk -F: '$1 == "0" { print $3 }' "/proc/$pid/cgroup" 2>/dev/null)
CG=/sys/fs/cgroup$cgrel
if [ ! -r "$CG/memory.current" ]; then
  echo "mem-sample: cannot read $CG/memory.current (cgroup line of pid $pid: '$cgrel')" >&2
  CG=
fi
own=$(awk -F: '$1 == "0" { print $3 }' /proc/$$/cgroup 2>/dev/null)
[ "$own" = "$cgrel" ] && echo "mem-sample: this sampler is in the game's cgroup ($cgrel); the counters include its own tiny share" >&2
cgmax=; [ -n "$CG" ] && [ -r "$CG/memory.max" ] && read -r cgmax < "$CG/memory.max"
cgswmax=; [ -n "$CG" ] && [ -r "$CG/memory.swap.max" ] && read -r cgswmax < "$CG/memory.swap.max"
{
  echo "# game pid $pid; cgroup $cgrel; memory.max $cgmax; memory.swap.max $cgswmax; interval ${INTERVAL} s; maps=$MAPS smaps=$SMAPS; started $(date '+%F %T')"
  echo "$COLS"
} > "$OUT"
echo "mem-sample: pid $pid, cgroup $cgrel (memory.max $cgmax), writing $OUT"

DRM=
for d in /sys/class/drm/card*/device; do [ -r "$d/mem_info_vram_used" ] && { DRM=$d; break; }; done
me=$(id -u)
t0=$(date +%s)

sample() {
  now=$(date +%s)
  # The scope's members: count, and the Wine server among them.
  nproc=-; ws=
  if [ -n "$CG" ] && [ -r "$CG/cgroup.procs" ]; then
    nproc=0
    while read -r p; do
      nproc=$((nproc + 1))
      if [ -z "$ws" ] && [ -r "/proc/$p/comm" ]; then
        read -r c < "/proc/$p/comm" 2>/dev/null
        [ "$c" = wineserver ] && ws=$p
      fi
    done < "$CG/cgroup.procs"
  fi
  [ -z "$ws" ] && ws=$(pgrep -u "$me" -x wineserver 2>/dev/null | { read -r x; echo "$x"; })
  set --
  if [ -n "$CG" ]; then
    for f in current:cur peak:peak swap.current:swap events:ev stat:stat; do
      [ -r "$CG/memory.${f%%:*}" ] && set -- "$@" "src=${f##*:}" "$CG/memory.${f%%:*}"
    done
  fi
  [ -r "/proc/$pid/status" ] && set -- "$@" src=st "/proc/$pid/status"
  [ "$MAPS" = 1 ] && [ -r "/proc/$pid/maps" ] && set -- "$@" src=maps "/proc/$pid/maps"
  [ "$SMAPS" = 1 ] && [ -r "/proc/$pid/smaps_rollup" ] && set -- "$@" src=sm "/proc/$pid/smaps_rollup"
  [ -n "$ws" ] && [ -r "/proc/$ws/status" ] && set -- "$@" src=ws "/proc/$ws/status"
  set -- "$@" src=mi /proc/meminfo
  if [ -n "$DRM" ]; then
    set -- "$@" src=vram "$DRM/mem_info_vram_used" src=gtt "$DRM/mem_info_gtt_used"
  fi
  awk -v NOW="$(date +%T)" -v T=$((now - t0)) -v PID="$pid" -v NPROC="$nproc" '
    function mib(b) { return sprintf("%.1f", b / 1048576) }
    function kib(k) { return sprintf("%.1f", k / 1024) }
    function has(k) { return (k in v) }
    function cgb(k) { return has(k) ? mib(v[k]) : "-" }
    function kb(k) { return has(k) ? kib(v[k]) : "-" }
    function cnt(k) { return has(k) ? v[k] : "-" }
    src == "cur" || src == "peak" || src == "swap" || src == "vram" || src == "gtt" { v[src] = $1; next }
    src == "maps" { nm++; next }
    { v[src SUBSEP $1] = $2 }
    END {
      printf "%s\t%d\t", NOW, T
      printf "%s\t%s\t%s\t", cgb("cur"), cgb("peak"), cgb("swap")
      printf "%s\t%s\t%s\t%s\t", cgb("stat" SUBSEP "anon"), cgb("stat" SUBSEP "file"), cgb("stat" SUBSEP "shmem"), cgb("stat" SUBSEP "file_mapped")
      printf "%s\t%s\t%s\t%s\t", cgb("stat" SUBSEP "kernel"), cgb("stat" SUBSEP "slab"), cgb("stat" SUBSEP "pagetables"), cgb("stat" SUBSEP "sock")
      printf "%s\t%s\t%s\t", cnt("ev" SUBSEP "max"), cnt("ev" SUBSEP "oom"), cnt("ev" SUBSEP "oom_kill")
      printf "%s\t%s\t", NPROC, PID
      printf "%s\t%s\t%s\t%s\t%s\t", kb("st" SUBSEP "VmRSS:"), kb("st" SUBSEP "RssAnon:"), kb("st" SUBSEP "RssFile:"), kb("st" SUBSEP "RssShmem:"), kb("st" SUBSEP "VmSwap:")
      printf "%s\t%s\t%s\t", kb("st" SUBSEP "VmSize:"), kb("st" SUBSEP "VmData:"), cnt("st" SUBSEP "Threads:")
      printf "%s\t", (nm > 0 ? nm : "-")
      printf "%s\t", kb("ws" SUBSEP "VmRSS:")
      printf "%s\t%s\t%s\t%s\t", kb("mi" SUBSEP "MemAvailable:"), kb("mi" SUBSEP "Cached:"), kb("mi" SUBSEP "Shmem:"), kb("mi" SUBSEP "SwapFree:")
      printf "%s\t%s\t", cgb("vram"), cgb("gtt")
      printf "%s\t%s\t%s\t", kb("sm" SUBSEP "Pss_Anon:"), kb("sm" SUBSEP "Pss_File:"), kb("sm" SUBSEP "Pss_Shmem:")
      printf "%s\n", cnt("st" SUBSEP "State:")
    }' "$@" 2>/dev/null
}

# Sample until the game process is gone (or a zombie).
while :; do
  line=$(sample)
  [ -n "$line" ] && printf '%s\n' "$line" >> "$OUT"
  if [ ! -d "/proc/$pid" ]; then break; fi
  case "$line" in *"	Z") break;; esac
  sleep "$INTERVAL"
  if [ ! -d "/proc/$pid" ]; then
    # The matching process may have been replaced (an exec keeps the pid, a new launch does not): look once more.
    find_game && [ "$best" != "$pid" ] && { pid=$best; continue; }
    break
  fi
done
echo "mem-sample: game process $pid is gone; $OUT"
summary "$OUT"
