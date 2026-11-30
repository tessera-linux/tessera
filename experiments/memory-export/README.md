# memory-export: the GPU driver's memory at addresses of our choice

The question behind the whole design: can memory the GPU driver allocates be mapped into the process in
64 KiB pieces wherever we like, some pieces twice, and stay the same bytes the GPU reads and writes?
That is how the console's memory behaves (one pool, CPU and GPU both see it, the title maps "physical
pages" at will).

Results below are one run each on 2026-11-28: RX 6800, RADV (Mesa 26.2.5), kernel 7.2.15, Wine 11.20.

## Native: `dmabuf_export_test.c`

```
gcc -O2 -o dmabuf_export_test dmabuf_export_test.c -lvulkan
./dmabuf_export_test 1024
```

Two kinds of driver memory, 1 GiB each, exported with `vkGetMemoryFdKHR` and mapped with `mmap`:

| | D: video memory the CPU can map (type 3) | E: the driver's system memory, cached (type 5) |
|---|---|---|
| 16,384 shuffled pieces of 64 KiB + one piece twice | 0 failed, 2.53 us a mapping | 0 failed, 2.54 us a mapping |
| first touch of a piece | 5.05 us | 4.30 us |
| CPU writes seen by the GPU in buffer order | 0 of 16,384 wrong | 0 of 16,384 wrong |
| GPU writes seen by the CPU through both mappings | yes | yes |
| CPU sequential write | 4.09 GB/s | 6.75 GB/s |
| CPU sequential read | 0.009 GB/s | 4.33 GB/s |
| CPU scattered 64-byte write | 6 ns | 8 ns |
| GPU copy out of it / into it | 55.8 / 216.1 GB/s | 14.2 / 14.3 GB/s |
| a submission copying 64 KiB out of it | 43.0 us (kernel 10.8) | 42.4 us (kernel 9.9) |

The same test with the handle type `OPAQUE_FD` (what Wine uses inside) maps and behaves the same
(256 MiB run).

What it shows: both kinds work as shared memory with no copies and a flat cost per submission.
D is unusable for CPU reads (9 MB/s), so it may only hold data the title never reads back.

## Inside Wine: `wine_export_test.c` + `export_helper.c`

```
gcc -O2 -shared -fPIC -o victory_export_helper.so export_helper.c -ldl
x86_64-w64-mingw32-gcc -O2 -Ivkinc -o wine_export_test.exe wine_export_test.c
    (vkinc: a copy of /usr/include/vulkan and /usr/include/vk_video)
WINEPREFIX=<prefix> wine wine_export_test.exe 256
```

A Windows program asks Vulkan (through Wine) for exportable memory, gets the Linux file descriptor behind
it, and a Linux helper library loaded into the same process maps it over space set aside with
`VirtualAlloc`. 256 MiB a kind:

| Step | D | E |
|---|---|---|
| Windows handle from `vkGetMemoryWin32HandleKHR` | ok | ok |
| `wine_server_handle_to_fd` on that handle | refused (0xc0000024) | refused (0xc0000024) |
| server request `d3dkmt_object_open` (no reply buffer), then `wine_server_handle_to_fd` on the inner handle | fd, a dma-buf | fd, a dma-buf |
| 4,097 pieces of 64 KiB mapped at fixed addresses | 0 failed, 2.61 us each | 0 failed, 2.49 us each |
| CPU writes seen by the GPU | 0 of 4,096 wrong | 0 of 4,096 wrong |
| GPU writes seen through both mappings | yes | yes |
| `ReadFile` straight into a piece, then the GPU reads it | ok, yes | ok, yes |
| `VirtualProtect` to read-only, a write faults, after the handler the GPU sees the write | yes | yes |

No Wine patch and no vkd3d-proton patch was needed. The server request number (303) and its layout are
Wine 11.20's.

In tessera the renderer owns its Vulkan device on the Linux side, so it gets the descriptor (or a
placed mapping) directly and does not need the Wine handle path. The Wine test still matters: it shows
the mapped pieces behave under Windows calls.

## Not tested here

- Many GiB at once; decommit or `MEM_RESET` by Wine over the pieces.
- Scattered GPU reads of kind E (copies are sequential).
- A buffer that draws use sitting on such memory.
