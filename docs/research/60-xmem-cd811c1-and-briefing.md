# 60. VIctory-xmem at `cd811c1`: the crash of research/39 explained and corrections (2026-11-30)

Three read-only Sonnet scouts (memory, frame loop and descriptors, shaders and the crash) and one Codex audit read
VIctory-xmem at `cd811c1` (pulled; no newer commit on GitHub, last push 2026-11-30 00:51 UTC). Nothing was built or
run. Reports: `<work>/xmem-scouts/` (`memory.md`, `frameloop-descriptors.md`, `shaders-picture-crash.md`,
`codex-safety-claims.md`).

Labels: **measured** (command named), **checked** (Claude opened the line), **sourced** (a scout's file:line, not
re-opened), **guess**.

## The crash of research/39 (measured)

- Both runs were xmem `5a60834` (clone 2026-11-29 12:41 +0300; runs 13:03 and 13:12 +0300; `git reflog`).
- `llvm-symbolizer --relative-address` on the built binaries: `victory.exe+0x781193` = `HostHeap::stand_in`
  (`descriptor/host.rs:3225` at `5a60834`), `+0x686954` = `records::told_at` (`records.rs:604`);
  `d3d12core.dll+0xf94f` = `d3d12_device_CopyDescriptorsSimple_embedded_64_16_packed`.
- `llvm-objdump -d` at image base + 0xf94f: `movdqa 0x1f(%r9),%xmm1`. The crash registers in both logs have `r9`
  (the source handle) 16-byte aligned and `rax = r9 - 1`, so the aligned load is misaligned and faults.
- Cause (checked): `stand_in` copies with `CopyDescriptorsSimple(1, cpu(to), cpu(from), ...)` inside `HostHeap`,
  which is created `SHADER_VISIBLE` (`descriptor/host.rs:1657`). vkd3d-proton's embedded path loads from
  `src - 1` with aligned loads and its comment says the source must be a non-shader-visible heap
  (`deps/vkd3d/libs/vkd3d/device.c:6231-6266`). The same call is at `cd811c1` (`descriptor/host.rs:3037-3071`).
- Not known: why xmem's author and its issue reporters (RDNA3/4) do not hit it.

## Corrections to earlier notes

- **research/39:** the runs were `5a60834`. The candidate causes (Wine 11.20 against 11.22, RADV on this card) are
  superseded: the fault is xmem's own call into vkd3d. The "placed shader texture view at address 0" line is a
  neighbouring path (`unmade_shader_texture`, now `descriptor/host.rs:4842`), not the crash site. Run A's switches
  `VICTORY_UNIFIED_VRAM`, `VICTORY_MIRROR_ARENA` and `RADV_VUM_MIRROR_ARENA` do not exist at `cd811c1`; the patch
  hard-codes `keep` and `arena_requested` (`patches/mesa.patch:260-261`, checked). The research/39 times are +0300.
- **research/51:** "crashed in vkd3d-proton before gameplay" reads: crashed inside xmem's `stand_in` call, after the
  first screen.
- **research/52 §2:** xmem's GPU binds are not eager per chunk at `cd811c1`. A page is shown to the GPU on first
  want (`HIDDEN`/`REVEAL`, `um/lazy.rs:143-184`, sourced). The RAM type check is `um.rs:559-561` (was `:552`); other
  `um.rs` lines in research/49-52 are stale.
- **research/52 §1, §3, §6:** lines moved: `LATE_MOST` `host.rs:2256`, `JOINS` `:2797`, cuckoo lookup
  `lower.rs:11984-12034`, `v_div_fixup_f32` `lower.rs:13275-13310` (vendored `lower.rs:8964`). Mesh output sizing is
  the same shortcut in both trees, not an xmem advantage. The title's Execute only enqueues in xmem
  (`queue/behind.rs:879-900`).
- **research/56:** `VICTORY_OUTPUT` is now set by tessera's launcher (`bb2d0ec`). The loop cap `1 << 20` is the same in
  both trees. xmem also has a view-index clamp (`descriptor/host.rs:1568-1590`), a D3D12-level recorder and replay,
  and per-submission card spans, so those are not tessera-only. `um::own` also calls `alias` (`um.rs:467`); physical
  pages still never reach `memory::whole`.
- **Class V:** the earlier +170 to +210 ms wall-time estimate was too high. STATE gives live31 408-452 ms
  against 265-274 ms in live27 and live30, about +135 to +187 ms, and calls the cause a guess.

## For tessera (guesses until measured)

- xmem's issue #24: at `VICTORY_OUTPUT=1920x1080` the title's UI keeps its 4K layout there. D15 uses the same loader
  patch; not checked on our runs.
- xmem's issue #14 matches live31 from the other side: the whole physical pool in VRAM gave a black screen with
  "~4 cores busy, GPU ~5%" on an RX 9070.
- xmem's `keep` mode leaves the GPU mapping after an unmap (`mesa.patch:1051-1081`, checked), the same deviation as
  tessera's skipped unbinds (`mirror.rs`, `skip_unbinds`).
- The Codex audit lists ordering questions in xmem (a queued signal holds the fence as a bare `usize`,
  `queue/behind.rs:950-960`, checked; a present forces the oldest entry past an unmet wait, `:360-384`, checked).
  They bear on tessera's planned lane and relay (research/53) as cases to design against.
