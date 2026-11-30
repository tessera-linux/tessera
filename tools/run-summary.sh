#!/bin/sh
# One fixed table from a tessera run log (boot or live).
#   sh tools/run-summary.sh <log>
# Reads only the log (colour codes are stripped first). Every figure is a count or a last value of a line the run wrote; a line
# the run did not write leaves its field at "-". Cumulative counters are turned into per-bucket figures here.
log=${1:?usage: run-summary.sh <log>}
[ -r "$log" ] || { echo "cannot read $log" >&2; exit 1; }
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
function num(s) { gsub(/[^0-9.]/, "", s); return s + 0 }
function field(line, key,   m) {                  # the number after "key=" or "key "
  if (match(line, key "[= ]+[0-9.]+")) { m = substr(line, RSTART, RLENGTH); sub("^" key "[= ]+", "", m); return m + 0 }
  return -1
}
/tessera-shim: presents=/ {
  n = field($0, "presents"); e = field($0, "elapsed"); b = int(e / 30)
  pres[b] = n; el[b] = e; if (b > maxb) maxb = b
  ex[b] = field($0, "executes"); lastpres = n; lastel = e
  unf = field($0, "unfilled_calls"); wf = field($0, "write_failures")
  guarded = field($0, "guarded_stores"); wpm = field($0, "wpm_stores")
  chits = field($0, "bop_cache_hits"); cmiss = field($0, "bop_cache_misses"); cinv = field($0, "bop_cache_invalidations"); cnot = field($0, "bop_cache_notices")
  rcount = field($0, "bop_region_count"); rmin = field($0, "bop_region_min_mib"); rmax = field($0, "bop_region_max_mib")
  if (match($0, /rss=[0-9]+ MiB private=[0-9]+ MiB/)) { mem = substr($0, RSTART, RLENGTH); memb[b] = mem }
  if (match($0, /pool_xmem=1[^;]*/)) poolline = substr($0, RSTART, RLENGTH)
  if (match($0, /shim retains:[^;]*;[^;]*;[^;]*/)) retained = substr($0, RSTART, RLENGTH)
  if (match($0, /native=[a-zA-Z]+ submitted=[^;]*/)) native = substr($0, RSTART, RLENGTH)
}
/tessera: records so far/ {
  n = field($0, "present"); d = field($0, "draws"); x = field($0, "dispatches")
  drw[n] = d; dsp[n] = x; if (n > recmax) recmax = n
  recpres[++nrec] = n; recdraw[nrec] = d; recdisp[nrec] = x; recel[nrec] = lastel
}
/tessera-live: present [0-9]+:/ {
  live = 1; lastlive = $0
  n = $0; sub(/.*tessera-live: present /, "", n); sub(/:.*/, "", n)
  lp[++nlive] = n + 0; li[nlive] = field($0, "draws issued"); ld[nlive] = field($0, "dropped"); lel[nlive] = lastel
}
/tessera-live: DEVICE LOST/ { lost = $0 }
/tessera-present: n=[0-9]/ { trace_lines++ }
/tessera-live: window up|tessera-live: no window|tessera-live: the window is closed|tessera-window:/ { winlines = winlines "\n  " substr($0, index($0, "tessera-")) }
/tessera-live: device / { devline = substr($0, index($0, "tessera-live:")) }
/tessera-live: present limit/ { limitline = substr($0, index($0, "tessera-live:")) }
/tessera-shim: native renderer up/ { up = substr($0, index($0, "tessera-shim:")) }
/the native backend cannot start/ { cannot = substr($0, index($0, "tessera")) }
/tessera-shim: .*returned 0x/ { refused++ }
/tessera-shim: STALL/ { stalls++; stallline = substr($0, index($0, "tessera-shim:")) }
/tessera-shim: BREAKPOINT|BREAKPOINT in the title/ { bp++ }
/[Ee]xception|panicked|Unhandled|access violation|SIGSEGV/ { if ($0 !~ /unwritable memory/) { exc++; if (exc <= 3) excline[exc] = substr($0, 1, 200) } }
/tessera-shim: unfilled calls/ { unfhead = substr($0, index($0, "tessera-shim:")); unftop = ""; collecting = 1; next }
collecting && /tessera-shim:   [0-9]+ x / { unftop = unftop "\n    " substr($0, index($0, "tessera-shim:") + 14); next }
collecting && !/tessera-shim:   [0-9]+ x / { collecting = 0 }
/first Present after/ { first = substr($0, index($0, "first Present")) }
/tessera-shim: device created/ { created = substr($0, index($0, "device created")) }
END {
  print "RUN SUMMARY"
  print "================================================================"
  if (created != "") print "device: " created
  if (up != "") print "native: " up
  if (cannot != "") print "NATIVE BACKEND DID NOT START: " cannot
  if (devline != "") print "renderer: " devline
  printf "elapsed (shim clock, last presents line): %s s; presents: %s; %s\n", (lastel == "" ? "-" : lastel), (lastpres == "" ? "-" : lastpres), (first == "" ? "no first-Present line" : first)
  print ""
  print "presents by 30 s bucket (a line every 60 presents, so a bucket is the span between the last line of the bucket before it and its own)"
  printf "%-9s %9s %9s %8s %10s   %s\n", "bucket", "presents", "end at s", "rate/s", "executes", "process memory at its last line"
  pp = 0; pe = 0; px = 0
  for (b = 0; b <= maxb; b++) {
    if (!(b in pres)) { printf "%-9s %9s %9s %8s %10s\n", sprintf("%d-%d s", b * 30, b * 30 + 30), "-", "-", "-", "-"; continue }
    dp = pres[b] - pp; de = el[b] - pe
    printf "%-9s %9d %9.1f %8.1f %10d   %s\n", sprintf("%d-%d s", b * 30, b * 30 + 30), dp, el[b], (de > 0 ? dp / de : 0), ex[b] - px, (b in memb ? memb[b] : "-")
    pp = pres[b]; pe = el[b]; px = ex[b]
  }
  print ""
  print "draws and dispatches per frame (from the backend counters; per bucket, between its record lines)"
  if (nrec > 0) {
    printf "%-9s %12s %12s %12s %12s\n", "bucket", "draws", "dispatches", "draws/frame", "disp/frame"
    pn = 0; pd = 0; px2 = 0
    for (b = 0; b <= maxb; b++) {
      last = 0
      for (i = 1; i <= nrec; i++) if (int(recel[i] / 30) == b) last = i
      if (!last) continue
      dn = recpres[last] - pn
      printf "%-9s %12d %12d %12.1f %12.1f\n", sprintf("%d-%d s", b * 30, b * 30 + 30), recdraw[last] - pd, recdisp[last] - px2, (dn > 0 ? (recdraw[last] - pd) / dn : 0), (dn > 0 ? (recdisp[last] - px2) / dn : 0)
      pn = recpres[last]; pd = recdraw[last]; px2 = recdisp[last]
    }
    printf "total: %d draws, %d dispatches over %d presents\n", recdraw[nrec], recdisp[nrec], recpres[nrec]
  } else if (nlive > 0) {
    printf "%-9s %12s %12s\n", "present", "issued", "dropped"
    for (i = 1; i <= nlive; i++) printf "%-9d %12d %12d\n", lp[i], li[i], ld[i]
    print "(issued and dropped are cumulative draws and dispatches of the live renderer)"
  } else print "  no record counters in this log"
  print ""
  print "problems"
  printf "  refusals (invalid-argument lines the shim wrote, \"returned 0x\"): %d\n", refused
  printf "  unfilled-slot calls: %s", (unf == "" ? "-" : unf)
  printf "   write failures: %s\n", (wf == "" ? "-" : wf)
  if (guarded != "" && guarded >= 0 && wpm >= 0) printf "  bottom-of-pipe stores (cumulative): %d guarded, %d WriteProcessMemory attempts\n", guarded, wpm
  if (chits != "" && chits >= 0 && (chits + cmiss + cnot) > 0) {
    printf "  bottom-of-pipe query cache (cumulative): %d hits, %d misses (queries made), %d entries dropped, %d notices received\n", chits, cmiss, cinv, cnot
    if (rcount > 0) printf "  cache-filling queries: %d regions, uniform region size min %.3f MiB, max %.3f MiB\n", rcount, rmin, rmax
  }
  if (unfhead != "") { print "  last unfilled report: " unfhead; if (unftop != "") print "  top slots:" unftop }
  printf "  exceptions or panics in the log: %d\n", exc
  for (i = 1; i <= exc && i <= 3; i++) print "    " excline[i]
  printf "  breakpoints in the title: %d\n", bp
  printf "  stall reports (no Present for 30 s): %d\n", stalls
  if (stallline != "") print "    last: " stallline
  if (lost != "") print "  DEVICE LOST: " lost
  if (trace_lines > 0) printf "  tessera-present trace lines (TESSERA_LIVE_PRESENT_TRACE): %d\n", trace_lines
  if (retained != "") { print ""; print "memory the shim retains (last line): " retained }
  if (poolline != "") {
    # The pool bridge (TESSERA_POOL_XMEM=1; docs/research/33-pool-bridge.md). Cumulative figures from the last presents line.
    print ""
    print "pool bridge (last presents line; cumulative; per-frame bridge time is in the ledger below)"
    m = split(poolline, pt, " ")
    for (i = 1; i <= m; i++) if (pt[i] ~ /=/) { k = pt[i]; sub(/=.*/, "", k); v = pt[i]; sub(/^[^=]*=/, "", v); pv[k] = v }
    printf "  backend wired: %s   notices handled: %s\n", (pv["pool_wired"] == 1 ? "yes" : "NO (stub)"), pv["pool_notices"]
    printf "  overlays done: %s views, %s pages; failed: %s views\n", pv["pool_overlays"], pv["pool_overlay_pages"], pv["pool_overlays_failed"]
    failed = ""
    for (k in pv) if (k ~ /^pool_failed:/) failed = failed " " substr(k, 13) "=" pv[k]
    printf "  failed by reason:%s\n", (failed == "" ? " none" : failed)
    printf "  bytes still on Wine views: %s   bytes on pool pages: %s\n", pv["pool_bytes_on_wine"], pv["pool_bytes_on_pool"]
    printf "  checksum: %s pages checked, %s mismatches in the copy window, %s mismatches after the copy\n", pv["pool_checks"], pv["pool_mismatch_race"], pv["pool_mismatch_copy"]
    printf "  batches %s (failed %s); forgets %s (%s pages, failed %s); sections %s (failed %s); notices outside the record %s; kernel writes over pool views %s\n", pv["pool_batches"], pv["pool_batches_failed"], pv["pool_forgets"], pv["pool_forgotten_pages"], pv["pool_forgets_failed"], pv["pool_sections"], pv["pool_sections_failed"], pv["pool_unknown"], pv["pool_kernel_writes_on_pool"]
    printf "  bridge time since the start: %s ms summed over threads, %s ms on the presenting thread\n", pv["pool_bridge_ms"], pv["pool_bridge_ms_presenting"]
  }
  if (live) {
    print ""
    print "live renderer (last of its present lines)"
    l = lastlive; sub(/.*tessera-live: /, "", l)
    # The copy stage figure of this line was cumulative and was misread as per frame; it is now in the cost table below.
    printf "  draws issued: %s   dropped: %s\n", (match(l, /draws issued [0-9]+/) ? num(substr(l, RSTART + 13, RLENGTH - 13)) : "-"), (match(l, /dropped [0-9]+/) ? num(substr(l, RSTART + 8, RLENGTH - 8)) : "-")
    if (match(l, /unready pipelines [0-9]+, preflight refused [0-9]+/)) print "  " substr(l, RSTART, RLENGTH)
    if (match(l, /textures [0-9]+ charged \([^)]*\), [0-9]+ refused over the budget \([^)]*\)/)) print "  " substr(l, RSTART, RLENGTH)
    if (match(l, /image memory [0-9.]+ GiB/)) print "  device " substr(l, RSTART, RLENGTH)
    if (match(l, /process rss [0-9]+ MiB/)) print "  " substr(l, RSTART, RLENGTH)
    if (match(l, /window .*$/)) print "  " substr(l, RSTART, RLENGTH)
    if (native != "") print "  backend counters (shim line): " native
    if (limitline != "") print "  " limitline
    if (winlines != "") print "  window lines:" winlines
  }
}'

