#!/bin/sh
# Capture launcher for the tessera trace recorder (the VIctory copy patched by victory-recorder.patch).
# Uses the same environment, systemd-run scope and
# memory limits. Differences: the exe is target-recorder, the probe and A/B switches of run 57 are left
# out (they add threads and noise to a run whose point is one clean capture), the thin list path is
# required, and the VICTORY_TESSERA_* switches are set.
#
#   ./run-recorder.sh                 start the game; touch "$TRACE/go" at the checkpoint spot
#   AT=1200 ./run-recorder.sh         capture by itself after 1200 presents
#   FRAMES=3 MAX_GB=16 SCOPE=all      see README.md (SCOPE=all takes every mapped page)
#   STALL_S=20                        a capture step with no progress for this many seconds is cancelled, the
#                                     recorder switches itself off and the game goes on (log: "tessera WATCHDOG")
#   TRACK=title|all                   title (default): VIctory's guards on view memory are left as they were, what
#                                     cannot be followed is compared by hash; all: follow view memory too (guards it)
#   The unblockable watchdog writes $TRACE/watchdog-<pid>.txt (beats once a second, the thread stacks on a stall).
#   DEFS_MEM=1                        keep the definitions in memory (default: a side file in the trace folder)
#
# Nothing here ends or touches a game that runs: it refuses to start if one does.
# Use absolute Linux paths for the work directory, title directory and Wine prefix.
W=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
: "${TITLE_DIR:?set TITLE_DIR to the title directory}"
: "${TITLE_EXE:?set TITLE_EXE to the title executable path or file name}"
case "$TITLE_EXE" in /*) title_exe=$TITLE_EXE ;; *) title_exe=$TITLE_DIR/$TITLE_EXE ;; esac
cache_dir=${RECORDER_CACHE_DIR:-$W/cache-recorder}
data_dir=${RECORDER_DATA_DIR:-$W/data-tessera-save}
case "${data_dir%/}" in */data-run*)
  echo "RECORDER_DATA_DIR points at an original run folder. Use a copy of the save." >&2
  exit 1 ;;
esac
T=$(date +%H%M%S)
STAMP=$(date +%Y%m%d-%H%M%S)
N=${RUN:-rec}
LOG=$W/poc/run$N-tessera-$T.log
TRACE=$W/tessera-traces/$STAMP
export WINEPREFIX="${WINEPREFIX:-$W/prefix}"
export WINEDEBUG=err+all,fixme-all
export WINEDLLOVERRIDES="d3d12,d3d12core,dxgi,d3dcompiler_47=n"
export VICTORY_LOG=info
export VKD3D_DEBUG=warn
export VICTORY_WINE_VIEW_INDEX=1
# scripts/play.ps1, the common set (as run 57):
export VICTORY_TEXTURE_NO_WAIT=1 VICTORY_RELAY=2 VICTORY_WIDE_BACK=1 VICTORY_CARD_REHASH_RUNS=1
export VICTORY_JOIN_COPIES=1 VICTORY_INDIRECT_WINDOW=1 VICTORY_RELAY_COPY=1 VICTORY_CARD_STEPS=2
export VICTORY_INDIRECT_BATCH=2 VICTORY_MAP_THREADS=1 VICTORY_TITLE_PRIORITIES=0 VICTORY_CARD_AWAKE=1
export VICTORY_SHOW_AFTER=1 VICTORY_AMBIENT=0.8 VICTORY_D3D12_DRED=light
# The recorder needs the thin list path: a list that is not thin records nothing.
if [ "${SAFE:-0}" = 1 ]; then
  echo "SAFE=1 turns the thin list path off; the recorder would write no lists. Not started." >&2
  exit 1
fi
export VICTORY_THIN=1 VICTORY_JOIN_PARTS=8 VICTORY_UPLOAD_AHEAD=1
: "${VICTORY_CARD_BUFFERS_MIN_MB:=1}"; export VICTORY_CARD_BUFFERS_MIN_MB
export VICTORY_TESSERA_FRAMES=${FRAMES:-3}
export VICTORY_TESSERA_MAX_GB=${MAX_GB:-16}
[ -n "${AT:-}" ] && export VICTORY_TESSERA_AT="f$AT"
[ -n "${SCOPE:-}" ] && export VICTORY_TESSERA_SCOPE=$SCOPE
[ -n "${WARMUP:-}" ] && export VICTORY_TESSERA_WARMUP=$WARMUP
[ -n "${COMPARE_MB:-}" ] && export VICTORY_TESSERA_COMPARE_MB=$COMPARE_MB
export VICTORY_TESSERA_STALL_S=${STALL_S:-20}
export VICTORY_TESSERA_TRACK=${TRACK:-title}
[ "${DEFS_MEM:-0}" = 1 ] && export VICTORY_TESSERA_DEFS_MEM=1
export PATH="$W/target-remap/bin:$PATH"
cd "$W" || exit 1
# A game still running in this prefix is left alone: this launcher does not end it.
# (Under Wine the process is named "main", so it is found by its command line.)
if pgrep -f '(diag|release)/victory\.exe run' >/dev/null; then
  echo "victory.exe is running already; end it first." >&2
  exit 1
fi
EXE="$W/target-recorder/x86_64-pc-windows-msvc/diag/victory.exe"
if [ ! -x "$EXE" ]; then
  echo "no $EXE: build it first (tessera/recorder/README.md)." >&2
  exit 1
fi
# The launcher asks for the native d3dcompiler_47.dll; it must lie beside the exe, as in the other
# target directories (copied from target-run57 on 2026-11-28).
if [ ! -f "$(dirname "$EXE")/d3dcompiler_47.dll" ]; then
  echo "no d3dcompiler_47.dll beside $EXE: copy it from $W/target-run57/x86_64-pc-windows-msvc/diag/." >&2
  exit 1
fi
[ -d "$data_dir" ] || { echo "no save copy at $data_dir. Set RECORDER_DATA_DIR." >&2; exit 1; }
mkdir -p "$W/poc" "$cache_dir" "$TRACE" || exit 1
# Use the same Wine binary and prefix to convert paths and launch.
wineserver -w 2>/dev/null
windows_paths=$("$W/target-remap/bin/wine" winepath -w \
  "$TITLE_DIR" "$cache_dir" "$data_dir" "$TRACE" "$title_exe") || exit 1
{
  IFS= read -r VICTORY_GAME_DIR &&
  IFS= read -r VICTORY_CACHE_DIR &&
  IFS= read -r VICTORY_DATA_DIR &&
  IFS= read -r VICTORY_TESSERA_TRACE &&
  IFS= read -r title_exe_win
} <<EOF_PATHS || { echo "winepath did not return all of the required paths." >&2; exit 1; }
$windows_paths
EOF_PATHS
export VICTORY_GAME_DIR VICTORY_CACHE_DIR VICTORY_DATA_DIR VICTORY_TESSERA_TRACE
wineserver -w 2>/dev/null
echo "run $N (tessera recorder, thin lists) $T: log $LOG"
echo "trace folder: $TRACE   (capture: touch $TRACE/go${AT:+; or by itself after $AT presents})"
env | grep '^VICTORY_' | sort > "$LOG.env"
exec systemd-run --user --scope -q -p MemoryMax=${MEM_MAX:-24G} -p MemorySwapMax=${SWAP_MAX:-30G} \
  "$W/target-remap/bin/wine" "$EXE" run \
  "$title_exe_win" \
  --execute > "$LOG" 2>&1
