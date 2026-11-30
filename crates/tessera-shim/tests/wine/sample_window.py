#!/usr/bin/env python3
"""Asks the compositor about the windows of the live self-test and looks at their pixels (read-only: hyprctl clients -j, grim).

    python3 sample_window.py <label> <outdir>

Prints one line per window that belongs to the test (class live_selftest.exe, or a title with "tessera"), the count, and for the
first of them the share of white pixels, the mean colour and the number of distinct colours of the grim crop of its geometry.
The crop is kept as <outdir>/<label>.png. Sends no window-manager command.
"""
import json, subprocess, sys, zlib, struct

label, outdir = sys.argv[1], sys.argv[2]
raw = subprocess.run(["hyprctl", "clients", "-j"], capture_output=True, text=True, timeout=10).stdout
clients = json.loads(raw)
mine = [c for c in clients if c.get("class", "") in ("live_selftest.exe", "tessera") or c.get("title", "") == "tessera"]
print(f"[{label}] windows of the test: {len(mine)} (of {len(clients)} clients)")
for c in mine:
    print(f"[{label}]   title={c['title']!r} class={c['class']!r} at={c['at']} size={c['size']} xwayland={c['xwayland']} mapped={c.get('mapped')} pid={c['pid']}")
if mine:
    c = mine[0]
    x, y = c["at"]
    w, h = c["size"]
    geo = f"{x},{y} {w}x{h}"
    png = f"{outdir}/{label}.png"
    subprocess.run(["grim", "-g", geo, png], check=False, timeout=20)
    ppm = subprocess.run(["grim", "-t", "ppm", "-g", geo, "-"], capture_output=True, timeout=20).stdout
    # P6 header: magic, width height, maxval, then rgb bytes.
    parts = ppm.split(b"\n", 3)
    if len(parts) == 4 and parts[0] == b"P6":
        pw, ph = map(int, parts[1].split())
        data = parts[3]
        n = pw * ph
        px = [data[i * 3 : i * 3 + 3] for i in range(0, n, max(1, n // 20000))]
        white = sum(1 for p in px if p == b"\xff\xff\xff") / len(px)
        mean = [sum(p[k] for p in px) / len(px) for k in range(3)]
        print(f"[{label}] grim {geo}: {pw}x{ph}, white share {white:.3f}, mean RGB ({mean[0]:.0f},{mean[1]:.0f},{mean[2]:.0f}), distinct colours in sample {len(set(px))}; kept {png}")
    else:
        print(f"[{label}] grim gave no usable image for {geo}")
