#!/bin/sh
# Runs live_selftest.exe under Wine with the native backend. Creates a Vulkan device and a window: run it yourself, with no game
# running. Output: the exe's lines, then the exit status.
#   sh crates/tessera-shim/tests/wine/run_live.sh [frames] [keep-seconds]            the old test: no window of the exe's own
#   sh crates/tessera-shim/tests/wine/run_live.sh [frames] [keep-seconds] window     the one-window test (docs/research/27-one-window.md)
#   ... window minimize                                                              the same, with a minimise and restore at frame 200
# Environment: WINDOW=title|own|off (default title; TESSERA_WINDOW), HUD=0 (no MangoHud), QUIET=0 (leave the window class's
# white background brush alone: the control run), FORCE_FAIL=drawable (the shim is told no X11 drawable exists: the fallback run), SAMPLES=0 (no compositor samples), OUT=<dir for the grim crops>.
# In the window test the runner asks the compositor (hyprctl clients -j, grim; nothing is sent to it) at three marks the exe
# prints: while presenting, after the resize, after the window was closed.
set -u
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
target=$work/target-tessera-shim/x86_64-pc-windows-msvc/debug
if pgrep -af 'victory\.ex[e]' >/dev/null; then echo 'a game runs; not starting.' >&2; exit 1; fi
export WINEPREFIX="${WINEPREFIX:-$work/prefix}" WINEDEBUG=err+all,fixme-all
export PATH="$work/target-remap/bin:$PATH"
wineserver -w 2>/dev/null
TESSERA_NATIVE_SO=$("$work/target-remap/bin/wine" winepath -w "$work/tessera-native/tessera_native.so") || exit 1
wineserver -w 2>/dev/null
export TESSERA_BACKEND=native TESSERA_NATIVE_SO
export TESSERA_DATA_DIR=$work/tessera-data
export LD_LIBRARY_PATH=$work/tessera-native${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
export TESSERA_WINDOW=${WINDOW:-title}
[ "${QUIET:-1}" = 0 ] && export TESSERA_WINDOW_QUIET=0
[ -n "${FORCE_FAIL:-}" ] && export TESSERA_WINDOW_FORCE_FAIL=$FORCE_FAIL
[ "${3:-}" = window ] && export TESSERA_WINDOW_TEST_PATTERN=1
[ "${HUD:-1}" != 0 ] && export MANGOHUD=1 MANGOHUD_CONFIG=fps,frametime,frame_timing,cpu_stats,gpu_stats,vram,ram,position=top-left,font_size=22
cd "$target" || exit 1
out=$(mktemp)
shots=${OUT:-$work/tessera-data/selftest-shots}
mkdir -p "$shots"
timeout 180 "$work/target-remap/bin/wine" ./live_selftest.exe "${1:-120}" "${2:-5}" ${3:-} ${4:-} > "$out" 2>&1 &
pid=$!
if [ "${3:-}" = window ] && [ "${SAMPLES:-1}" != 0 ]; then
    waitfor() {  # waitfor <text> <seconds>
        n=0
        while ! grep -q "$1" "$out" && kill -0 $pid 2>/dev/null && [ $n -lt $(($2 * 5)) ]; do sleep 0.2; n=$((n + 1)); done
    }
    waitfor 'MARK presenting' 90;  sleep 0.5; python3 "$here/sample_window.py" presenting "$shots"
    waitfor 'MARK resized' 60;     sleep 0.5; python3 "$here/sample_window.py" resized "$shots"
    if [ "${4:-}" = minimize ]; then
        waitfor 'MARK minimised' 60; sleep 0.2; python3 "$here/sample_window.py" minimised "$shots"
        waitfor 'MARK restored' 60;  sleep 0.2; python3 "$here/sample_window.py" restored "$shots"
    fi
    waitfor 'window closed' 60;    sleep 0.3; python3 "$here/sample_window.py" closed "$shots"
fi
wait $pid
code=$?
sed 's/\x1b\[[0-9;]*m//g' "$out"
rm -f "$out"
echo "exit status $code (0 is OK; 87 is a lost device; 86 the native backend could not start)"
exit $code
