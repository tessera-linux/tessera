//! Pipelines (architecture section 6.5): console shader containers to SPIR-V through `tessera-shaders`,
//! and SPIR-V plus the pipeline's state to Vulkan pipelines, built on worker threads.
//!
//! A pipeline starts building when its creation record is replayed. A draw that needs it before it is
//! ready waits (replay has to be deterministic) and the wait is counted in [`crate::stats::Stats`].
//!
//! Pipeline state parsed from the title's stream subobjects: render target and depth formats, topology
//! type, blend, rasterizer and depth-stencil descriptions. Input layouts become Vulkan vertex attributes
//! for vertex shaders that have stage inputs (`vertex_input_state`; most of the console's vertex and mesh programs fetch their own
//! data and have none). Not used: the sample mask, logic ops, depth clip and the multisample
//! description.
//!
//! `TESSERA_PIPE_STATS` prints driver shader statistics per pipeline id (`pipestats.rs`).
//!
//! // shortcut: only the first viewport and scissor are used; title-supplied geometry, hull and domain shaders are not built
//! (a pipeline that needs one fails and its draws are counted as dropped); the logic op and the strip cut
//! value are not used.

use crate::device::{RenderDevice, VkLayout};

#[path = "rect_gs.rs"]
mod rect_gs;
use crate::stats::thread_cpu_ns;
use ash::vk;
use crate::pipeline_warm::{self as warm_mod, Config as WarmConfig, SlowList, UsedList, UsedRec, VarKey, WarmQueue, WarmStats};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use tessera_proto::ObjectId;
use tessera_proto::create::{CreatePipeline, PIPELINE_COMPUTE, ShaderRef, subobject};
use tessera_shaders::compiled::UserDataWord;
use tessera_shaders::layout::Stage;
use tessera_shaders::spirv::DxilToSpirv;
use tessera_shaders::{Compiled, Dxil, ShaderCache};

/// The attachments a graphics draw is made for: the view format bound to each colour slot (UNDEFINED where none is) and
/// the depth format. Vulkan wants the pipeline's formats equal to the bound views' (`docs/research/12` section 5).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct AttachKey {
    /// Colour attachment formats by slot.
    pub colors: [vk::Format; 8],
    /// Depth (and stencil) format.
    pub depth: vk::Format,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DrawKey {
    attachments: AttachKey,
    rect_gs: bool,
}

type SlotKey = (ObjectId, Option<DrawKey>);

/// A build to do: the definition and, for a graphics draw, its pipeline variant.
type Job = (PipelineDef, Option<DrawKey>);

/// Blend state of one render target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetBlend {
    /// Blending on.
    pub enable: bool,
    /// Source colour factor (D3D12 numbering).
    pub src: u32,
    /// Destination colour factor.
    pub dst: u32,
    /// Colour operation.
    pub op: u32,
    /// Source alpha factor.
    pub src_a: u32,
    /// Destination alpha factor.
    pub dst_a: u32,
    /// Alpha operation.
    pub op_a: u32,
    /// Write mask, bit 0 red.
    pub mask: u8,
}

/// The parts of the pipeline state that become Vulkan state.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphicsState {
    /// D3D12 primitive topology type: 1 point, 2 line, 3 triangle, 4 patch.
    pub topology_type: u32,
    /// Render target formats (DXGI numbers).
    pub rt_formats: [u32; 8],
    /// How many of them are in use.
    pub num_rt: u32,
    /// Depth format (DXGI), 0 for none.
    pub dsv_format: u32,
    /// Blend state per target.
    pub blend: [TargetBlend; 8],
    /// True when each target has its own blend state.
    pub independent_blend: bool,
    /// Rasterizer: 2 wireframe, 3 solid.
    pub fill_mode: u32,
    /// Rasterizer: 1 none, 2 front, 3 back.
    pub cull_mode: u32,
    /// Counter-clockwise triangles are front faces.
    pub front_ccw: bool,
    /// Constant depth bias.
    pub depth_bias: i32,
    /// Depth bias clamp.
    pub depth_bias_clamp: f32,
    /// Slope-scaled depth bias.
    pub slope_bias: f32,
    /// Depth test on.
    pub depth_enable: bool,
    /// Depth writes on.
    pub depth_write: bool,
    /// Depth comparison (D3D12 numbering).
    pub depth_func: u32,
    /// Stencil test on.
    pub stencil_enable: bool,
    /// Stencil read mask.
    pub stencil_read: u8,
    /// Stencil write mask.
    pub stencil_write: u8,
    /// Front face stencil ops: fail, depth fail, pass, func.
    pub stencil_front: [u32; 4],
    /// Back face stencil ops.
    pub stencil_back: [u32; 4],
    /// Sample count of the sample description subobject (1 when absent).
    pub sample_count: u32,
    /// The static pipeline mask, with one bit per sample.
    pub sample_mask: u32,
    /// Input layout: formats of the elements in order (the elements themselves are in `input_elements`).
    pub input_formats: Vec<u32>,
    /// Input layout elements as the title declared them: semantic name, semantic index, format, input slot,
    /// byte offset (`0xffffffff` = after the previous element), slot class (0 per vertex, 1 per instance).
    pub input_elements: Vec<(String, u32, u32, u32, u32, u32)>,
    /// Alpha to coverage.
    pub alpha_to_coverage: bool,
    /// Depth bounds test (the `DEPTH_STENCIL1` subobject's last word).
    pub depth_bounds: bool,
    /// Depth clip enable.
    pub depth_clip: bool,
    /// Subobject kinds whose bytes were present and not used or not understood.
    pub ignored_kinds: Vec<u32>,
    /// Things in the state that cannot be turned into Vulkan state, with a reason each.
    pub issues: Vec<String>,
}

impl Default for GraphicsState {
    fn default() -> Self {
        GraphicsState {
            topology_type: 3,
            rt_formats: [0; 8],
            num_rt: 0,
            dsv_format: 0,
            blend: [TargetBlend { enable: false, src: 2, dst: 1, op: 1, src_a: 2, dst_a: 1, op_a: 1, mask: 0xf }; 8],
            independent_blend: false,
            fill_mode: 3,
            cull_mode: 3,
            front_ccw: false,
            depth_bias: 0,
            depth_bias_clamp: 0.0,
            slope_bias: 0.0,
            depth_enable: true,
            depth_write: true,
            depth_func: 2,
            stencil_enable: false,
            stencil_read: 0xff,
            stencil_write: 0xff,
            stencil_front: [1, 1, 1, 8],
            stencil_back: [1, 1, 1, 8],
            sample_count: 1,
            sample_mask: u32::MAX,
            input_formats: Vec::new(),
            input_elements: Vec::new(),
            alpha_to_coverage: false,
            depth_bounds: false,
            depth_clip: true,
            ignored_kinds: Vec::new(),
            issues: Vec::new(),
        }
    }
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    d.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// True when `TESSERA_RT_COUNT_FIRST=1` asks for the old count-first reading of the render target subobject.
fn rt_count_first() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var_os("TESSERA_RT_COUNT_FIRST").is_some_and(|v| v != "0"))
}

/// `TESSERA_PIPELINE_SAMPLE_MASK=0` gives every sample coverage at the pipeline level.
fn pipeline_sample_mask_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TESSERA_PIPELINE_SAMPLE_MASK").is_none_or(|v| v != "0"))
}

impl GraphicsState {
    /// Reads the subobjects of a creation record. A subobject that is shorter than its layout leaves the
    /// default in place and is listed in `ignored_kinds`.
    pub fn parse(c: &CreatePipeline<'_>) -> GraphicsState {
        let mut s = GraphicsState::default();
        for o in c.subobjects.iter().flatten() {
            let d: Vec<u8> = o.data.iter().collect();
            let ok = match o.kind {
                subobject::TOPOLOGY => u32_at(&d, 0).map(|v| s.topology_type = v).is_some(),
                subobject::RENDER_TARGETS => (|| {
                    // `D3D12_RT_FORMAT_ARRAY` is `RTFormats[8]` then `NumRenderTargets`. The first version of this parser read the count
                    // first and shifted every format by one slot (measured on trace 3: the UI pipelines then had format UNKNOWN in slot 0
                    // and a zero write mask there). `TESSERA_RT_COUNT_FIRST=1` restores the count-first reading.
                    if rt_count_first() {
                        s.num_rt = u32_at(&d, 0)?.min(8);
                        for i in 0..8 {
                            s.rt_formats[i] = u32_at(&d, 4 + 4 * i)?;
                        }
                    } else {
                        for i in 0..8 {
                            s.rt_formats[i] = u32_at(&d, 4 * i)?;
                        }
                        s.num_rt = u32_at(&d, 32)?.min(8);
                    }
                    Some(())
                })()
                .is_some(),
                subobject::DEPTH_FORMAT => u32_at(&d, 0).map(|v| s.dsv_format = v).is_some(),
                subobject::BLEND => (|| {
                    // AlphaToCoverage, IndependentBlend, then 8 targets of 10 words (40 bytes: the host's
                    // D3D12_RENDER_TARGET_BLEND_DESC with its last byte padded to a word and a word of
                    // alignment; the recorded subobject is 332 bytes, 4 of them trailing alignment).
                    s.alpha_to_coverage = u32_at(&d, 0)? != 0;
                    s.independent_blend = u32_at(&d, 4)? != 0;
                    for i in 0..8 {
                        let at = 8 + 40 * i;
                        s.blend[i] = TargetBlend {
                            enable: u32_at(&d, at)? != 0,
                            src: u32_at(&d, at + 8)?,
                            dst: u32_at(&d, at + 12)?,
                            op: u32_at(&d, at + 16)?,
                            src_a: u32_at(&d, at + 20)?,
                            dst_a: u32_at(&d, at + 24)?,
                            op_a: u32_at(&d, at + 28)?,
                            mask: *d.get(at + 36)?,
                        };
                    }
                    Some(())
                })()
                .is_some(),
                subobject::RASTERIZER => (|| {
                    s.fill_mode = u32_at(&d, 0)?;
                    s.cull_mode = u32_at(&d, 4)?;
                    s.front_ccw = u32_at(&d, 8)? != 0;
                    s.depth_bias = u32_at(&d, 12)? as i32;
                    s.depth_bias_clamp = f32::from_bits(u32_at(&d, 16)?);
                    s.slope_bias = f32::from_bits(u32_at(&d, 20)?);
                    s.depth_clip = u32_at(&d, 24)? != 0;
                    Some(())
                })()
                .is_some(),
                subobject::DEPTH_STENCIL | subobject::DEPTH_STENCIL1 => (|| {
                    s.depth_enable = u32_at(&d, 0)? != 0;
                    s.depth_write = u32_at(&d, 4)? != 0;
                    s.depth_func = u32_at(&d, 8)?;
                    s.stencil_enable = u32_at(&d, 12)? != 0;
                    s.stencil_read = *d.get(16)?;
                    s.stencil_write = *d.get(17)?;
                    for i in 0..4 {
                        s.stencil_front[i] = u32_at(&d, 20 + 4 * i)?;
                        s.stencil_back[i] = u32_at(&d, 36 + 4 * i)?;
                    }
                    s.depth_bounds = o.kind == subobject::DEPTH_STENCIL1 && u32_at(&d, 52).unwrap_or(0) != 0;
                    Some(())
                })()
                .is_some(),
                subobject::SAMPLE_DESC => u32_at(&d, 0).map(|v| s.sample_count = v.max(1)).is_some(),
                // Read the sample mask from the first word of the subobject payload.
                subobject::SAMPLE_MASK => u32_at(&d, 0).map(|v| s.sample_mask = v).is_some(),
                subobject::INPUT_LAYOUT => decode_input_layout(&d)
                    .map(|els| {
                        for e in els {
                            s.input_formats.push(e.2);
                            s.input_elements.push(e);
                        }
                    })
                    .is_some(),
                _ => false,
            };
            if !ok {
                s.ignored_kinds.push(o.kind);
            }
        }
        s
    }

