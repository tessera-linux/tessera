//! Synthetic scenes: traces made of our own data, each with the picture a correct replay must give.
//!
//! The scenes use the programs of [`crate::testkit`]. Their vertex data sits in pool pages that the
//! trace maps at scattered addresses, the vertex shader finds it through a descriptor heap record, and
//! the pixel shader takes its colour from root constants, so a wrong page table, a wrong descriptor, a
//! wrong push constant or a wrong order of work changes the picture.
//!
//! | Scene | What it exercises |
//! |---|---|
//! | `triangle` | one pipeline, one vertex buffer, three frames, colour from user data, a page change between frames, two lists a frame |
//! | `grid` | 6,000 indexed draws a frame over 64 pipelines, vertex and index data on scattered pages, per-draw constants and tables, 1,000 view records of which 200 change a frame, 5 frames, about 48,000 list records a frame |
//! | `aliased` | one page shown at two addresses, a page change seen through both, then a remap of one address |
//! | `compute` | a dispatch writes the buffer a later draw reads, with a barrier between |
//!
//! Expected pictures come from a small CPU rasteriser written for the scene (edge functions, pixel
//! centres, no edge touches a centre) and from rectangles on pixel boundaries.
//!
//! The record counts of the Index chunk and the header are filled by writing the scene twice: the first
//! pass is scanned and its counts are put into the second.

use tessera_proto::calls::*;
use tessera_proto::chunk::{CaptureInfo, ChunkKind, IndexEntry, ShaderEntryHeader, Totals, encode_index, index_payload_bytes};
use tessera_proto::create::*;
use tessera_proto::memory::*;
use tessera_proto::object::{ObjectId, ObjectKind};
use tessera_proto::pack::{Blob, Items, Words32};
use tessera_proto::queue::{Execute, Plane, Present, Signal};
use tessera_proto::reader::VecSink;
use tessera_proto::record::{OpClass, Opcode, RecordWriter};
use tessera_proto::scan::scan;
use tessera_proto::trace::{FLAG_SNAPSHOT_COMPLETE, TraceHeader};
use tessera_proto::views::{CaptureEnd, CaptureStart, DefineView, ViewRecord, view_kind};
use tessera_proto::writer::TraceWriter;

/// Where the scenes' memory starts: 4 GiB, as the title's does.
pub const BASE: u64 = 0x1_0000_0000;

/// The names of the scenes.
pub const SCENES: [&str; 4] = ["triangle", "grid", "aliased", "compute"];

/// The picture a frame must show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// RGBA8, row by row, top row first.
    pub rgba: Vec<u8>,
}

impl ExpectedFrame {
    fn new(width: u32, height: u32, clear: [f32; 4]) -> ExpectedFrame {
        let px = [to8(clear[0]), to8(clear[1]), to8(clear[2]), to8(clear[3])];
        ExpectedFrame { width, height, rgba: px.iter().copied().cycle().take((width * height * 4) as usize).collect() }
    }

    fn put(&mut self, x: u32, y: u32, c: [f32; 4]) {
        let at = ((y * self.width + x) * 4) as usize;
        self.rgba[at..at + 4].copy_from_slice(&[to8(c[0]), to8(c[1]), to8(c[2]), to8(c[3])]);
    }

    /// Fills the pixels whose centres lie inside the rectangle `[x0, x1) x [y0, y1)` (pixel units).
    fn rect(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, c: [f32; 4]) {
        let (xa, xb) = ((x0.floor().max(0.0)) as u32, (x1.ceil().max(0.0) as u32).min(self.width));
        let (ya, yb) = ((y0.floor().max(0.0)) as u32, (y1.ceil().max(0.0) as u32).min(self.height));
        for y in ya..yb {
            for x in xa..xb {
                let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                if cx >= x0 && cx < x1 && cy >= y0 && cy < y1 {
                    self.put(x, y, c);
                }
            }
        }
    }

    /// Fills the pixels whose centres lie inside the triangle (pixel units). Panics when a centre lies
    /// on an edge: the fill rule would then decide and the scene must not depend on it.
    fn triangle(&mut self, v: [(f64, f64); 3], c: [f32; 4]) {
        let edge = |a: (f64, f64), b: (f64, f64), p: (f64, f64)| (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        for y in 0..self.height {
            for x in 0..self.width {
                let p = (f64::from(x) + 0.5, f64::from(y) + 0.5);
                let w = [edge(v[0], v[1], p), edge(v[1], v[2], p), edge(v[2], v[0], p)];
                assert!(w.iter().all(|e| e.abs() > 1e-6), "a pixel centre lies on an edge at ({x}, {y})");
                if w.iter().all(|e| *e > 0.0) || w.iter().all(|e| *e < 0.0) {
                    self.put(x, y, c);
                }
            }
        }
    }
}

fn to8(v: f32) -> u8 {
    (v * 255.0).round().clamp(0.0, 255.0) as u8
}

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
        w.push_call(object, call).unwrap_or_else(|e| panic!("record of {:?} fits: {e:?}", C::OPCODE));
        self.words.extend_from_slice(w.as_words());
        self.count += 1;
    }

    fn bytes(&self) -> Vec<u8> {
        self.words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
}

type Writer = TraceWriter<VecSink>;

struct Builder {
    w: Writer,
    index: Vec<IndexEntry>,
    next_recording: u32,
}

impl Builder {
    fn chunk(&mut self, kind: ChunkKind, tag: u32, parts: &[&[u8]]) {
        let pos = match self.w.write_chunk(kind, tag, 0, parts) {
            Ok(p) => p,
            Err(e) => match e {},
        };
        self.index.push(pos.index_entry());
    }

    fn timeline(&mut self, r: &Recs) {
        self.chunk(ChunkKind::Records, 0, &[&r.bytes()]);
    }

    fn recording(&mut self, r: &Recs) -> u32 {
        let tag = self.next_recording;
        self.next_recording += 1;
        self.chunk(ChunkKind::Records, tag, &[&r.bytes()]);
        tag
    }

    fn pages(&mut self, epoch: u32, entries: &[Vec<u8>]) {
        let parts: Vec<&[u8]> = entries.iter().map(Vec::as_slice).collect();
        self.chunk(ChunkKind::Pages, epoch, &parts);
    }

