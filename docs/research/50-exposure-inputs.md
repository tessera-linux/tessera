# 50. Exposure inputs across three recorded frames

**Measured (A).** CPU dry replay of `trace-1795876185.tess`, with the trace and reports outside the tree.
`T` is the supplied trace path and `D` is the external `tessera-data` directory.

```sh
TESSERA_DRY=1 TESSERA_DRY_FRAMES=3 TESSERA_DRY_FLOW_SMALL_RGBA32F=1 \
  TESSERA_DATA_DIR="$D" target-codex/release/tessera-replay "$T" > "$D/r50-exposure-flow.txt" 2>&1
```

**Measured (B).** Repeat A with `TESSERA_DRY_FLOW_NODES=4580,14241,23835,9472,19037,28625,9469,19034,28622`
and output `$D/r50-exposure-producers.txt`.

**Code.** Dry mode returns before device creation (`crates/tessera-replay/src/main.rs:473`). The graph resolves
static table entries at execute sync, then walks reads and writes in order (`crates/tessera-render/src/dry/flow.rs:612`,
`crates/tessera-render/src/reach.rs:44`). A UAV binding is a candidate writer, and its listed prior state
describes what was bound before the pass. The measurement covers bindings and ranges. Actual UAV reads,
per-byte shader writes and values produced are unverified.

## Passes and read-back

**Measured (A).** The two copied textures are compute outputs. The exposure draw consumes the 1×1 compute
output and writes a separate 1×1 history texture. Coordinates are execute.recording.command, with pipeline
and texture IDs shown as hex indices. All six `CopyTextureRegionX` read-backs have 256 B footprints at offset zero.

| Frame / present resource | 5×1 RGBA32F dispatch `c5a1` → `1e1` | 1×1 RGBA32F dispatch `c5b6` → `1e8` | 1×1 RGBA32F draw `d8e4` | Copies of `1e1` (80 B) and `1e8` (16 B), respectively |
|---|---|---|---|---|
| 1 / `0x5000002` | 23.0.76 | 23.0.90 | 23.0.165 → `1f3` | 23.17.3 → `0x50001ec`, 23.17.5 → `0x50001ed` |
| 2 / `0x5000003` | 51.25.76 | 51.25.90 | 51.25.165 → `1f2` | 54.9.3 → `0x50001ea`, 54.9.5 → `0x50001eb` |
| 3 / `0x5000002` | 87.25.76 | 87.25.90 | 87.25.165 → `1f3` | 91.2.3 → `0x50001ec`, 91.2.5 → `0x50001ed` |

**Code.** The fork identifies draw table 1 offsets +1 and +2 as average luminance and previous exposure
(`VIctory-xmem/crates/victory-gpu/src/lightprobe.rs:63`; offsets there are in DWORDs, 8 DWORDs per slot in
`crates/tessera-render/src/reach.rs:28`).

## Inputs and prior writes

**Measured (A).** All rows are slots relative to root table 1 in view heap `0x1`. Base slots in frames 1/2/3
are `1039915/740907/724523` for `c5a1`, `1039884/740876/724492` for `c5b6`, and
`1039713/740705/724321` for `d8e4`. These commands name zero root views and zero inline root constants.
Their constants come from the CBVs below. Each copy reads a same-frame dispatch output.

**Measured (A, B).** **S** = earlier in the same frame, **P1/P2** = writer in frame 1/2,
**C** = captured page data with no prior recorded GPU writer, **E** = data-less and no prior writer.
**C†** = captured page data with a same-frame candidate writer. All CBVs overlap the 174 MiB UAV of
`c719` at 14.3.90 / 41.3.90 / 72.3.90. The graph identifies the overlap. Per-CBV writes remain unverified.

| Pipeline | Slot and binding | Frame 1 | Frame 2 | Frame 3 |
|---|---|---|---|---|
| `c5a1` | SRVs +0/+1/+2, `1de`/`1da`/`1e0` (2×1 RGBA32F each) | S, cmd 71 | S, cmd 71 | S, cmd 71 |
| `c5a1` | UAV +8, output `1e1` | E before cmd 76 | P1 | P2 |
| `c5a1` | CBV +10, 240 B | C† | C† | C† |
| `c5b6` | SRV +0, `1e1` | S, cmd 76 | S, cmd 76 | S, cmd 76 |
| `c5b6` | UAV +1/+3, `1e7`/`1e6`, 1024 B each | S, cmd 85 | S, cmd 85 | S, cmd 85 |
| `c5b6` | UAV +2, `1e9`, 16 B | C | P1 | P2 |
| `c5b6` | UAV +4, output `1e8` | E before cmd 90 | P1 | P2 |
| `c5b6` | CBV +5, 240 B | C† | C† | C† |
| `d8e4` | SRV +0, `1c7` (4096×1, format 41) | S, 9.23.39 | S, 32.23.39 | S, 63.23.39 |
| `d8e4` | SRV +1, `1e8`, average luminance | S, cmd 90 | S, cmd 90 | S, cmd 90 |
| `d8e4` | SRV +2, previous exposure (1×1 RGBA32F) | **E, `1f2`**, first written in frame 2 | P1, `1f3` | P2, `1f2` |
| `d8e4` | UAV +3, `1f0`, 32 B | C | P1 | P2 |
| `d8e4` | CBVs +4/+5, 96 B / 1392 B | C† | C† | C† |

**Measured (A).** Exposure history ping-pongs `1f2 → 1f3`, `1f3 → 1f2`, `1f2 → 1f3`. The copy
destinations also ping-pong as two buffer pairs. The two source textures `1e1` and `1e8` stay fixed.
The data-less history SRV is confined to frame 1. Both compute output UAVs also start data-less in frame 1,
then have same-frame writers by the time they are copied.

**Measured (B).** Upstream dispatch `c5ac` at command 85 writes the two 1024 B UAVs. Its own 16 B SRV
at table 0 +4 also alternates, `1e4` (C), `1e5` (P1 from 23.20.24), `1e4` (P2 from 54.12.24).

**Guess (replay fix).** Capture and restore the preceding frame's 1×1 history, or include a warm-up
frame, then preserve both image identities across the swap. Target upload currently skips render targets
(**code** `crates/tessera-render/src/textures.rs:358`), so restoring captured history needs an explicit path.

**Guess (live).** A recurring failure on `0x500040d` in live25 or sustained black in livepool2 needs evidence
beyond this startup gap. Compare the two same-frame copy sources and destination pairs at GPU completion and CPU use.
If a copy source is already wrong, follow its producers, including command 85's alternating buffer.
If a copy arrives wrong, fix destination mapping or visibility. **Code.** Copy mode lands read-back
after the fence (`crates/tessera-render/src/submit.rs:608`).
Pool mode relies on shared destination pages (`crates/tessera-render/src/world.rs:1388`).