    fn multisample_state(&self, apply_mask: bool) -> vk::PipelineMultisampleStateCreateInfo<'_> {
        let samples = match self.sample_count {
            2 => vk::SampleCountFlags::TYPE_2,
            4 => vk::SampleCountFlags::TYPE_4,
            8 => vk::SampleCountFlags::TYPE_8,
            _ => vk::SampleCountFlags::TYPE_1,
        };
        let state = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(samples)
            .alpha_to_coverage_enable(self.alpha_to_coverage);
        if apply_mask {
            // All supported sample counts fit in one mask word.
            state.sample_mask(std::slice::from_ref(&self.sample_mask))
        } else {
            state
        }
    }
}

/// A pipeline as the trace defines it.
#[derive(Clone, Debug)]
pub struct PipelineDef {
    /// The object id.
    pub id: ObjectId,
    /// `PIPELINE_*` kind.
    pub kind: u32,
    /// The root signature.
    pub root_signature: ObjectId,
    /// The shader containers by stage.
    pub shaders: Vec<ShaderRef>,
    /// The state.
    pub state: GraphicsState,
}

impl PipelineDef {
    /// From a creation record.
    pub fn from_record(id: ObjectId, c: &CreatePipeline<'_>) -> PipelineDef {
        PipelineDef { id, kind: c.kind, root_signature: c.root_signature, shaders: c.shaders.iter().collect(), state: GraphicsState::parse(c) }
    }

    fn is_compute(&self) -> bool {
        self.kind == PIPELINE_COMPUTE || self.shaders.iter().any(|s| s.stage == subobject::CS)
    }
}

/// A short name of a stage number.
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

/// The answer of [`Pipelines::poll_variant`].
pub enum Poll {
    /// Built.
    Ready(Arc<Built>),
    /// Queued or building; ask again later.
    NotReady,
    /// The build failed with this message.
    Failed(String),
    /// No such pipeline was defined.
    Unknown,
}

/// A built pipeline and what the translator needs to fill its push constants.
pub struct Built {
    /// The Vulkan pipeline.
    pub pipeline: vk::Pipeline,
    /// Its layout.
    pub layout: Arc<VkLayout>,
    /// Graphics or compute.
    pub bind_point: vk::PipelineBindPoint,
    /// User data and root views of the stage group 0 (vertex or compute).
    pub group0: Option<Arc<Compiled>>,
    /// User data and root views of the pixel stage.
    pub group1: Option<Arc<Compiled>>,
    /// True when any stage reads a heap set.
    pub uses_heap: bool,
    /// The union of the stages' root view slots read.
    pub root_view_slots: u32,
    /// Bits of the root view slots the shaders name as constant buffer, buffer SRV and buffer UAV roots (`rootwin::kind_of`).
    pub root_kinds: [u32; 3],
    /// A mesh pipeline (drawn with mesh dispatches).
    pub mesh: bool,
    /// The depth bounds test is on and its bounds are dynamic.
    pub depth_bounds: bool,
    /// Sample count of the pipeline.
    pub sample_count: u32,
    /// The pipeline has vertex attributes (the title's input layout matched stage inputs of the vertex shader) and takes the
    /// binding strides as dynamic state, so a list must bind its vertex buffers with strides before drawing.
    pub vertex_input: bool,
    /// What matched the title's input layout to the vertex shader's stage inputs, as text for the draw log (empty when the log is off).
    pub input_report: String,
    /// Table extents of the stages, merged: how far into each root table the shaders read (`reach.rs`).
    pub tables: crate::reach::Tables,
}

impl Built {
    /// The user-data words of group `g`.
    pub fn user_data(&self, g: usize) -> &[UserDataWord] {
        let c = if g == 0 { &self.group0 } else { &self.group1 };
        c.as_ref().map_or(&[], |c| &c.user_data)
    }
}

/// What one pipeline build cost.
#[derive(Clone, Copy, Debug, Default)]
pub struct BuildTiming {
    /// CPU nanoseconds of the whole build on the worker.
    pub total_ns: u64,
    /// Of them in shader lookup and conversion (cache reads included).
    pub shader_ns: u64,
    /// Of them in the Vulkan pipeline creation call.
    pub create_ns: u64,
    /// The build made a pipeline.
    pub ok: bool,
}

enum Slot {
    Defined,
    Pending,
    Ready(Arc<Built>),
    Failed(String),
}

type CompiledResult = Result<Arc<Compiled>, String>;

/// The container bytes of a trace by hash.
pub type ShaderStore = HashMap<[u8; 32], Arc<Vec<u8>>>;

struct Shared {
    dev: Arc<RenderDevice>,
    geometry: Option<(vk::PhysicalDeviceFeatures, vk::PhysicalDeviceLimits)>,
    store: Arc<ShaderStore>,
    /// Containers that arrived at run time (the live link), by hash.
    live_store: std::sync::RwLock<HashMap<[u8; 32], Arc<Vec<u8>>>>,
    cache: ShaderCache,
    backend: Box<dyn DxilToSpirv + Send + Sync>,
    memo: Mutex<HashMap<[u8; 32], Arc<OnceLock<CompiledResult>>>>,
    slots: Mutex<HashMap<SlotKey, Slot>>,
    done: Condvar,
    queue: Mutex<WarmQueue<Job>>,
    /// The pipeline cache handle (null when `TESSERA_PIPELINE_WARM` is off).
    pcache: vk::PipelineCache,
    warm: Option<Warm>,
    work: Condvar,
    defs: Mutex<HashMap<ObjectId, PipelineDef>>,
    timings: Mutex<Vec<BuildTiming>>,
    failure_reasons: Mutex<std::collections::BTreeMap<String, u64>>,
    warnings: Mutex<std::collections::BTreeMap<String, u64>>,
    worker_cpu_ns: AtomicU64,
    shader_builds: AtomicU64,
    pipeline_builds: AtomicU64,
}

type PerId = HashMap<ObjectId, HashSet<Option<DrawKey>>>;

/// What the pre-warm path remembers per definition id.
#[derive(Default)]
struct WarmState {
    /// Content key of each defined pipeline (object ids differ between runs; the key does not).
    keys: HashMap<ObjectId, [u8; 32]>,
    /// Slots queued by pre-warm that no draw has asked for yet.
    prewarmed: PerId,
    /// Slots whose first use has been recorded.
    noted: PerId,
}

/// The state of a run with `TESSERA_PIPELINE_WARM=1`.
struct Warm {
    cache_path: std::path::PathBuf,
    used_path: std::path::PathBuf,
    stats: WarmStats,
    used: Mutex<UsedList>,
    state: Mutex<WarmState>,
    started: std::time::Instant,
    last_save_ms: AtomicU64,
    /// A pipeline was made since the cache was last saved.
    dirty: AtomicBool,
    /// The slow-build tier (`TESSERA_PIPELINE_SLOW=1`), or `None`.
    slow: Option<SlowTier>,
}

/// The remembered-slow keys of the slow-build tier.
struct SlowTier {
    path: std::path::PathBuf,
    list: Mutex<SlowList>,
    /// Keys read from the file at start.
    loaded: u64,
    /// The cap on workers in slow pre-warm builds.
    cap: AtomicU64,
}

impl SlowTier {
    /// Notes a finished build; a slow one goes on the list. The content key is hashed only for slow builds.
    fn note(&self, def: &PipelineDef, key: Option<DrawKey>, create_ns: u64) {
        if create_ns < warm_mod::SLOW_NS {
            return;
        }
        let r = UsedRec { def: def_key(def), var: key.map(var_of) };
        self.list.lock().unwrap_or_else(|p| p.into_inner()).note(r, create_ns);
    }
}

/// The content key of a definition: a hash of its kind, shaders and state, equal across runs for the same pipeline.
// shortcut: the root signature is not in the key (its id is per run); two definitions that differ only there share a key.
pub(crate) fn def_key(def: &PipelineDef) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"tessera-pipeline-def-v1");
    h.update(&def.kind.to_le_bytes());
    let mut shaders: Vec<&ShaderRef> = def.shaders.iter().collect();
    shaders.sort_by_key(|r| r.stage);
    for r in shaders {
        h.update(&r.stage.to_le_bytes());
        h.update(&r.hash);
    }
    h.update(format!("{:?}", def.state).as_bytes());
    *h.finalize().as_bytes()
}

fn var_of(k: DrawKey) -> VarKey {
    VarKey { colors: k.attachments.colors.map(|f| f.as_raw()), depth: k.attachments.depth.as_raw(), rect_gs: k.rect_gs }
}

