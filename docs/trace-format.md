# Trace format

Status: specification and implementation, 2026-11-28 (milestone M2). The code is `crates/tessera-proto`
(layouts, writer, reader, checker), `crates/tessera-trace` (the tool). Decisions that follow from this
document are listed in section 1; changing one means a dated note under it.

## How claims are marked

- **(V: file:line)** was read in an earlier private VIctory tree under `crates/`. Nothing was run
  there. "Read" means the cited lines say it; it does not mean the behaviour was observed.
- **(doc: name)** is stated in one of this repository's documents, which mark their own sources.
- **(test)** is shown by a test in this repository that ran on 2026-11-28.
- **[guess]** has no measurement behind it.
- **[unknown]** is a number or fact the design needs and nobody has measured.

A trace holds game data. It never enters the tree and never leaves the machine (section 13).

## 1. Decisions

| Question | Decision |
|---|---|
| One file or a directory | **One file**, an append-only sequence of checksummed chunks (section 2, 3). |
| Appending while recording | Chunks are written whole, in order, through a `Sink` trait the recorder implements over a file handle. The writer allocates nothing and copies no payload. A file cut short is a valid prefix (section 3.3). |
| Versioning | A format version and a `min_reader` version in the header; an unknown chunk kind is skipped only if the chunk says it may be; an unknown opcode is an error (section 3.4). |
| Compression | **None at record time.** The chunk header has a codec field; zstd is reserved and this build neither writes nor reads it (section 3.5). |
| Size | Per frame: calls about 1 to 3 MB [guess], page changes up to about 41 MB (doc). The snapshot dominates and is **[unknown]**, between about 1 GB and more than 10 GB (section 4). |
| Snapshot scope | The format holds either every mapped page or a subset and says which in a header flag. The recorder takes **the pages VIctory itself would let the card see** unless a complete snapshot is affordable (section 5.4). |
| Memory identity | Pages are named by the title's own physical page number; memory that has no page behind it gets a recorder-made id with the top bit set. Aliases are two addresses showing one id (section 5.2). |
| Deltas | Per `MemSync` epoch, as 4 KiB pieces of 64 KiB pages, keyed by page id (section 5.5). |
| Addresses | **Stored verbatim.** The replayer translates through its own page table and mirrors the title's address range at identity in its sparse buffer, so pointers inside memory stay valid (section 5.7). |
| Descriptors | **Heap memory as plain memory plus a table of view definitions.** VIctory's records in heap memory are 12-byte tokens, not console descriptors, so the table is part of the trace (section 9). |
| Shaders | Containers stored once each, by BLAKE3, in Shaders chunks (section 10). |
| Calls | One typed layout per opcode, 93 opcodes, arguments inline, objects by id (section 7, 8). |

## 2. Container

**One file.** Reasons:

- The recorder runs in a Windows process under Wine and appends. One handle and one `WriteFile` per
  chunk is the least it can do. A directory of files (VIctory's own replay capture has several, doc:
  `docs/research/01-victory-replay.md` section 1) needs several handles and has no order across them.
- The order of events across lists, queues and memory changes is the content of the trace. In one
  stream it is the file order of the timeline chunks (section 6). In several files it would need a
  second mechanism.
- A recording that dies midway leaves a prefix a reader can still use. A directory with one file
  missing is harder to judge.

Cost: one large file. The filesystem under `TESSERA_DATA_DIR` must take files over 4 GiB **[unknown:
not checked on this machine]**.

### 2.1 File header

96 bytes at offset 0, all integers little endian, `tessera_proto::trace::TraceHeader`:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | magic `TESSTRC\0` |
| 8 | 4 | `version`: the writer's format version (1) |
| 12 | 4 | `header_bytes`: where the first chunk starts, at least 96 |
| 16 | 4 | `min_reader`: the oldest reader version that can read the file |
| 20 | 4 | `page_size`: 65536 |
| 24 | 4 | `flags`: bit 0 finished, bit 1 snapshot complete (section 5.4) |
| 28 | 4 | `descriptor_encoding`: 1 is VIctory's 12-byte view records (section 9) |
| 32 | 8 | `created_unix_s`, 0 when unknown |
| 40 | 8 | `draws` (0 until finished) |
| 48 | 8 | `frames` (0 until finished) |
| 56 | 8 | `chunks` (0 until finished) |
| 64 | 8 | `file_bytes` (0 until finished) |
| 72 | 8 | `index_offset` (0 until finished) |
| 80 | 4 | `frames_requested` |
| 84 | 8 | reserved, zero |
| 92 | 4 | CRC-32C of bytes 0 to 91 |

The counters cannot be known when recording starts. `TraceWriter::finish` rewrites the header through
`Sink::patch` once. A sink that cannot seek leaves them zero, and the reader takes the truth from the
chunks (test: `a_sink_that_cannot_patch_leaves_the_counters_zero`).

## 3. Chunks

### 3.1 Framing

A chunk starts on a multiple of 8 bytes: a 40-byte header, the payload, zero padding to the next
multiple of 8 (not counted in `stored_len`). Header, `tessera_proto::chunk::ChunkHeader`:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | magic `TCHK` |
| 4 | 2 | `kind` |
| 6 | 1 | `codec` |
| 7 | 1 | `flags` (bit 0: optional) |
| 8 | 4 | `seq`: 0 for the first chunk, one more each |
| 12 | 4 | `tag`: kind-specific |
| 16 | 8 | `stored_len` |
| 24 | 8 | `raw_len`: equal to `stored_len` unless a codec is used |
| 32 | 4 | CRC-32C of the stored payload |
| 36 | 4 | CRC-32C of bytes 0 to 35 |

CRC-32C (Castagnoli), slice-by-8, written for this crate with no dependency. Check value of
`123456789` is `0xE3069283` (test). Its speed on this machine is **[unknown]**; the checksum of a
10 GB snapshot is a cost the recorder pays, a guess of 1 to 3 GB/s per thread for slice-by-8 **[guess]**.
Page data may be checksummed on a writer thread while the title runs again.

### 3.2 Kinds

| Kind | Name | Tag | Payload |
|---|---|---|---|
| 1 | Info | 0 | `CaptureInfo`, 64 bytes. First chunk. |
| 2 | Records | 0 for the timeline, `n > 0` for list recording `n` | Whole records (section 6), 8-byte words. A chunk ends on a record boundary. Chunks of one tag appear in order. |
| 3 | Shaders | 0 | Entries of a 40-byte header (BLAKE3, stage, length) and the container padded to 8 bytes. Each hash once in the whole file. |
| 4 | Pages | the epoch | Entries of an 8-byte header (page id, 16-bit piece mask, flags) and 4096 bytes per set bit. |
| 5 | Index | 0 | Totals (128 bytes) and one 24-byte line per earlier chunk. Last chunk. |
| 6 | RendererWrites | the epoch staged last before them | Written with the optional flag, by the live tee only (section 16). Entries of a 16-byte header (title address, byte count) and the bytes padded to 8. Informational: a replay applies nothing from it. |