# The frame ledger (tessera-shim/src/ledger.rs): one line every 60 presents, each carrying its figures per frame after " | ".
# Averaged here over the last 600 presents (the last 10 lines) and, with FROM_S and TO_S set, over the lines whose shim clock
# (seconds since the device was made) lies in (FROM_S, TO_S]. Each line is one equally weighted period of 60 presents.
FROM_S=${FROM_S:-} TO_S=${TO_S:-} sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
function num(s) { gsub(/[^0-9.]/, "", s); return s + 0 }
/tessera-shim: frame ledger:/ {
  n++; at[n] = 0
  if (match($0, /at=[0-9.]+s/)) at[n] = num(substr($0, RSTART + 3, RLENGTH - 3))
  tail = substr($0, index($0, " | ") + 3)
  m = split(tail, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1); v = substr(tok[i], e + 1) + 0
    val[n, k] = v; keys[k] = 1
    if (k ~ /^handle_(value|count):/) { hv[k] = v }
  }
  last = $0
}
function report(title, lo, hi,   k, cnt, i, sum, names, c, j, t, tmp, nk) {
  cnt = hi - lo + 1
  if (cnt < 1) { print title ": no ledger lines"; return }
  printf "%s: %d periods of 60 presents (shim clock %.0f to %.0f s)\n", title, cnt, (lo > 1 ? at[lo - 1] : 0), at[hi]
  nk = 0
  for (k in keys) {
    sum = 0; c = 0
    for (i = lo; i <= hi; i++) if ((i, k) in val) { sum += val[i, k]; c++ }
    if (c == 0) continue
    avg[k] = sum / cnt; names[++nk] = k
  }
  # Sort the millisecond figures by size, the call counts (names ending in #) and the rest after them.
  for (i = 1; i <= nk; i++) for (j = i + 1; j <= nk; j++) if (avg[names[j]] > avg[names[i]]) { t = names[i]; names[i] = names[j]; names[j] = t }
  printf "  per frame: frame %.1f ms, unaccounted %.1f ms (frame time minus what the presenting thread spent in shim scopes and spans)\n", avg["frame"], avg["unaccounted"]
  printf "  on the presenting thread: shim %.1f ms, spans and title waits %.1f ms; recorded %.0f KiB\n", avg["shim_on_presenting_thread"], avg["spans_on_presenting_thread"], avg["recorded_KiB"]
  printf "  %-46s %10s %10s\n", "where (ms per frame, summed over all threads)", "ms", "calls"
  for (i = 1; i <= nk; i++) {
    k = names[i]
    if (k ~ /#$/ || k == "frame" || k == "unaccounted" || k ~ /^(shim_on|spans_on|recorded|present_thread:|lock_in:|handle_value:|handle_count:)/) continue
    if (avg[k] < 0.05 && !(k ~ /^guarded_store_/ && avg[k "#"] > 0)) continue
    printf "  %-46s %10.2f %10.1f\n", k, avg[k], avg[k "#"]
  }
  for (k in avg) if (k ~ /^lock_in:/ && avg[k] >= 0.05) printf "  lock wait inside %-29s %10.2f\n", substr(k, 9), avg[k]
  if ("present_thread:Execute" in avg) {
    printf "  %-46s %10s %10s\n", "where (ms per frame, presenting thread)", "ms", "calls"
    presenting("Execute", "Execute")
    presenting("bottom-of-pipe stores", "bottom-of-pipe_stores")
    if (avg["guarded_store_VirtualQuery#"] > 0) presenting("  guarded store VirtualQuery", "guarded_store_VirtualQuery")
    if (avg["guarded_store_exchange#"] > 0) presenting("  guarded store exchange", "guarded_store_exchange")
    presenting("CopyPageMappingsBatchX", "CopyPageMappingsBatchX")
    presenting("pool bridge (notices; inside the rows above)", "pool_bridge")
  }
  # The presenting thread by name (ledger lines of a build from 2026-11-29 evening on; older logs have none of these keys).
  named = 0
  for (i = 1; i <= nk; i++) if (names[i] ~ /^present_thread:(span|wait):[^#]*$/) named = 1
  if (named) {
    printf "  %-46s %10s %10s\n", "presenting thread, each span / kernel32 wait by name", "ms", "calls"
    for (i = 1; i <= nk; i++) {
      k = names[i]
      if (k !~ /^present_thread:(span|wait):[^#]*$/ || avg[k] < 0.005) continue
      lab = k; sub(/^present_thread:span:/, "span: ", lab); sub(/^present_thread:wait:/, "wait: ", lab)
      printf "  %-46s %10.2f %10.1f\n", lab, avg[k], avg[k "#"]
    }
    if (avg["present_thread:polls#"] > 0) printf "  %-46s %10.2f %10.1f\n", "polls (time-out 0 or Sleep(0); in no span)", avg["present_thread:polls"], avg["present_thread:polls#"]
    printf "  %-46s %10s %10s\n", "presenting thread waits by what was waited on", "ms", "calls"
    printf "  %s\n", "(kind : handle index (h<n>, first seen order; none for Sleep) : class; top 6 per period, so rows are lower bounds)"
    for (i = 1; i <= nk; i++) {
      k = names[i]
      if (k !~ /^present_thread:waitdetail:[^#]*$/ || avg[k] < 0.005 && avg[k "#"] < 0.05) continue
      lab = k; sub(/^present_thread:waitdetail:/, "", lab)
      printf "  %-46s %10.2f %10.1f\n", lab, avg[k], avg[k "#"]
    }
    hl = ""
    for (k in hv) if (k ~ /^handle_value:/) { h = substr(k, 14); hl = hl sprintf(" %s=%d%s", h, hv[k], (hv["handle_count:" h] > 0 ? "x" hv["handle_count:" h] : "")) }
    if (hl != "") print "  handle values (last line that named them; x<n> is a wait on n handles, value is the first):" hl
  } else print "  presenting thread by name: none in these lines (a log of a build before the per-name rows)"
  pbuckets_done = 0
  delete avg
}
function presenting(label, category,   key) {
  key = "present_thread:" category
  if (key in avg) printf "  %-46s %10.2f %10.1f\n", label, avg[key], avg[key "#"]
}
# For each 30 s bucket (by the shim clock at the end of a period), the top three named waits or spans, so a slow
# bucket reads against its neighbours. Needs the per-name rows; says so when the log has none.
function bucket_report(   i, k, b, nb, cnt, best, bk, r, line, any, maxb2, sorted, ranks, pick, v, lab, nm) {
  for (i = 1; i <= n; i++) {
    b = int(at[i] / 30); bn[b]++; if (b > maxb2) maxb2 = b; seenb[b] = 1
    bframe[b] += val[i, "frame"]; bsp[b] += val[i, "spans_on_presenting_thread"]
    for (k in keys) if (k ~ /^present_thread:(span|wait):[^#]*$/ && ((i, k) in val)) { bsum[b, k] += val[i, k]; bcal[b, k] += val[i, k "#"]; any = 1 }
  }
  print ""
  print "presenting thread by 30 s bucket: frame, spans and waits, then its three largest named waits or spans (ms per frame, calls per frame)"
  if (!any) { print "  no per-name presenting-thread rows in this log (a build before them)"; return }
  for (b = 0; b <= maxb2; b++) {
    if (!(b in seenb)) continue
    delete used
    line = ""
    for (r = 1; r <= 3; r++) {
      best = -1; pick = ""
      for (k in keys) if (k ~ /^present_thread:(span|wait):[^#]*$/ && !((k) in used) && ((b, k) in bsum) && bsum[b, k] > best) { best = bsum[b, k]; pick = k }
      if (pick == "") break
      used[pick] = 1
      lab = pick; sub(/^present_thread:span:/, "span ", lab); sub(/^present_thread:wait:/, "wait ", lab)
      line = line sprintf("%s%s %.1f ms (%.1f calls)", (line == "" ? "" : "; "), lab, bsum[b, pick] / bn[b], bcal[b, pick] / bn[b])
    }
    printf "  %3d-%3d s  %2d periods  frame %5.1f ms  spans+waits %5.1f ms  %s\n", b * 30, b * 30 + 30, bn[b], bframe[b] / bn[b], bsp[b] / bn[b], (line == "" ? "(no named wait or span)" : line)
  }
}
END {
  print ""
  print "FRAME LEDGER (docs/research/28-frame-brake.md)"
  print "================================================================"
  if (n == 0) { print "no frame ledger lines in this log (a run of an older build, or fewer than 61 presents)"; exit }
  report("last 600 presents", (n > 10 ? n - 9 : 1), n)
  fs = ENVIRON["FROM_S"]; ts = ENVIRON["TO_S"]
  if (fs != "" || ts != "") {
    lo = 0; hi = 0
    for (i = 1; i <= n; i++) if ((fs == "" || at[i] > fs + 0) && (ts == "" || at[i] <= ts + 0)) { if (!lo) lo = i; hi = i }
    print ""
    report("window " (fs == "" ? "start" : fs) " to " (ts == "" ? "end" : ts) " s", (lo ? lo : 1), (lo ? hi : 0))
  }
  bucket_report()
  print ""
  print "last ledger line:"
  print "  " substr(last, index(last, "tessera-shim:"), index(last, " | ") - index(last, "tessera-shim:"))
}'

# The native side's own cost per period (crates/tessera-render/src/periodic.rs, docs/research/36-period-cost.md): one
# "tessera-cost:" line per period (TESSERA_LIVE_COST_EVERY presents, default 60, 0 = off). Every figure in a line is a delta of
# its period. The tables show them per present.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
function val(k) { return (k in v) ? v[k] : 0 }
/tessera-cost: / {
  delete v
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) { e = index(tok[i], "="); if (e) v[substr(tok[i], 1, e - 1)] = substr(tok[i], e + 1) + 0 }
  p = val("presents"); if (p <= 0) next
  n++; at[n] = val("at_present"); np[n] = p
  split("wall_ms batch_ms idle_ms copy_ms record_ms desc_ms texconv_ms texup_ms bind_ms submit_ms fence_ms post_ms present_ms picture_ms defs_ms scan_ms retire_ms unaccounted_ms pipe_ms shader_ms", ms, " ")
  for (j in ms) a[n, ms[j]] = val(ms[j]) / p
  split("desc_cmp_ms desc_prep_ms desc_write_ms refresh_ms", sb, " "); for (j in sb) a[n, sb[j]] = val(sb[j]) / p
  split("copy_slots copy_read copy_changed copy_bytes desc_parts desc_parts_skipped copy_reread copy_reread_changed copy_served pipe_n shader_n texconv_n texconv_bytes texup_n texup_bytes desc_writes desc_changed draws dispatches issued dropped executes", cn, " ")
  for (j in cn) a[n, cn[j]] = val(cn[j])
}
END {
  print ""
  print "NATIVE COST PER PERIOD (tessera-cost lines; ms per present; each line holds the deltas of its period)"
  print "================================================================"
  if (n == 0) { print "no tessera-cost lines in this log (a build before them, or TESSERA_LIVE_COST_EVERY=0)"; exit }
  printf "%-8s %5s %8s %8s %8s | %7s %7s %7s %7s %7s %7s %7s %7s %7s | %8s\n", "at", "pres", "wall", "batch", "idle", "fence", "copy", "record", "desc", "texconv", "texup", "submit", "bind", "present", "unaccnt"
  for (i = 1; i <= n; i++)
    printf "%-8d %5d %8.1f %8.1f %8.1f | %7.1f %7.1f %7.1f %7.1f %7.1f %7.1f %7.1f %7.1f %7.1f | %8.1f\n", at[i], np[i], a[i, "wall_ms"], a[i, "batch_ms"], a[i, "idle_ms"], a[i, "fence_ms"], a[i, "copy_ms"], a[i, "record_ms"], a[i, "desc_ms"], a[i, "texconv_ms"], a[i, "texup_ms"], a[i, "submit_ms"], a[i, "bind_ms"], a[i, "present_ms"], a[i, "unaccounted_ms"]
  print "(wall: period wall time per present; batch: live thread busy; idle: wall minus batch, waiting for the title; unaccnt: batch minus the"
  print " named parts, which also include defs, scan, post, picture and retire; those are in the lines)"
  print ""
  printf "%-8s %5s | %7s %9s %8s %9s | %7s %7s %8s | %8s %8s %7s %7s | %8s %8s\n", "at", "pres", "pipe_n", "pipe_ms", "shdr_n", "shdr_ms", "tcnv_n", "tup_n", "tex MiB", "dwrites", "dchgd", "draws", "disp", "slotsrd", "slotschg"
  print "(per present: the ms columns of pipe and shdr (worker threads, overlapping), dwrites, dchgd, draws, disp, slotsrd, slotschg; counts n and tex MiB are period totals)"
  for (i = 1; i <= n; i++) {
    p = np[i]
    printf "%-8d %5d | %7d %9.2f %8d %9.2f | %7d %7d %8.1f | %8.1f %8.1f %7.1f %7.1f | %8.1f %8.1f\n", at[i], p, a[i, "pipe_n"], a[i, "pipe_ms"], a[i, "shader_n"], a[i, "shader_ms"], a[i, "texconv_n"], a[i, "texup_n"], (a[i, "texconv_bytes"] + a[i, "texup_bytes"]) / 1048576, a[i, "desc_writes"] / p, a[i, "desc_changed"] / p, a[i, "draws"] / p, a[i, "dispatches"] / p, a[i, "copy_read"] / p, a[i, "copy_changed"] / p
  }
  print ""
  print "DESCRIPTOR AND REFRESH PARTS (ms per present, all inside desc; the rest of desc is sampler heaps and what no timer names)"
  printf "%-8s %5s | %8s %8s %8s %8s | %10s %10s | %8s %8s %8s\n", "at", "pres", "cmp", "prep", "write", "refresh", "parts", "skipped", "reread", "rr chgd", "served"
  for (i = 1; i <= n; i++) {
    p = np[i]
    printf "%-8d %5d | %8.1f %8.1f %8.1f %8.1f | %10.0f %10.0f | %8.1f %8.1f %8.1f\n", at[i], p, a[i, "desc_cmp_ms"], a[i, "desc_prep_ms"], a[i, "desc_write_ms"], a[i, "refresh_ms"], a[i, "desc_parts"] / p, a[i, "desc_parts_skipped"] / p, a[i, "copy_reread"] / p, a[i, "copy_reread_changed"] / p, a[i, "copy_served"] / p
  }
}'

# Who asks the copy stage for title memory (crates/tessera-render/src/sites.rs): one "tessera-stage:" line after each
# "tessera-cost:" line, with tokens name=calls/asked/read/changed/ms/max (deltas of the period; max is the largest single range
# of the period, in 64 KiB slots). The table shows the sum over the whole log per site, per present.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-stage: / {
  pres = 0
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1); x = substr(tok[i], e + 1)
    if (k == "presents") { pres = x + 0; continue }
    if (k == "at_present") continue
    split(x, f, "/")
    if (!(k in seen)) { seen[k] = 1; order[++ns] = k }
    calls[k] += f[1]; asked[k] += f[2]; rd[k] += f[3]; chg[k] += f[4]; msum[k] += f[5]; if (f[6] + 0 > mx[k] + 0) mx[k] = f[6]; rr[k] += f[7]; rrc[k] += f[8]
  }
  total += pres; lines++
}
END {
  print ""
  print "COPY STAGE BY CALL SITE (tessera-stage lines; per present, over " total " presents in " lines " periods)"
  print "================================================================"
  if (lines == 0) { print "no tessera-stage lines in this log (a build before them, or TESSERA_LIVE_COST_EVERY=0)"; exit }
  printf "%-14s %9s %9s %9s %9s %9s %9s %9s %9s\n", "site", "calls", "asked", "read", "changed", "ms", "max range", "reread", "rr chgd"
  for (i = 1; i <= ns; i++) {
    k = order[i]
    printf "%-14s %9.1f %9.1f %9.1f %9.1f %9.2f %9d %9.1f %9.2f\n", k, calls[k] / total, asked[k] / total, rd[k] / total, chg[k] / total, msum[k] / total, mx[k], rr[k] / total, rrc[k] / total
  }
  print "(asked: slots the calls named, repeats within a submission included; read: slots whose bytes were read; changed: of those, new; max range: the"
  print " largest single range of any period, in slots; the read column sums to the copy_read of the tessera-cost lines)"
  print "(reread: slots read that an earlier submission of the same present had read; rr chgd: of those, slots whose title bytes had changed with the"
  print " same page shown = what TESSERA_STAGE_PER=present would have served stale for the rest of the present; both 0 in logs from before the counters)"
}'

# Where the descriptor write time goes (crates/tessera-render/src/periodic.rs, `format_desc_line`): one "tessera-desc:" line per
# period, after the "tessera-cost:" line. Sums over the whole log; the ms figures are per present.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-desc: / {
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    s[substr(tok[i], 1, e - 1)] += substr(tok[i], e + 1) + 0
  }
  lines++
}
END {
  if (lines == 0) exit
  p = s["presents"]; if (p <= 0) exit
  print ""
  print "DESCRIPTOR WRITE STEPS (tessera-desc lines; " lines " periods, " p " presents; ms per present)"
  print "================================================================"
  printf "vkGetDescriptorEXT buffer: %d calls, %.2f ms; image: %d calls, %.2f ms\n", s["get_buf_n"], s["get_buf_ms"] / p, s["get_img_n"], s["get_img_ms"] / p
  printf "ensure_range from descriptor writes: %d calls (%d skipped by TESSERA_DESC_ENSURE_DEDUP), %.2f ms without the copy stage\n", s["ensure_n"], s["ensure_skipped"], s["ensure_rest_ms"] / p
  printf "distinct (address, range) pairs per sync, summed: %d; distinct (type, address, range, format) keys: %d\n", s["ensure_pairs"], s["desc_keys"]
  printf "changed slots rewritten with the bytes they already held: %d\n", s["desc_same"]
}'

# Whether the reach set of a submission could bound the descriptor heap read (crates/tessera-render/src/reachstat.rs): one
# "tessera-reach:" line per period. Sums over the whole log, all heaps added together; reach_slots and reach_parts are sum/max.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-reach: / {
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1); x = substr(tok[i], e + 1)
    if (k == "reach_parts" || k == "reach_slots") { split(x, f, "/"); s[k] += f[1]; if (f[2] + 0 > mx[k] + 0) mx[k] = f[2]; continue }
    if (k ~ /^(syncs|whole|bounded|empty|cum_whole|changed_whole|changed_in|changed_out|rr_whole|rr_in|rr_out)$/) s[k] += x
    if (k == "parts") parts = x
  }
  lines++
}
END {
  if (lines == 0) exit
  print ""
  print "REACH VERSUS HEAP READ (tessera-reach lines; " lines " periods, totals)"
  print "================================================================"
  printf "syncs %d: heap-wide %d, bounded %d (empty %d), cumulative reach whole at %d\n", s["syncs"], s["whole"], s["bounded"], s["empty"], s["cum_whole"]
  printf "bounded reach, 64 KiB parts of %s: mean %.1f, max %d; changed parts: inside %d, outside %d (heap-wide syncs: %d)\n", parts, (s["bounded"] ? s["reach_parts"] / s["bounded"] : 0), mx["reach_parts"], s["changed_in"], s["changed_out"], s["changed_whole"]
  printf "changed re-reads: inside %d, outside %d (heap-wide syncs: %d); ranges are in the lines\n", s["rr_in"], s["rr_out"], s["rr_whole"]
}'

# What a reach-bounded descriptor heap read (TESSERA_DESC_READ=reach) would have skipped, from a TESSERA_DESC_READ=check run
# (crates/tessera-render/src/descread.rs): one "tessera-reach-check:" line per period. Sums over the whole log, all heaps added together.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-reach-check: / {
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1); x = substr(tok[i], e + 1)
    if (k == "late_syncs") { split(x, f, "/"); s[k] += f[1]; if (f[2] + 0 > mx + 0) mx = f[2]; continue }
    if (k ~ /^(syncs|parts|parts_read|out_parts|out_slots|miss_parts|miss_slots|risk_parts|risk_slots|again|late|late_1|late_2_3|late_4_up|stale_end)$/) s[k] += x
  }
  lines++
}
END {
  if (lines == 0) exit
  print ""
  print "REACH-BOUNDED READ CHECK (tessera-reach-check lines; " lines " periods, totals)"
  print "================================================================"
  printf "syncs %d: parts a reach-bounded read would read %d of %d (%.1f%%)\n", s["syncs"], s["parts_read"], s["parts"], (s["parts"] ? 100 * s["parts_read"] / s["parts"] : 0)
  printf "skipped parts that held a changed slot: %d (%d slots); changed again while waiting: %d\n", s["out_parts"], s["out_slots"], s["again"]
  printf "MISS (changed slot inside the submission'"'"'s own windows in a skipped part; must be 0): %d parts, %d slots\n", s["miss_parts"], s["miss_slots"]
  printf "RISK (changed slots in skipped parts that the cumulative reach holds): %d slots in %d parts\n", s["risk_slots"], s["risk_parts"]
  printf "picked up late by a later reach: %d (waited 1 sync: %d, 2-3: %d, 4+: %d; mean %.1f, max %d); still waiting at the end of the present: %d\n", s["late"], s["late_1"], s["late_2_3"], s["late_4_up"], (s["late"] ? s["late_syncs"] / s["late"] : 0), mx, s["stale_end"]
}'

