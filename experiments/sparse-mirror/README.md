# sparse-mirror: can a sparse Vulkan buffer present the title's address range?

Question (docs/architecture.md section 5.3, way 1): a sparse buffer whose 64 KiB pages are bound
(`vkQueueBindSparse`) to the pool allocation at the pool offset of each title page, while the CPU maps
the same pool offsets with `mmap` of the exported dma-buf.

Run on 2026-11-28: RX 6800 (RADV NAVI21), Mesa 26.2.5, kernel 7.2.15. Pool = 1 GiB (16,384 pages)
exported as a dma-buf, pages permuted with a fixed shuffle, plus one alias page. Each number was measured
three times where it is a timing; a bind or a correctness check is one sample.

## Commands

```
export OUT="$(mktemp -d)"
./build.sh          # glslc probe.comp, gcc -O2 ... -lvulkan
"$OUT/sparse_mirror" both  # arguments: D, E or both (default both)
```

Source: `sparse_mirror.c`, `probe.comp` (one word read per page, for the storage-buffer test).
The full output of the run quoted below is under "Raw output".

Validation layer: not installed (`vulkaninfo | grep -c VK_LAYER_KHRONOS_validation` prints 0;
`/usr/share/vulkan/explicit_layer.d` does not exist; running with `VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation`
printed no message and loaded nothing). So **whether the calls are valid per the spec is not checked**;
only that RADV accepts them and the data is right.

## Results (measured)

a) Creation and requirements
- `sparseBinding`, `sparseResidencyBuffer`, `sparseResidencyAliased`: true. `sparseAddressSpaceSize` = 0x800000000000 (128 TiB).
  `residencyNonResidentStrict` = 1. `maxBufferSize` and `maxMemoryAllocationSize` both 0xfffffffc (limits as reported).
- Sparse buffer (SPARSE_BINDING, and with RESIDENCY): created at 1, 16, 64, 256, 1024, 4096, 16384 GiB;
  `vkCreateBuffer` = -2 (VK_ERROR_OUT_OF_DEVICE_MEMORY) at 65536 GiB, 131071 GiB and 131072 GiB. The largest that
  created in my steps is 16 TiB (between 16 and 64 TiB was not bisected). The driver does not enforce `maxBufferSize` for sparse buffers.
- Requirements: alignment 65536 (64 KiB binding granularity allowed), memoryTypeBits 0x7ad: contains type 3 (D: device-local+host-visible)
  and type 5 (E: host-visible+cached); also the same bits as a plain buffer (0x7ad).
- Binding exported (dma-buf) memory to the sparse buffer is accepted: `vkQueueBindSparse` returned VK_SUCCESS for D and E, for
  SPARSE_BINDING and for BINDING|RESIDENCY|ALIASED.

b) Correctness (D and E identical)
- 16,385 binds in one call (sparse page i -> pool page perm[i]; sparse page 16384 -> perm[0], an alias).
- CPU wrote tags through the mmap pieces in title order; GPU copy from the sparse range: 0 of 16,384 pages wrong (first and last word of each page).
- Alias page reads tag 0: ok. `vkCmdFillBuffer` on the sparse range: CPU sees it through the mapping; a fill of the alias page is seen
  through both mappings of that pool page.

c) Costs (three values each, us unless noted; D and E gave the same within noise)
- vkQueueBindSparse, wall time to the fence, first bind of fresh range: 1 bind 25/11/15 (D), 18/10/10 (E); 16 binds 87/78/83, 85/88/101;
  256 binds 1343/5798/5752 (first run fast, later runs 22 us per page); 4096 binds 90958/91806/91187 (22 us per page).
