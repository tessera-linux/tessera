//! The replay driver (architecture section 7, roadmap M3): rebuilds the pool from a trace and plays its
//! timeline through the renderer, frame by frame.
//!
//! Order of work:
//!
//! 1. Open the trace (directory and shader containers).
//! 2. Read the timeline's memory records once to find the title's address range and how many pool
//!    pages the trace allocates.
//! 3. Reserve the range ([`crate::world::AddrSpace`]), make the shared device, the pool with its sparse
//!    mirror, and the renderer.
//! 4. Walk the timeline: memory records change the pool, `MemSync` applies the page data of its epoch,
//!    creation and view records fill the object table, `Execute` submits, `Present` ends a frame.
//!
//! Frame 0 is everything before the first `Present` (object creation, the snapshot, pipeline builds);
//! it is reported like the others.

use crate::RenderError;
use crate::device::{RenderDevice, create_shared_gpu};
use crate::stats::{FrameReport, Image, StageTimes, StatsSnapshot, thread_cpu_ns, wall_ns};
use crate::submit::{FrameAcc, Engine};
use crate::tracefile::TraceFile;
use crate::world::{MemoryStats, PoolPlan, World};
use std::path::{Path, PathBuf};
use tessera_shaders::Layout;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tessera_proto::any::AnyCall;
use tessera_proto::memory::ReserveKind;
use tessera_proto::record::OpClass;
use tessera_proto::trace::TraceHeader;
use tessera_proto::{ObjectId, Opcode, PAGE_SIZE, PageClass, RecordReader};

/// What a replay is asked to do.
#[derive(Clone, Debug)]
pub struct ReplayOptions {
    /// Read back the presented image of every frame.
    pub images: bool,
    /// Where converted shaders are kept. `None` uses `TESSERA_DATA_DIR/shaders`, then the system
    /// temporary directory.
    pub data_dir: Option<PathBuf>,
    /// Busy threads to run beside the replay (each about one CPU-second per second).
    pub load: u32,
    /// The pool class every page is allocated in.
    pub class: PageClass,
    /// Skip the attempt at the title's own addresses and use an offset (tests and measurements).
    pub force_addr_offset: bool,
    /// Pipeline build threads.
    pub pipeline_threads: usize,
    /// Stop after this many frames (after frame 0).
    pub max_frames: Option<u32>,
    /// Gibibytes of class S pool memory the pool may hand out (pool memory is committed as pages are used).
    pub pool_s_gib: f64,
    /// Gibibytes of class V pool memory; used only with `class` V, where pages the renderer reads on the
    /// CPU (descriptor heaps, texture memory) stay in S and the rest go to V.
    pub pool_v_gib: f64,
    /// Write every render target and depth target that was drawn to, as PNG, into this folder after the
    /// last submission.
    pub dump_targets: Option<PathBuf>,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        ReplayOptions { images: false, data_dir: None, load: 0, class: PageClass::S, force_addr_offset: false, pipeline_threads: 4, max_frames: None, pool_s_gib: 4.5, pool_v_gib: 3.0, dump_targets: None }
    }
}

/// How the title's address range was obtained.
#[derive(Clone, Copy, Debug)]
pub struct AddressReport {
    /// First title address of the range.
    pub title_base: u64,
    /// Bytes.
    pub span: u64,
    /// True when the title's own addresses were reserved.
    pub exact: bool,
    /// Process address of `title_base`.
    pub host_base: u64,
}

