//! Call records to Vulkan commands (architecture section 6.3).
//!
//! One recording (a title list between `Reset` and `Close`) becomes one primary command buffer. State
//! lives in the translator the way a D3D12 list keeps it: root parameters by slot, the bound pipeline,
//! the render targets, the index buffer. A draw or dispatch flushes what changed since the last one:
//! pipeline bind, descriptor buffer offsets, the push constant block, dynamic rendering begin.
//!
//! What is translated: render targets and depth (dynamic rendering, mip and slice of the view),
//! viewports and scissors (the viewport is flipped to D3D12's orientation), vertex and index buffers
//! (through the pool's sparse mirror), pipeline, topology, blend factor, stencil reference, depth
//! bounds, `DrawInstanced`, `DrawIndexedInstanced`, `Dispatch`, `DispatchMesh`, `ExecuteIndirect` (draw,
//! indexed draw, dispatch and mesh dispatch signatures), `ClearRenderTargetView`,
//! `ClearDepthStencilView`, `CopyBufferRegion`, `CopyResource`, `CopyTextureRegion`, colour `ResolveSubresource`,
//! `CopyMemoryToMemoryX`, memory writes at the bottom of the pipe, `ResourceBarrier` and `Barrier`,
//! descriptor heaps, root descriptor tables, root constants and root views.
//!
//! What is counted and not done, each with a reason in [`crate::stats::Stats::reasons`]: queries,
//! waits on memory values, the sample mask and shading rate, signatures with other argument
//! types, `Unimplemented` markers. Calls with no host meaning (root signature binds, driver hints,
//! allocator addresses) are counted as ignored.
//!
//! // shortcut: every resource barrier that changes state, aliases or touches unordered access becomes one
//! global memory barrier, and a clear or a copy gets one before and after, so no pass overlaps the next.
//! The GPU time of a frame with many barriers is higher than a precise barrier set would give.
//! // shortcut: only the first viewport and scissor are used.
//! // shortcut: clears of non-2D images cover the whole image. Partial clears of those views are lost.
//! // shortcut: root state keeps 32 slots of 24 dwords; anything beyond is counted in
//! `Stats::root_state_dropped`.
//! // shortcut: a dispatch signature with a count buffer runs `max_count` indirect
//! dispatches (Vulkan has no counted indirect dispatch); the GPU clamp empties the records past the count.
//! // shortcut: a wait on a memory value is not executed: the replay runs lists in recorded order and each
//! submission to completion, so the value is taken to be there.

use crate::RenderError;
use crate::breakdown::{AttInfo, SegKind, SegMeta, switches};
use crate::descriptors::DescriptorMirror;
use crate::device::RenderDevice;
use crate::drops::{Key as DropKey, Side as DropSide};
use crate::objects::{ImageObj, Objects, ViewKey, has_stencil, vk_format_for};
use crate::pipelines::{AttachKey, Built, DrawKey, Pipelines};
use crate::stats::{StageTimes, Stats, thread_cpu_ns};
use crate::world::World;
use ash::vk;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use tessera_proto::any::AnyCall;
use tessera_proto::calls::{CopyBox, CopyLocation, OMSetBlendFactor, Rect, RtvView, Viewport};
use tessera_proto::pack::Items;
use tessera_proto::{ObjectId, Opcode, RecordReader};
use tessera_shaders::Layout;
use victory_shader::native::RootType;

pub(crate) mod resolve;

const ROOT_SLOTS: usize = 32;
const ROOT_DWORDS: usize = 24;
const DECODE_BATCH: usize = 1024;

/// Timestamp queries in a submission's pool (`submit.rs` makes the pool this big and reads them with a 16-byte stride).
pub const QUERIES: u32 = 3;

/// Query slots of a submission: 0 start, 1 end (after a barrier that waits for compute), 2 before the first title draw.
pub const TS_FIRST_DRAW: u32 = 2;

/// Timestamp bookkeeping shared by the recordings of one submission.
pub struct TsMarks {
    /// The query pool.
    pub pool: vk::QueryPool,
    /// The timestamp before the first title draw has been written.
    pub first_done: Cell<bool>,
    /// Index of the recording being translated.
    pub recording: Cell<u32>,
    /// Breakdown mode (`TESSERA_GPU_BREAKDOWN`): segments get stamp pairs.
    pub bd: bool,
    /// The next free query of the pool (breakdown mode; 0 to 2 are the whole-submission stamps).
    pub next: Cell<u32>,
    /// The segments of the submission, in recording order.
    pub segs: std::cell::RefCell<Vec<SegMeta>>,
    /// Barriers the breakdown mode added.
    pub bd_barriers: Cell<u64>,
    /// Segments not timed because the pool was full.
    pub overflow: Cell<u64>,
}

impl TsMarks {
    /// Marks for one submission on `pool`.
    pub fn new(pool: vk::QueryPool, bd: bool) -> TsMarks {
        TsMarks { pool, first_done: Cell::new(false), recording: Cell::new(0), bd, next: Cell::new(QUERIES), segs: Default::default(), bd_barriers: Cell::new(0), overflow: Cell::new(0) }
    }
}

/// How a command buffer is begun: one time, or (when `TESSERA_REPEAT_FRAME` is set) for simultaneous use so that it can be submitted again.
pub fn cb_usage() -> vk::CommandBufferUsageFlags {
    if crate::breakdown::repeat_count() > 0 { vk::CommandBufferUsageFlags::SIMULTANEOUS_USE } else { vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT }
}

/// What a translation reads.
pub struct ListEnv<'a> {
    /// The device.
    pub dev: &'a RenderDevice,
    /// Title memory and the sparse mirror.
    pub world: &'a World,
    /// Resources, heaps and views.
    pub objects: &'a Objects,
    /// Pipeline builds.
    pub pipelines: &'a Pipelines,
    /// The host descriptor buffers.
    pub mirror: &'a DescriptorMirror,
    /// Timestamps of this submission.
    pub ts: &'a TsMarks,
    /// What the replay shares between recordings for indirect commands.
    pub indirect: &'a crate::indirect::IndirectState,
    /// The GPU argument clamp, when it could be made.
    pub clamp: Option<&'a crate::indirect::ClampKit>,
    /// The scratch ring of the topology rewrites (`primitive.rs`), when it could be made.
    pub rects: Option<&'a crate::primitive::RectKit>,
    /// Live mode: a draw never waits for a pipeline (it is skipped and counted), and inputs that can hang the device
    /// (`dry::classify_finding`: root view addresses outside the title range, viewports Vulkan rejects, attachment and
    /// pipeline sample counts that differ, attachments whose resource flags do not allow them) drop the draw.
    pub live: Option<LiveCheck>,
    /// Copies that write title memory, noted for the landing after the fence (`readback.rs`).
    pub readback: &'a crate::readback::Pending,
}

/// Switches of live mode for the translation.
#[derive(Clone, Copy, Debug)]
pub struct LiveCheck {
    /// Draws wait for their pipelines (a debugging aid, `LIVE_BLOCK_PIPELINES`).
    pub block_pipelines: bool,
    /// The device's `maxViewportDimensions` limit (0: the Vulkan minimum 16384 is used).
    pub max_viewport: f32,
}

/// The message `resolve_pipeline` answers for a pipeline that is not built yet in live mode.
const UNREADY: &str = "the pipeline is not built yet";

/// The result of translating one recording.
pub struct Translated {
    /// The command buffer, ended.
    pub cb: vk::CommandBuffer,
    /// The view heaps the recording set (each once).
    pub used_heaps: Vec<ObjectId>,
    /// The sampler heaps the recording set.
    pub used_sampler_heaps: Vec<ObjectId>,
    /// Counts of this recording.
    pub stats: Stats,
    /// Decode and translate CPU time.
    pub times: StageTimes,
    /// Draws and dispatches dropped, with the first reason of each kind.
    pub drop_reasons: Vec<String>,
    /// The recording ran at least one draw or dispatch (it wrote a timestamp at its end).
    pub had_draw: bool,
    /// Images drawn to (render and depth targets), kept alive for the dump.
    pub drawn: Vec<(ObjectId, Rc<ImageObj>)>,
    /// Table windows the draws and dispatches of the recording reach: (view heap, first slot, declared extent, whole heap).
    pub reach: Vec<(ObjectId, u32, u32, bool)>,
    pub(crate) draw_log: Vec<crate::drawlog::Draw>,
}

#[derive(Clone)]
struct RootState {
    consts: [[u32; ROOT_DWORDS]; ROOT_SLOTS],
    table: [u64; ROOT_SLOTS],
    view: [u64; ROOT_SLOTS],
}

impl RootState {
    fn new() -> Box<RootState> {
        Box::new(RootState { consts: [[0; ROOT_DWORDS]; ROOT_SLOTS], table: [0; ROOT_SLOTS], view: [0; ROOT_SLOTS] })
    }
}

#[derive(Clone)]
struct Target {
    id: ObjectId,
    img: Rc<ImageObj>,
    view: vk::ImageView,
    mip: u32,
    /// The format of the view (the format a pipeline must declare for this attachment).
    format: vk::Format,
}

/// What a draw became after the topology rewrite.
enum Rw {
    /// Issue the title's draw as it is.
    Plain,
    /// The rewrite issued its own draw.
    Done,
    /// The draw was dropped (the reason is recorded).
    Dropped,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Outcome {
    Done,
    Failed,
    Ignored,
}

struct Translator<'a> {
    env: &'a ListEnv<'a>,
    cb: vk::CommandBuffer,
    stats: Stats,
    gfx: Box<RootState>,
    cmp: Box<RootState>,
    pipeline: ObjectId,
    resolved: HashMap<(ObjectId, DrawKey), Result<Arc<Built>, String>>,
    /// True while an `ExecuteIndirect` is translated: only then does a rectangle list use the geometry stage (direct
    /// rectangle draws keep the CPU expansion, which has no shader-interface limits).
    in_indirect: bool,
    bound: [vk::Pipeline; 2],
    desc_bound_for: [Option<(vk::PipelineLayout, ObjectId)>; 2],
    view_heap: Option<ObjectId>,
    sampler_heap: Option<ObjectId>,
    used_heaps: Vec<ObjectId>,
    used_sampler_heaps: Vec<ObjectId>,
    push_dirty: [bool; 2],
    pushed: [[u32; 64]; 2],
    pushed_valid: [bool; 2],
    rts: [Option<Target>; 8],
    rt_count: u32,
    dsv: Option<Target>,
    rendering: bool,
    viewport_set: bool,
    scissor_set: bool,
    /// The title's last viewport and scissor of this list: D3D12 keeps them across `OMSetRenderTargets`, so a
    /// new render pass applies them again.
    title_viewport: Option<Viewport>,
    title_scissor: Option<vk::Rect2D>,
    topology: Option<vk::PrimitiveTopology>,
    topology_applied: bool,
    /// The console topology value the title last set (0: none yet).
    ia: u32,
    /// The index buffer the title bound, to bind again after a rewritten draw used another.
    ib_bind: Option<(vk::Buffer, u64, vk::IndexType)>,
    /// The pipeline of the last `prepare` has vertex attributes.
    cur_vertex_input: bool,
    /// The vertex buffer views the title set (buffer, offset, stride), by slot, and the slots that are set.
    vb_views: [(vk::Buffer, u64, u32); 32],
    /// The title addresses and sizes of those views (for the draw log).
    vb_addr: [(u64, u32); 32],
    /// The index buffer the title set: address, size, format (for the draw log).
    ib_addr: (u64, u32, u32),
    vb_mask: u32,
    /// The views were bound with strides for the pipeline now bound.
    vb_applied: bool,
    blend_default_pending: bool,
    depth_bounds: (f32, f32),
    drop_reasons: Vec<String>,
    cur_op: Opcode,
    outcome: Outcome,
    had_draw: bool,
    drawn: Vec<(ObjectId, Rc<ImageObj>)>,
    index_size: u32,
    /// The thread count along X of the dispatch being issued when it was counted in threads (`DispatchX` with flag
    /// 0x20), else 0: the value of the user-data word `Other(0x106)`.
    threads_x: u32,
    /// Table windows of the draws: (view heap, first slot, declared extent, whole heap).
    reach: Vec<(ObjectId, u32, u32, bool)>,
    draw_log: Vec<crate::drawlog::Draw>,
    /// `ExecuteIndirect` records seen so far in this list (the next one's number).
    exec_seq: u32,
    /// Bounded copies a batched clamp made ahead of their commands: `ExecuteIndirect` number to (scratch buffer, offset).
    planned: HashMap<u32, (vk::Buffer, u64)>,
    /// The open timed segment (index into `env.ts.segs`), breakdown mode only.
    seg_cur: Option<usize>,
    /// Graphics passes begun in this recording, and segments of any kind.
    passes: u32,
    segments: u32,
}

use std::sync::Arc;

/// The 32-bit user-data word for a root table handle: the byte offset of the handle inside the view heap
/// (`view`, a start, an end and the slot size) or the sampler heap. Errors name what is out of range:
/// a handle in neither heap, a view slot at or past `view_slots` (the host array length), a sampler slot
/// at or past `sampler_slots`.
pub(crate) fn table_word(h: u64, view: (u64, u64, u32), sampler: (u64, u64, u32), view_slots: u32, sampler_slots: u32) -> Result<u32, String> {
    if h >= view.0 && h < view.1 && view.0 != 0 {
        let off = h - view.0;
        let slot = off / 32;
        if slot >= u64::from(view_slots) {
            return Err(format!("handle {h:#x} is view heap slot {slot}, the host array has {view_slots}"));
        }
        return u32::try_from(off).map_err(|_| format!("handle {h:#x} is byte offset {off:#x} in the view heap, which does not fit a user data word"));
    }
    if h >= sampler.0 && h < sampler.1 && sampler.0 != 0 {
        let off = h - sampler.0;
        let slot = off / 16;
        if slot >= u64::from(sampler_slots) {
            return Err(format!("handle {h:#x} is sampler heap slot {slot}, the host array has {sampler_slots}"));
        }
        return Ok(off as u32);
    }
    Err(format!("handle {h:#x} lies in neither the bound view heap {:#x}..{:#x} nor the sampler heap {:#x}..{:#x}", view.0, view.1, sampler.0, sampler.1))
}

fn pbind(p: vk::PipelineBindPoint) -> usize {
    usize::from(p == vk::PipelineBindPoint::COMPUTE)
}

/// The side a dropped call belonged to, for the `tessera-drops:` line.
fn drop_side(graphics: bool) -> DropSide {
    if graphics { DropSide::Graphics } else { DropSide::Compute }
}

/// The `indirect_topology` key of an indirect draw dropped for a rewritten console topology: one key per value that
/// rewrites — 17 rectangle list, 18 line loop, 19 quad list (`primitive::rewrite_of`) — so the period line tells which;
/// a value that rewrites but has no key of its own keeps the shared key (no such value today). research/40 section 2.
fn indirect_topology_key(topology: u32) -> DropKey {
    match topology {
        crate::primitive::RECT_LIST => DropKey::IndirectTopology17,
        crate::primitive::LINE_LOOP => DropKey::IndirectTopology18,
        crate::primitive::QUAD_LIST => DropKey::IndirectTopology19,
        _ => DropKey::IndirectTopology,
    }
}

/// The key and reason of an indirect mesh dispatch that will not run, from the resolve outcome of its pipeline: an
/// `Err` — the pipeline is not built yet (live mode does not wait), failed or never created — is counted apart from a
/// pipeline that resolved `Ok` and was built without a mesh stage; `Ok(true)` is `None`, the dispatch runs. The direct
/// dispatch (`dispatch_mesh`) runs `prepare` first, so only its resolved arm can be reached there. research/40
/// section 1.
fn mesh_drop(resolved: Result<bool, String>) -> Option<(DropKey, &'static str)> {
    match resolved {
        Ok(true) => None,
        Ok(false) => Some((DropKey::NoMeshShader, "an indirect mesh dispatch with a pipeline that has no mesh shader")),
        Err(_) => Some((
            DropKey::MeshPipelineUnresolved,
            "an indirect mesh dispatch with a pipeline that is not built yet, failed or never created",
        )),
    }
}

#[cfg(test)]
mod indirect_topology_key_tests {
    use super::*;

    /// research/40 section 2: only 17 (rectangle list), 18 (line loop) and 19 (quad list) rewrite
    /// (`primitive::rewrite_of`), so each gets a key of its own, named with its value; 6 (triangle fan) and
    /// 20 (quad strip) are drawn unrewritten and never reach the drop.
    #[test]
    fn the_rewriting_topologies_get_one_key_each() {
        assert_eq!(indirect_topology_key(crate::primitive::RECT_LIST), DropKey::IndirectTopology17);
        assert_eq!(indirect_topology_key(crate::primitive::LINE_LOOP), DropKey::IndirectTopology18);
        assert_eq!(indirect_topology_key(crate::primitive::QUAD_LIST), DropKey::IndirectTopology19);
        assert_eq!(DropKey::IndirectTopology17.name(), "indirect_topology_17");
        assert_eq!(DropKey::IndirectTopology18.name(), "indirect_topology_18");
        assert_eq!(DropKey::IndirectTopology19.name(), "indirect_topology_19");
        assert_eq!(indirect_topology_key(crate::primitive::TRIANGLE_FAN), DropKey::IndirectTopology);
        assert_eq!(indirect_topology_key(crate::primitive::QUAD_STRIP), DropKey::IndirectTopology);
    }

    /// A rewriting topology without a key of its own would fold back into the shared key, and the line would stop
    /// telling which topology dropped.
    #[test]
    fn every_rewriting_topology_has_a_key_of_its_own() {
        for t in 0..64u32 {
            if crate::primitive::rewrite_of(t) != crate::primitive::Rewrite::None {
                assert_eq!(indirect_topology_key(t).name(), format!("indirect_topology_{t}"), "topology {t}");
            }
        }
    }
}

#[cfg(test)]
mod mesh_drop_tests {
    use super::*;

    /// research/40 section 1: a pipeline that did not resolve counts apart from one that resolved and was built
    /// without a mesh stage; a resolved mesh pipeline runs.
    #[test]
    fn an_unresolved_pipeline_counts_apart_from_one_without_a_mesh_stage() {
        let key = |resolved: Result<bool, String>| mesh_drop(resolved).map(|(k, _)| k);
        assert_eq!(key(Ok(true)), None);
        assert_eq!(key(Ok(false)), Some(DropKey::NoMeshShader));
        // The three messages `resolve_pipeline` returns as `Err`: not built yet, a failed build, never created.
        for m in ["the pipeline is not built yet", "a build failure", "the pipeline was never created"] {
            assert_eq!(key(Err(m.to_string())), Some(DropKey::MeshPipelineUnresolved), "{m}");
        }
    }
}

/// `TESSERA_ADDRS` (any value): log addresses. Read once: `prepare` and `push` run for every draw, and each `getenv`
/// scans the whole environment (live26's profile: about 2 % of the renderer thread).
fn addrs_log() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_ADDRS").is_some())
}

/// `TESSERA_DUMP_SPV=<dir>`: write built SPIR-V there. Read once, for the same reason as [`addrs_log`].
fn dump_spv_dir() -> &'static Option<std::ffi::OsString> {
    static DIR: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("TESSERA_DUMP_SPV"))
}

/// `TESSERA_BLEND_DEFAULT=0` uses the previous null factor and leaves Vulkan's initial state unset.
fn blend_default_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TESSERA_BLEND_DEFAULT").is_none_or(|v| v != "0"))
}

fn blend_factor_value(call: Option<&OMSetBlendFactor>, default_enabled: bool) -> [f32; 4] {
    // Use four ones for a missing blend factor when the default is enabled.
    let default = if default_enabled { [1.0; 4] } else { [0.0; 4] };
    call.filter(|call| call.present != 0).map_or(default, |call| call.factor)
}

#[cfg(test)]
mod blend_factor_tests {
    use super::*;

