#!/bin/sh
# Boot launcher for the vendored VIctory HLE on tessera-shim (step 3 of docs/research/15-m4-plan.md).
# Modelled on recorder/run-recorder.sh: same prefix, same wine binary, same systemd-run scope and memory
# limits, same refusal to start while a game runs. Left out: the recorder switches and the VIctory
# renderer switches, which nothing reads any more (docs/research/16-vendored-hle.md lists them).
#
#   sh tools/run-tessera-boot.sh                 start the game; the log is in poc/
#   RUN=boot2 MEM_MAX=16G sh tools/run-tessera-boot.sh
#   STACKS=30,60                                 (needs a diagnostics build, which this facade cannot make yet)
#   FRAME_MS=16.7                                VICTORY_FRAME_INTERVAL_MS: the shim ticks frame waits at this interval (shim
#                                                frame.rs) AND the loader patches the title's own frame-rate setting to
#                                                round(1000/ms) (vendor/victory-loader/src/frame_rate.rs); 0 is no wait at all
#   FRAME_EVENTS=instant                         TESSERA_FRAME_EVENTS: WaitFrameEventX returns at once, ScheduleFrameEventX is
#                                                a no-op (default real). Clears or proves the frame events as the brake
#   MAP_THREADS=8 TITLE_PRIORITIES=1              VICTORY_MAP_THREADS (default 1) and VICTORY_TITLE_PRIORITIES (default 0 = as the title sets them)
#   WAIT_LEDGER=0                                TESSERA_WAIT_LEDGER=0: the title's kernel32 waits are not timed (default timed)
#   GUARDED_BOP_WRITES=0                         TESSERA_SHIM_GUARDED_BOP_WRITES=1: try guarded aligned stores before WriteProcessMemory (default 1 since 2026-11-29; 0 = old path)
#   BOP_QUERY_CACHE=0                            TESSERA_SHIM_BOP_QUERY_CACHE=1: with GUARDED_BOP_WRITES=1, remember verified writable 64 KiB
#                                                slots instead of calling VirtualQuery for every store (docs/research/28, section 17)
#   VIEW_INDEX=1                                 VICTORY_WINE_VIEW_INDEX=1: the patched Wine server indexes views (old launchers set 1; unset = 0)
#   POOL_XMEM=1                                  TESSERA_POOL_XMEM=1: the facade's pool bridge overlays pool pages over the title's views
#                                                (docs/research/33-pool-bridge.md; off by default; counters in the presents line and the summary)
#   ZERO_RESOURCES=0                             TESSERA_SHIM_ZERO_RESOURCES=0: resource memory is not zero-filled
#   FROM_S=120 TO_S=300                          the summary printed at the end also averages the frame ledger over that window
#                                                of the shim clock (seconds since the device), besides the last 600 presents
#
# Not run by whoever wrote it. Nothing here ends or touches a game that runs: it refuses to start if
# one does. Build first: sh tools/build-windows.sh victory
# Use absolute Linux paths for TESSERA_WORK, TITLE_DIR and any WINEPREFIX override.
W=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
: "${TITLE_DIR:?set TITLE_DIR to the title directory}"
: "${TITLE_EXE:?set TITLE_EXE to the title executable path or file name}"
case "$TITLE_EXE" in /*) title_exe=$TITLE_EXE ;; *) title_exe=$TITLE_DIR/$TITLE_EXE ;; esac
T=$(date +%H%M%S)
N=${RUN:-boot}
LOG=$W/poc/run$N-tessera-$T.log
export WINEPREFIX="${WINEPREFIX:-$W/prefix}"
export WINEDEBUG=err+all,fixme-all
export WINEDLLOVERRIDES="d3d12,d3d12core,dxgi,d3dcompiler_47=n"
# Both folders stay outside the repository. DATA names a folder under TESSERA_WORK.
# The default data-tessera-save is a copy of the checkpoint save.
D=${DATA:-data-tessera-save}
case "$D" in data-run*) echo "DATA=$D is an original run folder; copy it first." >&2; exit 1;; esac
mkdir -p "$W/cache-tessera-boot" "$W/$D" "$W/poc" || exit 1
export VICTORY_LOG=info
# Switches that still do something with the facade (read in the vendored loader/HLE/app/shim):
export VICTORY_MAP_THREADS=${MAP_THREADS:-1} VICTORY_TITLE_PRIORITIES=${TITLE_PRIORITIES:-0}
[ -n "${FRAME_MS:-}" ] && export VICTORY_FRAME_INTERVAL_MS=$FRAME_MS
[ -n "${FRAME_EVENTS:-}" ] && export TESSERA_FRAME_EVENTS=$FRAME_EVENTS
[ -n "${WAIT_LEDGER:-}" ] && export TESSERA_WAIT_LEDGER=$WAIT_LEDGER
export TESSERA_SHIM_GUARDED_BOP_WRITES=${GUARDED_BOP_WRITES:-1}
export TESSERA_SHIM_BOP_QUERY_CACHE=${BOP_QUERY_CACHE:-1}
export VICTORY_WINE_VIEW_INDEX=${VIEW_INDEX:-1}
if [ -n "${POOL_XMEM:-}" ]; then
  export TESSERA_POOL_XMEM=$POOL_XMEM
  # With the bridge on, DirectStorage writes are told to the facade as title_memory_written(.., pages) instead of kernel_will_write,
  # so page-list writes (into the section's own mappings, which an overlay does not see) are counted apart from raw ones
  # (xmem.rs:599 stream_notice, dstorage.rs:1611-1616; docs/research/33-pool-bridge.md).
  [ "$POOL_XMEM" = 1 ] && export VICTORY_STREAM_NOTICE=0
fi
[ -n "${ZERO_RESOURCES:-}" ] && export TESSERA_SHIM_ZERO_RESOURCES=$ZERO_RESOURCES
[ -n "${STACKS:-}" ] && export VICTORY_STACKS=$STACKS
export PATH="$W/target-remap/bin:$PATH"
TOOLS=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd) || exit 1
cd "$W" || exit 1
# A game still running in this prefix is left alone: this launcher does not end it.
# (Under Wine the process is named "main", so it is found by its command line.)
if pgrep -f '(diag|release)/victory\.exe run' >/dev/null; then
  echo "victory.exe is running already; end it first." >&2
  exit 1
fi
EXE="$W/target-tessera/x86_64-pc-windows-msvc/diag/victory.exe"
if [ ! -x "$EXE" ]; then
  echo "no $EXE: build it first (sh tools/build-windows.sh victory)." >&2
  exit 1
fi
# Use the same Wine binary and prefix to convert paths and launch.
wineserver -w 2>/dev/null
windows_paths=$("$W/target-remap/bin/wine" winepath -w \
  "$TITLE_DIR" "$W/cache-tessera-boot" "$W/$D" "$title_exe") || exit 1
{
  IFS= read -r VICTORY_GAME_DIR &&
  IFS= read -r VICTORY_CACHE_DIR &&
  IFS= read -r VICTORY_DATA_DIR &&
  IFS= read -r title_exe_win
} <<EOF_PATHS || { echo "winepath did not return all of the required paths." >&2; exit 1; }
$windows_paths
EOF_PATHS
export VICTORY_GAME_DIR VICTORY_CACHE_DIR VICTORY_DATA_DIR
wineserver -w 2>/dev/null
echo "run $N (tessera boot, null backend) $T: log $LOG"
env | grep -E '^(VICTORY_|TESSERA_)' | sort > "$LOG.env"
# Not exec: the summary is printed when the run ends (however it ends), and the run's own status is kept.
systemd-run --user --scope -q -p MemoryMax=${MEM_MAX:-24G} -p MemorySwapMax=${SWAP_MAX:-30G} \
  "$W/target-remap/bin/wine" "$EXE" run \
  "$title_exe_win" \
  --execute > "$LOG" 2>&1
status=$?
echo "run $N ended with status $status; summary of $LOG:"
sh "$TOOLS/run-summary.sh" "$LOG"
exit $status