# Why draws and dispatches were dropped (crates/tessera-render/src/drops.rs): one "tessera-drops:" line per period, with
# the period's issued and dropped totals and one key=graphics/compute pair per cause that dropped anything. The table sums
# the whole log; "dropped" also counts drops of calls that are not draws or dispatches (binds, clears, copies, writes),
# which no key covers, so graphics and compute need not add up to it.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-drops: / {
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1); x = substr(tok[i], e + 1)
    if (k ~ /^(at_present|presents)$/) continue
    if (k ~ /^(issued|dropped|graphics|compute)$/) { s[k] += x; continue }
    split(x, f, "/")
    if (!(k in seen)) { seen[k] = 1; order[++ns] = k }
    g[k] += f[1]; c[k] += f[2]
  }
  lines++
}
END {
  if (lines == 0) exit
  print ""
  print "DROPS BY REASON (tessera-drops lines; " lines " periods, totals)"
  print "================================================================"
  printf "issued %d, dropped %d: of the dropped, draws and dispatches graphics %d, compute %d (the rest, if any, is calls that are not draws or dispatches)\n", s["issued"], s["dropped"], s["graphics"], s["compute"]
  printf "%-26s %9s %9s\n", "reason", "graphics", "compute"
  for (i = 1; i <= ns; i++) {
    k = order[i]
    printf "%-26s %9d %9d\n", k, g[k], c[k]
  }
}'

