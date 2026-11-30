//! The live link: the engine driven by batches from the title's process instead of a trace file
//! (`docs/research/21-live-link.md`).
//!
//! One thread owns the [`Engine`] (it is not `Send`: it holds `Rc` and `RefCell`). Callers on any thread hand it
//! [`OwnedBatch`]es through a bounded queue ([`Live::submit`]) and read progress and the last kept picture through
//! locks that no submission holds. A batch is what the shim's `Backend::submit` receives: the definitions made
//! since the last batch, the recordings the queue operation runs, and the operation's own records. The core that
//! consumes it is the one replay uses: [`Engine::apply_object`] for definitions, [`Engine::execute_words`] for an
//! `Execute`, and the `Present` record ends a frame.
//!
//! Differences from replay, all in [`Engine::live`] and the world's copy stage: pipelines are never waited for
//! (draws that need an unbuilt one are skipped and counted), releases are applied when the submissions that may use
//! the object have finished, inputs that can hang the device refuse the draw (a count), a submission that does not
//! finish in time counts as a lost device, and title memory is copied from the title's own addresses
//! ([`crate::world::World::new_live`]).
//!
//! The title's stage acknowledgment follows queue submission. The fence ring lets the next batch
//! start while earlier commands run. The shim applies fences and bottom-of-pipe stores in
//! [`Progress::completed`] order, after the renderer retires the corresponding GPU work.

use crate::RenderError;
use crate::device::{GpuOptions, RenderDevice, create_shared_gpu_with};
use crate::present::{PresentResult, PresentTarget, Presenter, PresenterConfig};
use crate::lists::LiveCheck;
use crate::pipelines::ShaderStore;
use crate::stats::{Image, Stats, thread_cpu_ns};
use crate::submit::{Engine, FrameAcc, LiveMode, SkipForce, classify_execute_for_skip};
use crate::tracefile::TraceFile;
use crate::periodic::{self, M, PeriodClock, Region, SettleSite, Snapshot, Timed};
use crate::world::{PoolPlan, SelfMemory, TitleSource, World};
use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tessera_proto::any::AnyCall;
use tessera_proto::create::{CreatePipeline, ShaderRef, Subobject, Subobjects, subobject};
use tessera_proto::native::live_state;
use tessera_proto::pack::Items;
use tessera_proto::record::OpClass;
use tessera_proto::{ObjectId, Opcode, PAGE_SIZE, RecordReader};
use tessera_shaders::Layout;

/// A picture file for every this many presents unless the caller says otherwise.
pub const DEFAULT_PRESENT_EVERY: u32 = 30;
/// Slots of the host view-heap arrays when the caller names none: the largest shader-visible heap of the recorded
/// trace (`docs/research/10`).
pub const DEFAULT_VIEW_HEAP_SLOTS: u32 = 1_245_184;
/// Bytes of pool memory for copies of title pages when the caller names none.
pub const DEFAULT_POOL_BYTES: u64 = 4608 << 20;
/// GiB of class V pool memory with `TESSERA_LIVE_CLASS_V=1` when `TESSERA_LIVE_POOL_V_GIB` is not set. It equals the replay's
/// default (`ReplayOptions::pool_v_gib`). Measured: the recorded frame 1 put 22,573 pages (1.38 GiB) in class V (r28, one run); the
/// live title runs longer than one frame, so this leaves room. When class V is full a page falls back to class S.
pub const DEFAULT_POOL_V_GIB: f64 = 3.0;

/// What to do when the device is lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnLost {
    /// Log a line and end the process (`_exit`), so that nothing hangs.
    Exit,
    /// Log a line and go on refusing work (tests).
    Stop,
}

/// How the live renderer is made.
pub struct LiveConfig {
    /// First title address the renderer may read (64 KiB aligned).
    pub title_base: u64,
    /// Bytes of the title range.
    pub title_span: u64,
    /// Bytes of pool memory for copies of title pages.
    pub pool_bytes: u64,
    /// Bytes of class V (device-local, host-visible) pool memory for the pages the CPU does not read (0: every page is class S).
    /// Set by `TESSERA_LIVE_CLASS_V=1` from `TESSERA_LIVE_POOL_V_GIB` (default [`DEFAULT_POOL_V_GIB`]); ignored with a shared `pool`.
    pub pool_v_bytes: u64,
    /// Where shader caches and pictures go (`None`: `TESSERA_DATA_DIR`, else the system temporary directory).
    pub data_dir: Option<PathBuf>,
    /// Slots of the host view-heap arrays.
    pub view_heap_slots: u32,
    /// Pipeline build threads.
    pub pipeline_threads: usize,
    /// Draws wait for their pipelines.
    pub block_pipelines: bool,
    /// `submit` returns when the batch is queued, not when it is translated and submitted.
    pub async_stage: bool,
    /// A picture file for every this many presents.
    pub present_every: u32,
    /// Batches that may wait before `submit` blocks.
    pub queue_depth: usize,
    /// Milliseconds a submission may take before the device counts as lost.
    pub fence_timeout_ms: u64,
    /// What a lost device does to the process.
    pub on_lost: OnLost,
    /// Where title memory is read from (`None`: this process, [`SelfMemory`]).
    pub source: Option<Box<dyn TitleSource + Send>>,
    /// Shader containers known before the first batch (`None`: none; the shim sends each container inline with the first
    /// pipeline that uses it). Tests that replay a trace file hand over the file's containers here.
    pub shaders: Option<Arc<ShaderStore>>,
    /// Open a native window and show the presented pictures (`present.rs`). The device is then made with the surface
    /// extensions. `TESSERA_WINDOW=0` in the environment turns it off.
    pub window: bool,
    /// With `window`: open no window until [`Live::set_target`] says where the pictures go (the title's own window or one of
    /// ours). Pictures made before that are not shown.
    pub window_deferred: bool,
    /// Show every this many presents in the window (1: every one).
    pub window_every: u32,
    /// After this many presents no more GPU work is submitted; records are only counted (0: no limit). A safety stop for
    /// the first live runs (`TESSERA_LIVE_MAX_PRESENTS`).
    pub max_presents: u64,
    /// Use the bridge's pool and device. `None` creates the private pool and device for the copy stage.
    pub pool: Option<Arc<tessera_pool::Pool>>,
}

/// Class V bytes for the values of `TESSERA_LIVE_CLASS_V` and `TESSERA_LIVE_POOL_V_GIB`: 0 unless the switch is `1`, else the GiB
/// (default [`DEFAULT_POOL_V_GIB`]) rounded down to whole pages.
fn pool_v_bytes_from(switch: Option<&str>, gib: Option<&str>) -> u64 {
    if switch != Some("1") {
        return 0;
    }
    let gib = gib.and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(DEFAULT_POOL_V_GIB);
    ((gib * (1u64 << 30) as f64) as u64) / PAGE_SIZE * PAGE_SIZE
}

impl LiveConfig {
    /// A configuration for the title range `[title_base, title_base + title_span)` with the defaults and the
    /// environment: `TESSERA_DATA_DIR`, `TESSERA_LIVE_PRESENT_EVERY`, `TESSERA_LIVE_FENCE_TIMEOUT_MS`,
    /// `TESSERA_LIVE_ON_LOST` (`exit` or `stop`), `TESSERA_LIVE_POOL_GIB`, `TESSERA_LIVE_BLOCK_PIPELINES=1`, `TESSERA_LIVE_CLASS_V=1` with `TESSERA_LIVE_POOL_V_GIB`.
    pub fn new(title_base: u64, title_span: u64) -> LiveConfig {
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<u64>().ok());
        LiveConfig {
            title_base,
            title_span,
            pool_bytes: std::env::var("TESSERA_LIVE_POOL_GIB").ok().and_then(|v| v.trim().parse::<f64>().ok()).map_or(DEFAULT_POOL_BYTES, |g| ((g * (1u64 << 30) as f64) as u64) / PAGE_SIZE * PAGE_SIZE),
            pool_v_bytes: pool_v_bytes_from(std::env::var("TESSERA_LIVE_CLASS_V").ok().as_deref(), std::env::var("TESSERA_LIVE_POOL_V_GIB").ok().as_deref()),
            data_dir: None,
            view_heap_slots: DEFAULT_VIEW_HEAP_SLOTS,
            pipeline_threads: 4,
            block_pipelines: std::env::var_os("TESSERA_LIVE_BLOCK_PIPELINES").is_some_and(|v| v == "1"),
            async_stage: false,
            present_every: num("TESSERA_LIVE_PRESENT_EVERY").map_or(DEFAULT_PRESENT_EVERY, |v| v as u32),
            queue_depth: 8,
            fence_timeout_ms: num("TESSERA_LIVE_FENCE_TIMEOUT_MS").unwrap_or(10_000),
            on_lost: if std::env::var("TESSERA_LIVE_ON_LOST").is_ok_and(|v| v == "stop") { OnLost::Stop } else { OnLost::Exit },
            source: None,
            shaders: None,
            window: false,
            window_deferred: false,
            window_every: num("TESSERA_WINDOW_EVERY").map_or(1, |v| (v as u32).max(1)),
            max_presents: num("TESSERA_LIVE_MAX_PRESENTS").unwrap_or(0),
            pool: None,
        }
    }
}