    #[test]
    fn default_and_null_blend_factor_are_four_ones() {
        let explicit = OMSetBlendFactor { present: 1, factor: [0.25, 0.5, 0.75, 1.0] };
        let null = OMSetBlendFactor { present: 0, ..explicit };
        assert_eq!(blend_factor_value(None, true), [1.0; 4]);
        assert_eq!(blend_factor_value(Some(&null), true), [1.0; 4]);
        assert_eq!(blend_factor_value(Some(&null), false), [0.0; 4]);
        for enabled in [false, true] {
            assert_eq!(blend_factor_value(Some(&explicit), enabled), explicit.factor);
        }
    }
}

/// Translates the records of one recording into a command buffer allocated from `pool`.
pub fn translate_recording(env: &ListEnv<'_>, pool: vk::CommandPool, words: &[u64]) -> Result<Translated, RenderError> {
    let d = env.dev.dev();
    // SAFETY: the pool is live and used by one thread at a time (the caller's duty).
    let cb = unsafe { d.allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1)) }
        .map_err(|e| RenderError::Device(format!("vkAllocateCommandBuffers: {e}")))?[0];
    crate::memprobe::recording_cb_made();
    // SAFETY: `cb` is fresh.
    unsafe { d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(cb_usage())) }
        .map_err(|e| RenderError::Device(format!("vkBeginCommandBuffer: {e}")))?;
    let mut t = Translator {
        env,
        cb,
        stats: Stats::default(),
        gfx: RootState::new(),
        cmp: RootState::new(),
        pipeline: ObjectId::NULL,
        resolved: HashMap::new(),
        in_indirect: false,
        bound: [vk::Pipeline::null(); 2],
        desc_bound_for: [None; 2],
        view_heap: None,
        sampler_heap: None,
        used_heaps: Vec::new(),
        used_sampler_heaps: Vec::new(),
        push_dirty: [true; 2],
        pushed: [[0; 64]; 2],
        pushed_valid: [false; 2],
        rts: Default::default(),
        rt_count: 0,
        dsv: None,
        rendering: false,
        viewport_set: false,
        scissor_set: false,
        title_viewport: None,
        title_scissor: None,
        topology: None,
        topology_applied: false,
        ia: 0,
        ib_bind: None,
        cur_vertex_input: false,
        vb_views: [(vk::Buffer::null(), 0, 0); 32],
        vb_addr: [(0, 0); 32],
        ib_addr: (0, 0, 0),
        vb_mask: 0,
        vb_applied: false,
        blend_default_pending: blend_default_enabled(),
        depth_bounds: (0.0, 1.0),
        drop_reasons: Vec::new(),
        cur_op: Opcode::Close,
        outcome: Outcome::Done,
        had_draw: false,
        drawn: Vec::new(),
        index_size: 2,
        threads_x: 0,
        reach: Vec::new(),
        draw_log: Vec::new(),
        exec_seq: 0,
        planned: HashMap::new(),
        seg_cur: None,
        passes: 0,
        segments: 0,
    };
    t.stats.recordings = 1;
    let mut times = StageTimes::default();
    let mut batch: Vec<(Opcode, u64, AnyCall<'_>)> = Vec::with_capacity(DECODE_BATCH);
    let mut reader = RecordReader::new(words);
    loop {
        // Decode a batch.
        let t0 = thread_cpu_ns();
        batch.clear();
        let mut error = None;
        for item in reader.by_ref() {
            match item {
                Ok(rec) => match AnyCall::decode(rec.opcode, rec.args) {
                    Some(c) => batch.push((rec.opcode, u64::from(rec.header.words), c)),
                    None => {
                        error = Some(format!("a {:?} record does not fit its layout", rec.opcode));
                        break;
                    }
                },
                Err(e) => {
                    error = Some(e.to_string());
                    break;
                }
            }
            if batch.len() == DECODE_BATCH {
                break;
            }
        }
        let t1 = thread_cpu_ns();
        times.decode += t1 - t0;
        for (idx, (op, w, c)) in batch.iter().enumerate() {
            if idx == 0 {
                // The start of the list, or of a batch inside a stretch with no writer yet: bound the indirect commands ahead.
                t.hoist(&batch, 0);
            }
            t.stats.count(*op, *w);
            t.cur_op = *op;
            t.outcome = Outcome::Done;
            t.call(*op, c);
            if t.outcome == Outcome::Done {
                t.stats.issued_op(*op);
            }
            // A writer has run: what follows it up to the next writer reads arguments that are final now.
            if idx + 1 < batch.len() && t.writes_memory(c) {
                t.hoist(&batch, idx + 1);
            }
        }
        times.translate += thread_cpu_ns() - t1;
        if let Some(e) = error {
            t.end_rendering();
            t.seg_close();
            // SAFETY: recording; ended so that the pool can reset it.
            let _ = unsafe { d.end_command_buffer(cb) };
            return Err(RenderError::Trace(e));
        }
        if batch.len() < DECODE_BATCH {
            break;
        }
    }
    let t1 = thread_cpu_ns();
    t.end_rendering();
    t.seg_close();
    // SAFETY: the command buffer is recording.
    unsafe { d.end_command_buffer(cb) }.map_err(|e| RenderError::Device(format!("vkEndCommandBuffer: {e}")))?;
    times.translate += thread_cpu_ns() - t1;
    Ok(Translated { cb, used_heaps: t.used_heaps, used_sampler_heaps: t.used_sampler_heaps, stats: t.stats, times, drop_reasons: t.drop_reasons, had_draw: t.had_draw, drawn: t.drawn, reach: t.reach, draw_log: t.draw_log })
}

