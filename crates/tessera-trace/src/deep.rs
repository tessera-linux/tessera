//! What a trace holds beyond counts: opcode histogram of list records, pipeline kinds, resource kinds,
//! view kinds and what the damage list says. One pass over the Records chunks.
//!
//! A file that is cut short is read up to the cut; [`Deep::cut`] says where and why. Nothing here
//! prints memory or shader bytes: only counts, sizes, formats, opcodes and hashes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use tessera_proto::any::AnyCall;
use tessera_proto::chunk::ChunkKind;
use tessera_proto::create::{PIPELINE_COMPUTE, PIPELINE_GRAPHICS_HEAD, PIPELINE_STREAM, how, subobject};
use tessera_proto::object::ObjectId;
use tessera_proto::reader::{Reader, payload_words};
use tessera_proto::record::{OpClass, Opcode, RecordReader};
use tessera_proto::views::view_kind;
use tessera_proto::memory::{PRIVATE_PAGE_BIT, PageEntries, PageEntryHeader, ReserveKind};
use tessera_proto::PAGE_SIZE;

/// Name of a DXGI format number as the console numbers it (the same numbers as DXGI_FORMAT).
pub fn format_name(f: u32) -> String {
    let n = match f {
        0 => "UNKNOWN",
        1 => "R32G32B32A32_TYPELESS",
        2 => "R32G32B32A32_FLOAT",
        3 => "R32G32B32A32_UINT",
        4 => "R32G32B32A32_SINT",
        5 => "R32G32B32_TYPELESS",
        6 => "R32G32B32_FLOAT",
        7 => "R32G32B32_UINT",
        8 => "R32G32B32_SINT",
        9 => "R16G16B16A16_TYPELESS",
        10 => "R16G16B16A16_FLOAT",
        11 => "R16G16B16A16_UNORM",
        12 => "R16G16B16A16_UINT",
        13 => "R16G16B16A16_SNORM",
        14 => "R16G16B16A16_SINT",
        15 => "R32G32_TYPELESS",
        16 => "R32G32_FLOAT",
        17 => "R32G32_UINT",
        18 => "R32G32_SINT",
        19 => "R32G8X24_TYPELESS",
        20 => "D32_FLOAT_S8X24_UINT",
        21 => "R32_FLOAT_X8X24_TYPELESS",
        22 => "X32_TYPELESS_G8X24_UINT",
        23 => "R10G10B10A2_TYPELESS",
        24 => "R10G10B10A2_UNORM",
        25 => "R10G10B10A2_UINT",
        26 => "R11G11B10_FLOAT",
        27 => "R8G8B8A8_TYPELESS",
        28 => "R8G8B8A8_UNORM",
        29 => "R8G8B8A8_UNORM_SRGB",
        30 => "R8G8B8A8_UINT",
        31 => "R8G8B8A8_SNORM",
        32 => "R8G8B8A8_SINT",
        33 => "R16G16_TYPELESS",
        34 => "R16G16_FLOAT",
        35 => "R16G16_UNORM",
        36 => "R16G16_UINT",
        37 => "R16G16_SNORM",
        38 => "R16G16_SINT",
        39 => "R32_TYPELESS",
        40 => "D32_FLOAT",
        41 => "R32_FLOAT",
        42 => "R32_UINT",
        43 => "R32_SINT",
        44 => "R24G8_TYPELESS",
        45 => "D24_UNORM_S8_UINT",
        46 => "R24_UNORM_X8_TYPELESS",
        47 => "X24_TYPELESS_G8_UINT",
        48 => "R8G8_TYPELESS",
        49 => "R8G8_UNORM",
        50 => "R8G8_UINT",
        51 => "R8G8_SNORM",
        52 => "R8G8_SINT",
        53 => "R16_TYPELESS",
        54 => "R16_FLOAT",
        55 => "D16_UNORM",
        56 => "R16_UNORM",
        57 => "R16_UINT",
        58 => "R16_SNORM",
        59 => "R16_SINT",
        60 => "R8_TYPELESS",
        61 => "R8_UNORM",
        62 => "R8_UINT",
        63 => "R8_SNORM",
        64 => "R8_SINT",
        65 => "A8_UNORM",
        67 => "R8G8_B8G8_UNORM",
        70 => "BC1_TYPELESS",
        71 => "BC1_UNORM",
        72 => "BC1_UNORM_SRGB",
        73 => "BC2_TYPELESS",
        74 => "BC2_UNORM",
        75 => "BC2_UNORM_SRGB",
        76 => "BC3_TYPELESS",
        77 => "BC3_UNORM",
        78 => "BC3_UNORM_SRGB",
        79 => "BC4_TYPELESS",
        80 => "BC4_UNORM",
        81 => "BC4_SNORM",
        82 => "BC5_TYPELESS",
        83 => "BC5_UNORM",
        84 => "BC5_SNORM",
        85 => "B5G6R5_UNORM",
        86 => "B5G5R5A1_UNORM",
        87 => "B8G8R8A8_UNORM",
        88 => "B8G8R8X8_UNORM",
        90 => "B8G8R8A8_TYPELESS",
        91 => "B8G8R8A8_UNORM_SRGB",
        94 => "BC6H_TYPELESS",
        95 => "BC6H_UF16",
        96 => "BC6H_SF16",
        97 => "BC7_TYPELESS",
        98 => "BC7_UNORM",
        99 => "BC7_UNORM_SRGB",
        _ => return format!("format#{f}"),
    };
    n.to_string()
}