# The indirect clamp's batches by class (crates/tessera-render/src/clampstat.rs, docs/research/43-clamp-cost.md): one
# "tessera-clamp:" line per period, after the "tessera-drops:" line. `outside`: argument range and count word both
# outside the submission's written sets, so the command could be clamped once at submission start (option (b));
# `overlap`: argument or count range sharing a byte with a written set; `count_unchecked`: commands with a count word,
# which today's writability test (gpu_args) never looks at. `batches_left`: batches holding at least one overlap
# command, what would remain of the batches under option (b). Sums over the whole log.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-clamp: / {
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1)
    if (k ~ /^(at_present|presents)$/) continue
    s[k] += substr(tok[i], e + 1) + 0
  }
  lines++
}
END {
  if (lines == 0) exit
  print ""
  print "INDIRECT CLAMP BATCHES BY CLASS (tessera-clamp lines; " lines " periods, totals)"
  print "================================================================"
  printf "batches %d bounding %d commands: outside the written sets %d (movable to one batch at submission start), overlapping %d\n", s["batches"], s["commands"], s["outside"], s["overlap"]
  printf "commands with a count word (the writability test never looks at it): %d\n", s["count_unchecked"]
  printf "batches that would remain if every outside command moved: %d of %d\n", s["batches_left"], s["batches"]
}'