impl Translator<'_> {
    fn d(&self) -> &ash::Device {
        self.env.dev.dev()
    }

    fn drop_call(&mut self, why: &str) {
        self.stats.dropped += 1;
        self.outcome = Outcome::Failed;
        self.stats.reason(self.cur_op, why);
        if !self.drop_reasons.iter().any(|r| r == why) && self.drop_reasons.len() < 8 {
            self.drop_reasons.push(why.to_string());
        }
    }

    /// A dropped draw or dispatch: what `drop_call` does, plus one count by cause and side for the `tessera-drops:` line.
    fn drop_draw(&mut self, key: DropKey, side: DropSide, why: &str) {
        crate::drops::note(key, side);
        self.drop_call(why);
    }

    fn not_translated(&mut self, why: &str) {
        self.stats.not_translated(self.cur_op);
        self.stats.reason(self.cur_op, why);
        self.outcome = Outcome::Failed;
    }

    fn ignored(&mut self, why: &str) {
        self.stats.ignored(self.cur_op);
        self.stats.reason(self.cur_op, why);
        self.outcome = Outcome::Ignored;
    }

    fn end_rendering(&mut self) {
        if self.rendering {
            // SAFETY: rendering was begun on this command buffer.
            unsafe { self.d().cmd_end_rendering(self.cb) };
            self.rendering = false;
            self.seg_close();
        }
    }

    /// A global memory barrier that is not the title's and is not counted in the frame's barriers (breakdown stamps).
    fn raw_barrier(&self) {
        let mb = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
        // SAFETY: recording, outside rendering.
        unsafe { self.d().cmd_pipeline_barrier2(self.cb, &vk::DependencyInfo::default().memory_barriers(&mb)) };
        self.env.ts.bd_barriers.set(self.env.ts.bd_barriers.get() + 1);
    }

    /// Opens a timed segment of `kind` (breakdown mode; outside rendering). A segment of the same kind stays open; another kind closes it.
    fn seg_open(&mut self, kind: SegKind) {
        let ts = self.env.ts;
        if !ts.bd {
            return;
        }
        if let Some(i) = self.seg_cur {
            if ts.segs.borrow()[i].kind == kind {
                return;
            }
            self.seg_close();
        }
        let q0 = ts.next.get();
        if q0 + 2 > crate::breakdown::BD_QUERIES {
            ts.overflow.set(ts.overflow.get() + 1);
            return;
        }
        ts.next.set(q0 + 2);
        self.raw_barrier();
        // SAFETY: recording; the pool belongs to this submission and was reset on the host before it.
        unsafe { self.d().cmd_write_timestamp2(self.cb, vk::PipelineStageFlags2::BOTTOM_OF_PIPE, ts.pool, q0) };
        let mut atts = Vec::new();
        if kind == SegKind::Graphics {
            let info = |slot: u32, t: &Target| AttInfo { slot, id: u64::from(t.id.index()), format: crate::objects::format_label(t.format), w: (t.img.width >> t.mip).max(1), h: (t.img.height >> t.mip).max(1) };
            for (i, t) in self.rts.iter().enumerate() {
                if let Some(t) = t {
                    atts.push(info(i as u32, t));
                }
            }
            if let Some(t) = &self.dsv {
                atts.push(info(8, t));
            }
        }
        let pass = self.passes;
        if kind == SegKind::Graphics {
            self.passes += 1;
        }
        let mut segs = ts.segs.borrow_mut();
        segs.push(SegMeta { recording: ts.recording.get(), pass, seq: self.segments, kind, q0, q1: u32::MAX, atts, draws: 0, indirect: 0, mesh: 0, dispatches: 0, groups: 0, pipelines: Default::default() });
        self.segments += 1;
        self.seg_cur = Some(segs.len() - 1);
    }

    /// Closes the open segment with a stamp after a global barrier (outside rendering).
    fn seg_close(&mut self) {
        let Some(i) = self.seg_cur.take() else { return };
        let ts = self.env.ts;
        self.raw_barrier();
        let q1 = ts.segs.borrow()[i].q0 + 1;
        // SAFETY: recording; the query was reserved by `seg_open`.
        unsafe { self.d().cmd_write_timestamp2(self.cb, vk::PipelineStageFlags2::BOTTOM_OF_PIPE, ts.pool, q1) };
        ts.segs.borrow_mut()[i].q1 = q1;
    }

    /// Counts what a draw or dispatch just issued into the open segment: direct draws, indirect commands, mesh dispatches, compute
    /// dispatches and the thread groups the CPU knows.
    fn seg_note(&mut self, draws: u64, indirect: u64, mesh: u64, dispatches: u64, groups: u64) {
        if let Some(i) = self.seg_cur {
            let p = u64::from(self.pipeline.index());
            let mut segs = self.env.ts.segs.borrow_mut();
            let g = &mut segs[i];
            g.draws += draws;
            g.indirect += indirect;
            g.mesh += mesh;
            g.dispatches += dispatches;
            g.groups += groups;
            *g.pipelines.entry(p).or_insert(0) += draws + indirect + mesh + dispatches;
        }
    }

    /// A global barrier followed by a timed segment of `kind` (copies, clears, fills, the clamp). The segment ends at the next barrier.
    fn xfer_begin(&mut self, kind: SegKind) {
        self.barrier_all();
        self.seg_open(kind);
    }

    fn barrier_all(&mut self) {
        self.end_rendering();
        self.seg_close();
        let mb = [vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
        let info = vk::DependencyInfo::default().memory_barriers(&mb);
        // SAFETY: recording, outside rendering.
        unsafe { self.d().cmd_pipeline_barrier2(self.cb, &info) };
        self.stats.barriers += 1;
    }

    /// Writes the timestamp before the submission's first title draw, once.
    fn first_draw_mark(&mut self) {
        self.had_draw = true;
        if !self.env.ts.first_done.replace(true) {
            // SAFETY: recording; the query pool belongs to this submission and was reset by its first command buffer.
            unsafe { self.d().cmd_write_timestamp2(self.cb, vk::PipelineStageFlags2::BOTTOM_OF_PIPE, self.env.ts.pool, TS_FIRST_DRAW) };
        }
    }

    fn image(&self, id: ObjectId) -> Option<Rc<ImageObj>> {
        self.env.objects.image(self.env.dev, id)
    }

    fn root(&mut self, graphics: bool) -> &mut RootState {
        if graphics { &mut self.gfx } else { &mut self.cmp }
    }

    fn set_constants(&mut self, graphics: bool, slot: u32, offset: u32, values: impl Iterator<Item = u32>) {
        let mut bad = false;
        let rs = self.root(graphics);
        for (i, v) in values.enumerate() {
            let (s, dw) = (slot as usize, offset as usize + i);
            if s < ROOT_SLOTS && dw < ROOT_DWORDS {
                rs.consts[s][dw] = v;
            } else {
                bad = true;
            }
        }
        if bad {
            self.stats.root_state_dropped += 1;
        }
        self.push_dirty[usize::from(!graphics)] = true;
    }

    fn set_table(&mut self, graphics: bool, slot: u32, handle: u64) {
        if (slot as usize) < ROOT_SLOTS {
            self.root(graphics).table[slot as usize] = handle;
        } else {
            self.stats.root_state_dropped += 1;
        }
        self.push_dirty[usize::from(!graphics)] = true;
    }

    fn set_view(&mut self, graphics: bool, slot: u32, address: u64) {
        if (slot as usize) < ROOT_SLOTS {
            self.root(graphics).view[slot as usize] = address;
        } else {
            self.stats.root_state_dropped += 1;
        }
        self.push_dirty[usize::from(!graphics)] = true;
    }

    fn call(&mut self, op: Opcode, c: &AnyCall<'_>) {
        match c {
            AnyCall::Reset(r) => self.reset(r.pipeline),
            AnyCall::ResetX(r) => self.reset(r.pipeline),
            AnyCall::Close(_) => self.end_rendering(),
            AnyCall::SetPipelineState(p) => {
                self.pipeline = p.pipeline;
                self.push_dirty = [true; 2];
            }
            AnyCall::SetGraphicsRoot32BitConstants(r) => self.set_constants(true, r.slot, r.offset, r.values.iter()),
            AnyCall::SetComputeRoot32BitConstants(r) => self.set_constants(false, r.slot, r.offset, r.values.iter()),
            AnyCall::SetGraphicsRoot32BitConstant(r) => self.set_constants(true, r.slot, r.offset, std::iter::once(r.value)),
            AnyCall::SetComputeRoot32BitConstant(r) => self.set_constants(false, r.slot, r.offset, std::iter::once(r.value)),
            AnyCall::SetGraphicsRootDescriptorTable(r) => self.set_table(true, r.slot, r.handle),
            AnyCall::SetComputeRootDescriptorTable(r) => self.set_table(false, r.slot, r.handle),
            AnyCall::SetGraphicsRootConstantBufferView(r) => self.set_view(true, r.slot, r.address),
            AnyCall::SetGraphicsRootShaderResourceView(r) => self.set_view(true, r.slot, r.address),
            AnyCall::SetGraphicsRootUnorderedAccessView(r) => {
                self.note_root_uav(r.address);
                self.set_view(true, r.slot, r.address)
            }
            AnyCall::SetComputeRootConstantBufferView(r) => self.set_view(false, r.slot, r.address),
            AnyCall::SetComputeRootShaderResourceView(r) => self.set_view(false, r.slot, r.address),
            AnyCall::SetComputeRootUnorderedAccessView(r) => {
                self.note_root_uav(r.address);
                self.set_view(false, r.slot, r.address)
            }
            AnyCall::SetDescriptorHeaps(h) => {
                self.view_heap = None;
                self.sampler_heap = None;
                for id in &h.heaps[..(h.count as usize).min(2)] {
                    match self.env.objects.heaps.get(id).map(|d| d.kind) {
                        Some(0) => {
                            self.view_heap = Some(*id);
                            if !self.used_heaps.contains(id) {
                                self.used_heaps.push(*id);
                            }
                        }
                        Some(1) => {
                            self.sampler_heap = Some(*id);
                            if !self.used_sampler_heaps.contains(id) {
                                self.used_sampler_heaps.push(*id);
                            }
                        }
                        _ => {}
                    }
                }
                self.desc_bound_for = [None; 2];
                self.push_dirty = [true; 2];
            }
            AnyCall::RSSetViewports(v) => {
                if let Some(vp) = v.viewports.get(0) {
                    self.set_viewport(vp);
                }
            }
            AnyCall::RSSetScissorRects(s) => {
                if let Some(r) = s.rects.get(0) {
                    // vkCmdSetScissor needs offsets of 0 or more (VUID-vkCmdSetScissor-x-00595); a rectangle that
                    // starts left of or above the target is cut at 0, the part outside is outside the target anyway.
                    let (left, top) = (r.left.max(0), r.top.max(0));
                    let rect = vk::Rect2D {
                        offset: vk::Offset2D { x: left, y: top },
                        extent: vk::Extent2D { width: (i64::from(r.right) - i64::from(left)).clamp(0, i64::from(i32::MAX)) as u32, height: (i64::from(r.bottom) - i64::from(top)).clamp(0, i64::from(i32::MAX)) as u32 },
                    };
                    if r.left < 0 || r.top < 0 {
                        self.stats.reason(self.cur_op, "a scissor rectangle with a negative corner was cut at 0");
                    }
                    // SAFETY: recording.
                    unsafe { self.d().cmd_set_scissor(self.cb, 0, &[rect]) };
                    self.title_scissor = Some(rect);
                    self.scissor_set = true;
                }
            }
            AnyCall::IASetPrimitiveTopology(t) => {
                self.ia = t.topology;
                let topo = if crate::primitive::enabled() {
                    crate::primitive::host_topology(t.topology)
                } else {
                    match t.topology {
                        1 => Some(vk::PrimitiveTopology::POINT_LIST),
                        2 => Some(vk::PrimitiveTopology::LINE_LIST),
                        3 => Some(vk::PrimitiveTopology::LINE_STRIP),
                        4 => Some(vk::PrimitiveTopology::TRIANGLE_LIST),
                        5 => Some(vk::PrimitiveTopology::TRIANGLE_STRIP),
                        _ => None,
                    }
                };
                if topo.is_none() {
                    self.not_translated(&format!("topology {}", t.topology));
                }
                if self.topology != topo {
                    self.topology = topo;
                    self.topology_applied = false;
                }
            }
            AnyCall::OMSetBlendFactor(b) => self.set_blend_factor(Some(b)),
            AnyCall::OMSetStencilRef(s) => {
                // SAFETY: recording.
                unsafe { self.d().cmd_set_stencil_reference(self.cb, vk::StencilFaceFlags::FRONT_AND_BACK, s.value) };
            }
            AnyCall::OMSetDepthBoundsX(b) => self.depth_bounds = (b.min, b.max),
            AnyCall::IASetIndexBuffer(ib) => self.set_index_buffer(ib.present, ib.address, ib.size, ib.format),
            AnyCall::IASetVertexBuffers(vb) => self.set_vertex_buffers(vb),
            AnyCall::OMSetRenderTargets(r) => {
                self.end_rendering();
                self.rts = Default::default();
                self.rt_count = r.count;
                let mut k = 0;
                for i in 0..r.count as usize {
                    if r.present_mask >> i & 1 != 0 {
                        if let Some(v) = r.views.get(k) {
                            self.rts[i] = self.target(&v, false);
                        }
                        k += 1;
                    }
                }
                self.dsv = if r.depth_present != 0 { r.views.get(k).and_then(|v| self.target(&v, true)) } else { None };
                self.viewport_set = false;
                self.scissor_set = false;
            }
            AnyCall::ClearRenderTargetView(c) => self.clear_color(c.color, &c.view, c.rects),
            AnyCall::ClearDepthStencilView(c) => self.clear_depth(c.flags, c.depth, c.stencil, &c.view, c.rects),
            AnyCall::DrawInstanced(d) => {
                if self.prepare(true) {
                    self.first_draw_mark();
                    match self.rewrite_draw(false, d.vertex_count_per_instance, d.instance_count, d.start_vertex, 0, d.start_instance) {
                        Rw::Plain => {
                            // SAFETY: recording, inside rendering with a graphics pipeline bound.
                            unsafe { self.d().cmd_draw(self.cb, d.vertex_count_per_instance, d.instance_count, d.start_vertex, d.start_instance) };
                            self.seg_note(1, 0, 0, 0, 0);
                            self.stats.issued += 1;
                        }
                        Rw::Done => {
                            self.seg_note(1, 0, 0, 0, 0);
                            self.stats.issued += 1;
                        }
                        Rw::Dropped => {}
                    }
                }
            }
            AnyCall::DrawIndexedInstanced(d) => {
                if self.prepare(true) {
                    self.first_draw_mark();
                    self.stats.bytes_index += u64::from(d.index_count_per_instance) * u64::from(self.index_size);
                    match self.rewrite_draw(true, d.index_count_per_instance, d.instance_count, d.start_index, d.base_vertex, d.start_instance) {
                        Rw::Plain => {
                            // SAFETY: as above, with an index buffer bound by the title.
                            unsafe { self.d().cmd_draw_indexed(self.cb, d.index_count_per_instance, d.instance_count, d.start_index, d.base_vertex, d.start_instance) };
                            self.seg_note(1, 0, 0, 0, 0);
                            self.stats.issued += 1;
                        }
                        Rw::Done => {
                            self.seg_note(1, 0, 0, 0, 0);
                            self.stats.issued += 1;
                        }
                        Rw::Dropped => {}
                    }
                }
            }
            AnyCall::DispatchMesh(d) => self.dispatch_mesh(d.x, d.y, d.z),
            AnyCall::DispatchMeshX(d) => {
                if d.indirect != 0 {
                    self.not_translated("DispatchMeshX with an indirect arguments address");
                } else {
                    self.dispatch_mesh(d.x, 1, 1);
                }
            }
            AnyCall::Dispatch(d) => self.dispatch(d.x, d.y, d.z),
            AnyCall::DispatchX(d) => self.dispatch_x(d.x, d.y, d.z, d.flags),
            AnyCall::ExecuteIndirect(e) => self.execute_indirect(e),
            AnyCall::CopyBufferRegion(c) => self.copy_buffer(c.dst, c.src, c.dst_offset, c.src_offset, c.len),
            AnyCall::CopyResource(c) => self.copy_resource(c.dst, c.src),
            AnyCall::CopyResourceX(c) => self.copy_resource(c.dst, c.src),
            AnyCall::CopyTextureRegion(c) => self.copy_texture(c.x, c.y, c.z, &c.dst, &c.src, c.source_box),
            AnyCall::CopyTextureRegionX(c) => self.copy_texture(c.x, c.y, c.z, &c.dst, &c.src, c.source_box),
            AnyCall::ResolveSubresource(r) => self.resolve_subresource(r),
            AnyCall::CopyMemoryToMemoryX(c) => self.copy_memory(c.dst, c.src, c.len),
            AnyCall::Write32BitValueBottomOfPipeX(w) => self.write_value(w.address, &u64::from(w.value).to_le_bytes()[..4]),
            AnyCall::Write64BitValueBottomOfPipeX(w) => self.write_value(w.address, &w.value.to_le_bytes()),
            AnyCall::Wait32BitValueX(_) | AnyCall::Wait64BitValueX(_) => self.ignored("wait on a memory value: lists run in recorded order, each submission to completion"),
            AnyCall::ResourceBarrier(b) => {
                let needs = b.barriers.iter().any(|x| x.kind != 0 || x.before != x.after);
                if needs {
                    self.barrier_all();
                }
            }
            AnyCall::Barrier(_) => self.barrier_all(),
            AnyCall::SetGraphicsRootSignature(_) | AnyCall::SetComputeRootSignature(_) => self.ignored("root signature bind: root parameters are taken from the shader's own layout"),
            AnyCall::SetPixelShaderDepthForceZOrderX(_) => self.ignored("depth order hint"),
            AnyCall::DriverHintX(_) => self.ignored("driver hint"),
            AnyCall::AllocateFromCommandAllocatorX(_) => self.ignored("allocator address: the memory is title memory already"),
            AnyCall::OMSetSampleMaskX(m) => {
                if m.mask == u64::MAX || m.mask == 0xffff_ffff {
                    self.ignored("sample mask is all ones");
                } else {
                    self.not_translated("sample mask other than all ones");
                }
            }
            AnyCall::RSSetShadingRate(_) => self.ignored("variable rate shading is not used"),
            AnyCall::ResolveQueryData(_) | AnyCall::BeginQuery(_) | AnyCall::EndQuery(_) => self.not_translated("queries are not replayed"),
            // Everything else is a call this build does not translate: counted by opcode.
            _ => self.not_translated(op.name()),
        }
    }

    fn reset(&mut self, pipeline: ObjectId) {
        self.end_rendering();
        self.gfx = RootState::new();
        self.cmp = RootState::new();
        self.pipeline = pipeline;
        self.view_heap = None;
        self.sampler_heap = None;
        self.rts = Default::default();
        self.rt_count = 0;
        self.dsv = None;
        self.viewport_set = false;
        self.scissor_set = false;
        self.title_viewport = None;
        self.title_scissor = None;
        self.blend_default_pending = blend_default_enabled();
        self.push_dirty = [true; 2];
        self.pushed_valid = [false; 2];
        self.desc_bound_for = [None; 2];
    }

    fn set_blend_factor(&mut self, call: Option<&OMSetBlendFactor>) {
        let factor = blend_factor_value(call, blend_default_enabled());
        // SAFETY: recording.
        unsafe { self.d().cmd_set_blend_constants(self.cb, &factor) };
        self.blend_default_pending = false;
    }

    /// A render or depth target view of the title as an image and the view of its mip and slice.
    fn target(&mut self, v: &RtvView, depth: bool) -> Option<Target> {
        if v.resource.is_null() {
            return None;
        }
        let Some(img) = self.image(v.resource) else {
            self.stats.reason(self.cur_op, "render target is not an image this build can make");
            return None;
        };
        // Render target views: [format, dimension, mip, first slice or plane, ...]; depth views:
        // [format, dimension, flags, mip, first slice, size].
        let (dim, mip, layer) = if v.described != 0 {
            if depth { (v.desc[1], v.desc[3], if v.desc[1] == 4 { v.desc[4] } else { 0 }) } else { (v.desc[1], v.desc[2], if v.desc[1] == 5 { v.desc[3] } else { 0 }) }
        } else {
            (0, 0, 0)
        };
        let _ = dim;
        let (mip, layer) = (mip.min(img.mips - 1), layer.min(img.layers.saturating_sub(1)));
        let fmt = if v.described != 0 && v.desc[0] != 0 { vk_format_for(v.desc[0], depth) } else { None };
        let format = match fmt {
            Some(f) if !depth && f != img.format && same_size(f, img.format) => f,
            _ => img.format,
        };
        let aspect = if depth {
            vk::ImageAspectFlags::DEPTH | if has_stencil(img.format) { vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::empty() }
        } else {
            vk::ImageAspectFlags::COLOR
        };
        let key = ViewKey { format, ty: vk::ImageViewType::TYPE_2D, base_mip: mip, mips: 1, base_layer: layer, layers: 1, aspect: aspect.as_raw(), components: Default::default() };
        match img.view(self.env.dev, key) {
            Ok(view) => Some(Target { id: v.resource, img, view, mip, format }),
            Err(m) => {
                self.stats.reason(self.cur_op, &m);
                None
            }
        }
    }

    /// Live preflight: a viewport Vulkan rejects (NaN, empty or negative width, larger than the device limit, depth
    /// outside 0..1 or reversed) is replaced by none: the previous one stays. Returns true when it was refused.
    fn viewport_refused(&mut self, v: &Viewport) -> bool {
        let Some(l) = self.env.live else { return false };
        let max = if l.max_viewport > 0.0 { l.max_viewport } else { 16384.0 };
        let bad = [v.x, v.y, v.width, v.height, v.min_depth, v.max_depth].iter().any(|f| !f.is_finite())
            || v.width <= 0.0
            || v.height == 0.0
            || v.width > max
            || v.height.abs() > max
            || !(0.0..=1.0).contains(&v.min_depth)
            || !(0.0..=1.0).contains(&v.max_depth)
            || v.min_depth > v.max_depth;
        if bad {
            self.stats.preflight_refused += 1;
            self.not_translated("preflight: the viewport is one Vulkan rejects");
        }
        bad
    }

    fn set_viewport(&mut self, v: Viewport) {
        if self.viewport_refused(&v) {
            return;
        }
        let vp = vk::Viewport { x: v.x, y: v.y + v.height, width: v.width, height: -v.height, min_depth: v.min_depth, max_depth: v.max_depth };
        // SAFETY: recording.
        unsafe { self.d().cmd_set_viewport(self.cb, 0, &[vp]) };
        self.title_viewport = Some(v);
        self.viewport_set = true;
    }

    fn set_index_buffer(&mut self, present: u32, address: u64, size: u32, format: u32) {
        if present == 0 {
            return;
        }
        let ty = match format {
            57 => {
                self.index_size = 2;
                vk::IndexType::UINT16
            }
            42 => {
                self.index_size = 4;
                vk::IndexType::UINT32
            }
            _ => {
                self.not_translated(&format!("index format {format}"));
                return;
            }
        };
        self.ib_addr = (address, size, format);
        let _site = crate::sites::enter(crate::sites::Site::IndexBind);
        match self.env.world.gpu_view(address, u64::from(size).max(1)) {
            Ok((buf, off)) => {
                // SAFETY: recording; the buffer is the pool's live sparse mirror.
                unsafe { self.d().cmd_bind_index_buffer(self.cb, buf, off, ty) };
                self.ib_bind = Some((buf, off, ty));
            }
            Err(e) => self.drop_call(&format!("index buffer: {e}")),
        }
    }

    fn set_vertex_buffers(&mut self, vb: &tessera_proto::calls::IASetVertexBuffers) {
        let n = vb.count as usize;
        if n == 0 {
            return;
        }
        let mut bufs = [vk::Buffer::null(); 32];
        let mut offs = [0u64; 32];
        let _site = crate::sites::enter(crate::sites::Site::VertexBind);
        for i in 0..n.min(32) {
            let v = vb.views[i];
            self.stats.bytes_vertex += u64::from(v.size);
            match self.env.world.gpu_view(v.address, u64::from(v.size).max(1)) {
                Ok((b, o)) => {
                    bufs[i] = b;
                    offs[i] = o;
                }
                Err(e) => {
                    self.drop_call(&format!("vertex buffer: {e}"));
                    return;
                }
            }
        }
        for i in 0..n.min(32) {
            if let Some(k) = (vb.start_slot as usize).checked_add(i).filter(|&k| k < 32) {
                self.vb_views[k] = (bufs[i], offs[i], vb.views[i].stride);
                self.vb_addr[k] = (vb.views[i].address, vb.views[i].size);
                self.vb_mask |= 1 << k;
            }
        }
        self.vb_applied = false;
        // SAFETY: recording; the buffers are the pool's live sparse mirror.
        unsafe { self.d().cmd_bind_vertex_buffers(self.cb, vb.start_slot, &bufs[..n.min(32)], &offs[..n.min(32)]) };
    }

    /// Draws a console quad list, line loop or rectangle list (`primitive.rs`) as host triangles or lines over a generated index
    /// buffer. `first` is the first vertex (direct) or first index (indexed). The title's draw goes out as it is (`Rw::Plain`) for any
    /// other topology and for the rectangle cases the notes in `primitive.rs` list.
    fn rewrite_draw(&mut self, indexed: bool, count: u32, instances: u32, first: u32, base_vertex: i32, first_instance: u32) -> Rw {
        use crate::primitive::{self as prim, Rewrite};
        let kind = prim::rewrite_of(self.ia);
        if kind == Rewrite::None || !prim::enabled() || (self.in_indirect && self.env.pipelines.uses_rect_gs(self.ia)) {
            return Rw::Plain;
        }
        let env = self.env;
        // The vertex indices of the draw, and the base vertex added to them.
        let (src, base): (Vec<u32>, i32) = if indexed {
            let (addr, _, _) = self.ib_addr;
            let size = u64::from(self.index_size);
            let Some(b) = crate::sites::with(crate::sites::Site::DrawRead, || env.world.read(addr + u64::from(first) * size, count as usize * size as usize)) else {
                self.drop_draw(DropKey::RewriteIndexUnreadable, DropSide::Graphics, "a rewritten topology reads the index buffer on the CPU and it is not readable");
                return Rw::Dropped;
            };
            let v = if size == 2 { b.as_chunks::<2>().0.iter().map(|c| u32::from(u16::from_le_bytes(*c))).collect() } else { b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect() };
            (v, base_vertex)
        } else {
            ((0..count).collect(), first as i32)
        };
        let Some(kit) = env.rects else {
            self.drop_draw(DropKey::RewriteNoScratch, DropSide::Graphics, "no scratch ring for a rewritten topology");
            return Rw::Dropped;
        };
        let idx: Vec<u32> = match kind {
            Rewrite::Quads => prim::quad_indices(&src),
            Rewrite::Loop => prim::loop_indices(&src),
            _ => Vec::new(),
        };
        let mut binds: Vec<(u32, vk::Buffer, u64, u32)> = Vec::new();
        let (indices, rects) = if kind == Rewrite::Rects {
            let rects = src.len() / 3;
            if rects == 0 {
                return Rw::Done;
            }
            if !self.cur_vertex_input {
                self.stats.reason(self.cur_op, "rectangle list: the vertex shader has no matched stage inputs, only the first triangle of each rectangle is drawn");
                return Rw::Plain;
            }
            let Some(def) = env.pipelines.def(self.pipeline) else { return Rw::Plain };
            // The per-vertex elements by slot, with their offsets resolved.
            let mut slots: std::collections::BTreeMap<u32, Vec<(u32, u32)>> = Default::default();
            let mut next_off: HashMap<u32, u32> = HashMap::new();
            let mut position = None;
            for (_, _, fmt, slot, off, class) in &def.state.input_elements {
                let size = crate::objects::vk_format_for(*fmt, false).map_or(0, crate::pipelines::vertex_format_bytes);
                let at = if *off == u32::MAX { *next_off.get(slot).unwrap_or(&0) } else { *off };
                next_off.insert(*slot, at + size);
                if *class == 0 {
                    slots.entry(*slot).or_default().push((at, *fmt));
                    if position.is_none()
                        && let Some(view) = self.vb_views.get(*slot as usize)
                        && let Some(element) = prim::RectPosition::new(at, *fmt, view.2 as usize)
                    {
                        position = Some((*slot, element));
                    }
                }
            }
            let ids: Vec<i64> = src.iter().take(rects * 3).map(|&i| i64::from(i) + i64::from(base)).collect();
            let (lo, hi) = (ids.iter().copied().min().unwrap_or(0), ids.iter().copied().max().unwrap_or(0));
            if lo < 0 {
                self.drop_draw(DropKey::NegativeVertex, DropSide::Graphics, "a rectangle list draw reaches a negative vertex");
                return Rw::Dropped;
            }
            // Expand the position slot first so every buffer uses the same corner and indices.
            let position_slot = position.and_then(|(slot, _)| slots.remove_entry(&slot));
            let mut corners = vec![1; rects];
            for (slot, elements) in position_slot.into_iter().chain(slots) {
                let k = slot as usize;
                if k >= 32 || self.vb_mask >> k & 1 == 0 {
                    self.stats.reason(self.cur_op, "rectangle list: a vertex slot of the layout has no buffer, only the first triangle of each rectangle is drawn");
                    return Rw::Plain;
                }
                let stride = self.vb_views[k].2 as usize;
                let (addr, size) = self.vb_addr[k];
                if stride == 0 || (hi as u64 + 1) * stride as u64 > u64::from(size) {
                    self.stats.reason(self.cur_op, "rectangle list: vertices outside their vertex buffer view, only the first triangle of each rectangle is drawn");
                    return Rw::Plain;
                }
                let Some(data) = crate::sites::with(crate::sites::Site::DrawRead, || env.world.read(addr + lo as u64 * stride as u64, (hi - lo + 1) as usize * stride)) else {
                    self.stats.reason(self.cur_op, "rectangle list: the vertex buffer is not readable on the CPU, only the first triangle of each rectangle is drawn");
                    return Rw::Plain;
                };
                let mut gathered = Vec::with_capacity(rects * 3 * stride);
                for &i in &ids {
                    let at = (i - lo) as usize * stride;
                    gathered.extend_from_slice(&data[at..at + stride]);
                }
                let Some((buf, off, mem)) = kit.take((rects * 4 * stride) as u64) else {
                    self.stats.reason(self.cur_op, "rectangle list: the scratch ring is full, only the first triangle of each rectangle is drawn");
                    return Rw::Plain;
                };
                if let Some((position_slot, element)) = position && position_slot == slot {
                    for (corner, input) in corners.iter_mut().zip(gathered.chunks_exact(stride * 3)) {
                        *corner = element.corner(input, stride);
                    }
                }
                prim::expand_rects_with_corners(&gathered, mem, stride, &elements, corners.iter().copied());
                binds.push((slot, buf, off, stride as u32));
            }
            (prim::rect_indices_for(corners.into_iter()), rects)
        } else {
            (idx, 0)
        };
        if indices.is_empty() {
            return Rw::Done;
        }
        let Some((ibuf, ioff, mem)) = kit.take(indices.len() as u64 * 4) else {
            self.drop_draw(DropKey::RewriteScratchFull, DropSide::Graphics, "the scratch ring for rewritten topologies is full");
            return Rw::Dropped;
        };
        for (c, v) in mem.as_chunks_mut::<4>().0.iter_mut().zip(&indices) {
            c.copy_from_slice(&v.to_le_bytes());
        }
        let d = self.env.dev.dev();
        // SAFETY: recording inside rendering with a graphics pipeline bound; the ring buffer outlives the submission (it is reused only
        // when the next one starts, with the GPU idle); the generated indices stay inside the vertices the draw reads.
        unsafe {
            for (slot, buf, off, stride) in &binds {
                d.cmd_bind_vertex_buffers2(self.cb, *slot, &[*buf], &[*off], None, Some(&[u64::from(*stride)]));
            }
            d.cmd_bind_index_buffer(self.cb, ibuf, ioff, vk::IndexType::UINT32);
            d.cmd_draw_indexed(self.cb, indices.len() as u32, instances, 0, if kind == Rewrite::Rects { 0 } else { base }, first_instance);
            if let Some((b, o, t)) = self.ib_bind {
                d.cmd_bind_index_buffer(self.cb, b, o, t);
            }
        }
        if !binds.is_empty() {
            self.vb_applied = false;
        }
        self.stats.bytes_index += indices.len() as u64 * 4;
        if crate::drawlog::active() {
            crate::drawlog::line(&format!("tessera-draw: p{} rewrite {kind:?}: {} vertices in, {} indices out, {} rectangles, {} expanded vertex slots", crate::drawlog::present(), src.len(), indices.len(), rects, binds.len()));
        }
        Rw::Done
    }

    fn resolve_pipeline(&mut self, id: ObjectId) -> Result<Arc<Built>, String> {
        let key = self.env.pipelines.draw_key(self.attach_key(), self.ia, self.in_indirect);
        if let Some(r) = self.resolved.get(&(id, key)) {
            return r.clone();
        }
        // A graphics pipeline is built for the attachments bound now (one pipeline per set of formats): Vulkan wants the
        // pipeline's attachment formats equal to the bound views' (research/12 section 5).
        if let Some(l) = self.env.live
            && !l.block_pipelines
        {
            // Live: never wait. A variant that is not ready is queued, and this draw is skipped (not cached: the
            // next recording asks again).
            return match self.env.pipelines.poll_draw_variant(id, key) {
                crate::pipelines::Poll::Ready(b) => {
                    self.resolved.insert((id, key), Ok(b.clone()));
                    Ok(b)
                }
                crate::pipelines::Poll::NotReady => Err(UNREADY.to_string()),
                crate::pipelines::Poll::Failed(m) => {
                    self.resolved.insert((id, key), Err(m.clone()));
                    Err(m)
                }
                crate::pipelines::Poll::Unknown => {
                    let r = Err("the pipeline was never created".to_string());
                    self.resolved.insert((id, key), r.clone());
                    r
                }
            };
        }
        let (r, waited) = self.env.pipelines.get_draw_variant(id, key);
        if waited > 0 {
            self.stats.pipeline_waits += 1;
            self.stats.pipeline_wait_ns += waited;
        }
        let r = match r {
            Ok(Some(b)) => Ok(b),
            Ok(None) => Err("the pipeline was never created".to_string()),
            Err(m) => Err(m),
        };
        self.resolved.insert((id, key), r.clone());
        r
    }

    /// Binds the pipeline, descriptors and push constants for a draw (`graphics`) or a dispatch.
    fn prepare(&mut self, graphics: bool) -> bool {
        let side = drop_side(graphics);
        // Debugging aid: TESSERA_MAX_DRAWS=n stops issuing draws and dispatches after n (to find which one
        // loses the device).
        static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        static USED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let limit = *LIMIT.get_or_init(|| std::env::var("TESSERA_MAX_DRAWS").ok().and_then(|v| v.parse().ok()).unwrap_or(u64::MAX));
        static SKIP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let skip = *SKIP.get_or_init(|| std::env::var("TESSERA_SKIP_DRAWS").ok().and_then(|v| v.parse().ok()).unwrap_or(0));
        let used = USED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if used >= limit || used < skip {
            self.drop_draw(DropKey::DebugLimit, side, "debug limit TESSERA_MAX_DRAWS / TESSERA_SKIP_DRAWS");
            return false;
        }
        if addrs_log() {
            eprintln!("tessera: draw/dispatch number {used} graphics {graphics} pipeline object {:?}", self.pipeline);
        }
        let built = match self.resolve_pipeline(self.pipeline) {
            Ok(b) => b,
            Err(m) => {
                let unready = m == UNREADY;
                if unready {
                    self.stats.pipeline_unready += 1;
                }
                self.drop_draw(if unready { DropKey::PipelineUnready } else { DropKey::PipelineFailed }, side, &format!("pipeline: {}", short(&m)));
                return false;
            }
        };
        if let (Some(dir), Some(c)) = (dump_spv_dir().clone(), built.group0.as_ref()) {
            // Debugging aid: the SPIR-V of every shader a draw or dispatch uses, named by pipeline object id (outside the tree only).
            let path = std::path::Path::new(&dir).join(format!("pipe-{:08x}.spv", self.pipeline.0));
            let _ = std::fs::write(path, c.spirv.bytes());
            eprintln!("tessera: pipeline {:?} user data {:?} root views {:#x}", self.pipeline, c.user_data, built.root_view_slots);
        }
        let is_gfx = built.bind_point == vk::PipelineBindPoint::GRAPHICS;
        if is_gfx != graphics {
            self.drop_draw(DropKey::PipelineKind, side, "the bound pipeline is of the other kind");
            return false;
        }
        if let Some(why) = self.skip_reason(graphics, built.mesh) {
            self.drop_draw(DropKey::DebugSkip, side, why);
            return false;
        }
        let bi = pbind(built.bind_point);
        self.cur_vertex_input = built.vertex_input;
        if graphics {
            if !self.ensure_rendering(&built) {
                return false;
            }
        } else {
            self.end_rendering();
        }
        if self.bound[bi] != built.pipeline {
            // SAFETY: recording; the pipeline is built and outlives the submission.
            unsafe { self.d().cmd_bind_pipeline(self.cb, built.bind_point, built.pipeline) };
            self.bound[bi] = built.pipeline;
            self.vb_applied = false;
            // Dynamic topology survives a bind only between pipelines that both declare it; a mesh pipeline does not.
            self.topology_applied = false;
            self.push_dirty[bi] = true;
            self.desc_bound_for[bi] = None;
        }
        if built.uses_heap {
            let Some(heap) = self.view_heap else {
                self.drop_draw(DropKey::HeapUnset, side, "a shader reads the descriptor heap and none is set");
                return false;
            };
            if self.desc_bound_for[bi] != Some((built.layout.pipeline_layout, heap)) {
                if !self.bind_descriptors(&built, heap, side) {
                    return false;
                }
                self.desc_bound_for[bi] = Some((built.layout.pipeline_layout, heap));
            }
        }
        if graphics && !built.mesh && !self.topology_applied {
            let t = self.topology.unwrap_or(vk::PrimitiveTopology::TRIANGLE_LIST);
            // SAFETY: recording; the pipeline declares topology as dynamic state.
            unsafe { self.d().cmd_set_primitive_topology(self.cb, t) };
            self.topology_applied = true;
        }
        if graphics && built.vertex_input && !self.vb_applied {
            // The pipeline takes the binding strides as dynamic state: bind every set slot again with its stride.
            let mut k = 0;
            while k < 32 {
                if self.vb_mask >> k & 1 == 0 {
                    k += 1;
                    continue;
                }
                let start = k;
                while k < 32 && self.vb_mask >> k & 1 != 0 {
                    k += 1;
                }
                let bufs: Vec<vk::Buffer> = (start..k).map(|i| self.vb_views[i].0).collect();
                let offs: Vec<u64> = (start..k).map(|i| self.vb_views[i].1).collect();
                let strides: Vec<u64> = (start..k).map(|i| u64::from(self.vb_views[i].2)).collect();
                // SAFETY: recording; the buffers are the pool's live sparse mirror and the pipeline declares the strides as dynamic state.
                unsafe { self.d().cmd_bind_vertex_buffers2(self.cb, start as u32, &bufs, &offs, None, Some(&strides)) };
            }
            self.vb_applied = true;
        }
        if graphics && built.depth_bounds {
            // SAFETY: recording; the pipeline declares depth bounds as dynamic state.
            unsafe { self.d().cmd_set_depth_bounds(self.cb, self.depth_bounds.0, self.depth_bounds.1) };
        }
        if graphics && self.blend_default_pending {
            self.set_blend_factor(None);
        }
        if (self.push_dirty[bi] || !self.pushed_valid[bi]) && !self.push(&built, graphics) {
            return false;
        }
        if crate::drawlog::active() && crate::drawlog::has_room() {
            self.drawlog(&built, graphics);
        }
        true
    }

    /// One `tessera-draw:` line for the draw or dispatch about to be issued (`TESSERA_LIVE_DRAWLOG`, `drawlog.rs`): the targets
    /// with their formats, blend and write masks, the viewport, the vertex and index buffers with what the pool holds under them,
    /// the root tables and views. Descriptor results are added after synchronization for this submission.
    fn drawlog(&mut self, built: &Built, graphics: bool) {
        use std::fmt::Write as _;
        let world = self.env.world;
        let mut s = format!("tessera-draw: p{} {} pipe {:#x}", crate::drawlog::present(), if graphics { "draw" } else { "dispatch" }, self.pipeline.0);
        let def = self.env.pipelines.def(self.pipeline);
        if graphics {
            for (i, t) in self.rts.iter().enumerate() {
                let Some(t) = t else { continue };
                let (blend, mask) = def.as_ref().map_or((false, 0), |d| (d.state.blend[i].enable, d.state.blend[i].mask));
                let _ = write!(s, " | rt{i} #{:x} {} {}x{} flags {:#x} blend {} mask {:#x}", t.id.index(), crate::objects::format_label(t.format), t.img.width, t.img.height, t.img.flags, blend, mask);
            }
            if let Some(t) = &self.dsv {
                let _ = write!(s, " | dsv #{:x} {}", t.id.index(), crate::objects::format_label(t.format));
            }
            if let Some(v) = &self.title_viewport {
                let _ = write!(s, " | viewport {}x{}+{}+{}", v.width, v.height, v.x, v.y);
            }
            if let Some(r) = &self.title_scissor {
                let _ = write!(s, " | scissor {}x{}+{}+{}", r.extent.width, r.extent.height, r.offset.x, r.offset.y);
            }
            if let Some(d) = &def {
                let _ = write!(s, " | topology {} cull {} depth {}/{} input elements {}", d.state.topology_type, d.state.cull_mode, d.state.depth_enable, d.state.depth_write, d.state.input_elements.len());
            }
            let _ = write!(s, " | vertex input {}", built.vertex_input);
            if !built.input_report.is_empty() {
                let _ = write!(s, " | {}", built.input_report);
            }
            let _ = write!(s, " | ia {} -> vk topology {:?} ({:?}; rewrites {})", self.ia, self.topology.map(|t| t.as_raw()), crate::primitive::rewrite_of(self.ia), if crate::primitive::enabled() { "on" } else { "off" });
            for k in 0..32 {
                if self.vb_mask >> k & 1 != 0 {
                    let (a, n) = self.vb_addr[k];
                    let _ = write!(s, " | vb{k} {a:#x}+{n:#x} stride {} [{}]", self.vb_views[k].2, world.probe(a, u64::from(n)));
                }
            }
            let (a, n, f) = self.ib_addr;
            if a != 0 {
                let _ = write!(s, " | ib {a:#x}+{n:#x} fmt {f} [{}]", world.probe(a, u64::from(n)));
            }
        }
        let rs = if graphics { &self.gfx } else { &self.cmp };
        for (i, h) in rs.table.iter().enumerate() {
            if *h != 0 {
                let _ = write!(s, " | table{i} {h:#x}");
            }
        }
        let views: Vec<(usize, u64)> = rs.view.iter().copied().enumerate().filter(|(_, a)| *a != 0).collect();
        for (i, a) in views {
            let _ = write!(s, " | view{i} {a:#x} [{}]", world.probe(a, 4096));
        }
        if built.tables.heap_wide {
            s.push_str(" | heap-wide indexing (runtime slots unknown)");
        }
        let heap = self.view_heap;
        let span = heap.and_then(|h| self.env.objects.heaps.get(&h)).map_or((0, 0, 0), |d| {
            (d.start, d.start + u64::from(d.count) * u64::from(d.slot_bytes), d.slot_bytes)
        });
        let slots = built.tables.used.iter().filter(|&&(_, kind, _)| kind < 2).map(|&(table, kind, offset)| {
            let slot = rs.table.get(usize::from(table))
                .and_then(|&handle| table_word(handle, span, (0, 0, 0), built.layout.heap_count, 0).ok())
                .and_then(|word| (word / 32).checked_add(offset));
            (table, kind, offset, slot)
        }).collect();
        let targets = if graphics {
            self.rts.iter().flatten().filter(|t| t.mip == 0).map(|t| t.id).collect()
        } else {
            Vec::new()
        };
        // `TESSERA_LIVE_DRAWLOG_MATCH` keeps only draws whose line holds the text; a kept draw books its line against the cap.
        if !crate::drawlog::matches(&s) || !crate::drawlog::reserve() {
            return;
        }
        self.draw_log.push(crate::drawlog::Draw { text: s, heap, slots, targets });
    }

    /// Why a draw or dispatch is left out by a `TESSERA_SKIP_*` switch, if it is.
    fn skip_reason(&self, graphics: bool, mesh: bool) -> Option<&'static str> {
        let sw = switches();
        if !sw.any() {
            return None;
        }
        if !graphics {
            return sw.compute.then_some("debug skip (TESSERA_SKIP_COMPUTE / TESSERA_SKIP_PASS_KIND=compute)");
        }
        if sw.graphics || (mesh && sw.mesh) || (!mesh && sw.vertex) {
            return Some("debug skip (TESSERA_SKIP_PASS_KIND=graphics, mesh or vertex)");
        }
        let first = self.rts.iter().flatten().next().or(self.dsv.as_ref());
        if let Some(t) = first
            && sw.sizes.contains(&((t.img.width >> t.mip).max(1), (t.img.height >> t.mip).max(1)))
        {
            return Some("debug skip (TESSERA_SKIP_PASS_KIND=size:WxH)");
        }
        None
    }

    fn bind_descriptors(&mut self, built: &Built, heap: ObjectId, side: DropSide) -> bool {
        let Some(m) = self.env.mirror.get(heap) else {
            self.drop_draw(DropKey::DescNoHost, side, "the descriptor heap has no host buffer");
            return false;
        };
        // Every set bound at an offset must lie inside its buffer (the descriptor-buffer rule on
        // vkCmdSetDescriptorBufferOffsetsEXT, recalled, not read here): heap sets at 0, the system set at
        // `system_offset`, the sampler set at 0 of the sampler buffer.
        let heap_set_bytes = u64::from(built.layout.heap_count) * built.layout.stride;
        let (host_size, sampler_size) = (m.host.size, self.env.mirror.samplers.size);
        if heap_set_bytes > m.system_offset || m.system_offset + built.layout.system_bytes > host_size || built.layout.sampler_bytes > sampler_size {
            let why = format!(
                "descriptor buffers too small for the set layouts: heap set {heap_set_bytes} bytes, system set at {} + {}, host buffer {host_size}, sampler set {} in {sampler_size}",
                m.system_offset, built.layout.system_bytes, built.layout.sampler_bytes
            );
            self.drop_draw(DropKey::DescTooSmall, side, &why);
            return false;
        }
        let bindings = [
            vk::DescriptorBufferBindingInfoEXT::default().address(m.host.address).usage(vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT),
            vk::DescriptorBufferBindingInfoEXT::default().address(self.env.mirror.samplers.address).usage(vk::BufferUsageFlags::SAMPLER_DESCRIPTOR_BUFFER_EXT),
        ];
        let db = &self.env.dev.db;
        // SAFETY: recording; the buffers outlive the submission; the layout is the pipeline's.
        unsafe {
            db.cmd_bind_descriptor_buffers(self.cb, &bindings);
            for set in 0..Layout::SET_COUNT {
                if set == Layout::SET_IMMEDIATE_SAMPLERS {
                    db.cmd_bind_descriptor_buffer_embedded_samplers(self.cb, built.bind_point, built.layout.pipeline_layout, set);
                    continue;
                }
                let index = u32::from(set == Layout::SET_SAMPLER);
                let offset = if set == Layout::SET_SYSTEM { m.system_offset } else { 0 };
                db.cmd_set_descriptor_buffer_offsets(self.cb, built.bind_point, built.layout.pipeline_layout, set, &[index], &[offset]);
            }
        }
        true
    }

    /// Live preflight: a root view a shader reads must lie in the title range (else its device address is 0 or foreign).
    fn root_view_ok(&mut self, a: u64) -> bool {
        if self.env.live.is_none() || (a != 0 && self.env.world.space.contains(a, 1)) {
            return true;
        }
        self.stats.preflight_refused += 1;
        false
    }

    /// The device address of a root view's buffer, with the pages it spans queued for binding: the window of
    /// [`crate::rootwin`] (a root view carries no length), else one page.
    fn root_view_address(&mut self, a: u64, write: bool, kind: crate::rootwin::Kind) -> u64 {
        let world = self.env.world;
        if a == 0 || !world.space.contains(a, 1) {
            return 0;
        }
        let _site = crate::sites::enter(crate::rootwin::site(kind));
        let (start, len) = self.env.objects.buffer_containing(a).map_or((a, 65536), |(s, l)| (a, crate::rootwin::Caps::get().window(kind, (s + l - a).max(1))));
        if write && len <= (128 << 20) {
            let _ = world.materialize(start, len);
        }
        world.ensure_range(start, len);
        world.gpu_address(a)
    }

    /// Writes the push constant block. Returns false (and drops the call, with the reason) when a root
    /// table handle lies outside the bound heaps or past the host descriptor arrays.
    fn push(&mut self, built: &Built, graphics: bool) -> bool {
        let bi = usize::from(!graphics);
        let span_of = |h: Option<ObjectId>| {
            h.and_then(|h| self.env.objects.heaps.get(&h))
                .and_then(|d| {
                    let end = d.start.checked_add(u64::from(d.count) * u64::from(d.slot_bytes))?;
                    Some((d.start, end, d.slot_bytes))
                })
                .unwrap_or_default()
        };
        let view_span = span_of(self.view_heap);
        let sampler_span = span_of(self.sampler_heap);
        let heap_start = view_span.0;
        if built.tables.heap_wide
            && let Some(vh) = self.view_heap
        {
            self.reach.push((vh, 0, 0, true));
        }
        let mut bad: Option<(DropKey, String)> = None;
        let (consts, table, view) = {
            let rs: &RootState = if graphics { &self.gfx } else { &self.cmp };
            (rs.consts, rs.table, rs.view)
        };
        let mut w = [0u32; 64];
        for slot in 0..Layout::ROOT_VIEW_SLOTS as usize {
            if built.root_view_slots >> slot & 1 != 0 {
                let a = view[slot];
                if !self.root_view_ok(a) {
                    bad.get_or_insert_with(|| (DropKey::RootViewBad, format!("preflight: root view {slot} holds {a:#x}, outside the title range (a device address that would fault)")));
                }
                let kind = crate::rootwin::kind_of(slot as u32, built.root_kinds[0], built.root_kinds[1], built.root_kinds[2]);
                let g = self.root_view_address(a, true, kind);
                w[2 * slot] = g as u32;
                w[2 * slot + 1] = (g >> 32) as u32;
            }
        }
        let base0 = (Layout::PUSH_USER_DATA_BYTE_OFFSET / 4) as usize;
        // A compute shader owns both blocks (it has no pixel group): 48 words from word 0 of the area; graphics stages 24.
        let limit = if graphics { Layout::USER_DATA_WORDS } else { Layout::COMPUTE_USER_DATA_WORDS };
        for (g, base) in [(0usize, base0), (1, base0 + Layout::USER_DATA_WORDS as usize)] {
            for u in built.user_data(g) {
                if u.index >= limit {
                    // A word past the limit would land past the user data area or in the next group's words.
                    bad.get_or_insert_with(|| (DropKey::UserDataLimit, format!("user data word {} of group {g} lies past the {limit} words a {} shader may read", u.index, if graphics { "graphics" } else { "compute" })));
                    continue;
                }
                let (slot, dw) = (u.slot as usize, u.dword as usize);
                let v = match u.root {
                    RootType::Constants => consts.get(slot).and_then(|c| c.get(dw)).copied().unwrap_or(0),
                    RootType::Table => {
                        let h = table.get(slot).copied().unwrap_or(0);
                        match table_word(h, view_span, sampler_span, built.layout.heap_count, Layout::SAMPLER_DESCRIPTORS) {
                            Ok(w) => {
                                if h >= view_span.0
                                    && h < view_span.1
                                    && let Some(vh) = self.view_heap
                                {
                                    let ext = built.tables.extent.get(slot).copied().unwrap_or(0);
                                    self.reach.push((vh, w / 32, ext, false));
                                    // The slots the shader names itself (extent `u32::MAX` marks them for `submit.rs`).
                                    for &(s, _, off) in &built.tables.used {
                                        if usize::from(s) == slot {
                                            self.reach.push((vh, w / 32 + off, u32::MAX, false));
                                        }
                                    }
                                }
                                w
                            }
                            Err(why) => {
                                if bad.is_none() {
                                    bad = Some((DropKey::RootTableBad, format!("root table {slot} (user data word {}): {why}", u.index)));
                                }
                                0
                            }
                        }
                    }
                    RootType::Descriptor => {
                        let a = view.get(slot).copied().unwrap_or(0);
                        if !self.root_view_ok(a) {
                            bad.get_or_insert_with(|| (DropKey::RootViewBad, format!("preflight: root view {slot} holds {a:#x}, outside the title range (a device address that would fault)")));
                        }
                        let kind = crate::rootwin::kind_of(slot as u32, built.root_kinds[0], built.root_kinds[1], built.root_kinds[2]);
                        let g = self.root_view_address(a, true, kind);
                        if dw == 0 { g as u32 } else { (g >> 32) as u32 }
                    }
                    RootType::Other(code) => match code {
                        // The heap slot of the memory copies' null view: the slot after the title's last (`heap_count` is the
                        // title's largest heap plus one, `replay.rs`). Never written, so it reads as a null descriptor.
                        0x100 => built.layout.heap_count - 1,
                        // The title address of the view at dword `dw` of the table in root slot `slot`.
                        0x101 | 0x102 => {
                            let h = table.get(slot).copied().unwrap_or(0);
                            let a = if root_table_address_enabled() {
                                root_table_address(self.env.objects, view_span, h, u.dword, |at, len| {
                                    crate::sites::with(crate::sites::Site::DescHeap, || self.env.world.read(at, len))
                                })
                            } else {
                                match self.view_heap.and_then(|id| self.env.mirror.get(id)) {
                                    Some(m) if h >= view_span.0 && h < view_span.1 => m.system.view_address((h - view_span.0 + u64::from(u.dword) * 4) / 32),
                                    _ => 0,
                                }
                            };
                            if code == 0x101 { a as u32 } else { (a >> 32) as u32 }
                        }
                        // The bias of a raw view that begins before the title's address: root views here are exact device addresses.
                        0x103 => 0,
                        // The title address in root view `slot`.
                        0x104 | 0x105 => {
                            let a = view.get(slot).copied().unwrap_or(0);
                            if code == 0x104 { a as u32 } else { (a >> 32) as u32 }
                        }
                        0x106 => self.threads_x,
                        _ => 0,
                    },
                    _ => 0,
                };
                if let Some(x) = w.get_mut(base + u.index as usize) {
                    *x = v;
                }
            }
        }
        if addrs_log() {
            eprintln!("tessera: push (graphics {graphics}) heap_start {heap_start:#x} words {:x?}", &w[..]);
        }
        if let Some((key, why)) = bad {
            self.drop_draw(key, drop_side(graphics), &why);
            return false;
        }
        self.push_dirty[bi] = false;
        if self.pushed_valid[bi] && self.pushed[bi] == w {
            return true;
        }
        self.pushed[bi] = w;
        self.pushed_valid[bi] = true;
        let mut bytes = [0u8; 256];
        for (i, v) in w.iter().enumerate() {
            bytes[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
        }
        // SAFETY: recording; the range is the layout's push constant block.
        unsafe { self.d().cmd_push_constants(self.cb, built.layout.pipeline_layout, vk::ShaderStageFlags::ALL, 0, &bytes) };
        true
    }

    fn ensure_rendering(&mut self, built: &Built) -> bool {
        if self.rendering {
            return true;
        }
        if self.env.live.is_some() {
            // Live preflight (`dry::classify_finding`: "sample count differs" and "resource flags do not allow this use").
            let mut why = None;
            for (i, t) in self.rts.iter().enumerate() {
                if let Some(t) = t {
                    if t.img.samples != built.sample_count {
                        why = Some(format!("preflight: colour attachment {i} has {} samples and the pipeline {}", t.img.samples, built.sample_count));
                    } else if t.img.flags & 1 == 0 {
                        why = Some(format!("preflight: colour attachment {i} is a resource without the render target flag (flags {:#x})", t.img.flags));
                    }
                }
            }
            if let Some(t) = &self.dsv {
                if t.img.samples != built.sample_count {
                    why = Some(format!("preflight: depth attachment has {} samples and the pipeline {}", t.img.samples, built.sample_count));
                } else if t.img.flags & 2 == 0 {
                    why = Some(format!("preflight: depth attachment is a resource without the depth flag (flags {:#x})", t.img.flags));
                }
            }
            if let Some(w) = why {
                self.stats.preflight_refused += 1;
                self.drop_draw(DropKey::PreflightRefused, DropSide::Graphics, &w);
                return false;
            }
        }
        let mut colors: Vec<vk::RenderingAttachmentInfo> = Vec::new();
        let (mut w, mut h) = (u32::MAX, u32::MAX);
        let mut newly_drawn: Vec<(ObjectId, Rc<ImageObj>)> = Vec::new();
        // Always 8 attachments, as the pipelines declare 8 (`pipelines.rs`); slots beyond the bound ones are null.
        for i in 0..8usize {
            let att = match &self.rts[i] {
                Some(t) => {
                    w = w.min((t.img.width >> t.mip).max(1));
                    h = h.min((t.img.height >> t.mip).max(1));
                    if !t.img.drawn_to.replace(true) {
                        newly_drawn.push((t.id, t.img.clone()));
                    }
                    vk::RenderingAttachmentInfo::default().image_view(t.view).image_layout(vk::ImageLayout::GENERAL).load_op(vk::AttachmentLoadOp::LOAD).store_op(vk::AttachmentStoreOp::STORE)
                }
                None => vk::RenderingAttachmentInfo::default().image_layout(vk::ImageLayout::UNDEFINED).load_op(vk::AttachmentLoadOp::DONT_CARE).store_op(vk::AttachmentStoreOp::NONE),
            };
            colors.push(att);
        }
        let depth = self.dsv.as_ref().map(|t| {
            w = w.min((t.img.width >> t.mip).max(1));
            h = h.min((t.img.height >> t.mip).max(1));
            if !t.img.drawn_to.replace(true) {
                newly_drawn.push((t.id, t.img.clone()));
            }
            vk::RenderingAttachmentInfo::default().image_view(t.view).image_layout(vk::ImageLayout::GENERAL).load_op(vk::AttachmentLoadOp::LOAD).store_op(vk::AttachmentStoreOp::STORE)
        });
        if w == u32::MAX {
            self.drop_draw(DropKey::NoRenderTarget, DropSide::Graphics, "a draw with no render target bound");
            return false;
        }
        self.drawn.extend(newly_drawn);
        let area = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width: w, height: h } };
        // TESSERA_DEPTH_TWIN=1: what shaders wrote to the depth image's twin goes into the image before it is bound (`depth_twin.rs`).
        if let Some(t) = &self.dsv
            && crate::depth_twin::before_depth_use(self.env.dev, self.env.objects, self.cb, &t.img, self.stats.dispatches + self.stats.execute_indirect)
        {
            self.forget_bindings();
        }
        let mut info = vk::RenderingInfo::default().render_area(area).layer_count(1).color_attachments(&colors);
        let stencil_att;
        if let Some(dp) = depth.as_ref() {
            info = info.depth_attachment(dp);
            if self.dsv.as_ref().is_some_and(|t| has_stencil(t.img.format)) {
                stencil_att = *dp;
                info = info.stencil_attachment(&stencil_att);
            }
        }
        self.seg_open(SegKind::Graphics);
        // SAFETY: recording; the attachment views belong to live images in the general layout.
        unsafe { self.d().cmd_begin_rendering(self.cb, &info) };
        self.rendering = true;
        self.stats.render_passes += 1;
        if !self.viewport_set {
            match self.title_viewport {
                Some(v) => self.set_viewport(v),
                None => {
                    self.set_viewport(Viewport { x: 0.0, y: 0.0, width: w as f32, height: h as f32, min_depth: 0.0, max_depth: 1.0 });
                    self.title_viewport = None;
                }
            }
        }
        if !self.scissor_set {
            let rect = self.title_scissor.unwrap_or(area);
            // SAFETY: recording.
            unsafe { self.d().cmd_set_scissor(self.cb, 0, &[rect]) };
            self.scissor_set = true;
        }
        true
    }

    /// A dispatch whose counts are threads when the console's flag 0x20 is set (VIctory `draw.rs` `THREAD_DIMENSIONS`):
    /// whole groups of the shader's local size are issued and the shader is told the thread count along X
    /// (`Other(0x106)`). Without the flag the counts are groups.
    fn dispatch_x(&mut self, x: u32, y: u32, z: u32, flags: u32) {
        const THREAD_DIMENSIONS: u32 = 0x20;
        if flags & THREAD_DIMENSIONS == 0 {
            return self.dispatch(x, y, z);
        }
        let size = self.resolve_pipeline(self.pipeline).ok().and_then(|b| b.group0.as_ref().and_then(|c| local_size(&c.spirv.bytes())));
        let Some(size) = size else {
            self.drop_draw(DropKey::PipelineUnresolved, DropSide::Compute, "a dispatch counted in threads with a shader whose local size could not be read");
            return;
        };
        self.threads_x = x;
        self.push_dirty[1] = true;
        let groups = |t: u32, s: u32| t.div_ceil(s.max(1));
        self.dispatch(groups(x, size[0]), groups(y, size[1]), groups(z, size[2]));
        self.threads_x = 0;
        self.push_dirty[1] = true;
    }

    fn dispatch(&mut self, x: u32, y: u32, z: u32) {
        if self.prepare(false) {
            self.first_draw_mark();
            self.seg_open(SegKind::Compute);
            // SAFETY: recording, outside rendering, with a compute pipeline bound.
            unsafe { self.d().cmd_dispatch(self.cb, x, y, z) };
            self.seg_note(0, 0, 0, 1, u64::from(x) * u64::from(y) * u64::from(z));
            self.stats.issued += 1;
        }
    }

    fn dispatch_mesh(&mut self, x: u32, y: u32, z: u32) {
        if !self.prepare(true) {
            return;
        }
        // `prepare` already resolved the pipeline (an unresolved one drops there, as `pipeline_unready` or
        // `pipeline_failed`), so only a resolved pipeline built without a mesh stage can drop here.
        if !matches!(self.mesh_pipeline(), Ok(true)) {
            self.drop_draw(DropKey::NoMeshShader, DropSide::Graphics, "a mesh dispatch with a pipeline that has no mesh shader");
            return;
        }
        self.first_draw_mark();
        // SAFETY: recording, inside rendering with a mesh pipeline bound; the extension is enabled when a
        // mesh pipeline exists.
        unsafe { self.env.dev.mesh.cmd_draw_mesh_tasks(self.cb, x, y, z) };
        self.seg_note(0, 0, 1, 0, u64::from(x) * u64::from(y) * u64::from(z));
        self.stats.issued += 1;
    }

    /// The bound pipeline's resolve outcome for a mesh dispatch: `Ok` says whether it was built with a mesh stage,
    /// `Err` carries `resolve_pipeline`'s message (not built yet, failed or never created).
    fn mesh_pipeline(&mut self) -> Result<bool, String> {
        self.resolve_pipeline(self.pipeline).map(|b| b.mesh)
    }

    /// The formats of the views bound as render targets and depth.
    fn attach_key(&self) -> AttachKey {
        let mut colors = [vk::Format::UNDEFINED; 8];
        for (i, t) in self.rts.iter().enumerate() {
            if let Some(t) = t {
                colors[i] = t.format;
            }
        }
        AttachKey { colors, depth: self.dsv.as_ref().map_or(vk::Format::UNDEFINED, |t| t.img.format) }
    }

    /// A root unordered-access view names a buffer the GPU may write (the whole buffer resource, else one page).
    fn note_root_uav(&mut self, a: u64) {
        if a == 0 {
            return;
        }
        let (start, len) = self.env.objects.buffer_containing(a).unwrap_or((a, 65536));
        self.env.indirect.written.borrow_mut().add(start, len);
    }

    fn execute_indirect(&mut self, e: &tessera_proto::calls::ExecuteIndirect) {
        self.in_indirect = true;
        self.execute_indirect_inner(e);
        self.in_indirect = false;
    }

    fn execute_indirect_inner(&mut self, e: &tessera_proto::calls::ExecuteIndirect) {
        use crate::indirect::{CPU_MAX_RECORDS, Kind, Mode};
        self.stats.execute_indirect += 1;
        let seq = self.exec_seq;
        self.exec_seq += 1;
        let pre = self.planned.remove(&seq);
        let mode = Mode::get();
        if mode == Mode::Off {
            self.not_translated("indirect execution is off (TESSERA_INDIRECT=off or TESSERA_NO_INDIRECT)");
            return;
        }
        let Some(sig) = self.env.objects.signatures.get(&e.signature).cloned() else {
            self.not_translated("the command signature was never created");
            return;
        };
        if sig.args.len() != 1 {
            self.not_translated(&format!("command signature with {} arguments", sig.args.len()));
            return;
        }
        let Some(kind) = Kind::from_type(sig.args[0]) else {
            self.not_translated(&format!("command signature argument type {}", sig.args[0]));
            return;
        };
        let side = drop_side(kind.is_draw());
        let (Some(args), count) = (self.env.objects.resource(e.arguments), self.env.objects.resource(e.count)) else {
            self.not_translated("the argument buffer is not a resource of the trace");
            return;
        };
        if sig.stride < kind.min_stride() || sig.stride % 4 != 0 {
            self.drop_draw(DropKey::IndirectStride, side, "the indirect record stride is below the argument type's size or not a multiple of 4");
            return;
        }
        if matches!(kind, Kind::Draw | Kind::DrawIndexed)
            && crate::primitive::enabled()
            && crate::primitive::rewrite_of(self.ia) != crate::primitive::Rewrite::None
            && !self.env.pipelines.uses_rect_gs(self.ia)
        {
            // shortcut: the remaining rewrites need CPU expansion, so these indirect draws are dropped.
            // One key per rewriting topology, so the period line tells which (research/40 section 2).
            self.drop_draw(indirect_topology_key(self.ia), side, &format!("an indirect draw with console topology {} (quad list, line loop or rectangle list) is not rewritten", self.ia));
            return;
        }
        if matches!(kind, Kind::Draw | Kind::DrawIndexed) && self.env.pipelines.uses_rect_gs(self.ia) {
            match self.resolve_pipeline(self.pipeline) {
                Ok(b) if !b.mesh && b.bind_point == vk::PipelineBindPoint::GRAPHICS => {}
                Ok(_) => {
                    self.drop_draw(DropKey::PipelineKind, side, "an indirect rectangle draw needs a vertex pipeline");
                    return;
                }
                Err(m) => {
                    let unready = m == UNREADY;
                    self.stats.pipeline_unready += u64::from(unready);
                    self.drop_draw(if unready { DropKey::PipelineUnready } else { DropKey::PipelineFailed }, side, &format!("pipeline: {}", short(&m)));
                    return;
                }
            }
        }
        let args_addr = args.desc.address + e.arg_offset;
        let max = e.max_count.max(1);
        let span = u64::from(sig.stride) * u64::from(max);
        let count_addr = count.map(|c| c.desc.address + e.count_offset);
        // Before `prepare`, which would count an unresolved pipeline as `pipeline_unready` or `pipeline_failed`:
        // a pipeline that did not resolve — not built yet, failed or never created — is counted apart from one
        // resolved and built without a mesh stage (research/40 section 1).
        if kind == Kind::Mesh
            && let Some((key, why)) = mesh_drop(self.mesh_pipeline())
        {
            self.drop_draw(key, side, why);
            return;
        }
        // CPU path: nothing in the replay can write the range before this command, so the title's bytes are what the GPU would read.
        let writable = self.env.indirect.written.borrow().overlaps(args_addr, span) || self.env.objects.uav_buffers.overlaps(args_addr, span);
        if matches!(mode, Mode::Auto | Mode::Cpu) && count_addr.is_none() && max <= CPU_MAX_RECORDS && !writable {
            self.indirect_cpu(kind, args_addr, sig.stride, max);
        } else if mode == Mode::Cpu {
            self.drop_draw(DropKey::IndirectWritten, side, "an indirect command whose arguments the GPU may write (TESSERA_INDIRECT=cpu has no GPU clamp)");
        } else {
            self.indirect_gpu(kind, args_addr, sig.stride, max, count_addr, pre);
        }
    }

    /// Reads the records from title memory, bounds them and issues them as direct commands.
    fn indirect_cpu(&mut self, kind: crate::indirect::Kind, addr: u64, stride: u32, max: u32) {
        use crate::indirect::{Kind, Verdict, clamp};
        let span = u64::from(stride) * u64::from(max);
        let (bytes, present, _) = crate::sites::with(crate::sites::Site::Indirect, || self.env.world.read_lenient(addr, span as usize));
        if present == 0 {
            self.stats.reason(self.cur_op, "indirect arguments with no data in the trace read as zero (nothing drawn)");
            return;
        }
        let word = |r: usize, i: usize| u32::from_le_bytes(bytes[r * stride as usize + 4 * i..r * stride as usize + 4 * i + 4].try_into().unwrap_or([0; 4]));
        let mut live: Vec<(usize, [u32; 3])> = Vec::new();
        for r in 0..max as usize {
            let w = [word(r, 0), word(r, 1), if kind == Kind::DrawIndexed { 0 } else { word(r, 2) }];
            let b = clamp(kind, w);
            match b.verdict {
                Verdict::Emptied => {
                    self.stats.reason(self.cur_op, "indirect record out of range: emptied by the clamp");
                    continue;
                }
                Verdict::Shortened => self.stats.reason(self.cur_op, "indirect record: instance count shortened by the clamp"),
                Verdict::Kept => {}
            }
            if !self.env.indirect.charge(b.cost) {
                self.stats.reason(self.cur_op, "indirect record emptied: the submission's work budget is spent");
                continue;
            }
            if b.words[0] == 0 || (kind != Kind::Dispatch && kind != Kind::Mesh && b.words[1] == 0) || (matches!(kind, Kind::Dispatch | Kind::Mesh) && (b.words[1] == 0 || b.words[2] == 0)) {
                continue;
            }
            live.push((r, if matches!(kind, Kind::Draw | Kind::DrawIndexed) { [b.words[0], b.words[1], 0] } else { b.words }));
        }
        if live.is_empty() || !self.prepare(kind.is_draw() && kind != Kind::Dispatch) {
            return;
        }
        self.first_draw_mark();
        if kind == Kind::Dispatch {
            self.seg_open(SegKind::Compute);
        }
        let d = self.env.dev.dev();
        for (r, w) in &live {
            // SAFETY: recording; `prepare` bound the pipeline of the right kind and began rendering for the draw kinds.
            unsafe {
                match kind {
                    Kind::Draw => d.cmd_draw(self.cb, w[0], w[1], word(*r, 2), word(*r, 3)),
                    Kind::DrawIndexed => d.cmd_draw_indexed(self.cb, w[0], w[1], word(*r, 2), word(*r, 3) as i32, word(*r, 4)),
                    Kind::Dispatch => d.cmd_dispatch(self.cb, w[0], w[1], w[2]),
                    Kind::Mesh => self.env.dev.mesh.cmd_draw_mesh_tasks(self.cb, w[0], w[1], w[2]),
                }
            }
        }
        let groups: u64 = if matches!(kind, Kind::Dispatch | Kind::Mesh) { live.iter().map(|(_, w)| u64::from(w[0]) * u64::from(w[1]) * u64::from(w[2])).sum() } else { 0 };
        match kind {
            Kind::Dispatch => self.seg_note(0, 0, 0, live.len() as u64, groups),
            Kind::Mesh => self.seg_note(0, 0, live.len() as u64, 0, groups),
            _ => self.seg_note(0, live.len() as u64, 0, 0, 0),
        }
        self.stats.indirect_commands += live.len() as u64;
        self.stats.issued += 1;
        self.stats.reason(self.cur_op, "indirect: bounded on the CPU and issued as direct commands");
    }

    /// The kind of an `ExecuteIndirect`'s only argument, when the signature is known and has one argument.
    fn sig_kind(&self, e: &tessera_proto::calls::ExecuteIndirect) -> Option<crate::indirect::Kind> {
        let sig = self.env.objects.signatures.get(&e.signature)?;
        if sig.args.len() != 1 {
            return None;
        }
        crate::indirect::Kind::from_type(sig.args[0])
    }

    /// True for a call that can change memory an indirect argument buffer may live in (a dispatch, a copy, a memory write, an
    /// indirect dispatch). Draws are not counted: a shortcut, see [`Translator::hoist`].
    fn writes_memory(&self, c: &AnyCall<'_>) -> bool {
        use crate::indirect::Kind;
        match c {
            AnyCall::Dispatch(_)
            | AnyCall::DispatchX(_)
            | AnyCall::CopyBufferRegion(_)
            | AnyCall::CopyResource(_)
            | AnyCall::CopyResourceX(_)
            | AnyCall::CopyTextureRegion(_)
            | AnyCall::CopyTextureRegionX(_)
            | AnyCall::CopyMemoryToMemoryX(_)
            | AnyCall::Write32BitValueBottomOfPipeX(_)
            | AnyCall::Write64BitValueBottomOfPipeX(_) => true,
            AnyCall::ExecuteIndirect(e) => self.sig_kind(e).is_none_or(|k| k == Kind::Dispatch),
            _ => false,
        }
    }

    /// What `execute_indirect` would hand to `indirect_gpu` for this record, decided without side effects; `None` when the record
    /// takes another path or is dropped (that path reports it when it runs).
    fn gpu_args(&self, e: &tessera_proto::calls::ExecuteIndirect) -> Option<(crate::indirect::Kind, u64, u32, u32, Option<u64>)> {
        use crate::indirect::{CPU_MAX_RECORDS, Mode};
        let mode = Mode::get();
        if matches!(mode, Mode::Off | Mode::Cpu | Mode::Raw) {
            return None;
        }
        let sig = self.env.objects.signatures.get(&e.signature)?;
        if sig.args.len() != 1 {
            return None;
        }
        let kind = crate::indirect::Kind::from_type(sig.args[0])?;
        let args = self.env.objects.resource(e.arguments)?;
        let count = self.env.objects.resource(e.count);
        if sig.stride < kind.min_stride() || sig.stride % 4 != 0 {
            return None;
        }
        let args_addr = args.desc.address + e.arg_offset;
        let max = e.max_count.max(1);
        let span = u64::from(sig.stride) * u64::from(max);
        let count_addr = count.map(|c| c.desc.address + e.count_offset);
        let writable = self.env.indirect.written.borrow().overlaps(args_addr, span) || self.env.objects.uav_buffers.overlaps(args_addr, span);
        if mode == Mode::Auto && count_addr.is_none() && max <= CPU_MAX_RECORDS && !writable {
            return None;
        }
        Some((kind, args_addr, sig.stride, max, count_addr))
    }

    /// Bounds, in one barrier pair and a few dispatches, the argument records of every `ExecuteIndirect` from `batch[start]` up to
    /// and including the first writer (a dispatch, a copy, a memory write, an indirect dispatch), and keeps the bounded copies for
    /// the commands to use. Called at the start of a list and after every writer, where the arguments are final.
    ///
    /// // shortcut: a draw or mesh dispatch that writes through an unordered view into the argument buffer of a later indirect
    /// command in the same stretch is not seen (the old per-command clamp waited for every earlier draw). `TESSERA_CLAMP_BATCH=0`
    /// restores the per-command clamp. What breaks: such a command would read the title's bytes from before that draw.
    fn hoist(&mut self, batch: &[(Opcode, u64, AnyCall<'_>)], start: usize) {
        use crate::indirect::{ClampKit, ENTRY_BYTES, Kind};
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("TESSERA_CLAMP_BATCH").map_or(true, |v| v != "0")) {
            return;
        }
        let Some(kit) = self.env.clamp else { return };
        let mut seq = self.exec_seq;
        let mut found: Vec<(u32, Kind, u64, u32, u32, Option<u64>)> = Vec::new();
        for (_, _, c) in &batch[start..] {
            if let AnyCall::ExecuteIndirect(e) = c {
                if !self.planned.contains_key(&seq)
                    && let Some((kind, addr, stride, max, count)) = self.gpu_args(e)
                {
                    found.push((seq, kind, addr, stride, max, count));
                }
                seq += 1;
            }
            if self.writes_memory(c) {
                break;
            }
        }
        if found.is_empty() {
            return;
        }
        let world = self.env.world;
        let _site = crate::sites::enter(crate::sites::Site::Indirect);
        // Scratch space and entries. Nothing is emitted unless at least one command fits.
        let mut small: Vec<[u8; ENTRY_BYTES]> = Vec::new();
        let mut large: Vec<([u8; ENTRY_BYTES], u32)> = Vec::new();
        let mut done: Vec<(u32, vk::Buffer, u64)> = Vec::new();
        // Counting only (research/43, option (b)): the classes of this batch's commands, noted when the batch is
        // emitted; a full entry table abandons the batch, and those commands are then not batched.
        let mut classes = crate::clampstat::Batch::default();
        for (seq, kind, addr, stride, max, count) in found {
            let span = u64::from(stride) * u64::from(max);
            if world.gpu_view(addr, span.max(1)).is_err() || count.is_some_and(|c| world.gpu_view(c, 4).is_err()) {
                continue;
            }
            // A wrap is safe only when no bounded copy waits to be read; the barrier below precedes the dispatches.
            let got = kit.take_nowrap(span).or_else(|| {
                if self.planned.is_empty() && done.is_empty() {
                    kit.wrap();
                    kit.take_nowrap(span)
                } else {
                    None
                }
            });
            let Some((dst, buf, off)) = got else { break };
            let _ = world.materialize(addr, span);
            let entry = ClampKit::entry(world.gpu_address(addr), dst, count.map_or(0, |c| world.gpu_address(c)), kind, stride, max, count.is_some());
            if max <= 64 {
                small.push(entry);
            } else {
                large.push((entry, max));
            }
            // Counting only (research/43, option (b)): classify against the written sets as they stand at the
            // clamp. The batch runs right after the last writer ahead of the stretch, so the sets hold every
            // write that can precede these commands' reads.
            classes.add(crate::clampstat::classify(
                (addr, span),
                count,
                &self.env.indirect.written.borrow(),
                &self.env.objects.uav_buffers,
            ));
            done.push((seq, buf, off));
        }
        if done.is_empty() {
            return;
        }
        let small_at = if small.is_empty() { Some(0) } else { kit.put_entries(&small) };
        let large_at: Option<Vec<u64>> = large.iter().map(|(e, _)| kit.put_entries(std::slice::from_ref(e))).collect();
        let (Some(small_at), Some(large_at)) = (small_at, large_at) else {
            // The entry table is full: these commands take the per-command path.
            return;
        };
        self.xfer_begin(SegKind::Clamp);
        let d = self.env.dev.dev();
        let mut dispatches = 0;
        // SAFETY: recording, outside rendering; the pipeline and layout are the kit's; each push block is the 16 bytes its range holds;
        // the entries lie in the kit's table, the outputs in its ring, the title's arguments in the sparse mirror.
        unsafe {
            d.cmd_bind_pipeline(self.cb, vk::PipelineBindPoint::COMPUTE, kit.pipeline);
            if !small.is_empty() {
                d.cmd_push_constants(self.cb, kit.layout, vk::ShaderStageFlags::COMPUTE, 0, &ClampKit::push_block(small_at, kit.budget_address()));
                d.cmd_dispatch(self.cb, small.len() as u32, 1, 1);
                dispatches += 1;
            }
            for ((_, max), at) in large.iter().zip(&large_at) {
                d.cmd_push_constants(self.cb, kit.layout, vk::ShaderStageFlags::COMPUTE, 0, &ClampKit::push_block(*at, kit.budget_address()));
                d.cmd_dispatch(self.cb, 1, max.div_ceil(64), 1);
                dispatches += 1;
            }
        }
        self.barrier_all();
        self.forget_bindings();
        self.stats.clamp_batches += 1;
        self.stats.clamp_batched_cmds += done.len() as u64;
        self.stats.clamp_dispatches += dispatches;
        crate::clampstat::note_batch(&classes);
        for (seq, buf, off) in done {
            self.planned.insert(seq, (buf, off));
        }
    }

    /// The clamp replaced the compute pipeline and the push constants of its own layout.
    fn forget_bindings(&mut self) {
        self.bound = [vk::Pipeline::null(); 2];
        self.push_dirty = [true; 2];
        self.pushed_valid = [false; 2];
        self.desc_bound_for = [None; 2];
    }

    /// Runs the indirect command on bounded records: the copy a batched clamp made ahead (`pre`), or one made now by a clamp of
    /// its own (a barrier pair and a split of the render pass).
    fn indirect_gpu(&mut self, kind: crate::indirect::Kind, addr: u64, stride: u32, max: u32, count_addr: Option<u64>, pre: Option<(vk::Buffer, u64)>) {
        use crate::indirect::{ClampKit, Kind, Mode};
        let world = self.env.world;
        let side = drop_side(kind.is_draw());
        let _site = crate::sites::enter(crate::sites::Site::Indirect);
        let span = u64::from(stride) * u64::from(max);
        let Ok((abuf, aoff)) = world.gpu_view(addr, span.max(1)) else {
            self.drop_draw(DropKey::IndirectOutsideMirror, side, "the indirect argument buffer is outside the mirror");
            return;
        };
        let count_view = match count_addr.map(|c| world.gpu_view(c, 4)) {
            Some(Ok(v)) => Some(v),
            Some(Err(_)) => {
                self.drop_draw(DropKey::IndirectOutsideMirror, side, "the indirect count buffer is outside the mirror");
                return;
            }
            None => None,
        };
        let raw = Mode::get() == Mode::Raw;
        let (dbuf, doff) = if raw {
            // Measuring only (TESSERA_INDIRECT=raw, TESSERA_FORCE=1): the title's bytes, no clamp.
            let _ = world.materialize(addr, span);
            (abuf, aoff)
        } else if let Some(p) = pre {
            p
        } else {
            let Some(kit) = self.env.clamp else {
                self.drop_draw(DropKey::NoGpuClamp, side, "the GPU argument clamp is not available");
                return;
            };
            let got = kit.take_nowrap(span).or_else(|| {
                if self.planned.is_empty() {
                    kit.wrap();
                    kit.take_nowrap(span)
                } else {
                    None
                }
            });
            let Some((dst_addr, dbuf, doff)) = got else {
                self.drop_draw(DropKey::ClampScratchFull, side, "the indirect records do not fit the clamp's scratch buffer");
                return;
            };
            let _ = world.materialize(addr, span);
            let Some(at) = kit.put_entries(&[ClampKit::entry(world.gpu_address(addr), dst_addr, count_addr.map_or(0, |c| world.gpu_address(c)), kind, stride, max, count_addr.is_some())]) else {
                self.drop_draw(DropKey::ClampTableFull, side, "the clamp's entry table is full");
                return;
            };
            // The title's passes that wrote the records are in this command buffer: wait for them, run the clamp, and make its
            // output visible to the indirect read.
            self.xfer_begin(SegKind::Clamp);
            let d = self.env.dev.dev();
            // SAFETY: recording, outside rendering; the pipeline and layout are the kit's; the block is the 16 bytes its push range holds.
            unsafe {
                d.cmd_bind_pipeline(self.cb, vk::PipelineBindPoint::COMPUTE, kit.pipeline);
                d.cmd_push_constants(self.cb, kit.layout, vk::ShaderStageFlags::COMPUTE, 0, &ClampKit::push_block(at, kit.budget_address()));
                d.cmd_dispatch(self.cb, 1, max.div_ceil(64), 1);
            }
            self.barrier_all();
            self.forget_bindings();
            self.stats.clamp_single += 1;
            self.stats.clamp_dispatches += 1;
            (dbuf, doff)
        };
        if !self.prepare(kind != Kind::Dispatch) {
            return;
        }
        self.first_draw_mark();
        if kind == Kind::Dispatch {
            self.seg_open(SegKind::Compute);
        }
        let d = self.env.dev.dev();
        // SAFETY: recording; `prepare` bound a pipeline of the right kind; the buffer holds `max` records (the clamp's scratch copy,
        // or in raw mode the title's own).
        unsafe {
            match (kind, count_view.filter(|_| raw)) {
                (Kind::Draw, None) => d.cmd_draw_indirect(self.cb, dbuf, doff, max, stride),
                (Kind::Draw, Some((cb, co))) => d.cmd_draw_indirect_count(self.cb, dbuf, doff, cb, co, max, stride),
                (Kind::DrawIndexed, None) => d.cmd_draw_indexed_indirect(self.cb, dbuf, doff, max, stride),
                (Kind::DrawIndexed, Some((cb, co))) => d.cmd_draw_indexed_indirect_count(self.cb, dbuf, doff, cb, co, max, stride),
                (Kind::Mesh, None) => self.env.dev.mesh.cmd_draw_mesh_tasks_indirect(self.cb, dbuf, doff, max, stride),
                (Kind::Mesh, Some((cb, co))) => self.env.dev.mesh.cmd_draw_mesh_tasks_indirect_count(self.cb, dbuf, doff, cb, co, max, stride),
                (Kind::Dispatch, _) => {
                    if raw && count_addr.is_some() {
                        // shortcut: raw mode cannot count dispatches; a counted indirect dispatch is not issued.
                        self.stats.reason(self.cur_op, "raw indirect: a counted indirect dispatch is not issued");
                        return;
                    }
                    for k in 0..max {
                        d.cmd_dispatch_indirect(self.cb, dbuf, doff + u64::from(k) * u64::from(stride));
                    }
                }
            }
        }
        match kind {
            Kind::Dispatch => self.seg_note(0, 0, 0, u64::from(max), 0),
            Kind::Mesh => self.seg_note(0, 0, u64::from(max), 0, 0),
            _ => self.seg_note(0, u64::from(max), 0, 0, 0),
        }
        self.stats.indirect_commands += u64::from(max);
        self.stats.issued += 1;
        self.stats.reason(self.cur_op, if raw { "indirect: the title's own argument bytes, no clamp (raw)" } else { "indirect: bounded on the GPU, run from the scratch buffer" });
    }

    fn clear_color(&mut self, color: [f32; 4], view: &RtvView, rects: Items<'_, Rect>) {
        let Some(img) = self.image(view.resource) else {
            self.drop_call("a clear of a resource that is not an image");
            return;
        };
        if img.is_depth {
            self.not_translated("a colour clear of a depth image");
            return;
        }
        if switches().clear {
            self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=clear)");
            return;
        }
        if self.clear_2d_enabled(view.resource) {
            self.clear_2d(view, img, vk::ImageAspectFlags::COLOR, rects, |format| {
                vk::ClearValue { color: attachment_clear_color(format, color) }
            });
            return;
        }
        if !rects.is_empty() {
            self.stats.reason(self.cur_op, "clear rectangles are read as the whole subresource");
        }
        self.xfer_begin(SegKind::Clear);
        if !img.drawn_to.replace(true) {
            self.drawn.push((view.resource, img.clone()));
        }
        let range = vk::ImageSubresourceRange::default().aspect_mask(img.aspect).level_count(img.mips).layer_count(img.layers);
        let value = if matches!(img.format, vk::Format::R32_UINT | vk::Format::R32G32_UINT | vk::Format::R32G32B32A32_UINT | vk::Format::R8G8B8A8_UINT | vk::Format::R16G16B16A16_UINT | vk::Format::R8_UINT | vk::Format::R16_UINT) {
            vk::ClearColorValue { uint32: [color[0] as u32, color[1] as u32, color[2] as u32, color[3] as u32] }
        } else {
            vk::ClearColorValue { float32: color }
        };
        // SAFETY: recording, outside rendering; the image is in the general layout.
        unsafe { self.d().cmd_clear_color_image(self.cb, img.image, vk::ImageLayout::GENERAL, &value, &[range]) };
        self.barrier_all();
    }

    fn clear_depth(&mut self, flags: u32, depth: f32, stencil: u32, view: &RtvView, rects: Items<'_, Rect>) {
        let Some(img) = self.image(view.resource) else {
            self.drop_call("a clear of a resource that is not an image");
            return;
        };
        if !img.is_depth {
            self.not_translated("a depth clear of a colour image");
            return;
        }
        let mut aspect = vk::ImageAspectFlags::empty();
        if flags & 1 != 0 {
            aspect |= vk::ImageAspectFlags::DEPTH;
        }
        if flags & 2 != 0 && has_stencil(img.format) {
            aspect |= vk::ImageAspectFlags::STENCIL;
        }
        if aspect.is_empty() {
            self.ignored("a clear with no depth or stencil bit that applies");
            return;
        }
        if switches().clear {
            self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=clear)");
            return;
        }
        if self.clear_2d_enabled(view.resource) {
            if depth.is_nan() && aspect.contains(vk::ImageAspectFlags::DEPTH) {
                self.drop_call("a depth clear with a NaN value");
                return;
            }
            let depth = if aspect.contains(vk::ImageAspectFlags::DEPTH) { depth.clamp(0.0, 1.0) } else { 0.0 };
            let clear = vk::ClearDepthStencilValue { depth, stencil };
            self.clear_2d(view, img, aspect, rects, |_| vk::ClearValue { depth_stencil: clear });
            return;
        }
        self.xfer_begin(SegKind::Clear);
        let range = vk::ImageSubresourceRange::default().aspect_mask(aspect).level_count(img.mips).layer_count(img.layers);
        // SAFETY: recording, outside rendering; the image is in the general layout.
        unsafe { self.d().cmd_clear_depth_stencil_image(self.cb, img.image, vk::ImageLayout::GENERAL, &vk::ClearDepthStencilValue { depth, stencil }, &[range]) };
        if !img.drawn_to.replace(true) {
            self.drawn.push((view.resource, img));
        }
        self.barrier_all();
    }

    fn clear_2d_enabled(&self, resource: ObjectId) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("TESSERA_CLEAR_TARGET_VIEWS").is_none_or(|value| value != "0"))
            && self.env.objects.resource(resource).is_some_and(|r| r.desc.dimension == 3)
    }

    fn clear_2d(&mut self, view: &RtvView, img: Rc<ImageObj>, aspect: vk::ImageAspectFlags, rects: Items<'_, Rect>, value: impl FnOnce(vk::Format) -> vk::ClearValue) {
        let Some(range) = attachment_clear_range(view, &img, aspect) else {
            self.drop_call("an attachment clear with an invalid 2D view range");
            return;
        };
        let color = aspect.contains(vk::ImageAspectFlags::COLOR);
        let format = if view.described == 0 || view.desc[0] == 0 {
            img.format
        } else {
            let layout = victory_formats::texture::format;
            let same_texel = self.env.objects.resource(view.resource)
                .and_then(|r| layout(r.desc.format))
                .is_some_and(|f| layout(view.desc[0]) == Some(f) && f.block == 1);
            let Some(format) = vk_format_for(view.desc[0], !color).filter(|f| {
                *f == img.format || (color && same_texel && !crate::objects::is_depth_format(*f))
            }) else {
                self.drop_call("an attachment clear with an unsupported view format");
                return;
            };
            format
        };
        let value = value(format);
        if rects.is_empty() && format == img.format {
            self.xfer_begin(SegKind::Clear);
            // SAFETY: recording outside rendering. The range is in the live image and the union member matches its aspect.
            unsafe {
                if color {
                    self.d().cmd_clear_color_image(self.cb, img.image, vk::ImageLayout::GENERAL, &value.color, &[range]);
                } else {
                    self.d().cmd_clear_depth_stencil_image(self.cb, img.image, vk::ImageLayout::GENERAL, &value.depth_stencil, &[range]);
                }
            }
        } else {
            if color && img.flags & 1 == 0 {
                self.drop_call("a regional or reinterpreted colour clear without render-target usage");
                return;
            }
            let extent = vk::Extent2D {
                width: (img.width >> range.base_mip_level).max(1),
                height: (img.height >> range.base_mip_level).max(1),
            };
            let clear_rects = attachment_clear_rects(rects, extent, range.layer_count);
            if clear_rects.is_empty() {
                self.ignored("an attachment clear with no pixels inside the view");
                return;
            }
            let gpu = &self.env.dev.gpu;
            // SAFETY: the instance and the physical device are live.
            let limits = unsafe { gpu.instance.get_physical_device_properties(gpu.physical) }.limits;
            if range.layer_count > limits.max_framebuffer_layers
                || extent.width > limits.max_framebuffer_width
                || extent.height > limits.max_framebuffer_height
            {
                self.drop_call("an attachment clear outside the framebuffer limits");
                return;
            }
            if format != img.format {
                let mut needed = vk::FormatFeatureFlags::COLOR_ATTACHMENT
                    | vk::FormatFeatureFlags::SAMPLED_IMAGE
                    | vk::FormatFeatureFlags::TRANSFER_SRC
                    | vk::FormatFeatureFlags::TRANSFER_DST;
                if img.flags & 4 != 0 {
                    needed |= vk::FormatFeatureFlags::STORAGE_IMAGE;
                }
                // SAFETY: the instance and the physical device are live.
                let features = unsafe { gpu.instance.get_physical_device_format_properties(gpu.physical, format) };
                if !features.optimal_tiling_features.contains(needed) {
                    self.drop_call("an attachment clear with an incompatible view format");
                    return;
                }
            }
            let key = ViewKey {
                format,
                ty: if range.layer_count > 1 { vk::ImageViewType::TYPE_2D_ARRAY } else { vk::ImageViewType::TYPE_2D },
                base_mip: range.base_mip_level,
                mips: 1,
                base_layer: range.base_array_layer,
                layers: range.layer_count,
                aspect: aspect.as_raw(),
                components: Default::default(),
            };
            let attachment_view = match img.view(self.env.dev, key) {
                Ok(handle) => handle,
                Err(reason) => {
                    self.drop_call(&reason);
                    return;
                }
            };
            let attachment = [vk::RenderingAttachmentInfo::default()
                .image_view(attachment_view)
                .image_layout(vk::ImageLayout::GENERAL)
                .load_op(vk::AttachmentLoadOp::LOAD)
                .store_op(vk::AttachmentStoreOp::STORE)];
            let area = vk::Rect2D { offset: vk::Offset2D::default(), extent };
            let mut render = vk::RenderingInfo::default().render_area(area).layer_count(range.layer_count);
            if color {
                render = render.color_attachments(&attachment);
            }
            if aspect.contains(vk::ImageAspectFlags::DEPTH) {
                render = render.depth_attachment(&attachment[0]);
            }
            if aspect.contains(vk::ImageAspectFlags::STENCIL) {
                render = render.stencil_attachment(&attachment[0]);
            }
            let clear = [vk::ClearAttachment::default().aspect_mask(aspect).color_attachment(0).clear_value(value)];
            self.xfer_begin(SegKind::Clear);
            // SAFETY: the clear scope owns the attachment view for one mip. The rectangles are clipped to its render area.
            unsafe {
                self.d().cmd_begin_rendering(self.cb, &render);
                self.d().cmd_clear_attachments(self.cb, &clear, &clear_rects);
                self.d().cmd_end_rendering(self.cb);
            }
        }
        if !img.drawn_to.replace(true) {
            self.drawn.push((view.resource, img));
        }
        self.barrier_all();
    }

    fn write_value(&mut self, address: u64, bytes: &[u8]) {
        let world = self.env.world;
        let _site = crate::sites::enter(crate::sites::Site::CopyWrite);
        let len = bytes.len() as u64;
        if !world.fully_shown(address, len) {
            // research/13 section 3: the 88 writes per frame go to sync counters in memory the recorder never followed.
            self.stats.reason(self.cur_op, "a write to an unmapped page was skipped");
            return;
        }
        self.env.indirect.written.borrow_mut().add(address, len);
        world.note_renderer_write(address, len);
        let _ = world.materialize(address, len);
        let Ok((buf, off)) = world.gpu_view(address, len) else {
            self.drop_call("a memory write outside the mirror");
            return;
        };
        if switches().write {
            self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=write)");
            return;
        }
        self.xfer_begin(SegKind::Write);
        let d = self.env.dev.dev();
        for (i, c) in bytes.chunks(4).enumerate() {
            let v = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            // SAFETY: recording, outside rendering; the buffer is the pool's live mirror and the range is 4-aligned.
            unsafe { d.cmd_fill_buffer(self.cb, buf, off + 4 * i as u64, 4, v) };
        }
        self.barrier_all();
    }

    fn copy_buffer(&mut self, dst: ObjectId, src: ObjectId, dst_off: u64, src_off: u64, len: u64) {
        let (Some(d), Some(s)) = (self.env.objects.resource(dst), self.env.objects.resource(src)) else {
            self.not_translated("a buffer copy names a resource the trace never created");
            return;
        };
        if d.desc.dimension != 1 || s.desc.dimension != 1 {
            self.not_translated("CopyBufferRegion between textures");
            return;
        }
        let (da, sa) = (d.desc.address + dst_off, s.desc.address + src_off);
        self.copy_memory(da, sa, len);
    }

    fn copy_memory(&mut self, dst: u64, src: u64, len: u64) {
        if len == 0 {
            return;
        }
        self.env.indirect.written.borrow_mut().add(dst, len);
        self.env.world.note_renderer_write(dst, len);
        let _site = crate::sites::enter(crate::sites::Site::CopyWrite);
        let _ = self.env.world.materialize(dst, len);
        let (Ok((db, doff)), Ok((sb, soff))) = (self.env.world.gpu_view(dst, len), self.env.world.gpu_view(src, len)) else {
            self.drop_call("a buffer copy names memory outside the mirror");
            return;
        };
        if switches().copy {
            self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=copy)");
            return;
        }
        self.env.readback.note(dst, len);
        self.xfer_begin(SegKind::Copy);
        let region = [vk::BufferCopy::default().src_offset(soff).dst_offset(doff).size(len)];
        // SAFETY: recording, outside rendering; both buffers are the pool's live mirror.
        unsafe { self.d().cmd_copy_buffer(self.cb, sb, db, &region) };
        self.barrier_all();
    }

    fn copy_resource(&mut self, dst: ObjectId, src: ObjectId) {
        let (Some(d), Some(s)) = (self.env.objects.resource(dst), self.env.objects.resource(src)) else {
            self.not_translated("a resource copy names a resource the trace never created");
            return;
        };
        if d.desc.dimension == 1 && s.desc.dimension == 1 {
            let len = d.desc.width.min(s.desc.width);
            let (da, sa) = (d.desc.address, s.desc.address);
            self.copy_memory(da, sa, len);
            return;
        }
        let (Some(di), Some(si)) = (self.image(dst), self.image(src)) else {
            self.not_translated("a resource copy between a buffer and a texture, or of an image this build cannot make");
            return;
        };
        if di.format != si.format || (di.width, di.height, di.depth) != (si.width, si.height, si.depth) || di.mips != si.mips {
            self.not_translated("a resource copy between images of different shape");
            return;
        }
        let regions: Vec<vk::ImageCopy> = (0..di.mips)
            .map(|m| {
                let layers = vk::ImageSubresourceLayers::default().aspect_mask(di.aspect).mip_level(m).layer_count(di.layers.min(si.layers));
                vk::ImageCopy::default().src_subresource(layers).dst_subresource(layers).extent(vk::Extent3D { width: (di.width >> m).max(1), height: (di.height >> m).max(1), depth: (di.depth >> m).max(1) })
            })
            .collect();
        if switches().copy {
            self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=copy)");
            return;
        }
        self.xfer_begin(SegKind::Copy);
        // SAFETY: recording, outside rendering; both images are in the general layout.
        unsafe { self.d().cmd_copy_image(self.cb, si.image, vk::ImageLayout::GENERAL, di.image, vk::ImageLayout::GENERAL, &regions) };
        self.barrier_all();
    }

    fn copy_texture(&mut self, x: u32, y: u32, z: u32, dst: &CopyLocation, src: &CopyLocation, bx: Option<CopyBox>) {
        let objects = self.env.objects;
        let (Some(dres), Some(sres)) = (objects.resource(dst.resource), objects.resource(src.resource)) else {
            self.not_translated("a texture copy names a resource the trace never created");
            return;
        };
        let (dbuf, sbuf) = (dres.desc.dimension == 1, sres.desc.dimension == 1);
        if dbuf {
            self.env.indirect.written.borrow_mut().add(dres.desc.address, dres.desc.width);
        }
        let sub = |img: &ImageObj, i: u64| -> (u32, u32) { ((i as u32) % img.mips, (i as u32) / img.mips) };
        let copy_extent = |loc: &CopyLocation, bx: Option<CopyBox>| match bx {
            Some(b) => (b.right.saturating_sub(b.left), b.bottom.saturating_sub(b.top), b.back.saturating_sub(b.front)),
            None => (loc.width, loc.height, loc.depth.max(1)),
        };
        match (dbuf, sbuf) {
            (false, true) if src.kind == 1 => {
                let Some(img) = self.image(dst.resource) else {
                    self.not_translated("a texture copy to an image this build cannot make");
                    return;
                };
                let (mip, layer) = sub(&img, dst.offset_or_subresource);
                let Some(f) = victory_formats::texture::format(src.format) else {
                    self.not_translated(&format!("a texture copy of format {}", src.format));
                    return;
                };
                let (w, h, d) = copy_extent(src, bx);
                let (footprint, need) = if copy_footprint_origins() {
                    let start = bx.map_or([0; 3], |b| [b.left, b.top, b.front]);
                    if bx.is_some() && [w, h, d].contains(&0) {
                        return;
                    }
                    let Some(placed) = footprint_copy(src, f, start, [w, h, d], sres.desc.width) else {
                        self.drop_call("a texture copy reads outside or misaligns its source footprint");
                        return;
                    };
                    placed
                } else {
                    let row = (src.row_pitch / f.bytes) * f.block;
                    if row == 0 {
                        self.not_translated("a texture copy with a zero row pitch");
                        return;
                    }
                    let need = u64::from(src.row_pitch) * u64::from(src.height.div_ceil(f.block).max(1)) * u64::from(d.max(1));
                    (vk::BufferImageCopy::default().buffer_offset(src.offset_or_subresource).buffer_row_length(row).buffer_image_height(src.height), need)
                };
                let Some(addr) = footprint_address(sres.desc.address, footprint.buffer_offset, need) else {
                    self.drop_call("a texture copy source footprint overflows the address range");
                    return;
                };
                let _site = crate::sites::enter(crate::sites::Site::TexCopy);
                let Ok((buf, off)) = self.env.world.gpu_view(addr, need.max(1)) else {
                    self.drop_call("a texture copy reads memory outside the mirror");
                    return;
                };
                let region = footprint
                    .buffer_offset(off)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(img.aspect).mip_level(mip).base_array_layer(layer).layer_count(1))
                    .image_offset(vk::Offset3D { x: x as i32, y: y as i32, z: z as i32 })
                    .image_extent(vk::Extent3D { width: w.max(1), height: h.max(1), depth: d.max(1) });
                if switches().copy {
                    self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=copy)");
                    return;
                }
                self.xfer_begin(SegKind::Copy);
                // SAFETY: recording, outside rendering; the image is in the general layout; the buffer is the pool's live mirror.
                unsafe { self.d().cmd_copy_buffer_to_image(self.cb, buf, img.image, vk::ImageLayout::GENERAL, &[region]) };
                self.barrier_all();
            }
            (true, false) if dst.kind == 1 => {
                let Some(img) = self.image(src.resource) else {
                    self.not_translated("a texture copy from an image this build cannot make");
                    return;
                };
                let (mip, layer) = sub(&img, src.offset_or_subresource);
                let Some(f) = victory_formats::texture::format(dst.format) else {
                    self.not_translated(&format!("a texture copy of format {}", dst.format));
                    return;
                };
                let fixed = copy_footprint_origins();
                let (w, h, d) = if bx.is_none() {
                    let depth = if fixed { (img.depth >> mip).max(1) } else { src.depth.max(1) };
                    ((img.width >> mip).max(1), (img.height >> mip).max(1), depth)
                } else {
                    copy_extent(src, bx)
                };
                let (footprint, need) = if fixed {
                    if bx.is_some() && [w, h, d].contains(&0) {
                        return;
                    }
                    let Some(placed) = footprint_copy(dst, f, [x, y, z], [w, h, d], dres.desc.width) else {
                        self.drop_call("a texture copy writes outside or misaligns its destination footprint");
                        return;
                    };
                    placed
                } else {
                    let need = u64::from(dst.row_pitch) * u64::from(h.div_ceil(f.block).max(1)) * u64::from(d.max(1));
                    (vk::BufferImageCopy::default().buffer_offset(dst.offset_or_subresource).buffer_row_length((dst.row_pitch / f.bytes) * f.block).buffer_image_height(h), need)
                };
                let Some(addr) = footprint_address(dres.desc.address, footprint.buffer_offset, need) else {
                    self.drop_call("a texture copy destination footprint overflows the address range");
                    return;
                };
                let _site = crate::sites::enter(crate::sites::Site::TexCopy);
                let _ = self.env.world.materialize(addr, need.max(1));
                let Ok((buf, off)) = self.env.world.gpu_view(addr, need.max(1)) else {
                    self.drop_call("a texture copy writes memory outside the mirror");
                    return;
                };
                let region = footprint
                    .buffer_offset(off)
                    .image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(img.aspect).mip_level(mip).base_array_layer(layer).layer_count(1))
                    .image_offset(vk::Offset3D { x: bx.map_or(0, |b| b.left as i32), y: bx.map_or(0, |b| b.top as i32), z: bx.map_or(0, |b| b.front as i32) })
                    .image_extent(vk::Extent3D { width: w.max(1), height: h.max(1), depth: d.max(1) });
                if switches().copy {
                    self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=copy)");
                    return;
                }
                self.env.readback.note(addr, need.max(1));
                self.xfer_begin(SegKind::Copy);
                // SAFETY: recording, outside rendering; the image is in the general layout; the buffer is the pool's live mirror.
                unsafe { self.d().cmd_copy_image_to_buffer(self.cb, img.image, vk::ImageLayout::GENERAL, buf, &[region]) };
                self.barrier_all();
            }
            (false, false) => {
                let (Some(di), Some(si)) = (self.image(dst.resource), self.image(src.resource)) else {
                    self.not_translated("a texture copy between images this build cannot make");
                    return;
                };
                let (dm, dl) = sub(&di, dst.offset_or_subresource);
                let (sm, sl) = sub(&si, src.offset_or_subresource);
                let (w, h, d) = match bx {
                    Some(b) => (b.right - b.left, b.bottom - b.top, (b.back - b.front).max(1)),
                    None => ((si.width >> sm).max(1), (si.height >> sm).max(1), (si.depth >> sm).max(1)),
                };
                let region = vk::ImageCopy::default()
                    .src_subresource(vk::ImageSubresourceLayers::default().aspect_mask(si.aspect).mip_level(sm).base_array_layer(sl).layer_count(1))
                    .src_offset(vk::Offset3D { x: bx.map_or(0, |b| b.left as i32), y: bx.map_or(0, |b| b.top as i32), z: bx.map_or(0, |b| b.front as i32) })
                    .dst_subresource(vk::ImageSubresourceLayers::default().aspect_mask(di.aspect).mip_level(dm).base_array_layer(dl).layer_count(1))
                    .dst_offset(vk::Offset3D { x: x as i32, y: y as i32, z: z as i32 })
                    .extent(vk::Extent3D { width: w, height: h, depth: d });
                if switches().copy {
                    self.drop_call("debug skip (TESSERA_SKIP_PASS_KIND=copy)");
                    return;
                }
                self.xfer_begin(SegKind::Copy);
                // SAFETY: recording, outside rendering; both images are in the general layout.
                unsafe { self.d().cmd_copy_image(self.cb, si.image, vk::ImageLayout::GENERAL, di.image, vk::ImageLayout::GENERAL, &[region]) };
                self.barrier_all();
            }
            _ => self.not_translated("a texture copy between buffers, or with a subresource index where a footprint is needed"),
        }
    }
}