    fn shaders(&mut self, list: &[(u32, Vec<u8>)]) {
        let mut parts: Vec<Vec<u8>> = Vec::new();
        for (stage, bytes) in list {
            let h = ShaderEntryHeader { hash: *blake3::hash(bytes).as_bytes(), stage: *stage, len: bytes.len() as u32 };
            let mut e = h.encode().to_vec();
            e.extend_from_slice(bytes);
            e.extend(std::iter::repeat_n(0u8, h.padding()));
            parts.push(e);
        }
        let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
        self.chunk(ChunkKind::Shaders, 0, &refs);
    }
}

/// The 64 KiB pages of a scene as the CPU wrote them, to make Pages chunks from.
#[derive(Default)]
struct PageModel {
    pages: std::collections::BTreeMap<u32, Vec<u8>>,
}

impl PageModel {
    fn write(&mut self, page: u32, offset: usize, data: &[u8]) {
        let p = self.pages.entry(page).or_insert_with(|| vec![0; 65536]);
        p[offset..offset + data.len()].copy_from_slice(data);
    }

    /// Page entries for every non-zero piece of `pages`, or of the pieces in `only`.
    fn entries(&self, pages: &[u32], only: Option<&std::collections::BTreeMap<u32, u16>>) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for &pg in pages {
            let Some(data) = self.pages.get(&pg) else { continue };
            let mut mask = 0u16;
            for k in 0..16 {
                let piece = &data[k * PIECE_BYTES..(k + 1) * PIECE_BYTES];
                let want = only.map_or_else(|| piece.iter().any(|&b| b != 0), |m| m.get(&pg).is_some_and(|mm| mm >> k & 1 != 0));
                if want {
                    mask |= 1 << k;
                }
            }
            if mask == 0 {
                continue;
            }
            let mut e = PageEntryHeader { page: pg, mask, flags: 0 }.encode().to_vec();
            for k in 0..16 {
                if mask >> k & 1 != 0 {
                    e.extend_from_slice(&data[k * PIECE_BYTES..(k + 1) * PIECE_BYTES]);
                }
            }
            out.push(e);
        }
        out
    }
}

fn f32s(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn words_of(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn resource(how: u32, dimension: u32, width: u64, height: u32, format: u32, flags: u32, address: u64) -> CreateResource {
    CreateResource {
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
        layout: if dimension == 1 { 0 } else { 1 },
        flags,
        heap_kind: 1,
        cpu_pages: 0,
        pool: 0,
        heap_flags: 0,
        initial_state: 0,
        heap: ObjectId::NULL,
        heap_offset: 0,
        address,
        size: 0,
        clear_present: 0,
        clear: [0; 5],
    }
}

/// Description words of a raw buffer shader view in the host's `D3D12_SHADER_RESOURCE_VIEW_DESC` layout
/// (checked against a recorded trace): format, dimension, mapping, padding, first element (two words),
/// element count, stride, flags (raw), padding.
fn raw_view(first_element: u64, elements: u32) -> [u32; 10] {
    [39, 1, 0x1688, 0, first_element as u32, (first_element >> 32) as u32, elements, 0, 1, 0]
}

/// The same for an unordered access view (`D3D12_UNORDERED_ACCESS_VIEW_DESC`): format, dimension, first
/// element (two words), element count, stride, counter offset (two words), flags (raw), padding.
fn raw_uav(first_element: u64, elements: u32) -> [u32; 10] {
    [39, 1, first_element as u32, (first_element >> 32) as u32, elements, 0, 0, 0, 1, 0]
}

fn define_view<'a>(index: u32, kind: u32, resource: ObjectId, payload: &'a [u32]) -> DefineView<'a> {
    DefineView { index, generation: 1, kind, resource, counter: ObjectId::NULL, has_desc: 1, payload: Words32::Typed(payload) }
}

fn token(index: u32) -> Vec<u8> {
    let w = ViewRecord::Entry { index, generation: 1 }.encode().expect("fits");
    words_of(&w)
}

/// The blend description of 328 bytes: `variant` picks identity settings that differ in bytes.
fn blend_bytes(variant: u32) -> Vec<u8> {
    let mut b = vec![0u8; 328];
    let enable = variant & 1;
    for t in 0..8 {
        let at = 8 + 40 * t;
        let w = [enable, 0, 2, 1, 1, 2, 1, 1, 0xf]; // enable, logic enable, src ONE, dst ZERO, ADD, src a ONE, dst a ZERO, ADD, logic op
        for (i, v) in w.iter().enumerate() {
            b[at + 4 * i..at + 4 * i + 4].copy_from_slice(&(if i == 8 { 0 } else { *v }).to_le_bytes());
        }
        b[at + 36] = 0xf;
    }
    b
}

fn raster_bytes(variant: u32) -> Vec<u8> {
    // fill solid, cull none, front clockwise, depth bias, clamp, slope, depth clip, ...
    let w = [3u32, 1, 0, 0, 0, ((variant >> 1) & 3) as f32 as u32, 1, 0, 0, 0, 0];
    let mut v = words_of(&w);
    // The slope bias is a float: the table above holds its bit pattern.
    v[20..24].copy_from_slice(&(((variant >> 1) & 3) as f32).to_bits().to_le_bytes());
    v
}

