#!/bin/sh
# One line for MangoHud's `exec=` entry (tools/run-tessera-live.sh): the newest `tessera-cost:` period of a live log as
# milliseconds a present, so the window shows where the renderer's time goes while the user plays.
#
#   sh tools/hud-line.sh <log>
#
# Prints "present N: wall W ms | copy C desc D fence F rec R | E ex D draws a present", or "no period yet". Reads only the
# log; the values are the period's totals divided by its presents, as in tools/run-summary.sh.
L=$1
[ -r "$L" ] || { echo "no log"; exit 0; }
tac "$L" 2>/dev/null | grep -m1 '^tessera-cost:' | awk '
{
  for (i = 2; i <= NF; i++) { split($i, kv, "="); v[kv[1]] = kv[2] }
  p = v["presents"] + 0
  if (p == 0) { print "no period yet"; exit }
  printf "present %d: wall %.0f ms | copy %.0f desc %.0f fence %.0f rec %.0f | %.1f ex %.0f draws\n", \
    v["at_present"], v["wall_ms"] / p, v["copy_ms"] / p, v["desc_ms"] / p, v["fence_ms"] / p, v["record_ms"] / p, \
    v["executes"] / p, v["draws"] / p
}
END { if (NR == 0) print "no period yet" }'