/// Everything a replay measured.
pub struct RunReport {
    /// Frame 0 and then one entry per `Present`.
    pub frames: Vec<FrameReport>,
    /// The device.
    pub device_name: String,
    /// The address range.
    pub address: AddressReport,
    /// What the memory records did.
    pub memory: MemoryStats,
    /// Failed pipelines and failed resources, with reasons.
    pub failures: Vec<String>,
    /// Why draws were dropped (the first few reasons).
    pub drop_reasons: Vec<String>,
    /// Shaders and pipelines the workers built.
    pub builds: (u64, u64),
    /// Queue records counted and not executed (signals, waits, page mapping notes).
    pub queue_records_ignored: u64,
    /// Wall seconds from opening the trace to the last frame.
    pub wall_s: f64,
    /// Wall nanoseconds to make the device, the pool and the renderer.
    pub setup_ns: u64,
    /// The worker CPU nanoseconds spent in all, whether or not inside a frame.
    pub worker_cpu_total_ns: u64,
    /// MemAvailable from /proc/meminfo (KiB) at stages of the run.
    pub mem: Vec<(&'static str, u64)>,
    /// Wall nanoseconds to make the pool, the sparse mirror and the address ranges.
    pub world_ns: u64,
    /// Wall nanoseconds in the memory records before the snapshot, the snapshot's planning pass and its
    /// application, and all later memory work.
    pub memory_phases_ns: [u64; 3],
    /// Pages with a pool page, and slots shown, at the end.
    pub shown: (u64, u64),
    /// Pool pages handed out by class (S, V) at the end.
    pub pool_pages: [u64; 2],
    /// The mirror's counters at the end.
    pub mirror: tessera_pool::MirrorStats,
    /// Submissions in order.
    pub submissions: Vec<SubmissionReport>,
    /// Render and depth targets written to disk, with their dimensions.
    pub targets_written: Vec<String>,
    /// The texture path's counters by format.
    pub textures: crate::textures::TextureStats,
    /// Every pipeline build's timing.
    pub pipeline_timings: Vec<crate::pipelines::BuildTiming>,
    /// Failed pipeline builds by reason.
    pub pipeline_failures: std::collections::BTreeMap<String, u64>,
    /// Interface findings of pipeline builds.
    pub pipeline_warnings: std::collections::BTreeMap<String, u64>,
    /// Pipelines the trace defined.
    pub pipelines_defined: u64,
    /// Failures to make host objects, by reason.
    pub object_failures: std::collections::BTreeMap<String, u64>,
    /// Images made and their bytes (as the driver asked for them).
    pub images: (u64, u64),
    /// Targets that were drawn to.
    pub targets_drawn: u64,
    /// The pool's sparse mirror and page counters for the whole run.
    pub mirror_calls: u64,
}

/// What the renderer measured for one `Execute`.
#[derive(Clone, Debug, Default)]
pub struct SubmissionReport {
    /// Recordings run.
    pub recordings: u32,
    /// Draw-class and dispatch-class records.
    pub draws: u64,
    /// Of them that reached the GPU.
    pub issued: u64,
    /// GPU nanoseconds from the first title draw or dispatch to the submission's end stamp.
    pub gpu_title_ns: u64,
    /// GPU nanoseconds of the whole submission: end stamp minus start stamp.
    pub gpu_total_ns: u64,
    /// The submission's start stamp on the GPU clock, nanoseconds (timestamp period applied).
    pub start_ns: u64,
    /// The submission's end stamp, same clock.
    pub end_ns: u64,
    /// The first-draw stamp was read and lies between the start and end stamps (`gpu_title_ns` is valid).
    pub abs_valid: bool,
    /// The start and end stamps were both read.
    pub total_valid: bool,
    /// Wall nanoseconds from `vkQueueSubmit` returning to the fence signalling.
    pub wait_ns: u64,
    /// CPU nanoseconds of the replay thread for this submission: translate, descriptors, textures, submit.
    pub cpu_ns: u64,
    /// List records in the submission.
    pub records: u64,
    /// Lazy sparse binds queued by this submission and the nanoseconds the flush took.
    pub binds: u64,
    /// Wall nanoseconds of the bind flush.
    pub bind_ns: u64,
    /// Timed segments (`TESSERA_GPU_BREAKDOWN`).
    pub segments: Vec<crate::breakdown::SegReport>,
    /// Barriers the breakdown mode added (two a segment).
    pub bd_barriers: u64,
    /// Segments not timed because the query pool was full.
    pub seg_overflow: u64,
    /// The GPU work was left out (`TESSERA_SKIP_SUBMISSION`).
    pub skipped: bool,
    /// GPU nanoseconds of each extra run of the same command buffers, one fence each (`TESSERA_REPEAT_FRAME`).
    pub repeat_ns: Vec<u64>,
    /// GPU nanoseconds of `chain_k` runs in one queue submission, and how many.
    pub chain_ns: u64,
    /// Runs in the chained submission.
    pub chain_k: u32,
    /// Clamp records emptied for the budget in the chained submission (the budget is not cleared between its runs).
    pub chain_budget_emptied: u32,
}

/// MemAvailable in KiB.
pub fn mem_available_kib() -> u64 {
    std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| t.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1)?.parse().ok())).unwrap_or(0)
}