fn depth_stencil_bytes() -> Vec<u8> {
    let mut b = vec![0u8; 52];
    b[8..12].copy_from_slice(&2u32.to_le_bytes());
    b[16] = 0xff;
    b[17] = 0xff;
    for f in 0..2 {
        for (i, v) in [1u32, 1, 1, 8].iter().enumerate() {
            b[20 + 16 * f + 4 * i..24 + 16 * f + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
    }
    b
}

fn rt_formats_bytes() -> Vec<u8> {
    words_of(&[28, 0, 0, 0, 0, 0, 0, 0, 1])
}

struct Shaders {
    vs: [u8; 32],
    ps: [u8; 32],
    cs: [u8; 32],
}

fn write_shaders(b: &mut Builder) -> Shaders {
    let vs = crate::testkit::container_for("vs_fetch");
    let ps = crate::testkit::container_for("ps_colour");
    let cs = crate::testkit::container_for("cs_quad");
    let s = Shaders { vs: *blake3::hash(&vs).as_bytes(), ps: *blake3::hash(&ps).as_bytes(), cs: *blake3::hash(&cs).as_bytes() };
    b.shaders(&[(subobject::VS, vs), (subobject::PS, ps), (subobject::CS, cs)]);
    s
}

fn graphics_pipeline(t: &mut Recs, pid: ObjectId, root: ObjectId, sh: &Shaders, variant: u32) {
    let shaders = [ShaderRef { stage: subobject::VS, hash: sh.vs }, ShaderRef { stage: subobject::PS, hash: sh.ps }];
    let topo = words_of(&[3]);
    let rt = rt_formats_bytes();
    let blend = blend_bytes(variant);
    let raster = raster_bytes(variant);
    let ds = depth_stencil_bytes();
    let subs = [
        Subobject { kind: subobject::TOPOLOGY, data: Blob::Typed(&topo) },
        Subobject { kind: subobject::RENDER_TARGETS, data: Blob::Typed(&rt) },
        Subobject { kind: subobject::BLEND, data: Blob::Typed(&blend) },
        Subobject { kind: subobject::RASTERIZER, data: Blob::Typed(&raster) },
        Subobject { kind: subobject::DEPTH_STENCIL, data: Blob::Typed(&ds) },
        Subobject { kind: subobject::SAMPLE_MASK, data: Blob::Typed(&[0xff; 4]) },
    ];
    t.push(pid, &CreatePipeline { kind: PIPELINE_STREAM, root_signature: root, shaders: Items::Typed(&shaders), subobjects: Subobjects::Typed(&subs) });
}

fn compute_pipeline(t: &mut Recs, pid: ObjectId, root: ObjectId, sh: &Shaders) {
    let shaders = [ShaderRef { stage: subobject::CS, hash: sh.cs }];
    t.push(pid, &CreatePipeline { kind: PIPELINE_COMPUTE, root_signature: root, shaders: Items::Typed(&shaders), subobjects: Subobjects::Typed(&[]) });
}

fn rtv(target: ObjectId) -> RtvView {
    RtvView { resource: target, described: 0, desc: [0; 6] }
}

/// The work every graphics list starts with.
#[allow(clippy::too_many_arguments)]
fn gfx_setup(r: &mut Recs, list: ObjectId, alloc: ObjectId, pipeline: ObjectId, root: ObjectId, target: ObjectId, w: u32, h: u32, heap: ObjectId, strip: bool) {
    r.push(list, &Reset { allocator: alloc, pipeline });
    r.push(list, &SetGraphicsRootSignature { root_signature: root });
    r.push(list, &OMSetRenderTargets { count: 1, depth_present: 0, present_mask: 1, views: Items::Typed(&[rtv(target)]) });
    r.push(list, &RSSetViewports { viewports: Items::Typed(&[Viewport { x: 0.0, y: 0.0, width: w as f32, height: h as f32, min_depth: 0.0, max_depth: 1.0 }]) });
    r.push(list, &RSSetScissorRects { rects: Items::Typed(&[Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 }]) });
    r.push(list, &IASetPrimitiveTopology { topology: if strip { 5 } else { 4 } });
    r.push(list, &SetDescriptorHeaps { count: 1, heaps: [heap, ObjectId::NULL] });
}

fn clear(r: &mut Recs, list: ObjectId, target: ObjectId, c: [f32; 4]) {
    r.push(list, &ClearRenderTargetView { color: c, view: rtv(target), rects: Items::Typed(&[]) });
}

fn consts(r: &mut Recs, list: ObjectId, slot: u32, v: [f32; 4]) {
    let w = [v[0].to_bits(), v[1].to_bits(), v[2].to_bits(), v[3].to_bits()];
    r.push(list, &SetGraphicsRoot32BitConstants { slot, offset: 0, values: Words32::Typed(&w) });
}

fn common_objects(t: &mut Recs, queue: ObjectId, alloc: ObjectId, root: ObjectId, lists: u32) {
    t.push(queue, &CreateQueue { kind: 0, priority: 0, flags: 0, nodes: 0, pipe: 0, queue: 0, extended: 0 });
    t.push(alloc, &CreateAllocator { kind: 0 });
    t.push(id(ObjectKind::Fence, 1), &CreateFence { initial: 0, flags: 0, address: 0 });
    t.push(root, &CreateRootSignature { blob: Blob::Typed(b"tessera synthetic root signature: 0 four constants, 1 table, 2 four constants") });
    for l in 1..=lists {
        t.push(id(ObjectKind::List, l), &CreateList { kind: 0, allocator: alloc, pipeline: ObjectId::NULL });
    }
}

fn info_chunk(b: &mut Builder, frames: u32) {
    let info = CaptureInfo { recorder_version: 0, address_bits: 40, title_hash: [0; 32], frames_requested: frames, flags: 1, reserved: [0; 2] };
    b.chunk(ChunkKind::Info, 0, &[&info.encode()]);
}

/// A pseudo-random order of `n` values, always the same.
fn shuffled(n: usize, seed: u64) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    let mut s = seed;
    for i in (1..n).rev() {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        v.swap(i, ((s >> 33) as usize) % (i + 1));
    }
    v
}

#[allow(clippy::too_many_arguments)]
fn submit_frame(b: &mut Builder, t: &mut Recs, queue: ObjectId, fence: ObjectId, target: ObjectId, frame: u32, last: bool, rec_ids: &[u32]) {
    let ts = 1_000_000 * u64::from(frame);
    t.push(queue, &Execute { timestamp: ts, token: u64::from(frame), flags: 0, recordings: Words32::Typed(rec_ids) });
    t.push(queue, &Signal { timestamp: ts + 1000, fence, value: u64::from(frame) });
    let planes = [Plane { token: u64::from(frame), resource: target, resource_count: 1 }];
    t.push(queue, &Present { timestamp: ts + 2000, planes: Items::Typed(&planes) });
    if last {
        t.push(ObjectId::NULL, &CaptureEnd {});
    }
    b.timeline(t);
}

