# 54. Whiplash source drop: what bears on tessera (2026-11-30)

Three read-only scouts (CPU/memory, picture, shaders/pipelines/HLE) read `../Whiplash/Whiplash-AMD` and
`../Whiplash/Whiplash-NVIDIA`, two VIctory forks released as source. Nothing was built or run. Labels:
**measured** (seen in code, file:line), **sourced** (Whiplash's own claim, not verified), **guess**.
"New" below means checked by Claude: the file exists in no other local clone in `xbox-emu/`.

Whiplash ships no run logs or benchmark numbers. Every number below is a code comment or doc claim.

**Standing (user, 2026-11-30):** Whiplash is not to be taken as better than tessera or than other forks. It is one
more fork to read for ideas; an idea from it enters tessera only after our own measurement supports it.

**Census result (2026-11-30, tee of live35, `crates/tessera-trace/examples/slot_census.rs` in an agent worktree,
not merged):** the copy stage's staged slots in presents 1540-1542 fall in no CPU-only (`0x4`) range; those ranges
have 0 mapped slots. So "skip CPU-only memory" saves nothing (measured, one capture). Class `0x2404/0x42000`
(write-combined, 13,300 mapped slots) staged 0 slots in all three presents; whether the copy stage reads it each
present is not recorded by the tee (open). `0x1` (no CPU access at reservation) staged 177-236 slots a present, so
the reservation's protection is not the final access of a range (guess: physical pages mapped later with their
own protection). The B2 overlap was not computable: the capture has no read-back landings
(`TESSERA_LIVE_READBACK` was off).

## Scope (measured)

- Whiplash-AMD against `VIctory-Belobug-AMD` (diff with `--strip-trailing-cr`; raw diffs are inflated by CRLF):
  almost all ray tracing (`hwrt.rs`, `hwcopy.rs`, `bvh_builder.rs`, RTAS root slots, `emit/intersect.rs`), PC
  controls, and renames. Nothing for the CPU goal or the black ground.
- Whiplash-NVIDIA diverges far from every local clone (closest `victory-fork`, about 75-94k diff lines). The
  useful material is there.

## CPU and title memory (priority)

1. **Declared access per allocation** (new: `access.rs`, `gpu_ro.rs`). NVIDIA keeps the protection bits the
   title passes to `XMemVirtualAlloc` and, on by default (`gpu_ro.rs:28`, `VICTORY_GPU_READONLY_SPLIT`), drops
   GPU-read-only ranges (example in the comment: the descriptor heap `0x10000..0x2610000`) from GPU-write
   tracking. Tessera's `Reserve` has no protection bits (`tessera-proto/src/memory.rs:45`), and `tessera-shim`
   has no `XMemVirtualAlloc` hook (grep), so where the bits would enter is open.
   **Next (guess):** carry the bits in `Reserve` and count, per present, how many of the ~14,400 slots the copy
   stage reads fall in GPU-read-only or write-combined ranges. A census, no behaviour change.
   **Wrong if** that share is small.
2. **GPU-owned 64 KiB pieces** (new: `gpu_owned.rs`, 1,747 lines; off by default, `VICTORY_GPU_RESIDENT=1`).
   This is our deferred B2 (`knowledge/02-ruled-out.md`), built: a piece GPU-written 2 frames with no CPU write
   gets a `PAGE_NOACCESS` mirror; the first CPU touch faults, copies back and demotes for good; fault limits per
   buffer. Sourced (`gpu_owned.rs:8-15`): 227 CPU-written and 128 GPU-written pieces in one buffer, 0 both ways.
   **Before any port (guess):** count the overlap of CPU-hash-changed and GPU-written slots on our own data.
3. Smaller: `host/no_store.rs` (new; conservative compare-skip rule, its exception list is the useful part:
   root UAVs, computed view picks, cross-stage), `host/join.rs` (new; late join of helpers, the idea behind
   `TESSERA_STAGE_QUEUE`). Sourced (`docs/external-rd-roadmap.md`): a hook-based write tracker missed 427,634
   writes. Check the write-tracking census for misses, not only cost.

Already ruled out by us or Windows-only: guard/journal port tuning (C2), CPU-set pinning, second queue/async
submit (B3/E5), Series S, mimalloc/WDDM/`OfferVirtualMemory`, ReBAR for UAVs.

