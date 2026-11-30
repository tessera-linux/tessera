//! The dry replay: reads a trace and walks it the way the real replay does, with no Vulkan device and no
//! GPU call of any kind, and checks everything the GPU will be handed against what the host would hold
//! (`docs/research/08` Round 2, `docs/research/10`).
//!
//! It makes no device, pool or sparse mirror. It reads the directory, the timeline chunks, the recordings
//! and (for descriptor heaps and for "which pages have data") the page chunks, translates the console
//! shaders the draws use (CPU only, no dxil-spirv) to learn which user-data words and root views each
//! reads, and keeps the state of a list as `lists.rs` does. Classes of check:
//!
//! - **census**: every record opcode by frame, with what the replay path does with it (`lists::support`),
//!   draws by pipeline kind, direct or indirect, outcome; copies, clears, resolves, barriers, targets;
//! - **root state** (the Round 2 checks): bound heaps, table handles against the host array, user-data
//!   word indices (24 for graphics stages, 48 for compute), root views against mapped memory;
//! - **vertex and index views**, **indirect argument and count ranges**, **copy ranges**, **write-value
//!   addresses**: each range against the mapped range and against the page state (mapped, with data);
//! - **render target and depth views**: resource known, a texture, a Vulkan format; pipeline and
//!   attachment formats agree; target sizes agree;
//! - **descriptor contents**: every slot of every heap a recording sets, decoded as `descriptors.rs`
//!   would (`dry_desc.rs`): buffer ranges, texture format and layout, samplers;
//! - **viewport and scissor** sanity; draws with no pipeline, an untranslatable shader or no target.
//!
//! Each finding class prints a count and the first 20 cases. What it cannot check: the index a shader adds
//! to a table's first slot, memory contents, whether the driver accepts a pipeline, and which pages the GPU
//! itself writes (a range that reads as zero because no data was captured may be written first by an
//! earlier dispatch).
//!
//! Environment: `TESSERA_DRY_HEAP_SLOTS` (length of the host heap arrays; default is what the real replay
//! uses: the largest shader-visible view heap of the trace, at least 1,048,576), `TESSERA_DRY_STRIDE`
//! (bytes per host slot, default 64, measured on RADV in `tessera-shaders/src/layout.rs`),
//! `TESSERA_DRY_DETAIL=n` (print the first n draws), `TESSERA_DRY_THREADS` (translation threads, default
//! 4), `TESSERA_DRY_FRAMES=n` (stop after n frames), `TESSERA_DRY_PAGE_KINDS=1` (frame 1 named bytes by page id kind),
//! `TESSERA_DRY_FLOW_SMALL_RGBA32F=1` (writers and read-back copies of 1x1 and 5x1 RGBA32F textures, across frames).

use crate::RenderError;
use crate::dry_desc::{Objs, ViewInfo, classify, title_texture_bytes};
use crate::dry_mem::{Mem, PageKindBytes, RangeClass};
use crate::indirect::Kind as IndirectKind;
use crate::rootwin::{Caps, Kind as RootKind};
use crate::reach::Tables;
use crate::lists::{Support, resolve, support, table_word};
use crate::objects::{format_label, is_depth_format, vk_format_for};
use crate::pipelines::{GraphicsState, PipelineDef};
use crate::replay::prescan;
use crate::submit::dump_supported;
use crate::tracefile::TraceFile;
use ash::vk;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use tessera_proto::any::AnyCall;
use tessera_proto::calls::{CopyLocation, ExecuteIndirect, Rect, RtvView, Viewport};
use tessera_proto::create::{CreateDescriptorHeap, CreateResource, ShaderRef, subobject};
use tessera_proto::record::OpClass;
use tessera_proto::{ObjectId, ObjectKind, Opcode, PAGE_SIZE, RecordReader};
use tessera_shaders::Layout;
use victory_shader::native::RootType;

mod flow;
mod pass;
mod ind;
mod rules;

const ROOT_SLOTS: usize = 32;
const ROOT_DWORDS: usize = 24;
const MAX_CASES: usize = 20;
/// The bytes of the system set (three storage buffer descriptors) rounded up to a page, as `descriptors.rs` makes it.
const SYSTEM_SET_BYTES: u64 = 4096;
/// Frames kept apart: the first present ends frame 1, the second frame 2, later ones are summed in frame 3.
const FR: usize = 3;
type Count = [u64; FR];

const PAGE_KIND_BUFFER_USES: [&str; 10] = [
    "vertex buffer", "index buffer", "root SRV", "root UAV", "root CBV", "descriptor buffer",
    "indirect arguments", "indirect count", "buffer copy source", "footprint copy source",
];
const PAGE_KIND_OTHER_USES: [&str; 3] = ["descriptor texture", "texture copy source", "address copy source"];

#[derive(Default)]
struct PageKinds {
    totals: BTreeMap<&'static str, [u128; 3]>,
    pending_slots: HashMap<(ObjectId, u32), u64>,
    // One row per distinct split of a view heap, with the number of executes that saw it.
    heaps: BTreeMap<(ObjectId, u32, u32, PageKindBytes), u64>,
    wide_draws: u64,
    unknown_shaders: u64,
    unresolved_slots: u64,
    unsized_ranges: u64,
}

impl PageKinds {
    fn add(&mut self, mem: &Mem, usage: &'static str, address: u64, len: u64, uses: u64) {
        // Resources with no recorded title address still name bytes with no page.
        let bytes = if address == 0 { PageKindBytes { no_page: len, ..Default::default() } } else { mem.page_kind_bytes(address, len) };
        let row = self.totals.entry(usage).or_default();
        for (total, count) in row.iter_mut().zip([bytes.physical, bytes.private, bytes.no_page]) {
            *total += u128::from(count) * u128::from(uses);
        }
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = vec!["page-kinds: frame 1 | physical bytes | private bytes | bytes with no page".into()];
        let mut buffers = [0; 3];
        for usage in PAGE_KIND_BUFFER_USES.into_iter().chain(PAGE_KIND_OTHER_USES) {
            let [physical, private, no_page] = self.totals.get(usage).copied().unwrap_or_default();
            lines.push(format!("page-kinds: {usage} | {physical} | {private} | {no_page}"));
            if PAGE_KIND_BUFFER_USES.contains(&usage) {
                buffers[0] += physical;
                buffers[1] += private;
                buffers[2] += no_page;
            }
        }
        let [physical, private, no_page] = buffers;
        lines.push(format!("page-kinds: buffer subtotal | {physical} | {private} | {no_page}"));
        for ((_, slots, stride, bytes), samples) in &self.heaps {
            let PageKindBytes { physical, private, no_page } = bytes;
            lines.push(format!("page-kinds: view heap ({slots} slots, {stride} bytes/slot, {samples} executes) | {physical} | {private} | {no_page}"));
        }
        lines.push(format!("page-kinds: coverage | wide-heap draws/dispatches {} | unavailable shader uses {} | unresolved descriptor uses {} | unsized ranges {}", self.wide_draws, self.unknown_shaders, self.unresolved_slots, self.unsized_ranges));
        lines
    }
}

/// What the translator says one shader reads.
struct ShaderInfo {
    stage: u32,
    /// (user-data dword index, root slot, root kind, dword in the parameter)
    user_data: Vec<(u32, u8, RootType, u32)>,
    /// Root parameter indices read as root views (and the reserved views 253 to 255).
    root_views: Vec<u8>,
    /// Root views by kind: (index, 0 SRV / 1 UAV / 2 CBV).
    rv_kind: Vec<(u8, u8)>,
    /// Table extents and whole-heap use read from the native layout.
    tables: Tables,
    err: Option<String>,
}

#[derive(Clone)]
struct DryPipeline {
    compute: bool,
    kind: &'static str,
    shaders: Vec<ShaderRef>,
    state: GraphicsState,
}

#[derive(Clone)]
struct Root {
    consts: [[u32; ROOT_DWORDS]; ROOT_SLOTS],
    consts_set: [u32; ROOT_SLOTS],
    table: [u64; ROOT_SLOTS],
    view: [u64; ROOT_SLOTS],
}

impl Root {
    fn new() -> Box<Root> {
        Box::new(Root { consts: [[0; ROOT_DWORDS]; ROOT_SLOTS], consts_set: [0; ROOT_SLOTS], table: [0; ROOT_SLOTS], view: [0; ROOT_SLOTS] })
    }
}

/// A bound render or depth target.
#[derive(Clone, Copy)]
struct Rt {
    res: ObjectId,
    /// The Vulkan format of the attachment view.
    vk: vk::Format,
    w: u64,
    h: u64,
    samples: u32,
}

/// The state of one list, as `lists.rs` `Translator` keeps it.
struct Ls {
    gfx: Box<Root>,
    cmp: Box<Root>,
    pipeline: ObjectId,
    view_heap: Option<ObjectId>,
    sampler_heap: Option<ObjectId>,
    rts: [Option<Rt>; 8],
    rt_count: u32,
    rt_missing: u32,
    dsv: Option<Rt>,
    viewport: Option<Viewport>,
    /// Set by `RSSetViewports`, cleared by `OMSetRenderTargets`: the case `lists.rs` once dropped.
    viewport_before_targets: bool,
    scissor: Option<Rect>,
    index_bound: bool,
    /// Bytes of the bound index buffer and the bytes of one index.
    index_view: Option<(u64, u64)>,
    /// For the pass dump (`dry/pass.rs`): the topology, the index buffer view (address, bytes, format), the vertex buffer views by slot, the blend factor, the stencil reference and the depth bounds last set.
    topology: u32,
    ib: Option<(u64, u32, u32)>,
    vbs: Vec<(u64, u32, u32)>,
    blend_factor: Option<[f32; 4]>,
    stencil_ref: u32,
    depth_bounds: Option<(f32, f32)>,
}

impl Ls {
    fn new(pipeline: ObjectId) -> Ls {
        Ls { gfx: Root::new(), cmp: Root::new(), pipeline, view_heap: None, sampler_heap: None, rts: [None; 8], rt_count: 0, rt_missing: 0, dsv: None, viewport: None, viewport_before_targets: false, scissor: None, index_bound: false, index_view: None, topology: 0, ib: None, vbs: Vec::new(), blend_factor: None, stencil_ref: 0, depth_bounds: None }
    }
}

/// One finding.
#[derive(Clone, Debug)]
pub struct Case {
    /// The kind of finding.
    pub kind: String,
    /// Where: the submission, recording, record and draw number.
    pub at: String,
    /// The pipeline object id.
    pub pipeline: String,
    /// Which binding.
    pub binding: String,
    /// The offending value.
    pub value: String,
    /// The limit it was checked against.
    pub limit: String,
}

/// What the dry run found.
#[derive(Default)]
pub struct DryReport {
    /// Printable lines in order.
    pub lines: Vec<String>,
    /// Findings by kind.
    pub counts: BTreeMap<String, u64>,
    /// The first 20 findings of each kind in trace order.
    pub cases: BTreeMap<String, Vec<Case>>,
}

