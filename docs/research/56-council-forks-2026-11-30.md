# 56. Council review of two forks (2026-11-30)

The format is the same as research/55: a prosecutor and a defender (Opus, read-only), two rounds, with the disputed
facts checked by Claude. Forks are for reading. Nothing was built or run, and no fork is taken as better. Labels:
**measured**, **sourced**, **guess**.

This machine's GPU, measured with `lspci` and `vulkaninfo`, is an AMD Radeon RX 6800 (Navi 21, RADV, Mesa 26.2.5,
16 GB). The first-round briefs said 7900 XTX; that was wrong.

## VIctory-xmem at `cd811c1` (pulled from `109cdb5`)

**Verdict (both sides after rebuttal):**
- As evidence that its approach reaches 30 fps here: **low**. The only figure is README:9-12, "about 44 fps at 1080p,
  ray tracing off" on a 5950X with an RX 9070 XT (sourced). It is older than four commits, nothing is measured at
  `cd811c1`, and the fork crashed 2 of 2 times on this machine at an older commit.
- As reference code: **medium**. Read it for the idea, not the implementation.

**Agreed findings:**
1. **A resolution lever exists in tessera** and research/55 missed it.
   - `VICTORY_OUTPUT` and `VICTORY_RENDER_SCALE` are in `vendor/victory-loader/src/resolution.rs:49`, applied in
     `vendor/victory-app/src/run.rs:207-214` (measured).
   - No tessera run has set them: the live35 `.env` sets neither (measured).
   - xmem defaults to 2560x1440 output (`resolution.rs:55`).
2. **"A page first reached through its fault is a lost access"** (xmem `memory.rs:163-168`, sourced).
   - xmem's fix is partial (measured by both sides):
     - `memory::whole` is reached only through `um::alias`, whose only caller is `back()` (committed virtual
       allocations);
     - physical-page sections go through `lazy.rs:451-474` → `super::map` and never reach it;
     - it is also gated by `VICTORY_BVH_IN_PLACE=1`.
   - Lesson for tessera: when `t254` is built (all zero today, `descriptors.rs:101-102`), fill it eagerly for every
     kind of title memory.
3. **Release order** (`queue/behind.rs`).
   - The console contract covers the title's inputs only.
   - Safety for GPU outputs comes from completions told only after the card ran, `drain()` before read-backs, and
     coherent title memory.
   - tessera holds completions (`tessera-shim/src/completion.rs`).
   - Pool class S does not require `HOST_COHERENT` and nothing calls `vkInvalidateMappedMemoryRanges`
     (`tessera-pool/src/lib.rs:411`, grep; measured).
   - **Checked by Claude:** every host-visible type RADV offers here has `HOST_COHERENT` (types 0x06, 0x07, 0x0e,
     0xc6, 0xc7, 0xce). So this is not the black world's cause on this machine. It is a latent bug on drivers with
     non-coherent cached memory.

**Do not take** (agreed):
- the Mesa aliasing patch;
- fixes gated on shader digests (take the general register rule after a census);
- lowering loop caps;
- fault-then-place as the directory's main path;
- the 12 GiB host-reserve constant;
- 44 fps as a planning number.

**Take list** (agreed, in order, each with its precondition and its falsifier):

