# vk-placed-map: two ways to put driver memory at chosen addresses (question 3 of research/04)

One Rust crate (ash 0.38.0). `src/lib.rs::run(base, span)` runs the tests on address space the caller owns.
`src/main.rs` = native run (anonymous mmap area). `pe/run.c` + the cdylib's `__wine_unix_call_funcs` = the same code
as a Wine unix library, with the area from VirtualAlloc(MEM_RESERVE|MEM_COMMIT) (1280 MiB).

(a) = export dma-buf fd, mmap MAP_SHARED|MAP_FIXED per 64 KiB piece (shuffled) + a second mapping of piece 0.
(b) = vkMapMemory2KHR with VK_MEMORY_MAP_PLACED_BIT_EXT. Cases b2, b3, b5, b6 are INVALID USE per the extension
(see the report); they are run only to see what RADV does, with no validation layer.

## Build

    ./build.sh            # OUT=<dir>, CARGO_TARGET_DIR honoured; produces native, vk_placed_map.so, run.exe

## Run (one sample each)

    $OUT/native
    cd $OUT && WINEPREFIX="${WINEPREFIX:-${TESSERA_WORK:?set TESSERA_WORK}/prefix}" WINEDEBUG=-all timeout 120 \
      "$TESSERA_WORK/target-remap/bin/wine" ./run.exe

## Output, native (exact)

```
area 0x7f7c12600000 + 1280 MiB
device: AMD Radeon RX 6800 (RADV NAVI21) (api 1.4.354)
features: memoryMapPlaced=1 memoryMapRangePlaced=0 memoryUnmapReserve=1
properties: minPlacedMemoryMapAlignment=0x1000
memory types: D (device-local+host-visible) = 3, E (host-visible+cached, system) = 5
(a) D (device-local+host-visible): 64 MiB = 1024 pieces (+1 alias): allocate 19.56µs, 0 mmaps failed, 2.63 us per mmap, driver-pointer cross-check wrong=0, second mapping of piece 0 sees the write: true, VMAs now 1247
(a) E (system, cached): 64 MiB = 1024 pieces (+1 alias): allocate 3.021777ms, 0 mmaps failed, 3.23 us per mmap, driver-pointer cross-check wrong=0, second mapping of piece 0 sees the write: true, VMAs now 1247
(b) D (device-local+host-visible):
  b1 whole allocation (64 MiB) placed at 0x7f7c12600000: ok in 7.35µs, returned 0x7f7c12600000 (same: true), writable: true
  b2 (invalid use: the memory is already mapped) second placed map at base+64 MiB: Ok(67108864); word at base 0x1234, word at the second address 0x1234
     after writing 0x9999 through the second address, the first address reads 0x9999
  b3 plain map of the same allocation while mapped: returned base+Ok(67108864)
  b4 unmap with RESERVE_EXT: SUCCESS; afterwards: something is mapped there (EEXIST)
  b5 (invalid use: memoryMapRangePlaced=false) sub-range (offset 64 KiB, size 64 KiB) placed at base+448 KiB: returned pointer = base+Ok(524288); word at returned pointer 0xbeef (0xBEEF = true offset 64 KiB), word at the placed address 0x9999
  b6 (invalid use) sub-range (offset 0, size 64 KiB, smaller than the allocation) placed at base: returned base+Ok(0)
  b7 placed again at the same address after unmap: Ok(140170860953600); first word still 0x9999
  b8 after unmap WITHOUT reserve: address range is FREE (nothing mapped)
(b) E (system, cached):
  b1 whole allocation (64 MiB) placed at 0x7f7c12600000: ok in 11.721µs, returned 0x7f7c12600000 (same: true), writable: true
  b2 (invalid use: the memory is already mapped) second placed map at base+64 MiB: Ok(67108864); word at base 0x1234, word at the second address 0x1234
     after writing 0x9999 through the second address, the first address reads 0x9999
  b3 plain map of the same allocation while mapped: returned base+Ok(67108864)
  b4 unmap with RESERVE_EXT: SUCCESS; afterwards: something is mapped there (EEXIST)
  b5 (invalid use: memoryMapRangePlaced=false) sub-range (offset 64 KiB, size 64 KiB) placed at base+448 KiB: returned pointer = base+Ok(524288); word at returned pointer 0xbeef (0xBEEF = true offset 64 KiB), word at the placed address 0x9999
  b6 (invalid use) sub-range (offset 0, size 64 KiB, smaller than the allocation) placed at base: returned base+Ok(0)
  b7 placed again at the same address after unmap: Ok(140170860953600); first word still 0x9999
  b8 after unmap WITHOUT reserve: address range is FREE (nothing mapped)
(b) E: 4096 separate 64 KiB allocations placed at shuffled slots: allocated 4096 (fail None) 16.78 us each; mapped 4096 (fail None) 4.17 us each; data wrong=0; VMAs while mapped 4317; unmap(reserve) 3.49 us each; free 9.44 us each
(b) D: 4096 separate 64 KiB allocations placed at shuffled slots: allocated 4096 (fail None) 13.78 us each; mapped 4096 (fail None) 3.79 us each; data wrong=0; VMAs while mapped 4317; unmap(reserve) 3.59 us each; free 14.51 us each
(b) E: 16384 separate 64 KiB allocations placed at shuffled slots: allocated 16384 (fail None) 28.97 us each; mapped 16384 (fail None) 4.11 us each; data wrong=0; VMAs while mapped 16605; unmap(reserve) 4.07 us each; free 21.57 us each
done
```

