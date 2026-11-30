# 49. What the forks do for shared GPU memory, descriptor changes and exposure read-back (2026-11-29, read-only scout)

Labels: **sourced** (fork code or comment, file:line at the commit named), **guess**. A scouting agent read
`VIctory-xmem` at `5a60834` and `victory-linux-nvidia` at `d909837` (both up to date); nothing was built or run.
Paths are relative to each fork. `P:n` is line n of `VIctory-xmem/patches/mesa.patch`, `um:n` is
`VIctory-xmem/crates/victory-gpu/src/um.rs`.

## A. How the GPU sees title pages in VIctory-xmem

- **Sourced.** Title pages are CPU-mapped from driver memory at the title address: `um::alias()` (um:712) through a
  RADV alias extension; Mesa `mmap(addr, MAP_SHARED|MAP_FIXED, dmabuf fd)` (P:756, P:813).
- **Sourced.** The GPU reads them through a "mirror" buffer per 2 GiB chunk (um:20, um:30-31, `mirror_piece` um:1062),
  a virtual BO whose VA Mesa fills with `AMDGPU_VA_OP_REPLACE` mappings of the pool BOs at the title offsets
  (P:466-476, P:975-1000). Not sparse tile mapping: the comments say tile mappings into such a heap removed the device
  (inplace.rs:34-36, port.rs:35).
- **Sourced.** Binding is lazy and kept in step: a chunk's mirror is made at first placement (um:1147, um:354) or at the
  next send for chunks marked wanted (um:~735, um:386, records.rs:148-150); every later alias/unalias is queued and
  flushed just before the kernel submit (P:~540-585, P:610, P:1195, P:701).
- **Sourced.** No zero reads by three guards: unmapped VA maps to a 32 MiB read-only zero BO (P:447-460); a 64 KiB
  coverage bitmap gates every GPU use, with the old copy path as fallback (`covers()` um:330, `placeable` um:1130);
  all aliased BOs are in every submission's BO list (P:359).
- **Sourced.** Shaders see title addresses, not device addresses: a record holds the raw title address and the shader
  derives chunk and offset (victory-shader `emit/lower.rs` 8296-8325; records.rs 303-311).
- **For tessera (guess):** livepool1's black world fits a pooled page that is CPU-mapped but never mapped into the
  GPU's mirror. The fork's pattern is: every overlay updates the GPU mapping before the next submit, and GPU use is gated
  by coverage with a copy fallback.

## B. Descriptor changes without a copy stage

- **Sourced.** API-made descriptors are applied when made (descriptor/host.rs:1-6). Raw-byte descriptor writes are found
  by a page write-watch, then a 32-byte record compare against a last-seen copy, 16 records a block
  (descriptor.rs:~455-560, descriptor/host.rs:5378-5410, safecopy.rs:235). Only differing slots are remade.
- **Sourced.** No hashing or compare pass runs over memory shared with the PC (port.rs:31-36: one removed the device).
- **For tessera (guess):** livepool1's 96 % "changed" is what a compare against a never-updated last-seen copy gives.
  Seed the last-seen copy when a slot is made, and compare records, not page stamps, for pooled heap pages.

## C. Exposure and the one-frame flash

- **Sourced.** The title meters exposure into two small RGBA32F targets every frame (5x1 and 1x1, 80 and 16 bytes) and
  its CPU reads them back (victory-linux-nvidia list.rs:1005-1018, host.rs:4210-4215, capture.rs:634).
  `PS_CalculateExposure` moves exposure from "the exposure of the frame before" toward a target (VIctory-xmem
  lightprobe.rs:7-20; a `PS_SetExposurePrevious` exists, lightprobe.rs:299).
- **Sourced.** The fork records the texture-to-buffer copy into a host read-back buffer (list.rs:1196-1252,
  `defer_read_back`) and, after the list has run, copies the rows into title memory (host.rs:4216-4235). Without it "the
  title read a buffer nobody wrote"; stale exposure results made "cutscenes go near black" (wc.rs:12-14).
- **Sourced.** No fork documents a one-frame flash on alternate buffers. A ring written through another view showed
  frames "late and in turns" (victory-linux-nvidia texture.rs:125-131), a different case.
- **Guess (unmeasured):** the exposure input is a current/previous ping-pong; with GPU results never reaching title
  memory (fault F2), every second frame can read a stale or zero value, which would match live24's "11 of 12 flashes on
  one buffer". Test: land the two targets' read-backs into title memory (or, on the pool, they land by themselves if the
  read-back buffer is on pool pages) and see whether the flashes stop; log the two values per present beside the
  `tessera-present:` trace.