/// Scene `triangle`: 64 x 64, three frames, two lists a frame.
fn triangle(b: &mut Builder) -> Vec<ExpectedFrame> {
    const W: u32 = 64;
    let (queue, alloc, fence, root) = (id(ObjectKind::Queue, 1), id(ObjectKind::Allocator, 1), id(ObjectKind::Fence, 1), id(ObjectKind::RootSignature, 1));
    let (pipe, target, vbuf, heap) = (id(ObjectKind::Pipeline, 1), id(ObjectKind::Resource, 1), id(ObjectKind::Resource, 2), id(ObjectKind::DescriptorHeap, 1));
    let (la, lb) = (id(ObjectKind::List, 1), id(ObjectKind::List, 2));
    info_chunk(b, 3);
    let sh = write_shaders(b);
    // Pixel coordinates of the triangle in each frame; the vertex buffer holds them as NDC.
    let tri = |dx: f64| [(8.25 + dx, 52.25), (55.75 - 8.0 + dx, 52.25), (32.25 + dx, 8.75)];
    let ndc = |v: [(f64, f64); 3]| -> Vec<f32> { v.iter().flat_map(|&(x, y)| [(x / 32.0 - 1.0) as f32, (1.0 - y / 32.0) as f32, 0.0]).collect() };
    let mut model = PageModel::default();
    model.write(0x10, 0, &f32s(&ndc(tri(0.0))));
    model.write(0x11, 0, &token(0));
    b.pages(0, &model.entries(&[0x10, 0x11], None));

    let mut t = Recs::default();
    common_objects(&mut t, queue, alloc, root, 2);
    t.push(target, &resource(how::AT_ADDRESS, 3, u64::from(W), W, 28, 1, BASE + 0x20000));
    t.push(vbuf, &resource(how::AT_ADDRESS, 1, 36, 1, 0, 0, BASE));
    t.push(heap, &CreateDescriptorHeap { kind: 0, count: 8, flags: 1, nodes: 0, slot_bytes: 32, placed: 1, start: BASE + 0x10000 });
    graphics_pipeline(&mut t, pipe, root, &sh, 0);
    let view = raw_view(0, 9);
    t.push(ObjectId::NULL, &define_view(0, view_kind::SHADER, vbuf, &view));
    t.push(ObjectId::NULL, &Reserve { address: BASE, size: 0x20000, kind: ReserveKind::Physical as u32, first_page_id: 0 });
    t.push(ObjectId::NULL, &AllocPages { first_page: 0x10, count: 2 });
    t.push(ObjectId::NULL, &MapPages { address: BASE, pages: Words32::Typed(&[0x10, 0x11]) });
    t.push(ObjectId::NULL, &MemSync { epoch: 0, chunks: 1 });
    t.push(ObjectId::NULL, &CaptureStart { clock_origin_ns: 0, frames_requested: 3 });
    b.timeline(&t);

    let mut expected = Vec::new();
    let colours = [[1.0f32, 0.2, 0.2, 1.0], [0.2, 0.6, 0.2, 1.0], [0.2, 0.2, 0.8, 1.0]];
    let colours_b = [[0.8f32, 0.8, 0.2, 1.0], [0.2, 0.8, 0.8, 1.0], [0.8, 0.2, 0.8, 1.0]];
    for frame in 1..=3u32 {
        let k = (frame - 1) as usize;
        let shift = if frame >= 2 { 3.0 } else { 0.0 };
        let clear_c = [0.0, 0.0, 0.2 * frame as f32, 1.0];
        let mut vb = [VertexBufferView::default(); MAX_VERTEX_BUFFERS];
        vb[0] = VertexBufferView { address: BASE, size: 36, stride: 12 };
        let mut a = Recs::default();
        gfx_setup(&mut a, la, alloc, pipe, root, target, W, W, heap, false);
        clear(&mut a, la, target, clear_c);
        a.push(la, &SetPipelineState { pipeline: pipe });
        a.push(la, &IASetVertexBuffers { start_slot: 0, count: 1, views: vb });
        a.push(la, &SetGraphicsRootDescriptorTable { slot: 1, handle: BASE + 0x10000 });
        consts(&mut a, la, 2, [1.0, 1.0, 0.0, 0.0]);
        consts(&mut a, la, 0, colours[k]);
        a.push(la, &DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 });
        a.push(la, &Close {});
        let ra = b.recording(&a);
        // The second list draws the same buffer again, moved 4 pixels (0.125 of NDC) to the left.
        let mut l = Recs::default();
        gfx_setup(&mut l, lb, alloc, pipe, root, target, W, W, heap, false);
        l.push(lb, &SetPipelineState { pipeline: pipe });
        l.push(lb, &SetGraphicsRootDescriptorTable { slot: 1, handle: BASE + 0x10000 });
        consts(&mut l, lb, 2, [1.0, 1.0, -0.125, 0.0]);
        consts(&mut l, lb, 0, colours_b[k]);
        l.push(lb, &DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 });
        l.push(lb, &Close {});
        let rb = b.recording(&l);

        let mut t = Recs::default();
        if frame >= 2 {
            let mut m2 = PageModel::default();
            m2.write(0x10, 0, &f32s(&ndc(tri(shift))));
            b.pages(frame - 1, &m2.entries(&[0x10], None));
            t.push(ObjectId::NULL, &MemSync { epoch: frame - 1, chunks: 1 });
        }
        submit_frame(b, &mut t, queue, fence, target, frame, frame == 3, &[ra, rb]);

        let mut e = ExpectedFrame::new(W, W, clear_c);
        e.triangle(tri(shift), colours[k]);
        let moved: Vec<(f64, f64)> = tri(shift).iter().map(|&(x, y)| (x - 4.0, y)).collect();
        e.triangle([moved[0], moved[1], moved[2]], colours_b[k]);
        expected.push(e);
    }
    expected
}