/// Selects mip 0 and all layers for default views and decodes the subresource range for explicit 2D views.
fn attachment_clear_range(view: &RtvView, img: &ImageObj, aspect: vk::ImageAspectFlags) -> Option<vk::ImageSubresourceRange> {
    let [_, dim, a, b, c, d] = view.desc;
    let (mip, base, layers) = if view.described == 0 || dim == 0 {
        (0, 0, img.layers)
    } else {
        match (img.is_depth, img.samples > 1, dim) {
            (false, false, 4) if b == 0 => (a, 0, 1),
            (false, false, 5) if d == 0 => (a, b, c),
            (false, true, 6) => (0, 0, 1),
            (false, true, 7) => (0, a, b),
            (true, false, 3) => (b, 0, 1),
            (true, false, 4) => (b, c, d),
            (true, true, 5) => (0, 0, 1),
            (true, true, 6) => (0, b, c),
            _ => return None,
        }
    };
    if mip >= img.mips || layers == 0 || base.checked_add(layers)? > img.layers {
        return None;
    }
    Some(vk::ImageSubresourceRange::default()
        .aspect_mask(aspect)
        .base_mip_level(mip)
        .level_count(1)
        .base_array_layer(base)
        .layer_count(layers))
}

/// An empty rectangle list clears the whole view. Explicit rectangles are clipped to the render area.
/// Vulkan requires each rectangle to lie inside the render area (VUID-vkCmdClearAttachments-pRects-00016).
fn attachment_clear_rects(rects: Items<'_, Rect>, extent: vk::Extent2D, layers: u32) -> Vec<vk::ClearRect> {
    let region = |offset, extent| vk::ClearRect::default()
        .rect(vk::Rect2D { offset, extent })
        .layer_count(layers);
    if rects.is_empty() {
        return vec![region(vk::Offset2D::default(), extent)];
    }
    rects.iter().filter_map(|r| {
        let x = r.left.max(0) as u32;
        let y = r.top.max(0) as u32;
        let right = (r.right.max(0) as u32).min(extent.width);
        let bottom = (r.bottom.max(0) as u32).min(extent.height);
        (x < right && y < bottom).then(|| region(
            vk::Offset2D { x: x as i32, y: y as i32 },
            vk::Extent2D { width: right - x, height: bottom - y },
        ))
    }).collect()
}

