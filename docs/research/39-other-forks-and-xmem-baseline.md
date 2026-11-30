# 39. Two more forks, and the VIctory-xmem baseline runs (2026-11-29, about 12:45 to 13:15)

The user cloned `<clones>/VIctory-xmem` (github.com/lobomfz/VIctory-xmem) and
`<clones>/coasting` (codeberg.org/erry/coasting; built on VIctory-xmem). Both were read by agents
(read in code unless marked); VIctory-xmem was then built and run twice here. Frame rates quoted from them are
their claims on their hardware.

## What they are

| | VIctory-xmem | coasting |
|---|---|---|
| Claim (README) | "about 44 fps at 1080p (Series X profile, RT off)" | median 39.5 fps at 2560x1440, dense city save |
| Their hardware | Ryzen 9 5950X, RX 9070 XT, Wine 11.22 | i7-13700KF, RX 9070 XT 16 GB, Proton-CachyOS |
| Needs | patched Mesa 26.3.1 (RADV), pinned vkd3d-proton, a patched wineserver | the same Mesa patch |

**The idea that matters for tessera: no copy of title memory at all.** `patches/mesa.patch` adds a vendor
structure to `vkMapMemory2`: a driver buffer object is exported as a dma-buf and mapped `MAP_SHARED|MAP_FIXED` at
the title's own address, and the GPU virtual address range is mapped over the same pages. CPU and GPU see the same
pages; nothing is tracked, hashed or re-read for that memory. Their per-frame line reads "copies 0.0 ms 0.0 MB".
It is the same idea as tessera's shared pool (`research/31` to `34`), and it runs live. DirectStorage writes go
through one retained whole-section view (`crates/victory-hle` xmem, `Section::window`), which answers one open
question of `research/34`.

Other things read there that bear on tessera's costs:
- coasting patches six of the title's own descriptor-store instructions (fixed image offsets, bytes checked
  first) to mark which descriptor slots were written (`victory-loader/src/descriptor_sites.rs`,
  `port_descriptors.rs`). That is "know what was written" for the descriptor heap, tessera's largest copy-stage
  line. It is tied to one title build.
- A wineserver patch turns the mapped-view list into a tree (tessera has the equivalent: the view index).
- Both compose two presented planes (scene and interface, "as on Series S"); tessera shows plane 0 and logged 1
  plane in the intro.
- A descriptor slot of an unknown view kind gets a null texture there (reads zeros). Neither has special video
  handling.

Their weaknesses: AMD only; pinned to a Mesa tag, a vkd3d-proton commit and (coasting) code offsets of one title
build; about 150 to 160 `// shortcut:` markers each; every submission is waited for.

## The build here

Everything lives in the fork's own `deps/` and `target/`, and its state under `local/`, which is a symlink made on
purpose to `<work>/xmem` (prefix, caches, logs, save copy: outside every repository). No
root, no system Wine or Mesa change. Stubs for `rustup` and `nproc` are in `<work>/xmem/stubs`; a `sudo`
stub that fails is in `<work>/xmem/nosudo` (the launcher would set the GPU's power control to "on").
The xwin licence prompt was accepted (2026-11-29).

| Step | Time |
|---|---:|
| Mesa 26.3.1 patched, vkd3d-proton patched, wineserver patched (applies cleanly to Wine 11.20), DLLs | about 6 min |
| Windows build files (xwin) | 27 s |
| `victory.exe` (profile diag, features diagnostics) | 55 s |
| Prefix (`./setup.sh prefix`) | 13 s |
| `./run.sh shaders` (25,694 shaders, 195 do not translate) | 174 s |
| First `play`: 2,743 pipelines prepared before the game opens | about 6 min |

Build environment: `PATH=<work>/xmem/stubs:<work>/rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/bin:$PATH`,
`XWIN_ACCEPT_LICENSE=true`. `run.conf` holds `GAME=<title-dir>`. The save is a copy:
`<work>/xmem/data` from `data-tessera-save`.

## The two runs (launched by Claude on the user's word; one at a time; kernel log 0 AMD GPU fault lines after each)

Run A (conservative): `PATH=.../xmem/nosudo:$PATH SAFE=1 KEEP_FREE=6144 RADV_LAZY_L2_WRITEBACK=0 ./run.sh play
VICTORY_LOG=info VICTORY_UNIFIED_VRAM=0 VICTORY_MIRROR_ARENA=0 RADV_VUM_MIRROR_ARENA=0`.
Run B (the fork's defaults): `PATH=.../xmem/nosudo:$PATH KEEP_FREE=6144 ./run.sh play VICTORY_LOG=info`.
Logs: `<work>/xmem/run/play-*.log`.

| | Run A | Run B |
|---|---|---|
| Patched driver in use | yes: "unified memory: title graphics memory is the card driver's own" (ram) | yes (ram and vram) |
| Shared memory | 11,888 MB in RAM in 24 pools shown at 136 places; 0 left to copies | not read before the end |
| First screen | drawn correctly (screenshot: dark background with first-screen prompts at the bottom right, 900 fps and 1.1 ms on MangoHud) | reached |
| Rate before the end | 886 to 897 fps at 12 to 13 draws a frame (uncapped: no frame limit is set) | 703 to 903 fps at 6 to 9 draws |
| End | crash about 2 min after the game opened | the same crash 21 s after the game opened |

**Both ended in the same crash**: `unhandled exception 0xc0000005 at d3d12core.dll+0xf94f (read
0xffffffffffffffff)`, called from `victory.exe+0x781193`, with the same registers (`rsi 0x1603`, `rbx
0x8001fe0000000000`). The log line just before, both times: `placed shader texture view at address 0 (no memory
yet): resource [3, 0, 0, 0, 256, 0, 256, 589888, 71, 1, 0, 266, 3145728, 0], view [71, 5, 5768, ...]`. Two
different configurations, 2 of 2: it is not the settings. Not established: the cause. Candidates (guesses): the
fork cannot handle something in this save or this title build; Wine 11.20 against their 11.22; RADV on this card.
Whether the first-screen prompt was answered before the crash of run A is unknown.

What the runs establish: the Mesa aliasing patch works on the RX 6800 (Navi 21) at least through the first
screens, with no GPU fault, in RAM and in VRAM mode; the fork draws the first screen that tessera has never
drawn. What they do not establish: any gameplay frame rate on this machine.

## What follows for tessera (judgement, not measurement)

- The no-copy design exists and works in principle on this card. Tessera's own shared pool is the same idea; the
  fork's `patches/mesa.patch` and `um.rs` are the reference for how to back title pages with GPU-visible memory at
  the title's addresses.
- The first screen is a 3-draw frame in the fork. Tessera's intro frames are 6 draws and present an empty image
  (`research/37`); the fork's handling of the same draws is a line-by-line reference (`crates/victory-gpu/src`).
- The view in the crash line has the value 5 in the place where tessera reports "view kind 5" unsupported (4
  slots a sync in the intro). Whether these are the same field was not checked.