/// Scene `aliased`: 32 x 32, one page at two addresses, a change seen through both, a remap.
fn aliased(b: &mut Builder) -> Vec<ExpectedFrame> {
    const W: u32 = 32;
    let (queue, alloc, fence, root) = (id(ObjectKind::Queue, 1), id(ObjectKind::Allocator, 1), id(ObjectKind::Fence, 1), id(ObjectKind::RootSignature, 1));
    let (pipe, target, ra_res, rb_res, heap) = (id(ObjectKind::Pipeline, 1), id(ObjectKind::Resource, 1), id(ObjectKind::Resource, 2), id(ObjectKind::Resource, 3), id(ObjectKind::DescriptorHeap, 1));
    let list = id(ObjectKind::List, 1);
    info_chunk(b, 3);
    let sh = write_shaders(b);
    let (addr_a, addr_b, addr_heap) = (BASE + 0x10000, BASE + 0x80000, BASE);
    let quad = |x0: f64, y0: f64, x1: f64, y1: f64| -> Vec<u8> {
        let p = |x: f64, y: f64| [(x / 16.0 - 1.0) as f32, (1.0 - y / 16.0) as f32, 0.0];
        let mut v = Vec::new();
        for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
            v.extend(p(x, y));
        }
        f32s(&v)
    };
    let (q1, q2, q3) = ((2.0, 2.0, 10.0, 10.0), (4.0, 4.0, 8.0, 12.0), (14.0, 14.0, 22.0, 22.0));
    let mut model = PageModel::default();
    model.write(0x10, 0, &quad(q1.0, q1.1, q1.2, q1.3));
    model.write(0x11, 0, &quad(q3.0, q3.1, q3.2, q3.3));
    let mut heap_page = Vec::new();
    heap_page.extend(token(0));
    heap_page.extend([0u8; 20]);
    heap_page.extend(token(1));
    model.write(0x12, 0, &heap_page);
    b.pages(0, &model.entries(&[0x10, 0x11, 0x12], None));

    let mut t = Recs::default();
    common_objects(&mut t, queue, alloc, root, 1);
    t.push(target, &resource(how::AT_ADDRESS, 3, u64::from(W), W, 28, 1, BASE + 0x40000));
    t.push(ra_res, &resource(how::AT_ADDRESS, 1, 48, 1, 0, 0, addr_a));
    t.push(rb_res, &resource(how::AT_ADDRESS, 1, 48, 1, 0, 0, addr_b));
    t.push(heap, &CreateDescriptorHeap { kind: 0, count: 8, flags: 1, nodes: 0, slot_bytes: 32, placed: 1, start: addr_heap });
    graphics_pipeline(&mut t, pipe, root, &sh, 0);
    let view = raw_view(0, 12);
    t.push(ObjectId::NULL, &define_view(0, view_kind::SHADER, ra_res, &view));
    t.push(ObjectId::NULL, &define_view(1, view_kind::SHADER, rb_res, &view));
    t.push(ObjectId::NULL, &Reserve { address: BASE, size: 0x90000, kind: ReserveKind::Physical as u32, first_page_id: 0 });
    t.push(ObjectId::NULL, &AllocPages { first_page: 0x10, count: 3 });
    t.push(ObjectId::NULL, &MapPages { address: addr_heap, pages: Words32::Typed(&[0x12]) });
    t.push(ObjectId::NULL, &MapPages { address: addr_a, pages: Words32::Typed(&[0x10]) });
    t.push(ObjectId::NULL, &MapAlias { to: addr_b, from: addr_a, len: 0x10000 });
    t.push(ObjectId::NULL, &MemSync { epoch: 0, chunks: 1 });
    t.push(ObjectId::NULL, &CaptureStart { clock_origin_ns: 0, frames_requested: 3 });
    b.timeline(&t);

    let mut expected = Vec::new();
    let (red, green) = ([1.0f32, 0.2, 0.2, 1.0], [0.2f32, 0.8, 0.2, 1.0]);
    for frame in 1..=3u32 {
        let clear_c = [0.2, 0.2, 0.2, 1.0];
        let mut a = Recs::default();
        gfx_setup(&mut a, list, alloc, pipe, root, target, W, W, heap, true);
        clear(&mut a, list, target, clear_c);
        a.push(list, &SetPipelineState { pipeline: pipe });
        a.push(list, &SetGraphicsRootDescriptorTable { slot: 1, handle: addr_heap });
        consts(&mut a, list, 2, [1.0, 1.0, 0.0, 0.0]);
        consts(&mut a, list, 0, red);
        a.push(list, &DrawInstanced { vertex_count_per_instance: 4, instance_count: 1, start_vertex: 0, start_instance: 0 });
        a.push(list, &SetGraphicsRootDescriptorTable { slot: 1, handle: addr_heap + 32 });
        consts(&mut a, list, 2, [1.0, 1.0, 0.5, 0.0]);
        consts(&mut a, list, 0, green);
        a.push(list, &DrawInstanced { vertex_count_per_instance: 4, instance_count: 1, start_vertex: 0, start_instance: 0 });
        a.push(list, &Close {});
        let rec = b.recording(&a);

        let mut t = Recs::default();
        match frame {
            2 => {
                let mut m2 = PageModel::default();
                m2.write(0x10, 0, &quad(q2.0, q2.1, q2.2, q2.3));
                b.pages(1, &m2.entries(&[0x10], None));
                t.push(ObjectId::NULL, &MemSync { epoch: 1, chunks: 1 });
            }
            3 => {
                // Address A now shows the other page; B still shows the first.
                t.push(ObjectId::NULL, &MapPages { address: addr_a, pages: Words32::Typed(&[0x11]) });
            }
            _ => {}
        }
        submit_frame(b, &mut t, queue, fence, target, frame, frame == 3, &[rec]);

        let mut e = ExpectedFrame::new(W, W, clear_c);
        let (qa, qb) = match frame {
            1 => (q1, q1),
            2 => (q2, q2),
            _ => (q3, q2),
        };
        e.rect(qa.0, qa.1, qa.2, qa.3, red);
        e.rect(qb.0 + 8.0, qb.1, qb.2 + 8.0, qb.3, green);
        expected.push(e);
    }
    expected
}

