# 03. Loader / HLE / GPU seams in VIctory (earlier private tree)

Scope: read-only study of an earlier private VIctory tree. Nothing was built, run or modified. Paths are relative to that tree unless absolute. Labels: **measured** = I read the cited file:line or ran the cited command; **guess** = not measured here; **sourced** = taken from a note on this machine (named), not re-checked.

Line counts come from `wc -l` over `*.rs` (measured).

## 1. Crate dependency graph and the symbols HLE takes from victory-gpu

### 1.1 Graph (measured: each crate's `Cargo.toml`)

```
victory-pe        (object, thiserror)
victory-core      (anyhow, serde, toml, tracing-subscriber)
victory-pipeline  -> core
victory-formats   -> (nothing internal)   BCPack, GFX10 texture layouts, XMA2
victory-game      -> (nothing internal)
victory-shader    -> (nothing internal; optional feature "host" pulls `windows`)
victory-loader    -> core, pe
victory-gpu       -> core, formats, pipeline, shader[host]
victory-hle       -> gpu, loader, pe, formats
apps/victory      -> core, pe, loader, hle, shader[host], game        (NOT gpu directly)
xtask             -> (nothing internal)
```

Notes:
- `victory-hle/Cargo.toml` is the only place the gpu crate attaches to the loader/HLE side. `apps/victory` reaches gpu only through `victory_hle` re-exports (`crates/victory-hle/src/lib.rs:17-34`: `frame_phase`, `frames_begun`, `console`, `replay`, `known_pipelines`, `port_descriptors`).
- `victory-loader` has no dependency on gpu or hle. It is the cleanest reusable crate.
- The inversion: gpu calls back into HLE through function pointers set in `D3D12XboxCreateDevice` (`modules/d3d12x.rs:20-22`: `use_allocator(XMemAlloc, XMemFree)`, `use_page_mapper(xmem::map_alias)`, `use_many_page_mapper(xmem::map_aliases)`; consumers `resource.rs:957-988`, `queue.rs:1193,1205`).
- `victory-shader` is also used by the app (`translate`, `shader-info`) and by gpu (host DXIL pipeline checks).

### 1.2 Everything outside victory-gpu that uses `victory_gpu::` (measured, `grep -rn "victory_gpu"` over crates/apps)

Only `victory-hle` uses it. Complete list, with file:line:

| Symbol | Used at | Purpose |
|---|---|---|
| `device::{create, configure_virtual_memory, IID}` | `modules/d3d12x.rs:7,35ff,106,129` | the device entry points |
| `object::{HRESULT, Iid, Object}` | `d3d12x.rs:8` | types for the `create_device` signature |
| `root::{serialize, serialize_versioned, create_deserializer}` | `d3d12x.rs:111,115,120` | exported root-signature functions |
| `resource::use_allocator / use_page_mapper / use_many_page_mapper` | `d3d12x.rs:20-22` | give gpu the XMem allocator and page mapper |
| `on_failure`, `pipeline::known::flush_on_gpu_failure` | `d3d12x.rs:24,34` | host GPU failure ends the process (windows only) |
| `shader_cache::{precompile, stale_counts, use_shader_cache}`, `pipeline::use_pipeline_cache` | `d3d12x.rs:46,61,74,89-90` | shader/pipeline caches, app `translate`/`warm` commands |
| `titlewrite::import`, `port_descriptors::import`, `timeline::import` | `host.rs:85,87,95` | wrap host imports (`memcpy`, `memset`, waits) |
| `frame_phase`, `frames_begun`, `console`, `replay`, `pipeline::known`, `port_descriptors` | `lib.rs:17-34` | re-exports for the app |
| `timeline::span` | `dstorage.rs:785,1354`, `xmem.rs:1205` | profiling |
| `kernel_will_write`, `kernel_writing`, `title_memory_written` | `dstorage.rs:1583,1603,1612,1614`; `files.rs:538,573`; `xmem.rs:957,959` | tell the guard layer the kernel or DirectStorage wrote title memory |
| `pipeline::save_pipeline_cache` | `lifecycle.rs:382` | save on exit |
| `console::{current, Console, set}` | `xmem.rs:1938,1980,2110`; `xsystem.rs:110,142`; `run.rs:104-108` | which console the title sees (pure data, `console.rs`, 50 lines, no host dependency) |
| `on_wine()` | `xmem.rs:34` and many sites | `GetProcAddress(ntdll, "wine_get_version")` (`lib.rs:116-128`) |
| `probe_mapping`, `switched` | `xmem.rs:997,1418` | diagnostics |
| `title_memory_allocated / _placeholder / _replacing_placeholder / _section / _section_gone / _remapping / _remapped / _unmapping / _splitting / _view / _freed / _reading / title_view_shown` | `xmem.rs:129,172,175,491,680,1215,1299,1352,1390,1548,1577-1582,1723-1725,1746,1782,1875-1889,1996,2280` | the shadow/watch/inplace bookkeeping (see section 3) |

So the interface to replace is small (about 25 symbols). It splits into four groups:
1. Device entry: `device::create`, `device::configure_virtual_memory`, `device::IID`, three `root::*`.
2. Hooks HLE feeds into gpu: allocator, page mapper (single and many).
3. Memory-notice hooks (`title_memory_*`, `kernel_*`): become no-ops or disappear if GPU memory is the title memory (section 3).
4. Caches, timeline, console, diagnostics. `console` can be copied as is.

