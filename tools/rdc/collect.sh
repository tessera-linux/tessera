#!/bin/sh
set -eu

if [ "${1:-}" = "--help" ] || [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
    printf '%s\n' "Usage: $0 CAPTURE.rdc [RUNS]" 'RUNS defaults to 5. Use 0 for action metadata only.'
    [ "${1:-}" = "--help" ] && exit 0
    exit 2
fi

RDC_FILE=$(realpath -- "$1")
test -f "$RDC_FILE"
RDC_RUNS=${2:-5}
case "$RDC_RUNS" in ''|*[!0-9]*) printf '%s\n' 'RUNS must be a nonnegative integer.' >&2; exit 2;; esac
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
umask 077
RDC_OUT=$(mktemp -d /tmp/tessera-rdc.XXXXXXXX)
scratch=${RDC_SCRATCH:-$RDC_OUT}
case "$scratch" in /tmp/*) ;; *) printf '%s\n' 'RDC_SCRATCH must be under /tmp.' >&2; exit 2;; esac
export RDC_FILE RDC_RUNS RDC_OUT

unset DISPLAY WAYLAND_DISPLAY
export QT_QPA_PLATFORM=offscreen QT_QPA_PLATFORMTHEME=generic QT_STYLE_OVERRIDE=Fusion
export XDG_RUNTIME_DIR="$RDC_OUT/runtime" XDG_CONFIG_HOME="$RDC_OUT/config"
export XDG_DATA_HOME="$RDC_OUT/data" XDG_CACHE_HOME="$scratch/xdg/cache"
export XDG_STATE_HOME="$RDC_OUT/state" TMPDIR="$RDC_OUT"
export VK_DRIVER_FILES="${VK_DRIVER_FILES:-/usr/share/vulkan/icd.d/radeon_icd.json}"
mkdir -p "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME/qrenderdoc" "$XDG_CACHE_HOME" "$XDG_STATE_HOME"
cat > "$XDG_DATA_HOME/qrenderdoc/UI.config" <<'JSON'
{"rdocConfigData": 1, "Analytics_TotalOptOut": true, "Analytics_ManualCheck": false,
 "CheckUpdate_AllowChecks": false, "Python_DebugEnabled": false, "Python_LaunchVSCode": false,
 "ConfigSettings": {"modern.config.ported": true}}
JSON

printf '%s\n' "$RDC_OUT"
while :; do
    if pgrep -f '(diag|release)/victory.exe run' >/dev/null; then
        sleep 30
    else
        gate_status=$?
        [ "$gate_status" -eq 1 ] && break
        printf 'pgrep failed with status %s.\n' "$gate_status" >&2
        exit "$gate_status"
    fi
done
cd "$RDC_OUT"
if qrenderdoc --python "$script_dir/collect.py" >qt.log 2>&1 && test -f metadata.json; then
    exit 0
fi
test ! -f progress.txt || cat progress.txt >&2
cat qt.log >&2
exit 1