The Index chunk lets a reader seek. A reader that scans from the front does not need it. The scan
checks that it agrees with the file (test: the damaged-file tests).

Order in the file is free except these rules, which the recorder keeps and the checker verifies:

1. Info is first. Index, if any, is last.
2. The Pages chunks of epoch `e` come before the timeline chunk holding `MemSync{epoch: e}`, and that
   record names how many there are.
3. The Records chunks of recording `n` come before the timeline chunk holding the `Execute` that runs it.
4. Timeline chunks are in timeline order. Within one tag, chunks are in record order.

### 3.3 Appending while recording

The recorder hands the writer whole chunks. For a chunk it passes the payload as a list of slices;
the writer checksums them, then writes the 40-byte header, each slice and the padding with the
sink's `write_all`. It keeps no buffer. The recorder can therefore build page data and record words in
its own per-thread buffers, and hand them to a single writer thread, which is the only code that
touches the sink.

Where the time goes **[guess, not measured]**:

- List records already exist per list as word streams in VIctory's thin recording (V:
  `list/thin.rs:99,111`). The recorder converts them on VIctory's translating threads (V:
  `list/thin.rs:683`), not on the title's. The title's thread pays what it pays today.
- Queue, memory and creation records are one record each on title threads. They go into a per-thread
  buffer and are drained by the writer thread.
- A page delta must be copied when the title calls `ExecuteCommandLists`, because the title may write
  the pages again afterwards. At 20 to 41 MB a frame (section 4) and the 2.4 to 3.4 GB/s per thread
  that VIctory's own bulk copies reach (doc: `docs/knowledge/01-where-the-frame-goes.md`, rows "Pages
  taken" and "Bulk copy speed") that is 6 to 17 ms per frame on the submitting thread. This stall is
  inherent to taking the delta at the right instant, and acceptable for three frames.
- The snapshot needs the title stopped. VIctory's own recorder stops it for 5.4 s to take 9 GB (doc:
  `docs/research/01-victory-replay.md` section 1, from VIctory's `docs/replay.md`).

A recording that dies leaves a file with a valid prefix. `tessera-trace check` reports where it ends
and that the Index chunk is missing (test: `a_truncated_file_is_reported`). A reader cannot find the
next chunk after a damaged header, so the scan stops there.

### 3.4 Versioning

- `version` is what the writer wrote; `min_reader` is the oldest reader that understands the file.
  A reader refuses a file whose `min_reader` is above its own (test:
  `a_trace_from_a_newer_writer_is_refused_or_read_by_its_own_rules`). A newer writer that keeps the old
  layouts valid leaves `min_reader` low and is read.
- A chunk of an unknown kind is skipped when its `optional` flag is set, and refused otherwise (test:
  `unknown_optional_chunks_are_skipped_and_required_ones_refused`).
- The header may grow: `header_bytes` says where chunks start, and extra bytes are ignored.
- An unknown opcode, or a known opcode whose arguments do not fit its layout, is an error: skipping a
  record would change what the replay means. A writer that adds opcodes raises `min_reader`.
- Records of one opcode do not change layout inside a version. A layout change is a new opcode.

### 3.5 Compression

**Decision: none when recording.** Reasons:

- The recorder is on the title's side. VIctory stopped the title for 5.4 s to take 9 GB without
  compression (doc, above). zstd level 3 compresses at hundreds of MB/s per thread **[guess: general
  knowledge, not measured here]**, which would make a 10 GB snapshot tens of seconds of CPU on top of
  the copy, for a title that is stopped.
- The zstd crate is not in the local cargo cache and nothing was fetched, so this build has no zstd. The
  recorder is built with the Windows target (cargo-xwin), and a C dependency there is a risk with no
  measured benefit yet.
- A trace is captured once and replayed many times. Disk space is the only cost, and the NVMe is
  large **[unknown: free space not checked]**.

The chunk header has `codec` (0 none, 1 zstd) and `raw_len`, and the Index and the checker already
handle them: a codec other than 0 is reported by `check` as "cannot decode". A later `tessera-trace
pack` can recompress offline, and a later reader can decode zstd, with no change to the format.
Decide again after the first capture gives a size (section 4).

Zero pages cost nothing already: a page absent from the snapshot is zero, and a delta can clear
pieces with the ZERO flag (section 5.5).

## 4. Size

Inputs, all from one run, run 57 of 2026-11-27, 5,850 draws a frame (doc:
`docs/architecture.md` section 2; the sources are in `docs/knowledge/01-where-the-frame-goes.md`):

| Quantity | Value | Source |
|---|---|---|
| List calls from the title | 47,600 to 52,900 a frame | doc: architecture section 2 |
| Title memory sent to the card | about 41 MB a frame | doc: architecture section 2 |
| Written 4 KiB pages found by the write watch | 5,000 to 10,500 a frame, 20 to 41 MB | doc: knowledge/01 |
| Card results put back into title memory | 38 MB a frame | doc: architecture section 2 |
| Title buffers, all | 3,398 buffers, 1,025 MB; 286 MB of them whole in private memory | doc: knowledge/04 section 4.2, run 22 |
| Physical-page views | 61,293 views, 10.25 GB, in sections of 6,236, 710 and 185 MB | doc: knowledge/04 section 4.2, run 22 |
| Memory mapping calls | about 54 maps and 58 unmaps in the checkpoint scene; thousands in a burst | doc: knowledge/04 section 4.2 |

Per frame:

- **Call records:** 47,600 to 52,900 records of about 24 to 48 bytes [guess] is 1.1 to 2.5 MB. The one
  measurement of a record's size is the synthetic trace: 91 records in 2,952 bytes of Records payload,
  32 bytes each (test run on `synth`), which is not the title's mix.
- **Page changes:** up to 41 MB. 20 to 41 MB is the title's writes as VIctory's write watch saw them.
  Some of those writes may be VIctory's own copy-back, which the recorder must leave out (section 12,
  item 12). So 41 MB is an upper bound for the title's own writes.
- **View definitions:** at most a few MB; VIctory made about 23,000 new heap records a frame (doc:
  `docs/architecture.md` section 6.4) but those records are heap memory, already counted as page
  changes. Table entries are fewer **[unknown]**.

Three frames: 3 x (41 + 3) MB, about 130 MB uncompressed at most.

**The snapshot is what decides.** It is **[unknown]**. What is known:

- The distinct pages mapped at the start are not counted anywhere. "10 GB" is the census of
  physical-page views, which counts a page once for each address it is shown at; the three sections
  that hold them add up to about 7.1 GB (6,236 + 710 + 185 MB). The title asks for 6.1 GiB of physical
  pages in one call (V: `xmem.rs:649`, a comment in `XMemAllocatePhysicalPages`).
- How many of those pages were ever written (and so are not zero) is not known. How many the frames
  reference is not known (section 5.4).
- Buffers alone are 1,025 MB. Textures are the rest and are not counted.

So: **a complete snapshot is between about 1 GB and more than 10 GB, uncompressed**, and the file is
that plus about 130 MB. The recorder prints the page count and byte count before writing and the user
decides. The record of an earlier tool, VIctory's own, was 9 GB for one frame (doc: research/01).

## 5. Memory

### 5.1 What the trace has to give a replay

A replay that never ran the game needs, at each submission, the bytes the console GPU would read at the
addresses the calls and the descriptors name. The trace has to hold the page table (which pages are
where, including aliases), the bytes at the start, and the bytes the title changed between submissions.

### 5.2 Page identity

VIctory hands out physical pages as opaque numbers: the first is `0x10_0000`, each page takes 16 more
(`FRAMES`), and the title stores `number >> 4` in 21 bits (V: `xmem.rs:618-630,707-710`).
`AllocPages` and `MapPages` record `number >> 4`: the **page number**. Two addresses that show the
same page number are aliases. The replay maps page numbers to pool pages in whatever order it
allocates.

Memory with no physical page (ordinary allocations the GPU reads: heap memory, descriptor heaps and
upload blocks VIctory allocates itself, and committed resources, V: `resource.rs:940,1008,1027` and
`descriptor.rs:1709`) gets ids made by the recorder: `Reserve{kind: Private, first_page_id}` with
the top bit set, one id per 64 KiB from the first. 286 MB of the 1,025 MB of title buffers are in such
memory (doc: knowledge/04 section 4.2).

### 5.3 Events, in timeline order

| Record | Meaning |
|---|---|
| `Reserve{address, size, kind, first_page_id}` | Address space or private memory comes into existence. |
| `Release{address, size}` | It goes; pages mapped in it are unmapped. |
| `AllocPages{first_page, count}` | `XMemAllocatePhysicalPages`: consecutive page numbers. |
| `FreePages{first_page, count}` | `XMemFreePhysicalPages`, as runs. |
| `MapPages{address, pages[]}` | `XMemMapPhysicalPages`: consecutive 64 KiB from `address` show these pages. |
| `MapScatter{entries[]}` | `XMemMapPhysicalPagesScatter`: one page per address, page 0 unmaps. |
| `UnmapPages{address, count}` | A map call with no pages. |
| `MapAlias{to, from, len}` | The pages shown at `from` are shown at `to` too; `from` 0 unmaps. |
| `MemSync{epoch, chunks}` | Apply the page data of an epoch now. |

The queue's `CopyPageMappingsBatchX` is kept as it was passed (`CopyPageMappings`, with each run's
destination worked out) and is informational. Its effect is the `MapAlias` records it caused, which
carry resolved addresses (V: `queue.rs:1185`, `xmem.rs:1293`). A replayer applies `MapAlias` and
ignores `CopyPageMappings`.

### 5.4 The snapshot

**Which pages.** The format allows both:

- **Complete:** every mapped page. Header flag `snapshot complete` set. A page with no entry is zero.
- **Referenced:** the pages the recorder judged the frames use. Flag clear. A replay must count reads of
  a mapped page that has no data, so a missing page shows up as a number and not as a wrong picture.

How referenced pages are found: from the calls and views alone they **cannot be found completely**.
Resources have addresses (creation records), views have addresses (CBV and placed views, section 9),
root views, vertex and index views and indirect argument buffers have addresses (calls), but shaders
also read memory by computed address: flat and global loads, and the GPU-driven culling that writes
indirect arguments (doc: knowledge/04 sections 4.2, 6; run 4 lost about 374 draws a frame to a missed
case). Following only the calls would give the same wrong pictures VIctory gave before that was fixed.

**Decision:** the recorder takes the snapshot VIctory itself would send to the card, since that is
the reference the replay is compared with, and sets the flag clear. If a complete snapshot fits, it
takes that and sets the flag. A complete trace is the better test input, because it cannot be wrong
about what is missing. **[unknown]** how large each is; the recorder reports both counts first.

### 5.5 Deltas

Between submissions the title changes memory. A **delta** is a Pages chunk with tag `epoch > 0`; the
record `MemSync{epoch, chunks}` in the timeline, just before the `Execute` that needs it, applies it. The
recorder takes the bytes at the instant the title calls `ExecuteCommandLists`: the title must keep
what a list reads unchanged until the list has run (V: `list/thin.rs:21-28`), so memory at the call
equals memory when the list runs.

Entries: page id, a 16-bit mask of 4 KiB pieces, flags. Data follows for each set bit, in order. The
`ZERO` flag says the named pieces are zero and no bytes follow; it lets a delta clear memory. VIctory's
write watch works at 4 KiB for ordinary reservations and at 64 KiB for physical-page views (V:
`watch.rs:1-20`), so the recorder compares a 64 KiB block with its copy of the last submission and writes
only pieces that changed.

Entries are keyed by page id, not address: a page shown at two addresses appears once.

Writes that do not come through the title's CPU stores must be in the delta too: DirectStorage writes
into pages (V: `xmem.rs:832` `write_physical`, `:951` `pages_written`), the video decoder's pictures, and
VIctory's own writes into title memory (copy-back and page landing; the last must be left out, section
12).

GPU writes are **not** recorded. The replay produces them by running (section 11).

### 5.6 Rebuilding the pool

A replayer reads the timeline in order:

1. `Reserve` private: allocate pool pages for the ids `first_page_id .. + ceil(size/64 KiB)`, map them at
   `address` in the replay's address space.
2. `AllocPages`: allocate pool pages for the page numbers. Which pool page each gets is its choice.
3. `MapPages`, `MapScatter`, `MapAlias`, `UnmapPages`, `Release`: change the page table. A page table
   is a map from `address >> 16` to a page id.
4. `MemSync{0}`: write epoch 0 into the pool pages of the ids. Later `MemSync` does the same for deltas.

The replay may choose the pool class of each page (doc: `docs/architecture.md` section 5.2) because the
trace says nothing about it. Which pages the CPU reads is **not recorded** and not known (doc:
architecture section 9); the trace cannot tell the replay which pages may go to class V.

### 5.7 Addresses

**Store title addresses verbatim, translate in the replayer.** Reasons:

- A native Linux process may not be able to reserve the same absolute addresses. Title memory lies at
  4 GiB and above, below 1 TiB for the GPU heap (V: `xmem.rs:66-73`, `descriptor.rs:1127,1130` and
  the comments there), and the low 4 GiB for 32-bit reservations. Whether a fresh process on this
  machine can map there is **[unknown: not tried]**. `mmap_min_addr` alone may block the lowest.
- Memory holds addresses: the GPU-driven buffers hold addresses of other buffers, CBV records hold
  addresses (section 9), indirect arguments hold addresses. Rewriting them in a snapshot is not
  possible without knowing which words are pointers (VIctory's own replay does not rewrite them,
  doc: research/01 section 3).
- The design already mirrors the title's address range in a sparse buffer (doc: decisions D13,
  16 TiB measured as the largest that creates). If the sparse buffer is indexed by title address with no
  offset, pointers inside memory need no change. The replay's CPU-side views of pool pages can be at any
  address; the page table translates.

So: every address in the trace is the title's. The replay holds a page table and a sparse buffer at
identity. A fixed offset is not used and nothing in the trace depends on one.

## 6. Timeline, recordings, submissions

### 6.1 Streams

There are two kinds of Records stream:

- The **timeline** (tag 0): object creation, memory events, view definitions, markers, and the queue
  records: `Execute`, `Signal`, `Wait`, `Present`, `CopyPageMappings`. Its order is the title's order.
- A **recording** (tag `n`): the calls made on one list between a `Reset` and a `Close`, in order. A
  recording is one use of a list: the title resets and reuses lists (V: `list/thin.rs:90`, `begin`
  starts a new `Recording` each time). The recorder gives each recording a number from 1 up, at
  `Reset`. The records carry the list's object id in the header. The first record is `Reset` or
  `ResetX`, the last `Close`.

A queue's `Execute` names recordings, not lists. The scan checks that every executed recording has
a `Close`.

### 6.2 Order and frames

- Timeline order is the order of the calls on the title's threads. When two threads call at once, any
  order that respects the fences is the same picture; the recorder uses one global sequence number
  taken at the call's entry.
- A `Present` ends a frame. Frame 0 is everything before `CaptureStart`: creation of live objects,
  the mapping state, the snapshot. Frame `k` is the timeline after present `k-1` up to present `k`.
  `tessera-trace dump --frame k` uses the same rule (test).
- `Signal` and `Wait` are the title's own (V: `queue.rs:728,759`). A replay may run them in order on
  a single queue and treat a `Wait` whose value has been signalled earlier as satisfied.
- The title's CPU-side fence use (`SetEventOnCompletion`, `GetCompletedValue`) and its frame events
  (`ScheduleFrameEventX` and the frame-event wait) are not recorded: they pace the title, and the replay is
  paced by its own driver.

### 6.3 Timestamps

Every queue record starts with a timestamp: nanoseconds since the clock origin in `CaptureStart`,
from a monotonic clock, read at the call. The replay may print it; it must not wait on it or use
it to order anything. The synthetic trace has made-up values.

### 6.4 Queues

A queue is an object (`CreateQueue`). The header of a queue record names it. The title has a direct
queue and a compute queue (V: `queue.rs:529` `create_x`, and its test `console_queues_are_created_as_on_pc` for the compute queue). VIctory
today records and replays only one (doc: research/01 section 3); the new trace has both because the
object id is in the record.

## 7. Calls: layouts

All layouts are structs in `tessera_proto::{calls, queue, memory, create, views}`; the opcode is
the struct's `OPCODE`. Packing: two 32-bit values share a word, the first in the low half; a 64-bit
value and an array start a word. Array items take a fixed number of words; byte blobs are padded with
zero to words (`tessera_proto::pack`). The decoder rejects a record whose length does not match the
layout (test: every fixed call round-trips, is refused one word short and one word long).

### 7.1 Command-list records

The following payloads describe `tessera_proto::calls`. Object references in the trace
are object IDs. ID 0 represents null.

| Record | Payload |
|---|---|
| `Close` | none |
| `Reset` | allocator, pipeline |
| `ResetX` | allocator, pipeline, flags |
| `DrawInstanced` | vertex count per instance, instance count, start vertex, start instance |
| `DrawIndexedInstanced` | index count per instance, instance count, start index, base vertex (signed), start instance |
| `Dispatch` | x, y, z |
| `DispatchX` | x, y, z, flags |
| `DispatchMesh` | x, y, z |
| `DispatchMeshX` | x (u32), flags (u64), indirect address, payload address |
| `CopyBufferRegion` | dst, src, dst offset, src offset, length |
| `CopyTextureRegion` | x, y, z, box flag, dst location, src location, box (zeros when absent) |
| `CopyTextureRegionX` | same payload as `CopyTextureRegion`, followed by flags |
| `CopyResource` | dst, src |
| `CopyResourceX` | dst, src, flags |
| `ResolveSubresource` | dst, src, dst subresource, src subresource, format |
| `IASetPrimitiveTopology` | topology |
| `RSSetViewports` | count, then 6 f32 per viewport |
| `RSSetScissorRects` | count, then 4 i32 per rectangle |
| `OMSetBlendFactor` | present flag, 4 f32 |
| `OMSetStencilRef` | value |
| `SetPipelineState` | pipeline |
| `ResourceBarrier` | count, then per barrier: kind, flags, resource a, b, before, after (transition: a resource, b subresource; aliasing: a and b resources; UAV: a) |
| `BeginQuery` | heap, kind, index |
| `EndQuery` | heap, kind, index |
| `ResolveQueryData` | heap, kind, first, count, dst buffer, dst offset |
| `SetDescriptorHeaps` | count, heap ids (at most two) |
| `SetComputeRootSignature`, `SetGraphicsRootSignature` | root signature |
| `SetComputeRootDescriptorTable`, `SetGraphicsRootDescriptorTable` | slot, handle (an address inside a descriptor heap) |
| `SetComputeRoot32BitConstant`, `SetGraphicsRoot32BitConstant` | slot, value, offset |
| `SetComputeRoot32BitConstants`, `SetGraphicsRoot32BitConstants` | slot, offset, count, values two to a word |
| Compute and graphics root CBV, SRV and UAV records | slot, address |
| `IASetIndexBuffer` | present flag, address, size, format |
| `IASetVertexBuffers` | start slot, count, then address (u64), size, stride per view |
| `OMSetRenderTargets` | count, depth flag, present mask, then one 4-word view per set bit and one for depth |
| `ClearDepthStencilView` | flags, stencil, depth, rect count, view (4 words), rectangles |
| `ClearRenderTargetView` | color (4 f32), rect count, view, rectangles |
| `ExecuteIndirect` | signature, max count, argument buffer, count buffer, argument offset, count offset |
| `CopyMemoryToMemoryX` | dst address, src address, length, flags |
| `OMSetDepthBoundsX` | min, max (f32) |
| `Write32BitValueBottomOfPipeX` | address, value, flush, flags |
| `Write64BitValueBottomOfPipeX` | address, value (u64), flush, flags |
| `Wait32BitValueX`, `Wait64BitValueX` | address, comparison, reference (u64) |
| `SetPixelShaderDepthForceZOrderX` | value |
| `DriverHintX` | feature, value (u64) |
| `RSSetShadingRate` | rate, combiners present, two combiners |
| `SyncTopOfPipeX`, `SyncBottomOfPipeX` | flags, control, address, size |
| `OMSetSampleMaskX` | mask (u64) |
| `Barrier` | group count, then per group (kind, count), bytes per barrier, the barriers' bytes |
| `AllocateFromCommandAllocatorX` | size, alignment, the address it returned |
| `Unimplemented` | slot byte offset, argument count including the object pointer |