fn draw_key_of(v: VarKey) -> DrawKey {
    DrawKey { attachments: AttachKey { colors: v.colors.map(vk::Format::from_raw), depth: vk::Format::from_raw(v.depth) }, rect_gs: v.rect_gs }
}

/// Creates the persistent pipeline cache when the switch is on. Off, or on any failure: no cache and no files.
fn open_warm(dev: &RenderDevice) -> (Option<Warm>, vk::PipelineCache) {
    let off = (None, vk::PipelineCache::null());
    let cfg: WarmConfig = match WarmConfig::from_env(|k| std::env::var(k).ok()) {
        None => return off,
        Some(Err(e)) => {
            eprintln!("{} warm off: {e}", warm_mod::PREFIX);
            return off;
        }
        Some(Ok(c)) => c,
    };
    // SAFETY: reads properties of the physical device the renderer holds.
    let uuid = unsafe { dev.gpu.instance.get_physical_device_properties(dev.gpu.physical) }.pipeline_cache_uuid;
    let cache_path = cfg.dir.join(warm_mod::cache_file_name(&uuid));
    let used_path = warm_mod::used_file(&cfg.dir);
    let mut initial = std::fs::read(&cache_path).unwrap_or_default();
    // The driver checks the header (device, vendor, cache UUID). This only drops a file that cannot be one.
    let header_ok = initial.len() >= 16 && u32::from_le_bytes([initial[0], initial[1], initial[2], initial[3]]) as usize <= initial.len();
    if !header_ok {
        initial.clear();
    }
    let make = |data: &[u8]| {
        let ci = vk::PipelineCacheCreateInfo::default().initial_data(data);
        // SAFETY: `ci` points at `data`, which lives through the call.
        unsafe { dev.dev().create_pipeline_cache(&ci, None) }
    };
    let (cache, loaded) = match make(&initial) {
        Ok(c) => (c, initial.len()),
        Err(e) => {
            eprintln!("{} cache with {} bytes refused ({e}); starting empty", warm_mod::PREFIX, initial.len());
            match make(&[]) {
                Ok(c) => (c, 0),
                Err(e) => {
                    eprintln!("{} vkCreatePipelineCache: {e}; warm off", warm_mod::PREFIX);
                    return off;
                }
            }
        }
    };
    let used = UsedList::load(&used_path);
    let stats = WarmStats::default();
    stats.cache_loaded_bytes.store(loaded as u64, Ordering::Relaxed);
    stats.list_loaded.store(used.loaded, Ordering::Relaxed);
    eprintln!("{} warm on dir={} {}", warm_mod::PREFIX, cfg.dir.display(), stats.line());
    let w = Warm {
        cache_path,
        used_path,
        stats,
        used: Mutex::new(used),
        state: Mutex::new(WarmState::default()),
        started: std::time::Instant::now(),
        last_save_ms: AtomicU64::new(0),
        dirty: AtomicBool::new(false),
        slow: cfg.slow.then(|| {
            let path = warm_mod::slow_file(&cfg.dir);
            let list = SlowList::load(&path);
            SlowTier { path, loaded: list.loaded, list: Mutex::new(list), cap: AtomicU64::new(0) }
        }),
    };
    (Some(w), cache)
}

impl Shared {
    /// Queues a build a draw asked for.
    fn push_hi(&self, job: Job) {
        if let Some(w) = &self.warm
            && (job.1.is_some() || job.0.is_compute())
        {
            w.stats.missed.fetch_add(1, Ordering::Relaxed);
        }
        let mut q = self.queue.lock().unwrap_or_else(|p| p.into_inner());
        q.push_hi(job);
        self.work.notify_one();
    }

    /// A draw needs a slot that pre-warm queued: build it ahead of the other pre-warm jobs.
    fn promote(&self, id: ObjectId, key: Option<DrawKey>) {
        let Some(w) = &self.warm else { return };
        let was = w.state.lock().unwrap_or_else(|p| p.into_inner()).prewarmed.get_mut(&id).is_some_and(|s| s.remove(&key));
        if was {
            self.queue.lock().unwrap_or_else(|p| p.into_inner()).promote(|(d, k)| d.id == id && *k == key);
        }
    }

    /// First use of a built slot: counts a pre-warm hit and adds the pipeline to the used list.
    fn note_ready(&self, id: ObjectId, key: Option<DrawKey>) {
        let Some(w) = &self.warm else { return };
        let (def, hit) = {
            let mut st = w.state.lock().unwrap_or_else(|p| p.into_inner());
            if !st.noted.entry(id).or_default().insert(key) {
                return;
            }
            let Some(def) = st.keys.get(&id).copied() else { return };
            (def, st.prewarmed.get_mut(&id).is_some_and(|s| s.remove(&key)))
        };
        if hit {
            w.stats.hits.fetch_add(1, Ordering::Relaxed);
        }
        w.used.lock().unwrap_or_else(|p| p.into_inner()).record(UsedRec { def, var: key.map(var_of) });
    }

    /// Saves every `SAVE_EVERY_SECS` seconds; one worker wins the slot.
    fn maybe_save_warm(&self) {
        let Some(w) = &self.warm else { return };
        let now = w.started.elapsed().as_millis() as u64;
        let last = w.last_save_ms.load(Ordering::Relaxed);
        if now < last + warm_mod::SAVE_EVERY_SECS * 1000 {
            return;
        }
        if w.last_save_ms.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            self.save_warm();
        }
    }

    /// Writes the used list (new records) and, when a pipeline was made since the last save, the cache.
    fn save_warm(&self) {
        let Some(w) = &self.warm else { return };
        match w.used.lock().unwrap_or_else(|p| p.into_inner()).flush(&w.used_path) {
            Ok(n) => {
                w.stats.list_saved.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(e) => eprintln!("{} used list {}: {e}", warm_mod::PREFIX, w.used_path.display()),
        }
        if w.dirty.swap(false, Ordering::Relaxed) {
            // SAFETY: the cache handle is live until `Pipelines::drop` destroys it after this call.
            match unsafe { self.dev.dev().get_pipeline_cache_data(self.pcache) } {
                Ok(data) => match warm_mod::write_atomic(&w.cache_path, &data) {
                    Ok(()) => w.stats.cache_saved_bytes.store(data.len() as u64, Ordering::Relaxed),
                    Err(e) => eprintln!("{} cache {}: {e}", warm_mod::PREFIX, w.cache_path.display()),
                },
                Err(e) => eprintln!("{} vkGetPipelineCacheData: {e}", warm_mod::PREFIX),
            }
        }
        if let Some(t) = &w.slow {
            match t.list.lock().unwrap_or_else(|p| p.into_inner()).save(&t.path) {
                Ok(_) => {}
                Err(e) => eprintln!("{} slow list {}: {e}", warm_mod::PREFIX, t.path.display()),
            }
            let held = self.queue.lock().unwrap_or_else(|p| p.into_inner()).held_back();
            eprintln!("{}", slow_line(t, held));
        }
        eprintln!("{}", w.stats.line());
    }
}

/// The slow-tier log line: keys loaded at start, keys known now, the worker cap, slow warm builds held back so far.
fn slow_line(t: &SlowTier, held: u64) -> String {
    let known = t.list.lock().unwrap_or_else(|p| p.into_inner()).len();
    format!(
        "{} slow loaded={} known={} cap={} held_back={held}",
        warm_mod::PREFIX,
        t.loaded,
        known,
        t.cap.load(Ordering::Relaxed)
    )
}

/// The pipeline builder: worker threads, a queue and the table of results.
pub struct Pipelines {
    shared: Arc<Shared>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

#[cfg(feature = "dxil-spirv")]
fn backend() -> Box<dyn DxilToSpirv + Send + Sync> {
    Box::new(tessera_shaders::DxilSpirv)
}

#[cfg(not(feature = "dxil-spirv"))]
fn backend() -> Box<dyn DxilToSpirv + Send + Sync> {
    Box::new(tessera_shaders::spirv::Unlinked)
}

impl Pipelines {
    /// Starts `threads` workers. `cache_dir` is where converted shaders are kept (outside the tree).
    pub fn new(dev: Arc<RenderDevice>, store: Arc<ShaderStore>, cache_dir: std::path::PathBuf, threads: usize) -> Pipelines {
        // SAFETY: these queries read properties of the physical device retained by the renderer.
        // create_shared_gpu_with enables supported core features, including geometryShader (device.rs).
        let geometry = unsafe {
            let gpu = &dev.gpu;
            let features = gpu.instance.get_physical_device_features(gpu.physical);
            (features.geometry_shader == vk::TRUE).then(|| {
                (features, gpu.instance.get_physical_device_properties(gpu.physical).limits)
            })
        };
        let (warm, pcache) = open_warm(&dev);
        let mut queue = WarmQueue::default();
        if let Some(t) = warm.as_ref().and_then(|w| w.slow.as_ref()) {
            let cap = warm_mod::slow_cap(threads.max(1));
            queue.slow_cap = cap;
            t.cap.store(cap as u64, Ordering::Relaxed);
            eprintln!("{}", slow_line(t, 0));
        }
        let shared = Arc::new(Shared {
            dev,
            geometry,
            store,
            live_store: std::sync::RwLock::new(HashMap::new()),
            cache: ShaderCache::new(cache_dir),
            backend: backend(),
            memo: Mutex::new(HashMap::new()),
            slots: Mutex::new(HashMap::new()),
            done: Condvar::new(),
            queue: Mutex::new(queue),
            pcache,
            warm,
            work: Condvar::new(),
            defs: Mutex::new(HashMap::new()),
            timings: Mutex::new(Vec::new()),
            failure_reasons: Mutex::new(Default::default()),
            warnings: Mutex::new(Default::default()),
            worker_cpu_ns: AtomicU64::new(0),
            shader_builds: AtomicU64::new(0),
            pipeline_builds: AtomicU64::new(0),
        });
        let workers = (0..threads.max(1))
            .map(|i| {
                let s = shared.clone();
                std::thread::Builder::new().name(format!("tessera-pipeline-{i}")).spawn(move || worker(&s)).expect("spawn a pipeline worker")
            })
            .collect();
        Pipelines { shared, workers }
    }

