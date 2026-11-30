#!/bin/sh
# Runs window_test.exe under Wine and polls the compositor for the window while it runs.
# Usage: run.sh <out dir> smoke|live [seconds]       Refuses to start if a game runs.
OUT=${1:?out dir}; MODE=${2:-smoke}; SECS=${3:-10}
work=${TESSERA_WORK:?set TESSERA_WORK to the work directory}
if pgrep -af 'victory\.ex[e]' >/dev/null; then echo "game running, not starting"; exit 2; fi
cd "$OUT" || exit 1
WINEPREFIX="${WINEPREFIX:-$work/prefix}" WINEDEBUG=-all timeout 30 \
  "$work/target-remap/bin/wine" ./window_test.exe "$MODE" "$SECS" > run.log 2>&1 &
pid=$!
seen=0
i=0
while kill -0 $pid 2>/dev/null && [ $i -lt 400 ]; do
  j=$(hyprctl clients -j 2>/dev/null)
  if echo "$j" | grep -q 'tessera wine-window'; then
    seen=$((seen+1))
    if [ $seen -eq 1 ] || [ $seen -eq 20 ]; then
      echo "--- hyprctl poll $i (seen $seen)"; echo "$j" | python3 -I -c '
import json,sys
for c in json.load(sys.stdin):
    if "tessera wine-window" in c["title"]:
        print({k:c[k] for k in ("address","title","class","at","size","floating","xwayland","pid","focusHistoryID","fullscreen")})'
    fi
  fi
  if [ -n "$ACTIONS" ] && [ $seen -gt 0 ]; then
    addr=$(echo "$j" | python3 -I -c '
import json,sys
for c in json.load(sys.stdin):
    if "tessera wine-window" in c["title"]: print(c["address"])')
    geo=$(echo "$j" | python3 -I -c '
import json,sys
for c in json.load(sys.stdin):
    if "tessera wine-window" in c["title"]: print("%d,%d %dx%d"%(c["at"][0],c["at"][1],c["size"][0],c["size"][1]))')
    if [ $seen -eq 25 ]; then echo "--- grim crop $geo"; grim -g "$geo" "$OUT/shot1.png"; fi
    # Hyprland (Lua config): the dispatches act on the active window, so they run only if it is ours.
    act=$(hyprctl activewindow -j | python3 -I -c 'import json,sys; print(json.load(sys.stdin).get("address"))')
    if [ $seen -eq 40 ]; then if [ "$act" = "$addr" ]; then echo "--- resize to 800x450: $(hyprctl dispatch 'hl.dsp.window.resize({ x = 800, y = 450 })')"; else echo "--- active window is not ours ($act), resize skipped"; fi; fi
    if [ $seen -eq 60 ]; then echo "--- grim crop after resize $geo"; grim -g "$geo" "$OUT/shot2.png"; fi
    if [ $seen -eq 75 ]; then if [ "$act" = "$addr" ]; then echo "--- close: $(hyprctl dispatch 'hl.dsp.window.close()')"; else echo "--- active window is not ours ($act), close skipped"; fi; fi
    if [ $seen -eq 50 ] || [ $seen -eq 74 ]; then echo "--- window now: $(echo "$j" | python3 -I -c '
import json,sys
for c in json.load(sys.stdin):
    if "tessera wine-window" in c["title"]: print(c["at"],c["size"],c["monitor"])')"; fi
  fi
  i=$((i+1)); sleep 0.05
done
wait $pid; echo "wine exit status $?"; echo "compositor polls that saw the window: $seen"
cat run.log