/// Name of a stage number.
pub fn stage_name(s: u32) -> &'static str {
    match s {
        subobject::VS => "VS",
        subobject::PS => "PS",
        subobject::DS => "DS",
        subobject::HS => "HS",
        subobject::GS => "GS",
        subobject::CS => "CS",
        subobject::AS => "AS",
        subobject::MS => "MS",
        _ => "?",
    }
}

/// Name of a pipeline subobject kind number.
pub fn subobject_name(k: u32) -> String {
    match k {
        subobject::BLEND => "BLEND".into(),
        subobject::SAMPLE_MASK => "SAMPLE_MASK".into(),
        subobject::RASTERIZER => "RASTERIZER".into(),
        subobject::DEPTH_STENCIL => "DEPTH_STENCIL".into(),
        subobject::INPUT_LAYOUT => "INPUT_LAYOUT".into(),
        subobject::STRIP_CUT => "STRIP_CUT".into(),
        subobject::TOPOLOGY => "TOPOLOGY".into(),
        subobject::RENDER_TARGETS => "RENDER_TARGETS".into(),
        subobject::DEPTH_FORMAT => "DEPTH_FORMAT".into(),
        subobject::SAMPLE_DESC => "SAMPLE_DESC".into(),
        subobject::DEPTH_STENCIL1 => "DEPTH_STENCIL1".into(),
        subobject::UNPARSED_TAIL => "UNPARSED_TAIL".into(),
        other => format!("kind{other}"),
    }
}

/// Resource tallies for one format.
#[derive(Clone, Copy, Debug, Default)]
pub struct FormatTally {
    /// Resources.
    pub count: u64,
    /// Bytes the recorder reported for them (`size`).
    pub bytes: u64,
}