/// Plays traces.
pub struct Replayer;

struct Burner {
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<u64>>,
}

impl Burner {
    fn start(n: u32) -> Burner {
        let stop = Arc::new(AtomicBool::new(false));
        let threads = (0..n)
            .map(|_| {
                let s = stop.clone();
                std::thread::spawn(move || {
                    let mut x = 0x9e37_79b9_7f4a_7c15u64;
                    while !s.load(Ordering::Relaxed) {
                        for _ in 0..4096 {
                            x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407));
                        }
                    }
                    x
                })
            })
            .collect();
        Burner { stop, threads }
    }
}

impl Drop for Burner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

pub(crate) struct Scan {
    pub(crate) min: u64,
    pub(crate) max: u64,
    /// Title ranges the renderer reads on the CPU: descriptor heaps and texture memory.
    pub(crate) cpu_ranges: Vec<(u64, u64)>,
    /// Slots of the largest shader-visible view heap the trace creates (0 when there is none).
    pub(crate) max_view_heap_slots: u32,
}

pub(crate) fn prescan(file: &mut TraceFile) -> Result<Scan, RenderError> {
    let mut s = Scan { min: u64::MAX, max: 0, cpu_ranges: Vec::new(), max_view_heap_slots: 0 };
    fn note(s: &mut Scan, a: u64, len: u64) {
        s.min = s.min.min(a);
        s.max = s.max.max(a + len);
    }
    for ti in file.timeline.clone() {
        let payload = file.read(ti)?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
        for rec in RecordReader::new(&words) {
            let rec = rec.map_err(|e| RenderError::Trace(e.to_string()))?;
            if !matches!(rec.opcode.class(), OpClass::Memory | OpClass::Object) {
                continue;
            }
            let Some(c) = AnyCall::decode(rec.opcode, rec.args) else { return Err(RenderError::Trace(format!("a {:?} record does not fit its layout", rec.opcode))) };
            match c {
                AnyCall::CreateDescriptorHeap(h) if h.start != 0 => {
                    if h.kind == 0 && h.flags & 1 != 0 {
                        s.max_view_heap_slots = s.max_view_heap_slots.max(h.count);
                    }
                    s.cpu_ranges.push((h.start, u64::from(h.count) * u64::from(h.slot_bytes)));
                }
                AnyCall::CreateResource(r) if r.dimension >= 2 && r.address != 0 => s.cpu_ranges.push((r.address, r.size.max(1))),
                AnyCall::Reserve(r) => note(&mut s, r.address, r.size),
                AnyCall::MapPages(m) => note(&mut s, m.address, m.pages.len() as u64 * PAGE_SIZE),
                AnyCall::MapScatter(m) => {
                    for e in m.entries.iter() {
                        note(&mut s, e.address, PAGE_SIZE);
                    }
                }
                AnyCall::MapAlias(a) => note(&mut s, a.to, a.len),
                AnyCall::UnmapPages(u) => note(&mut s, u.address, u64::from(u.count) * PAGE_SIZE),
                _ => {}
            }
        }
    }
    Ok(s)
}