fn attachment_clear_color(format: vk::Format, color: [f32; 4]) -> vk::ClearColorValue {
    use vk::Format as F;
    match format {
        F::R8_UINT | F::R8G8_UINT | F::R8G8B8A8_UINT | F::R16_UINT | F::R16G16_UINT | F::R16G16B16A16_UINT
        | F::R32_UINT | F::R32G32_UINT | F::R32G32B32_UINT | F::R32G32B32A32_UINT | F::A2B10G10R10_UINT_PACK32 => {
            vk::ClearColorValue { uint32: color.map(|value| value as u32) }
        }
        F::R8_SINT | F::R8G8_SINT | F::R8G8B8A8_SINT | F::R16_SINT | F::R16G16_SINT | F::R16G16B16A16_SINT
        | F::R32_SINT | F::R32G32_SINT | F::R32G32B32_SINT | F::R32G32B32A32_SINT => {
            vk::ClearColorValue { int32: color.map(|value| value as i32) }
        }
        _ => vk::ClearColorValue { float32: color },
    }
}

#[cfg(test)]
mod attachment_clear_tests {
    use super::*;
    use tessera_proto::calls::{Call, ClearDepthStencilView, ClearRenderTargetView};

    const fn pair(low: u32, high: u32) -> u64 {
        (low as u64) | (high as u64) << 32
    }