/// Everything the second pass found.
#[derive(Default)]
pub struct Deep {
    /// Why the chunk stream ended early, if it did.
    pub cut: Option<String>,
    /// List records by opcode.
    pub list_hist: BTreeMap<&'static str, u64>,
    /// Pipelines by `(creation kind, stage set)`.
    pub pipeline_kinds: BTreeMap<(&'static str, String), u64>,
    /// Distinct shader sets (the hashes of one pipeline) by stage set.
    pub distinct_sets: BTreeMap<String, BTreeSet<Vec<[u8; 32]>>>,
    /// Distinct shader hashes in pipeline definitions.
    pub hashes_in_pipelines: BTreeSet<[u8; 32]>,
    /// Pipeline subobject kinds: count and distinct byte lengths.
    pub subobjects: BTreeMap<u32, (u64, BTreeMap<usize, u64>)>,
    /// Distinct whole pipeline states (subobjects, shaders removed) by stage set, for the cache ratio.
    pub distinct_states: BTreeSet<Vec<u8>>,
    /// Resources by (dimension, how).
    pub resource_kinds: BTreeMap<(u32, u32), FormatTally>,
    /// Texture resources by format.
    pub texture_formats: BTreeMap<u32, FormatTally>,
    /// Texture resources by (layout field, flags bit 0 = render target?).
    pub texture_layouts: BTreeMap<u32, u64>,
    /// Resource flags seen.
    pub resource_flags: BTreeMap<u32, u64>,
    /// Texture dimensions: (width, height) histogram of the largest few.
    pub texture_sizes: BTreeMap<(u64, u32), u64>,
    /// Resources with a zero address.
    pub resources_without_address: u64,
    /// Resources by id (dimension) for the view pass.
    pub resource_dim: HashMap<ObjectId, u32>,
    /// Resources by id: (dimension, width, height, depth or array size, mips, format).
    pub resource_info: HashMap<ObjectId, (u32, u64, u32, u32, u32, u32)>,
    /// Layout checks against the recorded resources: name to (fit, did not fit).
    pub layout_checks: BTreeMap<&'static str, (u64, u64)>,
    /// DefineView content seen so far in the whole trace: (kind, resource, counter, has_desc, words).
    pub view_seen: HashSet<(u32, ObjectId, ObjectId, u32, Vec<u32>)>,
    /// DefineView content seen since the last Present.
    pub view_seen_frame: HashSet<(u32, ObjectId, ObjectId, u32, Vec<u32>)>,
    /// DefineView records in the whole trace, distinct over the whole trace.
    pub view_total_distinct: (u64, u64),
    /// Per Present window: (definitions, distinct within the window).
    pub view_frames: Vec<(u64, u64)>,
    /// DefineView by kind.
    pub view_kinds: BTreeMap<u32, u64>,
    /// DefineView of shader/unordered kind by (kind, resource is buffer?, view dimension word, has_desc).
    pub view_dims: BTreeMap<(u32, &'static str, u32, u32), u64>,
    /// Format words of SRV/UAV descriptions.
    pub view_formats: BTreeMap<u32, u64>,
    /// DefineShape by (unordered, resource dimension, view dimension).
    pub shape_dims: BTreeMap<(u32, u32, u32), u64>,
    /// DefineShape: distinct shape numbers.
    pub shapes: u64,
    /// Descriptor heaps by (kind, count, slot bytes, flags).
    pub heaps: Vec<(u32, u32, u32, u32)>,
    /// Command signatures: stride and the argument type words.
    pub signatures: Vec<(u32, Vec<u32>)>,
    /// Queues by list type.
    pub queues: Vec<u32>,
    /// Records outside list recordings.
    pub timeline_records: u64,
    /// `ExecuteIndirect` records by (signature, has count buffer, max count bucket).
    pub indirect_uses: BTreeMap<(u32, bool, u32), u64>,
    /// Draw-class records by opcode with the largest group counts seen: (records, largest x*y*z).
    pub dispatch_sizes: BTreeMap<&'static str, (u64, u64)>,
    /// Root signature binds: distinct root signature ids used by lists.
    pub root_signatures_bound: BTreeSet<u32>,
    /// Ids a creation record made.
    pub created: std::collections::HashSet<ObjectId>,
    /// Ids named by any record: first opcode that named them and how often.
    pub named: BTreeMap<ObjectId, (&'static str, u64)>,
    /// The title's page table at the end of the readable part, and what the snapshot holds.
    pub mem: MemAnalysis,
}

/// The page table as the memory records leave it, against the page data in the file.
#[derive(Default)]
pub struct MemAnalysis {
    /// Title slot (address / 64 KiB) to page id.
    pub slots: HashMap<u64, u32>,
    /// Ids allocated (AllocPages) or private-reserved, and not freed.
    pub allocated: std::collections::HashSet<u32>,
    /// Private ids reserved.
    pub private_ids: u64,
    /// Ids with an epoch 0 entry, and how many of those entries are ZERO-flagged or partial.
    pub snapshot_ids: std::collections::HashSet<u32>,
    /// Snapshot entries with the ZERO flag.
    pub snapshot_zero_entries: u64,
    /// Snapshot entries that name fewer than 16 pieces.
    pub snapshot_partial_entries: u64,
    /// Pieces stored in the snapshot.
    pub snapshot_pieces: u64,
    /// Ids with an entry in a later epoch.
    pub delta_ids: std::collections::HashSet<u32>,
    /// Page ids named by map records that no allocation made.
    pub maps_of_unallocated: u64,
    /// Mapping records applied (map, scatter, unmap, alias, release).
    pub map_ops: u64,
    /// Slots mapped at the `CaptureStart` record.
    pub slots_at_capture_start: Option<u64>,
}

fn creation_label(k: u32) -> &'static str {
    match k {
        PIPELINE_GRAPHICS_HEAD => "graphics-head",
        PIPELINE_COMPUTE => "compute",
        PIPELINE_STREAM => "stream",
        _ => "other",
    }
}

fn stage_set(stages: &[u32]) -> String {
    let order = [subobject::AS, subobject::MS, subobject::VS, subobject::HS, subobject::DS, subobject::GS, subobject::PS, subobject::CS];
    let names: Vec<&str> = order.iter().filter(|s| stages.contains(s)).map(|s| stage_name(*s)).collect();
    if names.is_empty() { "(none)".into() } else { names.join("+") }
}

/// Walks the Records chunks of `path`. A file that ends inside a chunk is read up to it.
pub fn analyze(path: &Path) -> Result<Deep, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut r = Reader::new(std::io::BufReader::with_capacity(1 << 20, f)).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut d = Deep::default();
    let mut payload = Vec::new();
    loop {
        let c = match r.next(&mut payload) {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                d.cut = Some(e.to_string());
                break;
            }
        };
        if c.kind() == Some(ChunkKind::Pages) && c.header.codec == 0 {
            for e in PageEntries::new(&payload).flatten() {
                let h = e.header;
                if c.header.tag == 0 {
                    d.mem.snapshot_ids.insert(h.page);
                    if h.flags & PageEntryHeader::ZERO != 0 {
                        d.mem.snapshot_zero_entries += 1;
                    }
                    if h.mask != 0xffff {
                        d.mem.snapshot_partial_entries += 1;
                    }
                    d.mem.snapshot_pieces += u64::from(h.mask.count_ones());
                } else {
                    d.mem.delta_ids.insert(h.page);
                }
            }
            continue;
        }
        if c.kind() != Some(ChunkKind::Records) || c.header.codec != 0 {
            continue;
        }
        let Some(words) = payload_words(&payload) else { continue };
        let timeline = c.header.tag == 0;
        for rec in RecordReader::new(&words) {
            let Ok(rec) = rec else { break };
            if rec.opcode.class() == OpClass::List {
                *d.list_hist.entry(rec.opcode.name()).or_default() += 1;
            } else {
                d.timeline_records += 1;
            }
            let Some(call) = AnyCall::decode(rec.opcode, rec.args) else { continue };
            if rec.opcode.class() == OpClass::Object && rec.opcode != Opcode::ReleaseObject {
                d.created.insert(rec.object());
            } else if !rec.object().is_null() {
                let e = d.named.entry(rec.object()).or_insert((rec.opcode.name(), 0));
                e.1 += 1;
            }
            let opname = rec.opcode.name();
            let mut named = Vec::new();
            call.objects(&mut |o| named.push(o));
            for o in named {
                if !o.is_null() && o != rec.object() {
                    let e = d.named.entry(o).or_insert((opname, 0));
                    e.1 += 1;
                }
            }
            match &call {
                AnyCall::ExecuteIndirect(e) => {
                    *d.indirect_uses.entry((e.signature.0, !e.count.is_null(), e.max_count)).or_default() += 1;
                }
                AnyCall::Dispatch(x) => {
                    let e = d.dispatch_sizes.entry("Dispatch").or_default();
                    e.0 += 1;
                    e.1 = e.1.max(u64::from(x.x) * u64::from(x.y) * u64::from(x.z));
                }
                AnyCall::DispatchX(x) => {
                    let e = d.dispatch_sizes.entry("DispatchX").or_default();
                    e.0 += 1;
                    e.1 = e.1.max(u64::from(x.x) * u64::from(x.y) * u64::from(x.z));
                }
                AnyCall::DispatchMesh(x) => {
                    let e = d.dispatch_sizes.entry("DispatchMesh").or_default();
                    e.0 += 1;
                    e.1 = e.1.max(u64::from(x.x) * u64::from(x.y) * u64::from(x.z));
                }
                AnyCall::SetGraphicsRootSignature(r) => {
                    d.root_signatures_bound.insert(r.root_signature.0);
                }
                AnyCall::SetComputeRootSignature(r) => {
                    d.root_signatures_bound.insert(r.root_signature.0);
                }
                _ => {}
            }
            if timeline {
                d.note(rec.opcode, rec.object(), &call);
                if rec.opcode.class() == OpClass::Memory {
                    d.mem.apply(&call);
                }
                if matches!(call, AnyCall::CaptureStart(_)) {
                    d.mem.slots_at_capture_start = Some(d.mem.slots.len() as u64);
                }
            }
        }
    }
    Ok(d)
}