fn cache_dir(opts: &ReplayOptions) -> PathBuf {
    if let Some(d) = &opts.data_dir {
        return d.join("shaders");
    }
    if let Some(d) = std::env::var_os("TESSERA_DATA_DIR") {
        return Path::new(&d).join("shaders");
    }
    std::env::temp_dir().join("tessera-shaders")
}

impl Replayer {
    /// Plays the trace at `path`.
    pub fn run(path: &Path, opts: &ReplayOptions) -> Result<RunReport, RenderError> {
        let t_start = wall_ns();
        let mut mem: Vec<(&'static str, u64)> = vec![("at start", mem_available_kib())];
        let mut file = TraceFile::open(path)?;
        if let Some(d) = &file.damaged {
            eprintln!("tessera-replay: {}: {d}; replaying the chunks before it", path.display());
        }
        let _: &TraceHeader = &file.header;
        let scan = prescan(&mut file)?;
        if scan.max == 0 {
            return Err(RenderError::Trace("the trace maps no memory".into()));
        }
        let base = scan.min & !(PAGE_SIZE - 1);
        let span = (scan.max - base).next_multiple_of(PAGE_SIZE);
        if span > (8 << 40) {
            return Err(RenderError::Memory(format!("the title's mapped range is {span:#x} bytes wide; the mirror takes at most 8 TiB (a single range is the shortcut)")));
        }
        let gpu = create_shared_gpu()?;
        let device_name = gpu.device_name.clone();
        let dev = Arc::new(RenderDevice::new(gpu.clone()));
        // The set layouts' heap arrays cover the title's largest shader-visible view heap (the trace says
        // how large it is; nothing is hard-coded). A heap below the default keeps the default.
        // One slot more than the title's largest heap: the last slot is never written and serves as the null view of
        // the translator's memory copies (`Other(0x100)`, `lists.rs` `push`).
        dev.set_heap_slots(scan.max_view_heap_slots.max(Layout::HEAP_DESCRIPTORS) + 1)?;
        let gib = |g: f64| (g * (1u64 << 30) as f64) as u64 / PAGE_SIZE * PAGE_SIZE;
        let plan = match opts.class {
            PageClass::S => PoolPlan { s_bytes: gib(opts.pool_s_gib), v_bytes: 0 },
            PageClass::V => PoolPlan { s_bytes: gib(opts.pool_s_gib), v_bytes: gib(opts.pool_v_gib) },
        };
        mem.push(("before the pool", mem_available_kib()));
        let t_world = wall_ns();
        let world = World::new(gpu, plan, base, span, opts.force_addr_offset)?;
        world.set_cpu_read_ranges(&scan.cpu_ranges);
        let world_ns = wall_ns() - t_world;
        mem.push(("after the pool and the mirror are made", mem_available_kib()));
        let address = AddressReport { title_base: world.space.title_base, span: world.space.span, exact: world.space.exact, host_base: world.space.host_base };
        let mut r = Engine::new(dev, world, file.shaders.clone(), cache_dir(opts), opts.pipeline_threads)?;
        let setup_ns = wall_ns() - t_start;
        let _burner = (opts.load > 0).then(|| Burner::start(opts.load));

        let mut frames: Vec<FrameReport> = Vec::new();
        let mut acc = FrameAcc::default();
        let mut frame_index = 0u32;
        let mut frame_wall = wall_ns();
        let mut worker_mark = r.pipelines.worker_cpu_ns();
        let mut drop_reasons: Vec<String> = Vec::new();
        let mut queue_ignored = 0u64;
        let mut done = false;
        let mut snapshot_done = false;
        let mut memory_phases_ns = [0u64; 3];
        let mut submissions: Vec<SubmissionReport> = Vec::new();

        // `TESSERA_FLOW_MEASURE=1`: a `content` line for every target drawn to, at each present. `TESSERA_FLOW_WATCH=0x2,0x1332`: a line
        // for each named resource (index, hex) after every submission (`docs/research/26`).
        let measure = std::env::var_os("TESSERA_FLOW_MEASURE").is_some_and(|v| v != "0");
        let watch: Option<Vec<ObjectId>> = std::env::var("TESSERA_FLOW_WATCH").ok().map(|v| v.split(',').filter_map(|t| u32::from_str_radix(t.trim().trim_start_matches("0x"), 16).ok()).filter_map(|i| ObjectId::new(tessera_proto::ObjectKind::Resource, i)).collect());
        let timeline = file.timeline.clone();
        'chunks: for ti in timeline {
            let t = thread_cpu_ns();
            let payload = file.read(ti)?;
            acc.replay.io += thread_cpu_ns() - t;
            let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
            for rec in RecordReader::new(&words) {
                let rec = rec.map_err(|e| RenderError::Trace(e.to_string()))?;
                let call = AnyCall::decode(rec.opcode, rec.args).ok_or_else(|| RenderError::Trace(format!("a {:?} record does not fit its layout", rec.opcode)))?;
                // The older present record is converted to the retail one here, so the frame code below is shared.
                let owned_planes: Vec<tessera_proto::queue::PlaneParams>;
                let call = match call {
                    AnyCall::Present(p) => {
                        owned_planes = (0..p.planes.len()).filter_map(|i| p.planes.get(i).map(tessera_proto::queue::PlaneParams::from_prefix)).collect();
                        AnyCall::PresentPlanes(tessera_proto::queue::PresentPlanes {
                            timestamp: p.timestamp,
                            planes: tessera_proto::pack::Items::Typed(&owned_planes),
                        })
                    }
                    other => other,
                };
                let id = rec.object();
                match (&call, rec.opcode.class()) {
                    (_, OpClass::Memory) => {
                        let t = wall_ns();
                        let is_snapshot = matches!(&call, AnyCall::MemSync(x) if x.epoch == 0);
                        apply_memory(&mut r, &mut file, &call, &mut acc, &mut memory_phases_ns)?;
                        if is_snapshot {
                            mem.push(("after the snapshot (MemSync 0)", mem_available_kib()));
                        } else if !matches!(&call, AnyCall::MemSync(_)) && !snapshot_done {
                            memory_phases_ns[0] += wall_ns() - t;
                        } else if !matches!(&call, AnyCall::MemSync(_)) {
                            memory_phases_ns[2] += wall_ns() - t;
                        }
                        if is_snapshot {
                            snapshot_done = true;
                        }
                    }
                    (_, OpClass::Object | OpClass::View) => r.apply_object(rec.opcode, id, &call, &mut acc)?,
                    (AnyCall::Execute(e), _) => {
                        let ids: Vec<u32> = e.recordings.iter().collect();
                        let before = acc.replay;
                        let sub = r.execute(&mut file, &ids, &mut acc)?;
                        let mut sub = sub;
                        if let Some(w) = &watch {
                            for l in r.measure_targets(&format!("submission{}", submissions.len() + 1), Some(w)) {
                                println!("{l}");
                            }
                        }
                        let d = acc.replay;
                        sub.cpu_ns = (d.decode + d.translate + d.descriptors + d.textures + d.submit) - (before.decode + before.translate + before.descriptors + before.textures + before.submit);
                        submissions.push(sub);
                    }
                    (AnyCall::PresentPlanes(p), _) => {
                        if measure {
                            for l in r.measure_targets(&format!("present{}", frame_index + 1), None) {
                                println!("{l}");
                            }
                        }
                        let mut image: Option<Image> = None;
                        if opts.images
                            && let Some(pl) = p.planes.get(0)
                        {
                            image = r.read_image(pl.resource)?;
                            if let Some(i) = &image {
                                acc.stats().presented_bytes += i.pixels.len() as u64;
                            }
                        }
                        finish_frame(&mut frames, &mut acc, &mut frame_index, &mut frame_wall, &mut worker_mark, &r, image, &mut drop_reasons);
                        if let Some(n) = opts.max_frames
                            && frame_index > n
                        {
                            done = true;
                            break 'chunks;
                        }
                    }
                    (AnyCall::Signal(_) | AnyCall::Wait(_) | AnyCall::CopyPageMappings(_), _) => queue_ignored += 1,
                    (AnyCall::CaptureStart(_), _) => {
                        // Frame 0 ends here: everything before is state.
                        if frame_index == 0 {
                            finish_frame(&mut frames, &mut acc, &mut frame_index, &mut frame_wall, &mut worker_mark, &r, None, &mut drop_reasons);
                        }
                    }
                    (AnyCall::CaptureEnd(_), _) => {}
                    _ => {
                        return Err(RenderError::Trace(format!("a {:?} record in the timeline has no replay meaning", rec.opcode)));
                    }
                }
            }
        }
        let _ = done;
        // Work after the last present (none in a normal trace) is reported as one more frame if it did anything.
        if acc.replay.total() > 0 || acc.stats.is_some() {
            finish_frame(&mut frames, &mut acc, &mut frame_index, &mut frame_wall, &mut worker_mark, &r, None, &mut drop_reasons);
        }
        r.pipelines.wait_all();
        let mut failures: Vec<String> = r.pipelines.failures().into_iter().map(|(id, m)| format!("pipeline {id:?}: {m}")).collect();
        failures.extend(r.objects.failures.iter().cloned());
        let worker_cpu_total_ns = r.pipelines.worker_cpu_ns();
        let builds = r.pipelines.builds();
        let memory = r.world.stats();
        mem.push(("at the end", mem_available_kib()));
        let shown = r.world.shown_counts();
        let mirror = r.world.pool.mirror_stats();
        let pool_pages = memory.real_pages;
        let mut targets_written = Vec::new();
        if let Some(dir) = &opts.dump_targets {
            targets_written = r.dump_targets(dir)?;
        }
        let wall_s = (wall_ns() - t_start) as f64 / 1e9;
        let textures = r.uploader.stats.clone();
        let pipeline_timings = r.pipelines.timings();
        let pipeline_failures = r.pipelines.failure_reasons();
        let pipeline_warnings = r.pipelines.warnings();
        let pipelines_defined = r.objects.created[8];
        let object_failures = r.objects.failures_by_reason.borrow().clone();
        let images = r.objects.images_made.get();
        let targets_drawn = r.drawn.len() as u64;
        drop(r);
        Ok(RunReport { frames, device_name, address, memory, failures, drop_reasons, builds, queue_records_ignored: queue_ignored, wall_s, setup_ns, worker_cpu_total_ns, mem, world_ns, memory_phases_ns, shown, pool_pages, mirror, submissions, targets_written, textures, pipeline_timings, pipeline_failures, pipeline_warnings, pipelines_defined, object_failures, images, targets_drawn, mirror_calls: 0 })
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_frame(frames: &mut Vec<FrameReport>, acc: &mut FrameAcc, index: &mut u32, wall: &mut u64, worker_mark: &mut u64, r: &Engine, image: Option<Image>, drop_reasons: &mut Vec<String>) {
    let now = wall_ns();
    let w = r.pipelines.worker_cpu_ns();
    let stats = acc.stats.take().unwrap_or_default();
    for reason in acc.drop_reasons.drain(..) {
        if !drop_reasons.contains(&reason) && drop_reasons.len() < 16 {
            drop_reasons.push(reason);
        }
    }
    frames.push(FrameReport {
        index: *index,
        stats: StatsSnapshot { inner: Some(Box::new(stats)) },
        replay_cpu: std::mem::take(&mut acc.replay),
        worker_cpu: StageTimes { pipelines: w - *worker_mark, ..Default::default() },
        descriptors: std::mem::take(&mut acc.desc),
        gpu_ns: std::mem::take(&mut acc.gpu_ns),
        gpu_timed: std::mem::take(&mut acc.gpu_pairs),
        gpu_untimed: std::mem::take(&mut acc.gpu_invalid),
        gpu_span_ns: {
            let span = acc.span_first_ns.map_or(0, |f| acc.span_last_ns.saturating_sub(f));
            acc.span_first_ns = None;
            acc.span_last_ns = 0;
            span
        },
        gpu_wait_ns: std::mem::take(&mut acc.gpu_wait_ns),
        wall_ns: now - *wall,
        image,
    });
    *wall = now;
    *worker_mark = w;
    *index += 1;
}

fn apply_memory(r: &mut Engine, file: &mut TraceFile, call: &AnyCall<'_>, acc: &mut FrameAcc, phases: &mut [u64; 3]) -> Result<(), RenderError> {
    let t0 = thread_cpu_ns();
    let w = &r.world;
    w.with_stats(|s| s.records += 1);
    match call {
        AnyCall::Reserve(x) => {
            if x.kind == ReserveKind::Private as u32 {
                let n = x.size.div_ceil(PAGE_SIZE) as u32;
                w.alloc_ids(x.first_page_id, n)?;
                w.map_ids(x.address, x.first_page_id..x.first_page_id + n)?;
            }
        }
        AnyCall::Release(x) => w.unmap(x.address, x.size.div_ceil(PAGE_SIZE)),
        AnyCall::AllocPages(x) => w.alloc_ids(x.first_page, x.count)?,
        AnyCall::FreePages(x) => w.free_ids(x.first_page, x.count),
        AnyCall::MapPages(x) => w.map_ids(x.address, x.pages.iter())?,
        AnyCall::MapScatter(x) => {
            for e in x.entries.iter() {
                w.map_one(e.address, e.page)?;
            }
        }
        AnyCall::UnmapPages(x) => w.unmap(x.address, u64::from(x.count)),
        AnyCall::MapAlias(x) => {
            let slots = x.len.div_ceil(PAGE_SIZE);
            for k in 0..slots {
                let id = if x.from == 0 { 0 } else { w.id_at(x.from + k * PAGE_SIZE).unwrap_or(0) };
                if x.from != 0 && w.id_at(x.from + k * PAGE_SIZE).is_none() {
                    w.unmap(x.to + k * PAGE_SIZE, 1);
                } else {
                    w.map_one(x.to + k * PAGE_SIZE, id)?;
                }
            }
        }
        AnyCall::MemSync(x) => {
            let chunks = file.pages.get(&x.epoch).cloned().unwrap_or_default();
            if chunks.len() != x.chunks as usize {
                return Err(RenderError::Trace(format!("MemSync names {} page chunks for epoch {} and the file holds {}", x.chunks, x.epoch, chunks.len())));
            }
            let tw = wall_ns();
            if x.epoch == 0 {
                // Pass 1: which ids get bytes, so that pool pages are handed out in title address order.
                let mut ids = Vec::new();
                for &i in &chunks {
                    let p = file.read_unchecked(i)?;
                    ids.extend(tessera_proto::memory::PageEntries::new(&p).flatten().map(|e| e.header.page));
                }
                r.world.plan_ids(&ids)?;
                phases[1] += wall_ns() - tw;
            }
            let tw = wall_ns();
            for i in chunks {
                let t = thread_cpu_ns();
                let p = file.read(i)?;
                acc.replay.io += thread_cpu_ns() - t;
                r.world.apply_pages(&p)?;
            }
            if x.epoch == 0 {
                phases[2] += wall_ns() - tw;
            }
        }
        _ => {}
    }
    let _ = (ObjectId::NULL, Opcode::MemSync);
    acc.replay.memory += thread_cpu_ns() - t0;
    Ok(())
}
