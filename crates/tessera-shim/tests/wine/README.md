# Wine ABI self-test

From the tessera root, build the DLL and the standalone C program.

```sh
sh tools/build-windows.sh
sh crates/tessera-shim/tests/wine/build.sh
```

Both scripts wait while `pgrep -f '(diag|release)/victory.exe run'` finds a game
process. The C build uses x86_64-w64-mingw32-gcc and writes its executable
beside the DLL. The executable uses the two actual device IIDs, calls the DLL
through raw byte offsets and derives the trace directory from its own path.

## Wine output

The game process check returned no matches before this run.

```sh
WINEPREFIX="${WINEPREFIX:-${TESSERA_WORK:?set TESSERA_WORK}/prefix}" WINEDEBUG=-all timeout 120 \
  "$TESSERA_WORK/target-remap/bin/wine" "$TESSERA_WORK/target-tessera-shim/x86_64-pc-windows-msvc/debug/shim-selftest.exe"
```

Exit status 0. Combined stderr and stdout follow.

```text
target-remap wineserver started (VICTORY_WINE_VIEW_INDEX=0)
ID3D12Device11::slot_40 at offset 0x140 is not written
older layout: frame recorded and released, trace older.tfr
newer layout: frame recorded and released, trace newer.tfr
shim-selftest: OK
```

## Linux trace output

All four commands exited 0. The game process check ran before each Cargo command.

```sh
export CARGO_TARGET_DIR=/tmp/tessera-shim-linux
trace="${TESSERA_WORK:?set TESSERA_WORK}/tessera-traces/shim-selftest"
for layout in older newer; do
  for command in check stats; do
    while pgrep -f '(diag|release)/victory.exe run'; do sleep 10; done
    cargo run --quiet --locked -p tessera-trace -- "$command" "$trace/$layout.tfr"
  done
done
```

### Older layout

```text
<work>/tessera-traces/shim-selftest/older.tfr: ok, 11 chunks, 1528 bytes, 1 frames, 1 draws, 0 shaders
file                 <work>/tessera-traces/shim-selftest/older.tfr (1528 bytes)
header               version 1, flags 0x1, page size 65536, descriptor encoding 1, finished true
chunks               11 in all
  info                      1 chunks             64 bytes
  records                   9 chunks            560 bytes
  shaders                   0 chunks              0 bytes
  pages                     0 chunks              0 bytes
  index                     1 chunks            368 bytes
lists                1 recordings, 9 list records
timeline             14 records
submissions          1 executes, 1 signals, 1 waits, 1 presents
draws                1 direct, 1 dispatches, 0 indirect
objects created      4, released 4
  Queue                     1
  List                      1
  Allocator                 1
  Fence                     1
shaders              0 containers, 0 bytes
snapshot             0 page entries, 0.0 MiB (0 bytes)
deltas               0 page entries in 0 later epochs, 0.0 MiB (0 bytes)
mapping changes      0 (map, scatter, unmap, alias)
views defined        0
calls by opcode
  ReleaseObject                                 4
  CaptureEnd                                    1
  CaptureStart                                  1
  Close                                         1
  CreateAllocator                               1
  CreateFence                                   1
  CreateList                                    1
  CreateQueue                                   1
  DispatchX                                     1
  DrawIndexedInstanced                          1
  Execute                                       1
  IASetIndexBuffer                              1
  IASetPrimitiveTopology                        1
  IASetVertexBuffers                            1
  Present                                       1
  RSSetViewports                                1
  Reset                                         1
  SetGraphicsRoot32BitConstants                 1
  Signal                                        1
  Wait                                          1
frames (0 is the state before CaptureStart)
  frame executes recordings list records    draws  dispatches  indirect  timeline
      0        0          0            0        0           0         0         1
      1        1          1            9        1           1         0        13
```

### Newer layout

```text
<work>/tessera-traces/shim-selftest/newer.tfr: ok, 11 chunks, 1528 bytes, 1 frames, 1 draws, 0 shaders
file                 <work>/tessera-traces/shim-selftest/newer.tfr (1528 bytes)
header               version 1, flags 0x1, page size 65536, descriptor encoding 1, finished true
chunks               11 in all
  info                      1 chunks             64 bytes
  records                   9 chunks            560 bytes
  shaders                   0 chunks              0 bytes
  pages                     0 chunks              0 bytes
  index                     1 chunks            368 bytes
lists                1 recordings, 9 list records
timeline             14 records
submissions          1 executes, 1 signals, 1 waits, 1 presents
draws                1 direct, 1 dispatches, 0 indirect
objects created      4, released 4
  Queue                     1
  List                      1
  Allocator                 1
  Fence                     1
shaders              0 containers, 0 bytes
snapshot             0 page entries, 0.0 MiB (0 bytes)
deltas               0 page entries in 0 later epochs, 0.0 MiB (0 bytes)
mapping changes      0 (map, scatter, unmap, alias)
views defined        0
calls by opcode
  ReleaseObject                                 4
  CaptureEnd                                    1
  CaptureStart                                  1
  Close                                         1
  CreateAllocator                               1
  CreateFence                                   1
  CreateList                                    1
  CreateQueue                                   1
  DispatchX                                     1
  DrawIndexedInstanced                          1
  Execute                                       1
  IASetIndexBuffer                              1
  IASetPrimitiveTopology                        1
  IASetVertexBuffers                            1
  Present                                       1
  RSSetViewports                                1
  Reset                                         1
  SetGraphicsRoot32BitConstants                 1
  Signal                                        1
  Wait                                          1
frames (0 is the state before CaptureStart)
  frame executes recordings list records    draws  dispatches  indirect  timeline
      0        0          0            0        0           0         0         1
      1        1          1            9        1           1         0        13
```