impl Deep {
    fn note(&mut self, op: Opcode, id: ObjectId, call: &AnyCall<'_>) {
        match call {
            AnyCall::CreatePipeline(p) => {
                let stages: Vec<u32> = p.shaders.iter().map(|s| s.stage).collect();
                let set = stage_set(&stages);
                *self.pipeline_kinds.entry((creation_label(p.kind), set.clone())).or_default() += 1;
                let mut hashes: Vec<[u8; 32]> = p.shaders.iter().map(|s| s.hash).collect();
                for h in &hashes {
                    self.hashes_in_pipelines.insert(*h);
                }
                hashes.sort_unstable();
                self.distinct_sets.entry(set).or_default().insert(hashes);
                let mut state = Vec::new();
                for o in p.subobjects.iter().flatten() {
                    let e = self.subobjects.entry(o.kind).or_default();
                    e.0 += 1;
                    *e.1.entry(o.data.len()).or_default() += 1;
                    state.extend_from_slice(&o.kind.to_le_bytes());
                    state.extend(o.data.iter());
                }
                self.distinct_states.insert(state);
            }
            AnyCall::CreateResource(c) => {
                let e = self.resource_kinds.entry((c.dimension, c.how)).or_default();
                e.count += 1;
                let bytes = if c.dimension == 1 { c.width } else { c.size };
                e.bytes += bytes;
                *self.resource_flags.entry(c.flags).or_default() += 1;
                if c.address == 0 {
                    self.resources_without_address += 1;
                }
                if matches!(c.dimension, 2..=4) {
                    let t = self.texture_formats.entry(c.format).or_default();
                    t.count += 1;
                    t.bytes += c.size;
                    *self.texture_layouts.entry(c.layout).or_default() += 1;
                    *self.texture_sizes.entry((c.width, c.height)).or_default() += 1;
                }
                self.resource_dim.insert(id, c.dimension);
                self.resource_info.insert(id, (c.dimension, c.width, c.height, c.depth_or_array_size, c.mip_levels, c.format));
            }
            AnyCall::DefineView(v) => {
                *self.view_kinds.entry(v.kind).or_default() += 1;
                let key = (v.kind, v.resource, v.counter, v.has_desc, v.payload.iter().collect::<Vec<u32>>());
                self.view_total_distinct.0 += 1;
                if self.view_seen.insert(key.clone()) {
                    self.view_total_distinct.1 += 1;
                }
                self.view_seen_frame.insert(key);
                match self.view_frames.last_mut() {
                    Some(f) => f.0 += 1,
                    None => self.view_frames.push((1, 0)),
                }
                self.check_view_layout(v);
                if matches!(v.kind, view_kind::SHADER | view_kind::UNORDERED) {
                    let what = match self.resource_dim.get(&v.resource) {
                        Some(1) => "buffer",
                        Some(_) => "texture",
                        None => "unknown-resource",
                    };
                    let w: Vec<u32> = v.payload.iter().collect();
                    let dim = if v.has_desc != 0 { w.get(1).copied().unwrap_or(u32::MAX) } else { u32::MAX - 1 };
                    *self.view_dims.entry((v.kind, what, dim, v.has_desc)).or_default() += 1;
                    if v.has_desc != 0 {
                        *self.view_formats.entry(w.first().copied().unwrap_or(0)).or_default() += 1;
                    }
                }
            }
            AnyCall::Present(_) => {
                if let Some(f) = self.view_frames.last_mut() {
                    f.1 = self.view_seen_frame.len() as u64;
                }
                self.view_seen_frame.clear();
                self.view_frames.push((0, 0));
            }
            AnyCall::DefineShape(s) => {
                self.shapes += 1;
                *self.shape_dims.entry((s.unordered, s.resource_desc[0], s.rest[1])).or_default() += 1;
            }
            AnyCall::CreateDescriptorHeap(h) => self.heaps.push((h.kind, h.count, h.slot_bytes, h.flags)),
            AnyCall::CreateCommandSignature(c) => self.signatures.push((c.stride, c.arguments.iter().map(|a| a.fields[0]).collect())),
            AnyCall::CreateQueue(q) => self.queues.push(q.kind),
            _ => {}
        }
        let _ = (op, how::COMMITTED);
    }
}