    /// Adds a shader container that arrived at run time and returns its hash (BLAKE3). A container that is already held is
    /// not stored again.
    pub fn add_shader(&self, bytes: &[u8]) -> [u8; 32] {
        let hash: [u8; 32] = *blake3::hash(bytes).as_bytes();
        if !self.shared.store.contains_key(&hash) {
            let mut m = self.shared.live_store.write().unwrap_or_else(|p| p.into_inner());
            m.entry(hash).or_insert_with(|| Arc::new(bytes.to_vec()));
        }
        hash
    }

    /// Remembers a pipeline definition; nothing is built until a submission needs it ([`Pipelines::need`]).
    pub fn define(&self, def: PipelineDef) {
        self.shared.slots.lock().unwrap_or_else(|p| p.into_inner()).insert((def.id, None), Slot::Defined);
        let warm_def = self.shared.warm.is_some().then(|| def.clone());
        self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).insert(def.id, def);
        if let Some(def) = warm_def {
            self.prewarm(&def);
        }
    }

    /// With pre-warming on: remembers the definition's content key and queues, at low priority, every variant an
    /// earlier run used for a definition with that key.
    fn prewarm(&self, def: &PipelineDef) {
        let Some(w) = &self.shared.warm else { return };
        let key = def_key(def);
        {
            let mut st = w.state.lock().unwrap_or_else(|p| p.into_inner());
            st.keys.insert(def.id, key);
            st.noted.remove(&def.id);
            st.prewarmed.remove(&def.id);
        }
        let variants: Vec<Option<VarKey>> = w.used.lock().unwrap_or_else(|p| p.into_inner()).variants(&key).to_vec();
        let compute = def.is_compute();
        for v in variants {
            let slot_key = match (v, compute) {
                (None, true) => None,
                (Some(v), false) => {
                    if v.rect_gs && !self.uses_rect_gs(crate::primitive::RECT_LIST) {
                        continue;
                    }
                    Some(draw_key_of(v))
                }
                _ => continue,
            };
            {
                let mut slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
                match slots.get(&(def.id, slot_key)) {
                    None | Some(Slot::Defined) => {
                        slots.insert((def.id, slot_key), Slot::Pending);
                    }
                    _ => continue,
                }
            }
            w.state.lock().unwrap_or_else(|p| p.into_inner()).prewarmed.entry(def.id).or_default().insert(slot_key);
            w.stats.queued.fetch_add(1, Ordering::Relaxed);
            let slow = w.slow.as_ref().is_some_and(|t| {
                t.list.lock().unwrap_or_else(|p| p.into_inner()).contains(&UsedRec { def: key, var: v })
            });
            // shortcut: a draw that polls between the slot insert above and this push finds no low-priority job to promote
            // and the job then builds at low priority; it is still built.
            let mut q = self.shared.queue.lock().unwrap_or_else(|p| p.into_inner());
            q.push_lo_slow((def.clone(), slot_key), slow);
            self.shared.work.notify_one();
        }
    }

    /// The pre-warm counters, or `None` when `TESSERA_PIPELINE_WARM` is off.
    pub fn warm_stats(&self) -> Option<&WarmStats> {
        self.shared.warm.as_ref().map(|w| &w.stats)
    }

    /// The `tessera-pipe:` counter line, or `None` when pre-warming is off.
    pub fn warm_line(&self) -> Option<String> {
        self.shared.warm.as_ref().map(|w| w.stats.line())
    }

    /// Queues the build of a defined pipeline that has not been requested yet.
    pub fn need(&self, id: ObjectId) {
        let mut slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(slots.get(&(id, None)), Some(Slot::Defined)) {
            let def = self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).get(&id).cloned();
            if let Some(def) = def {
                slots.insert((id, None), Slot::Pending);
                drop(slots);
                self.shared.push_hi((def, None));
            }
        }
    }

    /// The definition of a pipeline.
    pub fn def(&self, id: ObjectId) -> Option<PipelineDef> {
        self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).get(&id).cloned()
    }

    /// The timings of every build so far.
    pub fn timings(&self) -> Vec<BuildTiming> {
        self.shared.timings.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Findings that did not stop a build (interface mismatches), grouped, with counts.
    pub fn warnings(&self) -> std::collections::BTreeMap<String, u64> {
        self.shared.warnings.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Failed builds grouped by reason.
    pub fn failure_reasons(&self) -> std::collections::BTreeMap<String, u64> {
        self.shared.failure_reasons.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Queues the build of a pipeline.
    pub fn request(&self, def: PipelineDef) {
        self.shared.slots.lock().unwrap_or_else(|p| p.into_inner()).insert((def.id, None), Slot::Pending);
        self.shared.push_hi((def, None));
    }

    /// The built pipeline, waiting for it if it is not ready. Returns `Ok(None)` when the id was never
    /// requested. The second value is the wall nanoseconds waited (0 when it was ready).
    pub fn get(&self, id: ObjectId) -> (Result<Option<Arc<Built>>, String>, u64) {
        self.get_keyed(id, None)
    }

    pub(crate) fn uses_rect_gs(&self, topology: u32) -> bool {
        topology == crate::primitive::RECT_LIST && crate::primitive::enabled() && rect_gs::enabled() && self.shared.geometry.is_some()
    }

    pub(crate) fn draw_key(&self, attachments: AttachKey, topology: u32, indirect: bool) -> DrawKey {
        DrawKey { attachments, rect_gs: indirect && self.uses_rect_gs(topology) }
    }

    /// The pipeline for a draw with the attachments `key`: a graphics pipeline is built (once per key) with exactly those
    /// formats; a compute pipeline ignores the key. Waits like [`Pipelines::get`].
    pub fn get_variant(&self, id: ObjectId, key: AttachKey) -> (Result<Option<Arc<Built>>, String>, u64) {
        self.get_draw_variant(id, DrawKey { attachments: key, rect_gs: false })
    }

    pub(crate) fn get_draw_variant(&self, id: ObjectId, key: DrawKey) -> (Result<Option<Arc<Built>>, String>, u64) {
        let compute = self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).get(&id).map(PipelineDef::is_compute);
        match compute {
            None | Some(true) => self.get_keyed(id, None),
            Some(false) => {
                let def = self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).get(&id).cloned();
                if let Some(def) = def {
                    let mut slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
                    if let std::collections::hash_map::Entry::Vacant(v) = slots.entry((id, Some(key))) {
                        v.insert(Slot::Pending);
                        drop(slots);
                        self.shared.push_hi((def, Some(key)));
                    }
                }
                self.get_keyed(id, Some(key))
            }
        }
    }

    /// Like [`Pipelines::get_variant`] but never waits: a variant that is not built yet is queued and answers
    /// [`Poll::NotReady`].
    pub fn poll_variant(&self, id: ObjectId, key: AttachKey) -> Poll {
        self.poll_draw_variant(id, DrawKey { attachments: key, rect_gs: false })
    }

    pub(crate) fn poll_draw_variant(&self, id: ObjectId, key: DrawKey) -> Poll {
        let compute = self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).get(&id).map(PipelineDef::is_compute);
        let key = match compute {
            None => return Poll::Unknown,
            Some(true) => None,
            Some(false) => Some(key),
        };
        let mut slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
        match slots.get(&(id, key)) {
            Some(Slot::Ready(b)) => {
                let b = b.clone();
                drop(slots);
                self.shared.note_ready(id, key);
                return Poll::Ready(b);
            }
            Some(Slot::Failed(m)) => return Poll::Failed(m.clone()),
            Some(Slot::Pending) => {
                drop(slots);
                self.shared.promote(id, key);
                return Poll::NotReady;
            }
            Some(Slot::Defined) | None => {}
        }
        let def = self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).get(&id).cloned();
        let Some(def) = def else { return Poll::Unknown };
        slots.insert((id, key), Slot::Pending);
        drop(slots);
        self.shared.push_hi((def, key));
        Poll::NotReady
    }

    fn get_keyed(&self, id: ObjectId, key: Option<DrawKey>) -> (Result<Option<Arc<Built>>, String>, u64) {
        let mut slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
        let mut waited = 0u64;
        let mut promoted = false;
        loop {
            match slots.get(&(id, key)) {
                None => return (Ok(None), waited),
                Some(Slot::Ready(b)) => {
                    let b = b.clone();
                    drop(slots);
                    self.shared.note_ready(id, key);
                    return (Ok(Some(b)), waited);
                }
                Some(Slot::Failed(m)) => return (Err(m.clone()), waited),
                Some(Slot::Defined) => {
                    drop(slots);
                    self.need(id);
                    slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
                }
                Some(Slot::Pending) if !promoted => {
                    // A blocked caller needs this build now: move it ahead of the pre-warm jobs, then look again.
                    promoted = true;
                    drop(slots);
                    self.shared.promote(id, key);
                    slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
                }
                Some(Slot::Pending) => {
                    let t = crate::stats::wall_ns();
                    slots = self.shared.done.wait(slots).unwrap_or_else(|p| p.into_inner());
                    waited += crate::stats::wall_ns() - t;
                }
            }
        }
    }

    /// Removes a pipeline whose object was released.
    pub fn forget(&self, id: ObjectId) {
        self.shared.defs.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
        if let Some(w) = &self.shared.warm {
            let mut st = w.state.lock().unwrap_or_else(|p| p.into_inner());
            st.keys.remove(&id);
            st.noted.remove(&id);
            st.prewarmed.remove(&id);
        }
        let mut slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
        let keys: Vec<SlotKey> = slots.keys().filter(|k| k.0 == id).copied().collect();
        for k in keys {
            if let Some(Slot::Ready(b)) = slots.remove(&k) {
                // SAFETY: every submission that used the pipeline has been waited for (the replay waits for
                // each submission before it reads the next record).
                unsafe { self.shared.dev.dev().destroy_pipeline(b.pipeline, None) };
                if b.pipeline != vk::Pipeline::null() {
                    crate::memprobe::pipeline_destroyed();
                }
            }
        }
    }

    /// Waits until nothing is pending (all requested pipelines are ready or failed).
    pub fn wait_all(&self) {
        let mut slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
        while slots.values().any(|s| matches!(s, Slot::Pending)) {
            slots = self.shared.done.wait(slots).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// CPU nanoseconds the workers have used so far, summed.
    pub fn worker_cpu_ns(&self) -> u64 {
        self.shared.worker_cpu_ns.load(Ordering::Relaxed)
    }

    /// How many distinct shaders and how many pipelines the workers have built.
    pub fn builds(&self) -> (u64, u64) {
        (self.shared.shader_builds.load(Ordering::Relaxed), self.shared.pipeline_builds.load(Ordering::Relaxed))
    }

    /// The failure messages of failed pipelines.
    pub fn failures(&self) -> Vec<(ObjectId, String)> {
        let slots = self.shared.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots.iter().filter_map(|(k, s)| if let Slot::Failed(m) = s { Some((k.0, m.clone())) } else { None }).collect()
    }
}

impl Drop for Pipelines {
    fn drop(&mut self) {
        {
            let mut q = self.shared.queue.lock().unwrap_or_else(|p| p.into_inner());
            q.closed = true;
            self.shared.work.notify_all();
        }
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
        let slots = std::mem::take(&mut *self.shared.slots.lock().unwrap_or_else(|p| p.into_inner()));
        for (_, s) in slots {
            if let Slot::Ready(b) = s {
                // SAFETY: the renderer waits for its submissions before it drops this.
                unsafe { self.shared.dev.dev().destroy_pipeline(b.pipeline, None) };
                if b.pipeline != vk::Pipeline::null() {
                    crate::memprobe::pipeline_destroyed();
                }
            }
        }
        self.shared.save_warm();
        if self.shared.pcache != vk::PipelineCache::null() {
            // SAFETY: the workers are joined and every pipeline made from the cache is destroyed.
            unsafe { self.shared.dev.dev().destroy_pipeline_cache(self.shared.pcache, None) };
        }
    }
}

fn worker(s: &Arc<Shared>) {
    loop {
        let ((def, key), slow_job) = {
            let mut q = s.queue.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if let Some(d) = q.pop_capped() {
                    break d;
                }
                if q.closed {
                    return;
                }
                q = s.work.wait(q).unwrap_or_else(|p| p.into_inner());
            }
        };
        let t0 = thread_cpu_ns();
        let id = def.id;
        let mut timing = BuildTiming::default();
        let wall0 = crate::stats::wall_ns();
        let result = build(s, &def, key.as_ref(), &mut timing);
        crate::periodic::add(crate::periodic::M::PipeNs, crate::stats::wall_ns() - wall0);
        crate::periodic::add(crate::periodic::M::PipeN, 1);
        let total = thread_cpu_ns() - t0;
        timing.total_ns = total;
        timing.ok = result.is_ok();
        if let Some(t) = s.warm.as_ref().and_then(|w| w.slow.as_ref()) {
            t.note(&def, key, timing.create_ns);
        }
        if slow_job {
            // A slot of the slow cap is free: wake a worker that may have skipped a held job.
            s.queue.lock().unwrap_or_else(|p| p.into_inner()).slow_done();
            s.work.notify_one();
        }
        s.worker_cpu_ns.fetch_add(total, Ordering::Relaxed);
        s.pipeline_builds.fetch_add(1, Ordering::Relaxed);
        s.timings.lock().unwrap_or_else(|p| p.into_inner()).push(timing);
        let slot = match result {
            Ok(b) => {
                if let Some(w) = &s.warm {
                    w.dirty.store(true, Ordering::Relaxed);
                }
                Slot::Ready(Arc::new(b))
            }
            Err(m) => {
                *s.failure_reasons.lock().unwrap_or_else(|p| p.into_inner()).entry(normalise_reason(&m)).or_default() += 1;
                Slot::Failed(m)
            }
        };
        s.slots.lock().unwrap_or_else(|p| p.into_inner()).insert((id, key), slot);
        s.done.notify_all();
        s.maybe_save_warm();
    }
}