/// Scene `compute`: 32 x 32, a dispatch writes the quad the draw reads.
fn compute(b: &mut Builder) -> Vec<ExpectedFrame> {
    const W: u32 = 32;
    let (queue, alloc, fence, root) = (id(ObjectKind::Queue, 1), id(ObjectKind::Allocator, 1), id(ObjectKind::Fence, 1), id(ObjectKind::RootSignature, 1));
    let (gpipe, cpipe, target, buf, heap) = (id(ObjectKind::Pipeline, 1), id(ObjectKind::Pipeline, 2), id(ObjectKind::Resource, 1), id(ObjectKind::Resource, 2), id(ObjectKind::DescriptorHeap, 1));
    let list = id(ObjectKind::List, 1);
    info_chunk(b, 3);
    let sh = write_shaders(b);
    let mut model = PageModel::default();
    let mut heap_page = token(0);
    heap_page.extend([0u8; 20]);
    heap_page.extend(token(1));
    model.write(0x11, 0, &heap_page);
    b.pages(0, &model.entries(&[0x11], None));

    let mut t = Recs::default();
    common_objects(&mut t, queue, alloc, root, 1);
    t.push(target, &resource(how::AT_ADDRESS, 3, u64::from(W), W, 28, 1, BASE + 0x40000));
    t.push(buf, &resource(how::AT_ADDRESS, 1, 48, 1, 0, 4, BASE));
    t.push(heap, &CreateDescriptorHeap { kind: 0, count: 8, flags: 1, nodes: 0, slot_bytes: 32, placed: 1, start: BASE + 0x10000 });
    graphics_pipeline(&mut t, gpipe, root, &sh, 0);
    compute_pipeline(&mut t, cpipe, root, &sh);
    let view = raw_view(0, 12);
    let uav = raw_uav(0, 12);
    t.push(ObjectId::NULL, &define_view(0, view_kind::UNORDERED, buf, &uav));
    t.push(ObjectId::NULL, &define_view(1, view_kind::SHADER, buf, &view));
    t.push(ObjectId::NULL, &Reserve { address: BASE, size: 0x20000, kind: ReserveKind::Physical as u32, first_page_id: 0 });
    t.push(ObjectId::NULL, &AllocPages { first_page: 0x10, count: 2 });
    t.push(ObjectId::NULL, &MapPages { address: BASE, pages: Words32::Typed(&[0x10, 0x11]) });
    t.push(ObjectId::NULL, &MemSync { epoch: 0, chunks: 1 });
    t.push(ObjectId::NULL, &CaptureStart { clock_origin_ns: 0, frames_requested: 3 });
    b.timeline(&t);

    let mut expected = Vec::new();
    let params = [(0.5f32, -0.25f32, -0.25f32), (0.25, -0.125, -0.125), (0.75, -0.375, -0.375)];
    let colours = [[1.0f32, 0.2, 0.2, 1.0], [0.2, 0.8, 0.2, 1.0], [0.2, 0.4, 0.8, 1.0]];
    for frame in 1..=3u32 {
        let (a, bb, c) = params[(frame - 1) as usize];
        let clear_c = [0.0, 0.0, 0.0, 1.0];
        let mut r = Recs::default();
        r.push(list, &Reset { allocator: alloc, pipeline: cpipe });
        r.push(list, &SetComputeRootSignature { root_signature: root });
        r.push(list, &SetDescriptorHeaps { count: 1, heaps: [heap, ObjectId::NULL] });
        r.push(list, &SetComputeRootDescriptorTable { slot: 1, handle: BASE + 0x10000 });
        r.push(list, &SetComputeRoot32BitConstants { slot: 0, offset: 0, values: Words32::Typed(&[a.to_bits(), bb.to_bits(), c.to_bits(), 0]) });
        r.push(list, &SetPipelineState { pipeline: cpipe });
        r.push(list, &Dispatch { x: 1, y: 1, z: 1 });
        let uav = [ResourceBarrierDesc { kind: 2, flags: 0, a: buf, b: 0, before: 0, after: 0 }];
        r.push(list, &ResourceBarrier { barriers: Items::Typed(&uav) });
        r.push(list, &SetGraphicsRootSignature { root_signature: root });
        r.push(list, &OMSetRenderTargets { count: 1, depth_present: 0, present_mask: 1, views: Items::Typed(&[rtv(target)]) });
        clear(&mut r, list, target, clear_c);
        r.push(list, &RSSetViewports { viewports: Items::Typed(&[Viewport { x: 0.0, y: 0.0, width: W as f32, height: W as f32, min_depth: 0.0, max_depth: 1.0 }]) });
        r.push(list, &IASetPrimitiveTopology { topology: 5 });
        r.push(list, &SetPipelineState { pipeline: gpipe });
        r.push(list, &SetGraphicsRootDescriptorTable { slot: 1, handle: BASE + 0x10000 + 32 });
        consts(&mut r, list, 2, [1.0, 1.0, 0.0, 0.0]);
        consts(&mut r, list, 0, colours[(frame - 1) as usize]);
        r.push(list, &DrawInstanced { vertex_count_per_instance: 4, instance_count: 1, start_vertex: 0, start_instance: 0 });
        r.push(list, &Close {});
        let rec = b.recording(&r);
        let mut t = Recs::default();
        submit_frame(b, &mut t, queue, fence, target, frame, frame == 3, &[rec]);

        let mut e = ExpectedFrame::new(W, W, clear_c);
        let (x0, x1) = (f64::from(bb + 1.0) * 16.0, f64::from(bb + a + 1.0) * 16.0);
        let (y0, y1) = (f64::from(1.0 - (c + a)) * 16.0, f64::from(1.0 - c) * 16.0);
        e.rect(x0, y0, x1, y1, colours[(frame - 1) as usize]);
        expected.push(e);
    }
    expected
}

const GRID_W: u32 = 640;
const GRID_H: u32 = 600;
const GRID_CELL: u32 = 8;
const GRID_COLS: u32 = 80;
const GRID_DRAWS: u32 = 6000;
const GRID_PIPES: u32 = 64;
const GRID_VIEWS: u32 = 1000;
const GRID_FRAMES: u32 = 5;
const GRID_LISTS: u32 = 4;
const GRID_MESH_PAGES: u32 = 200;
const GRID_IB_COPIES: u32 = 64;
const GRID_HEAP: u64 = BASE + 0x1_0000;
const GRID_VB: u64 = BASE + 0x100_0000;
const GRID_IB: u64 = BASE + 0x400_0000;

/// Where mesh `s` lives in copy `copy` (0 or 1): scattered over 200 pages.
fn grid_mesh_address(s: u32, copy: u32) -> u64 {
    GRID_VB + u64::from(copy * GRID_MESH_PAGES + s % GRID_MESH_PAGES) * 0x10000 + u64::from(s / GRID_MESH_PAGES) * 48
}