The recorder copies referenced arrays and views into the record.

### 7.2 Queue records (timeline)

Header object: the queue. First payload field of each: the timestamp (section 6.3).

| Opcode | Payload |
|---|---|
| `Execute` 0x100 | timestamp, frame token, flags, count, recording ids (two to a word) |
| `Present` 0x101 | timestamp, plane count, per plane: token, first resource, resource count |
| `Signal` 0x102 | timestamp, fence, value |
| `Wait` 0x103 | timestamp, fence, value |
| `CopyPageMappings` 0x104 | timestamp, pool address, pool pages, flags, count, runs (destination, kind, start, count) |

### 7.3 Memory records

Section 5.3.

### 7.4 Object records and views

Sections 8 and 9.

## 8. Objects

Every object the calls name has an id, an `ObjectId` of the existing form: the kind in the top 8 bits,
an index in the low 24 (`tessera_proto::object`). **Ids are never reused inside a trace**, even when
VIctory's allocator reuses a pointer (so the recorder must forget a pointer when the object is
released, V: `object.rs` `release_boxed`, the function after `hand_out` at `:116`).

A creation record sits in the timeline. Its header object is the new id. Objects that exist when the
recording starts have records before `CaptureStart`, in id order within a kind, so a replay
creates its objects, then maps memory, then starts the window.

| Kind | Record | Content | Where VIctory has it |
|---|---|---|---|
| Queue | `CreateQueue` | list type, priority, flags, node mask, console pipe and queue, extended flag | `queue.rs:491,529` |
| Allocator | `CreateAllocator` | list type | `list.rs:514` |
| List | `CreateList` | list type, allocator, initial pipeline | `list.rs:528,551` |
| Heap | `CreateHeap` | size, heap properties, alignment, flags, **address of its memory** | `resource.rs:1075` (`Heap.memory`) |
| Resource | `CreateResource` | how it got memory (committed, placed, at an address), description (dimension, alignment, width, height, depth or array, mips, format, samples, texture layout, flags), heap properties, initial state, heap and offset for placed ones, **address**, clear value | `resource.rs:2834,2881,2943,3146`; the address is `Resource::data()` (`:2694`) |
| Descriptor heap | `CreateDescriptorHeap` | kind, count, flags, node mask, descriptor size, placed flag, start address | `descriptor.rs:1709` |
| Query heap | `CreateQueryHeap` | kind, count, node mask | `query.rs:35` |
| Fence | `CreateFence` | initial value, flags, the address the title may read it at (0 if unknown) | `fence.rs:47` |
| Root signature | `CreateRootSignature` | the blob as the title passed it (the standard serialized form) | `root.rs:180` |
| Command signature | `CreateCommandSignature` | stride, root signature, the argument descriptions | `signature.rs:39` |
| Pipeline | `CreatePipeline` | kind (graphics head, compute, stream), root signature, shader containers by hash, state subobjects | `pipeline.rs:606,628,651,700` |
| Page pool | `RegisterPagePool`, `UnregisterPagePool` | handle, address, page count | `resource.rs:2908,2926` |
| any | `ReleaseObject` | none | `object.rs` `release_boxed` |

Notes:

- **Textures.** A texture is laid out in title memory by the console's library from its description:
  the `layout` field is `0x100 | swizzle mode`, 1 for linear, 0 for the library's pick (V:
  `resource.rs:158-190`). The description and the address are all `victory-formats` needs (vendored in
  this workspace) to read texels from memory.
- **Implicit resources.** VIctory makes a resource of its own the first time a draw reads a placed
  view (`resource.rs:3084` `texture_at`). Those are not the title's objects and get no creation
  record: a view of placed memory carries the resource description and the address (section 9).
- **Pipeline state.** `CreateGraphicsPipelineState` and `CreateComputePipelineState` give shaders and
  a root signature only (V: `pipeline.rs:606-651`). A stream (`:700`) gives subobjects: each is stored as
  a kind and the bytes after the 4-byte type word, except the root signature, the shaders (stored in
  `shaders`) and the input layout (flattened: a count, then per element 28 bytes of fields and the
  semantic name, `InputElementHeader`). Sizes are VIctory's table (`:665`). VIctory stops at the first
  subobject kind it has no size for ("the rest is ignored", `pipeline.rs:724`); the recorder stores the rest of the
  stream raw as kind `0xffff`. What those unknown kinds are is **[unknown]**.
- **Dump at capture start.** VIctory has no registry of live objects. The recorder has to record
  creations from process start and keep them (section 12, item 1).

## 9. Descriptors

### 9.1 What VIctory's heap memory holds

VIctory does **not** put the console's 32-byte descriptor records into descriptor heap memory. Its
`CreateShaderResourceView`, `CreateUnorderedAccessView`, `CreateConstantBufferView`, `CreateSampler` and the
placed variants write a **12-byte record** at the slot (V: `descriptor.rs:1458` `record`,
`:1546-1608`): the four bytes `vVIE` (V: `:1113`), then two words. The slot is 32 bytes for views and 16
for samplers; the rest is whatever was there (V: `descriptor.rs:2-8`, `:918`). A title that copies
descriptors with plain memory copies (it does, V: `port_descriptors.rs:1-40`; doc: knowledge/04
section 4.3) copies these records.

The two words say one of three things, by the top two bits of the second word (V:
`descriptor.rs:1113-1135`, `:1267`):

| Top bits | Meaning |
|---|---|
| 0 | entry `a` of VIctory's view table, valid while the entry's generation is `b` |
| 1 | a constant buffer view held whole: 47 bits of address, 15 bits of size (bytes below 16 KiB, else units of 256) |
| 2 | a view of placed memory: 40 bits of address, 22 bits of shape number |