/// A failure message with digit runs replaced by `#`, for grouping.
fn normalise_reason(m: &str) -> String {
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
    out.chars().take(200).collect()
}

fn compile(s: &Shared, hash: &[u8; 32]) -> CompiledResult {
    let cell = {
        let mut memo = s.memo.lock().unwrap_or_else(|p| p.into_inner());
        memo.entry(*hash).or_default().clone()
    };
    cell.get_or_init(|| {
        let live = s.live_store.read().unwrap_or_else(|p| p.into_inner()).get(hash).cloned();
        let bytes = s.store.get(hash).cloned().or(live).ok_or_else(|| "the pipeline names a shader the trace does not hold".to_string())?;
        let bytes = &bytes;
        s.shader_builds.fetch_add(1, Ordering::Relaxed);
        let _timed = crate::periodic::Timed::new(crate::periodic::M::ShaderNs);
        crate::periodic::add(crate::periodic::M::ShaderN, 1);
        let r = if let Some(host) = crate::testkit::synthetic_host_shader(bytes) {
            s.cache.get_or_build_with(bytes, s.backend.as_ref(), |_| Ok(Dxil { shader: host }))
        } else {
            s.cache.get_or_build(bytes, s.backend.as_ref())
        };
        // The index clamp runs after the disk cache: the limit is this run's heap size (`set_heap_slots`, called before
        // the first layout and so before any pipeline), and the cache holds one unclamped module per container.
        // `TESSERA_HEAP_INDEX_CLAMP=0` leaves the module as the cache gave it.
        let heap = s.dev.heap_slots();
        let limits = tessera_shaders::heap_clamp::Limits { resource: heap.saturating_sub(1), sampler: tessera_shaders::Layout::SAMPLER_DESCRIPTORS - 1 };
        r.map(|(c, _)| {
            let kept = Arc::new(tessera_shaders::heap_clamp::apply(&c, tessera_shaders::heap_clamp::enabled(), limits).0);
            crate::memprobe::shader_kept(kept.spirv.words.len() as u64 * 4);
            kept
        })
        .map_err(|e| e.to_string())
    })
    .clone()
}