## Picture

1. **Lux factor** (inherited: `lightprobe.rs` is identical in Belobug; tessera cited the xmem copy in
   research/49-52 for exposure only). `lightprobe.rs:14-17`: `ComputeLuxCompressionInfo` writes a 16-byte
   factor "every lighting program of the next frame scales light by". `LuxCompression` appears nowhere in our
   docs. **Guess:** if that factor sits in a GPU-only slot that whole-slot restaging overwrites (research/53
   §8), a zero or stale factor blackens every lit surface, which fits "offline lit, live black".
   **Wrong if** a live read shows a sane factor while the ground is black.
   **Refuted 2026-11-30 for live35 presents 1540-1542 (measured, dry replay of the tee, `experiments/lux-slot` in an
   agent worktree):** the lux pair (A `0xe188dffd0`, B `0xe188dffe0`, written by `ca52` = `ComputeLuxCompressionInfo`)
   sits in slot `0xe188d0000`, which no copy-stage entry touches after the snapshot (control: other slots are restaged
   in the same file). Present 1540's 1,414 readers take A = `[256, 0.00390625, 8, 0.125]`, byte-identical to the lit
   offline frame 1, while the live ground is black (bottom-third mean 0.0022-0.0029). research/53 §8's `1e4`/`1e5`
   are this factor; in that recorded layout they shared slots with title-written bytes, in live35's they do not. One
   sample: another layout could still share the slot.
2. **NaN meter / guard** (new: NVIDIA `victory-gpu/src/nanmeter.rs`, `emit/switches.rs`). Counts NaN/Inf writes
   per program (`VICTORY_NAN_METER=1`), finds the first producer (`VICTORY_NAN_ORIGIN`), clamps
   (`VICTORY_NAN_GUARD`). **Guess:** a cheap live test of whether the luminance floor comes from NaN.
3. Sourced, unchecked: helper lanes in pixel-shader wave reads (`docs/findings.md`), DXIL `Log` base 2, NaN-keep
   stores in RT programs (AMD `lower.rs:11768`), an ambient stand-in when rays miss (`fork-ray-tracing.md`).

No Whiplash change for A8 letters, depth twin, rectangle lists or exposure restaging.

## Shaders, pipelines, HLE

Tessera vendors the translator from an earlier private VIctory tree (`vendor/README.md`), so it predates these.

1. **Slow-pipeline tier** (inherited: `slow-pipelines.txt` is in 27 local clones, including that earlier private VIctory tree; not in
   tessera's Vulkan `pipeline_warm.rs`, which has only high/low priority). Builds over 1000 ms are remembered
   and capped at a quarter of the workers. Sourced (`make.rs:887`): on a cold cache all 16 workers sat in
   tens-of-seconds programs, 0.5-1.6 s frames for 90 s. **Guess:** targets the "Unready" drops on world entry;
   `BuildTiming.create_ns` (`pipelines.rs:408`) already has the data.
2. **Known-bad pipeline quarantine** (inherited, `warm-bad.txt`): keys fingerprinted by translator, driver and
   card; tessera warms in-process with no crash isolation.
3. **Translator stack guard** (new: `victory-shader/src/depth.rs`, `ShaderError::TooDeep`). Sourced: workers
   overflowed their stack during world load. Not in `vendor/victory-shader` (grep). A small vendor port.
4. **Guest clock freeze** (new: `victory-hle/src/clock.rs`, `VICTORY_CAPTURE_FREEZE=1`): clamps QPC /
   `GetTickCount64` jumps over 500 ms so the title's 30 s watchdog (`knowledge/04-the-title.md` §8) does not
   fire during slow captures. **Guess:** useful for live tee runs (993 ms snapshot).
5. New wave64-on-wave32 passes (`emit/lds_order.rs`, `group_uniform.rs`, ...): unmeasured relevance on RADV.
6. `docs/linux-proton.md` (sourced): vkd3d-proton 3.1 crashes in `libnvidia-gpucomp`, 3.2 works;
   `PROTON_LOG='-seh,-unwind'` keeps logs small; parallel compile processes fail to open vkd3d's stream archive.
   Nothing contradicts `knowledge/03`.
