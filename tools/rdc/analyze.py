#!/usr/bin/env python3
"""Analyze pre-extracted RenderDoc action metadata and GPU counter CSVs offline."""
import argparse
import csv
import json
import math
import re
import statistics
from collections import Counter
from pathlib import Path

STAGES = re.compile(r'\[(?:CS|MS|AS|VS|PS|GS|HS|DS)\s+([0-9a-fA-F]{16})\b')
TERRAIN = {'262bd4d6e2421259':'terrain mesh df4b2c77', '686bff8e7fa37041':'terrain mesh a6a6702e', '81fd98e00c40c6d4':'terrain mesh ab86c58d'}
META = ('copyrenderpass', 'clearuav', 'blitswapchain')

def read_csv(path):
    with path.open(newline='') as f:
        return list(csv.DictReader(f))

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('scratch', type=Path)
    p.add_argument('--metadata', type=Path)
    p.add_argument('--map', type=Path, required=True, help='existing FNV-to-name metadata map')
    p.add_argument('--out', type=Path)
    args = p.parse_args()
    meta = args.metadata or args.scratch
    out = (args.out or args.scratch / 'analysis').resolve()
    if out == Path('/tmp') or not out.is_relative_to('/tmp'):
        p.error('analysis output must be in a directory under /tmp')
    rows = read_csv(meta / 'actions.csv')
    if len(rows) < 100:
        raise SystemExit('Incomplete action metadata; refusing to classify')
    resources = json.loads((meta / 'resources.json').read_text())
    byid = {int(r['eid']): r for r in rows}
    shaders = dict(TERRAIN)
    for line in args.map.read_text().splitlines():
        bits = line.split(maxsplit=2)
        if len(bits) == 3:
            shaders[bits[0].lower()] = bits[2]
    files = sorted(args.scratch.glob('run-*.csv'), key=lambda f: int(f.stem.removeprefix('run-')))
    if len(files) < 5:
        raise SystemExit('Expected at least five timing runs')
    sample_count = len(files)
    timings = []
    for f in files:
        d = {}
        for row in read_csv(f):
            eid = int(row['eid']); val = float(row['seconds'])
            if eid in d or not math.isfinite(val) or val < 0:
                raise SystemExit(f'Invalid or duplicate timing at {f}:{eid}')
            d[eid] = val
        timings.append(d)
    def ancestors(row):
        seen = set()
        while row and int(row.get('parent') or 0) not in seen:
            pid = int(row.get('parent') or 0)
            if not pid or pid not in byid: break
            seen.add(pid); row = byid[pid]
            yield row
    def describe(rid):
        v = resources.get(str(rid), ['', None])
        return v
    pending = {}
    events = []
    for row in rows:
        kind = row['kind'].lower(); marker = row.get('marker', '') or ''
        if kind not in ('draw', 'dispatch', 'copy', 'clear', 'resolve'):
            if STAGES.search(marker) and row.get('api') == 'vkCmdInsertDebugUtilsLabelEXT':
                pending[row.get('parent')] = marker
            continue
        scoped = [marker] + [a.get('marker', '') or '' for a in ancestors(row)]
        # Consume the nearest pending PSO label once, in the same marker scope.
        # Barriers may intervene; never carry a label into a different scope.
        if kind in ('draw', 'dispatch'):
            for scope in [row.get('parent')] + [a.get('parent') for a in ancestors(row)]:
                label = pending.get(scope, '')
                compatible = ('[CS ' in label) if kind == 'dispatch' else any('['+stage+' ' in label for stage in ('MS','VS','AS','GS','DS','HS'))
                if compatible:
                    scoped.append(pending.pop(scope)); break
        labels = ' | '.join(x for x in scoped if x)
        low = labels.lower()
        hashes = [h.lower() for h in STAGES.findall(labels)]
        names = [shaders[h] for h in hashes if h in shaders]
        if 'blitswapchain' in low:
            cls, reason = 'C', 'vkd3d presentation marker'
        elif 'c35d9c709f03dcce' in hashes:
            cls, reason = 'B', 'VIctory indirect argument clamp (NOTES.md:240)'
        elif any(x in low for x in META[:2]):
            cls, reason = 'B', 'vkd3d internal operation marker'
        elif names:
            cls, reason = 'A', 'exact known title shader hash'
        elif kind == 'draw' and '[MS ' in labels and 'renderpass' in low:
            cls, reason = 'A', 'game mesh-stage PSO within render pass; debug pixel shader may be substituted'
        else:
            cls, reason = 'C', 'ownership unproven'
        eid = int(row['eid']); values = [d.get(eid) for d in timings]
        valid = [v for v in values if v is not None]
        event = dict(row)
        event.update({'class':cls, 'reason':reason, 'scoped_labels':labels, 'hashes':' '.join(hashes),
                      'names':' | '.join(names), 'samples':len(valid),
                      'median_ms':statistics.median(valid)*1000 if valid else None,
                      'runs_ms':[v*1000 if v is not None else None for v in values],
                      'targets':{x:describe(x) for x in (row.get('color','').split() + [row.get('depth','')]) if x and x != '0'}})
        events.append(event)
    # Bound pipeline object propagates an observed unambiguous title or clamp label.
    evidence = {}
    for e in events:
        key = (e['kind'], e['pipeline'])
        if e['pipeline'] != '0' and e['class'] in ('A', 'B'):
            evidence.setdefault(key, set()).add((e['class'], e['reason'], e['names']))
    for e in events:
        key = (e['kind'], e['pipeline'])
        candidates = evidence.get(key, set())
        classes = {v[0] for v in candidates}
        if e['class'] == 'C' and e['reason'] == 'ownership unproven' and len(classes) == 1:
            e['class'] = next(iter(classes))
            e['reason'] = 'same bound pipeline as scoped evidence'
            names = sorted({v[2] for v in candidates if v[2]})
            e['names'] = ' | '.join(names)
    out.mkdir(parents=True, exist_ok=True)
    with (out / 'events.json').open('w') as f: json.dump(events, f, indent=2)
    def per_run(group):
        return [math.fsum(e['runs_ms'][i] or 0 for e in group) for i in range(sample_count)]

    totals = {c: per_run([e for e in events if e['class'] == c]) for c in 'ABC'}
    kind_totals = {
        f'{c}:{k}': per_run([e for e in events if e['class'] == c and e['kind'] == k])
        for c in 'ABC'
        for k in ('draw', 'dispatch', 'copy', 'clear', 'resolve')
    }
    eventids = {int(e['eid']) for e in events}
    report = {'warning':'Counter intervals can overlap; sums are not wall time. C includes unresolved ownership.',
              'run_files':[str(x) for x in files], 'timing_rows':[len(t) for t in timings],
              'timed_ids_missing_from_actions':[len(set(t)-set(byid)) for t in timings],
              'timed_ids_not_classified':[len(set(t)-eventids) for t in timings],
              'event_counts':dict(Counter(e['class'] for e in events)),
              'counts_by_class_kind':dict(Counter(e['class']+':'+e['kind'] for e in events)),
              'class_sums_ms_by_run':totals,
              'class_kind_sums_ms_by_run':kind_totals,
              'all_counter_sums_ms_by_run':[math.fsum(run.values()) * 1000 for run in timings],
              'C_reasons':dict(Counter(e['reason'] for e in events if e['class']=='C')),
              'events_missing_samples':sum(e['samples'] < sample_count for e in events),
              'top_A':sorted((e for e in events if e['class']=='A' and e['median_ms'] is not None), key=lambda e:e['median_ms'], reverse=True)[:10]}
    with (out / 'summary.json').open('w') as f: json.dump(report, f, indent=2)
    print(json.dumps(report, indent=2))

if __name__ == '__main__': main()