    #[test]
    fn shim_and_recorder_clear_records_keep_view_unions_and_signed_rectangles() {
        // The producers feed ClearRenderTargetView and ClearDepthStencilView in
        // recorder/victory-recorder.patch:516–530 and tessera-shim/src/list.rs:554–592.
        let id = 0x0500_0001;
        let rtv_words = [
            pair(0.25f32.to_bits(), 1.0f32.to_bits()), pair(0, 1.0f32.to_bits()),
            pair(1, id), pair(1, 28), pair(5, 2), pair(3, 4), 0,
            pair((-5i32) as u32, 7), pair(16, 40),
        ];
        let dsv_words = [
            pair(3, 27), pair(0.25f32.to_bits(), 1),
            pair(id, 1), pair(45, 4), pair(0, 2), pair(3, 4),
            pair((-5i32) as u32, 7), pair(16, 40),
        ];
        let rtv = ClearRenderTargetView::decode(&rtv_words).unwrap();
        let dsv = ClearDepthStencilView::decode(&dsv_words).unwrap();
        assert_eq!((rtv.view.resource, rtv.view.described), (ObjectId(id), 1));
        assert_eq!(rtv.view.desc, [28, 5, 2, 3, 4, 0]);
        assert_eq!(rtv.color, [0.25, 1.0, 0.0, 1.0]);
        assert_eq!((dsv.view.resource, dsv.view.described), (ObjectId(id), 1));
        assert_eq!(dsv.view.desc, [45, 4, 0, 2, 3, 4]);
        assert_eq!((dsv.flags, dsv.stencil, dsv.depth), (3, 27, 0.25));
        let rect = Some(Rect { left: -5, top: 7, right: 16, bottom: 40 });
        assert_eq!(rtv.rects.get(0), rect);
        assert_eq!(dsv.rects.get(0), rect);
    }

