//! A small synthetic trace made of our own data (feature `std`).
//!
//! Four pages (one with three vertices, one descriptor heap page, one render target, one with
//! constants), one vertex buffer, one pipeline with placeholder shader bytes, two lists, three frames
//! with page deltas between them. No game data is involved: the shader "containers" are plain text we
//! wrote. The trace exists so that the format, the tools and later the replayer can be tested without
//! a game.

use crate::calls::*;
use crate::chunk::{CaptureInfo, ChunkKind, IndexEntry, ShaderEntryHeader, Totals, encode_index, index_payload_bytes};
use crate::create::*;
use crate::memory::*;
use crate::object::{ObjectId, ObjectKind};
use crate::pack::{Blob, Items, Words32};
use crate::queue::{Execute, Plane, Present, Signal, Wait};
use crate::record::{Opcode, RecordWriter};
use crate::trace::{FLAG_SNAPSHOT_COMPLETE, TraceHeader};
use crate::views::{CaptureEnd, CaptureStart, DefineShape, DefineView, ViewRecord, view_kind};
use crate::writer::{Sink, TraceWriter};
use std::vec::Vec;

/// Where the synthetic memory starts: 4 GiB, inside the range VIctory gives title memory.
pub const BASE: u64 = 0x1_0000_0000;

/// The placeholder vertex shader container: plain text, ours.
pub const VERTEX_SHADER: &[u8] = b"tessera synthetic vertex stage: placeholder text, not a console shader container";
/// The placeholder pixel shader container.
pub const PIXEL_SHADER: &[u8] = b"tessera synthetic pixel stage: placeholder text, not a console shader container";

fn id(kind: ObjectKind, index: u32) -> ObjectId {
    ObjectId::new(kind, index).expect("small index")
}

#[derive(Default)]
struct Recs {
    words: Vec<u64>,
    count: u64,
}

impl Recs {
    fn push<'c, C: Call<'c>>(&mut self, object: ObjectId, call: &C) {
        let mut buf = [0u64; 1024];
        let mut w = RecordWriter::new(&mut buf);
        w.push_call(object, call).expect("record fits");
        self.words.extend_from_slice(w.as_words());
        self.count += 1;
    }

