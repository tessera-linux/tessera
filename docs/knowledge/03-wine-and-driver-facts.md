# 03. Wine, vkd3d-proton, RADV/amdgpu and kernel facts

Each fact is labelled **measured** (on this machine, with the test or run named), **sourced** (a URL or document as recorded in the notes; not re-checked here) or **guess** (kept as the notes labelled it). Machine: GPU named "AMD Radeon RX 6800 (RADV NAVI21)" by the driver, 16 GB (the notes call it an RX 6800 XT; see doc 01), Mesa 26.2.5, Ryzen 5 5600X, kernel 7.2.15, system Wine 11.20 plus an indexed-wineserver patch (see 3.1). Standalone tests are in `<work>/tools/udmabuf-test/` (and `tools/protect-test`, `tools/fault-test`). NOTES.md line numbers refer to the 2026-11-28 snapshot.

## 1. Protection changes, faults and address-space calls under Wine

### 1.1 Cost of a protection change (measured)
Test `tools/protect-test/wine_protect_test.c`, Wine 11.20 through the indexed wineserver, scratch prefix, one thread timing 20,000 pairs of VirtualProtect (read-only, read-write) on one 64 KiB section view, and a "read-only, write fault, handler opens" cycle. One or two runs a row; noisy by about 20 % (NOTES.md L1429-1450).

| Condition of the process | Pair (us) | Fault cycle (us) |
|---|---|---|
| quiet | 6.1-6.6 | 8.9-9.1 |
| 150 threads asleep | 6.8 | 9.2 |
| 10,000 / 100,000 other 64 KiB views | 6.6 / 6.6 | 9.3 / 9.1 |
| 100,000 reserved holes | 6.6 | 9.2 |
| 6-14 threads spinning | 11-16 | 15-16 |
| 18-30 threads spinning (more than CPUs) | 16-48 | 24-45 |
| 4 / 8 threads taking page faults only | 11.5-12.6 / 20-27 | 15 / 32-34 |
| 1 thread committing and decommitting 1 MiB | 13.7-15.2 | 237-242 |
| 4 such threads | 55-65 | 1,553-2,243 |
| 8 such threads | 111-137 | 2,880-2,893 |
| 4 commit+touch+decommit, 4 protectors, 8-12 spinning | 73-79 | 83-100 |

Reading (measured, then a guess about mechanism): the number of mappings, holes or sleeping threads does not matter. Busy CPUs double the cost. Other threads changing the address space at the same time multiply it, the fault path most of all. One such thread gives the game's observed 230 us for a block-opening fault. The mechanism (guess): Wine's process-wide virtual-memory lock, which the fault handler also takes, and the kernel's address-space lock. Not looked at.

In the game (measured): about 34-38 us a protection change (about 70 us a pair), about 230 us per opening fault (runs 45, 49, 51; L1075, L1230, L1283). A fault stepped over without opening a block: 2.5 us (3.2-4.3 with 10 busy threads); fault plus guard cycle 8.0-8.3 us (14.5-19.9); two protection changes 5.3-5.5 us (11.7-14.6) (`tools/fault-test`, run 49, L1227-1228).

Author's Windows runs (sourced, `crates/victory-gpu/src/titlewrite.rs` header as quoted in `HANDOFF-codex-cpu-2026-11-26.md`): about 5 us a change, 590 write faults a frame.