`tessera_proto::views::ViewRecord` encodes and decodes this (test: round trip, and the tag is
the four bytes `vVIE`).

RTV and DSV slots are 128 bytes written by `CreateRenderTargetView` and `CreateDepthStencilView`
(V: `descriptor.rs:994,1016`): a tag, the resource and the six-word description. A command that uses
them copies the record at the call (V: `list/thin.rs:595,616,628`), because the title may write
the slot again. The trace does the same: render target and depth views are inline in the call (`RtvView`),
and RTV heaps need no memory.

### 9.2 Decision

**Record descriptor heap memory as plain memory, and the view table as definitions.**

- Heap memory holds the tokens. It is title memory like any other, so the snapshot and the deltas
  already carry it, with every plain copy the title makes, in order. That is what the title does, so the
  trace does the same, and the ordering between a descriptor write and a draw comes for free.
- Recording each view-creation call instead would lose the copies. A copy of a descriptor is a memory
  copy (V: `descriptor.rs:1615,1641` copy through `titlewrite::put`), and so are the title's own
  stores. Only the memory knows which slot holds what at the time of the draw.
- The tokens refer to a table, so the table has to be in the trace: `DefineView` per entry,
  `DefineShape` per shape of placed view, each in the timeline when the entry or shape is made, and
  for the live ones before `CaptureStart`.

The cost is one coupling: **the trace depends on VIctory's token encoding** (`descriptor_encoding` 1).
A trace from another recorder or the tessera shim defines its own encoding number.

### 9.3 What a replayer does with a slot

To turn the descriptor at a handle into a host view:

1. Find the descriptor heap that holds the handle (`CreateDescriptorHeap`: `start`, `count`,
   `slot_bytes`) and the slot index `(handle - start) / slot_bytes`. A root descriptor table argument is
   such a handle. A heap that is not shader visible, or the title's CPU-side staging heaps, are not
   referenced by lists; only copies of their records are.
2. Read the first 12 bytes of the slot from the replay's memory at that moment. If word 0 is not `vVIE`
   it is not a view (the title's allocator uses the same memory for other data, V:
   `port_descriptors.rs:30`).
3. `ViewRecord::decode`:
   - **Entry**: look up the latest `DefineView` with the same index. Its generation must equal the
     record's; if not, the view is stale (the resource was released) and nothing is bound.
   - **Constant**: a constant buffer view of `size` bytes at `address`.
   - **Placed**: take `DefineShape{shape}` and the address; the view has the shape's resource
     description (14 words) and view description (16 words, with words 10 and 11 set to the address).
4. A `DefineView` has a `kind` (constant, shader resource, unordered access, sampler, console sampler,
   placed), the resource and counter object ids, and the description words **as the title passed them**
   (10 for views, 13 and 27 for samplers). The words are a D3D12-shaped description plus console
   fields. **What each word means is in VIctory's `descriptor/host.rs` (6,147 lines), which was not
   read for this document.** A replayer needs that decoding. This is the biggest open piece of the
   renderer side and is listed in section 14.
5. A shader resource view of a resource reads the resource's description and address from
   `CreateResource`, and the view description's format, dimension and range from the words.

The shaders index the heap by position (doc: research/02 section 2), so the replayer's host descriptor
for slot `i` is the view that slot decodes to at the draw.

`DefineView` and `DefineShape` are emitted when VIctory makes the entry (V: `descriptor.rs:1240`
`entry`, `:1207` `shape`). When a resource is released VIctory bumps the generation of its entries and frees
them for reuse (V: `descriptor.rs:1475` `forget`); a reused entry is defined again with the new
generation.

## 10. Shaders

Shader containers are game data and never leave the trace. A Shaders chunk holds each container once,
with its BLAKE3 hash, stage and length; a pipeline names containers by hash and stage (`ShaderRef`).
`tessera-trace check` recomputes every hash (test: `the synthetic trace is clean`), reports a stored
container twice, and reports a pipeline that names a hash that is not stored.

VIctory already keeps every container once by its full BLAKE3 (V: `pipeline.rs:81,107`, the `SHADERS`
map), so the recorder reads them from there. The map is private to `pipeline.rs` and holds the bytes in a
private field: a getter is needed (section 12, item 8). The container's stage comes from where it was
passed (V: `pipeline.rs:665` `subobject` and `GRAPHICS_STAGES`). The translated forms (`HostShader`,
DXIL) are not recorded: `tessera-shaders` makes them from the container.

## 11. What is deliberately not recorded