- Rebind (change a page's backing): 1 bind 7/7/7; 16 binds 76/75/77; 256 binds 1423/5530/5537; 4096 binds 88131/88572/89019.
- One unbind: 33/8/20 (D), 28/16/20 (E).
- Submission copying 64 KiB, 16,385 binds alive, 2000 submits: sparse 51.6/43.8/43.7 (D), 49.3/43.3/43.0 (E);
  non-sparse buffer on the same allocation in the same window 44.1/44.1/44.4 (D), 42.4/42.3/41.9 (E). The 43 us figure holds; the first sparse run was about 7 us higher in both classes.
- 256 MiB sparse -> device-local, GB/s: D sparse 70.4/70.3/70.2 vs non-sparse 246.8/216.3/216.2 (sparse is 3x slower on D);
  E sparse 14.3/14.2/14.3 vs non-sparse 14.2/14.3/14.3 (no difference).
- 4096 scattered 64 KiB pages as 4096 copy regions: D sparse 53-64 GB/s vs non-sparse 91 GB/s; E 14.2 both.

d) Usage flags and shaders
- Sparse buffer created with TRANSFER_SRC|DST, VERTEX, INDEX, STORAGE, UNIFORM usage: yes.
- A compute dispatch reading the 1 GiB sparse buffer as a storage buffer (one word per page, 16,384 threads): 0 of 16,384 wrong (D and E).
- Draws with it as vertex/index buffer were NOT tested; only transfer and storage-buffer compute.

e) Unbound ranges (buffer BINDING|RESIDENCY)
- Unbound half read by a transfer copy: all 524,288 words are 0 (none left untouched). Compute read of an unbound page: 0. Same for D and E.
  No fault, no device loss.

Fallback measured as well (it applies when a range is not sparse; copies of N scattered pages, three values):
- GPU copy with one region per page (submit+wait): E: 1 page 646/52/50 us, 4 pages 64/62/65, 16 pages 174/120/121, 64 pages 407/398/397.
  D: 112/104/105, 114/104/106, 147/132/119, 1381/1406/1362.
- CPU memcpy from the mapped pool into a contiguous scratch: E: 1 page 5/5/4 us, 4 pages 16/14/19, 16 pages 249/64/65, 64 pages 883/326/290.
  D: 1 page 2887/2586/2629 us, 4 pages 10412/10416/10404, 16 pages 42015/42210/41641, 64 pages 166884/167525/167627
  (about 25 MB/s from D in this test, not the 9 MB/s of memory-export; the memcpy source pattern differs, not investigated).

## What this means

- Way 1 of section 5.3 holds on this driver for classes D and E: a sparse buffer can mirror the title's address range, exported memory
  binds to it, the GPU sees pages in title order, aliases work, and the CPU mapping stays coherent with it. Sparse buffers up to 16 TiB create,
  so a 10 GiB (or whole-address-space) mirror is not a size problem.
- Per-submission cost is not worse than non-sparse (43 us); E bandwidth is unchanged. D copy bandwidth out of a sparse buffer is 3x lower (70 vs 216 GB/s), not measured further.
- The cost is the bind: about 7 us for a single rebind, about 5 us a page in batches of 16 and 22 us a page in batches of 256 or more
  (91 ms for 4096). A title burst of thousands of maps would cost tens of ms on the bind queue; batch and do it off the frame path. Whether
  a bind must complete before the GPU use in the same submission (use a semaphore) was not tested.
- The title's per-frame rate (about 54 maps) costs about 54 x 7 us if single binds, which is small.
- Limits: no validation-layer check; only compute-storage and transfer use tested (no draw); the alias test used `SPARSE_ALIASED` only in the
  second variant, but also worked without the flag (first variant) in this driver (the spec may require the flag for aliasing: unverified).
- Not measured: bind cost with memory in other heaps, concurrent bind and submission, and sizes beyond the 1 GiB pool.

## Raw output