struct Dry {
    heap_slots: u32,
    stride: u64,
    mapped: (u64, u64),
    heaps: HashMap<ObjectId, CreateDescriptorHeap>,
    pipelines: HashMap<ObjectId, DryPipeline>,
    buffers: BTreeMap<u64, u64>,
    info: HashMap<[u8; 32], ShaderInfo>,
    report: DryReport,
    detail: u64,
    draw_no: u64,
    draws: u64,
    dispatches: u64,
    checks: u64,
    max_view_slot: (u64, u64),
    table_slots_seen: HashSet<u64>,
    word_kinds: BTreeMap<String, u64>,
    first_dispatches: Vec<String>,
    unset_tables: u64,
    frame: usize,
    mem: Mem,
    page_kinds: Option<PageKinds>,
    objs: Objs,
    sigs: HashMap<ObjectId, (u32, Vec<u32>)>,
    tally: BTreeMap<(&'static str, String), Count>,
    shadows: HashMap<ObjectId, Vec<[u32; 3]>>,
    tex_seen: HashSet<(u64, u32, u64, u32, u32, u32)>,
    written: [HashSet<ObjectId>; FR],
    used_view_heaps: Vec<ObjectId>,
    used_sampler_heaps: Vec<ObjectId>,
    reserved_pipelines: [HashSet<ObjectId>; 3],
    indirect_commands: [u64; FR],
    ind: ind::IndState,
    rules: rules::Rules,
    flow: flow::Flow,
    pass: pass::Pass,
    exec_no: u64,
    /// `TESSERA_DRY_SHAPES`: what each execute of frame 1 is made of (class of target set -> counts).
    shape: BTreeMap<(u64, String), Shape>,
    /// Other work per execute of frame 1: barriers, clears, copies, writes.
    shape_other: BTreeMap<(u64, &'static str), u64>,
    /// Units of the draw or dispatch being walked (vertices or indices times instances, groups, or threads) and its label.
    cur_units: u64,
    cur_label: String,
}

/// The calls of one class of work inside an execute.
#[derive(Default)]
struct Shape {
    /// Call label to (count, units, largest units).
    calls: BTreeMap<String, (u64, u64, u64)>,
    pipelines: HashSet<ObjectId>,
    viewports: BTreeMap<(u32, u32), u64>,
    would_not_run: u64,
}

fn root_name(r: RootType) -> String {
    match r {
        RootType::Constants => "Constants".into(),
        RootType::Descriptor => "Descriptor".into(),
        RootType::Table => "Table".into(),
        RootType::ImmediateSampler => "ImmediateSampler".into(),
        RootType::ResourceHeap => "ResourceHeap".into(),
        RootType::SamplerHeap => "SamplerHeap".into(),
        RootType::Other(n) => format!("Other({n:#x})"),
    }
}

fn pipeline_kind(shaders: &[ShaderRef], compute_kind: bool) -> &'static str {
    let has = |s: u32| shaders.iter().any(|x| x.stage == s);
    if compute_kind || has(subobject::CS) {
        "compute"
    } else if has(subobject::MS) {
        match (has(subobject::AS), has(subobject::PS)) {
            (false, true) => "mesh+PS",
            (false, false) => "mesh only",
            (true, true) => "amplification+mesh+PS",
            (true, false) => "amplification+mesh",
        }
    } else if has(subobject::GS) || has(subobject::HS) || has(subobject::DS) {
        "vertex with GS/HS/DS (not built)"
    } else if has(subobject::VS) {
        if has(subobject::PS) { "vertex+PS" } else { "vertex only" }
    } else {
        "no shaders"
    }
}

/// Runs the dry replay of the trace at `path`. Makes no device and issues no GPU call.
pub fn run(path: &Path) -> Result<DryReport, RenderError> {
    run_frames(path, std::env::var("TESSERA_DRY_FRAMES").ok().and_then(|v| v.parse::<u64>().ok()))
}

/// [`run`] stopping after `frames` presents (`None`: the whole trace).
pub fn run_frames(path: &Path, frames: Option<u64>) -> Result<DryReport, RenderError> {
    let env_num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    let mut file = TraceFile::open(path)?;
    if let Some(d) = &file.damaged {
        eprintln!("tessera-dry: {}: {d}; reading the chunks before it", path.display());
    }
    let scan = prescan(&mut file)?;
    if scan.max == 0 {
        return Err(RenderError::Trace("the trace maps no memory".into()));
    }
    let base = scan.min & !(PAGE_SIZE - 1);
    let end = scan.max.next_multiple_of(PAGE_SIZE);
    // As `replay.rs`: the title's largest heap plus one null slot.
    let real_slots = scan.max_view_heap_slots.max(Layout::HEAP_DESCRIPTORS) + 1;
    let heap_slots = env_num("TESSERA_DRY_HEAP_SLOTS").map_or(real_slots, |v| v as u32);
    let stride = env_num("TESSERA_DRY_STRIDE").unwrap_or(64);
    let timeline = file.timeline.clone();
    // Pass 0 and 1: which pages are ever shown inside a descriptor heap (their bytes are kept).
    let mut heap_ranges = Vec::new();
    for &ti in &timeline {
        let payload = file.read(ti)?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
        for rec in RecordReader::new(&words).flatten() {
            if rec.opcode == Opcode::CreateDescriptorHeap
                && let Some(AnyCall::CreateDescriptorHeap(h)) = AnyCall::decode(rec.opcode, rec.args)
                && h.start != 0
                && h.flags & 1 != 0
            {
                heap_ranges.push((h.start, h.start + u64::from(h.count) * u64::from(h.slot_bytes)));
            }
        }
    }
    // Pass A: the argument ranges of frame 1's `ExecuteIndirect` commands, so that the page bytes under them are kept
    // and the arguments the title wrote can be decoded.
    heap_ranges.extend(indirect_ranges(&mut file, &timeline)?);
    // Pass B: the buffers of the draws into the targets of `TESSERA_DRY_PASS`.
    heap_ranges.extend(pass::pass_ranges(&mut file, &timeline, &pass::pass_targets())?);
    let mut first = Mem::collecting(base, end, heap_ranges);
    for &ti in &timeline {
        let payload = file.read(ti)?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
        for rec in RecordReader::new(&words).flatten() {
            if matches!(rec.opcode.class(), OpClass::Memory)
                && let Some(c) = AnyCall::decode(rec.opcode, rec.args)
            {
                first.apply(&c);
            }
        }
    }
    let keep = first.kept_ids();
    drop(first);
    let mut d = Dry {
        heap_slots,
        stride,
        mapped: (base, end),
        heaps: HashMap::new(),
        pipelines: HashMap::new(),
        buffers: BTreeMap::new(),
        info: HashMap::new(),
        report: DryReport::default(),
        detail: env_num("TESSERA_DRY_DETAIL").unwrap_or(0),
        draw_no: 0,
        draws: 0,
        dispatches: 0,
        checks: 0,
        max_view_slot: (0, 0),
        table_slots_seen: HashSet::new(),
        word_kinds: BTreeMap::new(),
        first_dispatches: Vec::new(),
        unset_tables: 0,
        frame: 0,
        mem: Mem::with_keep(base, end, keep),
        page_kinds: (std::env::var_os("TESSERA_DRY_PAGE_KINDS").as_deref() == Some(std::ffi::OsStr::new("1"))).then(PageKinds::default),
        objs: Objs::default(),
        sigs: HashMap::new(),
        tally: BTreeMap::new(),
        shadows: HashMap::new(),
        tex_seen: HashSet::new(),
        written: Default::default(),
        used_view_heaps: Vec::new(),
        used_sampler_heaps: Vec::new(),
        reserved_pipelines: Default::default(),
        indirect_commands: [0; FR],
        ind: Default::default(),
        rules: rules::Rules::new(heap_slots),
        flow: flow::Flow::new(),
        pass: pass::Pass::new(),
        exec_no: 0,
        shape: BTreeMap::new(),
        shape_other: BTreeMap::new(),
        cur_units: 0,
        cur_label: String::new(),
    };
    let threads = env_num("TESSERA_DRY_THREADS").unwrap_or(4) as usize;
    let max_frames = frames;
    d.line(format!("trace {}", path.display()));
    d.line(format!("title range {base:#x}..{end:#x} (from the memory records); largest shader-visible view heap {} slots; {} page ids kept for descriptor heaps", scan.max_view_heap_slots, d.mem.kept_ids().len()));
    d.line(format!(
        "host arrays: {} slots (the real replay would use {real_slots}), stride {stride} bytes (default 64: measured on RADV, layout.rs), set layout bytes {} = {:#x}",
        heap_slots,
        u64::from(heap_slots) * stride,
        u64::from(heap_slots) * stride
    ));
    let limit = 8_388_606u64;
    d.line(format!("7 mutable heap sets x {heap_slots} = {} descriptors; maxPerStageUpdateAfterBindResources {limit} (research/07; the device was not queried): {}", 7 * u64::from(heap_slots), if 7 * u64::from(heap_slots) > limit { "ABOVE the limit" } else { "within the limit" }));
    let mut frame = 0u64;
    let mut exec_no = 0u64;
    'chunks: for ti in timeline {
        let payload = file.read(ti)?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
        for rec in RecordReader::new(&words) {
            let rec = rec.map_err(|e| RenderError::Trace(e.to_string()))?;
            let call = AnyCall::decode(rec.opcode, rec.args).ok_or_else(|| RenderError::Trace(format!("a {:?} record does not fit its layout", rec.opcode)))?;
            d.op(rec.opcode);
            let id = rec.object();
            if matches!(rec.opcode.class(), OpClass::Memory) {
                if let AnyCall::MemSync(x) = &call {
                    let n = d.mem.mem_sync(&mut file, x.epoch)?;
                    d.add("memory", "MemSync entries applied".to_string(), n);
                } else {
                    d.mem.apply(&call);
                }
                continue;
            }
            match &call {
                AnyCall::CreateDescriptorHeap(c) => {
                    d.heaps.insert(id, *c);
                    let visible = c.flags & 1 != 0;
                    d.line(format!("heap {id:?}: kind {} count {} flags {:#x} slot_bytes {} start {:#x} end {:#x}", c.kind, c.count, c.flags, c.slot_bytes, c.start, c.start + u64::from(c.count) * u64::from(c.slot_bytes)));
                    if c.kind == 0 && visible && c.count > d.heap_slots {
                        d.case("heap longer than the host array", format!("object creation of {id:?}"), String::new(), "CreateDescriptorHeap".into(), c.count.to_string(), d.heap_slots.to_string());
                    }
                    if c.kind == 1 && visible && c.count > Layout::SAMPLER_DESCRIPTORS {
                        d.case("sampler heap longer than the sampler array", format!("object creation of {id:?}"), String::new(), "CreateDescriptorHeap".into(), c.count.to_string(), Layout::SAMPLER_DESCRIPTORS.to_string());
                    }
                }
                AnyCall::CreatePipeline(c) => {
                    let def = PipelineDef::from_record(id, c);
                    if let Some(o) = c.subobjects.iter().flatten().find(|o| o.kind == subobject::RENDER_TARGETS) {
                        let w: Vec<u8> = o.data.iter().collect();
                        let word = |i: usize| w.get(4 * i..4 * i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                        let kind = |v: Option<u32>| match v {
                            None => "absent".to_string(),
                            Some(v) if v <= 8 => format!("{v}"),
                            Some(v) => format!("{v} (above 8)"),
                        };
                        d.tally("render targets subobject", format!("{} bytes; word 0: {}; word 8: {}", w.len(), kind(word(0)), kind(word(8))));
                    }
                    let compute = def.kind == tessera_proto::create::PIPELINE_COMPUTE || def.shaders.iter().any(|s| s.stage == subobject::CS);
                    let kind = pipeline_kind(&def.shaders, def.kind == tessera_proto::create::PIPELINE_COMPUTE);
                    d.pipelines.insert(id, DryPipeline { compute, kind, shaders: def.shaders, state: def.state });
                }
                AnyCall::CreateResource(c) => {
                    if c.dimension == 1 && c.address != 0 {
                        d.buffers.insert(c.address, c.width);
                        if c.flags & 4 != 0 {
                            d.ind.uav_res.add(c.address, c.width);
                        }
                    }
                    d.objs.resources.insert(id, *c);
                }
                AnyCall::CreateCommandSignature(c) => {
                    d.sigs.insert(id, (c.stride, c.arguments.iter().map(|a| a.fields[0]).collect()));
                }
                AnyCall::DefineView(v) => d.objs.define_view(v.index, ViewInfo { generation: v.generation, kind: v.kind, resource: v.resource, desc: v.payload.iter().collect(), has_desc: v.has_desc != 0 }),
                AnyCall::DefineShape(s) => {
                    d.objs.shapes.insert(s.shape, *s);
                }
                AnyCall::ReleaseObject(_) => match id.kind() {
                    Some(ObjectKind::Pipeline) => {
                        d.pipelines.remove(&id);
                    }
                    Some(ObjectKind::DescriptorHeap) => {
                        d.heaps.remove(&id);
                    }
                    Some(ObjectKind::Resource) => {
                        d.objs.resources.remove(&id);
                    }
                    _ => {}
                },
                AnyCall::Execute(e) => {
                    exec_no += 1;
                    d.exec_no = exec_no;
                    let ids: Vec<u32> = e.recordings.iter().collect();
                    d.add("execute", "recordings per Execute".into(), ids.len() as u64);
                    d.add("execute", "Executes with more than 1,021 recordings (timestamp slots 3..1024)".to_string(), u64::from(ids.len() > 1021));
                    let mut all = Vec::with_capacity(ids.len());
                    for &r in &ids {
                        all.push((r, file.recording_words(r)?));
                    }
                    d.prefetch(&all, &file, threads);
                    d.used_view_heaps.clear();
                    d.used_sampler_heaps.clear();
                    for (i, (tag, words)) in all.iter().enumerate() {
                        d.walk(exec_no, i, *tag, words)?;
                    }
                    d.sync_heaps(exec_no);
                    d.resolve_page_kind_slots();
                    d.flow_resolve();
                }
                AnyCall::Present(p) => {
                    frame += 1;
                    if frame == 1 {
                        d.flow.presented = p.planes.iter().map(|x| x.resource).collect();
                    }
                    d.line(format!("present {frame} after execute {exec_no}: draws {} dispatches {} so far", d.draws, d.dispatches));
                    if d.flow.small_rgba32f {
                        let ids: Vec<_> = p.planes.iter().map(|x| format!("{:#x}", x.resource.0)).collect();
                        d.line(format!("flow frame {frame} present resources {}", ids.join(", ")));
                    }
                    d.flow.frame = frame;
                    d.frame = (frame as usize).min(FR - 1);
                    if max_frames.is_some_and(|n| frame >= n) {
                        break 'chunks;
                    }
                }
                _ => {}
            }
        }
    }
    d.summary(exec_no, frame);
    Ok(d.report)
}

impl Dry {
    fn line(&mut self, s: String) {
        self.report.lines.push(s);
    }

    fn add(&mut self, class: &'static str, key: String, n: u64) {
        self.tally.entry((class, key)).or_default()[self.frame] += n;
    }

    fn tally(&mut self, class: &'static str, key: impl Into<String>) {
        self.add(class, key.into(), 1);
    }

    fn op(&mut self, op: Opcode) {
        self.tally("op", op.name());
    }

    /// A finding: counted by kind, the first 20 of each kind kept.
    fn case(&mut self, kind: impl Into<String>, at: String, pipeline: String, binding: String, value: String, limit: String) {
        let kind = kind.into();
        *self.report.counts.entry(kind.clone()).or_default() += 1;
        let v = self.report.cases.entry(kind.clone()).or_default();
        if v.len() < MAX_CASES {
            v.push(Case { kind, at, pipeline, binding, value, limit });
        }
    }