/// The kind name of an object id written as `object 0x...` in a problem message.
pub fn damage_kinds(problems: &[String]) -> BTreeMap<String, u64> {
    let mut out: BTreeMap<String, u64> = BTreeMap::new();
    for p in problems {
        if let Some(rest) = p.split("object 0x").nth(1) {
            let hex: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
            if let Ok(v) = u32::from_str_radix(&hex, 16) {
                let id = ObjectId(v);
                let k = id.kind().map_or_else(|| format!("unknown kind {}", v >> 24), |k| format!("{k:?}"));
                *out.entry(format!("{k} named, never created")).or_default() += 1;
                continue;
            }
        }
        if let Some(rest) = p.split("more objects are named").next().filter(|_| p.contains("more objects are named")) {
            if let Ok(n) = rest.trim_end().rsplit(' ').next().unwrap_or("").parse::<u64>() {
                *out.entry("(more, kinds not listed by the scan)".into()).or_default() += n;
            }
            continue;
        }
        let short = if p.contains("file ends inside a chunk") {
            "file ends inside a chunk (cut short)"
        } else if p.contains("no Index chunk") {
            "no Index chunk (cut short)"
        } else {
            "other"
        };
        *out.entry(short.into()).or_default() += 1;
    }
    out
}

impl Deep {
    /// Objects named and never created, grouped by kind and by the first opcode that named them.
    pub fn missing_objects(&self) -> BTreeMap<(String, &'static str), (u64, u64)> {
        let mut out: BTreeMap<(String, &'static str), (u64, u64)> = BTreeMap::new();
        for (id, (op, n)) in &self.named {
            if id.kind() == Some(tessera_proto::object::ObjectKind::Device) || self.created.contains(id) {
                continue;
            }
            let k = id.kind().map_or_else(|| format!("unknown kind {}", id.0 >> 24), |k| format!("{k:?}"));
            let e = out.entry((k, *op)).or_default();
            e.0 += 1;
            e.1 += n;
        }
        out
    }
}

impl Deep {
    /// Tests two readings of the description words against the resource each view names: the D3D12
    /// layout (union at 8-byte alignment) and the layout the renderer first assumed. A reading that is
    /// right gives ranges that fit inside the resource; a wrong one does not.
    fn check_view_layout(&mut self, v: &tessera_proto::views::DefineView<'_>) {
        if v.has_desc == 0 || !matches!(v.kind, view_kind::SHADER | view_kind::UNORDERED) {
            return;
        }
        let Some(&(dim, width, _h, depth, mips, _fmt)) = self.resource_info.get(&v.resource) else { return };
        let w: Vec<u32> = v.payload.iter().collect();
        if w.len() < 10 {
            return;
        }
        let mut tally = |name: &'static str, ok: bool| {
            let e = self.layout_checks.entry(name).or_default();
            if ok {
                e.0 += 1;
            } else {
                e.1 += 1;
            }
        };
        if v.kind == view_kind::SHADER {
            tally("SRV: word 3 (padding before the 8-byte aligned union in the D3D12 layout) is zero", w[3] == 0);
            tally("SRV: word 2 is the default component mapping 0x1688", w[2] == 0x1688);
        }
        if dim == 1 && v.kind == view_kind::SHADER && w[1] == 1 {
            let (stride, flags) = (w[7], w[8]);
            tally("buffer SRV is structured (stride > 0)", stride > 0);
            tally("buffer SRV is raw (flag bit 0 at w8)", flags & 1 != 0);
            tally("buffer SRV is typed (stride 0, not raw)", stride == 0 && flags & 1 == 0);
        }
        if dim == 1 {
            if v.kind == view_kind::SHADER && w[1] == 1 {
                // D3D12: FirstElement w4-5, NumElements w6, StructureByteStride w7, Flags w8.
                let (first, num, stride, flags) = (u64::from(w[4]) | u64::from(w[5]) << 32, u64::from(w[6]), u64::from(w[7]), w[8]);
                let elem = if stride > 0 { stride } else if flags & 1 != 0 { 4 } else { 0 };
                if elem > 0 {
                    tally("buffer SRV, D3D12 layout (first w4-5, count w6, stride w7, flags w8)", (first + num) * elem <= width);
                }
                // The first assumption: first w3-4, count w5, stride w6, flags w7.
                let (first, num, stride, flags) = (u64::from(w[3]) | u64::from(w[4]) << 32, u64::from(w[5]), u64::from(w[6]), w[7]);
                let elem = if stride > 0 { stride } else if flags & 1 != 0 { 4 } else { 0 };
                if elem > 0 {
                    tally("buffer SRV, first assumption (first w3-4, count w5, stride w6, flags w7)", (first + num) * elem <= width);
                }
            }
            if v.kind == view_kind::UNORDERED && w[1] == 1 {
                // D3D12 UAV: FirstElement w2-3, NumElements w4, StructureByteStride w5, CounterOffset w6-7, Flags w8.
                let (first, num, stride, flags) = (u64::from(w[2]) | u64::from(w[3]) << 32, u64::from(w[4]), u64::from(w[5]), w[8]);
                let elem = if stride > 0 { stride } else if flags & 1 != 0 { 4 } else { 0 };
                if elem > 0 {
                    tally("buffer UAV, D3D12 layout (first w2-3, count w4, stride w5, flags w8)", (first + num) * elem <= width);
                }
                let (first, num, stride, flags) = (u64::from(w[3]) | u64::from(w[4]) << 32, u64::from(w[5]), u64::from(w[6]), w[7]);
                let elem = if stride > 0 { stride } else if flags & 1 != 0 { 4 } else { 0 };
                if elem > 0 {
                    tally("buffer UAV, first assumption (first w3-4, count w5, stride w6, flags w7)", (first + num) * elem <= width);
                }
            }
        } else if v.kind == view_kind::SHADER && w[1] == 4 {
            // Texture2D SRV: MostDetailedMip w4, MipLevels w5.
            let m = w[5];
            tally("2D SRV, D3D12 layout (mip w4, mip count w5)", w[4] < mips && (m == u32::MAX || w[4] + m <= mips));
            let m = w[4];
            tally("2D SRV, first assumption (mip count read at w4)", m == u32::MAX || m <= mips);
        } else if v.kind == view_kind::SHADER && w[1] == 5 {
            tally("2D array SRV, D3D12 layout (first slice w6, count w7)", w[6] + w[7] <= depth.max(1));
        }
    }
}