    #[test]
    fn clears_select_only_the_named_mip_layers_and_aspects() {
        let mut image = ImageObj::bare();
        image.layers = 8;
        image.mips = 4;
        let mut view = RtvView { resource: ObjectId::NULL, described: 1, desc: [28, 5, 2, 3, 4, 0] };
        let color = vk::ImageAspectFlags::COLOR;
        let range = attachment_clear_range(&view, &image, color).unwrap();
        assert_eq!((range.base_mip_level, range.level_count, range.base_array_layer, range.layer_count), (2, 1, 3, 4));
        view.described = 0;
        let range = attachment_clear_range(&view, &image, color).unwrap();
        assert_eq!((range.base_mip_level, range.level_count, range.base_array_layer, range.layer_count), (0, 1, 0, 8));
        image.is_depth = true;
        image.samples = 4;
        view.described = 1;
        view.desc = [45, 6, 0, 1, 2, 0];
        let stencil = vk::ImageAspectFlags::STENCIL;
        let range = attachment_clear_range(&view, &image, stencil).unwrap();
        assert!(range.aspect_mask == stencil);
        assert_eq!((range.base_mip_level, range.level_count, range.base_array_layer, range.layer_count), (0, 1, 1, 2));
        view.desc[4] = 9;
        assert!(attachment_clear_range(&view, &image, stencil).is_none());
    }