fn build(s: &Shared, def: &PipelineDef, key: Option<&DrawKey>, timing: &mut BuildTiming) -> Result<Built, String> {
    let t_shaders = thread_cpu_ns();
    let mut by_stage: HashMap<u32, Arc<Compiled>> = HashMap::new();
    for r in &def.shaders {
        by_stage.insert(r.stage, compile(s, &r.hash).map_err(|e| format!("stage {}: {e}", r.stage))?);
    }
    timing.shader_ns = thread_cpu_ns() - t_shaders;
    for unsupported in [subobject::GS, subobject::HS, subobject::DS] {
        if by_stage.contains_key(&unsupported) {
            return Err(format!("shader stage {unsupported} is not built (geometry and tessellation pipelines)"));
        }
    }
    let immediates = by_stage.values().map(|c| c.spirv.usage.immediate_samplers).fold(0u32, |a, b| a | b);
    let imm = 32 - immediates.leading_zeros();
    let layout = s.dev.layout(imm).map_err(|e| e.to_string())?;
    let d = s.dev.dev();
    let compute = def.is_compute();
    let mesh = by_stage.contains_key(&subobject::MS);
    let (group0, group1) = if compute {
        (by_stage.get(&subobject::CS).cloned(), None)
    } else if mesh {
        (by_stage.get(&subobject::MS).cloned(), by_stage.get(&subobject::PS).cloned())
    } else {
        (by_stage.get(&subobject::VS).cloned(), by_stage.get(&subobject::PS).cloned())
    };
    let uses_heap = by_stage.values().any(|c| c.spirv.usage.heap_sets != 0);
    let root_view_slots = by_stage.values().fold(0, |a, c| a | c.spirv.usage.root_view_slots);
    let root_kinds = {
        let mask = |v: &dyn Fn(&Compiled) -> &[u8]| by_stage.values().fold(0u32, |a, c| v(c).iter().fold(a, |a, &i| a | 1u32.checked_shl(u32::from(i)).unwrap_or(0)));
        [mask(&|c| &c.root_cbvs), mask(&|c| &c.root_srvs), mask(&|c| &c.root_uavs)]
    };
    let module = |words: &[u32]| {
        let ci = vk::ShaderModuleCreateInfo::default().code(words);
        // SAFETY: `ci` points at `words`, which live through the call.
        unsafe { d.create_shader_module(&ci, None) }.map_err(|e| format!("vkCreateShaderModule: {e}"))
    };
    let mut modules = Vec::new();
    let mut depth_bounds_dynamic = false;
    let mut vertex_input = false;
    let mut input_report = String::new();
    let t_create = thread_cpu_ns();
    let result: Result<(vk::Pipeline, vk::PipelineBindPoint), String> = (|| {
        if compute {
            let cs = by_stage.get(&subobject::CS).ok_or("a compute pipeline without a compute shader")?;
            let m = module(&cs.spirv.words)?;
            modules.push(m);
            let entry = std::ffi::CString::new(cs.spirv.entry_point.clone()).map_err(|e| e.to_string())?;
            let mut req = vk::PipelineShaderStageRequiredSubgroupSizeCreateInfo::default().required_subgroup_size(cs.spirv.required_wave_size);
            let mut stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(m).name(&entry);
            if cs.spirv.required_wave_size != 0 {
                stage = stage.push_next(&mut req);
            } else if cs.spirv.uses_subgroup_size {
                stage = stage.flags(vk::PipelineShaderStageCreateFlags::ALLOW_VARYING_SUBGROUP_SIZE);
            }
            let ci = vk::ComputePipelineCreateInfo::default().flags(vk::PipelineCreateFlags::DESCRIPTOR_BUFFER_EXT | crate::pipestats::create_flags()).stage(stage).layout(layout.pipeline_layout);
            // SAFETY: `ci` points at live handles and strings.
            let r = unsafe { d.create_compute_pipelines(s.pcache, &[ci], None) }.map_err(|(_, e)| format!("vkCreateComputePipelines: {e}"))?;
            Ok((r[0], vk::PipelineBindPoint::COMPUTE))
        } else {
            // The base build of a graphics pipeline only translates the shaders and checks the stages; the Vulkan pipeline is
            // made per set of attachments (`Pipelines::get_variant`).
            let Some(draw) = key else { return Ok((vk::Pipeline::null(), vk::PipelineBindPoint::GRAPHICS)) };
            let key = &draw.attachments;
            let mut srcs: Vec<(vk::ShaderStageFlags, &Compiled)> = Vec::new();
            if mesh {
                if let Some(a) = by_stage.get(&subobject::AS) {
                    srcs.push((vk::ShaderStageFlags::TASK_EXT, a));
                }
                srcs.push((vk::ShaderStageFlags::MESH_EXT, &by_stage[&subobject::MS]));
            } else {
                srcs.push((vk::ShaderStageFlags::VERTEX, by_stage.get(&subobject::VS).ok_or("a graphics pipeline without a vertex or mesh shader")?));
            }
            if let Some(ps) = by_stage.get(&subobject::PS) {
                srcs.push((vk::ShaderStageFlags::FRAGMENT, ps));
                if let Err(m) = crate::iface::check(&srcs[srcs.len() - 2].1.spirv.words, &ps.spirv.words) {
                    *s.warnings.lock().unwrap_or_else(|p| p.into_inner()).entry(format!("{} to pixel interface: {}", if mesh { "mesh" } else { "vertex" }, normalise_reason(&m))).or_default() += 1;
                }
            }
            let rectangle_shaders = if draw.rect_gs && !mesh {
                let (features, limits) = s.geometry.as_ref().ok_or("rectangle geometry stage requires geometryShader")?;
                let vs = &by_stage[&subobject::VS].spirv;
                let shaders = rect_gs::generate(&vs.words, &vs.entry_point, features, limits)?;
                if shaders.components > limits.max_geometry_output_components
                    || shaders.components.saturating_mul(4) > limits.max_geometry_total_output_components
                {
                    return Err("rectangle geometry stage exceeds the device's output component limit".into());
                }
                Some(shaders)
            } else {
                None
            };
            let mut names = Vec::new();
            let mut stages = Vec::new();
            for (flag, c) in &srcs {
                let words = if *flag == vk::ShaderStageFlags::VERTEX {
                    rectangle_shaders.as_ref().and_then(|rect| rect.vertex.as_deref()).unwrap_or(&c.spirv.words)
                } else {
                    &c.spirv.words
                };
                let m = module(words)?;
                modules.push(m);
                names.push((*flag, m, std::ffi::CString::new(c.spirv.entry_point.clone()).map_err(|e| e.to_string())?));
            }
            if let Some(rect) = rectangle_shaders {
                let m = module(&rect.geometry)?;
                modules.push(m);
                names.insert(1, (vk::ShaderStageFlags::GEOMETRY, m, c"main".to_owned()));
            }
            for (flag, m, n) in &names {
                stages.push(vk::PipelineShaderStageCreateInfo::default().stage(*flag).module(*m).name(n));
            }
            let st = &def.state;
            let has_ps = by_stage.contains_key(&subobject::PS);
            // The title's input layout becomes Vulkan vertex attributes, matched to the vertex shader's stage inputs by semantic name
            // (`TESSERA_NO_VERTEX_INPUT=1` restores the empty state, docs/research/26 section 10). The strides are dynamic state:
            // the title gives them with the vertex buffer views, not with the layout.
            let (vi_bindings, vi_attrs) = if mesh || vertex_input_off() { (Vec::new(), Vec::new()) } else { vertex_input_state(&def.state, by_stage.get(&subobject::VS).map_or(&[][..], |c| &c.spirv.words)) };
            vertex_input = !vi_attrs.is_empty();
            if crate::drawlog::enabled() && !mesh {
                input_report = input_match_report(&def.state, by_stage.get(&subobject::VS).map_or(&[][..], |c| &c.spirv.words));
            }
            let vi = vk::PipelineVertexInputStateCreateInfo::default().vertex_binding_descriptions(&vi_bindings).vertex_attribute_descriptions(&vi_attrs);
            let topo = match (draw.rect_gs, st.topology_type) {
                (false, 1) => vk::PrimitiveTopology::POINT_LIST,
                (false, 2) => vk::PrimitiveTopology::LINE_LIST,
                _ => vk::PrimitiveTopology::TRIANGLE_LIST,
            };
            let ia = vk::PipelineInputAssemblyStateCreateInfo::default().topology(topo);
            let vp = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            // A pipeline with neither a pixel shader nor a depth target draws nothing a viewer can see.
            let has_depth = st.dsv_format != 0 && key.depth != vk::Format::UNDEFINED;
            let discard = !has_ps && !has_depth;
            let rs = vk::PipelineRasterizationStateCreateInfo::default()
                .rasterizer_discard_enable(discard)
                .depth_clamp_enable(!st.depth_clip)
                .polygon_mode(if st.fill_mode == 2 { vk::PolygonMode::LINE } else { vk::PolygonMode::FILL })
                .cull_mode(match st.cull_mode {
                    2 => vk::CullModeFlags::FRONT,
                    3 => vk::CullModeFlags::BACK,
                    _ => vk::CullModeFlags::NONE,
                })
                // D3D12 treats clockwise as front unless told otherwise; the viewport is flipped to match
                // D3D12's orientation, so the winding keeps its meaning.
                .front_face(if st.front_ccw { vk::FrontFace::COUNTER_CLOCKWISE } else { vk::FrontFace::CLOCKWISE })
                .depth_bias_enable(st.depth_bias != 0 || st.slope_bias != 0.0)
                .depth_bias_constant_factor(st.depth_bias as f32)
                .depth_bias_clamp(st.depth_bias_clamp)
                .depth_bias_slope_factor(st.slope_bias)
                .line_width(1.0);
            let msaa = st.multisample_state(pipeline_sample_mask_enabled());
            let sop = |o: u32| match o {
                2 => vk::StencilOp::ZERO,
                3 => vk::StencilOp::REPLACE,
                4 => vk::StencilOp::INCREMENT_AND_CLAMP,
                5 => vk::StencilOp::DECREMENT_AND_CLAMP,
                6 => vk::StencilOp::INVERT,
                7 => vk::StencilOp::INCREMENT_AND_WRAP,
                8 => vk::StencilOp::DECREMENT_AND_WRAP,
                _ => vk::StencilOp::KEEP,
            };
            let face = |f: [u32; 4]| {
                vk::StencilOpState::default()
                    .fail_op(sop(f[0]))
                    .depth_fail_op(sop(f[1]))
                    .pass_op(sop(f[2]))
                    .compare_op(cmp(f[3]))
                    .compare_mask(u32::from(st.stencil_read))
                    .write_mask(u32::from(st.stencil_write))
            };
            // A depth target bound under a pipeline that declares none is not tested or written (D3D12: format UNKNOWN);
            // a declared depth format with no target bound has nothing to test against.
            depth_bounds_dynamic = st.depth_bounds && has_depth;
            let ds = vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(st.depth_enable && has_depth)
                .depth_write_enable(st.depth_write && has_depth)
                .depth_compare_op(cmp(st.depth_func))
                .depth_bounds_test_enable(depth_bounds_dynamic)
                .stencil_test_enable(st.stencil_enable && has_depth)
                .front(face(st.stencil_front))
                .back(face(st.stencil_back));
            // Always 8 colour attachments: `lists.rs` `ensure_rendering` begins rendering with 8 (unused ones null), because a
            // draw's pipeline may declare more targets than the list bound (research/10 measured 3,254 such draws in frame 1) and
            // Vulkan wants the counts equal. A slot the pipeline does not write has format UNDEFINED.
            let n_rt = 8usize;
            let attach: Vec<vk::PipelineColorBlendAttachmentState> = (0..n_rt)
                .map(|i| {
                    let b = if st.independent_blend { st.blend[i] } else { st.blend[0] };
                    // A slot the title's pipeline does not write (format UNKNOWN, or no pixel shader) still has a view bound
                    // under the key's format: its write mask is 0 so the picture in it stays.
                    let writes = has_ps && i < st.num_rt as usize && st.rt_formats[i] != 0;
                    vk::PipelineColorBlendAttachmentState::default()
                        .blend_enable(b.enable)
                        .src_color_blend_factor(factor(b.src))
                        .dst_color_blend_factor(factor(b.dst))
                        .color_blend_op(blend_op(b.op))
                        .src_alpha_blend_factor(factor(b.src_a))
                        .dst_alpha_blend_factor(factor(b.dst_a))
                        .alpha_blend_op(blend_op(b.op_a))
                        .color_write_mask(if writes { vk::ColorComponentFlags::from_raw(u32::from(b.mask) & 0xf) } else { vk::ColorComponentFlags::empty() })
                })
                .collect();
            let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attach);
            let mut dyn_states = vec![vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR, vk::DynamicState::BLEND_CONSTANTS, vk::DynamicState::STENCIL_REFERENCE];
            if !mesh {
                dyn_states.push(vk::DynamicState::PRIMITIVE_TOPOLOGY);
            }
            if vertex_input {
                dyn_states.push(vk::DynamicState::VERTEX_INPUT_BINDING_STRIDE);
            }
            if depth_bounds_dynamic {
                dyn_states.push(vk::DynamicState::DEPTH_BOUNDS);
            }
            let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dyn_states);
            // The formats of the views the draw has bound (UNDEFINED where a slot has none): Vulkan wants them equal to the
            // pipeline's (VUID-vkCmdDraw-dynamicRenderingUnusedAttachments-08910 and -08912; the feature is not enabled).
            let formats: Vec<vk::Format> = key.colors[..n_rt].to_vec();
            let depth_format = key.depth;
            let has_stencil = crate::objects::has_stencil(depth_format);
            let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats).depth_attachment_format(depth_format);
            if has_stencil {
                rendering = rendering.stencil_attachment_format(depth_format);
            }
            let mut ci = vk::GraphicsPipelineCreateInfo::default()
                .flags(vk::PipelineCreateFlags::DESCRIPTOR_BUFFER_EXT | crate::pipestats::create_flags())
                .stages(&stages)
                .viewport_state(&vp)
                .rasterization_state(&rs)
                .multisample_state(&msaa)
                .depth_stencil_state(&ds)
                .color_blend_state(&blend)
                .dynamic_state(&dynamic)
                .layout(layout.pipeline_layout)
                .push_next(&mut rendering);
            if !mesh {
                ci = ci.vertex_input_state(&vi).input_assembly_state(&ia);
            }
            // SAFETY: `ci` points at live state structs, modules and names.
            let r = unsafe { d.create_graphics_pipelines(s.pcache, &[ci], None) }.map_err(|(_, e)| format!("vkCreateGraphicsPipelines: {e}"))?;
            Ok((r[0], vk::PipelineBindPoint::GRAPHICS))
        }
    })();
    timing.create_ns = thread_cpu_ns() - t_create;
    for m in modules {
        // SAFETY: the modules are not needed once pipeline creation has returned.
        unsafe { d.destroy_shader_module(m, None) };
    }
    let (pipeline, bind_point) = result?;
    if pipeline != vk::Pipeline::null() {
        crate::memprobe::pipeline_made();
        crate::pipestats::report(s.dev.pipe_exec.as_ref(), pipeline, def.id.index());
    }
    let mut tables = crate::reach::Tables::default();
    for r in &def.shaders {
        if let Some(t) = s.store.get(&r.hash).and_then(|b| crate::reach::tables_of(b).ok()) {
            for (a, b) in tables.extent.iter_mut().zip(t.extent) {
                *a = (*a).max(b);
            }
            tables.heap_wide |= t.heap_wide;
            for u in t.used {
                if !tables.used.contains(&u) {
                    tables.used.push(u);
                }
            }
        }
    }
    Ok(Built { pipeline, layout, bind_point, group0, group1, uses_heap, root_view_slots, root_kinds, mesh, depth_bounds: depth_bounds_dynamic, sample_count: def.state.sample_count, vertex_input, input_report, tables })
}

