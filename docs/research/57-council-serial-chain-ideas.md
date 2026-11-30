# 57. Council: ideas against the serial frame chain (2026-11-30)

Parked for later; nothing was built or run. Three read-only Codex agents (defense, prosecution, web research), no
game, no GPU programs. Raw reports are outside the tree in `<work>/council57/`.

## The question (the user's framing)

Each present is a serial chain: the title writes, we copy and translate, the GPU draws, the title waits, then
decides the next frame. More CPU threads do not help because each waits on the one before it. Old run O already
showed that moving work after Execute only moves the wait to Present (`knowledge/02-ruled-out.md`, B3).

## Where the time goes (measured, live36 presents 1261-1441, about 8,000 draws, ms a present)

From `tessera-cost:` / `tessera-stage:` lines of `poc/runlive36-tessera-112917.log` (prosecution and defense agree):

| item | ms |
|---|---|
| wall | 196-198 |
| copy stage | 90-91 (12,490-12,570 64 KiB pages read, 340-347 changed) |
| of which `desc_buffer` (view payloads) | 46.5 |
| of which `root_srv` (data behind bare GPU addresses) | 33-35 |
| of which `desc_heap` + sampler staging | 3.6-4.1 (compare/select 2.3) |
| descriptor decode/write | 37-38 (about 81,000 host descriptor writes) |
| record | 26 |
| fence | 23-24 |
| GPU | 32 |

The timers overlap; they do not sum to the wall.

## Verdicts

**Idea 1, hand the console's RDNA2 descriptor bytes to the GPU (address patch only): rejected as stated.**
Sourced: the heap does not hold hardware descriptors. The shim intercepts Create*View and writes a 12-byte token
(`tessera-shim/src/definitions.rs:241`); the heap also holds free-list links and buffer data. Textures are detiled
into our own optimal images, so an image descriptor would describe a layout the host image is not in
(`textures.rs:732`, `objects.rs:646`). Translated shaders use typed bindless arrays on 64-byte RADV slots
(`tessera-shaders/src/layout.rs`). Buffer descriptors over the sparse mirror stay fixable (`world.rs:1653`).
**Survivor:** build each host descriptor once per stable view (token + generation) and reuse it, against the
37-38 ms decode/write. Guess (defense): 15-35 ms. Kill: most of the ~81,000 writes a present are for views not
seen in an earlier present.

**Idea 2, hook the title's descriptor-table writers so it reports changed slots: small budget.**
The heap scan it replaces costs about 4-6 ms (measured above). Coverage is hard: shim Create/Copy, aliases,
remaps, library copies, ReadFile (C1); old run 55 (`STORE_MANY`, `RECORD_BESIDE`) moved no frame. The 80 ms of
payload copies is the pool path's job, not a heap journal's.

**Best cases (guess, prosecution):** all descriptor work gone: about 150 ms wall; plus shared backing for buffer
payloads: about 103 ms. GPU 32 and fence about 24 remain. No single idea reaches 33 ms.

## New directions from the web research (ranked, all guesses until checked)

1. **Stage only the bytes a shader can reach.** Lengthless root views stage to the end of the resource (research/38:
   up to 2,783 slots for one view in the intro). shadPS4 sizes buffers from descriptors; Yuzu has a small-uniform
   path. Target: `root_srv` 33-35 ms. First check: for the top ten `root_srv` spans in a capture, pages a
   conservative bound removes.
2. **Prepare state at list Close, not at Execute.** The sound form of "start earlier": work moves before the
   wait while the title still records other lists (ANGLE dirty bits; VIctory-xmem translates during recording).
   Target: part of descriptors 43 and record 26. First check: Close-to-Execute lead time per list, and the share
   of operations whose inputs are fixed at Close. Kill: lead time absent or tiny.
3. **Group draws into indirect / device-generated commands** (`VK_EXT_device_generated_commands`, advertised by
   RADV GFX8+). Target: record 26. Risk: preprocessing costs GPU time. First check: run lengths under identical
   pipeline, attachments and index state in a trace.
4. GPU page table for scattered buffer access (shadPS4). Heavy; parked.
5. Update slow-changing passes less often (Lumen-style). Title-specific; parked.

Prior art for idea 1 (sourced, unchecked here): Leonida reads console buffer addresses in shaders and hashes
T#/S# bytes to host view indices (`git.tuxy.dev/tuxy/Leonida`, `docs/d3d12_vulkan.md`).

## When this comes back

The three first checks above (once-per-view reuse count, reachable-bytes bound, Close-to-Execute lead time) may be
answerable from existing captures and logs with no game run; not yet confirmed. Write each kill condition down
before running a check. These do not replace the agreed order (pool picture W5a + epoch fix, then F2); they
stack with it because each targets a different row of the table.