impl MemAnalysis {
    fn map(&mut self, address: u64, id: u32) {
        let slot = address / PAGE_SIZE;
        self.map_ops += 1;
        if id == 0 {
            self.slots.remove(&slot);
        } else {
            if !self.allocated.contains(&id) {
                self.maps_of_unallocated += 1;
            }
            self.slots.insert(slot, id);
        }
    }

    fn apply(&mut self, call: &AnyCall<'_>) {
        match call {
            AnyCall::Reserve(r) if r.kind == ReserveKind::Private as u32 => {
                let n = r.size.div_ceil(PAGE_SIZE) as u32;
                for i in 0..n {
                    self.allocated.insert(r.first_page_id + i);
                    self.private_ids += 1;
                    self.map(r.address + u64::from(i) * PAGE_SIZE, r.first_page_id + i);
                }
            }
            AnyCall::Release(r) => {
                for i in 0..r.size.div_ceil(PAGE_SIZE) {
                    self.map(r.address + i * PAGE_SIZE, 0);
                }
            }
            AnyCall::AllocPages(a) => {
                for i in 0..a.count {
                    self.allocated.insert(a.first_page + i);
                }
            }
            AnyCall::FreePages(a) => {
                for i in 0..a.count {
                    self.allocated.remove(&(a.first_page + i));
                }
            }
            AnyCall::MapPages(m) => {
                for (k, id) in m.pages.iter().enumerate() {
                    self.map(m.address + k as u64 * PAGE_SIZE, id);
                }
            }
            AnyCall::MapScatter(m) => {
                for e in m.entries.iter() {
                    self.map(e.address, e.page);
                }
            }
            AnyCall::UnmapPages(u) => {
                for i in 0..u64::from(u.count) {
                    self.map(u.address + i * PAGE_SIZE, 0);
                }
            }
            AnyCall::MapAlias(a) => {
                for k in 0..a.len.div_ceil(PAGE_SIZE) {
                    let id = if a.from == 0 { 0 } else { self.slots.get(&((a.from + k * PAGE_SIZE) / PAGE_SIZE)).copied().unwrap_or(0) };
                    self.map(a.to + k * PAGE_SIZE, id);
                }
            }
            _ => {}
        }
    }