    /// Translates the shaders the pipelines of these recordings name and that are not yet known, on `threads` threads.
    fn prefetch(&mut self, all: &[(u32, Vec<u64>)], file: &TraceFile, threads: usize) {
        let mut want: Vec<[u8; 32]> = Vec::new();
        let mut seen: HashSet<[u8; 32]> = HashSet::new();
        for (_, words) in all {
            for rec in RecordReader::new(words).flatten() {
                let p = match AnyCall::decode(rec.opcode, rec.args) {
                    Some(AnyCall::SetPipelineState(p)) => p.pipeline,
                    Some(AnyCall::Reset(r)) => r.pipeline,
                    Some(AnyCall::ResetX(r)) => r.pipeline,
                    _ => continue,
                };
                if let Some(def) = self.pipelines.get(&p) {
                    for s in &def.shaders {
                        if !self.info.contains_key(&s.hash) && seen.insert(s.hash) {
                            want.push(s.hash);
                        }
                    }
                }
            }
        }
        if want.is_empty() {
            return;
        }
        let stages: HashMap<[u8; 32], u32> = self.pipelines.values().flat_map(|p| p.shaders.iter().map(|s| (s.hash, s.stage))).collect();
        let next = AtomicUsize::new(0);
        let out: Mutex<Vec<([u8; 32], ShaderInfo)>> = Mutex::new(Vec::new());
        std::thread::scope(|sc| {
            for _ in 0..threads.max(1) {
                sc.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(h) = want.get(i) else { break };
                        let stage = stages.get(h).copied().unwrap_or(0);
                        let info = match file.shaders.get(h) {
                            None => ShaderInfo { stage, user_data: Vec::new(), root_views: Vec::new(), rv_kind: Vec::new(), tables: Tables::default(), err: Some("the container is not in the trace".into()) },
                            Some(bytes) => match tessera_shaders::translate(bytes) {
                                Ok(t) => {
                                    let s = &t.shader;
                                    let mut rv: Vec<u8> = s.root_cbvs.iter().chain(&s.root_srvs).chain(&s.root_uavs).copied().collect();
                                    rv.sort_unstable();
                                    rv.dedup();
                                    ShaderInfo { stage, user_data: s.user_data.iter().map(|u| (u.index, u.slot, u.root, u.dword)).collect(), root_views: rv, rv_kind: s.root_srvs.iter().map(|&i| (i, 0u8)).chain(s.root_uavs.iter().map(|&i| (i, 1u8))).chain(s.root_cbvs.iter().map(|&i| (i, 2u8))).collect(), tables: crate::reach::tables_of(bytes).unwrap_or_default(), err: None }
                                }
                                Err(e) => ShaderInfo { stage, user_data: Vec::new(), root_views: Vec::new(), rv_kind: Vec::new(), tables: Tables::default(), err: Some(e.to_string()) },
                            },
                        };
                        out.lock().unwrap_or_else(|p| p.into_inner()).push((*h, info));
                    }
                });
            }
        });
        for (h, i) in out.into_inner().unwrap_or_default() {
            self.info.insert(h, i);
        }
    }

    fn contains(&self, a: u64, len: u64) -> bool {
        a >= self.mapped.0 && a.checked_add(len).is_some_and(|e| e <= self.mapped.1)
    }

    /// Checks a range of title memory the GPU will read or write, tallies where it lies and records a case
    /// when it is outside the mapped range (the replay's `gpu_view` refuses it). Returns false then.
    fn range(&mut self, class: &'static str, at: &str, binding: &str, addr: u64, len: u64) -> bool {
        let c = self.mem.range(addr, len);
        self.tally(class, c.label());
        match c {
            RangeClass::Outside => {
                self.case(format!("{class}: range outside the mapped range"), at.into(), String::new(), binding.into(), format!("{addr:#x}+{len:#x}"), format!("{:#x}..{:#x}", self.mapped.0, self.mapped.1));
                false
            }
            RangeClass::Unmapped => {
                self.case(format!("{class}: no page of the range is mapped"), at.into(), String::new(), binding.into(), format!("{addr:#x}+{len:#x}"), "mapped pages".into());
                true
            }
            RangeClass::PartlyUnmapped => {
                self.case(format!("{class}: some pages of the range are unmapped"), at.into(), String::new(), binding.into(), format!("{addr:#x}+{len:#x}"), "mapped pages".into());
                true
            }
            _ => true,
        }
    }

    fn rtv(&mut self, at: &str, v: &RtvView, depth: bool) -> Option<Rt> {
        if v.resource.is_null() {
            return None;
        }
        let Some(c) = self.objs.resources.get(&v.resource).copied() else {
            self.tally("render target view", "resource never created");
            self.case("render target view: resource never created", at.into(), String::new(), format!("{:?}", v.resource), "-".into(), "a resource".into());
            return None;
        };
        if !matches!(c.dimension, 2..=4) {
            self.tally("render target view", format!("resource is not a texture (dimension {})", c.dimension));
            self.case("render target view: resource is not a texture", at.into(), String::new(), format!("{:?}", v.resource), format!("dimension {}", c.dimension), "2..4".into());
            return None;
        }
        let Some(img_fmt) = vk_format_for(c.format, c.flags & 2 != 0) else {
            self.tally("render target view", format!("format {} has no Vulkan equivalent", c.format));
            self.case("render target view: format has no Vulkan equivalent", at.into(), String::new(), format!("{:?}", v.resource), format!("format {}", c.format), "known formats".into());
            return None;
        };
        let (mip, layer) = if v.described != 0 {
            if depth { (v.desc[3], if v.desc[1] == 4 { v.desc[4] } else { 0 }) } else { (v.desc[2], if v.desc[1] == 5 { v.desc[3] } else { 0 }) }
        } else {
            (0, 0)
        };
        let max_mips = 64 - c.width.max(u64::from(c.height)).leading_zeros();
        let mips = c.mip_levels.clamp(1, max_mips.max(1));
        if mip >= mips || layer >= c.depth_or_array_size.max(1) {
            self.tally("render target view", "mip or slice beyond the image (clamped by the replay)");
            self.case("render target view: mip or slice beyond the image", at.into(), String::new(), format!("{:?}", v.resource), format!("mip {mip} slice {layer}"), format!("{mips} mips, {} slices", c.depth_or_array_size.max(1)));
        }
        let mip = mip.min(mips - 1);
        let view_fmt = if v.described != 0 && v.desc[0] != 0 { vk_format_for(v.desc[0], depth) } else { None };
        let same = |a: vk::Format, b: vk::Format| crate::descriptors::typed_element_bytes(a) == crate::descriptors::typed_element_bytes(b);
        let vk = match view_fmt {
            Some(f) if !depth && f != img_fmt && same(f, img_fmt) => f,
            _ => img_fmt,
        };
        if c.sample_count > 1 {
            self.tally("render target view", "multisampled image");
        } else {
            self.tally("render target view", if depth { "depth view ok" } else { "colour view ok" });
        }
        if c.flags & if depth { 2 } else { 1 } == 0 {
            self.tally("render target view", "resource flags do not allow this use (no render target / depth bit)");
            self.case("render target view: resource flags do not allow this use", at.into(), String::new(), format!("{:?}", v.resource), format!("flags {:#x}", c.flags), if depth { "bit 1" } else { "bit 0" }.into());
        }
        Some(Rt { res: v.resource, vk, w: (c.width >> mip).max(1), h: u64::from((c.height >> mip).max(1)), samples: c.sample_count.max(1) })
    }

    fn mark_written(&mut self, r: &Rt) {
        let f = self.frame;
        if self.written[f].insert(r.res) {
            let kind = if is_depth_format(r.vk) { "depth" } else { "colour" };
            self.tally("target written", format!("{kind} {} dump {}", format_label(r.vk), if dump_supported(r.vk) { "handled" } else { "NOT handled" }));
        }
    }

    fn walk(&mut self, exec: u64, index: usize, tag: u32, words: &[u64]) -> Result<(), RenderError> {
        let mut ls = Ls::new(ObjectId::NULL);
        self.flow.rec = index;
        for (n, rec) in RecordReader::new(words).enumerate() {
            self.flow.command = n;
            let rec = rec.map_err(|e| RenderError::Trace(e.to_string()))?;
            self.op(rec.opcode);
            let Some(call) = AnyCall::decode(rec.opcode, rec.args) else { continue };
            let at = |draw: u64| format!("execute {exec} recording {index} (trace recording {tag}) record {n} {:?} draw/dispatch #{draw}", rec.opcode);
            let here = at(self.draw_no);
            self.note_shape_input(exec, &call);
            match &call {
                AnyCall::Reset(r) => ls = Ls::new(r.pipeline),
                AnyCall::ResetX(r) => ls = Ls::new(r.pipeline),
                AnyCall::SetPipelineState(p) => ls.pipeline = p.pipeline,
                AnyCall::SetGraphicsRoot32BitConstants(r) => set_consts(&mut ls.gfx, r.slot, r.offset, r.values.iter()),
                AnyCall::SetComputeRoot32BitConstants(r) => set_consts(&mut ls.cmp, r.slot, r.offset, r.values.iter()),
                AnyCall::SetGraphicsRoot32BitConstant(r) => set_consts(&mut ls.gfx, r.slot, r.offset, std::iter::once(r.value)),
                AnyCall::SetComputeRoot32BitConstant(r) => set_consts(&mut ls.cmp, r.slot, r.offset, std::iter::once(r.value)),
                AnyCall::SetGraphicsRootDescriptorTable(r) => set_slot(&mut ls.gfx.table, r.slot, r.handle),
                AnyCall::SetComputeRootDescriptorTable(r) => set_slot(&mut ls.cmp.table, r.slot, r.handle),
                AnyCall::SetGraphicsRootConstantBufferView(r) => set_slot(&mut ls.gfx.view, r.slot, r.address),
                AnyCall::SetGraphicsRootShaderResourceView(r) => set_slot(&mut ls.gfx.view, r.slot, r.address),
                AnyCall::SetGraphicsRootUnorderedAccessView(r) => {
                    set_slot(&mut ls.gfx.view, r.slot, r.address);
                    self.note_root_uav(r.address);
                }
                AnyCall::SetComputeRootConstantBufferView(r) => set_slot(&mut ls.cmp.view, r.slot, r.address),
                AnyCall::SetComputeRootShaderResourceView(r) => set_slot(&mut ls.cmp.view, r.slot, r.address),
                AnyCall::SetComputeRootUnorderedAccessView(r) => {
                    set_slot(&mut ls.cmp.view, r.slot, r.address);
                    self.note_root_uav(r.address);
                }
                AnyCall::SetDescriptorHeaps(h) => {
                    ls.view_heap = None;
                    ls.sampler_heap = None;
                    for id in &h.heaps[..(h.count as usize).min(2)] {
                        match self.heaps.get(id).map(|d| d.kind) {
                            Some(0) => {
                                ls.view_heap = Some(*id);
                                if !self.used_view_heaps.contains(id) {
                                    self.used_view_heaps.push(*id);
                                }
                            }
                            Some(1) => {
                                ls.sampler_heap = Some(*id);
                                if !self.used_sampler_heaps.contains(id) {
                                    self.used_sampler_heaps.push(*id);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                AnyCall::RSSetViewports(v) => {
                    self.tally("viewports per call", format!("{}", v.viewports.len()));
                    if let Some(vp) = v.viewports.get(0) {
                        self.viewport_sanity(&here, &vp);
                        ls.viewport = Some(vp);
                        ls.viewport_before_targets = true;
                    }
                }
                AnyCall::RSSetScissorRects(s) => {
                    self.tally("scissors per call", format!("{}", s.rects.len()));
                    if let Some(r) = s.rects.get(0) {
                        if r.left < 0 || r.top < 0 {
                            self.tally("scissor", "negative corner (cut at 0 by the replay; vkCmdSetScissor forbids negative offsets)");
                            self.case("scissor: negative corner", here.clone(), String::new(), "RSSetScissorRects".into(), format!("{},{},{},{}", r.left, r.top, r.right, r.bottom), "offsets >= 0".into());
                        }
                        if r.right <= r.left || r.bottom <= r.top {
                            self.tally("scissor", "empty rectangle (draws are discarded)");
                            self.case("scissor: empty rectangle", here.clone(), String::new(), "RSSetScissorRects".into(), format!("{},{},{},{}", r.left, r.top, r.right, r.bottom), "right > left, bottom > top".into());
                        }
                        ls.scissor = Some(r);
                    }
                }
                AnyCall::OMSetBlendFactor(b) => ls.blend_factor = (b.present != 0).then_some(b.factor),
                AnyCall::OMSetStencilRef(r) => ls.stencil_ref = r.value,
                AnyCall::OMSetDepthBoundsX(b) => ls.depth_bounds = Some((b.min, b.max)),
                AnyCall::IASetPrimitiveTopology(t) => {
                    ls.topology = t.topology;
                    let ok = (1..=5).contains(&t.topology);
                    self.tally("topology", format!("{} {}", t.topology, if ok { "translated" } else { "NOT translated (counted, topology keeps its old value)" }));
                    if !ok {
                        self.case("topology: value the replay does not translate", here.clone(), String::new(), "IASetPrimitiveTopology".into(), t.topology.to_string(), "1..5".into());
                    }
                }
                AnyCall::IASetIndexBuffer(ib) => {
                    if ib.present != 0 {
                        let size = u64::from(ib.size).max(1);
                        self.tally("index format", format!("{} {}", ib.format, if matches!(ib.format, 57 | 42) { "translated" } else { "NOT translated" }));
                        if !matches!(ib.format, 57 | 42) {
                            self.case("index buffer: format the replay does not translate", here.clone(), String::new(), "IASetIndexBuffer".into(), ib.format.to_string(), "57 or 42".into());
                        }
                        self.range("index buffer view", &here, "IASetIndexBuffer", ib.address, size);
                        ls.index_bound = true;
                        ls.ib = Some((ib.address, ib.size, ib.format));
                        ls.index_view = Some((size, if ib.format == 42 { 4 } else { 2 }));
                    }
                }
                AnyCall::IASetVertexBuffers(vb) => {
                    for i in 0..(vb.count as usize).min(32) {
                        let slot = vb.start_slot as usize + i;
                        if slot < 32 {
                            if ls.vbs.len() <= slot {
                                ls.vbs.resize(slot + 1, (0, 0, 0));
                            }
                            ls.vbs[slot] = (vb.views[i].address, vb.views[i].size, vb.views[i].stride);
                        }
                    }
                    for i in 0..(vb.count as usize).min(32) {
                        let v = vb.views[i];
                        self.range("vertex buffer view", &here, &format!("slot {}", vb.start_slot as usize + i), v.address, u64::from(v.size).max(1));
                        if v.size == 0 {
                            self.tally("vertex buffer view", "size 0 (the replay binds 1 byte)");
                        }
                    }
                }
                AnyCall::OMSetRenderTargets(r) => {
                    ls.rts = [None; 8];
                    ls.rt_count = r.count;
                    ls.rt_missing = 0;
                    let mut k = 0;
                    for i in 0..r.count as usize {
                        if r.present_mask >> i & 1 != 0 {
                            if let Some(v) = r.views.get(k) {
                                ls.rts[i] = self.rtv(&here, &v, false);
                                if ls.rts[i].is_none() {
                                    ls.rt_missing += 1;
                                }
                            }
                            k += 1;
                        }
                    }
                    ls.dsv = if r.depth_present != 0 { r.views.get(k).and_then(|v| self.rtv(&here, &v, true)) } else { None };
                    self.tally("OMSetRenderTargets", format!("{} colour, depth {}", r.present_mask.count_ones(), if r.depth_present != 0 { "yes" } else { "no" }));
                    ls.viewport_before_targets = false;
                }
                AnyCall::ClearRenderTargetView(c) => {
                    let t = self.rtv(&here, &c.view, false);
                    let acc = self.flow_tex(c.view.resource, "clear");
                    self.flow_simple("clear colour", Vec::new(), acc);
                    self.tally("clear", format!("colour clear{} of {}", if !c.rects.is_empty() { " with rectangles (whole subresource cleared)" } else { "" }, t.map_or("an unusable target".to_string(), |t| format_label(t.vk))));
                    if let Some(t) = t {
                        self.mark_written(&t);
                    }
                }
                AnyCall::ClearDepthStencilView(c) => {
                    let t = self.rtv(&here, &c.view, true);
                    let acc = self.flow_tex(c.view.resource, "clear");
                    self.flow_simple("clear depth", Vec::new(), acc);
                    self.tally("clear", format!("depth/stencil clear (flags {}){} of {}", c.flags, if !c.rects.is_empty() { " with rectangles (whole subresource cleared)" } else { "" }, t.map_or("an unusable target".to_string(), |t| format_label(t.vk))));
                    if let Some(t) = t {
                        self.mark_written(&t);
                    }
                }
                AnyCall::DrawInstanced(_) | AnyCall::DrawIndexedInstanced(_) | AnyCall::DispatchMesh(_) | AnyCall::DispatchMeshX(_) => {
                    match &call {
                        AnyCall::DrawInstanced(_) => self.note_ia_page_kinds(&ls, IndirectKind::Draw),
                        AnyCall::DrawIndexedInstanced(_) => self.note_ia_page_kinds(&ls, IndirectKind::DrawIndexed),
                        AnyCall::DispatchMeshX(m) if m.indirect != 0 => self.note_unsized_page_kind_range(),
                        _ => {}
                    }
                    let k = self.draw_no;
                    self.draw_no += 1;
                    self.draws += 1;
                    let name = rec.opcode.name().to_string();
                    let mut pre_drop: Option<String> = None;
                    if let AnyCall::DispatchMeshX(m) = &call
                        && m.indirect != 0
                    {
                        pre_drop = Some("DispatchMeshX with an indirect arguments address (not translated)".into());
                    }
                    if matches!(call, AnyCall::DrawIndexedInstanced(_)) && !ls.index_bound {
                        self.tally("draw state", "indexed draw with no index buffer set in this list");
                    }
                    let drop = self.check(&at(k), k, &ls, true, &name, "direct");
                    let nid = self.flow.nodes.len();
                    self.finish_draw(&ls, true, &name, "direct", pre_drop.or(drop));
                    self.pass_note(&ls, &call, &here, nid);
                }
                AnyCall::Dispatch(_) | AnyCall::DispatchX(_) => {
                    let k = self.draw_no;
                    self.draw_no += 1;
                    self.dispatches += 1;
                    if let AnyCall::DispatchX(d) = &call {
                        self.tally("DispatchX flags", format!("{:#x}{}", d.flags, if d.flags & 0x20 != 0 { " (counted in threads: converted to groups by the shader's local size)" } else { "" }));
                    }
                    let name = rec.opcode.name().to_string();
                    let drop = self.check(&at(k), k, &ls, false, &name, "direct");
                    self.finish_draw(&ls, false, &name, "direct", drop);
                }
                AnyCall::ExecuteIndirect(e) => {
                    self.note_indirect_page_kinds(e);
                    let k = self.draw_no;
                    self.draw_no += 1;
                    let at_s = at(k);
                    let sig = self.sigs.get(&e.signature).cloned();
                    let (kind, mut pre_drop) = match &sig {
                        None => (None, Some("the command signature was never created".to_string())),
                        Some((_, a)) if a.len() != 1 => (None, Some(format!("command signature with {} arguments (not translated)", a.len()))),
                        Some((_, a)) if crate::indirect::Kind::from_type(a[0]).is_none() => (Some(a[0]), Some(format!("command signature argument type {} (not translated)", a[0]))),
                        Some((_, a)) => (Some(a[0]), None),
                    };
                    if let Some(kind) = kind.and_then(IndirectKind::from_type) {
                        self.note_ia_page_kinds(&ls, kind);
                    }
                    let compute = match kind {
                        Some(2 | 105) => true,
                        Some(_) => false,
                        None => self.pipelines.get(&ls.pipeline).is_some_and(|p| p.compute),
                    };
                    if compute {
                        self.dispatches += 1;
                    } else {
                        self.draws += 1;
                    }
                    let label = format!("ExecuteIndirect type {}", kind.map_or("?".to_string(), |k| k.to_string()));
                    if pre_drop.is_some() {
                        // `lists.rs` `execute_indirect` returns before `prepare`: nothing else is checked.
                        self.finish_draw(&ls, !compute, &label, "indirect", pre_drop);
                        continue;
                    }
                    let mut arg_range: Option<(u64, u64)> = None;
                    if pre_drop.is_none() {
                        // Argument and count buffers.
                        let (stride, _) = sig.as_ref().map_or((0, 0), |(s, _)| (*s, 0));
                        let max = e.max_count.max(1);
                        let args = self.objs.resources.get(&e.arguments).copied();
                        match args {
                            None => {
                                self.case("indirect: argument buffer is not a resource of the trace", at_s.clone(), String::new(), format!("{:?}", e.arguments), "-".into(), "a buffer".into());
                                pre_drop = Some("the argument buffer is not a resource of the trace".into());
                            }
                            Some(a) => {
                                let span = u64::from(stride) * u64::from(max);
                                let addr = a.address + e.arg_offset;
                                arg_range = Some((addr, span.max(1)));
                                self.flow_pre_read(addr, span.max(1), "indirect arguments");
                                if a.dimension != 1 {
                                    self.case("indirect: argument resource is not a buffer", at_s.clone(), String::new(), format!("{:?}", e.arguments), format!("dimension {}", a.dimension), "1".into());
                                }
                                if e.arg_offset + span > a.width {
                                    self.case("indirect: argument range runs past its buffer", at_s.clone(), String::new(), format!("{:?}", e.arguments), format!("offset {:#x} + {} x {} bytes", e.arg_offset, max, stride), format!("buffer {:#x} bytes", a.width));
                                }
                                if !self.range("indirect arguments", &at_s, "argument buffer", addr, span.max(1)) {
                                    pre_drop = Some("the indirect argument buffer is outside the mirror".into());
                                }
                            }
                        }
                        if !e.count.is_null() {
                            match self.objs.resources.get(&e.count).copied() {
                                None => self.case("indirect: count buffer is not a resource of the trace", at_s.clone(), String::new(), format!("{:?}", e.count), "-".into(), "a buffer".into()),
                                Some(c) => {
                                    self.flow_pre_read(c.address + e.count_offset, 4, "indirect count");
                                    if !self.range("indirect count", &at_s, "count buffer", c.address + e.count_offset, 4) {
                                        pre_drop.get_or_insert("the indirect count buffer is outside the mirror".into());
                                    }
                                }
                            }
                        }
                        self.tally("indirect", format!("{label}: {}, max_count {}", if e.count.is_null() { "no count buffer" } else { "count buffer" }, if max == 1 { "1" } else if max <= 16 { "2..16" } else if max <= 1024 { "17..1024" } else { ">1024" }));
                        self.indirect_commands[self.frame] += u64::from(max);
                        if let (Some((addr, span)), Some(t)) = (arg_range, kind) {
                            self.indirect_args(&at_s, t, &ls, addr, span, stride, max, !e.count.is_null());
                        }
                        if kind == Some(2) && !e.count.is_null() {
                            self.tally("indirect", "counted dispatch: the GPU clamp applies the count");
                        }
                    }
                    let drop = self.check(&at_s, k, &ls, !compute, &label, "indirect");
                    let nid = self.flow.nodes.len();
                    self.finish_draw(&ls, !compute, &label, "indirect", pre_drop.or(drop));
                    if !compute {
                        self.pass_note(&ls, &call, &at_s, nid);
                    }
                }
                AnyCall::CopyBufferRegion(c) => {
                    let (d, s) = (self.objs.resources.get(&c.dst).copied(), self.objs.resources.get(&c.src).copied());
                    if let Some(s) = s.filter(|s| s.dimension == 1) {
                        let address = if s.address == 0 { 0 } else { s.address.saturating_add(c.src_offset) };
                        self.note_page_kind_range("buffer copy source", address, c.len);
                    } else {
                        self.note_unsized_page_kind_range();
                    }
                    match (d, s) {
                        (Some(d), Some(s)) if d.dimension == 1 && s.dimension == 1 => {
                            self.tally("copy", "CopyBufferRegion buffer to buffer");
                            if c.dst_offset + c.len > d.width || c.src_offset + c.len > s.width {
                                self.case("copy: buffer range runs past its resource", here.clone(), String::new(), "CopyBufferRegion".into(), format!("dst {:#x}+{:#x} of {:#x}, src {:#x}+{:#x} of {:#x}", c.dst_offset, c.len, d.width, c.src_offset, c.len, s.width), "within the buffers".into());
                            }
                            self.range("copy source", &here, "CopyBufferRegion src", s.address + c.src_offset, c.len);
                            self.range("copy destination", &here, "CopyBufferRegion dst", d.address + c.dst_offset, c.len);
                            self.ind.copied.add(d.address + c.dst_offset, c.len);
                            let (r, w) = (self.flow_buf(s.address + c.src_offset, c.len, "copy source"), self.flow_buf(d.address + c.dst_offset, c.len, "copy destination"));
                            self.flow_simple("copy buffer", r, w);
                        }
                        (Some(_), Some(_)) => self.tally("copy", "CopyBufferRegion between textures (not translated)"),
                        _ => {
                            self.tally("copy", "CopyBufferRegion naming a resource the trace never created (not translated)");
                            self.case("copy: resource never created", here.clone(), String::new(), "CopyBufferRegion".into(), format!("{:?} {:?}", c.dst, c.src), "known resources".into());
                        }
                    }
                }
                AnyCall::CopyMemoryToMemoryX(c) => {
                    self.note_page_kind_range("address copy source", c.src, c.len);
                    self.tally("copy", "CopyMemoryToMemoryX address to address");
                    self.range("copy source", &here, "CopyMemoryToMemoryX src", c.src, c.len);
                    self.range("copy destination", &here, "CopyMemoryToMemoryX dst", c.dst, c.len);
                    self.ind.copied.add(c.dst, c.len);
                    let (r, w) = (self.flow_buf(c.src, c.len, "copy source"), self.flow_buf(c.dst, c.len, "copy destination"));
                    self.flow_simple("copy memory", r, w);
                }
                AnyCall::CopyResource(c) => self.copy_resource(&here, c.dst, c.src),
                AnyCall::CopyResourceX(c) => self.copy_resource(&here, c.dst, c.src),
                AnyCall::CopyTextureRegion(c) => self.copy_texture(&here, &c.dst, &c.src, c.source_box.is_some()),
                AnyCall::CopyTextureRegionX(c) => self.copy_texture(&here, &c.dst, &c.src, c.source_box.is_some()),
                AnyCall::Write32BitValueBottomOfPipeX(w) => {
                    self.tally("write value", "Write32BitValueBottomOfPipeX");
                    self.range("write value address", &here, "Write32", w.address, 4);
                    self.ind.copied.add(w.address, 4);
                    let a = self.flow_buf(w.address, 4, "value write");
                    self.flow_simple("write 32", Vec::new(), a);
                }
                AnyCall::Write64BitValueBottomOfPipeX(w) => {
                    self.tally("write value", "Write64BitValueBottomOfPipeX");
                    self.range("write value address", &here, "Write64", w.address, 8);
                    self.ind.copied.add(w.address, 8);
                    let a = self.flow_buf(w.address, 8, "value write");
                    self.flow_simple("write 64", Vec::new(), a);
                }
                AnyCall::ResolveSubresource(r) => {
                    let status = if !resolve::enabled() {
                        "resolve disabled by TESSERA_RESOLVE_SUBRESOURCE=0"
                    } else if let (Some(src), Some(dst)) = (self.objs.resources.get(&r.src), self.objs.resources.get(&r.dst)) {
                        match resolve::plan(r, src, dst) {
                            Ok(_) => "2D colour resolve candidate (device support unchecked)",
                            Err(reason) => reason,
                        }
                    } else {
                        "resolve names a resource that was not created"
                    };
                    let describe = |id| self.objs.resources.get(&id).map_or_else(
                        || "unknown".into(),
                        |resource| format!("format {} samples {}", resource.format, resource.sample_count),
                    );
                    self.tally("resolve", format!("ResolveSubresource {} -> {} ({status})", describe(r.src), describe(r.dst)));
                }
                AnyCall::ResourceBarrier(b) => {
                    for x in b.barriers.iter() {
                        let kind = match x.kind {
                            0 => "transition",
                            1 => "aliasing",
                            2 => "unordered access",
                            _ => "other",
                        };
                        let global = x.kind != 0 || x.before != x.after;
                        self.tally("barrier", format!("ResourceBarrier {kind}{}", if global { " -> one global barrier" } else { " (same state, no barrier)" }));
                    }
                }
                AnyCall::Barrier(b) => self.add("barrier", "Barrier (enhanced) groups -> one global barrier per call".into(), u64::from(b.groups)),
                AnyCall::OMSetSampleMaskX(m) if !(m.mask == u64::MAX || m.mask == 0xffff_ffff) => {
                    self.tally("sample mask", format!("{:#x} (not all ones: not translated)", m.mask));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// A root unordered-access view names a buffer the GPU may write: the buffer resource that holds the address, else one page.
    fn note_root_uav(&mut self, a: u64) {
        if a == 0 {
            return;
        }
        match self.buffers.range(..=a).next_back() {
            Some((s, l)) if a < s + l => self.ind.uav_root.add(*s, *l),
            _ => self.ind.uav_root.add(a, PAGE_SIZE),
        }
    }

    fn viewport_sanity(&mut self, at: &str, v: &Viewport) {
        let mut bad = Vec::new();
        if v.width.is_nan() || v.height.is_nan() || v.x.is_nan() || v.y.is_nan() {
            bad.push("NaN");
        }
        if v.width <= 0.0 || v.height == 0.0 {
            bad.push("empty or negative width/height");
        }
        if v.width > 16384.0 || v.height.abs() > 16384.0 {
            bad.push("larger than 16384 (the Vulkan minimum for maxViewportDimensions; this device's limit was not queried)");
        }
        if !(0.0..=1.0).contains(&v.min_depth) || !(0.0..=1.0).contains(&v.max_depth) {
            bad.push("depth range outside 0..1");
        }
        if v.min_depth > v.max_depth {
            bad.push("min depth above max depth");
        }
        if bad.is_empty() {
            self.tally("viewport", "sane");
        }
        for b in bad {
            self.tally("viewport", b);
            self.case(format!("viewport: {b}"), at.into(), String::new(), "RSSetViewports".into(), format!("x {} y {} w {} h {} z {}..{}", v.x, v.y, v.width, v.height, v.min_depth, v.max_depth), "see kind".into());
        }
    }

    fn copy_resource(&mut self, at: &str, dst: ObjectId, src: ObjectId) {
        let (d, s) = (self.objs.resources.get(&dst).copied(), self.objs.resources.get(&src).copied());
        match s {
            Some(s) if s.dimension == 1 => self.note_page_kind_range("buffer copy source", s.address, s.width),
            Some(s) if matches!(s.dimension, 2..=4) => self.note_texture_copy_page_kinds(&s),
            _ => self.note_unsized_page_kind_range(),
        }
        match (d, s) {
            (Some(d), Some(s)) if d.dimension == 1 && s.dimension == 1 => {
                self.tally("copy", "CopyResource buffer to buffer");
                let len = d.width.min(s.width);
                self.range("copy source", at, "CopyResource src", s.address, len);
                self.range("copy destination", at, "CopyResource dst", d.address, len);
                self.ind.copied.add(d.address, len);
                let (r, w) = (self.flow_buf(s.address, len, "copy source"), self.flow_buf(d.address, len, "copy destination"));
                self.flow_simple("copy resource (buffers)", r, w);
            }
            (Some(d), Some(s)) if d.dimension >= 2 && s.dimension >= 2 => {
                let same = d.format == s.format && d.width == s.width && d.height == s.height && d.depth_or_array_size == s.depth_or_array_size;
                self.tally("copy", format!("CopyResource texture to texture{}", if same { "" } else { " of different shape (not translated)" }));
                if !same {
                    self.case("copy: texture shapes differ", at.into(), String::new(), "CopyResource".into(), format!("{}x{} f{} vs {}x{} f{}", d.width, d.height, d.format, s.width, s.height, s.format), "equal".into());
                }
                if same {
                    let (r, w) = (self.flow_tex(src, "copy source"), self.flow_tex(dst, "copy destination"));
                    self.flow_simple("copy resource (textures)", r, w);
                }
            }
            (Some(_), Some(_)) => self.tally("copy", "CopyResource between a buffer and a texture (not translated)"),
            _ => {
                self.tally("copy", "CopyResource naming a resource the trace never created (not translated)");
                self.case("copy: resource never created", at.into(), String::new(), "CopyResource".into(), format!("{dst:?} {src:?}"), "known resources".into());
            }
        }
    }

    fn copy_texture(&mut self, at: &str, dst: &CopyLocation, src: &CopyLocation, boxed: bool) {
        let (d, s) = (self.objs.resources.get(&dst.resource).copied(), self.objs.resources.get(&src.resource).copied());
        if self.page_kinds.is_some() && self.frame == 0 {
            match s {
                Some(s) if s.dimension == 1 && src.kind == 1 => {
                    // shortcut: count the full pitched footprint. A source box can touch fewer rows or slices.
                    let len = victory_formats::texture::format(src.format).and_then(|format| {
                        let rows = src.height.max(1).div_ceil(format.block);
                        (u64::from(src.row_pitch) * u64::from(rows)).checked_mul(u64::from(src.depth.max(1)))
                    });
                    if let Some(len) = len {
                        let address = if s.address == 0 { 0 } else { s.address.saturating_add(src.offset_or_subresource) };
                        self.note_page_kind_range("footprint copy source", address, len);
                    } else {
                        self.note_unsized_page_kind_range();
                    }
                }
                Some(s) if matches!(s.dimension, 2..=4) => self.note_texture_copy_page_kinds(&s),
                _ => self.note_unsized_page_kind_range(),
            }
        }
        let (Some(d), Some(s)) = (d, s) else {
            self.tally("copy", "CopyTextureRegion naming a resource the trace never created (not translated)");
            self.case("copy: resource never created", at.into(), String::new(), "CopyTextureRegion".into(), format!("{:?} {:?}", dst.resource, src.resource), "known resources".into());
            return;
        };
        let (dbuf, sbuf) = (d.dimension == 1, s.dimension == 1);
        let form = |l: &CopyLocation| if l.kind == 1 { "footprint" } else { "subresource" };
        let label = format!("CopyTextureRegion {} {} <- {} {}{}", if dbuf { "buffer" } else { "texture" }, form(dst), if sbuf { "buffer" } else { "texture" }, form(src), if boxed { " with source box" } else { "" });
        let ok = match (dbuf, sbuf) {
            (false, true) => src.kind == 1,
            (true, false) => dst.kind == 1,
            (false, false) => true,
            _ => false,
        };
        self.tally("copy", format!("{label}{}", if ok { "" } else { " (not translated)" }));
        if !ok {
            self.case("copy: form the replay does not translate", at.into(), String::new(), "CopyTextureRegion".into(), label.clone(), "footprint<->texture or texture<->texture".into());
        }
        if ok && !dbuf && !sbuf {
            let (r, w) = (self.flow_tex(src.resource, "copy source"), self.flow_tex(dst.resource, "copy destination"));
            self.flow_simple("copy texture to texture", r, w);
        }
        if ok && (dbuf != sbuf) {
            let (buf_res, loc, tex) = if sbuf { (s, src, d) } else { (d, dst, s) };
            let fmt_ok = victory_formats::texture::format(loc.format).is_some();
            if !fmt_ok {
                self.tally("copy", format!("footprint of format {} (no console layout: not translated)", loc.format));
                self.case("copy: footprint format unknown to victory-formats", at.into(), String::new(), "CopyTextureRegion".into(), format!("format {}", loc.format), "known formats".into());
            }
            if loc.row_pitch == 0 {
                self.case("copy: footprint with a zero row pitch", at.into(), String::new(), "CopyTextureRegion".into(), "row pitch 0".into(), ">0".into());
            }
            let rows = u64::from(loc.height.max(1));
            let need = u64::from(loc.row_pitch) * rows * u64::from(loc.depth.max(1));
            let addr = buf_res.address + loc.offset_or_subresource;
            self.range(if sbuf { "copy source" } else { "copy destination" }, at, "CopyTextureRegion footprint", addr, need.max(1));
            if dbuf {
                self.ind.copied.add(addr, need.max(1));
            }
            let b = self.flow_buf(addr, need, if dbuf { "copy destination" } else { "copy source" });
            if dbuf {
                let r = self.flow_tex(src.resource, "copy source");
                if self.flow.small_rgba32f {
                    let label = format!("copy texture to buffer {:#x} offset {:#x}", dst.resource.0, loc.offset_or_subresource);
                    self.flow_simple(&label, r, b);
                } else {
                    self.flow_simple("copy texture to buffer", r, b);
                }
            } else {
                let w = self.flow_tex(dst.resource, "copy destination");
                self.flow_simple("copy buffer to texture", b, w);
            }
            if vk_format_for(tex.format, tex.flags & 2 != 0).is_none() {
                self.case("copy: texture format has no Vulkan equivalent", at.into(), String::new(), "CopyTextureRegion".into(), format!("format {}", tex.format), "known formats".into());
            }
        }
    }

    /// Counts the outcome of a draw or dispatch.
    fn finish_draw(&mut self, ls: &Ls, graphics: bool, call: &str, direct: &str, drop: Option<String>) {
        let dropped = drop.clone();
        let kind = self.pipelines.get(&ls.pipeline).map_or("pipeline never created", |p| p.kind);
        self.tally("draw", format!("{kind} | {direct} | {call}"));
        match drop {
            None => self.tally("draw outcome", format!("{kind} | {direct}: would run")),
            Some(why) => self.tally("draw outcome", format!("{kind} | {direct}: dropped: {why}")),
        }
        self.note_shader_page_kinds(ls, graphics);
        self.note_shape(ls, kind, direct, call);
        self.flow_draw(ls, graphics, call, direct, &dropped);
    }

    fn note_page_kind_range(&mut self, usage: &'static str, address: u64, len: u64) {
        if let Some(kinds) = self.page_kinds.as_mut().filter(|_| self.frame == 0) {
            kinds.add(&self.mem, usage, address, len, 1);
        }
    }

    fn note_unsized_page_kind_range(&mut self) {
        if let Some(kinds) = self.page_kinds.as_mut().filter(|_| self.frame == 0) {
            kinds.unsized_ranges += 1;
        }
    }

    fn note_texture_copy_page_kinds(&mut self, src: &CreateResource) {
        if self.page_kinds.is_none() || self.frame != 0 {
            return;
        }
        // shortcut: count the resource footprint. A copy can name only one subresource or box.
        if let Some(len) = title_texture_bytes(src) {
            self.note_page_kind_range("texture copy source", src.address, len);
        } else {
            self.note_unsized_page_kind_range();
        }
    }

    fn note_ia_page_kinds(&mut self, ls: &Ls, kind: IndirectKind) {
        if self.page_kinds.is_none() || self.frame != 0 {
            return;
        }
        if matches!(kind, IndirectKind::Draw | IndirectKind::DrawIndexed) {
            for &(address, size, _) in &ls.vbs {
                self.note_page_kind_range("vertex buffer", address, u64::from(size));
            }
        }
        if kind == IndirectKind::DrawIndexed && let Some((address, size, _)) = ls.ib {
            self.note_page_kind_range("index buffer", address, u64::from(size));
        }
    }

    fn note_indirect_page_kinds(&mut self, call: &ExecuteIndirect) {
        let Some(kinds) = self.page_kinds.as_mut().filter(|_| self.frame == 0) else { return };
        let args = self.objs.resources.get(&call.arguments);
        if let (Some(args), Some((stride, _))) = (args, self.sigs.get(&call.signature))
            && *stride != 0
        {
            let address = if args.address == 0 { 0 } else { args.address.saturating_add(call.arg_offset) };
            kinds.add(&self.mem, "indirect arguments", address, u64::from(*stride) * u64::from(call.max_count), 1);
        } else {
            kinds.unsized_ranges += 1;
        }
        if !call.count.is_null() {
            if let Some(count) = self.objs.resources.get(&call.count) {
                let address = if count.address == 0 { 0 } else { count.address.saturating_add(call.count_offset) };
                kinds.add(&self.mem, "indirect count", address, 4, 1);
            } else {
                kinds.unsized_ranges += 1;
            }
        }
    }

    fn note_shader_page_kinds(&mut self, ls: &Ls, graphics: bool) {
        let Some(kinds) = self.page_kinds.as_mut().filter(|_| self.frame == 0) else { return };
        let Some(def) = self.pipelines.get(&ls.pipeline) else {
            kinds.unknown_shaders += 1;
            return;
        };
        let root = if graphics { &ls.gfx } else { &ls.cmp };
        let heap = ls.view_heap.and_then(|id| self.heaps.get(&id).map(|heap| (id, heap)));
        let mut roots = HashSet::new();
        let mut slots = HashSet::new();
        let mut wide = false;
        for shader in &def.shaders {
            let Some(info) = self.info.get(&shader.hash).filter(|info| info.err.is_none()) else {
                kinds.unknown_shaders += 1;
                continue;
            };
            wide |= info.tables.heap_wide;
            for &(slot, kind) in &info.rv_kind {
                if u32::from(slot) >= Layout::ROOT_VIEW_SLOTS || !roots.insert((slot, kind)) {
                    continue;
                }
                let address = root.view[usize::from(slot)];
                if address == 0 {
                    kinds.unsized_ranges += 1;
                    continue;
                }
                let (usage, kind) = [("root SRV", RootKind::Srv), ("root UAV", RootKind::Uav), ("root CBV", RootKind::Cbv)][usize::from(kind)];
                let rest = self.buffers.range(..=address).next_back()
                    .and_then(|(&start, &size)| size.checked_sub(address - start))
                    .filter(|&len| len != 0);
                let len = rest.map_or(PAGE_SIZE, |len| Caps::get().window(kind, len));
                kinds.add(&self.mem, usage, address, len, 1);
            }
            for &(slot, _, offset) in &info.tables.used {
                let index = (|| {
                    let (id, heap) = heap?;
                    let handle = *root.table.get(usize::from(slot))?;
                    if handle == 0 || heap.start == 0 || heap.flags & 1 == 0 || heap.slot_bytes == 0 {
                        return None;
                    }
                    let first = handle.checked_sub(heap.start)?;
                    let stride = u64::from(heap.slot_bytes);
                    if !first.is_multiple_of(stride) {
                        return None;
                    }
                    let index = (first / stride).checked_add(u64::from(offset))?;
                    (index < u64::from(heap.count)).then_some((id, index as u32))
                })();
                if let Some(index) = index {
                    slots.insert(index);
                } else {
                    kinds.unresolved_slots += 1;
                }
            }
        }
        kinds.wide_draws += u64::from(wide);
        for slot in slots {
            *kinds.pending_slots.entry(slot).or_default() += 1;
        }
    }

    fn resolve_page_kind_slots(&mut self) {
        let Some(kinds) = self.page_kinds.as_mut().filter(|_| self.frame == 0) else { return };
        for ((heap, slot), uses) in std::mem::take(&mut kinds.pending_slots) {
            let words = self.shadows.get(&heap).and_then(|shadow| shadow.get(slot as usize)).copied().unwrap_or_default();
            let v = classify(&self.objs, &self.mem, words, false);
            if let Some((address, len)) = v.range {
                kinds.add(&self.mem, "descriptor buffer", address, len, uses);
            } else if let Some(c) = v.res.filter(|c| matches!(c.dimension, 2..=4)) {
                if let Some(len) = title_texture_bytes(&c) {
                    kinds.add(&self.mem, "descriptor texture", c.address, len, uses);
                } else {
                    kinds.unsized_ranges += uses;
                }
            } else {
                kinds.unresolved_slots += uses;
            }
        }
    }

    /// Frame 1 only: remembers the units of a draw or dispatch and counts the other kinds of work per execute.
    fn note_shape_input(&mut self, exec: u64, call: &AnyCall<'_>) {
        if self.frame != 0 {
            return;
        }
        let (units, label): (u64, Option<String>) = match call {
            AnyCall::DrawInstanced(d) => (u64::from(d.vertex_count_per_instance) * u64::from(d.instance_count), None),
            AnyCall::DrawIndexedInstanced(d) => (u64::from(d.index_count_per_instance) * u64::from(d.instance_count), None),
            AnyCall::DispatchMesh(d) => (u64::from(d.x) * u64::from(d.y) * u64::from(d.z), None),
            AnyCall::DispatchMeshX(d) => (u64::from(d.x), None),
            AnyCall::Dispatch(d) => (u64::from(d.x) * u64::from(d.y) * u64::from(d.z), None),
            AnyCall::DispatchX(d) => (u64::from(d.x) * u64::from(d.y) * u64::from(d.z), Some(if d.flags & 0x20 != 0 { "DispatchX counts in threads (units are threads)".to_string() } else { "DispatchX counts in groups".to_string() })),
            AnyCall::ExecuteIndirect(e) => (u64::from(e.max_count.max(1)), None),
            AnyCall::Barrier(_) | AnyCall::ResourceBarrier(_) => {
                *self.shape_other.entry((exec, "barrier calls")).or_default() += 1;
                (0, None)
            }
            AnyCall::ClearRenderTargetView(_) | AnyCall::ClearDepthStencilView(_) => {
                *self.shape_other.entry((exec, "clears")).or_default() += 1;
                (0, None)
            }
            AnyCall::CopyBufferRegion(_) | AnyCall::CopyResource(_) | AnyCall::CopyResourceX(_) | AnyCall::CopyTextureRegion(_) | AnyCall::CopyTextureRegionX(_) | AnyCall::CopyMemoryToMemoryX(_) => {
                *self.shape_other.entry((exec, "copies")).or_default() += 1;
                (0, None)
            }
            AnyCall::Write32BitValueBottomOfPipeX(_) | AnyCall::Write64BitValueBottomOfPipeX(_) => {
                *self.shape_other.entry((exec, "memory value writes")).or_default() += 1;
                (0, None)
            }
            AnyCall::OMSetRenderTargets(_) => {
                *self.shape_other.entry((exec, "OMSetRenderTargets")).or_default() += 1;
                (0, None)
            }
            AnyCall::Reset(_) | AnyCall::ResetX(_) => {
                *self.shape_other.entry((exec, "recordings")).or_default() += 1;
                (0, None)
            }
            _ => (0, None),
        };
        self.cur_units = units;
        self.cur_label = label.unwrap_or_default();
    }

    /// Adds a counted draw or dispatch of frame 1 to the class of work its pipeline kind and bound targets make.
    fn note_shape(&mut self, ls: &Ls, kind: &'static str, direct: &str, call: &str) {
        if self.frame != 0 {
            return;
        }
        let class = if kind == "compute" {
            "compute".to_string()
        } else {
            let colours: Vec<String> = ls.rts.iter().enumerate().filter_map(|(i, t)| t.map(|t| format!("{i}:{}", format_label(t.vk)))).collect();
            let first = ls.rts.iter().flatten().next().or(ls.dsv.as_ref());
            let size = first.map_or("no target".to_string(), |t| format!("{}x{}{}", t.w, t.h, if t.samples > 1 { format!(" x{} samples", t.samples) } else { String::new() }));
            format!("{kind}: {size} colour [{}] depth {}", colours.join(" "), ls.dsv.map_or("none".to_string(), |t| format_label(t.vk)))
        };
        let label = if self.cur_label.is_empty() { format!("{call} ({direct})") } else { format!("{call} ({direct}) {}", self.cur_label) };
        let units = self.cur_units;
        let vp = ls.viewport.map(|v| (v.width as u32, v.height as u32));
        let e = self.shape.entry((self.exec_no, class)).or_default();
        let c = e.calls.entry(label).or_default();
        c.0 += 1;
        c.1 += units;
        c.2 = c.2.max(units);
        e.pipelines.insert(ls.pipeline);
        if let Some(v) = vp {
            *e.viewports.entry(v).or_default() += 1;
        }
    }

    /// The per-execute description of frame 1 (`TESSERA_DRY_SHAPES=all` or a list of execute numbers).
    fn print_shapes(&mut self) {
        let Ok(want) = std::env::var("TESSERA_DRY_SHAPES") else { return };
        let list: Vec<u64> = want.split(',').filter_map(|t| t.trim().parse().ok()).collect();
        let mut out = vec![String::new(), "shapes of frame 1 per execute (calls, units = vertices or indices times instances for draws, groups for dispatches and mesh dispatches (threads for DispatchX with flag 0x20), records for ExecuteIndirect)".to_string()];
        let mut execs: Vec<u64> = self.shape.keys().map(|k| k.0).chain(self.shape_other.keys().map(|k| k.0)).collect();
        execs.sort_unstable();
        execs.dedup();
        for ex in execs.into_iter().filter(|e| list.is_empty() || list.contains(e)) {
            let other: Vec<String> = self.shape_other.iter().filter(|(k, _)| k.0 == ex).map(|(k, v)| format!("{} {v}", k.1)).collect();
            out.push(format!("execute {ex}: {}", other.join(", ")));
            for ((e, class), sh) in self.shape.iter().filter(|(k, _)| k.0 == ex) {
                let _ = e;
                let total: u64 = sh.calls.values().map(|c| c.0).sum();
                out.push(format!("  {class}: {total} calls, {} distinct pipelines; viewports {:?}", sh.pipelines.len(), sh.viewports.iter().take(4).collect::<Vec<_>>()));
                for (label, (n, units, max)) in &sh.calls {
                    out.push(format!("      {label}: {n} calls, units {units}, largest {max}"));
                }
                let _ = sh.would_not_run;
            }
        }
        for l in out {
            self.line(l);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check(&mut self, at: &str, k: u64, ls: &Ls, graphics: bool, call: &str, _direct: &str) -> Option<String> {
        self.checks += 1;
        let mut drop: Option<String> = None;
        let root: &Root = if graphics { &ls.gfx } else { &ls.cmp };
        let (pipeline, view_heap, sampler_heap) = (ls.pipeline, ls.view_heap, ls.sampler_heap);
        let pid = format!("{pipeline:?}");
        let Some(def) = self.pipelines.get(&pipeline).cloned() else {
            self.case("pipeline never created", at.into(), pid, "SetPipelineState".into(), "-".into(), "-".into());
            return Some("pipeline never created".into());
        };
        if def.compute == graphics {
            self.case("pipeline kind differs from the call", at.into(), pid.clone(), "SetPipelineState".into(), format!("compute={}", def.compute), format!("call is {}", if graphics { "a draw" } else { "a dispatch" }));
            drop.get_or_insert("the bound pipeline is of the other kind".into());
        }
        if def.kind.contains("not built") || def.kind == "no shaders" {
            self.case(format!("pipeline: {}", def.kind), at.into(), pid.clone(), "SetPipelineState".into(), def.kind.into(), "VS/PS, MS/PS or CS".into());
            drop.get_or_insert(format!("pipeline: {}", def.kind));
        }
        for i in &def.state.issues {
            self.tally("pipeline state issue", i.clone());
        }
        let span_of = |h: Option<ObjectId>, heaps: &HashMap<ObjectId, CreateDescriptorHeap>| h.and_then(|h| heaps.get(&h)).map_or((0, 0, 0), |d| (d.start, d.start + u64::from(d.count) * u64::from(d.slot_bytes), d.slot_bytes));
        let view = span_of(view_heap, &self.heaps);
        let sampler = span_of(sampler_heap, &self.heaps);
        let mut needs_heap = false;
        let mut rec_words: Vec<(u32, u8, String, u64, u64)> = Vec::new();
        let mut reserved = [false; 3];
        let mut others: Vec<u32> = Vec::new();
        for s in &def.shaders {
            let Some(info) = self.info.get(&s.hash) else { continue };
            let (stage, err, user_data, root_views, tables) = (info.stage, info.err.clone(), info.user_data.clone(), info.root_views.clone(), info.tables.clone());
            let rv_kind = info.rv_kind.clone();
            if tables.heap_wide {
                self.rules.wide_draws += 1;
            }
            if let Some(e) = err {
                self.case("shader did not translate", at.into(), pid.clone(), format!("stage {stage}"), e, "-".into());
                drop.get_or_insert("a shader did not translate".into());
                continue;
            }
            let word_limit = if graphics { ROOT_DWORDS } else { 2 * ROOT_DWORDS };
            for (index, slot, kind, dw) in user_data {
                *self.word_kinds.entry(root_name(kind)).or_default() += 1;
                if index as usize >= word_limit {
                    self.case("user data word index beyond the words of a stage", at.into(), pid.clone(), format!("stage {} word {index} kind {} slot {slot} dword {dw}", stage, root_name(kind)), index.to_string(), word_limit.to_string());
                    drop.get_or_insert("user data word past the stage's words".into());
                    continue;
                }
                let slot = slot as usize;
                match kind {
                    RootType::Constants => {
                        if slot >= ROOT_SLOTS || dw as usize >= ROOT_DWORDS {
                            self.case("root constant outside the 32 x 24 root state", at.into(), pid.clone(), format!("constants slot {slot} dword {dw}"), format!("{slot},{dw}"), "32,24".into());
                            continue;
                        }
                        let v = root.consts[slot][dw as usize];
                        if rec_words.len() < 24 {
                            rec_words.push((index, slot as u8, "const".into(), u64::from(v), 0));
                        }
                    }
                    RootType::Table => {
                        needs_heap = true;
                        if slot >= ROOT_SLOTS {
                            self.case("root table slot beyond the 32 of root state", at.into(), pid.clone(), format!("table slot {slot}"), slot.to_string(), ROOT_SLOTS.to_string());
                            continue;
                        }
                        let h = root.table[slot];
                        if h == 0 {
                            self.unset_tables += 1;
                            self.case("root table never set (handle 0)", at.into(), pid.clone(), format!("table slot {slot} (word {index}, stage {})", stage), "0".into(), "a handle inside the bound heap".into());
                            continue;
                        }
                        match table_word(h, view, sampler, self.heap_slots, Layout::SAMPLER_DESCRIPTORS) {
                            Ok(w) => {
                                if h >= view.0 && h < view.1 {
                                    let sl = u64::from(w) / 32;
                                    if let Some(vh) = view_heap {
                                        let ext = tables.extent.get(slot).copied().unwrap_or(0);
                                        self.rules.windows.insert((vh, sl as u32, ext));
                                        *self.rules.extent_hist.entry(ext).or_default() += 1;
                                        self.rules.table_draws += 1;
                                    }
                                    self.table_slots_seen.insert(sl);
                                    if sl > self.max_view_slot.0 {
                                        self.max_view_slot = (sl, k);
                                    }
                                    if w % 32 != 0 {
                                        self.case("table byte offset not a multiple of 32", at.into(), pid.clone(), format!("table slot {slot}"), format!("{w:#x}"), "32".into());
                                    }
                                }
                                if rec_words.len() < 24 {
                                    rec_words.push((index, slot as u8, "table".into(), u64::from(w), h));
                                }
                            }
                            Err(why) => {
                                let kind = if why.contains("neither") {
                                    "root table handle in neither bound heap"
                                } else if why.contains("sampler heap slot") {
                                    "sampler table slot past the sampler array"
                                } else if why.contains("view heap slot") {
                                    "view table slot past the host array"
                                } else {
                                    "table byte offset does not fit a word"
                                };
                                self.case(kind, at.into(), pid.clone(), format!("table slot {slot} (word {index}, stage {})", stage), format!("{h:#x}: {why}"), format!("view {:#x}..{:#x}, sampler {:#x}..{:#x}, host array {}", view.0, view.1, sampler.0, sampler.1, self.heap_slots));
                                drop.get_or_insert(kind.into());
                            }
                        }
                    }
                    RootType::Descriptor => {
                        if slot >= ROOT_SLOTS {
                            self.case("root view slot beyond the 32 of root state", at.into(), pid.clone(), format!("view slot {slot}"), slot.to_string(), ROOT_SLOTS.to_string());
                        }
                    }
                    RootType::ResourceHeap | RootType::SamplerHeap => needs_heap = true,
                    RootType::Other(code) => others.push(code),
                    RootType::ImmediateSampler => {}
                }
            }
            for rv in root_views {
                if (Layout::RESERVED_UAV_FAULTS..=Layout::RESERVED_SRV_STRIDES).contains(&u32::from(rv)) {
                    // t255, t254, u253: the system set, not root views.
                    reserved[(Layout::RESERVED_SRV_STRIDES - u32::from(rv)) as usize] = true;
                    continue;
                }
                if rv >= Layout::ROOT_VIEW_SLOTS as u8 {
                    self.case("root view index at or past 8", at.into(), pid.clone(), format!("root view {rv} (stage {})", stage), rv.to_string(), Layout::ROOT_VIEW_SLOTS.to_string());
                    continue;
                }
                let a = root.view.get(rv as usize).copied().unwrap_or(0);
                if a == 0 {
                    self.case("root view address 0", at.into(), pid.clone(), format!("root view {rv}"), "0".into(), "a mapped address".into());
                } else if !self.contains(a, 1) {
                    self.case("root view address outside the mapped range", at.into(), pid.clone(), format!("root view {rv}"), format!("{a:#x}"), format!("{:#x}..{:#x}", self.mapped.0, self.mapped.1));
                } else {
                    let in_buffer = self.buffers.range(..=a).next_back().is_some_and(|(s, l)| a < s + l);
                    if !in_buffer {
                        self.tally("root view", "address in no buffer resource (one page is bound)");
                    } else {
                        let (s, l) = self.buffers.range(..=a).next_back().map(|(s, l)| (*s, *l)).unwrap_or((a, 1));
                        let of = |k: u8| rv_kind.iter().any(|&(i, kk)| i == rv && kk == k) as u32;
                        let bit = |k: u8| of(k) << rv;
                        // The window of `rootwin`, as the live path stages it (kind from this shader alone).
                        let kind = crate::rootwin::kind_of(u32::from(rv), bit(2), bit(0), bit(1));
                        let rest = crate::rootwin::Caps::get().window(kind, (s + l - a).max(1));
                        self.range("root view", at, &format!("root view {rv}"), a, rest);
                        self.add("root view bytes bound (to the buffer's end)", "bytes".into(), rest.min(1 << 36));
                        let full = (s + l - a).max(1);
                        self.add("root view bytes by kind (window)", format!("{kind:?}"), rest.min(1 << 36));
                        self.add("root view bytes by kind (rest of buffer)", format!("{kind:?}"), full.min(1 << 36));
                    }
                }
            }
        }
        for (i, r) in reserved.iter().enumerate() {
            if *r {
                let name = ["t255 (slot strides and view addresses)", "t254 (title memory directory)", "u253 (fault notes)"][i];
                self.tally("reserved view read by a draw", format!("{name} | {}", def.kind));
                self.reserved_pipelines[i].insert(pipeline);
            }
        }
        for code in others {
            self.tally("host user-data word read by a draw", format!("{} | {}", root_name(RootType::Other(code)), def.kind));
        }
        if needs_heap {
            match view_heap.and_then(|h| self.heaps.get(&h).map(|d| (h, *d))) {
                None => {
                    self.case("a shader reads a heap and none is set", at.into(), pid.clone(), "SetDescriptorHeaps".into(), "-".into(), "-".into());
                    drop.get_or_insert("a shader reads the descriptor heap and none is set".into());
                }
                Some((h, d)) => {
                    if d.flags & 1 == 0 {
                        self.case("bound view heap is not shader visible (no host buffer)", at.into(), pid.clone(), format!("heap {h:?}"), format!("flags {:#x}", d.flags), "bit 0".into());
                        drop.get_or_insert("the descriptor heap has no host buffer".into());
                    }
                    let set_bytes = u64::from(self.heap_slots) * self.stride;
                    let host = set_bytes.next_multiple_of(4096) + SYSTEM_SET_BYTES;
                    let system_offset = set_bytes.next_multiple_of(4096);
                    if set_bytes > system_offset || system_offset + SYSTEM_SET_BYTES > host {
                        self.case("descriptor sets do not fit the host buffer", at.into(), pid.clone(), format!("heap {h:?}"), format!("{set_bytes}"), format!("{host}"));
                        drop.get_or_insert("descriptor buffers too small for the set layouts".into());
                    }
                }
            }
        }
        if graphics {
            self.check_graphics(at, &pid, ls, &def, call, &mut drop);
        }
        if self.detail > 0 && k < self.detail {
            let s = format!("{at}: pipeline {pid} {} stages {:?} words {:?}", if graphics { "graphics" } else { "compute" }, def.shaders.iter().map(|s| s.stage).collect::<Vec<_>>(), rec_words.iter().map(|(i, s, t, v, h)| format!("w{i}=slot{s} {t} {v:#x} handle {h:#x}")).collect::<Vec<_>>());
            self.line(s);
        }
        if !graphics && self.first_dispatches.len() < 8 {
            let s = format!("dispatch #{k}: pipeline {pid}; words {:?}", rec_words.iter().map(|(i, s, t, v, h)| format!("w{i}=slot{s} {t} {v:#x}{}", if *h != 0 { format!(" (handle {h:#x})") } else { String::new() })).collect::<Vec<_>>());
            self.first_dispatches.push(s);
        }
        drop
    }

    /// Render targets, viewport and scissor against the pipeline, for a graphics draw.
    fn check_graphics(&mut self, at: &str, pid: &str, ls: &Ls, def: &DryPipeline, _call: &str, drop: &mut Option<String>) {
        let bound: Vec<Rt> = ls.rts.iter().take(ls.rt_count as usize).flatten().copied().collect();
        let any = !bound.is_empty() || ls.dsv.is_some();
        if !any {
            self.case("draw with no usable render target or depth target", at.into(), pid.into(), format!("{} colour slots, {} unusable", ls.rt_count, ls.rt_missing), "-".into(), "one target".into());
            drop.get_or_insert("a draw with no render target bound".into());
            return;
        }
        for t in bound.iter().chain(ls.dsv.iter()) {
            self.mark_written(t);
        }
        // Pipeline against attachments.
        let st = &def.state;
        if st.num_rt as usize != ls.rt_count as usize {
            self.tally("pipeline/attachment", format!("colour count differs: pipeline {} vs bound {} (the replay now declares and binds 8 in every pipeline and pass)", st.num_rt.min(8), ls.rt_count));
            self.case("pipeline/attachment: colour target count differs", at.into(), pid.into(), "OMSetRenderTargets".into(), format!("pipeline {}, bound {}", st.num_rt, ls.rt_count), "equal".into());
        }
        for i in 0..(st.num_rt.min(8) as usize) {
            let pf = vk_format_for(st.rt_formats[i], false);
            match (pf, ls.rts[i]) {
                (Some(pf), Some(t)) if pf != t.vk => {
                    self.tally("pipeline/attachment", format!("colour {i} format differs: pipeline {} vs attachment {}", format_label(pf), format_label(t.vk)));
                    self.case("pipeline/attachment: colour format differs", at.into(), pid.into(), format!("target {i}"), format!("pipeline {}, attachment {}", format_label(pf), format_label(t.vk)), "equal".into());
                }
                (Some(_), None) if st.rt_formats[i] != 0 => {
                    self.tally("pipeline/attachment", "pipeline writes a colour target that is not bound or unusable");
                }
                _ => {}
            }
        }
        match (st.dsv_format, ls.dsv) {
            (0, Some(_)) => self.tally("pipeline/attachment", "depth target bound, pipeline declares none"),
            (f, None) if f != 0 => self.tally("pipeline/attachment", "pipeline declares a depth format, no usable depth target bound"),
            (f, Some(t)) if f != 0 => {
                let pf = vk_format_for(f, true);
                if pf != Some(t.vk) {
                    self.tally("pipeline/attachment", format!("depth format differs: pipeline {:?} vs attachment {}", pf.map(format_label), format_label(t.vk)));
                    self.case("pipeline/attachment: depth format differs", at.into(), pid.into(), "depth".into(), format!("pipeline {:?}, attachment {}", pf.map(format_label), format_label(t.vk)), "equal".into());
                }
            }
            _ => {}
        }
        for t in bound.iter().chain(ls.dsv.iter()) {
            if t.samples != st.sample_count {
                self.tally("pipeline/attachment", format!("sample count differs: pipeline {} vs attachment {}", st.sample_count, t.samples));
                self.case("pipeline/attachment: sample count differs", at.into(), pid.into(), "target".into(), format!("pipeline {}, attachment {}", st.sample_count, t.samples), "equal".into());
            }
        }
        // Target sizes: the replay renders into the smallest.
        let sizes: HashSet<(u64, u64)> = bound.iter().chain(ls.dsv.iter()).map(|t| (t.w, t.h)).collect();
        if sizes.len() > 1 {
            self.tally("pipeline/attachment", "attachments of different sizes (the replay uses the smallest)");
            self.case("pipeline/attachment: attachment sizes differ", at.into(), pid.into(), "targets".into(), format!("{sizes:?}"), "equal".into());
        }
        let (tw, th) = sizes.iter().fold((u64::MAX, u64::MAX), |a, s| (a.0.min(s.0), a.1.min(s.1)));
        match ls.viewport {
            None => self.tally("viewport at draw", "none set in this list (replay uses the full target)"),
            Some(v) => {
                if ls.viewport_before_targets {
                    self.tally("viewport at draw", "set before the last OMSetRenderTargets (kept by D3D12; the replay now re-applies it)");
                }
                let (w, h) = (f64::from(v.width), f64::from(v.height));
                if v.x < 0.0 || v.y < 0.0 || f64::from(v.x) + w > tw as f64 + 0.5 || f64::from(v.y) + h > th as f64 + 0.5 {
                    self.tally("viewport at draw", "reaches outside the render area");
                } else if (w - tw as f64).abs() < 0.5 && (h - th as f64).abs() < 0.5 {
                    self.tally("viewport at draw", "equals the render area");
                } else {
                    self.tally("viewport at draw", "inside the render area, smaller");
                }
            }
        }
        match ls.scissor {
            None => self.tally("scissor at draw", "none set in this list (replay uses the full target)"),
            Some(r) => {
                if r.right <= r.left || r.bottom <= r.top {
                    self.tally("scissor at draw", "empty (nothing is drawn)");
                } else if i64::from(r.right) > tw as i64 || i64::from(r.bottom) > th as i64 {
                    self.tally("scissor at draw", "reaches outside the render area");
                } else {
                    self.tally("scissor at draw", "inside the render area");
                }
            }
        }
    }

    /// Mirrors the heaps the executed recordings set, as `submit.rs` `execute` does after translating.
    fn sync_heaps(&mut self, exec: u64) {
        let views = self.used_view_heaps.clone();
        let samplers = self.used_sampler_heaps.clone();
        for (heaps, sampler) in [(views, false), (samplers, true)] {
            for h in heaps {
                let Some(d) = self.heaps.get(&h).copied() else { continue };
                if d.flags & 1 == 0 || d.count == 0 {
                    continue;
                }
                let slot_bytes = d.slot_bytes.max(12) as usize;
                let total = u64::from(d.count) * slot_bytes as u64;
                if !sampler && let Some(kinds) = self.page_kinds.as_mut().filter(|_| self.frame == 0) {
                    let len = u64::from(d.count) * u64::from(d.slot_bytes);
                    let bytes = self.mem.page_kind_bytes(d.start, len);
                    *kinds.heaps.entry((h, d.count, d.slot_bytes, bytes)).or_default() += 1;
                }
                let mut shadow = self.shadows.remove(&h).unwrap_or_else(|| vec![[0; 3]; d.count as usize]);
                let mut changed: Vec<(usize, [u32; 3])> = Vec::new();
                let zero = [0u8; 12];
                let read = |b: &[u8]| [u32::from_le_bytes([b[0], b[1], b[2], b[3]]), u32::from_le_bytes([b[4], b[5], b[6], b[7]]), u32::from_le_bytes([b[8], b[9], b[10], b[11]])];
                self.mem.for_each_part(d.start, total, |off, len, bytes| {
                    let first = (off as usize).div_ceil(slot_bytes);
                    let last = (off as usize + len as usize) / slot_bytes;
                    for slot in first..last.min(shadow.len()) {
                        let words = match bytes {
                            Some(b) => read(&b[slot * slot_bytes - off as usize..]),
                            None => read(&zero),
                        };
                        if shadow[slot] != words {
                            shadow[slot] = words;
                            changed.push((slot, words));
                        }
                    }
                });
                self.add("descriptor sync", format!("{} heap syncs", if sampler { "sampler" } else { "view" }), 1);
                let class = self.mem.range(d.start, total);
                if sampler {
                    let (mut nz, mut sample) = (0u64, Vec::new());
                    self.mem.for_each_part(d.start, total, |_, _, bytes| {
                        if let Some(b) = bytes {
                            for (i, c) in b.chunks(16).enumerate() {
                                if c.iter().any(|&x| x != 0) {
                                    nz += 1;
                                    if sample.len() < 2 {
                                        sample.push((i, c.to_vec()));
                                    }
                                }
                            }
                        }
                    });
                    self.tally("sampler heap bytes", format!("slots with a non-zero byte: {nz} of {}", d.count));
                    if exec == 2 {
                        self.line(format!("sampler heap sample slots: {sample:02x?}"));
                    }
                }
                self.tally("descriptor heap memory", format!("{} heap {h:?} ({} slots): {}", if sampler { "sampler" } else { "view" }, d.count, class.label()));
                self.add("descriptor sync", format!("{} slots changed", if sampler { "sampler" } else { "view" }), changed.len() as u64);
                if !sampler && d.count > self.heap_slots {
                    self.tally("descriptor sync", "view heap longer than the host array: the real replay refuses it");
                }
                if !sampler {
                    let slots: Vec<u32> = changed.iter().map(|(s, _)| *s as u32).collect();
                    self.eval_rules(h, &shadow, &slots);
                    self.flow.changed.insert(h, slots);
                }
                for (slot, words) in changed {
                    let v = classify(&self.objs, &self.mem, words, sampler);
                    if let Some((a, l)) = v.uav {
                        self.ind.uav_desc.add(a, l);
                    }
                    let side = if sampler { "sampler heap" } else { "view heap" };
                    if let Some(p) = &v.problem {
                        self.tally("descriptor not written", format!("{side}: {p}"));
                        self.case(format!("descriptor not written: {p}"), format!("execute {exec} {side} {h:?} slot {slot}"), String::new(), format!("words {:08x} {:08x} {:08x}", words[0], words[1], words[2]), p.clone(), "a host descriptor".into());
                    } else {
                        self.tally("descriptor written", format!("{side}: {}", v.kind));
                    }
                    if let Some(m) = v.mem {
                        self.tally("descriptor buffer range memory", format!("{}: {}", if v.problem.is_some() { "refused" } else { "written" }, m.label()));
                        if matches!(m, RangeClass::Unmapped | RangeClass::PartlyUnmapped) && v.problem.is_none() {
                            self.case(format!("descriptor: buffer range with unmapped pages ({})", m.label()), format!("execute {exec} {side} {h:?} slot {slot}"), String::new(), v.kind.clone(), "-".into(), "mapped pages".into());
                        }
                    }
                    if let Some(t) = v.texture
                        && self.tex_seen.insert(t.key)
                    {
                        self.tally("texture (distinct) conversion", t.conversion.clone());
                        if t.conversion == "converted" {
                            self.tally("texture (distinct) memory", t.mem.label());
                            self.add("texture (distinct) bytes read", "bytes".into(), t.bytes);
                        } else if t.conversion != "render or depth target: drawn, not loaded" {
                            self.case(format!("texture not converted: {}", t.conversion), format!("execute {exec} {side} {h:?} slot {slot}"), String::new(), format!("format {}", t.format), t.conversion.clone(), "a convertible texture".into());
                        }
                    }
                }
                self.shadows.insert(h, shadow);
            }
        }
    }

    fn summary(&mut self, executes: u64, frames: u64) {
        if let Some(kinds) = &self.page_kinds {
            self.report.lines.extend(kinds.lines());
        }
        self.print_shapes();
        self.line(String::new());
        self.line(format!("summary: executes {executes}, presents {frames}, draws {}, dispatches {} ({} checked)", self.draws, self.dispatches, self.checks));
        let ud: Vec<String> = self.word_kinds.iter().map(|(k, v)| format!("{k} {v}")).collect();
        self.line(format!("user-data words read by checked draws, by root kind: {}", ud.join(", ")));
        self.line(format!("distinct view table slots named: {}; highest {} (draw/dispatch #{}); host array {} slots", self.table_slots_seen.len(), self.max_view_slot.0, self.max_view_slot.1, self.heap_slots));
        let n1 = self.table_slots_seen.iter().filter(|&&s| s >= u64::from(Layout::HEAP_DESCRIPTORS)).count();
        self.line(format!("of them at or past 1,048,576 (the old array): {n1}"));
        for s in self.first_dispatches.clone() {
            self.line(s);
        }
        self.line(format!("distinct pipelines that read t255: {}, t254: {}, u253: {}", self.reserved_pipelines[0].len(), self.reserved_pipelines[1].len(), self.reserved_pipelines[2].len()));
        self.line(format!("indirect commands the GPU may run (sum of max_count), frames 1/2/3+: {:?}", self.indirect_commands));
        self.indirect_summary();
        self.rules_summary();
        self.flow_report();
        self.pass_report();
        self.census();
        // Findings.
        self.line(String::new());
        if self.report.counts.is_empty() {
            self.line("out-of-range findings: none".into());
        } else {
            self.line("== findings by kind (count; first cases below) ==".into());
            let rows: Vec<String> = self.report.counts.iter().map(|(k, v)| format!("{v:>9}  [{}] {k}", if classify_finding(k).0 == Hazard::CanHang { "CAN HANG" } else { "picture only" })).collect();
            for r in rows {
                self.line(r);
            }
        }
        let cases: Vec<Case> = self.report.cases.values().flatten().cloned().collect();
        let mut last = String::new();
        for c in cases {
            if c.kind != last {
                self.line(format!("-- first cases of: {}", c.kind));
                last = c.kind.clone();
            }
            self.line(format!("   {} | pipeline {} | {} | value {} | limit {}", c.at, c.pipeline, c.binding, c.value, c.limit));
        }
    }

    /// The census tables: frame 1 and the totals.
    fn census(&mut self) {
        self.line(String::new());
        self.line("== census: record opcodes (frame 1 = up to the first present; frame 2; frames 3+) and what the replay path does ==".into());
        let ops: Vec<(String, Count)> = self.tally.iter().filter(|((c, _), _)| *c == "op").map(|((_, k), v)| (k.clone(), *v)).collect();
        let mut by_support: BTreeMap<&str, Count> = BTreeMap::new();
        for (name, c) in &ops {
            let Some(op) = Opcode::ALL.iter().copied().find(|o| o.name() == name) else { continue };
            let (s, note) = support(op);
            let label = match s {
                Support::Executed => "EXECUTED",
                Support::Partial => "PARTIAL",
                Support::Counted => "COUNTED ONLY",
                Support::Ignored => "IGNORED",
            };
            let e = by_support.entry(label).or_default();
            for i in 0..FR {
                e[i] += c[i];
            }
            self.line(format!("{:<34} {:>9} {:>9} {:>9}  {:<12} {}", name, c[0], c[1], c[2], label, note));
        }
        for (l, c) in by_support {
            self.line(format!("  total {l:<14} {:>9} {:>9} {:>9}", c[0], c[1], c[2]));
        }
        let classes: Vec<&'static str> = {
            let mut v: Vec<&'static str> = self.tally.keys().map(|(c, _)| *c).filter(|c| *c != "op").collect();
            v.dedup();
            v
        };
        for class in classes {
            self.line(String::new());
            self.line(format!("== {class} (frame 1, frame 2, frames 3+) =="));
            let rows: Vec<(String, Count)> = self.tally.iter().filter(|((c, _), _)| *c == class).map(|((_, k), v)| (k.clone(), *v)).collect();
            for (k, c) in rows {
                self.line(format!("{:>10} {:>10} {:>10}  {}", c[0], c[1], c[2], k));
            }
        }
        let f1: Vec<String> = {
            let mut v: Vec<String> = self.written[0].iter().map(|i| format!("{i:?}")).collect();
            v.sort();
            v
        };
        self.line(format!("targets written in frame 1 (draw or clear): {}", f1.len()));
    }
}

/// The argument ranges of frame 1's `ExecuteIndirect` commands (page-rounded and merged), read from the timeline and the
/// recordings of the executes before the first present.
fn indirect_ranges(file: &mut TraceFile, timeline: &[usize]) -> Result<Vec<(u64, u64)>, RenderError> {
    let mut res: HashMap<ObjectId, (u64, u64)> = HashMap::new();
    let mut strides: HashMap<ObjectId, u32> = HashMap::new();
    let mut set = WrittenSetPages::default();
    'all: for &ti in timeline {
        let payload = file.read(ti)?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
        for rec in RecordReader::new(&words).flatten() {
            match AnyCall::decode(rec.opcode, rec.args) {
                Some(AnyCall::CreateResource(c)) if c.dimension == 1 && c.address != 0 => {
                    res.insert(rec.object(), (c.address, c.width));
                }
                Some(AnyCall::CreateCommandSignature(c)) => {
                    strides.insert(rec.object(), c.stride);
                }
                Some(AnyCall::Execute(e)) => {
                    let ids: Vec<u32> = e.recordings.iter().collect();
                    for r in ids {
                        let words = file.recording_words(r)?;
                        for rec in RecordReader::new(&words).flatten() {
                            if let Some(AnyCall::ExecuteIndirect(x)) = AnyCall::decode(rec.opcode, rec.args)
                                && let (Some(&(a, _)), Some(&stride)) = (res.get(&x.arguments), strides.get(&x.signature))
                            {
                                set.add(a + x.arg_offset, u64::from(stride) * u64::from(x.max_count.max(1)));
                            }
                        }
                    }
                }
                Some(AnyCall::Present(_)) => break 'all,
                _ => {}
            }
        }
    }
    Ok(set.ranges())
}

/// Page-rounded merged ranges.
#[derive(Default)]
struct WrittenSetPages {
    pages: std::collections::BTreeSet<u64>,
}

impl WrittenSetPages {
    fn add(&mut self, a: u64, len: u64) {
        let (first, last) = (a / PAGE_SIZE, (a + len.max(1) - 1) / PAGE_SIZE);
        for p in first..=last {
            self.pages.insert(p);
        }
    }
    fn ranges(&self) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        for &p in &self.pages {
            match out.last_mut() {
                Some(l) if l.1 == p * PAGE_SIZE => l.1 += PAGE_SIZE,
                _ => out.push((p * PAGE_SIZE, (p + 1) * PAGE_SIZE)),
            }
        }
        out
    }
}

fn set_consts(r: &mut Root, slot: u32, offset: u32, values: impl Iterator<Item = u32>) {
    for (i, v) in values.enumerate() {
        let (s, dw) = (slot as usize, offset as usize + i);
        if s < ROOT_SLOTS && dw < ROOT_DWORDS {
            r.consts[s][dw] = v;
            r.consts_set[s] |= 1 << dw;
        }
    }
}

fn set_slot(a: &mut [u64; ROOT_SLOTS], slot: u32, v: u64) {
    if (slot as usize) < ROOT_SLOTS {
        a[slot as usize] = v;
    }
}

/// What a finding can do to the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hazard {
    /// The replay hands the GPU something outside what Vulkan or the hardware accepts: it may fault or hang.
    CanHang,
    /// The replay drops the work, leaves a null descriptor or draws a wrong picture; the card is not at risk.
    PictureOnly,
}

/// Classifies a finding kind (`docs/research/12` section 6). A kind that is not listed counts as `CanHang`.
pub fn classify_finding(kind: &str) -> (Hazard, &'static str) {
    use Hazard::{CanHang, PictureOnly};
    let has = |t: &str| kind.contains(t);
    if has("root view address 0") || has("root view address outside the mapped range") || (has("root view") && has("outside the mapped range")) {
        return (CanHang, "the root view address goes to the shader as a device address; 0 or an address outside the mirror is a page fault (research/08 measured one as a ring timeout)");
    }
    if has("sample count differs") {
        return (CanHang, "an attachment and a pipeline with different sample counts are invalid usage; the effect on RADV is not measured");
    }
    if has("resource flags do not allow this use") {
        return (CanHang, "rendering to an image created without the attachment usage is invalid usage; the effect on RADV is not measured");
    }
    if kind.starts_with("viewport:") {
        return (CanHang, "NaN, empty or oversized viewports are invalid usage; the effect on RADV is not measured (guess: no pixels)");
    }
    if has("indirect: stride") || has("indirect arguments: range outside") || has("indirect: argument") || has("indirect count") || has("indirect: count") {
        return (PictureOnly, "the replay drops the command before the GPU sees it");
    }
    if has("indirect: CPU argument out of range") {
        return (PictureOnly, "the clamp empties the record");
    }
    if kind.starts_with("descriptor") {
        return (PictureOnly, "the slot stays a null descriptor (zero bytes), which RADV reads as the defined null descriptor (research/11 section 1, item 4)");
    }
    if has("pipeline/attachment: colour") || has("pipeline/attachment: depth format") {
        return (PictureOnly, "the replay builds the pipeline for the bound formats (one variant per set of formats), so the mismatch never reaches Vulkan");
    }
    if has("attachment sizes differ") {
        return (PictureOnly, "the render area is the smallest attachment; the larger ones are drawn into their corner");
    }
    if has("no page of the range is mapped") || has("some pages of the range are unmapped") || has("range outside the mapped range") || has("range runs past its resource") || has("buffer range runs past") {
        return (PictureOnly, "the replay skips the write or drops the copy; an access to an unbound sparse page is safe by the spec (sparse chapter, residencyNonResidentStrict text)");
    }
    if has("texture not converted") || has("texture") || has("topology") || has("draw with no usable") || has("render target view") || has("shader did not translate") || has("pipeline never created") || has("pipeline kind differs") || has("pipeline:") || has("scissor") || has("copy:") || has("view heap is not shader visible") || has("a shader reads a heap") || has("heap longer") || has("user data word") || has("root table") || has("view table slot") || has("sampler table") || has("table byte offset") || has("root constant") || has("root view slot") || has("root view index") || has("descriptor sets do not fit") || has("index buffer: format") {
        return (PictureOnly, "the replay drops the draw or call, or its own checks refuse it before the GPU");
    }
    (CanHang, "not classified: treated as able to hang the card")
}

/// The findings of a dry run that can hang the card: (kind, count, reason).
pub fn hang_findings(r: &DryReport) -> Vec<(String, u64, &'static str)> {
    r.counts.iter().filter_map(|(k, n)| match classify_finding(k) {
        (Hazard::CanHang, why) if *n > 0 => Some((k.clone(), *n, why)),
        _ => None,
    }).collect()
}