fn cmp(f: u32) -> vk::CompareOp {
    match f {
        1 => vk::CompareOp::NEVER,
        3 => vk::CompareOp::EQUAL,
        4 => vk::CompareOp::LESS_OR_EQUAL,
        5 => vk::CompareOp::GREATER,
        6 => vk::CompareOp::NOT_EQUAL,
        7 => vk::CompareOp::GREATER_OR_EQUAL,
        8 => vk::CompareOp::ALWAYS,
        _ => vk::CompareOp::LESS,
    }
}

fn factor(f: u32) -> vk::BlendFactor {
    match f {
        1 => vk::BlendFactor::ZERO,
        3 => vk::BlendFactor::SRC_COLOR,
        4 => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        5 => vk::BlendFactor::SRC_ALPHA,
        6 => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        7 => vk::BlendFactor::DST_ALPHA,
        8 => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
        9 => vk::BlendFactor::DST_COLOR,
        10 => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        11 => vk::BlendFactor::SRC_ALPHA_SATURATE,
        14 => vk::BlendFactor::CONSTANT_COLOR,
        15 => vk::BlendFactor::ONE_MINUS_CONSTANT_COLOR,
        16 => vk::BlendFactor::SRC1_COLOR,
        17 => vk::BlendFactor::ONE_MINUS_SRC1_COLOR,
        18 => vk::BlendFactor::SRC1_ALPHA,
        19 => vk::BlendFactor::ONE_MINUS_SRC1_ALPHA,
        _ => vk::BlendFactor::ONE,
    }
}

fn blend_op(o: u32) -> vk::BlendOp {
    match o {
        2 => vk::BlendOp::SUBTRACT,
        3 => vk::BlendOp::REVERSE_SUBTRACT,
        4 => vk::BlendOp::MIN,
        5 => vk::BlendOp::MAX,
        _ => vk::BlendOp::ADD,
    }
}

/// The stage group of a converted shader: 0 for vertex and compute, 1 for pixel.
pub fn group_of(stage: Stage) -> usize {
    usize::from(stage == Stage::Pixel)
}

/// One decoded input element: semantic name, semantic index, format, input slot, byte offset, slot class.
pub type InputElementRow = (String, u32, u32, u32, u32, u32);

/// Decodes an input layout subobject: a count, then per element seven words and the semantic name padded to 4 bytes. The
/// recorder (`tessera_proto::create::InputElementHeader`) writes the name length first; the live shim wrote it last until the
/// change that made it follow the recorder (`tessera-shim/src/pipelines.rs`, `input_layout`). The recorder's order is tried
/// first, then the old shim's; the order that consumes the data exactly wins.
///
/// // shortcut: a layout that parses in both orders is read as the recorder's. A layout of the old shim's that also parses as the
/// recorder's would need its semantic index to equal the name length and the name bytes to be printable; none was seen.
pub fn decode_input_layout(d: &[u8]) -> Option<Vec<InputElementRow>> {
    let u = |at: usize| d.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let n = u(0)? as usize;
    for old_shim in [false, true] {
        let mut out = Vec::new();
        let mut at = 4;
        let mut ok = n <= 64;
        for _ in 0..if ok { n } else { 0 } {
            let w: Option<Vec<u32>> = (0..7).map(|i| u(at + 4 * i)).collect();
            let Some(w) = w else {
                ok = false;
                break;
            };
            let (name_len, sem, fmt, slot, off, class) = if old_shim { (w[6], w[0], w[1], w[2], w[3], w[4]) } else { (w[0], w[1], w[2], w[3], w[4], w[5]) };
            let Some(name) = d.get(at + 28..at + 28 + name_len as usize).filter(|b| b.iter().all(|c| c.is_ascii_graphic())) else {
                ok = false;
                break;
            };
            out.push((String::from_utf8_lossy(name).into_owned(), sem, fmt, slot, off, class));
            at += 28 + (name_len as usize).next_multiple_of(4);
        }
        if ok && at == d.len() {
            return Some(out);
        }
    }
    None
}

fn vertex_input_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("TESSERA_NO_VERTEX_INPUT").is_some_and(|v| v != "0"))
}

/// The stage inputs of a vertex shader that are not built-ins: (name, location, component type is float). Read from the
/// SPIR-V words (OpName, OpDecorate Location / BuiltIn, OpVariable with storage class Input, and the pointee's type).
pub fn spirv_stage_inputs(words: &[u32]) -> Vec<(String, u32, bool)> {
    use std::collections::{HashMap, HashSet};
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut loc: HashMap<u32, u32> = HashMap::new();
    let mut builtin: HashSet<u32> = HashSet::new();
    let mut floats: HashSet<u32> = HashSet::new();
    let mut vectors: HashMap<u32, u32> = HashMap::new();
    let mut ptr_input: HashMap<u32, u32> = HashMap::new();
    let mut vars: Vec<(u32, u32)> = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let n = (words[i] >> 16) as usize;
        let op = words[i] & 0xffff;
        if n == 0 || i + n > words.len() {
            break;
        }
        let w = &words[i..i + n];
        match op {
            5 if n >= 3 => {
                let bytes: Vec<u8> = w[2..].iter().flat_map(|x| x.to_le_bytes()).take_while(|&b| b != 0).collect();
                names.insert(w[1], String::from_utf8_lossy(&bytes).into_owned());
            }
            71 if n >= 4 && w[2] == 30 => {
                loc.insert(w[1], w[3]);
            }
            71 if n >= 4 && w[2] == 11 => {
                builtin.insert(w[1]);
            }
            22 => {
                floats.insert(w[1]);
            }
            23 if n >= 4 => {
                vectors.insert(w[1], w[2]);
            }
            32 if n >= 4 && w[2] == 1 => {
                ptr_input.insert(w[1], w[3]);
            }
            59 if n >= 4 && w[3] == 1 => vars.push((w[1], w[2])),
            _ => {}
        }
        i += n;
    }
    let mut out = Vec::new();
    for (ptr_ty, id) in vars {
        if builtin.contains(&id) {
            continue;
        }
        let (Some(&l), Some(name)) = (loc.get(&id), names.get(&id)) else { continue };
        let pointee = ptr_input.get(&ptr_ty).copied().unwrap_or(0);
        let scalar = vectors.get(&pointee).copied().unwrap_or(pointee);
        out.push((name.clone(), l, floats.contains(&scalar)));
    }
    out.sort_by_key(|o| o.1);
    out
}

/// The input layout against the vertex shader's stage inputs, as one text for the draw log: each element (semantic and index,
/// format, offset, slot, class) with the location it matched or "none", then every stage input (name, location, float).
fn input_match_report(st: &GraphicsState, vs_words: &[u32]) -> String {
    let inputs = spirv_stage_inputs(vs_words);
    let els: Vec<String> = st
        .input_elements
        .iter()
        .map(|(name, index, fmt, slot, off, class)| {
            let want = if *index == 0 { name.clone() } else { format!("{name}_{index}") };
            let m = inputs.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(&want)).map_or("none".to_string(), |(_, l, _)| format!("loc {l}"));
            format!("{name}{index} fmt {fmt} off {} slot {slot} {} -> {m}", if *off == u32::MAX { "append".to_string() } else { off.to_string() }, if *class == 0 { "vertex" } else { "instance" })
        })
        .collect();
    let ins: Vec<String> = inputs.iter().map(|(n, l, f)| format!("{n} loc {l}{}", if *f { "" } else { " int" })).collect();
    format!("elements [{}] stage inputs [{}]", els.join("; "), ins.join("; "))
}

/// Bytes of one texel of the vertex formats the title uses; 0 when not known.
pub(crate) fn vertex_format_bytes(f: vk::Format) -> u32 {
    use vk::Format as F;
    match f {
        F::R32G32B32A32_SFLOAT | F::R32G32B32A32_UINT | F::R32G32B32A32_SINT => 16,
        F::R32G32B32_SFLOAT | F::R32G32B32_UINT | F::R32G32B32_SINT => 12,
        F::R32G32_SFLOAT | F::R32G32_UINT | F::R32G32_SINT | F::R16G16B16A16_SFLOAT | F::R16G16B16A16_UNORM | F::R16G16B16A16_SNORM | F::R16G16B16A16_UINT | F::R16G16B16A16_SINT => 8,
        F::R32_SFLOAT | F::R32_UINT | F::R32_SINT | F::R16G16_SFLOAT | F::R16G16_UNORM | F::R16G16_SNORM | F::R16G16_UINT | F::R16G16_SINT | F::R8G8B8A8_UNORM | F::R8G8B8A8_SNORM | F::R8G8B8A8_UINT | F::R8G8B8A8_SINT | F::R8G8B8A8_SRGB | F::A2B10G10R10_UNORM_PACK32 | F::A2B10G10R10_UINT_PACK32 | F::B10G11R11_UFLOAT_PACK32 => 4,
        F::R16_SFLOAT | F::R16_UNORM | F::R16_SNORM | F::R16_UINT | F::R16_SINT | F::R8G8_UNORM | F::R8G8_SNORM | F::R8G8_UINT | F::R8G8_SINT => 2,
        F::R8_UNORM | F::R8_SNORM | F::R8_UINT | F::R8_SINT => 1,
        _ => 0,
    }
}