## 2. Title-visible objects: layout constraints

How objects are handed over (measured): The HLE exports exactly six D3D12 names (`modules/d3d12x.rs:105-134`): `D3D12ConfigureVirtualMemoryX`, `D3D12XboxCreateDevice`, `D3D12SerializeRootSignature`, `D3D12SerializeVersionedRootSignature`, `D3D12CreateRootSignatureDeserializer`, and the data import `IID_ID3D12Device` (bound to the address of `device::IID`, a 16-byte static, `device.rs:24`). Everything else reaches the title as method calls through object function tables. `create_device` returns the static `DEVICE` (`device.rs:115-123,156`); the other objects are boxed (`object::hand_out`, `object.rs:116-131`).

Common header (measured, `object.rs:42-48`): `#[repr(C)] Object { functions: *const *const () (+0x00), bits: u32 (+0x08), refs: AtomicU32 (+0x0c) }`, 16 bytes. The title also reads "device index bits 0-2" from `bits` (comment at `object.rs:45`, we keep zero). Tables start with IUnknown (3 slots), then object methods at slots 3, 4, 6 (`object.rs:217-222`, offsets 0x18, 0x20, 0x30).

Per object kind (the cited files exist under the same names in the public fork github.com/lobomfz/VIctory-xmem, `crates/victory-gpu/src/`; these are layouts of VIctory's own implementation as read from its source):

| Object | Fixed-offset facts the title relies on | Evidence |
|---|---|---|
| Device | `size_of == 0x58`: header, `null_constant_buffer: u64` (+0x10), `out_of_line: [u32;16]` (+0x18; byte 0 non-zero makes the title call methods instead of inlining) | `device.rs:103-119` |
| Command list | `put` pointer at +0x18, then four limits (all zero so every inline check fails), `reserved[64]`, root-header scratch (graphics and compute, 128 u32 each), `pipeline_shadow` ends at +0x560; newer titles' state flush writes at +0x544..+0x564, so we pad 256 u32 more. Our own fields follow after the console layout | `list.rs:99-147` (`offset_of!(List, put) == 0x18`, `pipeline_shadow + 32 == 0x560`) |
| Command allocator | header + `kind: u32` | `list.rs:93-97` |
| Queue | list type (`kind`) at +0x10 read inline; tables are 36 slots; newer titles (device created as `ID3D12Device11`, `device.rs:153`) have Signal and later methods two slots further (+0x70 becomes +0x80), `newer_slot`. CopyPageMappingsBatchX is slot 29 (0xe8) | `queue.rs:35-45, 1252-1296` |
| Fence | `value: AtomicU64` follows the header; "titles also read it straight from memory, at the fence's GPU address" | `fence.rs:31-39` |
| Pipeline state | `packet: [u32;8]` at +0x10 (the title copies 32 bytes from it) | `pipeline.rs:417-433` |
| Descriptor heap | header, `HeapDesc`, `start: u64` (first descriptor, in memory the title may supply: newer titles pass an address and size, `Placement`). The title writes descriptor records into it as bytes without an API call (comment at `descriptor.rs:~40-45`; `written: Option<Tracked>`) | `descriptor.rs:28-70` |
| Resource | Not read inline by the title except through its memory: GPU address = CPU address (`lib.rs:5-7`; `create_at_address` `resource.rs:2943-2984`; `Backing::Address`). Title also creates textures "without a resource object (device 0x230)" from address plus description (`texture_at`, `resource.rs:3084`) | `resource.rs:1123-1155, 2986-3144` |
| Heap | header, `HeapDesc`, `Memory` (from the title allocator for committed resources, own allocation for `CreateHeap`) | `resource.rs:1068-1108` |
| Tables | every table is over-long (device 160, list 160 slots) and unfilled slots log their offset and return `E_NOTIMPL` | `object.rs:294-370`, `device.rs:420`, `list.rs:2378` |

Consequences for the shim (guess where marked):
- The shim needs the same fixed offsets. These layouts are the only title-visible state: header 16 bytes, list `put`/limits zero, queue kind at +0x10, fence value in memory, descriptor heap memory under title control, pipeline `packet`.
- The title can read the fence value from memory without calling us (measured comment). The renderer therefore has to write fence values into title-visible memory (or the shim has to do it after the renderer reports completion). **Guess:** the same holds for query/timestamp results and "write immediate" packets (`queue::Written`, `queue.rs:18`), unverified.
- Descriptors live in title memory (descriptor-heap memory the title writes by itself). The renderer must decode the console's descriptor words (the existing `victory-shader` `resource` stage traces descriptor use; the layout knowledge for texture/buffer descriptors is in `descriptor.rs` and `descriptor/host.rs`, 2083 + 6147 lines; not read in depth).
- A "thin list" already exists: `list/thin.rs` (913 lines, `VICTORY_THIN=1`) appends arguments to a `Vec<u64>` word stream in `Front` and hands chunks of 1024 words to worker threads (`thin.rs:1-69`). That is the pattern the new shim wants (fixed-size records), and the table of which methods exist (`thin::table`, `list.rs:2382`) lists the method surface. It copies arrays and structs at the call (viewports, render target views), as the shim must.

## 3. The memory model today (xmem.rs)

Header comment: "console memory, served from host memory. The GPU side works from CPU addresses (unified memory)" (`xmem.rs:1-4`). The module serves `xmem.dll`, `kernel32.dll`, `kernelbase.dll`, `api-ms-win-core-memory-*` (`xmem.rs:2005`), and the only kernel32 override it exports is `VirtualFree` (`title_virtual_free`, `xmem.rs:1992-2000, 2007`).

### 3.1 Per-call behaviour

| Call | Host calls | State and notices | Lines |
|---|---|---|---|
| `XMemVirtualAlloc(base,size,kind,flags,protect)` | `VirtualAlloc2` with `MEM_ADDRESS_REQUIREMENTS` (range from flags: low 4 GiB for 32-bit, else 4 GiB to 2^40 or 2^(47-field)), alignment 2 MiB if asked. Console flag bits stripped (`PAGES_2M 0x2000_0000`, `PAGES_64K_BIT 0x40_0000`). Reservations of 64 KiB pages (kind has both bits, no MEM_COMMIT) become `MEM_RESERVE_PLACEHOLDER` with `PAGE_NOACCESS`. Non-placeholder reservations get `MEM_WRITE_WATCH` | `LOW_RESERVATIONS` list (32-bit reservations). Calls `title_memory_allocated`, `_placeholder`, `_replacing_placeholder`. `note_protection` logs only | 75-185 |
| `XMemVirtualQuery` | `VirtualQueryEx`; flags field filled with `GRAPHICS` if `State == MEM_COMMIT` else 0, tag 0 | none. shortcut: all committed memory reports as graphics memory | 223-245 |
| `XMemAlloc/Free` (+`Default`) | Calls the title's `__XMemAllocationHooks__` export if it has one. Default: Rust `alloc` with a 16-byte header, or `XMemVirtualAlloc` for 32-bit | `hooks()` caches the export | 296-373 |
| `XMemAllocatePhysicalPages(flags,*count,*pages)` | One `CreateFileMappingW(INVALID_HANDLE_VALUE, PAGE_READWRITE\|SEC_COMMIT on Wine, SEC_RESERVE otherwise)` per call, sized `count*64 KiB`. All or nothing | `Section{handle,pages,window,committed bitmap}`; `PAGES` table maps opaque page numbers (start `0x10_0000`, step 16 = 4 KiB frames, 21-bit `number>>4` limit) to `Slice{section,index}`; `title_memory_section(handle,size,on_wine)` | 635-710 |
| `XMemFreePhysicalPages` | none; drops the `Slice`s (the last one closes the section: `Section::drop`, `title_memory_section_gone`) | `PAGES` | 713-725 |
| `XMemMapPhysicalPages(addr,n,pages)` | `unmap` (`UnmapViewOfFile2(MEM_PRESERVE_PLACEHOLDER)`), then per run of consecutive slices of one section: `VirtualFree(MEM_RELEASE\|MEM_PRESERVE_PLACEHOLDER)` to split the placeholder, `MapViewOfFile3(section, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE)`, then `VirtualAlloc(MEM_COMMIT)` (skipped on Wine) | `Physical{views: BTreeMap<addr,(len,Slice)>, holes}`; `SHOWN` (page to addresses index); calls `title_memory_remapping` (guard), `_remapped`, `_view`, `_view_shown`; null `pages` = unmap | 1189-1246, 1713-1784 |
| `XMemMapPhysicalPagesScatter` | as above per 64 KiB page; groups of 64 ops (`GROUP`), a pool of up to 8 to 16 threads does the system calls (`pool` module); page number 0 = unmap | `change()` updates `views`/`holes`/`SHOWN`, same notices | 1250-1286, 1360-1394, 1535-1709 |
| `map_alias(to,from,len)`, `map_aliases` | The GPU queue's `CopyPageMappingsBatchX` calls these (via the callbacks above): look up the slice shown at `from` (`slice_at`), map it at `to` as well | needs `views` | 1293-1356 |
| `XMemGetWorkingSetStatistics`, `XMemTransferMemory`, `XMemIsToolsMemAvailable` | process memory counters; arithmetic against `console::current().title_memory()` | `TRANSFERRED` | 1928-1988 |
| `title_virtual_free` (kernel32 `VirtualFree` override) | `VirtualFree(address,size,kind)` after `title_memory_freed` unless the call only splits/coalesces placeholders | none | 1992-2000 |

Under Wine, "a physical page" is a 64 KiB slice of a pagefile-backed section (`CreateFileMappingW` handle); a mapping is a view of it that replaces a placeholder (Windows 10 placeholder APIs). Measured claim in the source: under Wine a committed section is a sparse file, committing page by page costs a wineserver request each, so Wine takes `SEC_COMMIT` and `commit()` returns true (`xmem.rs:656-660, 1788`). `VICTORY_SECTION_WINDOW` (default on) keeps one view of each whole section (`Section::window`, `xmem.rs:408-443`) for DirectStorage writes.

### 3.2 Who depends on xmem's state (measured)

- `dstorage.rs` calls (all `pub(crate)`): `pages_known` (`:1628,1682,1719,1729`), `page_window` (`:1653`), `write_physical` (`:1668,1673`), `pages_written` (`:1655,1676`), `pages_shown` (`:1186,1198`), `stream_notice` (`:1611`), `map_costs` (`:719`). Tests call `XMemAllocatePhysicalPages`, `XMemVirtualAlloc`, `XMemMapPhysicalPages`, `XMemFreePhysicalPages` directly (`:2003-2495`).
- gpu: `use_page_mapper`/`use_many_page_mapper` (the title's CopyPageMappings), and the `title_memory_*` functions that xmem calls, implemented in `watch.rs` (`lib.rs:166-173`: `title_memory_allocated`, `_freed`, `_placeholder`, `_remapped`, `_remapping`, `_replacing_placeholder`, `_splitting`, `_unmapping`, `_written`, `_reading`, `title_view_shown`, `kernel_writing`, `writing`) and `inplace.rs` (`title_memory_freeing`, `_section`, `_section_gone`, `_view`). These feed the shadow (`shadow.rs` 5979 lines), watch (`watch.rs` 6689 lines), in-place heaps (`inplace.rs` 1525 lines), `titlewrite` (525+697 lines), `kwatch`, `land`, `safecopy` (asm `rep movsb` copy with fault handler, `safecopy.rs:16`), `tdr`. All of this exists to copy title memory to the host GPU and back, and goes away when the GPU memory is the title memory.
- `registry`: `XMemVirtualAlloc` etc. are in the `xmem` module that `modules::all()` pushes under `#[cfg(windows)]` (`modules/mod.rs:71-72`).

### 3.3 What "a physical page pool backed by one exported GPU buffer" changes in xmem.rs

Design assumption from the brief: a pool = one Vulkan memory object, exported as an fd, mapped on the unix side at the title address in 64 KiB pieces. Review note (2026-11-28): one memory object is at most 4 GiB - 4 on this device (`vulkaninfo`: `maxMemoryAllocationSize` 0xfffffffc), and the title's physical pool is about 10.25 GB (doc knowledge/04, section 4.2), so the pool is at least three objects; `Slice{pool, index}` below already allows several.

Replace (the Windows-API half):
- `XMemAllocatePhysicalPages` (`:635`): no `CreateFileMappingW`. Allocate page numbers from the pool's free list and return them (the 21-bit `number>>4` rule at `:707-710` stays). One pool or one per call: the state becomes `Slice{pool, index}` with `pool` = the unix-side pool id instead of a handle.
- `XMemFreePhysicalPages` (`:713`): return pages to the free list; no section drop.
- `Section` (`:387-495`) and `View` (`:727-775`): replaced. A permanent unix-side mapping of the whole pool (CPU-visible) gives `Section::window` for free, so `write_physical` (`:832`), `page_window` (`:887`) and `PageWindow` become a pointer into the pool. `committed` bitmap, `commit_shown`, `commit()` (`:1787`) and `commit_refused` can go (there is no commit step).
- `show` (`:1745`), `split` (`:1732`), `map` (`:1713`), `Op::run` (`:1510`), `unmap` (`:1848`), `change` (`:1535`), `pool` module (`:1592`): the system calls (`MapViewOfFile3`, `UnmapViewOfFile2`, `VirtualFree` split) become calls into the unix library (`mmap(MAP_FIXED)` of the pool fd at offset onto the title address, and a PROT_NONE/anonymous restore on unmap). The bookkeeping (`views`, `holes`, `slice_at`) stays because `map_alias` needs "what page is shown at this address". The group/threads machinery was built for Windows' address-space lock; a unix `mmap` call is a different cost (**guess**, unmeasured). Whether a batched "map these 64 pages" call crosses the Wine unix-call boundary once is a design choice.
- `map_alias`, `map_aliases` (`:1293,1317`): keep, same logic over the new mapper.
- `XMemVirtualAlloc` (`:75`): keep the address-range constraint logic and the placeholder reservation (the reserved range must stay reserved in Wine's address space so nothing else lands there). Drop `MEM_WRITE_WATCH` and the `victory_gpu::title_memory_*` calls (`:124-127,129,172,175`).
- `title_virtual_free` (`:1992`): drop `title_memory_freed`. The unix mapping must be undone when the title frees the reservation (see 3.4).
- `SHOWN`, `Shown::note/forget/at`, `shown_at`, `pages_shown`, `pages_written`, `stream_notice` (`:528-596, 599, 815, 910, 951`): exist so the GPU side can tell which title addresses show bytes DirectStorage wrote through a side view. With one mapping that is the title memory, these are not needed (**guess**: no other consumer; `pages_shown` is also used by the dstorage streaming trace, `dstorage.rs:1186,1198`).
- `arrange` (`:1112`, renderer port 1) can go (it exists so a GPU heap sits in one stretch of one section; with one pool this is the allocator's job).
- `Costed`, `Busy`, `counted`, `MAPPING`, `lean`, `lift_thread`: diagnostics and Windows-lock tuning; drop or keep as stubs.

State to keep: `PAGES` (number to slice), `Physical.views`/`holes` (address to slice), `LOW_RESERVATIONS`, `TRANSFERRED`, the allocator hook lookup, `address_range`, `BasicInformation`/`WorkingSet` layouts (tests at `:2118-2122`).

Tests: 12 xmem tests (`:2025-2696`) use real Windows memory and one aborts Wine when run in parallel (NOTES.md:637, sourced from `<work>/NOTES.md`). They need to be rewritten against whatever the new backing is.

### 3.4 Where the title or Wine itself touches this memory through Windows APIs (measured where cited)

- `VirtualFree`: overridden (`xmem.rs:2007`). Under the new design a `MEM_RELEASE` on a range that the unix side has mapped will have Wine unmap its own view of the range; **guess**: Wine then also drops our fd mapping, since both are the same VMA range. The unix library needs to know and forget. Needs a test.
- `VirtualAlloc`, `VirtualProtect`, `VirtualQuery` by the title: pass through to the host (kernel32 is in `HostPolicy::default()` at `host.rs:19-24`; xmem exports only `VirtualFree`). `XMemVirtualQuery` calls `VirtualQueryEx`, which returns Wine's view of the range. **Guess:** after a unix-side `mmap(MAP_FIXED)` over a Wine placeholder, Wine's `State`/`Protect` still say "reserved/NOACCESS" because Wine did not map it. The one measured caller of `XMemVirtualQuery` is the title's BVH builder (comment `xmem.rs:219-222`), which wants the graphics flag on committed memory. The shim would need to answer from its own view table, not from `VirtualQueryEx`.
- `ReadFile`/`fread` into graphics memory: wrapped in `files.rs:538,573` with `kernel_writing`, because the guard layer makes pages read-only and the kernel's write fails instead of faulting (comment `files.rs:~525`). Without the guard layer the wrapper reduces to a plain pass-through. **Guess:** under Wine, `ReadFile` does a unix `read()` into the user pointer; a page mapped by `mmap` works in the kernel, but Wine may check its own view protection first. Needs a test.
- DirectStorage writes into addresses (`dstorage.rs:1603-1615`) and into physical pages (`:1653,1668`); with a persistent pool mapping this is a `memcpy` into the pool.
- Image patching by the loader (`VirtualProtect` on the title image: `thunks.rs:139`, `tls.rs`, `resolution.rs:282`, `frame_rate.rs:207`, `descriptor_sites.rs:164`, `console_insn.rs:198`) touches only the image and loader allocations, not graphics memory.
- The title's own faults: `crash.rs` installs a vectored handler (`AddVectoredExceptionHandler`, `crash.rs:23-27`) and `console_insn.rs` emulates Zen 2 instructions (`clzero`) by `VirtualQuery` on memory the instruction touches (`console_insn.rs:303-336`, cached per thread; the doc comment says the query cost 2-9 ms on large heaps). If the title `clzero`s GPU-mapped memory, that query reports Wine's view of it. **Guess:** same limitation as `XMemVirtualQuery`.

## 4. Other HLE modules that touch GPU or graphics memory (measured)

- `dstorage.rs` (2554 lines, windows-only): destination is an address or physical pages (`into_destination`, `:1596-1640`); BCPack decode (`victory_formats::bcpack`, `:32`) and zlib decode go straight into the destination. Touch points with gpu: `kernel_writing`, `kernel_will_write`, `title_memory_written`, `timeline::span`; with xmem: the `pages_*`/`write_physical`/`page_window` functions in 3.2. Everything else (queue, status arrays, file IO) is not graphics.
- `files.rs` (1020 lines): `ReadFile`/`fread` wrappers (`:538,573`). Remove the `kernel_writing` lines.
- `xg.rs` (784 lines): the texture-layout library. Uses `victory_formats::texture` only (`xg.rs:16`), no gpu and no host calls. Copies linear data into tiled title memory and back on the CPU. It needs no change, and the renderer can use the same `victory_formats` code to understand title texture layouts.
- `host.rs` (HLE host pass-through): wraps imports with `titlewrite::import`, `port_descriptors::import`, `timeline::import` (`host.rs:83-96`). With the gpu crate gone these three lines go.
- `lifecycle.rs:382`: `save_pipeline_cache`.
- `xsystem.rs`: console model strings from `console` (`:110,142`).
- `display.rs`: `take_screenshot` returns not-supported; the comment (`:129-135`) says a hook in the GPU side would be needed. No other graphics.
- `media.rs`: Media Foundation proxy for local files. No D3D12 references (grep for `Direct3D|D3D12|Dxgi|Texture` over media/display/xgameui/gameinput found only the comment above). Video playback frames are produced by the title, which uploads them itself (**guess**; not traced).
- `audio.rs`: `victory_formats::xma` only.
- `image_watch.rs`: diagnostics only.
- Not read in depth: `gameinput`, `xgameui`, `xstore`, `xuser`, `net`, etc. None contains `victory_gpu` (measured by the grep in 1.2).
- Present/swap chain: `PresentX` is queue slot 30 (`queue.rs:1268`), implemented in gpu (composition: `compose.rs`, `host.rs`). The window itself comes from the host desktop window ("the host's desktop window stands in for the console's single core window", `host.rs:~35` comment). A Linux-side Vulkan swapchain needs a native window or the Wine window; not studied here.

## 5. Windows-only code and what builds with which target

### 5.1 Windows-specific code (measured)

- `victory-loader`: whole crate is Win32-based. Portable pieces: `prepare.rs` (283 lines, PE patch into a DLL), `publish.rs`, `resolve.rs`, `resolution.rs`/`frame_rate.rs` (patch tables, apply is windows-gated), `crash.rs` is not gated at module level (`lib.rs:21`) but uses `windows-sys` throughout. Gated with `#[cfg(windows)]`: `console_insn`, `descriptor_sites`, `threads`, `thunks`, `tls`, `write_sites`, `windows` (`lib.rs:18-45`). Windows APIs used: `LoadLibraryExW` mapping (`windows.rs`), TLS rewrite of `mov r64, gs:[0x58]` (`tls.rs:1-9`), TLS callback registration in the `.CRT$XLAV` section so Windows calls us on every thread start (`threads.rs:249`), `atexit` (`threads.rs:77`), vectored exception handler plus `RtlLookupFunctionEntry`/`RtlVirtualUnwind` (`crash.rs`), inline `asm!` for Zen 2 instruction emulation (`crash.rs:1088-1126`).
- `victory-hle`: modules gated `#[cfg(windows)]`: `apu, dstorage, files, lifecycle, media, net, xmem, xsystem` (`modules/mod.rs:11-74`). The other modules are not gated, so they are meant to compile on non-Windows targets (**guess**, not built here). A second TLS callback `.CRT$XLY` appears only in a test (`host.rs:182`).
- `victory-gpu`: Windows-only for most of its 107k lines (everything under `#[cfg(windows)]` in `lib.rs:18-112`). The portable-compiling remainder is the object tables and descriptions (about 15.5k lines, see section 7).
- Note: `CLAUDE.md` in the tree root says "the tree does not build natively on Linux at ffe310e" (`xmem` is windows-only but used ungated by `d3d12x.rs`; upstream PR #235). In that tree `d3d12x.rs:20-21` still references `super::xmem::` outside a `cfg(windows)` block, so the same break applies (measured: `d3d12x.rs:20-22` has no cfg; `modules/mod.rs:38-39` gates `xmem`). Not built here.

### 5.2 Build target: MSVC or gnu?

Measured:
- `rust-toolchain.toml`: channel 1.98.1, `targets = ["x86_64-pc-windows-msvc"]`, components rustfmt+clippy.
- `.cargo/config.toml` contains only the `xtask` alias (no linker, no rustflags). Only `victory-gpu/build.rs` and `victory-shader/build.rs` exist, and both only fingerprint source files and print `cargo:rustc-env` / `rerun-if-changed`. No `rustc-link-*` lines anywhere. CI runs clippy/test on `windows-latest` (`.github/workflows/ci.yml:29-31`).
- No `link_args`, no `/DELAYLOAD`, no `.def` files. Link attributes: `#[link(name = "ntdll", kind = "raw-dylib")]` in gpu (`host.rs:9002`, `watch.rs:2469`), `#[link(name="kernel32")]`/`ntdll` in `timeline/report.rs:19-24` (gpu), `#[link_name = "exit"]`/`"abort"` in `hle/modules/kernel.rs:495-497`. `loader` has none.
- Section-name tricks: `.CRT$XLAV` (loader). This relies on how the linker orders CRT sections. **Guess:** works with MinGW's ld because MinGW's `tlssup.c` uses `.CRT$XLA`/`.CRT$XLZ` markers and Rust's own std on windows-gnu uses `.CRT$XLB`. Not tested.
- `global_asm!` with Intel syntax in `victory-gpu/safecopy.rs:16` (gpu only, goes away).
- Uses of the `windows` crate: loader, none; hle only with the `diagnostics` feature (`victory-hle/Cargo.toml`); gpu and shader heavily (host D3D12).
- The `windows-sys` crate (loader, hle, gpu) is the plain Win32 import. On gnu targets `windows-sys` 0.61 / `windows-link` uses `raw-dylib` import libs (**guess**; needs `dlltool`). The installed toolchain does not include a gnu std: `<work>/rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu/lib/rustlib/` holds `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` only (measured with `ls`). `x86_64-w64-mingw32-gcc`, `clang` and `lld-link` exist in `/usr/bin` (measured with `which`).

Answer: the existing tree is built with MSVC-target (cargo-xwin). Whether loader+hle build with `x86_64-pc-windows-gnu` is **not measured**; the code has no MSVC-only build step in loader/hle (no build script, no link args), so a gnu build is plausible but needs a try: add the target with the toolchain at `<work>/rustup` (or system rustup), build `victory-loader` and `victory-hle` alone, with the `.CRT$XLAV` callback and `windows-sys` as the likely failure points.

## 6. How the existing build is produced on this machine

Measured (files):
- `<work>/NOTES.md:70`: The diagnostics build uses cargo-xwin with `--profile diag --features diagnostics` and outputs `target/.../diag/victory.exe`.
- `NOTES.md:1260`: The final cargo-xwin commands for both builds used the same `x86_64-pc-windows-msvc` target and were locked. Release and diag outputs in `<earlier-target>`, `target-run59` etc. (`ls <work>` shows `<earlier-target> ... target-run59`, `target-xtx`, `target-check`).
- `<work>/cargo/bin` contains `cargo-xwin` (11.8 MB), `cargo`, `rustup`, `rustc`, etc. as rustup shims; `<work>/rustup/toolchains/1.98.1-x86_64-unknown-linux-gnu`; `<work>/xwin-cache/clang-cl -> /usr/bin/clang`. The `cargo/env` file still names the old HDD path `<home>/<mount>/cargo/bin` (measured, `cat`).
- Earlier notes: Windows builds use cargo-xwin from `<work>/cargo` and `<work>/rustup`, outside the system PATH. The system rustc has no Windows target. The build of fxceless's VIctory fork used cargo xwin with the diag profile and `CARGO_TARGET_DIR=<work>/target-check`.
- Logs `build-run59.log` and `build-diag.log` show `Finished release profile [optimized + debuginfo]` for `victory-ours-run59` and diag builds respectively (measured, `head`).

Sourced (earlier build notes, not re-measured by me): the command is

```
W="<work>"
CARGO_HOME=$W/cargo RUSTUP_HOME=$W/rustup XWIN_CACHE_DIR=$W/xwin-cache \
PATH=$W/cargo/bin:$PATH CARGO_TARGET_DIR="$W/<earlier-target>" \
  cargo xwin build --profile diag -p victory --features diagnostics
```

(`--locked` per `NOTES.md:1260`; the release build is the same with `--release`). I did not find this exact line in NOTES.md (`grep -n "CARGO_HOME\|RUSTUP_HOME\|XWIN_CACHE_DIR"` found nothing in NOTES.md), so treat the environment variable list as sourced from the observation. Not run.

Also on disk (not examined, possibly relevant to the design): `<work>/tools/udmabuf-test`, `fault-test`, `protect-test`, `vkd3d-build`, `dxil-spirv`.

## 7. Rough line counts: reuse versus replace (measured with wc; the judgements are mine)

| Part | Lines | Verdict |
|---|---|---|
| victory-core | 456 | reuse (config, outside-repo guard, logging) |
| victory-pe | 1,635 | reuse |
| victory-pipeline | 259 | reuse |
| victory-formats | 5,457 | reuse (also needed by the renderer for texture layouts, BCPack) |
| victory-game | 243 | reuse |
| victory-loader | 6,401 | reuse. Optional or title-patching parts that tie to gpu "ports": `descriptor_sites` 318, `write_sites` 477, `frame_rate` 336, `resolution` 430, diag-only `profile`/`stacks` (195+258) |
| victory-hle | 23,268 | reuse about 20.4k. Replace `d3d12x.rs` (152) and rework `xmem.rs` (2,696). Edit about 30 lines in `dstorage.rs`, `files.rs`, `host.rs`, `lifecycle.rs`, `lib.rs` |
| victory-shader | 50,805 | reuse as the GFX10 decode and IR front end (`ir`, `structure`, `resource`, `io`); the `emit` back end writes DXIL, so a Vulkan renderer needs another back end or a DXIL-to-SPIR-V step (**decision for another document**; `<work>/tools/dxil-spirv` exists) |
| apps/victory | 4,335 | reuse `run.rs` startup (621 lines) with the gpu hooks removed; `replay.rs` (507) depends on gpu replay; drop |
| victory-gpu | 107,107 | replace. Portable object-table modules worth reading as the spec of the interface (not copying): `list.rs` 2,456, `resource.rs` 4,635, `queue.rs` 1,389, `descriptor.rs` 2,083, `device.rs` 601, `dxgi.rs` 363, `fence.rs` 246, `frame.rs` 388, `object.rs` 564, `pipeline.rs` 921, `query.rs` 159, `root.rs` 582, `signature.rs` 296, `console.rs` 50 and similar (total of those listed plus `probe`, `switch`, `timeline`: 15,486). Of these `root.rs` (serialization of root signatures), `console.rs` and `object.rs` (GUID, table, private data) are directly liftable. The other ~91k (shadow, watch, inplace, host, draw, texture, land, port_*, indirect, descriptor/host) is the CPU-copy and D3D12 translation machinery the new design removes |

Startup order of `run` (measured, `apps/victory/src/run.rs:39-243`): CPU check (AVX2); `lifecycle::wait_for_previous`; `Config::load`; `prepare` (patch exe to DLL); `identify` build; `d3d12x::use_shader_cache`; `loader::load` (map image copy via `LoadLibraryExW`); `runtime::set_main_image`; `HleResolver`; read `MicrosoftGame.config`; mount `G:`/`T:`; `console::set`; `load_title_dlls`; bind imports (`bind_imports`, order: title DLLs then exe); optional patches (`write_sites`, `descriptor_sites`, `frame_rate`, `resolution`); `report_crashes`; `set_before_thread_shutdown`; `log_crashes_to`; `use_console_timers`; `set_title_dll_loader`; `spawn_main` (TLS callbacks, entry point on a thread with the image's stack size). The gpu crate is not touched by name at startup; it comes alive on the title's first `D3D12XboxCreateDevice`.

## What this means for tessera

**Reuse choice.** Recommendation: fork with victory-gpu removed, vendored as a pinned snapshot, rather than a git dependency on upstream.

- A git dependency on a pinned VIctory commit does not work cleanly. `victory-hle` has a hard dependency on `victory-gpu` (`Cargo.toml`) and calls it at about 60 sites, including `d3d12x.rs` and `xmem.rs`, which must change. Cargo cannot patch out a dependency of a dependency.
- Vendoring the tree as it is (a plain copy without Git metadata) and editing keeps the loader and HLE crates and their 12+ tests. The edits are small: 6 files for the gpu-removal (`d3d12x.rs`, `xmem.rs`, `dstorage.rs`, `files.rs`, `host.rs`, `lib.rs`, `lifecycle.rs`, `xsystem.rs` console import). Keep `victory-loader` unmodified (it has no gpu dependency), so it can later be taken as a git dependency if upstream stays stable (**guess**).
- Do the removal by replacing `victory-gpu` with a new `tessera-shim` crate that exports the same 25 symbols from section 1.2 (or by cutting HLE's references down to a small trait). Items 3 and 4 of that table become empty functions on day one. That lets the first milestone be "the title reaches `D3D12XboxCreateDevice`" with nothing else changed.
- The GPL licence of VIctory (`LICENSE`, brief) applies to the vendored crates.
- Keep the asset-policy check (`cargo xtask policy`), since the loader and HLE crates are subject to Rule #1 in the tree's `CLAUDE.md`.

**Minimal shim surface for the first frame** (a list from the code; which of these the title really calls before the first present is **unmeasured** until a run, since no replay or call log exists; the gpu crate logs unimplemented slots by offset, so the first runs will list the rest):

1. D3D12 exports (measured, 6 names): `D3D12ConfigureVirtualMemoryX` (fill `lowest/highest`; today the user address range), `D3D12XboxCreateDevice` (checks version `0x0002_0004`; returns the static device; remembers if created as `ID3D12Device11` for the newer queue/list layouts), `D3D12SerializeRootSignature`, `D3D12SerializeVersionedRootSignature`, `D3D12CreateRootSignatureDeserializer` (liftable from `root.rs`, pure CPU), data import `IID_ID3D12Device`.
2. Device table (`device.rs`, 13 implemented functions here): QueryInterface, `CheckFeatureSupport` (options, architecture, feature levels, format support, multisample answers are in `device.rs:246-325`), node count, create calls for queue, allocator, list, fence, heap, committed and placed resource, resource at an address, descriptor heap, root signature, pipeline states, command signature, query heap, `CreateShaderResourceView`-style descriptor writers, `GetCopyableFootprints`, device methods 0x230 (placed texture view without a resource), 0x250 and 0x258 (register/unregister page pool). Slot numbers are in the tables of `device.rs:420` and the files named in section 2.
3. Queue: Execute (0x50), Signal, Wait, `CopyPageMappingsBatchX` (slot 29), PresentX (slot 30), the frame-token submission (0x118 on newer layouts), `GetDesc`, timestamp frequency.
4. Fence: Get/SetEventOnCompletion, Signal, completed value, written to memory.
5. Command allocator: Reset. Command list: Close, Reset, and the recorded commands as fixed-size records (about 66 `extern "system" fn` in `list.rs` and the 160-slot table). The thin-list code (`list/thin.rs`) is the template for the record format.
6. Descriptor heap (`descriptor.rs`, 23 functions): handle increments, heap start, descriptor creation (SRV/UAV/CBV/RTV/DSV/sampler) and copies, since the title writes records into memory itself.
7. Heaps and resources (`resource.rs`, 32 functions): placed and committed creation, `Map`/`Unmap` (memory is always mapped), GPU virtual address (= CPU address), `GetDesc`, footprints.
8. DXGI side (`dxgi.rs`, 16): adapter, factory, output, mode list, device query (the title asks for a console `QueryInterface` from the device, `device.rs:172-181`).
9. HLE xmem calls rewritten as in 3.3 (`XMemAllocatePhysicalPages`, `XMemFreePhysicalPages`, `XMemMapPhysicalPages(Scatter)`, `XMemVirtualAlloc`, the `VirtualFree` override, `map_alias`/`map_aliases`, `XMemVirtualQuery` answering from the shim's own view table).

**Order of work I would suggest (guess, not a measured plan):**
1. Copy the earlier private VIctory tree (minus `victory-gpu`, `apps/victory/src/replay.rs`, `translate`/`warm` shader-cache commands) to a new workspace. Make `victory-hle` compile against a stub `tessera-shim` that returns `E_NOTIMPL` and logs slot offsets. Build with the same cargo-xwin command (section 6). Verify the title reaches `D3D12XboxCreateDevice` under Wine, with no GPU at all.
2. Prove the memory path before writing a renderer: one pool fd mapped at a title address from the Wine unix library, then `VirtualQuery`, `ReadFile`, `VirtualFree`, `clzero` emulation and exception behaviour over it (the open questions marked **guess** in 3.4). The `<work>/tools/{udmabuf-test,fault-test,protect-test}` programs look related; I did not run or read them.
3. Only then the object tables, taking layouts from section 2 and slot numbers from the gpu crate.

Open questions that would change this plan: (a) does Wine's `VirtualQuery`/`ReadFile`/`VirtualFree` stay correct over a unix-side `mmap(MAP_FIXED)` that Wine did not create; (b) does gnu or only msvc build the loader and HLE; (c) which shader back end replaces DXIL emission.
