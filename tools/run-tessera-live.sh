#!/bin/sh
# Live launcher: the vendored VIctory HLE on tessera-shim with the NATIVE backend (batches go to tessera_native.so, which renders
# them on the card and shows the picture in a window). Modelled on run-tessera-boot.sh: same prefix, same wine binary, same
# systemd-run scope and limits, same refusal to start while a game runs, same DATA guard.
# docs/research/25-first-live-picture.md says what to check before this and what the log should show.
#
#   sh tools/run-tessera-live.sh                    first live run: stops submitting GPU work after 600 presents
#   RUN=live2 MAX_PRESENTS=3000 sh tools/run-tessera-live.sh
#
# Options (environment):
#   RUN=<name>           log name (default live)
#   DATA=<folder>        data folder under TESSERA_WORK (default data-tessera-save, the copy of the user's save; never an original data-run* folder)
#   MAX_PRESENTS=<n>     after n presents the native side submits no more GPU work and only counts (default 600; 0 = no limit)
#   PRESENT_EVERY=<n>    a picture file in tessera-data/live for every n-th present (default 120; each file is about 33 MB)
#   TEXTURE_GIB=<n>      texture budget of the renderer (default 3)
#   INDIRECT=<mode>      TESSERA_INDIRECT: auto (default, clamp on), gpu, cpu, off (every indirect command dropped)
#   WINDOW=title|own|off where the pictures go (default title): title = in the title's own window (an xcb Vulkan surface on its
#                        X11 drawable, docs/research/27-one-window.md; falls back to own with a log line when the drawable
#                        cannot be had), own = a second window "tessera" beside the title's, off = no window (files only).
#                        The older 1 and 0 mean own and off.
#   POOL_XMEM=1          the shared pool (bridge overlays and the renderer on the bridge's pool); TESSERA_POOL_S_GIB (7)
#   HUD=0                no MangoHud; HUD=lite the old short set; default 1: fps, frame count, clock, cores, gpu clocks and power,
#                        memory, io, the newest tessera-cost period, and a per-frame log in poc/mangohud
#   BLOCK_PIPELINES=1    draws wait for their pipelines (no holes in the first pictures, slow start)
#   TITLE_RANGE=<base:span>   override the title address range the renderer reads (default: derived at run time)
#   MEM_MAX, SWAP_MAX    the scope's limits (default 24G and 30G, as the boot launcher)
#   ON_LOST=stop         a lost device does not end the run (default: the process ends with status 87)
#
# Not run by whoever wrote it. Nothing here ends or touches a game that runs: it refuses to start if one does.
# Build first: sh tools/build-windows.sh victory ; sh tools/build-native.sh
# Use absolute Linux paths for TESSERA_WORK, TITLE_DIR and any WINEPREFIX override.
W=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
: "${TITLE_DIR:?set TITLE_DIR to the title directory}"
: "${TITLE_EXE:?set TITLE_EXE to the title executable path or file name}"
case "$TITLE_EXE" in /*) title_exe=$TITLE_EXE ;; *) title_exe=$TITLE_DIR/$TITLE_EXE ;; esac
T=$(date +%H%M%S)
N=${RUN:-live}
LOG=$W/poc/run$N-tessera-$T.log
export WINEPREFIX="${WINEPREFIX:-$W/prefix}"
export WINEDEBUG=err+all,fixme-all
export WINEDLLOVERRIDES="d3d12,d3d12core,dxgi,d3dcompiler_47=n"
D=${DATA:-data-tessera-save}
case "$D" in data-run*) echo "DATA=$D is an original run folder; copy it first." >&2; exit 1;; esac
mkdir -p "$W/cache-tessera-boot" "$W/$D" "$W/poc" "$W/tessera-data" || exit 1
export VICTORY_LOG=info
# The title's 1080p output mode (it then renders at about 1280x720): the standard size since the M3 gate decision of
# 2026-11-30 (decisions.md D15; live36). VICTORY_OUTPUT= (empty) keeps the title's saved size; another of its modes
# (1280x720, 1664x936, 2560x1440, 3840x2160) picks that one.
VICTORY_OUTPUT=${VICTORY_OUTPUT-1920x1080}
if [ -n "$VICTORY_OUTPUT" ]; then export VICTORY_OUTPUT; else unset VICTORY_OUTPUT; fi
export VICTORY_MAP_THREADS=1 VICTORY_TITLE_PRIORITIES=0
# The guarded bottom-of-pipe store and its query cache (docs/research/28, sections 13 to 20): on by default; 0 = old path.
export TESSERA_SHIM_GUARDED_BOP_WRITES=${GUARDED_BOP_WRITES:-1} TESSERA_SHIM_BOP_QUERY_CACHE=${BOP_QUERY_CACHE:-1} VICTORY_WINE_VIEW_INDEX=${VIEW_INDEX:-1}
[ -n "${FRAME_MS:-}" ] && export VICTORY_FRAME_INTERVAL_MS=$FRAME_MS
export PATH="$W/target-remap/bin:$PATH"
# This script's own folder, taken before the cd below (the HUD line runs tools/hud-line.sh from it).
TOOLS=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$W" || exit 1
if pgrep -f '(diag|release)/victory\.exe run' >/dev/null; then
  echo "victory.exe is running already; end it first." >&2
  exit 1
fi
EXE="$W/target-tessera/x86_64-pc-windows-msvc/diag/victory.exe"
if [ ! -x "$EXE" ]; then
  echo "no $EXE: build it first (sh tools/build-windows.sh victory)." >&2
  exit 1
fi
SO_DIR="$W/tessera-native"
if [ ! -f "$SO_DIR/tessera_native.so" ] || [ ! -f "$SO_DIR/libdxil-spirv-c-shared.so.2" ]; then
  echo "no $SO_DIR/tessera_native.so (or the dxil-spirv library beside it): build it first (sh tools/build-native.sh)." >&2
  exit 1
fi

# The native backend. The shim reads TESSERA_BACKEND and TESSERA_NATIVE_SO (the Windows path of the unix library) in the Windows
# process; the unix library reads the rest from the Linux environment, which it sees as it is here (docs/research/22, section 1).
export TESSERA_BACKEND=native
# Use the same Wine binary and prefix to convert paths and launch.
wineserver -w 2>/dev/null
windows_paths=$("$W/target-remap/bin/wine" winepath -w \
  "$TITLE_DIR" "$W/cache-tessera-boot" "$W/$D" "$SO_DIR/tessera_native.so" "$title_exe") || exit 1
{
  IFS= read -r VICTORY_GAME_DIR &&
  IFS= read -r VICTORY_CACHE_DIR &&
  IFS= read -r VICTORY_DATA_DIR &&
  IFS= read -r TESSERA_NATIVE_SO &&
  IFS= read -r title_exe_win
} <<EOF_PATHS || { echo "winepath did not return all of the required paths." >&2; exit 1; }
$windows_paths
EOF_PATHS
export VICTORY_GAME_DIR VICTORY_CACHE_DIR VICTORY_DATA_DIR TESSERA_NATIVE_SO
# POOL_XMEM=1: the shared pool. The facade's bridge overlays pool pages over the title's section views, and the live
# renderer starts on the bridge's pool and device (LIVE_USE_POOL, research/48 step 1) instead of copying those pages.
# Same switches as run-tessera-boot.sh; the pool uses the same native library as the renderer (one instance).
if [ -n "${POOL_XMEM:-}" ]; then
  export TESSERA_POOL_XMEM=$POOL_XMEM
  [ "$POOL_XMEM" = 1 ] && export VICTORY_STREAM_NOTICE=0
  export TESSERA_POOL_S_GIB=${TESSERA_POOL_S_GIB:-7}
  export TESSERA_POOL_NATIVE=${TESSERA_POOL_NATIVE:-$TESSERA_NATIVE_SO}
fi
export TESSERA_DATA_DIR="$W/tessera-data"
export TESSERA_TEXTURE_BUDGET_GIB=${TEXTURE_GIB:-3}
export TESSERA_LIVE_PRESENT_EVERY=${PRESENT_EVERY:-120}
# Each run keeps its pictures in its own folder under tessera-data (research/47: live22 overwrote every picture of live21).
export TESSERA_LIVE_PICTURES=${TESSERA_LIVE_PICTURES:-live-$N-$T}
export TESSERA_LIVE_MAX_PRESENTS=${MAX_PRESENTS:-600}
export TESSERA_INDIRECT=${INDIRECT:-auto}
# The bounded descriptor heap read (live20) and once-per-present staging of the two largest copy-stage sites (live21:
# world present 442 to 330 ms against two controls, live20 and live22; the flashing the user saw happens without it too).
# Set either to its old value (TESSERA_DESC_READ=whole, TESSERA_STAGE_PER=submission) to go back.
export TESSERA_DESC_READ=${TESSERA_DESC_READ:-reach}
export TESSERA_STAGE_PER=${TESSERA_STAGE_PER:-present}
export TESSERA_STAGE_PER_PRESENT_SITES=${TESSERA_STAGE_PER_PRESENT_SITES:-desc_buffer,root_srv}
export TESSERA_LIVE_ON_LOST=${ON_LOST:-exit}
[ -n "${BLOCK_PIPELINES:-}" ] && export TESSERA_LIVE_BLOCK_PIPELINES=$BLOCK_PIPELINES
[ -n "${TITLE_RANGE:-}" ] && export TESSERA_TITLE_RANGE=$TITLE_RANGE
# The converter library is beside the unix library (its rpath is $ORIGIN); the path is also given for a loader that ignores it.
export LD_LIBRARY_PATH="$SO_DIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

# The window needs the session's Wayland socket in the environment of the unix side.
export TESSERA_WINDOW=${WINDOW:-title}
case "$TESSERA_WINDOW" in title|own|off|0|1) ;; *) echo "WINDOW=$TESSERA_WINDOW is not title, own or off." >&2; exit 2;; esac
if [ "$TESSERA_WINDOW" != off ] && [ "$TESSERA_WINDOW" != 0 ] && { [ -z "${WAYLAND_DISPLAY:-}" ] || [ -z "${XDG_RUNTIME_DIR:-}" ]; }; then
  echo "WINDOW is on but WAYLAND_DISPLAY or XDG_RUNTIME_DIR is not set here; a window of our own (own, or the fallback of title) would fail." >&2
fi
if [ "$TESSERA_WINDOW" = title ] && [ -z "${DISPLAY:-}" ]; then
  echo "WINDOW=title needs DISPLAY (the title's window is an X11 window under XWayland)." >&2
fi

# MangoHud is a Vulkan implicit layer that the Vulkan loader turns on when MANGOHUD=1 is in the environment of the process
# that makes the instance (read: /usr/share/vulkan/implicit_layer.d/MangoHud.x86_64.json, "enable_environment"). That process
# is this Wine process, in its unix half (tessera_native.so makes the instance), whose environment is the one exported here.
HUD=${HUD:-1}
if [ "$HUD" != 0 ]; then
  export MANGOHUD=1
  # HUD=1 (default): what the window shows, and a per-frame CSV log in poc/mangohud (MangoHud writes it; whether it is
  # complete after the run is ended through the Wine server is not checked). core_bars shows the one renderer thread at its
  # core's limit; frame_count and time match screenshots to the log; the exec line is the newest tessera-cost period
  # (tools/hud-line.sh). MANGOHUD_CONFIG separates entries by commas, so no entry may contain one. HUD=lite is the old set.
  HUD_LOGS=$W/poc/mangohud
  mkdir -p "$HUD_LOGS"
  if [ "$HUD" = lite ]; then
    HUD_DEFAULT=fps,frametime,frame_timing,cpu_stats,gpu_stats,vram,ram,position=top-left,font_size=22
  else
    HUD_DEFAULT="fps,frametime,frame_timing,frame_count,time,cpu_stats,core_load,core_bars,cpu_mhz,cpu_temp,gpu_stats,gpu_core_clock,gpu_mem_clock,gpu_temp,gpu_power,throttling_status,vram,proc_vram,ram,swap,procmem,io_read,io_write,custom_text=tessera,exec=sh $TOOLS/hud-line.sh $LOG,autostart_log=1,log_interval=0,output_folder=$HUD_LOGS,position=top-left,font_size=20,background_alpha=0.5,table_columns=3"
  fi
  export MANGOHUD_CONFIG=${MANGOHUD_CONFIG:-$HUD_DEFAULT}
fi
wineserver -w 2>/dev/null
echo "run $N (tessera live, native backend) $T: log $LOG"
echo "  data $D; max presents ${TESSERA_LIVE_MAX_PRESENTS}; window $TESSERA_WINDOW; hud $HUD; texture budget ${TESSERA_TEXTURE_BUDGET_GIB} GiB; indirect $TESSERA_INDIRECT"
env | grep -E '^(VICTORY_|TESSERA_|MANGOHUD)' | sort > "$LOG.env"
FAULTS_BEFORE=$(journalctl -k -b --no-pager 2>/dev/null | grep -cE 'amdgpu.*(page fault|timeout|reset)')
systemd-run --user --scope -q -p MemoryMax=${MEM_MAX:-24G} -p MemorySwapMax=${SWAP_MAX:-30G} \
  "$W/target-remap/bin/wine" "$EXE" run \
  "$title_exe_win" \
  --execute > "$LOG" 2>&1
CODE=$?
echo "run $N ended: exit status $CODE"
case "$CODE" in
  0)   echo "  the process ended normally (the title ended, or you closed it)." ;;
  87)  echo "  DEVICE LOST: the card's device was lost or a submission did not finish in time (tessera-live: DEVICE LOST in the log)." ;;
  86)  echo "  the native backend could not start (the log has 'tessera: the native backend cannot start' and why)." ;;
  2)   echo "  a refused setting (TESSERA_INDIRECT=raw without TESSERA_FORCE=1, or a bad argument); see the first lines of the log." ;;
  137) echo "  killed (SIGKILL): the scope's memory limit (MEM_MAX=${MEM_MAX:-24G}) or something outside; check 'journalctl --user -b | tail'." ;;
  143) echo "  terminated (SIGTERM)." ;;
  *)   echo "  an exit status that this launcher does not know; see the end of the log." ;;
esac
FAULTS_AFTER=$(journalctl -k -b --no-pager 2>/dev/null | grep -cE 'amdgpu.*(page fault|timeout|reset)')
echo "  amdgpu fault/timeout/reset lines in the kernel log: before $FAULTS_BEFORE, after $FAULTS_AFTER"
[ -x "$TOOLS/run-summary.sh" ] && sh "$TOOLS/run-summary.sh" "$LOG"
exit $CODE