/// The Vulkan vertex input state of a title input layout against a vertex shader. An element is matched to the stage input named
/// `SEMANTIC` (index 0) or `SEMANTIC_n` (index n), case blind; elements without such an input are left out.
///
/// // shortcut: a UINT or SINT element read by a float stage input is given the matching SCALED format (D3D12 converts the integer
/// to float; Vulkan has no such conversion between an integer attribute and a float input). A SNORM or UNORM element read as
/// an integer is not handled. The binding strides are 0 here and set dynamically from the title's views.
fn vertex_input_state(st: &GraphicsState, vs_words: &[u32]) -> (Vec<vk::VertexInputBindingDescription>, Vec<vk::VertexInputAttributeDescription>) {
    use vk::Format as F;
    let inputs = spirv_stage_inputs(vs_words);
    let mut bindings: Vec<vk::VertexInputBindingDescription> = Vec::new();
    let mut attrs = Vec::new();
    let mut next_off: HashMap<u32, u32> = HashMap::new();
    for (name, index, fmt, slot, off, class) in &st.input_elements {
        let Some(mut f) = crate::objects::vk_format_for(*fmt, false) else { continue };
        let size = vertex_format_bytes(f);
        let at = if *off == u32::MAX { *next_off.get(slot).unwrap_or(&0) } else { *off };
        next_off.insert(*slot, at + size);
        let want = if *index == 0 { name.clone() } else { format!("{name}_{index}") };
        let Some(&(_, location, is_float)) = inputs.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(&want)) else { continue };
        if is_float {
            f = match f {
                F::R8G8B8A8_UINT => F::R8G8B8A8_USCALED,
                F::R8G8B8A8_SINT => F::R8G8B8A8_SSCALED,
                F::R16G16_UINT => F::R16G16_USCALED,
                F::R16G16_SINT => F::R16G16_SSCALED,
                F::R16G16B16A16_UINT => F::R16G16B16A16_USCALED,
                F::R16G16B16A16_SINT => F::R16G16B16A16_SSCALED,
                F::R8G8_UINT => F::R8G8_USCALED,
                F::R8G8_SINT => F::R8G8_SSCALED,
                F::R8_UINT => F::R8_USCALED,
                F::R8_SINT => F::R8_SSCALED,
                F::R16_UINT => F::R16_USCALED,
                F::R16_SINT => F::R16_SSCALED,
                other => other,
            };
        }
        if !bindings.iter().any(|b| b.binding == *slot) {
            bindings.push(vk::VertexInputBindingDescription::default().binding(*slot).stride(0).input_rate(if *class == 0 { vk::VertexInputRate::VERTEX } else { vk::VertexInputRate::INSTANCE }));
        }
        attrs.push(vk::VertexInputAttributeDescription::default().location(location).binding(*slot).format(f).offset(at));
    }
    (bindings, attrs)
}

#[cfg(test)]
mod sample_mask_tests {
    use super::*;
    use tessera_proto::calls::Call;
    use tessera_proto::create::{PIPELINE_STREAM, Subobject, Subobjects};
    use tessera_proto::pack::{ArgWriter, Blob, Items};

    #[test]
    fn sample_mask_decodes_one_little_endian_word() {
        // The recorder and shim both strip the stream tag and store exactly a four-byte payload.
        // recorder/victory-recorder.patch:1026 and tessera-shim/src/pipelines.rs:438.
        for (payload, expected) in [
            (&[0xa9, 0x45, 0x23, 0x01][..], 0x0123_45a9),
            (&[0xa9, 0x45, 0x23][..], u32::MAX),
        ] {
            let subobjects = [Subobject {
                kind: subobject::SAMPLE_MASK,
                data: Blob::Typed(payload),
            }];
            let call = CreatePipeline {
                kind: PIPELINE_STREAM,
                root_signature: ObjectId::NULL,
                shaders: Items::Typed(&[]),
                subobjects: Subobjects::Typed(&subobjects),
            };
            let mut words = [0; 16];
            let mut writer = ArgWriter::new(&mut words);
            call.encode(&mut writer).unwrap();
            let len = writer.finish();
            let read = CreatePipeline::decode(&words[..len]).unwrap();
            for call in [call, read] {
                let parsed = GraphicsState::parse(&call);
                assert_eq!(parsed.sample_mask, expected);
                assert_eq!(parsed.ignored_kinds.contains(&subobject::SAMPLE_MASK), payload.len() < 4);
            }
        }
    }

    #[test]
    fn vulkan_pipeline_applies_static_mask_when_enabled() {
        assert_eq!(GraphicsState::default().sample_mask, u32::MAX);
        let state = GraphicsState { sample_count: 4, sample_mask: 0b0101, ..Default::default() };
        let masked = state.multisample_state(true);
        assert!(masked.rasterization_samples == vk::SampleCountFlags::TYPE_4);
        assert_eq!(masked.p_sample_mask, std::ptr::from_ref(&state.sample_mask));
        assert!(state.multisample_state(false).p_sample_mask.is_null());
    }
}

#[cfg(test)]
mod vertex_input_tests {
    use super::*;

    fn ins(op: u32, args: &[u32]) -> Vec<u32> {
        let mut v = vec![(args.len() as u32 + 1) << 16 | op];
        v.extend_from_slice(args);
        v
    }

    fn name(id: u32, s: &str) -> Vec<u32> {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        while !b.len().is_multiple_of(4) {
            b.push(0);
        }
        let mut a = vec![id];
        a.extend(b.chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])));
        ins(5, &a)
    }

    /// A vertex shader's declarations: float4 COLOR at location 0, uint4 COLOR_1 at location 1, a vertex index built-in.
    fn module() -> Vec<u32> {
        let mut w = vec![0x0723_0203, 0x0001_0600, 0, 20, 0];
        w.extend(name(8, "COLOR"));
        w.extend(name(9, "COLOR_1"));
        w.extend(name(10, "SV_VertexID"));
        w.extend(ins(71, &[8, 30, 0]));
        w.extend(ins(71, &[9, 30, 1]));
        w.extend(ins(71, &[10, 11, 42]));
        w.extend(ins(22, &[1, 32]));
        w.extend(ins(21, &[2, 32, 0]));
        w.extend(ins(23, &[3, 1, 4]));
        w.extend(ins(23, &[4, 2, 4]));
        w.extend(ins(32, &[5, 1, 3]));
        w.extend(ins(32, &[6, 1, 4]));
        w.extend(ins(32, &[7, 1, 2]));
        w.extend(ins(59, &[5, 8, 1]));
        w.extend(ins(59, &[6, 9, 1]));
        w.extend(ins(59, &[7, 10, 1]));
        w
    }

    #[test]
    fn stage_inputs_skip_built_ins_and_know_the_component_type() {
        assert_eq!(spirv_stage_inputs(&module()), vec![("COLOR".to_string(), 0, true), ("COLOR_1".to_string(), 1, false)]);
    }

    #[test]
    fn elements_are_matched_by_semantic_and_index() {
        let st = GraphicsState { input_elements: vec![("COLOR".into(), 0, 28, 0, 0, 0), ("COLOR".into(), 1, 30, 0, u32::MAX, 0), ("NORMAL".into(), 0, 16, 1, 0, 1)], ..Default::default() };
        let (b, a) = vertex_input_state(&st, &module());
        assert_eq!(b.len(), 1, "NORMAL has no stage input, so slot 1 is not bound");
        assert_eq!(a.len(), 2);
        assert_eq!((a[0].location, a[0].offset, a[0].format.as_raw()), (0, 0, vk::Format::R8G8B8A8_UNORM.as_raw()));
        assert_eq!((a[1].location, a[1].offset, a[1].format.as_raw()), (1, 4, vk::Format::R8G8B8A8_UINT.as_raw()));
    }

    /// The bytes the recorder writes for an input layout, and the order the live shim wrote before it followed the recorder.
    fn layout_bytes(old_shim: bool, els: &[(&str, u32, u32, u32, u32, u32, u32)]) -> Vec<u8> {
        let mut d = (els.len() as u32).to_le_bytes().to_vec();
        for (name, sem, fmt, slot, off, class, step) in els {
            let w = if old_shim { [*sem, *fmt, *slot, *off, *class, *step, name.len() as u32] } else { [name.len() as u32, *sem, *fmt, *slot, *off, *class, *step] };
            for x in w {
                d.extend_from_slice(&x.to_le_bytes());
            }
            d.extend_from_slice(name.as_bytes());
            d.resize(d.len().next_multiple_of(4), 0);
        }
        d
    }

    #[test]
    fn input_layout_reads_both_word_orders() {
        let els = [("POSITION", 0, 16, 0, 0, 0, 0), ("COLOR", 1, 28, 0, u32::MAX, 0, 0), ("TEXCOORD", 0, 2, 1, 8, 1, 1)];
        let want: Vec<InputElementRow> = vec![("POSITION".into(), 0, 16, 0, 0, 0), ("COLOR".into(), 1, 28, 0, u32::MAX, 0), ("TEXCOORD".into(), 0, 2, 1, 8, 1)];
        assert_eq!(decode_input_layout(&layout_bytes(false, &els)), Some(want.clone()));
        assert_eq!(decode_input_layout(&layout_bytes(true, &els)), Some(want));
        // One element, a 24-byte-stride vertex (the shape the live run logged): both orders give the same row.
        let one = [("POSITION", 0, 6, 0, 0, 0, 0)];
        assert_eq!(decode_input_layout(&layout_bytes(true, &one)), decode_input_layout(&layout_bytes(false, &one)));
        assert_eq!(decode_input_layout(&layout_bytes(true, &one)).map(|v| v.len()), Some(1));
        assert_eq!(decode_input_layout(&0u32.to_le_bytes()), Some(Vec::new()));
        assert_eq!(decode_input_layout(&[1, 0, 0, 0, 9]), None);
    }

    #[test]
    fn report_names_matches() {
        let st = GraphicsState { input_elements: vec![("COLOR".into(), 0, 28, 0, 0, 0), ("NORMAL".into(), 0, 16, 1, 0, 1)], ..Default::default() };
        let r = input_match_report(&st, &module());
        assert!(r.contains("COLOR0 fmt 28 off 0 slot 0 vertex -> loc 0"), "{r}");
        assert!(r.contains("NORMAL0 fmt 16 off 0 slot 1 instance -> none"), "{r}");
        assert!(r.contains("COLOR_1 loc 1 int"), "{r}");
    }
}