/// Where the pictures go, as [`Live::set_target`] is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetRequest {
    /// Show nothing in a window.
    Off,
    /// A window of our own (a native Wayland toplevel).
    Own,
    /// The X11 drawable of the title's window.
    X11 { drawable: u64 },
}

/// What [`Live::set_target`] made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetInfo {
    /// The swapchain's size in pixels, `(0, 0)` with no window.
    pub size: (u32, u32),
    /// What happened, for the log.
    pub message: String,
}

/// One queue operation, owned (the caller's memory is free again when it is made).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnedBatch {
    /// Object, view and pipeline definition records made since the previous batch.
    pub definitions: Vec<u64>,
    /// The recordings the operation runs, by tag.
    pub recordings: Vec<(u32, Vec<u64>)>,
    /// The operation's own records (`Execute`, `Signal`, `Wait`, `Present`, `CopyPageMappings`).
    pub queue: Vec<u64>,
}

impl OwnedBatch {
    /// Copies the three parts.
    pub fn from_slices<'a>(definitions: &[u64], recordings: impl IntoIterator<Item = (u32, &'a [u64])>, queue: &[u64]) -> OwnedBatch {
        OwnedBatch { definitions: definitions.to_vec(), recordings: recordings.into_iter().map(|(t, w)| (t, w.to_vec())).collect(), queue: queue.to_vec() }
    }

    /// Words in all.
    pub fn words(&self) -> usize {
        self.definitions.len() + self.queue.len() + self.recordings.iter().map(|r| r.1.len()).sum::<usize>()
    }

    /// Checks that every part is a sequence of well-formed records; the error names the part.
    pub fn validate(&self) -> Result<(), String> {
        let check = |what: &str, w: &[u64]| RecordReader::new(w).try_for_each(|r| r.map(|_| ()).map_err(|e| format!("{what}: {e}")));
        check("definitions", &self.definitions)?;
        check("queue", &self.queue)?;
        for (tag, w) in &self.recordings {
            check(&format!("recording {tag}"), w)?;
        }
        Ok(())
    }

    /// Records by opcode name over the three parts: the count the file path and the batch path must agree on.
    pub fn count_records(&self) -> std::collections::BTreeMap<String, u64> {
        let mut m = std::collections::BTreeMap::new();
        let all = std::iter::once(&self.definitions).chain(std::iter::once(&self.queue)).chain(self.recordings.iter().map(|r| &r.1));
        for w in all {
            for r in RecordReader::new(w).flatten() {
                *m.entry(format!("{:?}", r.opcode)).or_default() += 1;
            }
        }
        m
    }
}

/// What the caller can read at any time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// Batches handed in.
    pub submitted: u64,
    /// Batches whose work has finished on the GPU, was skipped, or was refused.
    pub completed: u64,
    /// `Execute` records seen.
    pub executes: u64,
    /// `Execute` records not run (a recording was missing, or the submission failed).
    pub executes_failed: u64,
    /// `Present` records seen.
    pub presents: u64,
    /// Draws and dispatches that reached the GPU.
    pub issued: u64,
    /// Draws and dispatches dropped for any reason.
    pub dropped: u64,
    /// Of them, skipped because their pipeline was not built yet.
    pub unready: u64,
    /// Draws refused by the preflight.
    pub refused: u64,
    /// Title pages the copy stage wrote into pool pages.
    pub pages_copied: u64,
    /// Damaged records met.
    pub bad_batches: u64,
    /// A `live_state` value.
    pub state: u32,
}

/// A presented image kept for the window.
#[derive(Debug)]
pub struct Presented {
    /// The number of the present, counted from 1.
    pub number: u64,
    /// RGBA8, top row first.
    pub image: Image,
}

enum Msg {
    Batch { serial: u64, batch: OwnedBatch, ack: Option<mpsc::Sender<()>> },
    Target { request: TargetRequest, reply: mpsc::Sender<Result<TargetInfo, String>> },
    Stop,
}

struct Shared {
    progress: Mutex<Progress>,
    changed: Condvar,
    presented: Mutex<Option<Arc<Presented>>>,
    present_every: AtomicU32,
}

impl Shared {
    fn update(&self, f: impl FnOnce(&mut Progress)) {
        let mut p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut p);
        drop(p);
        self.changed.notify_all();
    }
}

struct Tx {
    sender: Option<SyncSender<Msg>>,
    serial: u64,
}

/// The live renderer: a handle that any thread may use.
pub struct Live {
    tx: Mutex<Tx>,
    shared: Arc<Shared>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    sync_stage: bool,
    /// The Vulkan device's name.
    pub device_name: String,
}

impl Live {
    /// Makes the device and the renderer thread. Returns when the device exists or failed.
    pub fn start(cfg: LiveConfig) -> Result<Live, RenderError> {
        if !cfg.title_base.is_multiple_of(PAGE_SIZE) || cfg.title_base == 0 || cfg.title_span == 0 {
            return Err(RenderError::Memory(format!("title range {:#x}+{:#x}: the start must be non-zero and 64 KiB aligned and the span non-zero", cfg.title_base, cfg.title_span)));
        }
        let (tx, rx) = mpsc::sync_channel::<Msg>(cfg.queue_depth.max(1));
        let shared = Arc::new(Shared { progress: Mutex::new(Progress::default()), changed: Condvar::new(), presented: Mutex::new(None), present_every: AtomicU32::new(cfg.present_every.max(1)) });
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String, RenderError>>();
        let sync_stage = !cfg.async_stage;
        let sh = shared.clone();
        let handle = std::thread::Builder::new()
            .name("tessera-live".into())
            .spawn(move || run(cfg, rx, sh, ready_tx))
            .map_err(|e| RenderError::Device(format!("spawning the renderer thread: {e}")))?;
        let device_name = match ready_rx.recv() {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => return Err(RenderError::Device("the renderer thread ended before it reported".into())),
        };
        Ok(Live { tx: Mutex::new(Tx { sender: Some(tx), serial: 0 }), shared, thread: Mutex::new(Some(handle)), sync_stage, device_name })
    }

    /// Hands in a batch and returns its serial number. Blocks while the queue is full, and (unless the configuration
    /// asked for `async_stage`) until the batch has been translated and its commands submitted. `Err` carries the
    /// `live_state` when the renderer no longer runs.
    pub fn submit(&self, batch: OwnedBatch) -> Result<u64, u32> {
        let (ack_tx, ack_rx) = mpsc::channel();
        let serial = {
            let mut t = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            let state = self.progress().state;
            if state != live_state::RUNNING {
                return Err(state);
            }
            let Some(sender) = t.sender.clone() else { return Err(live_state::STOPPED) };
            let serial = t.serial + 1;
            let ack = self.sync_stage.then_some(ack_tx);
            if sender.send(Msg::Batch { serial, batch, ack }).is_err() {
                return Err(self.progress().state.max(live_state::FAILED));
            }
            t.serial = serial;
            self.shared.update(|p| p.submitted = serial);
            serial
        };
        if self.sync_stage {
            // The sender is dropped when the engine has submitted (or given up on) the batch; a dead thread drops it too.
            let _ = ack_rx.recv_timeout(Duration::from_secs(60));
        }
        Ok(serial)
    }