/// Scene `grid`: 640 x 600, 6,000 indexed draws a frame, 5 frames.
fn grid(b: &mut Builder) -> Vec<ExpectedFrame> {
    let (queue, alloc, fence, root) = (id(ObjectKind::Queue, 1), id(ObjectKind::Allocator, 1), id(ObjectKind::Fence, 1), id(ObjectKind::RootSignature, 1));
    let (target, vbuf, heap) = (id(ObjectKind::Resource, 1), id(ObjectKind::Resource, 2), id(ObjectKind::DescriptorHeap, 1));
    let pipe = |i: u32| id(ObjectKind::Pipeline, 1 + i);
    let list = |i: u32| id(ObjectKind::List, 1 + i);
    info_chunk(b, GRID_FRAMES);
    let sh = write_shaders(b);

    // Page ids: heap 0x100, vertex copies 0x200 .. 0x200 + 400, index copies 0x400 .. 0x400 + 64.
    let vb_pages: Vec<u32> = (0..2 * GRID_MESH_PAGES).map(|i| 0x200 + i).collect();
    let ib_pages: Vec<u32> = (0..GRID_IB_COPIES).map(|i| 0x400 + i).collect();
    let quad: Vec<u8> = f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0]);
    let indices: Vec<u8> = [0u16, 1, 2, 2, 1, 3].iter().flat_map(|i| i.to_le_bytes()).collect();
    // The page id shown at address slot `n` is `ids[order[n]]`: the pages are shuffled over the addresses.
    let order = shuffled(vb_pages.len(), 7);
    let ib_order = shuffled(ib_pages.len(), 11);
    let mut model = PageModel::default();
    for s in 0..GRID_VIEWS {
        for copy in 0..2 {
            let a = grid_mesh_address(s, copy);
            let slot = ((a - GRID_VB) / 0x10000) as usize;
            model.write(vb_pages[order[slot]], ((a - GRID_VB) % 0x10000) as usize, &quad);
        }
    }
    for slot in 0..ib_pages.len() {
        model.write(ib_pages[ib_order[slot]], 0, &indices);
    }
    // Heap: 1,000 tokens of 32 bytes, slot s names table entry s.
    let heap_page_id = 0x100u32;
    for s in 0..GRID_VIEWS {
        model.write(heap_page_id, s as usize * 32, &token(s));
    }
    let mut epoch0 = model.entries(&[heap_page_id], None);
    epoch0.extend(model.entries(&vb_pages, None));
    epoch0.extend(model.entries(&ib_pages, None));
    b.pages(0, &epoch0);

    let mut t = Recs::default();
    common_objects(&mut t, queue, alloc, root, GRID_LISTS);
    t.push(target, &resource(how::AT_ADDRESS, 3, u64::from(GRID_W), GRID_H, 28, 1, BASE + 0x2_0000));
    t.push(vbuf, &resource(how::AT_ADDRESS, 1, u64::from(2 * GRID_MESH_PAGES) * 0x10000, 1, 0, 0, GRID_VB));
    t.push(heap, &CreateDescriptorHeap { kind: 0, count: GRID_VIEWS, flags: 1, nodes: 0, slot_bytes: 32, placed: 1, start: GRID_HEAP });
    for i in 0..GRID_PIPES {
        graphics_pipeline(&mut t, pipe(i), root, &sh, i);
    }
    // Table entries 0..1000 view mesh copy 0.
    let mut views: Vec<[u32; 10]> = Vec::new();
    for s in 0..GRID_VIEWS {
        views.push(raw_view((grid_mesh_address(s, 0) - GRID_VB) / 4, 12));
    }
    for s in 0..GRID_VIEWS {
        t.push(ObjectId::NULL, &define_view(s, view_kind::SHADER, vbuf, &views[s as usize]));
    }
    t.push(ObjectId::NULL, &Reserve { address: BASE, size: 0x4100_0000, kind: ReserveKind::Physical as u32, first_page_id: 0 });
    t.push(ObjectId::NULL, &AllocPages { first_page: heap_page_id, count: 1 });
    t.push(ObjectId::NULL, &AllocPages { first_page: 0x200, count: 2 * GRID_MESH_PAGES });
    t.push(ObjectId::NULL, &AllocPages { first_page: 0x400, count: GRID_IB_COPIES });
    t.push(ObjectId::NULL, &MapPages { address: GRID_HEAP, pages: Words32::Typed(&[heap_page_id]) });
    // Vertex pages and index pages are shown at their addresses in a scattered order.
    let entries: Vec<ScatterEntry> = (0..vb_pages.len()).map(|slot| ScatterEntry { address: GRID_VB + slot as u64 * 0x10000, page: vb_pages[order[slot]] }).collect();
    // `order` permutes the ids, so the model must follow: page id vb_pages[order[slot]] shows at slot.
    t.push(ObjectId::NULL, &MapScatter { entries: Items::Typed(&entries) });
    let ib_entries: Vec<ScatterEntry> = (0..ib_pages.len()).map(|slot| ScatterEntry { address: GRID_IB + slot as u64 * 0x10000, page: ib_pages[ib_order[slot]] }).collect();
    t.push(ObjectId::NULL, &MapScatter { entries: Items::Typed(&ib_entries) });
    t.push(ObjectId::NULL, &MemSync { epoch: 0, chunks: 1 });
    t.push(ObjectId::NULL, &CaptureStart { clock_origin_ns: 0, frames_requested: GRID_FRAMES });
    b.timeline(&t);

    let mut expected = Vec::new();
    let (sx, sy) = (2.0 * GRID_CELL as f32 / GRID_W as f32, 2.0 * GRID_CELL as f32 / GRID_H as f32);
    let level = [0.0f32, 0.2, 0.4, 0.6, 0.8];
    let mut next_entry = GRID_VIEWS;
    for frame in 1..=GRID_FRAMES {
        let clear_c = [0.4, 0.4, 0.4, 1.0];
        let mut ids = Vec::new();
        let mut e = ExpectedFrame::new(GRID_W, GRID_H, clear_c);
        let per = GRID_DRAWS / GRID_LISTS;
        for li in 0..GRID_LISTS {
            let l = list(li);
            let mut r = Recs::default();
            gfx_setup(&mut r, l, alloc, pipe(0), root, target, GRID_W, GRID_H, heap, false);
            if li == 0 {
                clear(&mut r, l, target, clear_c);
                let transition = [ResourceBarrierDesc { kind: 0, flags: 0, a: target, b: 0xffff_ffff, before: 0, after: 4 }];
                r.push(l, &ResourceBarrier { barriers: Items::Typed(&transition) });
            }
            for k in 0..per {
                let d = li * per + k;
                let (cx, cy) = (d % GRID_COLS, d / GRID_COLS);
                let colour = [level[((cx + frame) % 5) as usize], level[(cy % 5) as usize], level[((cx + cy + frame) % 5) as usize], 1.0];
                let ox = -1.0 + 2.0 * (cx * GRID_CELL) as f32 / GRID_W as f32;
                let oy = 1.0 - 2.0 * ((cy + 1) * GRID_CELL) as f32 / GRID_H as f32;
                let s = d % GRID_VIEWS;
                r.push(l, &SetPipelineState { pipeline: pipe(d % GRID_PIPES) });
                consts(&mut r, l, 2, [sx, sy, ox, oy]);
                consts(&mut r, l, 0, colour);
                r.push(l, &SetGraphicsRootDescriptorTable { slot: 1, handle: GRID_HEAP + u64::from(s) * 32 });
                r.push(l, &IASetIndexBuffer { present: 1, address: GRID_IB + u64::from(d % GRID_IB_COPIES) * 0x10000, size: 12, format: 57 });
                let mut vb = [VertexBufferView::default(); MAX_VERTEX_BUFFERS];
                vb[0] = VertexBufferView { address: grid_mesh_address(s, 0), size: 48, stride: 12 };
                r.push(l, &IASetVertexBuffers { start_slot: 0, count: 1, views: vb });
                r.push(l, &RSSetScissorRects { rects: Items::Typed(&[Rect { left: 0, top: 0, right: GRID_W as i32, bottom: GRID_H as i32 }]) });
                r.push(l, &DrawIndexedInstanced { index_count_per_instance: 6, instance_count: 1, start_index: 0, base_vertex: 0, start_instance: 0 });
                let (px, py) = (f64::from(cx * GRID_CELL), f64::from(cy * GRID_CELL));
                e.rect(px, py, px + f64::from(GRID_CELL), py + f64::from(GRID_CELL), colour);
            }
            r.push(l, &Close {});
            ids.push(b.recording(&r));
        }
        let mut t = Recs::default();
        if frame >= 2 {
            // 200 view records now name the second copy of their mesh: new table entries and new tokens.
            let first = ((frame - 2) * 200) % GRID_VIEWS;
            let mut touched = std::collections::BTreeMap::new();
            let mut new_views: Vec<(u32, [u32; 10])> = Vec::new();
            for j in 0..200 {
                let s = (first + j) % GRID_VIEWS;
                let entry = next_entry;
                next_entry += 1;
                new_views.push((entry, raw_view((grid_mesh_address(s, 1) - GRID_VB) / 4, 12)));
                model.write(heap_page_id, s as usize * 32, &token(entry));
                *touched.entry(heap_page_id).or_insert(0u16) |= 1 << ((s as usize * 32) / PIECE_BYTES);
            }
            for (entry, v) in &new_views {
                t.push(ObjectId::NULL, &define_view(*entry, view_kind::SHADER, vbuf, v));
            }
            b.pages(frame - 1, &model.entries(&[heap_page_id], Some(&touched)));
            t.push(ObjectId::NULL, &MemSync { epoch: frame - 1, chunks: 1 });
        }
        submit_frame(b, &mut t, queue, fence, target, frame, frame == GRID_FRAMES, &ids);
        expected.push(e);
    }
    expected
}