    fn bytes(&self) -> Vec<u8> {
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

struct Builder<S: Sink> {
    w: TraceWriter<S>,
    index: Vec<IndexEntry>,
    totals: Totals,
}

impl<S: Sink> Builder<S> {
    fn chunk(&mut self, kind: ChunkKind, tag: u32, parts: &[&[u8]]) -> Result<(), S::Error> {
        let pos = self.w.write_chunk(kind, tag, 0, parts)?;
        self.index.push(pos.index_entry());
        Ok(())
    }

    fn records(&mut self, tag: u32, recs: &Recs, timeline: bool) -> Result<(), S::Error> {
        if timeline {
            self.totals.timeline_records += recs.count;
        } else {
            self.totals.list_records += recs.count;
        }
        let bytes = recs.bytes();
        self.chunk(ChunkKind::Records, tag, &[&bytes])
    }
}

/// Writes the synthetic trace to `sink`. Returns the sink.
pub fn write_synthetic<S: Sink>(sink: S) -> Result<S, S::Error> {
    let mut header = TraceHeader::new();
    header.flags |= FLAG_SNAPSHOT_COMPLETE;
    header.frames_requested = 3;
    let mut b = Builder { w: TraceWriter::new(sink, header)?, index: Vec::new(), totals: Totals::default() };

    let queue = id(ObjectKind::Queue, 1);
    let allocator = id(ObjectKind::Allocator, 1);
    let fence = id(ObjectKind::Fence, 1);
    let root = id(ObjectKind::RootSignature, 1);
    let pipeline = id(ObjectKind::Pipeline, 1);
    let list_a = id(ObjectKind::List, 1);
    let list_b = id(ObjectKind::List, 2);
    let vbuf = id(ObjectKind::Resource, 1);
    let target = id(ObjectKind::Resource, 2);
    let views = id(ObjectKind::DescriptorHeap, 1);
    let rtvs = id(ObjectKind::DescriptorHeap, 2);

    // Info.
    let info = CaptureInfo {
        recorder_version: 0,
        address_bits: 40,
        title_hash: [0; 32],
        frames_requested: 3,
        flags: 1,
        reserved: [0; 2],
    };
    b.chunk(ChunkKind::Info, 0, &[&info.encode()])?;

    // Shaders.
    let mut shader_parts: Vec<Vec<u8>> = Vec::new();
    let mut hashes = Vec::new();
    for (stage, bytes) in [(subobject::VS, VERTEX_SHADER), (subobject::PS, PIXEL_SHADER)] {
        let hash = *blake3::hash(bytes).as_bytes();
        hashes.push((stage, hash));
        let h = ShaderEntryHeader { hash, stage, len: bytes.len() as u32 };
        let mut e = Vec::new();
        e.extend_from_slice(&h.encode());
        e.extend_from_slice(bytes);
        e.extend(core::iter::repeat_n(0u8, h.padding()));
        shader_parts.push(e);
        b.totals.shaders += 1;
        b.totals.shader_bytes += bytes.len() as u64;
    }
    let parts: Vec<&[u8]> = shader_parts.iter().map(Vec::as_slice).collect();
    b.chunk(ChunkKind::Shaders, 0, &parts)?;

    // Epoch 0: the whole mapped memory. Page 0x10 has three vertices, page 0x11 a descriptor record,
    // page 0x12 (the render target) and page 0x13 (constants) are zero and so not stored.
    let vertices = |shift: f32| -> Vec<u8> {
        let v = [-0.5 + shift, -0.5, 0.0, 0.5 + shift, -0.5, 0.0, shift, 0.5, 0.0];
        let mut piece = Vec::new();
        for f in v {
            piece.extend_from_slice(&f.to_le_bytes());
        }
        piece.resize(PIECE_BYTES, 0);
        piece
    };
    let constants_addr = BASE + 0x30000;
    let record = ViewRecord::Constant { address: constants_addr, size: 256 }.encode().expect("fits");
    let mut heap_piece: Vec<u8> = record.iter().flat_map(|w| w.to_le_bytes()).collect();
    heap_piece.resize(PIECE_BYTES, 0);
    let page_entry = |page: u32, data: &[u8]| -> Vec<u8> {
        let mut e = PageEntryHeader { page, mask: 1, flags: 0 }.encode().to_vec();
        e.extend_from_slice(data);
        e
    };
    let e0 = page_entry(0x10, &vertices(0.0));
    let e1 = page_entry(0x11, &heap_piece);
    b.chunk(ChunkKind::Pages, 0, &[&e0, &e1])?;
    b.totals.snapshot_pages += 2;
    b.totals.page_bytes += 2 * PIECE_BYTES as u64;

    // The first timeline chunk: objects, memory, the start marker.
    let mut t = Recs::default();
    let mut objects = 0u64;
    let mut created = |t: &mut Recs, o: ObjectId, c: &dyn Fn(&mut Recs, ObjectId)| {
        c(t, o);
        objects += 1;
    };
    created(&mut t, queue, &|t, o| t.push(o, &CreateQueue { kind: 0, priority: 0, flags: 0, nodes: 0, pipe: 0, queue: 0, extended: 0 }));
    created(&mut t, allocator, &|t, o| t.push(o, &CreateAllocator { kind: 0 }));
    created(&mut t, fence, &|t, o| t.push(o, &CreateFence { initial: 0, flags: 0, address: 0 }));
    created(&mut t, root, &|t, o| t.push(o, &CreateRootSignature { blob: Blob::Typed(b"tessera synthetic root signature") }));
    let res = |how: u32, dimension: u32, width: u64, height: u32, format: u32, layout: u32, flags: u32, address: u64, size: u64| CreateResource {
        how,
        dimension,
        alignment: 0x10000,
        width,
        height,
        depth_or_array_size: 1,
        mip_levels: 1,
        format,
        sample_count: 1,
        sample_quality: 0,
        layout,
        flags,
        heap_kind: 1,
        cpu_pages: 0,
        pool: 0,
        heap_flags: 0,
        initial_state: 0,
        heap: ObjectId::NULL,
        heap_offset: 0,
        address,
        size,
        clear_present: 0,
        clear: [0; 5],
    };
    created(&mut t, vbuf, &|t, o| t.push(o, &res(how::AT_ADDRESS, 1, 36, 1, 0, 0, 0, BASE, 0x10000)));
    created(&mut t, target, &|t, o| t.push(o, &res(how::AT_ADDRESS, 3, 64, 64, 28, 1, 1, BASE + 0x20000, 0x4000)));
    created(&mut t, views, &|t, o| {
        t.push(o, &CreateDescriptorHeap { kind: 0, count: 8, flags: 1, nodes: 0, slot_bytes: 32, placed: 1, start: BASE + 0x10000 })
    });
    created(&mut t, rtvs, &|t, o| {
        t.push(o, &CreateDescriptorHeap { kind: 2, count: 1, flags: 0, nodes: 0, slot_bytes: 128, placed: 0, start: 0x7000_0000_0000 })
    });
    let shaders: Vec<ShaderRef> = hashes.iter().map(|(stage, hash)| ShaderRef { stage: *stage, hash: *hash }).collect();
    let subs = [
        Subobject { kind: subobject::TOPOLOGY, data: Blob::Typed(&[3, 0, 0, 0]) },
        Subobject { kind: subobject::SAMPLE_MASK, data: Blob::Typed(&[0xff; 4]) },
    ];
    created(&mut t, pipeline, &|t, o| {
        t.push(o, &CreatePipeline { kind: PIPELINE_STREAM, root_signature: root, shaders: Items::Typed(&shaders), subobjects: Subobjects::Typed(&subs) })
    });
    created(&mut t, list_a, &|t, o| t.push(o, &CreateList { kind: 0, allocator, pipeline }));
    created(&mut t, list_b, &|t, o| t.push(o, &CreateList { kind: 0, allocator, pipeline }));
    b.totals.objects += objects;
    // One table entry and one shape, so that the view records of a real trace have somewhere to point.
    t.push(
        ObjectId::NULL,
        &DefineView { index: 0, generation: 1, kind: view_kind::SHADER, resource: target, counter: ObjectId::NULL, has_desc: 0, payload: Words32::Typed(&[]) },
    );
    t.push(ObjectId::NULL, &DefineShape { shape: 0, unordered: 0, resource_desc: [0; 14], rest: [0; 14] });
    // Memory: one placeholder range, four pages, one alias of the descriptor heap page.
    t.push(ObjectId::NULL, &Reserve { address: BASE, size: 0x40000, kind: ReserveKind::Physical as u32, first_page_id: 0 });
    t.push(ObjectId::NULL, &AllocPages { first_page: 0x10, count: 4 });
    t.push(ObjectId::NULL, &MapPages { address: BASE, pages: Words32::Typed(&[0x10, 0x11, 0x12, 0x13]) });
    t.push(ObjectId::NULL, &MapAlias { to: BASE + 0x100000, from: BASE + 0x10000, len: 0x10000 });
    t.push(ObjectId::NULL, &MemSync { epoch: 0, chunks: 1 });
    t.push(ObjectId::NULL, &CaptureStart { clock_origin_ns: 1_000_000, frames_requested: 3 });
    b.totals.memory_records += 5;
    b.records(0, &t, true)?;

    let rtv = RtvView { resource: target, described: 0, desc: [0; 6] };
    let viewport = [Viewport { x: 0.0, y: 0.0, width: 64.0, height: 64.0, min_depth: 0.0, max_depth: 1.0 }];
    let scissor = [Rect { left: 0, top: 0, right: 64, bottom: 64 }];
    let mut vb = [VertexBufferView::default(); MAX_VERTEX_BUFFERS];
    vb[0] = VertexBufferView { address: BASE, size: 36, stride: 12 };
    let barriers_in = [ResourceBarrierDesc { kind: 0, flags: 0, a: target, b: 0xffff_ffff, before: 0, after: 4 }];
    let barriers_out = [ResourceBarrierDesc { kind: 0, flags: 0, a: target, b: 0xffff_ffff, before: 4, after: 0 }];
    let constants = [0x3f80_0000u32, 0, 0, 0x3f80_0000];

    let mut ts = 2_000_000u64;
    let mut draws = 0u64;
    let mut recs_made = 0u64;
    for frame in 1..=3u32 {
        // Recording A: the full path. Recording B: a short list that draws again.
        let rec_a = 2 * frame - 1;
        let rec_b = 2 * frame;
        let mut a = Recs::default();
        a.push(list_a, &Reset { allocator, pipeline });
        a.push(list_a, &SetGraphicsRootSignature { root_signature: root });
        a.push(list_a, &ResourceBarrier { barriers: Items::Typed(&barriers_in) });
        a.push(list_a, &OMSetRenderTargets { count: 1, depth_present: 0, present_mask: 1, views: Items::Typed(&[rtv]) });
        a.push(list_a, &ClearRenderTargetView { color: [0.0, 0.0, 0.25 * frame as f32, 1.0], view: rtv, rects: Items::Typed(&[]) });
        a.push(list_a, &RSSetViewports { viewports: Items::Typed(&viewport) });
        a.push(list_a, &RSSetScissorRects { rects: Items::Typed(&scissor) });
        a.push(list_a, &IASetPrimitiveTopology { topology: 4 });
        a.push(list_a, &SetPipelineState { pipeline });
        a.push(list_a, &IASetVertexBuffers { start_slot: 0, count: 1, views: vb });
        a.push(list_a, &SetDescriptorHeaps { count: 1, heaps: [views, ObjectId::NULL] });
        a.push(list_a, &SetGraphicsRootDescriptorTable { slot: 0, handle: BASE + 0x10000 });
        a.push(list_a, &SetGraphicsRoot32BitConstants { slot: 1, offset: 0, values: Words32::Typed(&constants) });
        a.push(list_a, &DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 });
        a.push(list_a, &ResourceBarrier { barriers: Items::Typed(&barriers_out) });
        a.push(list_a, &Close {});
        draws += 1;
        b.records(rec_a, &a, false)?;

        let mut l = Recs::default();
        l.push(list_b, &Reset { allocator, pipeline });
        l.push(list_b, &SetGraphicsRoot32BitConstant { slot: 1, value: frame, offset: 0 });
        l.push(list_b, &DrawInstanced { vertex_count_per_instance: 3, instance_count: 2, start_vertex: 0, start_instance: 0 });
        l.push(list_b, &Close {});
        draws += 1;
        b.records(rec_b, &l, false)?;
        recs_made += 2;
        b.totals.recordings += 2;

        // Page data that changed between submissions goes in an epoch of its own, before the timeline
        // chunk that applies it.
        let mut t = Recs::default();
        if frame >= 2 {
            let epoch = frame - 1;
            let (page, data) = if frame == 2 {
                (0x10u32, vertices(0.25))
            } else {
                let mut c = Vec::new();
                for f in [1.0f32, 0.5, 0.25, 1.0] {
                    c.extend_from_slice(&f.to_le_bytes());
                }
                c.resize(PIECE_BYTES, 0);
                (0x13u32, c)
            };
            let e = page_entry(page, &data);
            b.chunk(ChunkKind::Pages, epoch, &[&e])?;
            b.totals.delta_pages += 1;
            b.totals.page_bytes += PIECE_BYTES as u64;
            t.push(ObjectId::NULL, &MemSync { epoch, chunks: 1 });
            b.totals.memory_records += 1;
            ts += 1000;
            t.push(queue, &Wait { timestamp: ts, fence, value: u64::from(frame) - 1 });
        }
        ts += 16_000;
        let ids = [rec_a, rec_b];
        t.push(queue, &Execute { timestamp: ts, token: u64::from(frame), flags: 0, recordings: Words32::Typed(&ids) });
        b.totals.executes += 1;
        ts += 1000;
        t.push(queue, &Signal { timestamp: ts, fence, value: u64::from(frame) });
        ts += 1000;
        let planes = [Plane { token: u64::from(frame), resource: target, resource_count: 1 }];
        t.push(queue, &Present { timestamp: ts, planes: Items::Typed(&planes) });
        b.totals.frames += 1;
        if frame == 3 {
            t.push(ObjectId::NULL, &CaptureEnd {});
        }
        b.records(0, &t, true)?;
    }
    b.totals.draws = draws;
    let _ = (recs_made, Opcode::Close);

    // The index.
    b.totals.chunks = b.index.len() as u64;
    let mut payload = std::vec![0u8; index_payload_bytes(b.index.len())];
    assert!(encode_index(&b.totals, &b.index, &mut payload));
    b.w.header_mut().draws = draws;
    b.w.header_mut().frames = 3;
    b.w.finish(&payload)?;
    Ok(b.w.into_sink())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader::VecSink;
    use crate::scan::scan;

    fn make() -> Vec<u8> {
        match write_synthetic(VecSink::default()) {
            Ok(s) => s.0,
            Err(e) => match e {},
        }
    }

    #[test]
    fn the_synthetic_trace_is_clean_and_counted() {
        let bytes = make();
        let s = scan(bytes.as_slice()).expect("header reads");
        assert!(s.is_clean(), "{:?}", s.problems);
        assert_eq!(s.stats.frames.len(), 4, "frame 0 and three frames");
        assert_eq!(s.stats.draws(), 6);
        assert_eq!(s.stats.recordings, 6);
        assert_eq!(s.stats.shaders, 2);
        assert_eq!(s.stats.objects_by_kind.iter().sum::<u64>(), 11);
        assert_eq!(s.stats.snapshot_pages, 2);
        assert_eq!(s.stats.delta_pages, 2);
        assert_eq!(s.stats.epochs, 3);
        assert_eq!(s.header.frames, 3);
        for f in &s.stats.frames[1..] {
            assert_eq!((f.executes, f.recordings, f.draws), (1, 2, 2));
        }
        assert_eq!(s.stats.frames[0].executes, 0);
    }

    #[test]
    fn a_flipped_byte_is_found_with_its_offset() {
        let mut bytes = make();
        let clean = scan(bytes.as_slice()).unwrap();
        // Damage the payload of the third chunk.
        let at = clean.directory[2].offset as usize + 40 + 3;
        bytes[at] ^= 0x10;
        let s = scan(bytes.as_slice()).unwrap();
        assert!(!s.is_clean());
        assert_eq!(s.problems[0].offset, clean.directory[2].offset);
        assert!(std::format!("{}", s.problems[0]).contains("checksum"));
    }

    #[test]
    fn a_truncated_file_is_reported() {
        let bytes = make();
        let s = scan(&bytes[..bytes.len() - 100]).unwrap();
        assert!(!s.is_clean());
    }

    #[test]
    fn a_chunk_out_of_order_is_reported() {
        let mut bytes = make();
        // Change a sequence number in the second chunk header; the header checksum catches it.
        let clean = scan(bytes.as_slice()).unwrap();
        let at = clean.directory[1].offset as usize + 8;
        bytes[at] = 9;
        let s = scan(bytes.as_slice()).unwrap();
        assert!(!s.is_clean());
    }

    #[test]
    fn a_trace_from_a_newer_writer_is_refused_or_read_by_its_own_rules() {
        let mut bytes = make();
        let mut h = TraceHeader::decode(&bytes).unwrap();
        h.version = 7;
        h.min_reader = 7;
        bytes[..96].copy_from_slice(&h.encode());
        let e = scan(bytes.as_slice()).unwrap_err();
        assert!(std::format!("{e}").contains("needs a reader of version 7"));
        // The same file from a newer writer that stays compatible is read.
        h.min_reader = 1;
        bytes[..96].copy_from_slice(&h.encode());
        assert!(scan(bytes.as_slice()).unwrap().is_clean());
    }

    #[test]
    fn unknown_optional_chunks_are_skipped_and_required_ones_refused() {
        use crate::writer::TraceWriter;
        let mut w = TraceWriter::new(VecSink::default(), TraceHeader::new()).unwrap();
        let info = CaptureInfo { recorder_version: 0, address_bits: 40, title_hash: [0; 32], frames_requested: 0, flags: 0, reserved: [0; 2] };
        w.write_chunk(ChunkKind::Info, 0, 0, &[&info.encode()]).unwrap();
        w.write_stored(99, 0, crate::chunk::CHUNK_OPTIONAL, 0, 4, &[b"abcd"]).unwrap();
        let ok = w.into_sink().0;
        let s = scan(ok.as_slice()).unwrap();
        assert!(s.problems.iter().all(|p| std::format!("{p}").contains("Index") || std::format!("{p}").contains("CaptureStart")));
        let mut w = TraceWriter::new(VecSink::default(), TraceHeader::new()).unwrap();
        w.write_chunk(ChunkKind::Info, 0, 0, &[&info.encode()]).unwrap();
        w.write_stored(99, 0, 0, 0, 4, &[b"abcd"]).unwrap();
        let bad = w.into_sink().0;
        let s = scan(bad.as_slice()).unwrap();
        assert!(s.problems.iter().any(|p| std::format!("{p}").contains("newer reader")));
    }
}