    /// Summary numbers of the final page table.
    pub fn summary(&self) -> MemSummary {
        let mut s = MemSummary { mapped_slots: self.slots.len() as u64, ..Default::default() };
        let mut per_id: HashMap<u32, u32> = HashMap::new();
        let mut slots: Vec<u64> = self.slots.keys().copied().collect();
        slots.sort_unstable();
        for (slot, id) in &self.slots {
            let _ = slot;
            *per_id.entry(*id).or_default() += 1;
            if id & PRIVATE_PAGE_BIT != 0 {
                s.private_slots += 1;
            } else {
                s.physical_slots += 1;
            }
            if self.snapshot_ids.contains(id) {
                s.slots_with_snapshot_data += 1;
            }
        }
        s.distinct_ids = per_id.len() as u64;
        s.aliased_ids = per_id.values().filter(|n| **n > 1).count() as u64;
        s.alias_extra_slots = per_id.values().map(|n| u64::from(n.saturating_sub(1))).sum();
        s.max_alias = per_id.values().copied().max().unwrap_or(0);
        s.ids_without_snapshot = per_id.keys().filter(|id| !self.snapshot_ids.contains(id)).count() as u64;
        s.snapshot_ids_not_mapped = self.snapshot_ids.iter().filter(|id| !per_id.contains_key(id)).count() as u64;
        s.snapshot_ids_not_allocated = self.snapshot_ids.iter().filter(|id| !self.allocated.contains(id)).count() as u64;
        let mut run = 0u64;
        let mut prev: Option<u64> = None;
        let mut runs: Vec<u64> = Vec::new();
        for sl in &slots {
            if prev.is_some_and(|p| p + 1 == *sl) {
                run += 1;
            } else {
                if run > 0 {
                    runs.push(run);
                }
                run = 1;
            }
            prev = Some(*sl);
        }
        if run > 0 {
            runs.push(run);
        }
        s.runs = runs.len() as u64;
        s.largest_run = runs.iter().copied().max().unwrap_or(0);
        s.min_address = slots.first().map_or(0, |s| s * PAGE_SIZE);
        s.max_address = slots.last().map_or(0, |s| (s + 1) * PAGE_SIZE);
        // The runs of the id space of the mapped pages that are also contiguous in id (a contiguous
        // allocation shown contiguously).
        s
    }
}

/// Numbers of the final page table.
#[derive(Default, Debug)]
pub struct MemSummary {
    /// Slots mapped.
    pub mapped_slots: u64,
    /// Of them showing a private page id.
    pub private_slots: u64,
    /// Of them showing a physical page number.
    pub physical_slots: u64,
    /// Of them whose page has data in the snapshot.
    pub slots_with_snapshot_data: u64,
    /// Distinct page ids shown.
    pub distinct_ids: u64,
    /// Ids shown at more than one slot.
    pub aliased_ids: u64,
    /// Slots beyond the first of each aliased id.
    pub alias_extra_slots: u64,
    /// The most slots one id is shown at.
    pub max_alias: u32,
    /// Shown ids with no snapshot entry.
    pub ids_without_snapshot: u64,
    /// Snapshot ids shown nowhere.
    pub snapshot_ids_not_mapped: u64,
    /// Snapshot ids no allocation made.
    pub snapshot_ids_not_allocated: u64,
    /// Contiguous runs of mapped slots.
    pub runs: u64,
    /// Slots in the largest run.
    pub largest_run: u64,
    /// Lowest mapped address.
    pub min_address: u64,
    /// One past the highest mapped address.
    pub max_address: u64,
}