## Output, inside Wine (exact)

```
target-remap wineserver started (VICTORY_WINE_VIEW_INDEX=0)
load unix library: status 0
area 0x8e0000 + 1280 MiB
device: AMD Radeon RX 6800 (RADV NAVI21) (api 1.4.354)
features: memoryMapPlaced=1 memoryMapRangePlaced=0 memoryUnmapReserve=1
properties: minPlacedMemoryMapAlignment=0x1000
memory types: D (device-local+host-visible) = 3, E (host-visible+cached, system) = 5
(a) D (device-local+host-visible): 64 MiB = 1024 pieces (+1 alias): allocate 19.77µs, 0 mmaps failed, 2.66 us per mmap, driver-pointer cross-check wrong=0, second mapping of piece 0 sees the write: true, VMAs now 1346
(a) E (system, cached): 64 MiB = 1024 pieces (+1 alias): allocate 2.836082ms, 0 mmaps failed, 2.39 us per mmap, driver-pointer cross-check wrong=0, second mapping of piece 0 sees the write: true, VMAs now 1346
(b) D (device-local+host-visible):
  b1 whole allocation (64 MiB) placed at 0x8e0000: ok in 6.32µs, returned 0x8e0000 (same: true), writable: true
  b2 (invalid use: the memory is already mapped) second placed map at base+64 MiB: Ok(67108864); word at base 0x1234, word at the second address 0x1234
     after writing 0x9999 through the second address, the first address reads 0x9999
  b3 plain map of the same allocation while mapped: returned base+Ok(67108864)
  b4 unmap with RESERVE_EXT: SUCCESS; afterwards: something is mapped there (EEXIST)
  b5 (invalid use: memoryMapRangePlaced=false) sub-range (offset 64 KiB, size 64 KiB) placed at base+448 KiB: returned pointer = base+Ok(524288); word at returned pointer 0xbeef (0xBEEF = true offset 64 KiB), word at the placed address 0x9999
  b6 (invalid use) sub-range (offset 0, size 64 KiB, smaller than the allocation) placed at base: returned base+Ok(0)
  b7 placed again at the same address after unmap: Ok(9306112); first word still 0x9999
  b8 after unmap WITHOUT reserve: address range is FREE (nothing mapped)
(b) E (system, cached):
  b1 whole allocation (64 MiB) placed at 0x8e0000: ok in 5.78µs, returned 0x8e0000 (same: true), writable: true
  b2 (invalid use: the memory is already mapped) second placed map at base+64 MiB: Ok(67108864); word at base 0x1234, word at the second address 0x1234
     after writing 0x9999 through the second address, the first address reads 0x9999
  b3 plain map of the same allocation while mapped: returned base+Ok(67108864)
  b4 unmap with RESERVE_EXT: SUCCESS; afterwards: something is mapped there (EEXIST)
  b5 (invalid use: memoryMapRangePlaced=false) sub-range (offset 64 KiB, size 64 KiB) placed at base+448 KiB: returned pointer = base+Ok(524288); word at returned pointer 0xbeef (0xBEEF = true offset 64 KiB), word at the placed address 0x9999
  b6 (invalid use) sub-range (offset 0, size 64 KiB, smaller than the allocation) placed at base: returned base+Ok(0)
  b7 placed again at the same address after unmap: Ok(9306112); first word still 0x9999
  b8 after unmap WITHOUT reserve: address range is FREE (nothing mapped)
(b) E: 4096 separate 64 KiB allocations placed at shuffled slots: allocated 4096 (fail None) 16.94 us each; mapped 4096 (fail None) 3.81 us each; data wrong=0; VMAs while mapped 4416; unmap(reserve) 3.50 us each; free 9.45 us each
(b) D: 4096 separate 64 KiB allocations placed at shuffled slots: allocated 4096 (fail None) 11.81 us each; mapped 4096 (fail None) 3.77 us each; data wrong=0; VMAs while mapped 4416; unmap(reserve) 3.45 us each; free 13.79 us each
(b) E: 16384 separate 64 KiB allocations placed at shuffled slots: allocated 16384 (fail None) 28.99 us each; mapped 16384 (fail None) 4.07 us each; data wrong=0; VMAs while mapped 16705; unmap(reserve) 3.63 us each; free 24.00 us each
done
entry returned 0
VirtualQuery(area) after the tests: state 0x1000 protect 0x4 type 0x20000
```