| Not recorded | Why |
|---|---|
| Anything VIctory produces: host resources, translated shaders, host pipelines, clamp and hash passes, host descriptors | They belong to the old design. The point of a console-level trace is to avoid them (doc: research/01). |
| GPU writes to title memory, and the copy-back of them | The replay produces them. The risk is divergence: shader atomics give different results each run (doc: research/01 section 3, VIctory's `docs/replay.md:109-117`). A trace holds only what the CPU wrote. |
| The picture VIctory drew | A reference image is useful for the user's comparison and is a separate file the recorder may write beside the trace, not part of the format. |
| Debug markers, `SetMarker`, `BeginEvent`, `InsertGpuMarker`, private data, names, residency | No effect on the picture. |
| Query results | They are GPU output. Begin, end and resolve are recorded. |
| The title's fence waits and event waits on the CPU, its frame events, its threads | They pace the title; the replay has its own pacing. |
| Calls to slots VIctory does not fill | VIctory has no data. They show as `Unimplemented` records in lists, and not at all for the device and queue (section 12, item 9). |
| The CPU-written pages the GPU never reads | The recorder cannot know which; see section 5.4. |
| Which pages the CPU reads | A census of its own is open (doc: roadmap M2). |

## 12. What the recorder must be able to do

For the agent who writes it. Line numbers are relative to `crates/victory-gpu/src` in an earlier private VIctory tree
unless a crate is named. "Gap" means VIctory cannot give it today.

1. **Registry of live objects, from process start.** Assign an `ObjectId` at `object::hand_out`
   (`object.rs:116`) for every object kind and forget it in `release_boxed` (the function after it).
   Arm the recorder at boot, not at capture: VIctory has no enumerable registry (resources are boxed
   and owned by the title; `PLACED_TEXTURES` and `descriptor::SHADER_HEAPS` cover only two kinds).
   Keep the creation record of each object until released. **Gap: nothing to dump at capture start.**
2. **Creation records** at: `queue.rs:491,529`, `list.rs:514,528,551`, `resource.rs:1075,2834,2881,2943,3146`,
   `descriptor.rs:1709`, `query.rs:35`, `fence.rs:47`, `root.rs:180`, `signature.rs:39`,
   `pipeline.rs:606,628,651,700`, `resource.rs:2908,2926`. Not `texture_at` (`resource.rs:3084`).
   For resources the address is `Resource::data()` (`resource.rs:2694`); for heaps and committed
   resources the memory is `Memory` (`resource.rs:940,1008,1027`).
3. **List calls.** Hook `list/thin.rs` `put` and `put_with` (`:99,111`), or better `translate` (`:683`),
   which sees every call on VIctory's translating threads in order. This needs `VICTORY_THIN=1`
   (`thin.rs:45,56`); a list that is not thin records nothing. Convert pointers to object ids on the
   worker (objects live until the list has run, `thin.rs:21-28`). Assign the recording number in `begin`
   (`thin.rs:90`) and read it back in `submitted` (`:332`). Additional
   payload fields can be captured by recording at the shim's method entry points. The
   historical recorder used `object::missing_table` to emit `Unimplemented` records.
4. **Submissions.** `queue.rs:568` `execute`, `:712` `execute_x` (token and flags), `:728` `signal`, `:717`
   `signal2_x`, `:759` `wait`, `:913` `present` (planes at `:986-993`). Take one sequence number and a
   timestamp at the call's entry.
5. **Memory calls** in `victory-hle/src/modules/xmem.rs`: `XMemAllocatePhysicalPages` (`:635`), `XMemFreePhysicalPages`
   (`:713`), `XMemMapPhysicalPages` (`:1189`), `XMemMapPhysicalPagesScatter` (`:1250`), `map_alias`
   (`:1293`), `map_aliases` (`:1317`), `XMemVirtualAlloc` (`:75`), `title_virtual_free` (`:1992`). The page
   numbers are in the `pages` arguments; shift them right by 4. **This is outside `victory-gpu`**:
   `docs/architecture.md` section 7 says the hook sites are all in the GPU crate, which is not so.
   `victory_gpu::title_memory_*` (`watch.rs:2500,4317,4327,4361`) get only `(address, length)`.
6. **Private memory.** Emit `Reserve` for memory VIctory allocates for the GPU: `Memory::new`,
   `for_resource`, `zeroed` (`resource.rs:1005-1040`), upload blocks (`thin.rs:523`
   `allocate_upload`, `Upload::new`), and each descriptor heap's own memory (`descriptor.rs:1709`).
   **Gap: which ordinary allocations of the title the GPU reads.** `XMemVirtualQuery` calls all committed
   memory graphics memory (`xmem.rs:223-245`). The recorder follows creation addresses, views, root
   views and upload blocks, and cannot follow addresses computed by shaders.
7. **Snapshot and deltas.** At capture start stop the title and take the pages (section 5.4). For
   deltas use VIctory's write tracking (`watch.rs`: `title_memory_written` `:4021`, the journal; and
   `shadow.rs` `card_dirty_now` `:4543` for what is sent) plus a compare against the recorder's own copy.
   Include DirectStorage and decoder writes (`xmem.rs:832,951`). **Gaps:** (a) VIctory tracks writes
   only for ranges some host copy covers; whether every page the GPU reads is tracked is
   **[unknown, not read to the bottom]**; (b) physical-page views are tracked in 64 KiB blocks, so
   a compare is needed to find 4 KiB changes.
8. **Shader containers.** Read `pipeline.rs:81` `SHADERS` (needs a getter for the bytes), by hash.
9. **Slots VIctory leaves empty on device and queue.** Count them (the list ones become `Unimplemented`
   records); there is no record kind for them.
10. **Views.** Hook `descriptor.rs:1240` `entry` and `:1207` `shape` to emit `DefineView` and
    `DefineShape`; dump `VIEWS` (`:1105`, private, needs an accessor) at capture start; note the
    generation bump in `forget` (`:1475`). **Gap: the meaning of the description words** (`descriptor/host.rs`).
11. **Live dump order.** Objects (by kind, in id order), views, shapes, mappings, `MemSync{0}`, then
    `CaptureStart`, then calls.
12. **Leave out VIctory's own writes** into title memory (copy-back, `titlewrite::put` `titlewrite.rs:244`,
    `put_record` `:163`; `watch::writing` `:3915`, `kernel_writing` `:3942` tell the watch about them).
    How to separate them from the title's writes in the compare is **[unknown]**.
13. **Order the writes.** Per section 3.2: pages of an epoch, recordings, then the timeline chunk that
    names them. Flush the timeline buffer before writing a list chunk that names an object created in it.
14. **Counts first.** Before taking the snapshot print the number of mapped pages, referenced pages,
    and bytes. The title is stopped while it is taken.
15. **Procedure.** A diagnostics build made outside a play session (CLAUDE.md: no builds while the game
    runs); the user starts the run. Trace to `TESSERA_DATA_DIR`.
16. **Title hash** for `CaptureInfo`: BLAKE3 of the executable, which the loader has. A hash only.

## 13. Privacy and policy

A trace holds title memory, console shader containers, texture bytes and call data. It is game data
under `docs/policy.md`. It lives under `TESSERA_DATA_DIR`, never in the tree. `tools/policy-check.sh`
rejects binary kinds and files over 1 MiB, but trace files have their own extension (`.tess`) that the
script does not list: **never put one in the tree**. The synthetic trace (`tessera-trace synth`) is
made of our own text and bytes and holds no game data; it may be written anywhere, and still is not
kept in the tree. The tools never print memory or shader bytes (test:
`dump_prints_records_and_no_bytes`). `CaptureInfo` holds a hash of the title executable, not any of its
bytes.

## 14. Open

- How many pages are mapped, and how many are non-zero (section 4).
- What the title reads that no call names (section 5.4).
- The meaning of the description words in views (section 9.3, item 4).
- The unsized pipeline subobject kinds (section 8).
- Whether a native process can map at the title's addresses (section 5.7). Not needed by this design.
- Whether CPU tracking covers every page the GPU reads (section 12, item 7).
- The delta of one frame to the next as the title really makes it, with VIctory's own writes left out
  (section 4).
- The checksum speed and the disk speed at 10 GB.

## 15. What the tools do

`tessera-trace check <file>` reads every chunk, verifies every checksum, decodes every record with its
layout, and checks the rules of section 3.2, the ids named, the shaders, the page mappings, the index.
It exits 1 on damage and prints each problem with a byte offset. `stats` prints counts. `dump` prints
records and never memory or shader bytes. `synth <out>` writes the synthetic trace. All four are
tested through the binary (`crates/tessera-trace/tests/synth_check_stats.rs`).

## 16. The live tee (`TESSERA_LIVE_TEE`, plan P2)