/// Why a scene could not be made.
#[derive(Debug, thiserror::Error)]
pub enum SceneError {
    /// The name is not one of [`SCENES`].
    #[error("no scene called {0:?}; the scenes are {SCENES:?}")]
    Unknown(String),
    /// The scene's own trace does not check clean (a bug in the scene).
    #[error("the scene trace does not check clean: {0}")]
    Unclean(String),
}

fn build(name: &str, totals: &Totals, draws: u64, frames: u64) -> Result<(Vec<u8>, Vec<ExpectedFrame>), SceneError> {
    let mut header = TraceHeader::new();
    header.flags |= FLAG_SNAPSHOT_COMPLETE;
    let w = match TraceWriter::new(VecSink::default(), header) {
        Ok(w) => w,
        Err(e) => match e {},
    };
    let mut b = Builder { w, index: Vec::new(), next_recording: 1 };
    let expected = match name {
        "triangle" => triangle(&mut b),
        "grid" => grid(&mut b),
        "aliased" => aliased(&mut b),
        "compute" => compute(&mut b),
        other => return Err(SceneError::Unknown(other.to_string())),
    };
    let mut totals = *totals;
    totals.chunks = b.index.len() as u64;
    let mut payload = vec![0u8; index_payload_bytes(b.index.len())];
    assert!(encode_index(&totals, &b.index, &mut payload));
    b.w.header_mut().draws = draws;
    b.w.header_mut().frames = frames;
    header_frames(&mut b, frames);
    if let Err(e) = b.w.finish(&payload) {
        match e {}
    }
    Ok((b.w.into_sink().0, expected))
}

fn header_frames(b: &mut Builder, frames: u64) {
    b.w.header_mut().frames_requested = frames as u32;
}

/// The trace bytes of scene `name` and the picture of each of its frames.
pub fn scene(name: &str) -> Result<(Vec<u8>, Vec<ExpectedFrame>), SceneError> {
    let (first, expected) = build(name, &Totals::default(), 0, 0)?;
    let s = scan(first.as_slice()).map_err(|e| SceneError::Unclean(e.to_string()))?;
    let st = &s.stats;
    let totals = Totals {
        chunks: 0,
        timeline_records: st.timeline_records,
        list_records: st.list_records,
        recordings: st.recordings,
        draws: st.draws(),
        dispatches: st.dispatches(),
        frames: st.count(Opcode::Present),
        executes: st.count(Opcode::Execute),
        objects: st.objects_by_kind.iter().sum(),
        shaders: st.shaders,
        shader_bytes: st.shader_bytes,
        snapshot_pages: st.snapshot_pages,
        delta_pages: st.delta_pages,
        page_bytes: st.snapshot_bytes + st.delta_bytes,
        memory_records: Opcode::ALL.iter().filter(|o| o.class() == OpClass::Memory).map(|o| st.count(*o)).sum(),
        reserved: 0,
    };
    let (bytes, expected2) = build(name, &totals, st.draws(), st.count(Opcode::Present))?;
    debug_assert_eq!(expected, expected2);
    let check = scan(bytes.as_slice()).map_err(|e| SceneError::Unclean(e.to_string()))?;
    if !check.is_clean() {
        return Err(SceneError::Unclean(format!("{:?}", check.problems.iter().take(3).map(|p| p.to_string()).collect::<Vec<_>>())));
    }
    Ok((bytes, expected2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scene_checks_clean_and_has_pictures() {
        for name in SCENES {
            let (bytes, frames) = scene(name).unwrap_or_else(|e| panic!("{name}: {e}"));
            let s = scan(bytes.as_slice()).unwrap();
            assert!(s.is_clean(), "{name}: {:?}", s.problems.iter().take(3).map(|p| p.to_string()).collect::<Vec<_>>());
            assert_eq!(frames.len() as u64, s.stats.count(Opcode::Present), "{name}");
            for f in &frames {
                assert_eq!(f.rgba.len(), (f.width * f.height * 4) as usize);
            }
        }
    }

    #[test]
    fn grid_has_about_fifty_thousand_list_calls_a_frame() {
        let (bytes, frames) = scene("grid").unwrap();
        let s = scan(bytes.as_slice()).unwrap();
        assert_eq!(frames.len(), 5);
        assert_eq!(s.stats.draws(), 5 * 6000);
        let per_frame = s.stats.list_records / 5;
        assert!((47_000..=53_000).contains(&per_frame), "{per_frame} list records a frame");
    }

    #[test]
    fn unknown_scene_is_an_error() {
        assert!(matches!(scene("nope"), Err(SceneError::Unknown(_))));
    }
}