### 1.2 Sources of address-space calls in the game (measured, per frame)
About 1,000 protection changes (about 33 ms), about 190 allocator blocks of 64 KiB-1 MiB (8.5 ms in the allocator; Wine's heap gives a large block its own allocation and frees it at once), about 110 title map/unmap calls (run 57, L1451-1464). Our own threads took about 37,000 minor faults a second (about 146 MB of fresh pages a second) in run 49 (L1453-1454).

### 1.3 Section map/unmap cost
- Measured (runs N, Q, T, U; L463-467, L501-502, L686-687): about 0.4 ms a call under stock Wine, growing during a run from 0.09 to 0.5-1.6 ms as views accumulate (one-page MapViewOfFile3 also reported slower with every view by upstream #834, sourced, L33).
- Measured (run V, L698-709): with the indexed wineserver (patch `target-remap/research/wine-11.20-view-index.patch`, 153 lines: a per-process red-black tree of views for the overlap check `is_valid_view_addr` and exact-base lookup `find_mapped_view`, instead of walking a list), per-remap OS time stayed 0.03-0.06 ms for 15 minutes. The patch author's benchmark: replacement at 32k views 157 to 34 us, at 65k 226 to 36 us. The growth was wineserver's linear view-list walks; wineserver CPU fell to 1-2 %.
- Measured (run T): wineserver CPU 30-50 % average per 30 s early in the world with stock Wine, peaks 76-94 % (run U, L693).
- Measured: ntsync is in use; the game holds 252 ntsync handles; wineserver did 4,108 wake-ups a second (run 49, L1226).
- The mmap-in-a-helper route (section 4) bypasses wineserver for the pieces: 2.5-2.6 us a mapping (measured, 2026-11-28).

### 1.4 Wine limits and quirks (measured unless marked)
- `vm.max_map_count` is 1,048,576 on this machine; the game process held 32,800-43,400 mappings during runs (run U, L691-692). Arithmetic, not measured: 10.25 GB of title physical-page views in 64 KiB pieces is about 168,000 pieces, each its own mapping if file-offset order is shuffled.
- Wine tests of xmem run in parallel can abort Wine itself (virtual.c:1502 `create_view`: assertion `view->protect & VPROT_SYSTEM`, 6 of 10 runs); not seen serially (L641-643).
- `NtQueryVirtualMemory` class 7 (MemoryRegionInformationEx) fails under Wine, so the fork's "known holes" path stays empty and every absent block is probed with VirtualQuery (L1105-1108 area; run 24 tests L725). About 20,592 hole questions a frame cost 73 ms summed (run 31, L905-906).
- Windows code's own `syscall` instructions are taken by Wine as Windows system calls: memfd_create from PE code returned 0xC000001C (`wine_section_test`, L525-526). Linux calls need a Wine unix library.
- Loading a unix library by explicit path works from plain MinGW code: NtQueryVirtualMemory with class `MemoryWineLoadUnixLibByName` (1002) and a `\??\Z:\...\helper.so` name returns a function table, called through ntdll's `__wine_unix_call_dispatcher` (measured, L525-528). The same route carries every helper in the tests.
- `wine_server_fd_to_handle` and `wine_server_handle_to_fd` are reachable with GetProcAddress on ntdll (measured, L528).
- Wine's own userfaultfd-based write watch is active: the game holds 1 userfaultfd and the system ntdll.so has UFFD and PAGEMAP_SCAN code (run 43, L1051-1052).
- The fork's profiler cannot suspend threads under Wine (SuspendThread -1 for every thread, L437-439). `perf` cannot attach (ptrace_scope=1); launch the program under it (L695). winedbg `bt all` works (about 2 s) (L402-403).
- CPU sets set by the title or fork are not turned into Linux affinity by Wine (the lane-core switch did nothing; mechanism a guess, L874-877).
- Priorities do not rise: RLIMIT_NICE is 0 (L1031-1032). Wine's server applies priorities only when RLIMIT_NICE allows (research, L1059-1060, sourced).
- SRW lock errors ("not owned exclusive") appear in every run (about 6,200 in runs Q/S/T; 181 in an early run; 192 in run 24); not shown to cause any stop (L50-51, L668-669, L732).

## 2. Write watch and kernel write tracking

### 2.1 Native test (measured, `uffd_shmem_test.c`, 2026-11-26 23:35, kernel 7.2.15)
A memfd mapped twice MAP_SHARED. Mapping A registered with userfaultfd (user-mode-only, WP_ASYNC | WP_UNPOPULATED), read with PAGEMAP_SCAN (PAGE_IS_WRITTEN, re-arm with PM_SCAN_WP_MATCHING). Registration accepted; 0 pages when nothing written; 100 writes gave 100 pages; no fault reaches the process. Limit: 100 writes through the alias (mapping B) were reported as 0 pages, so tracking is per mapping. Cost: one scan with 534 blocks of 64 KiB written took 318 us over 256 MiB, 954 us over 2,048 MiB; mprotect read-only and back for the same 534 blocks took about 3,420 us on one thread without faults (L1081-1092).

Sourced (docs.kernel.org userfaultfd.html and pagemap.html, as recorded): async mode generates no message and is resolved by the kernel; applicable to all kinds of memory; shmem none-PTEs are write-protected like present ones.

### 2.2 Inside Wine on section views (measured, `wine_uffd_test.c` + `uffd_helper.c`, 2026-11-26 23:50, one run, system Wine 11.20)
1. A view of Wine's own anonymous section, 256 MiB: registered; 0 pages when nothing written; 100 writes gave 100 pages; 0 access violations.
2. Alias: 100 writes through view 2, scan of view 1: 0 pages. Registering view 2 as well: its 100 writes gave 100.
3. VirtualProtect read-only and back on a tracked megabyte: tracking intact (0 pages, then 16 writes gave 16).
4. Kernel write: ReadFile of 64 KiB into the view reported 16 pages.
5. Wine's MEM_WRITE_WATCH beside ours: GetWriteWatch after 3 writes gave 3. No conflict.
6. xmem's way (placeholder, MapViewOfFile3 with MEM_REPLACE_PLACEHOLDER): registered, 50 writes gave 50. After UnmapViewOfFile2 (MEM_PRESERVE_PLACEHOLDER) and map again, the scan fails with EPERM (registration gone). Every new mapping must be registered; EPERM tells when one is not.
7. Cost: one scan over 534 written 64 KiB blocks in 256 MiB: 317 us. VirtualProtect pair for the same blocks, one thread, no faults: 3,735 us (3.5 us each). In the game a re-protected block cost about 34 us.

### 2.3 What the kernel watch cost in the game (measured, runs 46-48)
See doc 02, entry C1. Per askings: about 3.3-5.2 us each; 82,000-87,000 askings a frame in form 1.

### 2.4 Not tested
Tracking on a dma-buf mapping of driver memory (the new design's memory) is not tested; tracking writes of the kernel into the range (file reads on dma-buf); behaviour of Wine's userfaultfd registration on ranges it did not register (gitlab.winehq.org refused the fetch, L1092).

## 3. udmabuf, host-pointer import and GPU-side costs (native, measured)

### 3.1 Import cost per submission (`udmabuf_test.c`, one run per size, 2026-11-25, L503-510)
Memory kinds: A driver host-visible memory; B memfd to /dev/udmabuf to dma-buf (VK_EXT_external_memory_dma_buf); C the same memfd as a host pointer (VK_EXT_external_memory_host). Cost of a submission copying 64 KiB with N imports alive:

| N imports | A (driver memory) | B (udmabuf) | C (host pointer) |
|---|---|---|---|
| 64 | 42 us | 107 us | 320 us |
| 256 | 43 us | 197 us | 866 us |
| 1,024 | 43 us | 695 us | 19,174 us (bandwidth falls to 3.4 GB/s) |

- B coherency: CPU write, GPU copy, read through a second mapping of the same memfd pages: seen. Aliasing works.
- B bandwidth 12.3-14.1 GB/s.
- Limits on this machine: udmabuf `size_limit_mb` = 64 (root-settable; an agent claimed INT_MAX by default; the measured value wins, L521); `list_limit` 1,024.
- The driver refuses a shared (memfd) mapping as a host pointer; C needed private memory.
- C's blow-up matches run 25's kernel time with in-place memory (L509-510). The cause is a guess (BO locking and reservation per submit, an amd-gfx 2019 message, sourced).

### 3.2 Driver-allocated memory exported as a dma-buf (`dmabuf_export_test.c`, native, Mesa 26.2.5, one run, 1 GiB a kind, 2026-11-28, L1526-1538)
The memory the driver allocates, exported with vkGetMemoryFdKHR, mapped with mmap in 16,384 shuffled 64 KiB pieces plus a second mapping of one piece. D = device-local and host-visible (memory type 3); E = host-visible, cached system memory (type 5).

| Result | D (video memory) | E (system memory) |
|---|---|---|
| All mappings ok | yes | yes |
| Cost of a mapping | 2.53 us | 2.54 us |
| First touch | 5.05 us | not recorded in notes |
| CPU to GPU and GPU to CPU through both mappings | coherent | coherent |
| CPU write, sequential | 4.09 GB/s | 6.75 GB/s |
| CPU read, sequential | **0.009 GB/s** | 4.33 GB/s |
| Scattered 64-byte CPU write | 6 ns | not recorded |
| GPU copy out of it / into it | 55.8 / 216 GB/s | 14.2 / 14.3 GB/s |
| Submission of a 64 KiB copy | 43.0 us (kernel 10.8) | 42.4 us |

Conclusions the notes drew: on native Linux the console memory model can be had for real (one driver buffer mapped at title addresses, aliasing included, no copies, flat per-submission cost, unlike imports B and C). D must hold only memory the CPU does not read (9 MB/s read).

### 3.3 Sourced reports about this approach (not measured here; recorded L536-558)
- AMD kernel refuses userptr for file-backed VMAs; libdrm passes an anonymous-only flag, amdgpu returns EPERM (shadPS4 fork kaaburgh/shadPS4#9).
- AnyPS5 (#16466, Apple/Honeykrisp) implemented udmabuf chunks for guest RAM, rendered correctly, no timings; RADV GTT exhaustion at about 7.3 GiB of imports plus copies in one case.
- shadPS4 PR #2819: host import "may fail on AMD Linux sometimes", kept opportunistic with a copy fallback.
- udmabuf: QEMU virtio-gpu blob uses it; a July 2026 LKML patch proposes size limit 0 (unlimited).
- NVIDIA stale-read report with cached dma-buf (not AMD).
- TuxBox #147 (RX 6700 XT, RADV): thousands of 64 KiB imports put the queue thread in cs_submit; caching imports raised presents 72 to 117 and 110 to 640 per 10 s.
- Upstream VIctory #880: MEM_WRITE_WATCH memory imported reads zeros on the GPU; #844: in-place buffers GPU time 0.3 to 5-15 s a frame; #1147: scattered GPU reads of imported system memory 0.3-0.4 GB/s, TDR.
- Wine MR 9115/9166 (2025-10, merged): Vulkan memory D3DKMT import/export and host-fd import mapping dma_buf onto external_memory_fd. MR 10251: anonymous mappings via memfd_create. vkd3d-proton PR #3438 (fd import) closed unmerged.

## 4. Export inside Wine (`wine_export_test.c` + `export_helper.c`, 2026-11-28, L1539-1552)

Setup: game prefix, system Wine 11.20 plus the indexed wineserver, an own Vulkan device through winevulkan, 256 MiB a kind, one run.

1. `vkGetMemoryWin32HandleKHR` (opaque Win32 handle) gives a handle. `wine_server_handle_to_fd` on it fails with 0xc0000024 (measured).
2. What works: the **server request `d3dkmt_object_open`** (request number 303 in Wine 11.20; type 6 = resource; it must be sent with no reply buffer: with one the server answers 0xc000000d) returns the server's inner handle. `wine_server_handle_to_fd` on that gives the file descriptor, a "/dmabuf:" (measured).
3. Both D and E: 4,097 pieces of 64 KiB mapped by the unix helper with MAP_FIXED over VirtualAlloc'ed committed space: 0 failed, 2.5-2.6 us a mapping. CPU to GPU: 0 of 4,096 pieces wrong. GPU to CPU seen through both mappings of a piece. ReadFile straight into a piece works and the GPU reads the bytes. VirtualProtect read-only works, the write faults, and after the handler the GPU sees the write. VirtualQuery reports committed, read-write, private.
4. No Wine patch and no vkd3d-proton patch were needed for this much (note's statement).

**Not tested:** a D3D12 resource over such memory (vkd3d-proton ec20719 has CreateSharedHandle for committed resources with the shared heap flag, resource.c lines 4473-4526, and `ID3D12DXVKInteropDevice` with GetVulkanHandles and CreateResourceFromBorrowedHandle; no fd export); many GiB; MEM_RESET or decommit by Wine over the pieces; what the title's reads cost on D; scattered GPU reads of E; which title allocations the CPU reads back.

### 4.1 Wine section pieces, with our own memfd (`wine_section_test.c`, 2026-11-25, L524-535)
- Our own memfd (sealable, F_SEAL_SHRINK), converted with `wine_server_fd_to_handle` and CreateFileMapping, mapped twice: same bytes; a Linux mapping of the memfd sees them too. PASS.
- udmabuf made from that memfd inside the Wine process: the dma-buf reads the views' bytes and the views see a byte written through the dma-buf. PASS.
- Control: Wine's anonymous section memfd cannot be sealed (EPERM).
- Not tested: MapViewOfFile3 with placeholders on such a section (what xmem does); importing the dma-buf into Vulkan inside Wine and into vkd3d-proton as a heap; GPU speed on it.

## 5. Wine, vkd3d-proton and driver internals (sourced from source reading, 2026-11-25; "Research (2 agents, source read, nothing run)", L511-523)

- vkd3d-proton ec20719 has no fd or dma-buf import. `OpenExistingHeapFromFileMapping` maps the view, imports it as a host pointer, and unmaps (the slow userptr path). Shared handles cover committed textures and fences only, not heaps. Under Wine it is a PE build that sees only the `*_win32` external-memory extensions. The place for an import: `vkd3d_memory_allocation_init` next to the host_ptr branch (memory.c about line 1599), plus `vkd3d_is_imported_allocation`, `allow_suballocate`, and global-buffer handle types. One import per heap would cover all placed buffers.
- Wine master 11.22: anonymous sections are `memfd_create("wine-mapping", MFD_EXEC)` without MFD_ALLOW_SEALING, so udmabuf cannot use them as is.
- win32u Vulkan: Win32/KMT handle import becomes a d3dkmt object, and the fd is imported as OPAQUE_FD only (DMA_BUF not handled; a ten-line patch, or tag OPAQUE_FD: RADV imports either through `radv_bo_from_fd`).
- vkd3d-proton's debug labels: before each draw a label `[MS <FNV-1 64 of the DXIL>] [PS ...]` is inserted; pipeline names forwarded only for compute (state.c:2805); shader module names only under VKD3D_CONFIG=debug_utils (state.c:2726) (measured by reading, L228-231, L221-222).
- vkd3d-proton 3.1 crashes in vkCreateGraphicsPipelines at the first world mesh pipeline; use 3.2 or newer (project CLAUDE.md; L39-42).
- vkd3d-proton master ec20719 (2026-11-24) pins dxil-spirv 7c04863, before the fix 694cc67 for the structurizer-recursion segfault (measured natively: both failing shaders segfault at e2bb772 even with a 1 GiB stack, convert at 694cc67; L415-419).
- Under vkd3d-proton: "HVV usage is allowed, using DEVICE_LOCAL | HOST_COHERENT for UPLOAD" (mapped video memory for uploads) (L945-946).
- Wine's d3dcompiler_47 cannot compile some HLSL (indirect argument clamp, rectangle expander); Microsoft's native DLL next to the exe works (L296-297, project CLAUDE.md).
- Mesa shader cache 1.1 GB in `~/.cache/mesa_shader_cache` (default max 1 GB, eviction not verified; L388).
- RADV page fault on texture read 1.5-4 min into the world on RDNA3.5 and RDNA4 (upstream #714, sourced); NVIDIA crashes (#829, #144).

## 6. Pipeline and shader-compile costs seen through vkd3d-proton/RADV (measured)
- Warm-up of all shaders: 25,985 found, 25,685 translated, 285 do not translate, 476 s on 8 threads (fork 9376fd6, 2026-11-25, L379-381); on the later tree 25,790 / 195 do not / 266 s (L784-785).
- Compiling pipelines in play: run 34's first minutes had about 1,100 pipelines "being made" with frames of 350-900 ms (L951-953); run 24's 5,000+ draw scenes dropped 300-480 draws a frame mostly for "ray-tracing builder stages, off" (intended).
- `victory warm --used` made 3,745 pipelines in 109 s, 0 bad (run 59 setup, L1509).
- vkd3d-proton's own cache is on, so the app's pipeline library holds only references: 310 KB after 7 world minutes (L428-431).

## 7. Disk
The title’s local files on a rotational disk stalled cutscene-to-gameplay transitions: 99 % utilisation, 196 reads/s, 21.9 MB/s; 14.5 minutes of play read 16.67 GiB with 10.6 million read calls through the DirectStorage replacement (run V, L710-716). The title's local files are 208.2 GiB in 79 files. They moved to NVMe on 2026-11-26.