    /// Says where the pictures go from now on (after the batches handed in before). The window of an earlier target is
    /// released first. `Err` carries the reason a window could not be made; the renderer then shows nothing until the next
    /// target. Waits for the renderer thread up to 20 seconds.
    pub fn set_target(&self, request: TargetRequest) -> Result<TargetInfo, String> {
        let (reply, answer) = mpsc::channel();
        {
            let t = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sender) = t.sender.clone() else { return Err("the renderer is stopped".into()) };
            if sender.send(Msg::Target { request, reply }).is_err() {
                return Err("the renderer thread has ended".into());
            }
        }
        answer.recv_timeout(Duration::from_secs(20)).map_err(|_| "the renderer did not answer the window target within 20 s".to_string())?
    }

    /// The counters now.
    pub fn progress(&self) -> Progress {
        *self.shared.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits until `completed` is above `after`, the state is not running, or `timeout` has passed; returns the counters.
    pub fn wait(&self, after: u64, timeout: Duration) -> Progress {
        let end = Instant::now() + timeout;
        let mut p = self.shared.progress.lock().unwrap_or_else(|e| e.into_inner());
        while p.completed <= after && p.state == live_state::RUNNING {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            p = self.shared.changed.wait_timeout(p, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        *p
    }

    /// The last picture kept (the window calls this). A picture is kept at every present that is a multiple of
    /// [`Live::set_present_every`] and at the first.
    pub fn latest_presented(&self) -> Option<Arc<Presented>> {
        self.shared.presented.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Keeps (and writes a file for) every `n`-th present from now on; the window sets 1.
    pub fn set_present_every(&self, n: u32) {
        self.shared.present_every.store(n.max(1), Ordering::Relaxed);
    }

    /// Stops the renderer: the queued batches finish, then the thread ends. Does not wait longer than ten seconds.
    pub fn shutdown(&self) {
        let sender = self.tx.lock().unwrap_or_else(|e| e.into_inner()).sender.take();
        if let Some(s) = sender {
            let end = Instant::now() + Duration::from_secs(10);
            let mut msg = Msg::Stop;
            loop {
                match s.try_send(msg) {
                    Ok(()) => break,
                    Err(mpsc::TrySendError::Full(m)) if Instant::now() < end => {
                        msg = m;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        }
        let handle = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = handle {
            let end = Instant::now() + Duration::from_secs(10);
            while !h.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
        self.shared.update(|p| {
            if p.state == live_state::RUNNING {
                p.state = live_state::STOPPED;
            }
        });
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Lets the title go when dropped: the receiver of the acknowledgement wakes when its sender is gone.
struct AckGuard(Option<mpsc::Sender<()>>);

impl Drop for AckGuard {
    fn drop(&mut self) {
        self.0.take();
    }
}

/// Parses `TESSERA_LIVE_SKIP`. The first present and every `every`th one after it are rendered.
fn render_every(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1).max(1)
}

fn skip_present(completed_presents: u64, every: u64) -> bool {
    every > 1 && !completed_presents.is_multiple_of(every)
}

#[derive(Default)]
struct Counts {
    executes: u64,
    executes_failed: u64,
    presents: u64,
    presents_rendered: u64,
    presents_skipped: u64,
    executes_skipped: u64,
    executes_forced: u64,
    skipped_draws: u64,
    skipped_dispatches: u64,
    skipped_present_cpu_ns: u64,
    missing_recordings: u64,
    bad_records: u64,
    definition_errors: u64,
    memory_records_ignored: u64,
    queue_ignored: u64,
    other_ignored: u64,
    shaders_inline: u64,
}

/// What the window copy of one present was given: image handle, size, format, path (`plane` or `composite`), result word.
type TraceShot = (u64, (u32, u32), i32, &'static str, &'static str);

struct Core {
    engine: Engine,
    totals: Stats,
    acc: FrameAcc,
    counts: Counts,
    present_no: u64,
    /// `TESSERA_LIVE_PRESENT_TRACE=1`: one `tessera-present:` line per present.
    present_trace: bool,
    /// What the window copy of this present was given: image handle, size, format, path, result.
    trace_shot: Option<TraceShot>,
    reasons: Vec<String>,
    picture_dir: PathBuf,
    logged_errors: u32,
    on_lost: OnLost,
    failed: bool,
    presenter: Option<Presenter>,
    window_every: u64,
    max_presents: u64,
    /// The present limit was reached: no more GPU work is submitted.
    stopped: bool,
    skipped_executes: u64,
    render_every: u64,
    skip_force: SkipForce,
    forced_in_present: u64,
    forced_by: BTreeMap<&'static str, u64>,
    /// Pictures with no resource (a `Present` that names none) show cycling colours (`TESSERA_WINDOW_TEST_PATTERN=1`): the
    /// test pattern of the Wine self-test.
    test_pattern: bool,
    /// When the next `tessera-cost:` line is due (`docs/research/36-period-cost.md`).
    cost: PeriodClock,
    /// A present passed the period's end during this batch; the line is written when the batch is finished.
    cost_due: bool,
    pending_batches: VecDeque<(u64, u32)>,
    /// The two-plane compose pass, made on the first present that has a second plane (compose.rs).
    composer: Option<crate::compose::Composer>,
}

fn make_core(cfg: &mut LiveConfig) -> Result<(Core, String), RenderError> {
    let want_window = cfg.window && tessera_proto::native::WindowMode::parse(std::env::var("TESSERA_WINDOW").ok().as_deref()) != Some(tessera_proto::native::WindowMode::Off);
    let gpu = match cfg.pool.as_ref() {
        Some(p) => p.gpu().clone(),
        None => create_shared_gpu_with(&GpuOptions { surface: want_window })?,
    };
    let device_name = gpu.device_name.clone();
    let dev = Arc::new(RenderDevice::new(gpu.clone()));
    // One slot more than the title's largest heap: the last slot is the null view of the translator's memory copies
    // (as in `replay.rs`).
    dev.set_heap_slots(cfg.view_heap_slots.max(Layout::HEAP_DESCRIPTORS) + 1)?;
    // The bridge's shared pool is class S only.
    let plan = PoolPlan { s_bytes: cfg.pool_bytes, v_bytes: if cfg.pool.is_some() { 0 } else { cfg.pool_v_bytes } };
    let src: Box<dyn TitleSource> = match cfg.source.take() {
        Some(s) => s,
        None => Box::new(SelfMemory),
    };
    let shared_pool = cfg.pool.is_some();
    let world = match cfg.pool.take() {
        Some(pool) => World::with_pool(pool, plan, cfg.title_base, cfg.title_span, src)?,
        None => World::new_live(gpu, plan, cfg.title_base, cfg.title_span, src)?,
    };
    let shaders = cfg.shaders.take();
    let base_dir = cfg.data_dir.clone().or_else(|| std::env::var_os("TESSERA_DATA_DIR").map(PathBuf::from)).unwrap_or_else(|| std::env::temp_dir().join("tessera-live"));
    let mut engine = Engine::new(dev, world, shaders.unwrap_or_else(|| Arc::new(ShaderStore::new())), base_dir.join("shaders"), cfg.pipeline_threads.max(1))?;
    engine.configure_live(LiveMode { check: LiveCheck { block_pipelines: cfg.block_pipelines, max_viewport: 0.0 }, fence_timeout_ns: cfg.fence_timeout_ms.saturating_mul(1_000_000) }, shared_pool)?;
    let core = Core {
        engine,
        totals: Stats::default(),
        acc: FrameAcc::default(),
        counts: Counts::default(),
        present_no: 0,
        present_trace: crate::present::present_trace_from(std::env::var("TESSERA_LIVE_PRESENT_TRACE").ok().as_deref()),
        trace_shot: None,
        reasons: Vec::new(),
        // `TESSERA_LIVE_PICTURES` names the folder under the data directory (default `live`); the launcher gives each run its own,
        // so a run does not overwrite the pictures of the one before (research/47).
        picture_dir: base_dir.join(std::env::var("TESSERA_LIVE_PICTURES").ok().filter(|v| !v.is_empty() && !v.contains(['/', '\\']) && v != ".." ).unwrap_or_else(|| "live".into())),
        logged_errors: 0,
        on_lost: cfg.on_lost,
        failed: false,
        presenter: None,
        window_every: u64::from(cfg.window_every.max(1)),
        max_presents: cfg.max_presents,
        stopped: false,
        skipped_executes: 0,
        render_every: render_every(std::env::var("TESSERA_LIVE_SKIP").ok().as_deref()),
        skip_force: SkipForce::parse(std::env::var("TESSERA_LIVE_SKIP_FORCE").ok().as_deref()),
        forced_in_present: 0,
        forced_by: BTreeMap::new(),
        test_pattern: std::env::var("TESSERA_WINDOW_TEST_PATTERN").is_ok_and(|v| v.trim() == "1"),
        cost: PeriodClock::new(periodic::every_from_env(), start_snapshot()),
        cost_due: false,
        pending_batches: VecDeque::new(),
        composer: None,
    };
    let mut core = core;
    if want_window && !cfg.window_deferred {
        match Presenter::new(core.engine.dev.gpu.clone(), PresenterConfig::first_picture()) {
            Ok(p) => {
                eprintln!("tessera-live: {}", p.info);
                core.presenter = Some(p);
            }
            Err(e) => eprintln!("tessera-live: no window ({e}); pictures go to files only"),
        }
    }
    Ok((core, device_name))
}

fn run(mut cfg: LiveConfig, rx: Receiver<Msg>, shared: Arc<Shared>, ready: mpsc::Sender<Result<String, RenderError>>) {
    let made = catch_unwind(AssertUnwindSafe(|| make_core(&mut cfg))).unwrap_or_else(|_| Err(RenderError::Device("panic while making the renderer".into())));
    let mut core = match made {
        Ok((core, name)) => {
            eprintln!(
                "tessera-live: device {name}; title range {:#x}..{:#x}; pool {} MiB; picture every {} presents in {}; window {}; present limit {}",
                cfg.title_base,
                cfg.title_base + cfg.title_span,
                cfg.pool_bytes >> 20,
                cfg.present_every,
                core.picture_dir.display(),
                if core.presenter.is_some() { "on" } else { "off" },
                if cfg.max_presents == 0 { "none".to_string() } else { cfg.max_presents.to_string() }
            );
            let _ = ready.send(Ok(name));
            core
        }
        Err(e) => {
            eprintln!("tessera-live: the renderer could not start: {e}");
            let _ = ready.send(Err(e));
            return;
        }
    };
    loop {
        let msg = if !core.failed && core.engine.has_in_flight() {
            match rx.recv_timeout(Duration::from_millis(1)) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let _timed = Timed::new(M::BatchNs);
                    match core.poll_submissions(&shared) {
                        Ok(()) => {}
                        Err(e) => core.lose_device(&shared, None, &e.to_string()),
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            let Ok(msg) = rx.recv() else { break };
            msg
        };
        let (serial, batch, ack) = match msg {
            Msg::Stop => break,
            Msg::Target { request, reply } => {
                let r = catch_unwind(AssertUnwindSafe(|| core.retarget(request))).unwrap_or_else(|_| Err("panic while making the window".into()));
                let _ = reply.send(r);
                continue;
            }
            Msg::Batch { serial, batch, ack } => (serial, batch, ack),
        };
        if core.failed {
            if !core.engine.ring_enabled() {
                shared.update(|p| p.completed = serial);
            }
            continue;
        }
        let guard = AckGuard(ack);
        core.engine.after_submit = Some(Box::new(move || drop(guard)));
        let batch_timer = Timed::new(M::BatchNs);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _hazards = core.engine.hazard_scope();
            core.poll_submissions(&shared)?;
            let result = core.process(&batch, &shared);
            core.engine.check_fences()?;
            if result.is_ok() {
                core.poll_submissions(&shared)?;
            }
            result
        }));
        drop(batch_timer);
        // Dropping the closure (when no submission took it) lets the title go as well.
        core.engine.after_submit = None;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(RenderError::DeviceLost(why))) => {
                core.lose_device(&shared, Some(serial), &why);
                continue;
            }
            Ok(Err(e)) => {
                core.log_error(&format!("batch {serial}: {e}"));
                core.counts.executes_failed += 1;
            }
            Err(_) => {
                eprintln!("tessera-live: panic while processing batch {serial}; the renderer stops (the title goes on without a picture)");
                core.failed = true;
                shared.update(|p| {
                    p.state = live_state::FAILED;
                    if !core.engine.ring_enabled() {
                        p.completed = serial;
                    }
                });
                continue;
            }
        }
        core.publish(serial, &shared);
        core.log_cost();
    }
    if !core.failed {
        match core.engine.settle_submissions(SettleSite::Shutdown, &mut core.acc) {
            Ok(()) => core.publish_completed(&shared),
            Err(e) => core.lose_device(&shared, None, &e.to_string()),
        }
    }
    let stage = core.engine.world.stage_stats();
    eprintln!("tessera-live: stopped after {} executes and {} presents; copy stage over the whole run: {} slots staged, {} copied", core.counts.executes, core.counts.presents, stage.slots, stage.copied);
    shared.update(|p| {
        if p.state == live_state::RUNNING {
            p.state = live_state::STOPPED;
        }
    });
}

/// False when `TESSERA_SIGNAL_SETTLE=0`: a Signal call does not wait for the submissions in flight.
fn signal_settle() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*OFF.get_or_init(|| std::env::var_os("TESSERA_SIGNAL_SETTLE").is_some_and(|v| v == "0"))
}

/// A batch completes when its latest submitted Execute and every previous batch have retired.
fn completed_batch(pending: &mut VecDeque<(u64, u32)>, done: u32) -> Option<u64> {
    let mut last = None;
    while pending.front().is_some_and(|&(_, sub)| sub <= done) {
        last = pending.pop_front().map(|(serial, _)| serial);
    }
    last
}

/// The counters at the start of the first period (the wall clock is the only value that is not zero).
fn start_snapshot() -> Snapshot {
    let mut s = Snapshot::capture();
    s.set(M::WallNs, crate::stats::wall_ns());
    s
}

fn gib(b: u64) -> f64 {
    b as f64 / f64::from(1u32 << 30)
}

/// The attribution counters of the `tessera-mem:` line (`memprobe.rs`, `image_heap.rs`). Counts and bytes only; no behaviour.
/// `proc_vram_mib` and `proc_gtt_mib` are this process's own video and system memory from the kernel's per-client statistics
/// (`-1` when unavailable), against `mem_info_vram_used`, which counts the whole card. `cbs_made_min` is the recordings'
/// command buffers plus two per submission (`Engine::execute_words` makes a start and an end buffer, and a third when movie planes
/// are copied, which this does not count).
fn mem_attribution(o: &crate::objects::Objects, submissions: u32) -> String {
    let (vram, gtt) = crate::memprobe::process_gpu_mib().map_or((-1, -1), |(v, g)| (v as i64, g as i64));
    let m = crate::memprobe::snapshot();
    let i = o.image_heap_stats();
    let cbs_freed = crate::memprobe::cbs_freed_total();
    format!(
        "cbs_freed={cbs_freed} proc_vram_mib={vram} proc_gtt_mib={gtt} img_live_mib={} img_blocks={} img_block_mib={} img_free_mib={} imgs_made={} imgs_released={} img_reuses={} img_blocks_freed={} img_reuse={} host_bufs={} host_buf_mib={} host_bufs_made={} cbs_recordings={} cbs_made_min={} pipelines_live={} pipelines_made={} shaders_kept={} spirv_kept_mib={}",
        i.live_bytes >> 20,
        i.blocks,
        i.block_bytes >> 20,
        i.free_bytes >> 20,
        i.made,
        i.released,
        i.reuses,
        i.blocks_freed,
        u8::from(crate::image_heap::reuse_enabled()),
        m.host_bufs.0,
        m.host_bufs.1 >> 20,
        m.host_bufs_made.0,
        m.recording_cbs,
        m.recording_cbs + 2 * u64::from(submissions),
        m.pipelines_live,
        m.pipelines_made,
        m.shaders_kept.0,
        m.shaders_kept.1 >> 20
    )
}

/// Resident set of this process in MiB (0 when `/proc` cannot be read).
fn resident_mib() -> u64 {
    std::fs::read_to_string("/proc/self/statm").ok().and_then(|t| t.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok())).map_or(0, |pages| (pages * 4096) >> 20)
}

fn is_shader_stage(kind: u32) -> bool {
    matches!(kind, subobject::VS | subobject::PS | subobject::DS | subobject::HS | subobject::GS | subobject::CS | subobject::AS | subobject::MS)
}

impl Core {
    fn log_error(&mut self, what: &str) {
        self.logged_errors += 1;
        if self.logged_errors <= 20 {
            eprintln!("tessera-live: {what}");
        }
    }

    /// Replaces the window: the old one is released first (its thread is joined), then the new one comes up.
    fn retarget(&mut self, request: TargetRequest) -> Result<TargetInfo, String> {
        if let Some(old) = self.presenter.take() {
            old.close();
        }
        let target = match request {
            TargetRequest::Off => return Ok(TargetInfo { size: (0, 0), message: "no window".into() }),
            TargetRequest::Own => PresentTarget::OwnWaylandWindow { title: "tessera".into(), initial_size: (1280, 720) },
            TargetRequest::X11 { drawable } => PresentTarget::WineX11Drawable { drawable },
        };
        let mut cfg = PresenterConfig::first_picture();
        cfg.target = target;
        let p = Presenter::new(self.engine.dev.gpu.clone(), cfg)?;
        let info = TargetInfo { size: p.state().size, message: p.info.clone() };
        eprintln!("tessera-live: {}", p.info);
        self.presenter = Some(p);
        Ok(info)
    }

    /// The test pattern of a `Present` with no resource: a colour that follows the present number.
    fn show_test_pattern(&mut self) {
        let Some(p) = self.presenter.as_ref() else { return };
        let phase = (self.present_no % 120) as f32 / 120.0;
        let rgba = [phase, 0.35, 1.0 - phase, 1.0];
        match p.present_clear(rgba, (1920, 1080)) {
            Ok(PresentResult::Closed) => {
                eprintln!("tessera-live: the window is closed; the renderer goes on without it");
                self.presenter = None;
            }
            Ok(_) => {}
            Err(e) => self.log_error(&format!("present {}: test pattern failed: {e}", self.present_no)),
        }
    }

    /// All quantities now: the atomic counters, and the values the engine and this core keep.
    fn cost_snapshot(&self) -> Snapshot {
        let mut s = Snapshot::capture();
        let c = self.engine.world.stage_stats();
        s.set(M::Presents, self.counts.presents);
        s.set(M::Executes, self.counts.executes);
        s.set(M::PresentsRendered, self.counts.presents_rendered);
        s.set(M::PresentsSkipped, self.counts.presents_skipped);
        s.set(M::ExecutesSkipped, self.counts.executes_skipped);
        s.set(M::ExecutesForced, self.counts.executes_forced);
        s.set(M::SkippedDraws, self.counts.skipped_draws);
        s.set(M::SkippedDispatches, self.counts.skipped_dispatches);
        s.set(M::SkippedPresentCpuNs, self.counts.skipped_present_cpu_ns);
        s.set(M::WallNs, crate::stats::wall_ns());
        s.set(M::CopySlots, c.slots);
        s.set(M::CopyRead, c.read);
        s.set(M::CopyUnchanged, c.unchanged);
        s.set(M::CopyCopied, c.copied);
        s.set(M::CopyNs, c.ns);
        s.set(M::CopyReread, c.reread);
        s.set(M::CopyRereadChanged, c.reread_changed);
        s.set(M::CopyServed, c.served);
        s.set(M::Draws, self.totals.draws);
        s.set(M::Dispatches, self.totals.dispatches);
        s.set(M::Issued, self.totals.issued);
        s.set(M::GpuNs, self.acc.gpu_ns);
        s.set(M::Dropped, self.totals.dropped);
        s
    }

    /// Writes the `tessera-cost:` line when a period ended during the batch that just finished.
    fn log_cost(&mut self) {
        if !self.cost_due {
            return;
        }
        self.cost_due = false;
        let first = self.cost.take(self.cost_snapshot());
        // `take` returned the deltas; the period's first present number is the previous total plus one.
        let at = self.counts.presents.saturating_sub(first.get(M::Presents)) + 1;
        let mut line = periodic::format_line(at, &first);
        if !self.forced_by.is_empty() {
            use std::fmt::Write as _;
            let mut separator = " skip_forced_by=";
            for (reason, count) in std::mem::take(&mut self.forced_by) {
                let _ = write!(line, "{separator}{reason}:{count}");
                separator = ",";
            }
        }
        eprintln!("{line}");
        eprintln!("{}", periodic::format_desc_line(at, &first));
        eprintln!("{}", self.engine.uploader.plane_line(at));
        if let Some(line) = crate::sites::take_line(at, first.get(M::Presents)) {
            eprintln!("{line}");
        }
        if let Some(line) = crate::reachstat::take_line(at, first.get(M::Presents)) {
            eprintln!("{line}");
        }
        if let Some(line) = crate::descread::take_line(at, first.get(M::Presents)) {
            eprintln!("{line}");
        }
        if let Some(line) = crate::drops::take_line(at, first.get(M::Presents), first.get(M::Issued), first.get(M::Dropped)) {
            eprintln!("{line}");
        }
        if let Some(line) = crate::clampstat::take_line(at, first.get(M::Presents)) {
            eprintln!("{line}");
        }
        if let Some(line) = crate::poolstat::take_line(at, first.get(M::Presents), &self.engine.world.pool) {
            eprintln!("{line}");
        }
        if let Some(line) = crate::readback::take_line(at, first.get(M::Presents)) {
            eprintln!("{line}");
        }
    }

    fn lose_device(&mut self, shared: &Shared, serial: Option<u64>, why: &str) {
        eprintln!("tessera-live: DEVICE LOST: {why}; {} executes, {} presents so far", self.counts.executes, self.counts.presents);
        self.failed = true;
        shared.update(|p| {
            p.state = live_state::LOST;
            if !self.engine.ring_enabled() && let Some(serial) = serial {
                p.completed = serial;
            }
        });
        if self.on_lost == OnLost::Exit {
            use std::io::Write;
            let _ = std::io::stderr().flush();
            // SAFETY: destructors could wait for the lost device.
            unsafe { libc::_exit(87) };
        }
    }

    fn take_completed_batch(&mut self) -> Option<u64> {
        completed_batch(&mut self.pending_batches, self.engine.done_sub())
    }

    fn publish_completed(&mut self, shared: &Shared) {
        if let Some(serial) = self.take_completed_batch() {
            shared.update(|p| p.completed = serial);
        }
    }

    fn poll_submissions(&mut self, shared: &Shared) -> Result<(), RenderError> {
        if self.engine.has_in_flight() {
            self.engine.poll_submissions(&mut self.acc)?;
            self.publish_completed(shared);
        }
        Ok(())
    }

    fn publish(&mut self, serial: u64, shared: &Shared) {
        // A skipped Execute and a Signal both inherit the previous GPU submission's boundary.
        // The shim applies their stores and fence values from the same ordered serial watermark.
        self.pending_batches.push_back((serial, self.engine.last_submitted()));
        let completed = self.take_completed_batch();
        let st = self.acc.stats.take().unwrap_or_default();
        self.totals.add(&st);
        for r in self.acc.drop_reasons.drain(..) {
            if !self.reasons.contains(&r) && self.reasons.len() < 12 {
                self.reasons.push(r);
            }
        }
        let copied = self.engine.world.stage_stats().copied;
        let (c, t) = (&self.counts, &self.totals);
        shared.update(|p| {
            if let Some(completed) = completed {
                p.completed = completed;
            }
            p.executes = c.executes;
            p.executes_failed = c.executes_failed;
            p.presents = c.presents;
            p.issued = t.issued;
            p.dropped = t.dropped;
            p.unready = t.pipeline_unready;
            p.refused = t.preflight_refused;
            p.pages_copied = copied;
            p.bad_batches = c.bad_records;
        });
    }

    /// A definition record. A pipeline whose stage subobjects carry the shader bytes (what the shim records) is turned into
    /// one that names its shaders by hash, with the bytes kept in the pipeline builder's store.
    fn define(&mut self, op: Opcode, id: ObjectId, call: &AnyCall<'_>) -> Result<(), RenderError> {
        if op == Opcode::ReleaseObject {
            // Keep a released object's stale views out of later recording as in the depth-one path.
            self.engine.settle_submissions(SettleSite::Release, &mut self.acc)?;
        }
        if let AnyCall::CreatePipeline(c) = call
            && c.subobjects.iter().flatten().any(|o| is_shader_stage(o.kind) && !o.data.is_empty())
        {
            let mut refs: Vec<ShaderRef> = c.shaders.iter().collect();
            let mut rest: Vec<Subobject<'_>> = Vec::new();
            for o in c.subobjects.iter().flatten() {
                if is_shader_stage(o.kind) && !o.data.is_empty() {
                    let bytes: Vec<u8> = o.data.iter().collect();
                    let hash = self.engine.pipelines.add_shader(&bytes);
                    refs.push(ShaderRef { stage: o.kind, hash });
                    self.counts.shaders_inline += 1;
                } else {
                    rest.push(o);
                }
            }
            let converted = CreatePipeline { kind: c.kind, root_signature: c.root_signature, shaders: Items::Typed(&refs), subobjects: Subobjects::Typed(&rest) };
            return self.engine.apply_object(op, id, &AnyCall::CreatePipeline(converted), &mut self.acc);
        }
        self.engine.apply_object(op, id, call, &mut self.acc)
    }

    fn skipping_present(&self) -> bool {
        !self.stopped && skip_present(self.present_no, self.render_every)
    }

    fn add_skipped_cpu_time(&mut self, start: Option<u64>) {
        if let Some(start) = start {
            self.counts.skipped_present_cpu_ns += thread_cpu_ns() - start;
        }
    }

    fn process(&mut self, b: &OwnedBatch, shared: &Shared) -> Result<(), RenderError> {
        let mut skip_cpu_start = self.skipping_present().then(thread_cpu_ns);
        let defs = Timed::new(M::DefsNs);
        for rec in RecordReader::new(&b.definitions) {
            let Ok(rec) = rec else {
                self.counts.bad_records += 1;
                self.log_error("a damaged definition record; the rest of the definitions of this batch are dropped");
                break;
            };
            let Some(call) = AnyCall::decode(rec.opcode, rec.args) else {
                self.counts.bad_records += 1;
                self.log_error(&format!("a {:?} definition does not fit its layout", rec.opcode));
                continue;
            };
            match rec.opcode.class() {
                OpClass::Object | OpClass::View => {
                    match self.define(rec.opcode, rec.object(), &call) {
                        Ok(()) => crate::tee::definition(&rec, &call),
                        Err(e @ RenderError::DeviceLost(_)) => return Err(e),
                        Err(e) => {
                            self.counts.definition_errors += 1;
                            self.log_error(&format!("{:?}: {e}", rec.opcode));
                        }
                    }
                }
                OpClass::Memory => self.counts.memory_records_ignored += 1,
                _ => self.counts.other_ignored += 1,
            }
        }
        drop(defs);
        for rec in RecordReader::new(&b.queue) {
            let Ok(rec) = rec else {
                self.counts.bad_records += 1;
                self.log_error("a damaged queue record");
                break;
            };
            let Some(call) = AnyCall::decode(rec.opcode, rec.args) else {
                self.counts.bad_records += 1;
                self.log_error(&format!("a {:?} queue record does not fit its layout", rec.opcode));
                continue;
            };
            self.engine.check_fences()?;
            crate::tee::queue(&rec, &call, &b.recordings);
            let ends_window = self.render_every > 1 && matches!(&call, AnyCall::Present(_) | AnyCall::PresentPlanes(_));
            match call {
                AnyCall::Execute(e) => {
                    self.counts.executes += 1;
                    if self.stopped {
                        self.skipped_executes += 1;
                        continue;
                    }
                    crate::drawlog::set_present(self.present_no);
                    let tags: Vec<u32> = e.recordings.iter().collect();
                    let mut refs: Vec<&[u64]> = Vec::with_capacity(tags.len());
                    for t in &tags {
                        match b.recordings.iter().find(|r| r.0 == *t) {
                            Some(r) => refs.push(&r.1),
                            None => self.counts.missing_recordings += 1,
                        }
                    }
                    if refs.len() != tags.len() {
                        self.counts.executes_failed += 1;
                        self.log_error(&format!("an Execute names {} recordings and the batch holds {}; the submission is refused", tags.len(), refs.len()));
                        continue;
                    }
                    if self.skipping_present() {
                        match classify_execute_for_skip(&refs, &self.engine.objects, self.skip_force) {
                            Ok(skipped) => {
                                self.engine.skip_execute(&skipped.writes, &mut self.acc)?;
                                self.counts.executes_skipped += 1;
                                self.counts.skipped_draws += skipped.draws;
                                self.counts.skipped_dispatches += skipped.dispatches;
                                continue;
                            }
                            Err(reason) => {
                                self.counts.executes_forced += 1;
                                self.forced_in_present += 1;
                                *self.forced_by.entry(reason).or_default() += 1;
                            }
                        }
                    }
                    match self.engine.execute_words(&tags, &refs, &mut self.acc) {
                        Ok(_) => {
                            let _retire = Timed::new(M::RetireNs);
                            self.engine.retire_ready();
                        }
                        Err(RenderError::DeviceLost(w)) => return Err(RenderError::DeviceLost(w)),
                        Err(e) => {
                            self.counts.executes_failed += 1;
                            self.log_error(&format!("an Execute of {} recordings failed: {e}", tags.len()));
                        }
                    }
                }
                AnyCall::Present(p) => {
                    let planes: Vec<tessera_proto::queue::PlaneParams> =
                        (0..p.planes.len()).filter_map(|i| p.planes.get(i).map(tessera_proto::queue::PlaneParams::from_prefix)).collect();
                    self.on_present_call(&planes, shared)?;
                }
                AnyCall::PresentPlanes(p) => {
                    let planes: Vec<tessera_proto::queue::PlaneParams> =
                        (0..p.planes.len()).filter_map(|i| p.planes.get(i)).collect();
                    self.on_present_call(&planes, shared)?;
                }
                AnyCall::Signal(_) => {
                    // The title sees a Signal only through `publish`, which releases a batch once its last Execute has
                    // retired (`completed_batch`), so waiting here is not needed for it; live32 measured this settle as
                    // 4,416 of 4,475 waits a period. TESSERA_SIGNAL_SETTLE=0 skips it (research/53, queue-staging design).
                    if signal_settle() {
                        self.engine.settle_submissions(SettleSite::Signal, &mut self.acc)?;
                    }
                    self.counts.queue_ignored += 1;
                }
                // The shim applies queue-level page mappings via its host mapper after this notice.
                AnyCall::Wait(_) | AnyCall::CopyPageMappings(_) => self.counts.queue_ignored += 1,
                _ => self.counts.other_ignored += 1,
            }
            if ends_window {
                self.add_skipped_cpu_time(skip_cpu_start);
                skip_cpu_start = self.skipping_present().then(thread_cpu_ns);
            }
        }
        self.add_skipped_cpu_time(skip_cpu_start);
        Ok(())
    }

    /// Counting, logging and the window of one present, for both present records.
    fn on_present_call(&mut self, planes: &[tessera_proto::queue::PlaneParams], shared: &Shared) -> Result<(), RenderError> {
        let skipped = self.skipping_present();
        self.counts.presents += 1;
        self.present_no += 1;
        // The copy stage's once-per-present rule and the texture refresh budget count from the next submission.
        self.engine.world.begin_present();
        if !self.stopped && !skipped && crate::drawlog::enabled() {
            self.log_presented(planes);
        }
        self.on_present(planes, shared, skipped)
    }

    fn on_present(&mut self, planes: &[tessera_proto::queue::PlaneParams], shared: &Shared, skipped: bool) -> Result<(), RenderError> {
        // The memory line is printed after the present limit too: the view table grows from definition records, which are
        // still applied when executes are skipped.
        if self.present_no.is_multiple_of(300) {
            let o = &self.engine.objects;
            let cc = self.engine.world.class_counters();
            eprintln!(
                "tessera-mem: present {} rss_mib={} view_entries={} view_capacity={} view_words={} view_slot_bytes={} image_mib={} pool_pages_s={} pool_pages_v={} cpu_reads_v={} cpu_reads_v_bytes={} declared_late_v_pages={} {}",
                self.present_no,
                resident_mib(),
                o.views.len(),
                o.views.capacity(),
                o.view_words,
                std::mem::size_of::<Option<crate::objects::ViewDef>>(),
                o.image_bytes() >> 20,
                cc.pages_s,
                cc.pages_v,
                cc.v_read_calls,
                cc.v_read_bytes,
                cc.declared_late_v_pages,
                mem_attribution(o, self.engine.submissions_made())
            );
        }
        if self.stopped {
            if self.present_no.is_multiple_of(300) {
                eprintln!("tessera-live: present {}: GPU work stopped at the limit; counting only ({} executes skipped)", self.present_no, self.skipped_executes);
            }
            return Ok(());
        }
        let r = if skipped {
            self.counts.presents_skipped += 1;
            self.cost_due |= self.cost.due(self.counts.presents);
            self.trace_present(planes, Some("frame_skipped"));
            self.forced_in_present = 0;
            Ok(())
        } else {
            self.counts.presents_rendered += 1;
            self.on_present_live(planes, shared)
        };
        if self.max_presents > 0 && self.present_no >= self.max_presents && !self.stopped {
            self.stopped = true;
            eprintln!("tessera-live: present limit {} reached (TESSERA_LIVE_MAX_PRESENTS); from now on no GPU work is submitted and records are only counted", self.max_presents);
        }
        r
    }

    /// Shows the planes of one present: a composite when the present has a second plane or a source
    /// rectangle, else the first plane's image as before (compose.rs).
    fn show_planes(&mut self, planes: &[tessera_proto::queue::PlaneParams]) -> Result<(), RenderError> {
        if self.presenter.is_none() {
            return Ok(());
        }
        let rendered = self.counts.presents_rendered;
        if !rendered.is_multiple_of(self.window_every) && rendered != 1 {
            self.trace_present(planes, Some("skipped"));
            return Ok(());
        }
        self.trace_shot = None;
        let region = Region::begin(self.engine.world.stage_stats().ns);
        let r = self.show_planes_inner(planes);
        region.end(M::PresentNs, self.engine.world.stage_stats().ns);
        self.trace_present(planes, None);
        r
    }

    /// `TESSERA_LIVE_PRESENT_TRACE`: the line of this present. `no_copy` names why no window copy was made.
    fn trace_present(&self, planes: &[tessera_proto::queue::PlaneParams], no_copy: Option<&'static str>) {
        let frame_skipped = no_copy == Some("frame_skipped");
        if !self.present_trace || (self.presenter.is_none() && !frame_skipped) {
            return;
        }
        let presenter = self.presenter.as_ref();
        let window = presenter.map_or((0, 0, 0), |p| {
            let w = p.state();
            (w.presented, w.copies, w.dropped)
        });
        let shot = self.trace_shot.filter(|_| no_copy.is_none());
        let line = crate::present::PresentTraceLine {
            n: self.present_no,
            planes: planes.iter().map(|pl| pl.resource.0).collect(),
            img: shot.map_or(0, |s| s.0),
            size: shot.map_or((0, 0), |s| s.1),
            fmt: shot.map_or(0, |s| s.2),
            result: no_copy.or(shot.map(|s| s.4)).unwrap_or("noscene"),
            luma: shot.filter(|s| s.4 == "shown").and_then(|_| presenter?.last_luma()),
            window,
            path: shot.map_or("none", |s| s.3),
            rb: crate::readback::enabled().then(crate::readback::last_small).flatten(),
        };
        if frame_skipped {
            eprintln!("{} skip_forced={}", line.format(), self.forced_in_present);
        } else {
            eprintln!("{}", line.format());
        }
    }

    fn show_planes_inner(&mut self, planes: &[tessera_proto::queue::PlaneParams]) -> Result<(), RenderError> {
        let Some(scene_id) = planes.first().map(|pl| pl.resource).filter(|r| *r != ObjectId::NULL) else { return Ok(()) };
        let Some(scene) = self.engine.presented_image(scene_id)? else { return Ok(()) };
        if scene.is_depth {
            return Ok(());
        }
        let overlay = planes
            .get(1)
            .filter(|pl| pl.resource != ObjectId::NULL)
            .and_then(|pl| self.engine.presented_image(pl.resource).ok().flatten())
            .filter(|img| !img.is_depth);
        self.engine.check_fences()?;
        let geometry = crate::compose::geometry_on();
        let scene_rect = geometry.then(|| planes.first().and_then(|pl| pl.src_rect())).flatten();
        let overlay_rect = geometry.then(|| planes.get(1).and_then(|pl| pl.src_rect())).flatten();
        let composite = if let (Some(over), true) = (overlay.as_ref(), crate::compose::second_plane_on()) {
            self.compose_planes(&scene, over, scene_rect, overlay_rect)
        } else if let Some(rect) = scene_rect {
            self.crop_plane(&scene, rect)
        } else {
            None
        };
        let (shown, format) = match composite {
            Some(c) => (self.show_composite(c), c.format),
            None => (self.show_image_of(&scene), scene.format),
        };
        if self.present_trace {
            use ash::vk::Handle;
            self.trace_shot = Some(match composite {
                Some(c) => (c.image.as_raw(), c.size, c.format.as_raw(), "composite", crate::present::result_kind(&shown)),
                None => (scene.image.as_raw(), (scene.width, scene.height), scene.format.as_raw(), "plane", crate::present::result_kind(&shown)),
            });
        }
        match shown {
            Ok(PresentResult::Closed) => {
                eprintln!("tessera-live: the window is closed; the renderer goes on without it");
                self.presenter = None;
            }
            Ok(PresentResult::Unsupported) => self.log_error(&format!("present {}: the presented image (Vulkan format {}) cannot be shown in the window", self.present_no, format.as_raw())),
            Ok(_) => {}
            Err(e) => self.log_error(&format!("present {}: window copy failed: {e}", self.present_no)),
        }
        Ok(())
    }

    /// Makes the composer on first use.
    fn composer_needed(&mut self) -> bool {
        if self.composer.is_none() {
            match crate::compose::Composer::new(&self.engine.dev) {
                Ok(c) => self.composer = Some(c),
                Err(e) => {
                    self.log_error(&format!("present {}: {e}", self.present_no));
                    return false;
                }
            }
        }
        self.composer.is_some()
    }

    fn compose_planes(&mut self, scene: &Rc<crate::objects::ImageObj>, over: &Rc<crate::objects::ImageObj>, scene_rect: Option<[i32; 4]>, overlay_rect: Option<[i32; 4]>) -> Option<crate::compose::Composite> {
        if !self.composer_needed() {
            return None;
        }
        let scene_src = match crate::compose::PlaneSrc::of_image(scene, &self.engine.dev) {
            Ok(s) => s,
            Err(e) => {
                self.log_error(&format!("present {}: {e}", self.present_no));
                return None;
            }
        };
        let over_src = match crate::compose::PlaneSrc::of_image(over, &self.engine.dev) {
            Ok(s) => s,
            Err(e) => {
                self.log_error(&format!("present {}: {e}", self.present_no));
                return None;
            }
        };
        let r = self
            .composer
            .as_mut()?
            .compose(&self.engine.dev, &scene_src, &over_src, scene_rect, overlay_rect);
        match r {
            Ok(c) => Some(c),
            Err(e) => {
                self.log_error(&format!("present {}: {e}", self.present_no));
                None
            }
        }
    }

    fn crop_plane(&mut self, scene: &Rc<crate::objects::ImageObj>, rect: [i32; 4]) -> Option<crate::compose::Composite> {
        if !self.composer_needed() {
            return None;
        }
        let scene_src = match crate::compose::PlaneSrc::of_image(scene, &self.engine.dev) {
            Ok(s) => s,
            Err(e) => {
                self.log_error(&format!("present {}: {e}", self.present_no));
                return None;
            }
        };
        let r = self.composer.as_mut()?.crop(&self.engine.dev, &scene_src, rect);
        match r {
            Ok(c) => Some(c),
            Err(e) => {
                self.log_error(&format!("present {}: {e}", self.present_no));
                None
            }
        }
    }

    /// Copies the composite into the presenter's image; the window thread shows it next.
    fn show_composite(&mut self, c: crate::compose::Composite) -> Result<PresentResult, String> {
        let p = self.presenter.as_ref().expect("show_planes checked for a presenter");
        p.present_image(c.image, c.size, c.format)
    }

    fn show_image_of(&mut self, img: &Rc<crate::objects::ImageObj>) -> Result<PresentResult, String> {
        let p = self.presenter.as_ref().expect("show_planes checked for a presenter");
        p.present_image(img.image, (img.width, img.height), img.format)
    }

    /// `TESSERA_LIVE_DRAWLOG`: which resources this present names, their plane parameters (the raw
    /// record fields, whether applied or not), and (for the first few presents of the window) how
    /// many distinct values the first one holds right now.
    fn log_presented(&mut self, planes: &[tessera_proto::queue::PlaneParams]) {
        let Some((a, b)) = crate::drawlog::window() else { return };
        let before = self.present_no.saturating_sub(1);
        if before < a || before >= b {
            return;
        }
        // `TESSERA_LIVE_DRAWLOG_CONTENT_EVERY=N` adds the content summaries at every N-th present of the window, the presents
        // whose pictures are kept when N is the picture interval (the tag `before` is the present number minus one).
        static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let every = *EVERY.get_or_init(|| std::env::var("TESSERA_LIVE_DRAWLOG_CONTENT_EVERY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
        let content = (before - a < 12 || before + 1 == b || (every > 0 && self.present_no.is_multiple_of(every))) && crate::drawlog::has_room();
        let details: Vec<String> = planes
            .iter()
            .map(|pl| {
                let src = if pl.src_full != 0 {
                    "src full".to_string()
                } else {
                    format!("src {},{},{},{}", pl.src[0], pl.src[1], pl.src[2], pl.src[3])
                };
                let dest = if pl.dest_full != 0 {
                    "dest full".to_string()
                } else {
                    format!("dest {:?},{:?},{:?},{:?}", pl.dest[0], pl.dest[1], pl.dest[2], pl.dest[3])
                };
                format!(
                    "plane {} holds {} resources, {src}, {dest}, colorspace {}, filter {}",
                    pl.resource.index(),
                    pl.resource_count,
                    pl.color_space,
                    pl.scale_filter
                )
            })
            .collect();
        let resource = planes.first().map(|pl| pl.resource).filter(|r| *r != ObjectId::NULL);
        if let Some(r) = resource {
            let report = self.engine.presented_report(r, content);
            crate::drawlog::line(&format!("tessera-draw: p{before} PRESENT {} planes: {}; {report}", planes.len(), details.join("; ")));
        } else {
            crate::drawlog::line(&format!("tessera-draw: p{before} PRESENT names no resource ({} planes: {})", planes.len(), details.join("; ")));
        }
        self.engine.log_intermediate_targets(before, resource, content);
    }

    fn on_present_live(&mut self, planes: &[tessera_proto::queue::PlaneParams], shared: &Shared) -> Result<(), RenderError> {
        if let Some(p) = &self.presenter { p.sample_hud(planes, &self.engine, &self.totals, &self.acc, self.test_pattern); }
        let scene = planes.first().map(|pl| pl.resource).filter(|r| *r != ObjectId::NULL);
        if scene.is_some() {
            self.show_planes(planes)?;
        } else if self.test_pattern {
            self.show_test_pattern();
        }
        let every = u64::from(shared.present_every.load(Ordering::Relaxed).max(1));
        let n = self.present_no;
        if self.cost.due(self.counts.presents) {
            self.cost_due = true;
        }
        let rendered = self.counts.presents_rendered;
        let keep = rendered == 1 || rendered.is_multiple_of(every);
        let st = self.acc.stats.take().unwrap_or_default();
        self.totals.add(&st);
        for r in self.acc.drop_reasons.drain(..) {
            if !self.reasons.contains(&r) && self.reasons.len() < 12 {
                self.reasons.push(r);
            }
        }
        if n <= 3 || keep {
            let t = &self.totals;
            eprintln!(
                "tessera-live: present {n}: executes {}, draws issued {} dropped {} (unready pipelines {}, preflight refused {}), recordings {}, pipelines built {:?}, releases applied {} (peak waiting {}); textures {} charged ({:.2} of {:.2} GiB), {} refused over the budget ({:.2} GiB); image memory {:.2} GiB; process rss {} MiB; window {}",
                self.counts.executes,
                t.issued,
                t.dropped,
                t.pipeline_unready,
                t.preflight_refused,
                t.recordings,
                self.engine.pipelines.builds(),
                self.engine.retired.0,
                self.engine.retired.1,
                self.engine.mirror.tex.made.get(),
                gib(self.engine.mirror.tex.used.get()),
                gib(self.engine.mirror.tex.limit),
                self.engine.mirror.tex.over.get(),
                gib(self.engine.mirror.tex.over_bytes.get()),
                gib(self.engine.objects.image_bytes()),
                resident_mib(),
                self.presenter.as_ref().map_or_else(|| "off".to_string(), |p| {
                    let w = p.state();
                    format!("{} shown, {} copies, {} dropped, {}x{}", w.presented, w.copies, w.dropped, w.size.0, w.size.1)
                })
            );
            let (sc, ss, wrong) = self.engine.world.skip_stats();
            if sc.active() {
                eprintln!("tessera-live: copy skip ({}): {} skipped, {} read, {} found changed; check: {} would skip, {} wrongly (first slots {:?})", if sc.check { "check" } else { "on" }, ss.skipped, ss.read, ss.changed, ss.would_skip, ss.wrong, wrong);
            }
            if n <= 3 && !self.reasons.is_empty() {
                eprintln!("tessera-live: first drop reasons: {:?}", self.reasons);
            }
        }
        if !keep {
            return Ok(());
        }
        let Some(resource) = planes.first().map(|pl| pl.resource).filter(|r| *r != ObjectId::NULL) else { return Ok(()) };
        let region = Region::begin(self.engine.world.stage_stats().ns);
        let read = self.engine.presented_rgba(resource);
        match read {
            Ok(Some(image)) => {
                match crate::png::write_image(&self.picture_dir, &format!("present-{n:06}"), &image) {
                    Ok(p) => eprintln!("tessera-live: wrote {} ({}x{})", p.display(), image.width, image.height),
                    Err(e) => self.log_error(&format!("writing the picture: {e}")),
                }
                *shared.presented.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(Presented { number: n, image }));
            }
            Ok(None) => self.log_error(&format!("present {n}: the presented resource {resource:?} has no image that can be read back")),
            Err(RenderError::DeviceLost(w)) => return Err(RenderError::DeviceLost(w)),
            Err(e) => self.log_error(&format!("present {n}: reading the picture back: {e}")),
        }
        region.end(M::PictureNs, self.engine.world.stage_stats().ns);
        Ok(())
    }
}

/// The batch a trace's timeline record makes, for tests and for feeding a trace through the live path.
///
/// An object or view record is added to `definitions` and answers `None`; a queue record answers the batch it
/// closes (with the definitions so far, and for an `Execute` the recordings from the file); memory and marker records
/// answer `None` (the copy stage reads title memory itself, so a caller that models title memory applies them on its
/// own).
pub fn batch_for_record(file: &mut TraceFile, definitions: &mut Vec<u64>, rec: &tessera_proto::record::Record<'_>) -> Result<Option<OwnedBatch>, RenderError> {
    let words = || -> Vec<u64> {
        let mut w = vec![rec.header.to_word()];
        w.extend_from_slice(rec.args);
        w
    };
    match rec.opcode.class() {
        OpClass::Object | OpClass::View => {
            definitions.extend(words());
            Ok(None)
        }
        OpClass::Queue => {
            let mut recordings = Vec::new();
            if let Some(AnyCall::Execute(e)) = AnyCall::decode(rec.opcode, rec.args) {
                for tag in e.recordings.iter() {
                    recordings.push((tag, file.recording_words(tag)?));
                }
            }
            Ok(Some(OwnedBatch { definitions: std::mem::take(definitions), recordings, queue: words() }))
        }
        _ => Ok(None),
    }
}

/// Every batch of a trace in timeline order (no memory records).
pub fn batches_from_trace(file: &mut TraceFile) -> Result<Vec<OwnedBatch>, RenderError> {
    let mut out = Vec::new();
    let mut defs = Vec::new();
    for ti in file.timeline.clone() {
        let payload = file.read(ti)?;
        let words = tessera_proto::reader::payload_words(&payload).ok_or_else(|| RenderError::Trace("a timeline chunk is not a whole number of words".into()))?;
        for rec in RecordReader::new(&words) {
            let rec = rec.map_err(|e| RenderError::Trace(e.to_string()))?;
            if let Some(b) = batch_for_record(file, &mut defs, &rec)? {
                out.push(b);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_cannot_publish_past_unretired_executes() {
        let mut pending = VecDeque::from([(1, 1), (2, 4), (3, 4), (4, 5)]);
        assert_eq!(completed_batch(&mut pending, 0), None);
        assert_eq!(completed_batch(&mut pending, 2), Some(1));
        assert_eq!(completed_batch(&mut pending, 3), None);
        // The third batch has no Execute and shares the second's retirement boundary.
        assert_eq!(completed_batch(&mut pending, 4), Some(3));
        assert_eq!(completed_batch(&mut pending, 5), Some(4));
        assert!(pending.is_empty());
    }

    #[test]
    fn frame_skip_keeps_presents_one_four_and_seven() {
        let every = render_every(Some("3"));
        let rendered: Vec<_> = (1..=9).filter(|n| !skip_present(n - 1, every)).collect();
        assert_eq!(rendered, [1, 4, 7]);
    }

    #[test]
    fn unset_or_one_leaves_every_window_on_the_existing_submit_path() {
        for value in [None, Some("1"), Some("0"), Some("invalid")] {
            let every = render_every(value);
            assert!((0..9).all(|completed| !skip_present(completed, every)));
        }
    }

    #[test]
    fn skipped_executes_and_their_signal_keep_batch_completion_order() {
        use tessera_proto::calls::{CopyBufferRegion, Dispatch};

        let src = ObjectId::new(ObjectKind::Resource, 1).unwrap();
        let dst = ObjectId::new(ObjectKind::Resource, 2).unwrap();
        let copy = words_of(|w| w.push_call(ObjectId::NULL, &CopyBufferRegion { dst, src, dst_offset: 0, src_offset: 0, len: 4 }).unwrap());
        let dispatch = words_of(|w| w.push_call(ObjectId::NULL, &Dispatch { x: 1, y: 1, z: 1 }).unwrap());
        let mut pending = VecDeque::new();
        let mut last_submitted = 0;
        let objects = crate::objects::Objects::default();
        // The copy submits on the GPU. Skipped dispatches share its retirement boundary.
        for (serial, words) in [(1, &copy), (2, &dispatch), (3, &dispatch)] {
            if classify_execute_for_skip(&[words], &objects, SkipForce::Copies).is_err() {
                last_submitted += 1;
            }
            pending.push_back((serial, last_submitted));
            assert_eq!(completed_batch(&mut pending, 0), None);
        }
        assert_eq!(last_submitted, 1);
        // A Signal first settles the GPU and publishes the waiting batches, then completes its own batch.
        assert_eq!(completed_batch(&mut pending, 1), Some(3));
        pending.push_back((4, 1));
        assert_eq!(completed_batch(&mut pending, 1), Some(4));
        // Without anything in flight, the skipped Executes publish as soon as they are processed.
        for serial in 5..=6 {
            pending.push_back((serial, 1));
            assert_eq!(completed_batch(&mut pending, 1), Some(serial));
        }
    }

    #[test]
    fn class_v_bytes_follow_the_switch() {
        assert_eq!(pool_v_bytes_from(None, Some("5")), 0, "switch unset");
        assert_eq!(pool_v_bytes_from(Some("0"), Some("5")), 0, "switch 0");
        assert_eq!(pool_v_bytes_from(Some("1"), None), 3 << 30, "default size");
        assert_eq!(pool_v_bytes_from(Some("1"), Some("1.5")), 3 << 29);
        assert_eq!(pool_v_bytes_from(Some("1"), Some("junk")), 3 << 30);
    }
    use tessera_proto::calls::Close;
    use tessera_proto::queue::Present;
    use tessera_proto::{ObjectKind, RecordWriter};

    fn words_of(calls: impl FnOnce(&mut RecordWriter<'_>)) -> Vec<u64> {
        let mut buf = vec![0u64; 256];
        let mut w = RecordWriter::new(&mut buf);
        calls(&mut w);
        w.as_words().to_vec()
    }

    #[test]
    fn a_batch_validates_and_counts_its_records() {
        let list = ObjectId::new(ObjectKind::List, 1).unwrap();
        let rec = words_of(|w| {
            w.push_call(list, &Close {}).unwrap();
            w.push_call(list, &Close {}).unwrap();
        });
        let queue = words_of(|w| w.push_call(ObjectId::NULL, &Present { timestamp: 1, planes: Items::Typed(&[]) }).unwrap());
        let b = OwnedBatch::from_slices(&[], [(7, rec.as_slice())], &queue);
        assert_eq!(b.validate(), Ok(()));
        assert_eq!(b.words(), rec.len() + queue.len());
        let c = b.count_records();
        assert_eq!((c["Close"], c["Present"]), (2, 1));
        let mut bad = b.clone();
        bad.recordings[0].1.push(0xffff);
        assert!(bad.validate().unwrap_err().starts_with("recording 7"));
    }

    #[test]
    fn progress_waits_wake_on_completion_and_time_out() {
        let sh = Arc::new(Shared { progress: Mutex::new(Progress::default()), changed: Condvar::new(), presented: Mutex::new(None), present_every: AtomicU32::new(1) });
        let s2 = sh.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            s2.update(|p| p.completed = 3);
        });
        // The same wait as `Live::wait`, on the shared state.
        let wait = |after: u64, timeout: Duration| {
            let end = Instant::now() + timeout;
            let mut p = sh.progress.lock().unwrap();
            while p.completed <= after && p.state == live_state::RUNNING {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                p = sh.changed.wait_timeout(p, left).unwrap().0;
            }
            *p
        };
        assert_eq!(wait(0, Duration::from_secs(5)).completed, 3);
        assert_eq!(wait(3, Duration::from_millis(20)).completed, 3, "a timeout returns the counters unchanged");
        t.join().unwrap();
    }

    #[test]
    fn config_defaults_are_the_documented_ones_and_a_bad_range_is_refused_before_any_device() {
        let c = LiveConfig::new(0x10000, 0x100000);
        assert_eq!(c.view_heap_slots, 1_245_184);
        assert_eq!(c.queue_depth, 8);
        assert!(!c.async_stage);
        assert!(Live::start(LiveConfig::new(0x10001, 0x10000)).is_err());
        assert!(Live::start(LiveConfig::new(0, 0x10000)).is_err());
    }
}