# The pool mirror's binds in shared mode (crates/tessera-render/src/poolstat.rs): one "tessera-pool:" line per period.
# `unbound_at_use`: gpu_view_shared calls that named a pooled slot that was not bound to its page; `unbinds_of_bound`:
# null binds queued for a bound slot; `remaps_after_bind`: maps of a slot that had a bind. Sums over the whole log.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-pool: / {
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1)
    if (k ~ /^(at_present|presents)$/) continue
    s[k] += substr(tok[i], e + 1) + 0
  }
  lines++
}
END {
  if (lines == 0) exit
  print ""
  print "POOL MIRROR BINDS (tessera-pool lines; " lines " periods, totals)"
  print "================================================================"
  printf "gpu_view_shared calls %d, of which named an unbound pooled slot %d\n", s["views"], s["unbound_at_use"]
  printf "page binds queued %d, page checks already bound %d\n", s["ensured"], s["already_bound"]
  printf "null binds queued for a bound slot %d, unbinds skipped (keep binds) %d, maps of a bound slot %d\n", s["unbinds_of_bound"], s["skipped_unbinds"], s["remaps_after_bind"]
}'

# Read-back of GPU copies into title memory (crates/tessera-render/src/readback.rs, TESSERA_LIVE_READBACK=1): one
# "tessera-readback:" line per period, beside the "tessera-drops:" line. Sums over the whole log.
sed 's/\x1b\[[0-9;]*m//g' "$log" | awk '
/tessera-readback: / {
  m = split($0, tok, " ")
  for (i = 1; i <= m; i++) {
    e = index(tok[i], "="); if (!e) continue
    k = substr(tok[i], 1, e - 1)
    if (k ~ /^(at_present|presents)$/) continue
    s[k] += substr(tok[i], e + 1) + 0
  }
  lines++
}
END {
  if (lines == 0) exit
  print ""
  print "READ-BACK INTO TITLE MEMORY (tessera-readback lines; " lines " periods, totals)"
  print "================================================================"
  printf "copies landed %d, bytes %d, failed %d, refused for the cap %d, time %.2f ms\n", s["readback_copies"], s["readback_bytes"], s["readback_failed"], s["readback_capped"], s["readback_ms"]
}'