Status: built 2026-11-30, `crates/tessera-render/src/tee.rs`. Tested on the CPU only (tests named below); **not run in a
live game yet**.

**What it is.** The live renderer writes what it executed into a trace of this format, so that a live frame can be
replayed offline beside a recorded one (`docs/research/53`, section 5). The same replay reads it; no reader change was
needed. Switch: `TESSERA_LIVE_TEE=<dir>,<first_present>,<n_presents>` (unset: off, no file, one thread-local load per
hook). `TESSERA_LIVE_TEE_MAX_GIB` (default 8) stops teeing past that size with a finished file. The folder is refused when
it or an ancestor is a checkout of this repository (`tools/policy-check.sh` beside `crates/tessera-proto`), and when it lies
under the checkout the library was built from. The file is `<dir>/tee-<unix seconds>-p<first_present>.tess`; log lines
start with `tessera-tee:`.

**What the file holds**, in this order:

1. Info, then every object and view record the renderer applied without an error, from the first batch on, releases
   included (the definitions the renderer holds at the window start, and the later ones). A pipeline whose stage
   subobjects carry shader bytes is written with shader references; each container is stored once in a Shaders chunk (as
   `live.rs` `define` does before applying). Memory records of a batch are left out: live ignores them.
2. `CaptureStart` when present `first_present - 1` has ended (at once when `first_present` is 1).
3. The window, up to and including the `Present` record of present `first_present + n_presents - 1`:
   - every `Signal`, `Wait`, `CopyPageMappings` and `Present` record as the batch gave it;
   - an `Execute` only when the engine began its submission. Its recordings get tags of the tee's own (1, 2, ...;
     the shim's tags repeat over a run), written as Records chunks with the words the batch gave;
   - before each `Execute`: the memory records and one `MemSync` of the bytes staged while that `Execute` was translated.
4. `CaptureEnd`, the Index, the header patched (`frames` = presents teed, `draws`). A run that ends before the window does
   leaves a valid prefix without an Index.

**Memory.** Every 64 KiB slot is page id `(title address >> 16) + 1`, introduced by `AllocPages` and `MapPages` before
its first data; the copy stage's unmap is `UnmapPages`. Page entries are whole slots (mask `0xffff`; an all-zero slot is a
ZERO entry, 8 bytes).

- At the window's first submission, after the GPU work in flight has finished: a snapshot of every slot the live world
  shows, with the bytes its pool page holds (what the GPU reads, GPU writes included). A slot without a pool page is
  mapped with no entry, so it has no pool page in the replay either. The snapshot is its own epoch.
- After it: every slot the copy stage writes (`Copy`; `ZeroSkip` as a mapping with no entry), every unmap, and a slot found
  unchanged that the trace does not have yet. An unchanged known slot is not written, so a page the GPU wrote and the
  title did not change keeps the GPU's bytes in the replay as it does live.
- Read-back landings (`TESSERA_LIVE_READBACK=1`) go to a RendererWrites chunk. The next staging copies the landed bytes
  as an ordinary change, so nothing is lost when a replay skips the chunk.

**Not in the file** (each is a `// shortcut:` in `tee.rs`):

- Image contents at the window start (render targets, history targets, textures converted from bytes older than the
  snapshot and not refreshed), the host descriptor arrays, indirect and depth-twin state. The replay rebuilds them from
  the window's memory and records. If the replay of a tee is lit where the live picture is black, the fault is in such
  state (or in live-only paths: pipelines refused or unready, the frame skip); if it is black too, the records and memory
  reproduce it offline.
- Executes the frame skip (`TESSERA_LIVE_SKIP`) or the present limit (`TESSERA_LIVE_MAX_PRESENTS`) skipped.
- A shared-pool world (`POOL_XMEM=1`): the tee refuses it at the snapshot (pooled slots bypass the copy stage).
- Movie planes are read without the copy stage; the tee writes the whole slots they cover from title memory, which live's
  pool pages do not hold.
- A slot written twice in one submission is two entries in one epoch; the last wins (`restaged` in the closing line).

**Size [estimate, not measured].** Inputs: the copy stage reads about 14,400 slots and changes about 350 a present
(measured on the HUD, coordinator); recordings are 31.6 bytes a record, and the run-3 trace has 153,492 list records in
its three frames (research/21, measured), about 51,000 a frame at about 9,400 draws. A present at about 8,000 draws:
350 x 65,544 B = 22.9 MB of page data, about 44,000 records x 31.6 B = 1.4 MB of recordings (scaled by draws, a guess), under 0.1 MB of timeline: **about 24 MB a present**. The snapshot: one 64 KiB entry for each non-zero slot
shown, at least the 14,400 a present reads: **about 0.9 GB or more**. Definitions and shaders from the start: 83 MB of
records and 198 MB of distinct containers in the recorded trace (research/21, measured there): **about 0.3 GB**. A
three-present window is therefore about 1.3 GB plus whatever the snapshot holds beyond 14,400 slots.

**Replaying a tee.** The same command as a recorded trace, with the live run's translation switches
(`TESSERA_DESC_READ`, `TESSERA_INDIRECT`, `TESSERA_TEXTURE_BUDGET_GIB`, `TESSERA_DEPTH_TWIN`, ...): frame 0 is the
definitions, frame 1 the first teed present, so `--frame1` dumps the targets of present `first_present`. The replay's pool
must hold the snapshot: `--pool-gib` at least the live pool (4.5 GiB by default on both sides), and `--class v` when the
live run had `TESSERA_LIVE_CLASS_V=1`.

```
TESSERA_DATA_DIR="<work>/tessera-data" TESSERA_TEXTURE_BUDGET_GIB=3 TESSERA_INDIRECT=auto TESSERA_DESC_READ=reach \
  target/release/tessera-replay "<dir>/tee-<s>-p<first>.tess" --frame1
```

`TESSERA_DRY=1` before it runs the CPU-only walk; `tessera-trace check <file>` checks it.

The size limit is checked at each timeline chunk and each 64 MiB Pages chunk, so a file passes it by at most one Pages
chunk and one present's timeline.

**Tests** (`cargo test -p tessera-render --lib tee::`): `a_two_present_window_reads_back_as_the_records_and_memory_it_was_given`
(the checker passes it; the replay's `TraceFile` and pre-scan read back the same records, tags, shader, pages and
epochs), `the_dry_replay_reads_a_teed_trace` (the dry walk counts both executes), `the_window_bounds_are_the_presents_asked_for`,
`the_size_limit_stops_teeing_with_a_finished_file`, `off_makes_no_tee_and_bad_values_are_refused`,
`a_folder_inside_the_repository_is_refused`; in `tessera-proto`, `renderer_write_entries_round_trip_and_stop_at_damage`.

