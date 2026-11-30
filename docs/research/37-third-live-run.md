# 37. The third live run (`live3`, 2026-11-29 11:35 to 11:38)

One run. Launched by Claude on the user's word, ended through the Wine server after about 3.5 minutes. Kernel log 0
AMD GPU fault lines after. Build: main at `cc8a2a6` (both picture fixes of the morning, the cost line, the fence
wake); `TESSERA_LIVE_COPY_SKIP_CHECK=1`. Command: `RUN=live3 MAX_PRESENTS=6000 PRESENT_EVERY=600
TESSERA_LIVE_COPY_SKIP_CHECK=1 sh tools/run-tessera-live.sh`. Log: `poc/runlive3-tessera-113514.log`.

## Reported screen behaviour

The player reported no visible intro video, purple screen with bottom-right prompts, loading screen or picture afterwards.
The saved `tessera-data/live/present-000600.png` holds one colour. The two fixes that give the offline replay of a
gameplay frame a real final image (`research/26` section 10) did not give the live window a picture.

## What the cost line showed (first use; ms per present, from `tools/run-summary.sh`)

| Period | Wall | Copy stage | Descriptors | Record | Fence | Draws | Dispatches | Slots read | Slots changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Intro (presents 121 to 540, 7 periods) | 75 to 88 | 68 to 69 | 5 | 0.6 | 0.2 | 6 | 1 | 2,986 | 4 |
| Presents 661 to 840 | 86 to 100 | 73 to 79 | 6 | 0.9 | 0.4 | 11 to 14 | 3 | 2,990 to 2,997 | 73 to 101 |
| Presents 841 to 900 (world) | 1,045 | 708 | 201 | 38 | 22 | 7,753 | 1,292 | 28,028 | 636 |

- The copy stage is 88 to 90 % of a present in the intro and 68 % in the world period. In the world it reads 28,028
  slots (1.7 GiB) a present and finds 636 changed.
- Descriptor writes are the second cost in the world: 201 ms a present (14,159 writes, 124,625 changed).
- In the world period the workers built 2,617 pipelines; that period is a load, not settled play. No settled gameplay
  period was reached before the run was ended (memory on the machine at 25 of 31 GiB).
- The summary table worked on a real log. `unaccounted` stayed under 3 ms.

## The copy-skip check

`copy skip (check): 1,795,736 read, 14,598 found changed; 1,765,989 would skip, 1,043 wrongly`. The predictor would
skip 98 % of reads and would have missed 1,043 changed slots (7 % of the changed ones) in 900 presents. By the
criterion set before the run (more than a few wrong slots a present disqualifies it; here about 1.2 a present on
average) it is not safe to turn on as it is. The wrong slots listed first are neighbours with even numbers (1906,
1908 ... 1918), which is a pattern, not noise; what writes them was not looked up.

## The fence wake

`fence_stores=0` on every `presents=` line: in this run the title never stored into a fence's value address. The
fence-wake fix did nothing here. The signal log was off.

## Rates

12.9 to 13.4 presents/s in the intro (held by the copy stage), 1.0 at the last line (world load).

## Live runs 4 and 5 (2026-11-29, 11:48 and 11:57; about 60 s each, intro only)

Both: `MAX_PRESENTS=300 PRESENT_EVERY=100 TESSERA_LIVE_DRAWLOG=200:204`, ended through the Wine server, kernel log 0
lines. The player reported a blank screen in both runs. Logs `poc/runlive4-tessera-*.log`, `poc/runlive5-tessera-115720.log`.

| | Run 4 (`b5638f2`) | Run 5 (`c471ebd`) |
|---|---|---|
| Texture refresh | video planes found (format 61, 3840x2160 and 1920x1080: a YUV picture) and converted again as they change | same |
| Planes presented | 1 | 1 |
| Presented `#40d` drawn to | true | true |
| `vertex input` on the 5 draws with a layout | false (one garbage element: the shim wrote `name_len` last) | true, 3 elements each, all matched to stage inputs |
| Draws with `ia 17` (rectangle list), 2 a present, one of them the only draw into `#40d` | not translated | expanded: "3 vertices in, 6 indices out, 1 rectangles" |
| Content of `#40d` at presents 200 to 203 | 1 value, 00000000 | 1 value, 00000000 |

Ruled out for the black intro, measured: stale textures, a second plane, presenting an image nobody draws to, the
missing vertex input, the untranslated rectangle list. Each was a real defect; none of them alone was what keeps the
presented image empty.

What the intro frame is (run 5, present 200): one dispatch; four draws into `#1038d` (two without blend); one draw
into `#10419`; one last rectangle with blend into the presented `#40d`.

Not yet looked at, from the same log lines (candidates, guesses):
- Every descriptor sync of heap `#258` reports "texture slot not reached by an executed draw yet (deferred)" for 7
  slots and "view kind 5" unsupported for 4, at every logged present. If the draws' textures stay deferred or are of
  the unsupported kind, they sample null: alpha 0, and a blended rectangle leaves the target as cleared.
- The draw log does not print what each draw's texture slots resolve to, nor the content of the intermediate targets
  `#1038d` and `#10419`. That is the next thing to print: it says at which draw the picture is lost.
- The rectangle's corner order and the fourth-vertex rule are read from the old code and unmeasured here.

Picture work stops here by agreement with the user (2026-11-29, about 11:55): the copy stage decides whether tessera
can reach 30, and it is 68 to 90 % of a present.