    #[test]
    fn clear_rectangles_are_clipped_to_the_mip_and_keep_the_view_layers() {
        let rects = [
            Rect { left: -3, top: 2, right: 10, bottom: 30 },
            Rect { left: 24, top: 5, right: 28, bottom: 13 },
            Rect { left: 5, top: 6, right: 5, bottom: 9 },
        ];
        let extent = vk::Extent2D { width: 24, height: 16 };
        let regions = attachment_clear_rects(Items::Typed(&rects), extent, 3);
        assert_eq!(regions.len(), 1);
        let r = regions[0];
        assert_eq!((r.rect.offset.x, r.rect.offset.y), (0, 2));
        assert_eq!((r.rect.extent.width, r.rect.extent.height), (10, 14));
        assert_eq!((r.base_array_layer, r.layer_count), (0, 3));
        let whole = attachment_clear_rects(Items::Typed(&[]), extent, 2);
        assert!(whole[0].rect.extent == extent);
        assert_eq!(whole[0].layer_count, 2);
    }
}

fn copy_footprint_origins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TESSERA_COPY_FOOTPRINT_ORIGINS").is_none_or(|value| value != "0"))
}

fn footprint_address(base: u64, offset: u64, len: u64) -> Option<u64> {
    let start = base.checked_add(offset)?;
    start.checked_add(len.max(1))?;
    Some(start)
}

/// Computes a footprint's buffer offset and the byte span Vulkan accesses from it.
/// Origins are in texels and every depth slice retains the full footprint's row count.
fn footprint_copy(loc: &CopyLocation, format: victory_formats::texture::Format, [x, y, z]: [u32; 3], [w, h, d]: [u32; 3], buffer_size: u64) -> Option<(vk::BufferImageCopy, u64)> {
    let block = format.block;
    if w == 0 || h == 0 || d == 0
        || x.checked_add(w)? > loc.width || y.checked_add(h)? > loc.height || z.checked_add(d)? > loc.depth
        || !x.is_multiple_of(block) || !y.is_multiple_of(block)
        || !loc.row_pitch.is_multiple_of(format.bytes)
    {
        return None;
    }
    let row_length = (loc.row_pitch / format.bytes).checked_mul(block)?;
    if row_length < loc.width || !loc.offset_or_subresource.is_multiple_of(u64::from(format.bytes)) {
        return None;
    }
    let rows = loc.height.div_ceil(block);
    let image_height = rows.checked_mul(block)?;
    let row_pitch = u64::from(loc.row_pitch);
    let slice_pitch = row_pitch * u64::from(rows);
    let bytes = u64::from(format.bytes);
    let offset = loc.offset_or_subresource
        .checked_add(u64::from(z).checked_mul(slice_pitch)?)?
        .checked_add(u64::from(y / block) * row_pitch)?
        .checked_add(u64::from(x / block) * bytes)?;
    let len = u64::from(d - 1).checked_mul(slice_pitch)?
        .checked_add(u64::from(h.div_ceil(block) - 1) * row_pitch)?
        .checked_add(u64::from(w.div_ceil(block)) * bytes)?;
    if offset.checked_add(len)? > buffer_size {
        return None;
    }
    Some((vk::BufferImageCopy::default().buffer_offset(offset).buffer_row_length(row_length).buffer_image_height(image_height), len))
}

#[cfg(test)]
mod footprint_tests {
    use super::*;
    use tessera_proto::ObjectKind;
    use tessera_proto::calls::{Call, CopyTextureRegion, CopyTextureRegionX};
    use victory_formats::texture::format;

    const fn pair(lo: u32, hi: u32) -> u64 {
        (hi as u64) << 32 | lo as u64
    }

    #[test]
    fn shim_and_recorder_copy_records_keep_both_origins_and_the_footprint() {
        let dst = ObjectId::new(ObjectKind::Resource, 1).unwrap();
        let src = ObjectId::new(ObjectKind::Resource, 2).unwrap();
        // recorder/victory-recorder.patch:537 and tessera-shim/src/list.rs:651
        // feed the same wire order. The X form adds a separate flags word.
        let words = [
            pair(11, 22), pair(3, 1),
            pair(dst.0, 0), 6, 0, 0, 0,
            pair(src.0, 1), 512, pair(28, 16), pair(8, 4), 128,
            pair(2, 1), pair(1, 6), pair(4, 3),
            8,
        ];
        let plain = CopyTextureRegion::decode(&words[..15]).unwrap();
        let retail = CopyTextureRegionX::decode(&words).unwrap();
        let source_box = Some(CopyBox { left: 2, top: 1, front: 1, right: 6, bottom: 4, back: 3 });
        let footprint = CopyLocation { resource: src, kind: 1, offset_or_subresource: 512, format: 28, width: 16, height: 8, depth: 4, row_pitch: 128 };
        assert_eq!((plain.x, plain.y, plain.z, plain.flags), (11, 22, 3, 0));
        assert_eq!((retail.x, retail.y, retail.z, retail.flags), (11, 22, 3, 8));
        assert_eq!((plain.dst.resource, plain.dst.kind, plain.dst.offset_or_subresource), (dst, 0, 6));
        assert_eq!((plain.src, plain.source_box), (footprint, source_box));
        assert_eq!((retail.dst, retail.src, retail.source_box), (plain.dst, footprint, source_box));
    }

    #[test]
    fn buffer_image_copies_keep_nonzero_texel_origins_and_full_slice_pitch() {
        let loc = CopyLocation { resource: ObjectId::NULL, kind: 1, offset_or_subresource: 512, format: 28, width: 16, height: 8, depth: 4, row_pitch: 128 };
        let f = format(loc.format).unwrap();
        // Placed footprint with padding. CopyTextureRegionX uses independent source and destination origins.
        let (region, len) = footprint_copy(&loc, f, [3, 2, 1], [4, 3, 2], 3100).unwrap();
        assert_eq!(region.buffer_offset, 512 + 1024 + 256 + 12);
        assert_eq!(len, 1024 + 256 + 16);
        assert_eq!((region.buffer_row_length, region.buffer_image_height), (32, 8));
        assert!(footprint_copy(&loc, f, [3, 2, 1], [4, 3, 2], 3099).is_none());
        assert!(footprint_copy(&loc, f, [15, 2, 1], [4, 3, 2], u64::MAX).is_none());
    }

    #[test]
    fn block_compressed_footprints_use_block_rows_and_reject_unaligned_origins() {
        let loc = CopyLocation { resource: ObjectId::NULL, kind: 1, offset_or_subresource: 512, format: 71, width: 12, height: 9, depth: 3, row_pitch: 64 };
        let f = format(loc.format).unwrap();
        let (region, len) = footprint_copy(&loc, f, [4, 4, 1], [8, 5, 2], 1048).unwrap();
        assert_eq!(region.buffer_offset, 512 + 192 + 64 + 8);
        assert_eq!(len, 192 + 64 + 16);
        assert_eq!((region.buffer_row_length, region.buffer_image_height), (32, 12));
        assert!(footprint_copy(&loc, f, [2, 4, 1], [8, 5, 2], u64::MAX).is_none());
        assert!(footprint_copy(&loc, f, [4, 3, 1], [8, 5, 2], u64::MAX).is_none());
    }
}

fn short(m: &str) -> String {
    let mut out = String::new();
    let mut prev = false;
    for ch in m.chars() {
        if ch.is_ascii_digit() {
            if !prev {
                out.push('#');
            }
            prev = true;
        } else {
            prev = false;
            out.push(ch);
        }
    }
    out.chars().take(120).collect()
}

fn same_size(a: vk::Format, b: vk::Format) -> bool {
    crate::descriptors::typed_element_bytes(a) == crate::descriptors::typed_element_bytes(b)
}

/// `Rc<ImageObj>` of drawn targets are shared with the engine for the dump.
pub type DrawnTargets = Vec<(ObjectId, Rc<ImageObj>)>;

#[cfg(test)]
mod table_word_tests {
    use super::table_word;

    /// Pure arithmetic, no device.
    #[test]
    fn table_handles_map_to_byte_offsets_and_out_of_range_is_named() {
        let view = (0xa450000u64, 0xa450000 + 1_245_184 * 32, 32u32);
        let sampler = (0x9cbf400u64, 0x9cbf400 + 128 * 16, 16u32);
        assert_eq!(table_word(0xc82ffc0, view, sampler, 1_245_184, 4096), Ok(0x23dffc0));
        assert!(table_word(0xc82ffc0, view, sampler, 1 << 20, 4096).unwrap_err().contains("view heap slot 1175550"));
        assert_eq!(table_word(0x9cbf420, view, sampler, 1 << 20, 4096), Ok(0x20));
        assert!(table_word(0, view, sampler, 1 << 20, 4096).unwrap_err().contains("neither"));
    }
}

pub(crate) fn root_table_address_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TESSERA_ROOT_TABLE_ADDRESS").is_none_or(|value| value != "0"))
}

fn root_table_address<B: AsRef<[u8]>>(
    objects: &Objects,
    (start, end, slot_bytes): (u64, u64, u32),
    handle: u64,
    dwords: u32,
    read: impl FnOnce(u64, usize) -> Option<B>,
) -> u64 {
    use crate::descriptors::{VIEW_RECORD_BYTES, record_view_address};
    // Read the current descriptor at the table handle plus the shader's dword offset.
    if start == 0 || !(start..end).contains(&handle) || slot_bytes < VIEW_RECORD_BYTES as u32 {
        return 0;
    }
    let slot_bytes = u64::from(slot_bytes);
    let offset = u64::from(dwords) * 4;
    if !(handle - start).is_multiple_of(slot_bytes) || !offset.is_multiple_of(slot_bytes) {
        return 0;
    }
    let Some(address) = handle.checked_add(offset) else { return 0 };
    if address.checked_add(slot_bytes).is_none_or(|after| after > end) {
        return 0;
    }
    read(address, VIEW_RECORD_BYTES).map_or(0, |record| record_view_address(objects, record.as_ref()))
}

#[cfg(test)]
mod root_table_address_tests {
    use super::*;
    use tessera_proto::views::DefineShape;

    #[test]
    fn root_table_address_decodes_the_current_slot_words() {
        let mut objects = Objects::default();
        let mut resource_desc = [0; 14];
        resource_desc[0] = 1;
        resource_desc[4] = 1024;
        let mut rest = [0; 14];
        rest[1] = 1;
        rest[4] = 3;
        rest[7] = 16;
        objects.shapes.insert(5, DefineShape { shape: 5, unordered: 0, resource_desc, rest });

        // Compact placed SRV of shape 5, with a 40-bit base address and structured stride 16.
        let mut bytes = [b'v', b'V', b'I', b'E', 0, 0x10, 0, 0, 1, 5, 0, 0x80];
        let heap = (0x2000, 0x2040, 32);
        let decode = |bytes: &[u8]| root_table_address(&objects, heap, 0x2000, 8, |at, size| {
            assert_eq!((at, size), (0x2020, 12));
            Some(bytes)
        });
        assert_eq!(decode(&bytes), 0x1_0000_1030);
        bytes[5] = 0x20;
        assert_eq!(decode(&bytes), 0x1_0000_2030);
        assert_eq!(decode(&bytes[..11]), 0);
    }

    #[test]
    fn root_table_address_checks_alignment_and_bounds_before_reading() {
        let objects = Objects::default();
        let heap = (0x2000, 0x2040, 32);
        let unread = |_, _| -> Option<&[u8]> { panic!("an invalid heap slot must not be read") };
        assert_eq!(root_table_address(&objects, heap, 0, 0, unread), 0);
        assert_eq!(root_table_address(&objects, heap, 0x2004, 0, unread), 0);
        assert_eq!(root_table_address(&objects, heap, 0x2000, 1, unread), 0);
        assert_eq!(root_table_address(&objects, heap, 0x2020, 8, unread), 0);
        let high_heap = (u64::MAX - 127, u64::MAX, 32);
        assert_eq!(root_table_address(&objects, high_heap, u64::MAX - 31, 8, unread), 0);
        assert_eq!(root_table_address(&objects, heap, 0x2020, 0, |_, _| None::<&[u8]>), 0);
    }
}

/// How far the replay path takes a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// Becomes host work (a command, a state change, an object, a memory change).
    Executed,
    /// Becomes host work for some forms of the call; the note says which are dropped or approximated.
    Partial,
    /// Counted by opcode and nothing is done.
    Counted,
    /// Counted as having no host meaning.
    Ignored,
}

/// What the replay does with a record of opcode `op`, read from `Translator::call` (list records),
/// `replay.rs` (`apply_memory`, queue records), `submit.rs` `apply_object` (creation and view records).
/// Kept beside `call` so that a change there is changed here; `dry.rs` prints the census from it.
pub fn support(op: Opcode) -> (Support, &'static str) {
    use Opcode as O;
    use Support::*;
    match op {
        O::Reset | O::ResetX | O::Close | O::SetPipelineState | O::SetDescriptorHeaps | O::OMSetBlendFactor | O::OMSetStencilRef | O::OMSetDepthBoundsX | O::IASetVertexBuffers => (Executed, ""),
        O::SetGraphicsRoot32BitConstants | O::SetComputeRoot32BitConstants | O::SetGraphicsRoot32BitConstant | O::SetComputeRoot32BitConstant => (Executed, "root state of 32 slots x 24 dwords"),
        O::SetGraphicsRootDescriptorTable | O::SetComputeRootDescriptorTable => (Executed, "handle becomes a byte offset in a push constant word"),
        O::SetGraphicsRootConstantBufferView | O::SetComputeRootConstantBufferView | O::SetGraphicsRootShaderResourceView | O::SetComputeRootShaderResourceView | O::SetGraphicsRootUnorderedAccessView | O::SetComputeRootUnorderedAccessView => (Executed, "device address in push constants; only the first 8 root slots a shader reads"),
        O::RSSetViewports => (Partial, "only the first viewport"),
        O::RSSetScissorRects => (Partial, "only the first rectangle"),
        O::IASetPrimitiveTopology => (Partial, "topologies 1 to 5 only; others are counted not translated"),
        O::IASetIndexBuffer => (Partial, "formats 57 (16 bit) and 42 (32 bit) only"),
        O::OMSetRenderTargets => (Partial, "mip and slice of each view; a resource that is not an image this build can make becomes no target"),
        O::ClearRenderTargetView | O::ClearDepthStencilView => (Partial, "2D view ranges and rectangles; other dimensions clear the whole image"),
        O::DrawInstanced | O::DrawIndexedInstanced | O::DispatchMesh | O::Dispatch => (Executed, "when the pipeline built and the bindings resolve"),
        O::DispatchX => (Partial, "x y z are taken as group counts; a dispatch counted in threads (flags) is not converted"),
        O::DispatchMeshX => (Partial, "an indirect arguments address is not translated"),
        O::ExecuteIndirect => (Partial, "signatures of one argument of type 0, 1, 2, 10 or 105 (a dispatch); arguments bounded on the CPU or the GPU (indirect.rs)"),
        O::CopyBufferRegion | O::CopyMemoryToMemoryX => (Executed, "buffer to buffer through the mirror"),
        O::CopyResource | O::CopyResourceX => (Partial, "buffers; images of the same shape; not buffer to texture"),
        O::CopyTextureRegion | O::CopyTextureRegionX => (Partial, "footprint to image, image to footprint, image to image; not subresource-index to buffer, not buffer to buffer"),
        O::Write32BitValueBottomOfPipeX | O::Write64BitValueBottomOfPipeX => (Executed, "a fill of the mirror between two global barriers"),
        O::Wait32BitValueX | O::Wait64BitValueX => (Ignored, "lists run in recorded order, each submission to completion"),
        O::ResourceBarrier | O::Barrier => (Executed, "one global memory barrier; no layout transitions (images stay in GENERAL)"),
        O::SetGraphicsRootSignature | O::SetComputeRootSignature => (Ignored, "root parameters are taken from the shader's own layout"),
        O::SetPixelShaderDepthForceZOrderX | O::DriverHintX | O::AllocateFromCommandAllocatorX | O::RSSetShadingRate => (Ignored, "no host meaning"),
        O::OMSetSampleMaskX => (Partial, "all-ones masks only; others are counted not translated"),
        O::ResolveQueryData | O::BeginQuery | O::EndQuery => (Counted, "queries are not replayed"),
        O::ResolveSubresource if resolve::enabled() => (Partial, "matching 2D colour subresources; unsupported resolves are counted"),
        O::ResolveSubresource => (Counted, "resolve disabled by TESSERA_RESOLVE_SUBRESOURCE=0"),
        O::SyncTopOfPipeX | O::SyncBottomOfPipeX | O::Unimplemented => (Counted, "no case in Translator::call"),
        O::Execute => (Executed, "one vkQueueSubmit per Execute"),
        O::Present => (Executed, "ends a frame; reads the plane back only with --image"),
        O::PresentPlanes => (Executed, "ends a frame; composes the planes live, reads the first back only with --image"),
        O::Signal | O::Wait | O::CopyPageMappings => (Ignored, "every submission is waited for; mapping effect is in MapAlias"),
        O::MapPages | O::UnmapPages | O::AllocPages | O::FreePages | O::MapScatter | O::MapAlias | O::MemSync | O::Release => (Executed, "world.rs"),
        O::Reserve => (Partial, "private memory only; physical reservations change nothing"),
        O::CreateResource | O::CreateDescriptorHeap | O::CreateCommandSignature | O::CreatePipeline | O::DefineView | O::DefineShape | O::ReleaseObject => (Executed, "objects table"),
        O::CreateQueue | O::CreateAllocator | O::CreateList | O::CreateHeap | O::CreateQueryHeap | O::CreateFence | O::CreateRootSignature | O::RegisterPagePool | O::UnregisterPagePool => (Ignored, "no host object"),
        O::CaptureStart | O::CaptureEnd => (Executed, "markers; CaptureStart closes frame 0 of the report"),
    }
}

/// The local workgroup size a SPIR-V module declares for its entry point (`OpExecutionMode ... LocalSize`).
pub(crate) fn local_size(spirv: &[u8]) -> Option<[u32; 3]> {
    let words: Vec<u32> = spirv.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
    let mut at = 5;
    while at < words.len() {
        let (op, len) = (words[at] & 0xffff, (words[at] >> 16) as usize);
        if len == 0 {
            return None;
        }
        // OpExecutionMode %entry LocalSize x y z
        if op == 16 && len >= 6 && words.get(at + 2) == Some(&17) {
            return Some([words[at + 3], words[at + 4], words[at + 5]]);
        }
        at += len;
    }
    None
}

#[cfg(test)]
mod local_size_tests {
    use super::local_size;

    /// Pure parsing of a hand-made module header and one OpExecutionMode.
    #[test]
    fn finds_the_local_size() {
        let words: Vec<u32> = vec![0x0723_0203, 0x0001_0000, 0, 10, 0, (6 << 16) | 16, 1, 17, 64, 2, 1];
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(local_size(&bytes), Some([64, 2, 1]));
        assert_eq!(local_size(&bytes[..20]), None);
    }
}