```
device: AMD Radeon RX 6800 (RADV NAVI21)
sparseAddressSpaceSize = 0x800000000000, maxBufferSize = 0xfffffffc, maxMemoryAllocationSize = 0xfffffffc
sparseBinding 1, sparseResidencyBuffer 1, sparseResidencyAliased 1
residencyNonResidentStrict = 1, residencyStandard2DBlockShape = 1
  memory type 0: flags 0x1, heap 1 (16368 MiB)
  memory type 1: flags 0x1, heap 1 (16368 MiB)
  memory type 2: flags 0x6, heap 0 (16003 MiB)
  memory type 3: flags 0x7, heap 1 (16368 MiB)
  memory type 4: flags 0x7, heap 1 (16368 MiB)
  memory type 5: flags 0xe, heap 0 (16003 MiB)
  memory type 6: flags 0xe, heap 0 (16003 MiB)
  memory type 7: flags 0xc1, heap 1 (16368 MiB)
  memory type 8: flags 0xc6, heap 0 (16003 MiB)
  memory type 9: flags 0xc7, heap 1 (16368 MiB)
  memory type 10: flags 0xce, heap 0 (16003 MiB)
queue family 0 (graphics+compute+sparse)

== a) sparse buffer creation
    SPARSE_BINDING                     size 1 GiB: ok, req.size 1073741824, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING|RESIDENCY           size 1 GiB: ok, req.size 1073741824, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING                     size 16 GiB: ok, req.size 17179869184, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING|RESIDENCY           size 16 GiB: ok, req.size 17179869184, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING                     size 64 GiB: ok, req.size 68719476736, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING|RESIDENCY           size 64 GiB: ok, req.size 68719476736, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING                     size 256 GiB: ok, req.size 274877906944, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING|RESIDENCY           size 256 GiB: ok, req.size 274877906944, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING                     size 1024 GiB: ok, req.size 1099511627776, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING|RESIDENCY           size 1024 GiB: ok, req.size 1099511627776, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING                     size 4096 GiB: ok, req.size 4398046511104, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING|RESIDENCY           size 4096 GiB: ok, req.size 4398046511104, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING                     size 16384 GiB: ok, req.size 17592186044416, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING|RESIDENCY           size 16384 GiB: ok, req.size 17592186044416, alignment 65536, memoryTypeBits 0x7ad
    SPARSE_BINDING                     size 65536 GiB: vkCreateBuffer = -2
    SPARSE_BINDING|RESIDENCY           size 65536 GiB: vkCreateBuffer = -2
    SPARSE_BINDING                     size 131071 GiB: vkCreateBuffer = -2
    SPARSE_BINDING|RESIDENCY           size 131071 GiB: vkCreateBuffer = -2
    SPARSE_BINDING                     size 131072 GiB: vkCreateBuffer = -2
    SPARSE_BINDING|RESIDENCY           size 131072 GiB: vkCreateBuffer = -2
    BINDING|RESIDENCY|ALIASED          size 1 GiB: ok, req.size 1073741824, alignment 65536, memoryTypeBits 0x7ad

######## class D (device-local + host-visible)
sparse reqs: alignment 65536, memoryTypeBits 0x7ad; plain buffer reqs: alignment 16, bits 0x7ad
class D (device-local + host-visible): type in sparse bits: yes (3), in plain bits: yes (3); using type 3
64 KiB binding granularity: alignment 65536 <= 65536
pool: 1024 MiB exported dma-buf, fd 3

-- b) with sparse buffer flags SPARSE_BINDING
   vkQueueBindSparse of 16385 binds (exported memory type 3): result 0, 353.754 ms
   CPU writes tags through mapped pages; GPU copies SPARSE range 0..1GiB: 0 of 16384 pages wrong (title order)
   alias: sparse page 16384 reads tag 0 (expect 0): ok
   GPU fill of sparse page 7: CPU sees 0xa5a5a5a5/0xa5a5a5a5 via mapping; GPU fill of alias page: CPU sees 0x5a5a5a5a via page 0, 0x5a5a5a5a via alias mapping
   d) compute shader reads the sparse buffer as a storage buffer (1 GiB range, 1 word per page): 0 of 16384 wrong
   d) buffer created with TRANSFER_SRC|DST, VERTEX, INDEX, STORAGE, UNIFORM usage: yes (creation above succeeded). Draws not tested.

-- b) with sparse buffer flags BINDING|RESIDENCY|ALIASED
   vkQueueBindSparse of 16385 binds (exported memory type 3): result 0, 722.697 ms
   CPU writes tags through mapped pages; GPU copies SPARSE range 0..1GiB: 0 of 16384 pages wrong (title order)
   alias: sparse page 16384 reads tag 0 (expect 0): ok
   GPU fill of sparse page 7: CPU sees 0xa5a5a5a5/0xa5a5a5a5 via mapping; GPU fill of alias page: CPU sees 0x5a5a5a5a via page 0, 0x5a5a5a5a via alias mapping

-- c) costs (sparse buffer flags SPARSE_BINDING)
       1 binds in one call: first bind 25 / 11 / 15 us (per page 24.90 / 10.99 / 14.54 us); rebind 7 / 7 / 7 us (per page 7.46 / 7.16 / 6.63)
      16 binds in one call: first bind 87 / 78 / 83 us (per page 5.46 / 4.90 / 5.18 us); rebind 76 / 75 / 77 us (per page 4.73 / 4.70 / 4.80)
     256 binds in one call: first bind 1343 / 5798 / 5752 us (per page 5.25 / 22.65 / 22.47 us); rebind 1423 / 5530 / 5537 us (per page 5.56 / 21.60 / 21.63)
    4096 binds in one call: first bind 90958 / 91806 / 91187 us (per page 22.21 / 22.41 / 22.26 us); rebind 88131 / 88572 / 89019 us (per page 21.52 / 21.62 / 21.73)
   1 unbind (memory = NULL): 33 / 8 / 20 us
   a submission copying 64 KiB out of the buffer (2000 submits, 16385 binds alive), us each, three runs:
     sparse buffer                      51.6 / 43.8 / 43.7
     non-sparse buffer, same allocation 44.1 / 44.1 / 44.4
   copy 256 MiB -> device-local, GB/s, three runs:
     sparse buffer                      70.4 / 70.3 / 70.2
     non-sparse buffer, same allocation 246.8 / 216.3 / 216.2
   4096 scattered 64 KiB pages as 4096 copy regions (256 MiB): sparse     53.1 / 62.7 / 64.1 GB/s
   4096 scattered 64 KiB pages as 4096 copy regions (256 MiB): non-sparse 90.8 / 91.3 / 91.2 GB/s

-- e) unbound ranges (buffer BINDING|RESIDENCY, 64 pages; pages 0..31 bound at pool pages, 32..63 never bound)
   transfer copy of all 64 pages: page 0 first word 0x11111111, page 31 0x11111111, page 32 (unbound) first/last word 0/0, page 63 0
   unbound half read by transfer: 524288 words zero, 0 words left untouched (0xee), 0 other
   compute read: page 0 -> 0x11111111, page 31 -> 0x11111111, page 32 (unbound) -> 0, page 63 -> 0

-- fallback) scattered range of N pages (title order = area order) into a contiguous scratch
    1 pages (  64 KiB): CPU memcpy from the mapped pool 2887 / 2586 / 2629 us; GPU copy with 1 regions (submit+wait) 112 / 104 / 105 us
    4 pages ( 256 KiB): CPU memcpy from the mapped pool 10412 / 10416 / 10404 us; GPU copy with 4 regions (submit+wait) 114 / 104 / 106 us
   16 pages (1024 KiB): CPU memcpy from the mapped pool 42015 / 42210 / 41641 us; GPU copy with 16 regions (submit+wait) 147 / 132 / 119 us
   64 pages (4096 KiB): CPU memcpy from the mapped pool 166884 / 167525 / 167627 us; GPU copy with 64 regions (submit+wait) 1381 / 1406 / 1362 us

######## class E (host-visible + cached, not device-local)
sparse reqs: alignment 65536, memoryTypeBits 0x7ad; plain buffer reqs: alignment 16, bits 0x7ad
class E (host-visible + cached, not device-local): type in sparse bits: yes (5), in plain bits: yes (5); using type 5
64 KiB binding granularity: alignment 65536 <= 65536
pool: 1024 MiB exported dma-buf, fd 3

-- b) with sparse buffer flags SPARSE_BINDING
   vkQueueBindSparse of 16385 binds (exported memory type 5): result 0, 354.714 ms
   CPU writes tags through mapped pages; GPU copies SPARSE range 0..1GiB: 0 of 16384 pages wrong (title order)
   alias: sparse page 16384 reads tag 0 (expect 0): ok
   GPU fill of sparse page 7: CPU sees 0xa5a5a5a5/0xa5a5a5a5 via mapping; GPU fill of alias page: CPU sees 0x5a5a5a5a via page 0, 0x5a5a5a5a via alias mapping
   d) compute shader reads the sparse buffer as a storage buffer (1 GiB range, 1 word per page): 0 of 16384 wrong
   d) buffer created with TRANSFER_SRC|DST, VERTEX, INDEX, STORAGE, UNIFORM usage: yes (creation above succeeded). Draws not tested.

-- b) with sparse buffer flags BINDING|RESIDENCY|ALIASED
   vkQueueBindSparse of 16385 binds (exported memory type 5): result 0, 718.300 ms
   CPU writes tags through mapped pages; GPU copies SPARSE range 0..1GiB: 0 of 16384 pages wrong (title order)
   alias: sparse page 16384 reads tag 0 (expect 0): ok
   GPU fill of sparse page 7: CPU sees 0xa5a5a5a5/0xa5a5a5a5 via mapping; GPU fill of alias page: CPU sees 0x5a5a5a5a via page 0, 0x5a5a5a5a via alias mapping

-- c) costs (sparse buffer flags SPARSE_BINDING)
       1 binds in one call: first bind 18 / 10 / 10 us (per page 17.79 / 10.17 / 10.01 us); rebind 8 / 7 / 7 us (per page 7.58 / 6.63 / 6.71)
      16 binds in one call: first bind 85 / 88 / 101 us (per page 5.30 / 5.50 / 6.32 us); rebind 71 / 89 / 70 us (per page 4.45 / 5.54 / 4.40)
     256 binds in one call: first bind 1211 / 5692 / 5703 us (per page 4.73 / 22.23 / 22.28 us); rebind 1919 / 5509 / 5517 us (per page 7.49 / 21.52 / 21.55)
    4096 binds in one call: first bind 90995 / 91053 / 90924 us (per page 22.22 / 22.23 / 22.20 us); rebind 88402 / 88427 / 88071 us (per page 21.58 / 21.59 / 21.50)
   1 unbind (memory = NULL): 28 / 16 / 20 us
   a submission copying 64 KiB out of the buffer (2000 submits, 16385 binds alive), us each, three runs:
     sparse buffer                      49.3 / 43.3 / 43.0
     non-sparse buffer, same allocation 42.4 / 42.3 / 41.9
   copy 256 MiB -> device-local, GB/s, three runs:
     sparse buffer                      14.3 / 14.2 / 14.3
     non-sparse buffer, same allocation 14.2 / 14.3 / 14.3
   4096 scattered 64 KiB pages as 4096 copy regions (256 MiB): sparse     14.2 / 14.2 / 14.2 GB/s
   4096 scattered 64 KiB pages as 4096 copy regions (256 MiB): non-sparse 14.2 / 14.2 / 14.2 GB/s

-- e) unbound ranges (buffer BINDING|RESIDENCY, 64 pages; pages 0..31 bound at pool pages, 32..63 never bound)
   transfer copy of all 64 pages: page 0 first word 0x11111111, page 31 0x11111111, page 32 (unbound) first/last word 0/0, page 63 0
   unbound half read by transfer: 524288 words zero, 0 words left untouched (0xee), 0 other
   compute read: page 0 -> 0x11111111, page 31 -> 0x11111111, page 32 (unbound) -> 0, page 63 -> 0

-- fallback) scattered range of N pages (title order = area order) into a contiguous scratch
    1 pages (  64 KiB): CPU memcpy from the mapped pool 5 / 5 / 4 us; GPU copy with 1 regions (submit+wait) 646 / 52 / 50 us
    4 pages ( 256 KiB): CPU memcpy from the mapped pool 16 / 14 / 19 us; GPU copy with 4 regions (submit+wait) 64 / 62 / 65 us
   16 pages (1024 KiB): CPU memcpy from the mapped pool 249 / 64 / 65 us; GPU copy with 16 regions (submit+wait) 174 / 120 / 121 us
   64 pages (4096 KiB): CPU memcpy from the mapped pool 883 / 326 / 290 us; GPU copy with 64 regions (submit+wait) 407 / 398 / 397 us
```