| Item | Precondition | Wrong if |
|---|---|---|
| Resolution A/B with `VICTORY_OUTPUT=1920x1080` | G0 done; the user's go for a live GPU run; the vendored file's title-byte patterns cleared under `docs/policy.md` (user's call); the present path takes a non-4K back buffer | GPU ms at matched draws falls by less than 25 % from 45.5 |
| Fill `t254` eagerly at map time | a replay with `u253` read back shows shaders reach title addresses at all | the lit ground stays black with `t254` filled |
| Census of the write-combined bit against bytes tessera reads or converts on the CPU | the shim logs the protection per allocation (the vendored `xmem.rs` already logs classes) | the overlap brings back the 87-123 ms conversion, or a class-V replay of the set does not lower GPU time |
| Loop-cap counter in replay (c73a, c760, c766, c9d1) | none (CPU, replay) | 0 caps |

## victory-linux-nvidia at `1dd33a8` (pulled from `d909837`)

**Verdict (both sides after rebuttal):**
- As evidence of what limits the frame: **low**.
  - No log is in the tree, so every number is sourced.
  - Repeats of one setting spread 1.7-4.5 ms, while the headline gain is 1.7 ms.
  - The 31.9 ms headline cites no run.
  - "~98 % busy" is the union of submission spans on the direct queue only, over a 3-frame diagnostics timeline (`timeline/report.rs:286-295, 540-556`, `host.rs:6524-6555`; measured by both sides). Stalls count as busy and other queues are ignored. The defender withdrew its "~31 ms card time at 720p" warning as stated.
- As reference code and method: **medium**.

**Agreed findings:**
1. **A clock pitfall under Wine.** vkd3d-proton's `GetClockCalibration` returned the host clock, so every wait read "card done" (7a27ce9, `host/stamps.rs:23-39`, sourced). The fork's account of what limits the frame flipped the same day.
   - tessera has no CPU↔GPU calibration: the only "calibrat" hit is a COM slot name in `tessera-shim/src/slots_generated.rs` (measured).
   - G0 does **not** need it. GPU cost is a difference of GPU timestamps in one clock domain, which tessera records (`submit.rs:773`, `:1103`).
   - Calibration matters later, for "what does the card wait on", and then per queue, over all queues.
   - RADV here offers `VK_KHR_calibrated_timestamps` and `VK_EXT_calibrated_timestamps` (measured, `vulkaninfo`).
2. **Render size.** The fork documents the vendored lever to image offsets; the FidelityFX scale is unsafe (`resolution.rs:35-37`). **Open:** whether tessera's 45.5 ms was at 3840x2160 or 2560x1440 internal render. STATE.md:150 records the HUD's 3840x2160, which is likely the back buffer, and the title's upscaler renders at 2/3 of the output (sourced). G0's first step reads the actual render-target sizes from the replay.
3. **Negative results kept** (1821c4f against d1a7ba9: about 80 ms a frame of faults by component count, neutral on the wall). This is the fork's own warning against trusting component numbers, the same lesson as research/55 item 4.
4. Downgrade research/52:185's "GPU busy 75 → 95 %". It was measured before the calibration fix.

**Do not take** (agreed): keep-awake, the wave64 pair meetings and the NVIDIA 32-lane work, the VRAM/`CARD_BUFFERS_MB`/`POOL_REUSE` profile (measure tessera's VRAM peak on 16 GB first), the 256 KiB write-combined size rule, `CARD_SHIP`/`GUARD_FRAME_HOT`/`HOLE_CACHE` (copy path, frozen), `JOIN_PARTS` (conflicting evidence), the NaN guard in its default form (it only catches `0x7FC00000`; use the strict form), timeline "busy" as a GPU-bound test, and Ghidra-address probes.

**Take list** (agreed, in order):

| Item | Precondition | Wrong if |
|---|---|---|
| Render scale through tessera's vendored lever, two scales for the slope | a warm G0 replay; the render-target sizes read; the native renderer builds targets at the title's render size | GPU ms falls by less than about half the pixel ratio, or the picture breaks |
| Calibrated clocks and card idle by cause, per queue | after G0 | idle plus busy differs from wall time by more than 1 ms a frame |
| A census of the writers of a title range: declared writes and ran/dropped per pipeline (idea from `probe.rs:105-175`, count actual writes, no silent caps) | research/55's brightness trace names the black range | the same writers with the same ran counts on pool and non-pool at matched draws |

## What both councils change in tessera's plan

- G0 has two parts:
  - (a) read the render-target sizes, then measure GPU time warm in replay;
  - (b) one live check at a second render scale (`VICTORY_RENDER_SCALE` or `VICTORY_OUTPUT`) to get the slope. The user accepts 720p at 30 fps as a win (STATE).
- When `t254` is built, fill it eagerly for all title memory.
- None of the fork performance numbers is a planning number. Only tessera's own measurements are.
