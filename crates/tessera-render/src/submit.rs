//! The renderer: object creation, submission in the title's order, GPU timing and presentation
//! (architecture sections 6.3 and 6.6).
//!
//! Each `Execute` becomes one `vkQueueSubmit`: a command buffer that resets the timestamp queries, a
//! prelude (new images to the general layout), one command buffer per recording, a closing timestamp.
//! The replay waits for the submission's fence before it reads the next record, so descriptor buffers and
//! memory can be rewritten between submissions without a second copy and the run is deterministic. The
//! architecture's overlap of frame N+1's CPU work with frame N's GPU work is therefore not exercised by
//! replay.
//!
//! Order inside `execute`: the pipelines the recordings name start building on the workers; the recordings
//! are translated (which queues the sparse binds the draws need and makes images on first use); the
//! descriptor heaps they set are mirrored (which converts and uploads the textures the views name); the
//! binds are flushed; the submission runs.
//!
//! Timing: a timestamp at the start of the submission (first command buffer) and one after a barrier that waits
//! for all earlier work at its end (last command buffer); the difference is the submission's GPU time, summed over
//! the frame as "gpu busy". A third stamp before the first title draw or dispatch gives "title" (first draw to end).
//! The fence wait on the CPU is the cross-check. See `docs/research/14-gpu-timer.md`.
//!
//! Live Signals retire earlier Executes before the shim publishes the fence value.
//! // shortcut: GPU-side `Wait` records are counted and ignored. A queue wait on a future signal would not stall the GPU.

use crate::RenderError;
use crate::descriptors::DescriptorMirror;
use crate::device::RenderDevice;
use crate::lists::{ListEnv, LiveCheck, TS_FIRST_DRAW, TsMarks, translate_recording};
use crate::objects::{ImageObj, Objects, ViewDef, bytes_per_pixel, is_depth_format, record_transitions};
use crate::pipelines::{PipelineDef, Pipelines, ShaderStore};
use crate::replay::SubmissionReport;
use crate::stats::{DescriptorStats, Image, StageTimes, Stats, thread_cpu_ns, wall_ns};
use crate::textures::Uploader;
use crate::tracefile::TraceFile;
use crate::world::World;
use ash::vk;
use crate::periodic::{M, SettleSite};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use tessera_proto::any::AnyCall;
use tessera_proto::{ObjectId, ObjectKind, Opcode, RecordReader};

use crate::lists::QUERIES;

/// Which Executes still run in a present selected for skipping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkipForce {
    Safe,
    Copies,
}

impl SkipForce {
    /// Parses `TESSERA_LIVE_SKIP_FORCE`. The conservative policy is the default.
    pub(crate) fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("copies") => Self::Copies,
            _ => Self::Safe,
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SkippedExecute {
    pub(crate) writes: Vec<(u64, u64)>,
    pub(crate) draws: u64,
    pub(crate) dispatches: u64,
}

/// The stores and work counts for an omitted Execute, or the first reason to run it.
/// A render-target flag does not prove a copy's destination is transient. Indirect signatures name
/// their inputs; they do not declare shader writes. Keep both kinds of work when lifetime is unknown.
/// shortcut: Raster attachment contents are assumed to be frame-local. Attachment history can be stale
/// in a kept frame or when forced work reads an attachment produced by a skipped Execute.
pub(crate) fn classify_execute_for_skip(all: &[&[u64]], objects: &Objects, force: SkipForce) -> Result<SkippedExecute, &'static str> {
    let mut skipped = SkippedExecute::default();
    for words in all {
        let mut view_heap = false;
        let mut graphics_uav = false;
        for rec in RecordReader::new(words) {
            let rec = rec.map_err(|_| "invalid_recording")?;
            let op = rec.opcode;
            // Count records as Stats::count does, including one draw per ExecuteIndirect.
            skipped.draws += u64::from(op.is_draw() || op == Opcode::ExecuteIndirect);
            skipped.dispatches += u64::from(op.is_dispatch());
            if force == SkipForce::Copies {
                // shortcut: GPU-written histories, particles, exposure and GPU-driven culling buffers
                // go stale when their Execute is skipped. The picture may smear or flicker. This mode
                // assumes the title in live runs observes results only through fences and bottom-of-pipe
                // stores, both preserved here. Live copy-back is off by default.
                match op {
                    Opcode::CopyBufferRegion
                    | Opcode::CopyMemoryToMemoryX
                    | Opcode::CopyResource
                    | Opcode::CopyResourceX
                    | Opcode::CopyTextureRegion
                    | Opcode::CopyTextureRegionX
                    | Opcode::ResolveSubresource
                    | Opcode::ResolveQueryData
                    | Opcode::CopyPageMappings
                    | Opcode::MapAlias => return Err(op.name()),
                    Opcode::Write32BitValueBottomOfPipeX | Opcode::Write64BitValueBottomOfPipeX => {}
                    _ => continue,
                }
            }
            let call = AnyCall::decode(op, rec.args).ok_or("invalid_recording")?;
            match call {
                AnyCall::Reset(_) | AnyCall::ResetX(_) => {
                    view_heap = false;
                    graphics_uav = false;
                }
                AnyCall::SetDescriptorHeaps(h) => {
                    view_heap = h.heaps[..(h.count as usize).min(h.heaps.len())].iter().any(|id| {
                        *id != ObjectId::NULL && objects.heaps.get(id).is_none_or(|heap| heap.kind != 1)
                    });
                }
                AnyCall::SetGraphicsRootUnorderedAccessView(view) => graphics_uav |= view.address != 0,
                AnyCall::DrawInstanced(_) | AnyCall::DrawIndexedInstanced(_) => {
                    if graphics_uav || view_heap {
                        // Root UAVs and a view heap can address persistent storage without a copy call.
                        return Err("graphics_uav_possible");
                    }
                }
                AnyCall::Write32BitValueBottomOfPipeX(w) => skipped.writes.push((w.address, 4)),
                AnyCall::Write64BitValueBottomOfPipeX(w) => skipped.writes.push((w.address, 8)),
                AnyCall::Close(_)
                | AnyCall::SetPipelineState(_)
                | AnyCall::SetGraphicsRootSignature(_)
                | AnyCall::SetComputeRootSignature(_)
                | AnyCall::SetGraphicsRootDescriptorTable(_)
                | AnyCall::SetComputeRootDescriptorTable(_)
                | AnyCall::SetGraphicsRoot32BitConstant(_)
                | AnyCall::SetComputeRoot32BitConstant(_)
                | AnyCall::SetGraphicsRoot32BitConstants(_)
                | AnyCall::SetComputeRoot32BitConstants(_)
                | AnyCall::SetGraphicsRootConstantBufferView(_)
                | AnyCall::SetComputeRootConstantBufferView(_)
                | AnyCall::SetGraphicsRootShaderResourceView(_)
                | AnyCall::SetComputeRootShaderResourceView(_)
                | AnyCall::SetComputeRootUnorderedAccessView(_)
                | AnyCall::IASetPrimitiveTopology(_)
                | AnyCall::IASetIndexBuffer(_)
                | AnyCall::IASetVertexBuffers(_)
                | AnyCall::OMSetRenderTargets(_)
                | AnyCall::OMSetBlendFactor(_)
                | AnyCall::OMSetStencilRef(_)
                | AnyCall::OMSetDepthBoundsX(_)
                | AnyCall::OMSetSampleMaskX(_)
                | AnyCall::RSSetViewports(_)
                | AnyCall::RSSetScissorRects(_)
                | AnyCall::RSSetShadingRate(_)
                | AnyCall::ClearDepthStencilView(_)
                | AnyCall::ClearRenderTargetView(_)
                | AnyCall::SetPixelShaderDepthForceZOrderX(_)
                | AnyCall::DriverHintX(_)
                | AnyCall::AllocateFromCommandAllocatorX(_)
                | AnyCall::Wait32BitValueX(_)
                | AnyCall::Wait64BitValueX(_)
                | AnyCall::SyncTopOfPipeX(_)
                | AnyCall::SyncBottomOfPipeX(_)
                | AnyCall::ResourceBarrier(_)
                | AnyCall::Barrier(_) => {}
                _ => return Err(op.name()),
            }
        }
    }
    Ok(skipped)
}

/// What the renderer has measured since the last [`FrameAcc::take`].
#[derive(Default)]
pub struct FrameAcc {
    /// Counts.
    pub stats: Option<Stats>,
    /// CPU time on the replay thread.
    pub replay: StageTimes,
    /// Descriptor mirror.
    pub desc: DescriptorStats,
    /// GPU busy: the sum over submissions of (end stamp minus start stamp), nanoseconds.
    pub gpu_ns: u64,
    /// Submissions whose start and end stamps were both read.
    pub gpu_pairs: u64,
    /// Submissions whose stamps were not both read (their time is missing from `gpu_ns`).
    pub gpu_invalid: u64,
    /// The earliest start stamp of the frame, on the GPU clock in nanoseconds (timestamp period applied).
    pub span_first_ns: Option<u64>,
    /// The latest end stamp of the frame, same clock.
    pub span_last_ns: u64,
    /// Wall nanoseconds waiting for fences.
    pub gpu_wait_ns: u64,
    /// Queue records that were counted and not executed (signals, waits, page mapping notes).
    pub queue_records_ignored: u64,
    /// The first reasons draws or calls were dropped.
    pub drop_reasons: Vec<String>,
}

impl FrameAcc {
    /// The counters, made on first use.
    pub fn stats(&mut self) -> &mut Stats {
        self.stats.get_or_insert_with(Stats::default)
    }
}

/// Releases that wait for the submissions that may still use the object.
#[derive(Default, Debug)]
pub struct RetireList {
    items: Vec<(ObjectId, u32)>,
    /// The most releases that waited at once.
    pub peak: usize,
}

impl RetireList {
    /// The title released `id` when `last_submission` was the latest submission handed out.
    pub fn push(&mut self, id: ObjectId, last_submission: u32) {
        self.items.push((id, last_submission));
        self.peak = self.peak.max(self.items.len());
    }

    /// Removes and returns the releases whose submissions (up to `done`) have finished, in release order.
    pub fn take_ready(&mut self, done: u32) -> Vec<ObjectId> {
        let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items).into_iter().partition(|r| r.1 <= done);
        self.items = waiting;
        ready.into_iter().map(|r| r.0).collect()
    }

    /// Releases still waiting.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when none wait.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// What live mode changes in the engine (`docs/research/21-live-link.md`).
#[derive(Clone, Copy, Debug)]
pub struct LiveMode {
    /// Switches of the translation.
    pub check: LiveCheck,
    /// A submission that has not finished after this many nanoseconds counts as a lost device.
    pub fence_timeout_ns: u64,
}

/// Returns the requested live fence ring depth. The legacy path uses one slot.
fn fence_ring_depth(value: Option<&str>) -> usize {
    match value.map(str::trim) {
        Some("2") => 2,
        Some("3") => 3,
        _ => 1,
    }
}

/// Resources whose GPU or mapped CPU contents belong to one submission. Movie-plane staging
/// buffers are leased by submission number in Uploader::pool and released using done_sub.
struct SubmissionSlot {
    dev: ash::Device,
    cmd_pool: vk::CommandPool,
    query_pool: vk::QueryPool,
    fence: vk::Fence,
    clamp: Option<crate::indirect::ClampKit>,
    rects: Option<crate::primitive::RectKit>,
}

impl SubmissionSlot {
    fn new(dev: &RenderDevice, pool_queries: u32) -> Result<Self, RenderError> {
        let d = dev.dev();
        let mut slot = Self {
            dev: d.clone(),
            cmd_pool: vk::CommandPool::null(),
            query_pool: vk::QueryPool::null(),
            fence: vk::Fence::null(),
            clamp: None,
            rects: None,
        };
        let e = |what: &str, r| RenderError::Device(format!("{what}: {r}"));
        // SAFETY: these handles belong to this slot, including on partial construction failure.
        unsafe {
            slot.cmd_pool = d.create_command_pool(&vk::CommandPoolCreateInfo::default().queue_family_index(dev.gpu.queue_family), None).map_err(|r| e("command pool", r))?;
            slot.query_pool = d.create_query_pool(&vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::TIMESTAMP).query_count(pool_queries), None).map_err(|r| e("query pool", r))?;
            slot.fence = d.create_fence(&vk::FenceCreateInfo::default(), None).map_err(|r| e("fence", r))?;
        }
        if !matches!(crate::indirect::Mode::get(), crate::indirect::Mode::Off | crate::indirect::Mode::Cpu | crate::indirect::Mode::Raw) {
            match crate::indirect::ClampKit::new(dev) {
                Ok(k) => slot.clamp = Some(k),
                Err(e) => eprintln!("tessera: no GPU argument clamp ({e}); indirect commands whose arguments the GPU may write are dropped"),
            }
        }
        match crate::primitive::RectKit::new(dev) {
            Ok(k) => slot.rects = Some(k),
            Err(e) => eprintln!("tessera: no scratch ring for topology rewrites ({e}); quad lists, line loops and rectangle lists are dropped"),
        }
        Ok(slot)
    }
}

impl Drop for SubmissionSlot {
    fn drop(&mut self) {
        // SAFETY: Engine waits for device idle before dropping these slots. A partially constructed
        // slot has never been used, and Vulkan accepts null handles for these destroy calls.
        unsafe {
            self.dev.destroy_fence(self.fence, None);
            self.dev.destroy_query_pool(self.query_pool, None);
            self.dev.destroy_command_pool(self.cmd_pool, None);
        }
    }
}

type CopyBack = (Vec<(u64, u64)>, u64);

struct PendingSubmission {
    rep: SubmissionReport,
    stamps: TsMarks,
    commands: Vec<vk::CommandBuffer>,
    readback: Option<CopyBack>,
}

struct Flight<T> {
    slot: usize,
    number: u32,
    fence: vk::Fence,
    submitted_at: u64,
    wait_ns: Option<u64>,
    data: T,
}

/// Slot reuse and retirement both follow submission order, including when slots wrap.
struct FlightOrder<T> {
    depth: usize,
    next_slot: usize,
    pending: VecDeque<Flight<T>>,
}

impl<T> FlightOrder<T> {
    fn new(depth: usize) -> Self {
        Self { depth, next_slot: 0, pending: VecDeque::new() }
    }

    fn reuse_through(&self) -> Option<u32> {
        self.pending.front().filter(|f| f.slot == self.next_slot).map(|f| f.number)
    }

    fn push(&mut self, number: u32, fence: vk::Fence, submitted_at: u64, data: T) {
        assert!(self.reuse_through().is_none());
        self.pending.push_back(Flight { slot: self.next_slot, number, fence, submitted_at, wait_ns: None, data });
        self.next_slot = (self.next_slot + 1) % self.depth;
    }

    fn take_ready(&mut self) -> Option<Flight<T>> {
        self.pending.front().filter(|f| f.wait_ns.is_some())?;
        self.pending.pop_front()
    }

    fn wait_through(&mut self, through: u32, mut wait: impl FnMut(&Flight<T>) -> Result<u64, vk::Result>) -> Result<(), vk::Result> {
        for f in self.pending.iter_mut().take_while(|f| f.number <= through) {
            if f.wait_ns.is_none() {
                f.wait_ns = Some(wait(f)?);
            }
        }
        Ok(())
    }

    fn after_submit(&mut self, ack: impl FnOnce(), submitted: impl FnOnce(), wait: impl FnMut(&Flight<T>) -> Result<u64, vk::Result>) -> Result<(), vk::Result> {
        ack();
        submitted();
        if self.depth == 1 {
            let number = self.pending.back().expect("just submitted").number;
            self.wait_through(number, wait)?;
        }
        Ok(())
    }
}

type FenceQuery = dyn Fn(vk::Fence, Option<u64>) -> Result<bool, vk::Result>;

struct FlightFences {
    query: Box<FenceQuery>,
    order: RefCell<FlightOrder<PendingSubmission>>,
    timeout_ns: Cell<u64>,
    fault: Cell<Option<vk::Result>>,
}

impl FlightFences {
    fn check(&self) -> Result<(), RenderError> {
        self.fault.get().map_or(Ok(()), |e| Err(RenderError::DeviceLost(format!("submission fence: {e}"))))
    }

    fn wait(&self, f: &Flight<PendingSubmission>, site: Option<SettleSite>) -> Result<u64, vk::Result> {
        let start = wall_ns();
        let timeout = match site {
            Some(_) => self.timeout_ns.get().saturating_sub(start.saturating_sub(f.submitted_at)),
            None => self.timeout_ns.get(),
        };
        let r = (self.query)(f.fence, Some(timeout));
        let ns = wall_ns() - start;
        if let Some(site) = site {
            site.waited(ns);
        }
        r.and_then(|ready| ready.then_some(ns).ok_or(vk::Result::TIMEOUT))
    }

    fn settle(&self, site: SettleSite, through: Option<u32>) -> Result<(), RenderError> {
        self.check()?;
        let mut order = self.order.borrow_mut();
        let through = through.or_else(|| order.pending.back().map(|f| f.number));
        if let Some(n) = through
            && let Err(e) = order.wait_through(n, |f| self.wait(f, Some(site)))
        {
            self.fault.set(Some(e));
        }
        self.check()
    }

    fn poll(&self) -> Result<(), RenderError> {
        self.check()?;
        for f in &mut self.order.borrow_mut().pending {
            if f.wait_ns.is_some() {
                continue;
            }
            match (self.query)(f.fence, None) {
                Ok(true) => {
                    f.wait_ns = Some(0);
                    SettleSite::Poll.observed();
                }
                Ok(false) if wall_ns().saturating_sub(f.submitted_at) < self.timeout_ns.get() => break,
                Ok(false) => self.fault.set(Some(vk::Result::TIMEOUT)),
                Err(e) => self.fault.set(Some(e)),
            }
            self.check()?;
        }
        Ok(())
    }
}

thread_local! {
    static ACTIVE_FENCES: RefCell<Option<Rc<FlightFences>>> = const { RefCell::new(None) };
}

/// Limits the write hooks to the live renderer thread and its current engine.
pub(crate) struct HazardScope(Option<Rc<FlightFences>>);

impl Drop for HazardScope {
    fn drop(&mut self) {
        ACTIVE_FENCES.with(|active| active.replace(self.0.take()));
    }
}

/// Waits before accessing GPU-visible data shared between slots. Failed waits stay latched, so
/// callers with non-Result APIs can skip the access and the batch still reports the fence error.
pub(crate) fn settle_before_hazard(site: SettleSite) -> Result<(), RenderError> {
    ACTIVE_FENCES.with(|active| active.borrow().as_ref().map_or(Ok(()), |fences| fences.settle(site, None)))
}

/// The renderer.
pub struct Engine {
    /// Pipeline builds (declared first: its workers must stop before anything they use goes).
    pub pipelines: Pipelines,
    /// Host descriptor buffers.
    pub mirror: DescriptorMirror,
    /// The trace's objects.
    pub objects: Objects,
    /// Converts and uploads textures.
    pub uploader: Uploader,
    /// Indirect commands: what recordings share, and the GPU clamp (None when it could not be made).
    pub indirect: crate::indirect::IndirectState,
    /// The descriptor slots executed draws have reached so far (`reach.rs`).
    pub reach: crate::reach::Reach,
    slots: Vec<SubmissionSlot>,
    fences: Rc<FlightFences>,
    last_submitted: u32,
    /// Queries in the pool (3, or `BD_QUERIES` in breakdown mode).
    pool_queries: u32,
    /// Submissions executed so far (the number `TESSERA_SKIP_SUBMISSION` and the tables use, from 1).
    sub_no: u32,
    /// The device.
    pub dev: Arc<RenderDevice>,
    /// Targets drawn to, kept for the dump.
    pub drawn: BTreeMap<ObjectId, Rc<ImageObj>>,
    /// Colour targets of logged draws submitted in the current present.
    drawlog_targets: Vec<ObjectId>,
    /// Ranges of title memory the copies of this submission wrote, landed after the fence (`readback.rs`).
    readback: crate::readback::Pending,
    /// Title memory and the pool (dropped last).
    pub world: World,
    /// Live mode, or `None` for replay.
    pub live: Option<LiveMode>,
    /// Called once, right after the next submission was handed to the queue and before the engine waits for it
    /// (the live link uses it to let the title go on: translation has read title memory by then).
    pub after_submit: Option<Box<dyn FnOnce()>>,
    /// Objects released by the title whose host objects wait for the submissions that used them: (object, the number of
    /// the last submission handed out when the release arrived).
    retire: RetireList,
    /// Submissions that have finished on the GPU.
    done_sub: u32,
    /// Releases applied (live mode), and the most that waited at once.
    pub retired: (u64, usize),
}

impl Engine {
    /// A renderer on the world's device.
    pub fn new(dev: Arc<RenderDevice>, world: World, store: Arc<ShaderStore>, cache_dir: std::path::PathBuf, threads: usize) -> Result<Engine, RenderError> {
        let pool_queries = if crate::breakdown::enabled() { crate::breakdown::BD_QUERIES } else { QUERIES };
        let layout = dev.layout(0)?;
        let mirror = DescriptorMirror::new(&dev, layout)?;
        let pipelines = Pipelines::new(dev.clone(), store, cache_dir, threads);
        let slots = vec![SubmissionSlot::new(&dev, pool_queries)?];
        let d = dev.dev().clone();
        let fences = Rc::new(FlightFences {
            query: Box::new(move |fence, timeout| {
                // SAFETY: the fence is owned by a submitted slot until its retirement.
                unsafe {
                    match timeout {
                        Some(ns) => d.wait_for_fences(&[fence], true, ns).map(|()| true),
                        None => d.get_fence_status(fence),
                    }
                }
            }),
            order: RefCell::new(FlightOrder::new(1)),
            timeout_ns: Cell::new(u64::MAX),
            fault: Cell::new(None),
        });
        Ok(Engine { pipelines, mirror, objects: Objects::default(), uploader: Uploader::default(), indirect: Default::default(), readback: crate::readback::Pending::from_env(), reach: Default::default(), slots, fences, last_submitted: 0, pool_queries, sub_no: 0, dev, drawn: BTreeMap::new(), drawlog_targets: Vec::new(), world, live: None, after_submit: None, retire: RetireList::default(), done_sub: 0, retired: (0, 0) })
    }

    pub(crate) fn configure_live(&mut self, live: LiveMode, shared_pool: bool) -> Result<(), RenderError> {
        self.live = Some(live);
        let requested = fence_ring_depth(std::env::var("TESSERA_FENCE_RING").ok().as_deref());
        if requested == 1 {
            return Ok(());
        }
        // The bridge can change pooled mappings and contents outside the renderer's write hooks.
        // The split and repeat diagnostics use immediate waits and resets.
        if shared_pool || std::env::var_os("TESSERA_SPLIT").is_some() || crate::breakdown::repeat_count() > 0 {
            eprintln!("tessera-live: fence ring disabled for shared pool, split or repeat mode");
            return Ok(());
        }
        for _ in 1..requested {
            self.slots.push(SubmissionSlot::new(&self.dev, self.pool_queries)?);
        }
        *self.fences.order.borrow_mut() = FlightOrder::new(requested);
        eprintln!("tessera-live: fence ring depth {requested}");
        Ok(())
    }

    pub(crate) fn ring_enabled(&self) -> bool {
        self.slots.len() > 1
    }

    pub(crate) fn hazard_scope(&self) -> Option<HazardScope> {
        self.ring_enabled().then(|| HazardScope(ACTIVE_FENCES.with(|active| active.replace(Some(self.fences.clone())))))
    }

    pub(crate) fn check_fences(&self) -> Result<(), RenderError> {
        self.fences.check()
    }

    pub(crate) fn has_in_flight(&self) -> bool {
        !self.fences.order.borrow().pending.is_empty()
    }

    pub(crate) fn last_submitted(&self) -> u32 {
        self.last_submitted
    }

    pub(crate) fn done_sub(&self) -> u32 {
        self.done_sub
    }

    pub(crate) fn poll_submissions(&mut self, acc: &mut FrameAcc) -> Result<(), RenderError> {
        if self.has_in_flight() {
            self.fences.poll()?;
            self.retire_ready_submissions(acc)?;
        }
        Ok(())
    }

    pub(crate) fn settle_submissions(&mut self, site: SettleSite, acc: &mut FrameAcc) -> Result<(), RenderError> {
        if self.has_in_flight() {
            self.fences.settle(site, None)?;
            self.retire_ready_submissions(acc)?;
        }
        Ok(())
    }

    fn retire_ready_submissions(&mut self, acc: &mut FrameAcc) -> Result<(), RenderError> {
        loop {
            let next = self.fences.order.borrow_mut().take_ready();
            let Some(flight) = next else { return Ok(()) };
            self.finish_submission(flight, acc).map_err(|e| RenderError::DeviceLost(format!("retiring a submission: {e}")))?;
        }
    }

    fn settle_pending_readback(&mut self, acc: &mut FrameAcc) -> Result<(), RenderError> {
        let pending_readback = self.fences.order.borrow().pending.iter().any(|f| {
            f.data.readback.as_ref().is_some_and(|(ranges, _)| !ranges.is_empty()) && !f.data.rep.skipped
        });
        if pending_readback {
            self.settle_submissions(SettleSite::Readback, acc)?;
        }
        Ok(())
    }

    /// Omit an Execute without changing the GPU submission numbers or consuming a fence slot.
    pub(crate) fn skip_execute(&mut self, writes: &[(u64, u64)], acc: &mut FrameAcc) -> Result<(), RenderError> {
        // Older GPU copy-back must land before this batch's completion lets the shim apply its stores.
        self.settle_pending_readback(acc)?;
        // The shim applies bottom-of-pipe stores as usual. Invalidate once-per-present staging so
        // a later Execute can see those stores, even if it already staged the slot in this present.
        for &(address, len) in writes {
            self.world.note_renderer_write(address, len);
        }
        Ok(())
    }

    /// Applies an object creation, release or view record.
    pub fn apply_object(&mut self, op: Opcode, id: ObjectId, call: &AnyCall<'_>, acc: &mut FrameAcc) -> Result<(), RenderError> {
        let t0 = thread_cpu_ns();
        match call {
            AnyCall::CreateResource(c) => {
                // Texture memory is read on the CPU (`textures.rs`): its pages are class S in a pool with class V. The same
                // test as the replay's prescan (`replay.rs`).
                if c.dimension >= 2 && c.address != 0 {
                    self.world.add_cpu_read_range(c.address, c.size.max(1));
                }
                self.objects.create_resource(id, *c)
            }
            AnyCall::CreateDescriptorHeap(c) => {
                // The heap's title memory is compared on the CPU at every sync (`descriptors.rs`): class S.
                if c.start != 0 {
                    self.world.add_cpu_read_range(c.start, u64::from(c.count) * u64::from(c.slot_bytes));
                }
                self.objects.heaps.insert(id, *c);
                if c.kind == 0 && c.count > 0 && c.flags & 1 != 0 {
                    self.mirror.heap(&self.dev, id, c)?;
                } else if c.kind == 1 && c.count > 0 && c.flags & 1 != 0 {
                    self.mirror.sampler_heap(id, c);
                }
            }
            AnyCall::CreateCommandSignature(c) => self.objects.define_signature(id, c),
            AnyCall::CreatePipeline(c) => {
                let def = PipelineDef::from_record(id, c);
                self.pipelines.define(def);
            }
            AnyCall::DefineView(v) => self.objects.define_view(
                v.index,
                ViewDef { generation: v.generation, kind: v.kind, resource: v.resource, counter: v.counter, desc: v.payload.iter().collect(), has_desc: v.has_desc != 0 },
            ),
            AnyCall::DefineShape(s) => {
                self.objects.shapes.insert(s.shape, *s);
            }
            AnyCall::ReleaseObject(_) => {
                if self.live.is_some() {
                    // Live: the host object goes when every submission handed out so far has finished.
                    self.retire.push(id, self.sub_no);
                    self.retire_ready();
                } else {
                    self.release_now(id);
                }
            }
            _ => {}
        }
        self.objects.created[(id.0 >> 24) as usize & 15] += u64::from(op.class() == tessera_proto::record::OpClass::Object && op != Opcode::ReleaseObject);
        acc.replay.objects += thread_cpu_ns() - t0;
        Ok(())
    }

    fn release_now(&mut self, id: ObjectId) {
        match id.kind() {
            Some(ObjectKind::Resource) => {
                // Nothing may name the image once it is destroyed: the refresh list, staged uploads and the dump list hold it.
                if let Some(img) = self.objects.existing_image(id) {
                    self.uploader.forget(&img);
                }
                self.drawn.remove(&id);
                self.objects.release_resource(&self.dev, id)
            }
            Some(ObjectKind::Pipeline) => self.pipelines.forget(id),
            Some(ObjectKind::DescriptorHeap) => {
                self.objects.heaps.remove(&id);
            }
            _ => {}
        }
    }

    /// Applies the releases whose submissions have finished (live mode). Returns how many were applied.
    pub fn retire_ready(&mut self) -> usize {
        let ready = self.retire.take_ready(self.done_sub);
        for id in &ready {
            self.release_now(*id);
        }
        self.retired.0 += ready.len() as u64;
        self.retired.1 = self.retire.peak;
        ready.len()
    }

    /// Releases that still wait for a submission.
    pub fn retire_pending(&self) -> usize {
        self.retire.len()
    }

    /// Records an externally established GPU completion and applies eligible releases.
    pub fn mark_done(&mut self, n: u32) {
        self.done_sub = self.done_sub.max(n);
        self.retire_ready();
    }

    /// The number of the last submission made.
    pub fn submissions_made(&self) -> u32 {
        self.sub_no
    }

    /// Runs one `Execute` of a trace: loads the recordings from the file, then [`Engine::execute_words`].
    pub fn execute(&mut self, file: &mut TraceFile, recordings: &[u32], acc: &mut FrameAcc) -> Result<SubmissionReport, RenderError> {
        let t = thread_cpu_ns();
        let mut all: Vec<Vec<u64>> = Vec::with_capacity(recordings.len());
        for &r in recordings {
            all.push(file.recording_words(r)?);
        }
        acc.replay.io += thread_cpu_ns() - t;
        let refs: Vec<&[u64]> = all.iter().map(Vec::as_slice).collect();
        self.execute_words(recordings, &refs, acc)
    }

    /// Runs one `Execute` whose recordings are in memory (`labels` name them in messages: trace recording ids or live
    /// tags): translates the recordings, mirrors the descriptors and submits. Replay and live depth one
    /// return a completed report; ring mode retires its report after the fence.
    pub fn execute_words(&mut self, recordings: &[u32], all: &[&[u64]], acc: &mut FrameAcc) -> Result<SubmissionReport, RenderError> {
        let d = self.dev.gpu.clone();
        let dev = d.device.clone();
        self.fences.timeout_ns.set(self.live.map_or(u64::MAX, |l| l.fence_timeout_ns));
        self.sub_no += 1;
        let skip_gpu = crate::breakdown::switches().submissions.contains(&self.sub_no);
        let mut rep = SubmissionReport { recordings: recordings.len() as u32, skipped: skip_gpu, ..Default::default() };
        // Live mode: the slots named from here on are staged again from title memory.
        self.world.begin_submission();
        // Ranges noted by a submission that failed before landing are not this one's.
        let _ = self.readback.take();
        crate::reachstat::arm();
        let mut sub_reach = crate::reachstat::SubmissionReach::default();

        // Pipelines the recordings name start building now, on the workers.
        let t = thread_cpu_ns();
        let scan = crate::periodic::Timed::new(crate::periodic::M::ScanNs);
        for words in all {
            for rec in tessera_proto::RecordReader::new(words).flatten() {
                match AnyCall::decode(rec.opcode, rec.args) {
                    Some(AnyCall::SetPipelineState(p)) => self.pipelines.need(p.pipeline),
                    Some(AnyCall::Reset(r)) => self.pipelines.need(r.pipeline),
                    Some(AnyCall::ResetX(r)) => self.pipelines.need(r.pipeline),
                    _ => {}
                }
            }
        }
        acc.replay.pipelines += thread_cpu_ns() - t;
        drop(scan);

        if self.ring_enabled() {
            // Land copy-back before another Execute can sample or overwrite those mirror pages.
            self.settle_pending_readback(acc)?;
            let reuse = self.fences.order.borrow().reuse_through();
            if let Some(n) = reuse {
                self.fences.settle(SettleSite::Reuse, Some(n))?;
                self.retire_ready_submissions(acc)?;
            }
        }
        let slot_index = self.fences.order.borrow().next_slot;
        let slot = &self.slots[slot_index];

        // Translate.
        let record_region = crate::periodic::Region::begin(self.world.stage_stats().ns);
        let ts = TsMarks::new(slot.query_pool, crate::breakdown::enabled());
        let mut used: Vec<ObjectId> = Vec::new();
        let mut used_samplers: Vec<ObjectId> = Vec::new();
        let mut cbs: Vec<vk::CommandBuffer> = Vec::new();
        let mut draw_log = Vec::new();
        let before = self.world.pool.mirror_stats().ensured_pages;
        // Per submission: what the GPU may write before a command, the CPU path's budget, the GPU clamp's budget words.
        self.indirect.written.replace(crate::indirect::WrittenSet::default());
        self.indirect.cpu_cost.set(0);
        if let Some(k) = &slot.clamp {
            k.begin_submission();
        }
        if let Some(k) = &slot.rects {
            k.begin_submission();
        }
        for (i, words) in all.iter().enumerate() {
            ts.recording.set(i as u32);
            let env = ListEnv { dev: &self.dev, world: &self.world, objects: &self.objects, pipelines: &self.pipelines, mirror: &self.mirror, ts: &ts, indirect: &self.indirect, clamp: slot.clamp.as_ref(), rects: slot.rects.as_ref(), live: self.live.map(|l| l.check), readback: &self.readback };
            let tr = translate_recording(&env, slot.cmd_pool, words)?;
            draw_log.extend(tr.draw_log);
            acc.replay.decode += tr.times.decode;
            acc.replay.translate += tr.times.translate;
            for h in &tr.used_heaps {
                if !used.contains(h) {
                    used.push(*h);
                }
            }
            for h in &tr.used_sampler_heaps {
                if !used_samplers.contains(h) {
                    used_samplers.push(*h);
                }
            }
            rep.records += tr.stats.records;
            rep.draws += tr.stats.draws + tr.stats.dispatches;
            rep.issued += tr.stats.issued;
            for (heap, first, ext, whole) in tr.reach {
                if whole {
                    self.reach.add_whole(heap);
                    sub_reach.add_whole(heap);
                } else if ext == u32::MAX {
                    self.reach.add_exact(heap, first);
                    sub_reach.add(heap, first, 1);
                } else if let Some(d) = self.objects.heaps.get(&heap) {
                    let (f, len) = crate::reach::window(first, ext, crate::reach::margin(), d.count);
                    self.reach.add(heap, f, len);
                    sub_reach.add(heap, f, len);
                }
            }
            for (id, img) in tr.drawn {
                self.drawn.entry(id).or_insert(img);
            }
            let s = acc.stats();
            s.add(&tr.stats);
            for r in &tr.drop_reasons {
                if !acc.drop_reasons.contains(r) && acc.drop_reasons.len() < 8 {
                    acc.drop_reasons.push(r.clone());
                }
            }
            cbs.push(tr.cb);
        }

        record_region.end(crate::periodic::M::RecordNs, self.world.stage_stats().ns);

        // Descriptors: mirror the heaps the lists set, converting and uploading the textures the draws can reach.
        let desc_region = crate::periodic::Region::begin(self.world.stage_stats().ns);
        let fresh = self.reach.settle();
        let fresh_exact = self.reach.settle_exact();
        for h in &used {
            if let Some(desc) = self.objects.heaps.get(h).copied() {
                // The reach of this submission alone bounds the heap read in `TESSERA_DESC_READ=reach` (`descread.rs`).
                let mut sub = sub_reach.take(*h);
                sub.settle();
                let st = self.mirror.sync(&self.dev, &self.world, &self.objects, &mut self.uploader, *h, &desc, &self.reach, &sub, fresh.get(h).map_or(&[][..], |v| &v[..]), fresh_exact.get(h).map_or(&[][..], |v| &v[..]))?;
                acc.replay.descriptors += st.ns;
                if let Some(m) = self.mirror.get(*h) {
                    let g = crate::reachstat::Geometry { start: m.start, count: m.count, slot_bytes: m.slot_bytes };
                    crate::reachstat::account(*h, g, &mut sub, self.reach.contains_whole(*h));
                }
                crate::periodic::add(crate::periodic::M::DescWrites, st.records_rewritten);
                crate::periodic::add(crate::periodic::M::DescChanged, st.slots_changed);
                if crate::drawlog::active() {
                    crate::drawlog::line(&format!(
                        "tessera-draw: p{} descriptor sync of heap #{:x}: {} slots changed, {} rewritten (kinds {:?}), {} cleared, {} unsupported; reasons {:?}{}",
                        crate::drawlog::present(),
                        h.index(),
                        st.slots_changed,
                        st.records_rewritten,
                        st.kinds,
                        st.slots_cleared,
                        st.records_unsupported,
                        st.reasons.iter().take(6).collect::<Vec<_>>(),
                        self.mirror.drawlog_unresolved(*h)
                    ));
                }
                acc.desc.add(&st);
            }
        }
        crate::reachstat::disarm();
        if self.live.is_none() {
            let t = &self.mirror.tex;
            let gib = |b: u64| b as f64 / f64::from(1u32 << 30);
            eprintln!(
                "tessera: textures reached by draws: {} charged ({:.2} GiB host estimate of {:.2} GiB budget), {} refused over the budget ({:.2} GiB); image memory handed out {:.2} GiB",
                t.made.get(),
                gib(t.used.get()),
                gib(t.limit),
                t.over.get(),
                gib(t.over_bytes.get()),
                gib(self.objects.image_bytes())
            );
            let tl = self.objects.tally.borrow();
            eprintln!(
                "tessera: image memory by class (driver size / budget estimate): textures {} images {:.2} / {:.2} GiB (of them {} repeat an earlier address+format+size: {:.2} GiB); render targets {} {:.2} / {:.2} GiB; depth {} {:.2} / {:.2} GiB; handed out {:.2} GiB in blocks of {:.2} GiB",
                tl.textures.0,
                gib(tl.textures.1),
                gib(tl.textures.2),
                tl.texture_repeats.0,
                gib(tl.texture_repeats.1),
                tl.targets.0,
                gib(tl.targets.1),
                gib(tl.targets.2),
                tl.depth.0,
                gib(tl.depth.1),
                gib(tl.depth.2),
                gib(self.objects.image_bytes()),
                gib(self.objects.image_block_bytes())
            );
        }
        for h in &used_samplers {
            if let Some(desc) = self.objects.heaps.get(h).copied() {
                let st = self.mirror.sync_samplers(&self.dev, &self.world, &self.objects, *h, &desc)?;
                acc.replay.descriptors += st.ns;
                crate::periodic::add(crate::periodic::M::DescWrites, st.records_rewritten);
                crate::periodic::add(crate::periodic::M::DescChanged, st.slots_changed);
                acc.desc.add(&st);
            }
        }
        desc_region.end(crate::periodic::M::DescNs, self.world.stage_stats().ns);
        for draw in &mut draw_log {
            use std::fmt::Write as _;
            for &(table, kind, offset, slot) in &draw.slots {
                let kind = if kind == 0 { "SRV" } else { "UAV" };
                let _ = write!(draw.text, " | {kind} table{table}+{offset}: ");
                if let (Some(heap), Some(slot)) = (draw.heap, slot) {
                    let report = self.mirror.drawlog_slot(&self.objects, heap, slot);
                    let _ = write!(draw.text, "heap #{:x}[{slot}] {report}", heap.index());
                } else {
                    draw.text.push_str("no view heap slot");
                }
            }
            eprintln!("{}", draw.text);
        }
        // Textures: what the sync converted goes to the GPU now, with the layout change of every new image.
        let t = thread_cpu_ns();
        // Live: textures whose title memory changed since they were converted are converted again (`textures.rs`).
        let refresh_region = crate::periodic::Region::begin(self.world.stage_stats().ns);
        let refresh_inner = crate::periodic::Region::begin(self.world.stage_stats().ns);
        self.uploader.refresh(&self.world);
        refresh_inner.end(crate::periodic::M::RefreshNs, self.world.stage_stats().ns);
        refresh_region.end(crate::periodic::M::DescNs, self.world.stage_stats().ns);
        self.check_fences()?;
        let pending = self.objects.take_pending();
        let uploaded = self.uploader.flush(&self.dev, &pending);
        self.check_fences()?;
        uploaded.map_err(RenderError::Device)?;
        acc.replay.textures += thread_cpu_ns() - t;
        let converted: u64 = self.uploader.stats.by_format.values().map(|f| f.converted).sum();
        acc.stats().textures_uploaded = converted;

        // Movie planes: read from title memory into staging buffers now; their copy is recorded below, in a command buffer that
        // runs first in this submission (`textures.rs`, module doc). Not with the GPU skipped or with `TESSERA_SPLIT`.
        self.uploader.prepare_planes(&self.dev, &self.world, self.sub_no, self.done_sub, !skip_gpu && std::env::var_os("TESSERA_SPLIT").is_none());

        // Binds of the mappings and of the ranges the draws and descriptors named.
        let t = wall_ns();
        let pending_binds = self.world.pool.pending_binds();
        self.check_fences()?;
        if pending_binds > 0 {
            // Binds can replace the pages an older submission still addresses, on a separate queue.
            settle_before_hazard(SettleSite::SparseBind)?;
            self.world.pool.flush_binds().map_err(|e| RenderError::Memory(format!("flush binds: {e}")))?;
        }
        rep.binds = self.world.pool.mirror_stats().ensured_pages - before;
        rep.bind_ns = wall_ns() - t;
        crate::periodic::add(crate::periodic::M::BindNs, rep.bind_ns);

        // Submit.
        let t = thread_cpu_ns();
        let t_submit_wall = wall_ns();
        let qp = slot.query_pool;
        // The pool is reset from the CPU (hostQueryReset), before the submission: a reset recorded in the first
        // command buffer wiped or raced the stamps of the recordings on RADV (runC-1, 2026-11-28: 20 of 23
        // submissions had no usable first-draw stamp, and the whole-submission pair read 0.003 ms).
        // SAFETY: this slot has retired before reuse.
        unsafe { dev.reset_query_pool(qp, 0, self.pool_queries) };
        let start = alloc_cb(&dev, slot.cmd_pool, |dv, cb| {
            // SAFETY: recording; the query pool is ours.
            unsafe { dv.cmd_write_timestamp2(cb, vk::PipelineStageFlags2::BOTTOM_OF_PIPE, qp, 0) }
        })?;
        let end = alloc_cb(&dev, slot.cmd_pool, |dv, cb| {
            // RADV writes a BOTTOM_OF_PIPE stamp with an end-of-pipe event that does not wait for compute waves unless the
            // `radv_flush_before_timestamp_write` option is on (off here; docs/research/14). A barrier whose source stage includes
            // ALL_COMMANDS makes it wait for compute and graphics (`radv_stage_flush`, Mesa 26.2.5).
            let mb = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
            // SAFETY: recording.
            unsafe {
                dv.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb));
                dv.cmd_write_timestamp2(cb, vk::PipelineStageFlags2::BOTTOM_OF_PIPE, qp, 1)
            }
        })?;
        let mut submit_list = vec![start];
        if self.uploader.has_plane_copies() {
            // After the timestamp and before every draw: the barrier that ends this buffer covers the later commands of the submission.
            submit_list.push(alloc_cb(&dev, slot.cmd_pool, |dv, cb| self.uploader.record_planes(dv, cb))?);
        }
        if !skip_gpu {
            submit_list.extend(cbs.iter().copied());
        }
        submit_list.push(end);
        if std::env::var_os("TESSERA_SPLIT").is_some() {
            // Debugging aid: each recording in a submission of its own, so a lost device names the recording.
            let waits: Vec<vk::Semaphore> = self.world.pool.take_bind_wait().into_iter().collect();
            let stages = vec![vk::PipelineStageFlags::ALL_COMMANDS; waits.len()];
            for (i, cb) in cbs.iter().enumerate() {
                let one = [*cb];
                let info = if i == 0 { vk::SubmitInfo::default().command_buffers(&one).wait_semaphores(&waits).wait_dst_stage_mask(&stages) } else { vk::SubmitInfo::default().command_buffers(&one) };
                let q = d.lock_queue();
                // SAFETY: debugging path; the command buffers are ended and the fence unsignalled.
                let r = unsafe { dev.queue_submit(*q, &[info], slot.fence).and_then(|()| dev.wait_for_fences(&[slot.fence], true, u64::MAX)) };
                drop(q);
                if let Err(e) = r {
                    return Err(RenderError::Device(format!("recording {} of this submission (trace recording {}): {e}", i, recordings[i])));
                }
                // SAFETY: the fence is signalled.
                unsafe { dev.reset_fences(&[slot.fence]).ok() };
            }
            // SAFETY: all submissions completed.
            unsafe { dev.reset_command_pool(slot.cmd_pool, vk::CommandPoolResetFlags::empty()).ok() };
            self.world.pool.recycle_bind_semaphores();
            acc.stats().submissions += 1;
            self.note_drawlog_targets(draw_log);
            return Ok(rep);
        }
        let waits: Vec<vk::Semaphore> = self.world.pool.take_bind_wait().into_iter().collect();
        let stages = vec![vk::PipelineStageFlags::ALL_COMMANDS; waits.len()];
        let info = [vk::SubmitInfo::default().command_buffers(&submit_list).wait_semaphores(&waits).wait_dst_stage_mask(&stages)];
        {
            let q = d.lock_queue();
            // SAFETY: the command buffers are ended; the fence is unsignalled; the semaphores come from the
            // pool's last flush.
            unsafe { dev.queue_submit(*q, &info, slot.fence) }.map_err(|e| {
                if self.ring_enabled() {
                    // A sparse-bind semaphore may already have been taken for this submit.
                    RenderError::DeviceLost(format!("vkQueueSubmit: {e}"))
                } else {
                    lost_or(e, "vkQueueSubmit")
                }
            })?;
        }
        acc.replay.submit += thread_cpu_ns() - t;
        self.last_submitted = self.sub_no;
        let submitted_at = wall_ns();
        let ack = || {
            if let Some(f) = self.after_submit.take() {
                f();
            }
        };
        let submitted = || crate::periodic::add(M::SubmitNs, wall_ns() - t_submit_wall);
        let readback = self.readback.on().then(|| self.readback.take());
        self.fences.order.borrow_mut().push(self.sub_no, slot.fence, submitted_at, PendingSubmission { rep, stamps: ts, commands: submit_list, readback });
        self.fences.order.borrow_mut().after_submit(ack, submitted, |f| self.fences.wait(f, None))
            .map_err(|e| RenderError::DeviceLost(format!("wait for the submission: {e}")))?;

        let rep = if self.slots.len() == 1 {
            let flight = self.fences.order.borrow_mut().take_ready().expect("the inline wait completed");
            self.finish_submission(flight, acc)?
        } else {
            // Live only uses the accumulated counters. The report is assembled at retirement.
            SubmissionReport::default()
        };
        if !skip_gpu {
            self.note_drawlog_targets(draw_log);
        }
        Ok(rep)
    }

    fn finish_submission(&mut self, flight: Flight<PendingSubmission>, acc: &mut FrameAcc) -> Result<SubmissionReport, RenderError> {
        let Flight { slot, number, wait_ns, data, .. } = flight;
        let PendingSubmission { mut rep, stamps: ts, commands: submit_list, readback } = data;
        let slot = &self.slots[slot];
        let d = &self.dev.gpu;
        let dev = &d.device;
        let skip_gpu = rep.skipped;
        self.done_sub = number;
        self.uploader.release_plane_buffers(self.done_sub);
        rep.wait_ns = wait_ns.expect("retirement follows the fence");
        acc.gpu_wait_ns += rep.wait_ns;
        if self.slots.len() == 1 {
            crate::periodic::add(M::FenceNs, rep.wait_ns);
        }
        if let Some((ranges, capped)) = readback {
            let t_rb = wall_ns();
            let mut o = if skip_gpu || !self.world.readback_ok() {
                crate::readback::Outcome::default()
            } else {
                crate::readback::land(&ranges, |a, l| self.world.read_gpu(a, l), |a, d| self.world.write_title(a, d))
            };
            o.capped = capped;
            crate::readback::record(&o, wall_ns() - t_rb);
        }
        let post = crate::periodic::Timed::new(crate::periodic::M::PostNs);
        if let Some(k) = &slot.clamp {
            let c = k.counts();
            if c.looked_at > 0 {
                eprintln!("tessera: indirect GPU clamp: {} records looked at, {} emptied as out of range, {} emptied for the budget, {} shortened, {} work units", c.looked_at, c.out_of_range, c.budget_emptied, c.shortened, c.work);
            }
        }
        let t = thread_cpu_ns();
        let n_q = if ts.bd { (ts.next.get() as usize).max(QUERIES as usize) } else { QUERIES as usize };
        // SAFETY: the submission is complete; nothing else uses the fence or the pool.
        unsafe {
            dev.reset_fences(&[slot.fence]).map_err(|e| RenderError::Device(format!("reset fence: {e}")))?;
            // Two words a query (value, availability): the stride is 16 bytes. (`get_query_pool_results::<u64>` would use a stride of 8
            // and let each query's availability word overwrite the next query's value: the cause of the wrong timer of 2026-11-28.)
            let mut res = vec![[0u64; 2]; n_q];
            // Queries no command wrote stay unavailable and the call answers NOT_READY with the rest filled in.
            match dev.get_query_pool_results(slot.query_pool, 0, &mut res, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WITH_AVAILABILITY) {
                Ok(()) | Err(vk::Result::NOT_READY) => {}
                Err(e) => return Err(RenderError::Device(format!("timestamps: {e}"))),
            }
            if std::env::var_os("TESSERA_TS_RAW").is_some() {
                let v: Vec<String> = (0..n_q).map(|i| if res[i][1] != 0 { format!("{}:{}", i, res[i][0]) } else { format!("{}:-", i) }).collect();
                eprintln!("tessera: ts raw bits {} period {} recs {}: {}", d.timestamp_bits, d.timestamp_period, rep.recordings, v.join(" "));
            }
            if d.timestamp_bits > 0 {
                let mask = if d.timestamp_bits >= 64 { u64::MAX } else { (1u64 << d.timestamp_bits) - 1 };
                // A stamp counts only when the driver says it is available and its value is not 0.
                let ok = |i: usize| res[i][1] != 0 && res[i][0] & mask != 0;
                let tick = |i: usize| res[i][0] & mask;
                let ns = |a: u64, b: u64| ((b.wrapping_sub(a) & mask) as f64 * f64::from(d.timestamp_period)) as u64;
                if ok(0) && ok(1) && tick(1) >= tick(0) {
                    rep.gpu_total_ns = ns(tick(0), tick(1));
                    rep.start_ns = (tick(0) as f64 * f64::from(d.timestamp_period)) as u64;
                    rep.end_ns = rep.start_ns + rep.gpu_total_ns;
                    rep.total_valid = true;
                    if ok(TS_FIRST_DRAW as usize) && tick(TS_FIRST_DRAW as usize) >= tick(0) && tick(TS_FIRST_DRAW as usize) <= tick(1) {
                        rep.gpu_title_ns = ns(tick(TS_FIRST_DRAW as usize), tick(1));
                        rep.abs_valid = true;
                    }
                }
            }
            if ts.bd && d.timestamp_bits > 0 && !skip_gpu {
                let mask = if d.timestamp_bits >= 64 { u64::MAX } else { (1u64 << d.timestamp_bits) - 1 };
                for g in ts.segs.borrow().iter() {
                    let (a, b) = (g.q0 as usize, g.q1 as usize);
                    let ns = (b != u32::MAX as usize && res[a][1] != 0 && res[b][1] != 0 && res[b][0] & mask >= res[a][0] & mask).then(|| (((res[b][0] & mask) - (res[a][0] & mask)) as f64 * f64::from(d.timestamp_period)) as u64);
                    rep.segments.push(g.report(ns));
                }
                rep.bd_barriers = ts.bd_barriers.get();
                rep.seg_overflow = ts.overflow.get();
            }
            if crate::breakdown::repeats(number) && !skip_gpu && rep.total_valid {
                self.repeat_submission(slot, &submit_list, &mut rep)?;
            }
            // The submission's command buffers are returned to the pool: its fence has signalled, so none is pending. A pool
            // reset alone keeps every buffer ever allocated (one per recording and two or three per submission), each with
            // its first command stream. `TESSERA_CB_FREE=0` leaves them, as before.
            static FREE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *FREE.get_or_init(|| std::env::var_os("TESSERA_CB_FREE").is_none_or(|v| v != "0")) {
                dev.free_command_buffers(slot.cmd_pool, &submit_list);
                crate::memprobe::cbs_freed(submit_list.len() as u64);
            }
            dev.reset_command_pool(slot.cmd_pool, vk::CommandPoolResetFlags::empty()).map_err(|e| RenderError::Device(format!("reset command pool: {e}")))?;
        }
        acc.gpu_pairs += u64::from(rep.total_valid);
        if rep.total_valid {
            acc.gpu_ns = acc.gpu_ns.saturating_add(rep.gpu_total_ns);
            acc.span_first_ns = Some(acc.span_first_ns.map_or(rep.start_ns, |f| f.min(rep.start_ns)));
            acc.span_last_ns = acc.span_last_ns.max(rep.end_ns);
        } else {
            acc.gpu_invalid += 1;
        }
        // The pool recycles all of its taken binary semaphores together.
        if !self.has_in_flight() {
            self.world.pool.recycle_bind_semaphores();
        }
        acc.replay.submit += thread_cpu_ns() - t;
        acc.stats().submissions += 1;
        drop(post);
        Ok(rep)
    }

    fn note_drawlog_targets(&mut self, draws: Vec<crate::drawlog::Draw>) {
        for id in draws.into_iter().flat_map(|draw| draw.targets) {
            if self.drawlog_targets.len() == crate::drawlog::MAX_TARGETS {
                break;
            }
            if !self.drawlog_targets.contains(&id) {
                self.drawlog_targets.push(id);
            }
        }
    }

    /// GPU nanoseconds between queries 0 and 1 of the pool after a completed submission, or `None` when a stamp was not read.
    fn read_pair_ns(&self, slot: &SubmissionSlot) -> Result<Option<u64>, RenderError> {
        let d = &self.dev.gpu;
        let mut res = vec![[0u64; 2]; 2];
        // SAFETY: the submission is complete; the pool is ours.
        match unsafe { self.dev.dev().get_query_pool_results(slot.query_pool, 0, &mut res, vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WITH_AVAILABILITY) } {
            Ok(()) | Err(vk::Result::NOT_READY) => {}
            Err(e) => return Err(RenderError::Device(format!("timestamps: {e}"))),
        }
        let mask = if d.timestamp_bits >= 64 { u64::MAX } else { (1u64 << d.timestamp_bits) - 1 };
        let ok = |i: usize| res[i][1] != 0 && res[i][0] & mask != 0;
        if !(ok(0) && ok(1)) || res[1][0] & mask < res[0][0] & mask {
            return Ok(None);
        }
        Ok(Some((((res[1][0] & mask) - (res[0][0] & mask)) as f64 * f64::from(d.timestamp_period)) as u64))
    }

    /// `TESSERA_REPEAT_FRAME=k`: runs the command buffers of the submission that just finished again, with nothing changed in between
    /// (no translation, no descriptor or memory change, no new object), so the work is the same and only the CPU gaps, the cold
    /// card and the first use of pipelines are gone. First `k` runs one at a time, each with its own fence, each timed by the
    /// same two stamps; then one queue submission holding `k` runs back to back. The clamp's budget words are cleared before
    /// each single run and not between the runs of the chained one (`chain_budget_emptied` says whether that mattered).
    /// Not the whole frame: the entry table of the clamp is rewritten by each submission, descriptor buffers and memory change
    /// between `Execute`s and released objects are destroyed, so a later submission's buffers cannot be replayed after the frame.
    fn repeat_submission(&self, slot: &SubmissionSlot, first: &[vk::CommandBuffer], rep: &mut SubmissionReport) -> Result<(), RenderError> {
        let k = crate::breakdown::repeat_count();
        let dev = self.dev.dev().clone();
        let d = self.dev.gpu.clone();
        let (start, end) = (first[0], first[first.len() - 1]);
        let body = &first[1..first.len() - 1];
        let run = |list: &[vk::CommandBuffer]| -> Result<(), RenderError> {
            if let Some(kit) = &slot.clamp {
                kit.reset_budget();
            }
            // SAFETY: the previous run was waited for; nothing else uses the pool or the fence.
            unsafe { dev.reset_query_pool(slot.query_pool, 0, self.pool_queries) };
            let info = [vk::SubmitInfo::default().command_buffers(list)];
            let q = d.lock_queue();
            // SAFETY: the command buffers were begun for simultaneous use and are not pending; the fence is unsignalled.
            let r = unsafe { dev.queue_submit(*q, &info, slot.fence) };
            drop(q);
            r.map_err(|e| RenderError::Device(format!("repeat submit: {e}")))?;
            // SAFETY: the fence belongs to the submission above.
            unsafe { dev.wait_for_fences(&[slot.fence], true, u64::MAX) }.map_err(|e| RenderError::Device(format!("repeat wait: {e}")))?;
            // SAFETY: signalled.
            unsafe { dev.reset_fences(&[slot.fence]) }.map_err(|e| RenderError::Device(format!("repeat reset fence: {e}")))
        };
        for _ in 0..k {
            run(first)?;
            rep.repeat_ns.push(self.read_pair_ns(slot)?.unwrap_or(0));
        }
        let mut chain = vec![start];
        for _ in 0..k {
            chain.extend_from_slice(body);
        }
        chain.push(end);
        if let Some(kit) = &slot.clamp {
            kit.reset_budget();
        }
        run(&chain)?;
        rep.chain_ns = self.read_pair_ns(slot)?.unwrap_or(0);
        rep.chain_k = k;
        rep.chain_budget_emptied = slot.clamp.as_ref().map_or(0, |c| c.counts().budget_emptied);
        Ok(())
    }

    /// Reads back mip 0 of the first layer of an image as the bytes of its format.
    fn readback(&self, img: &ImageObj, aspect: vk::ImageAspectFlags) -> Result<Vec<u8>, RenderError> {
        // The depth aspect of D32_SFLOAT and D32_SFLOAT_S8_UINT reads back as 32-bit floats, D16_UNORM as 16-bit values.
        let bpp = if aspect == vk::ImageAspectFlags::DEPTH { if img.format == vk::Format::D16_UNORM { 2 } else { 4 } } else { bytes_per_pixel(img.format) };
        let size = u64::from(img.width) * u64::from(img.height) * u64::from(bpp);
        let buf = self.dev.host_buffer(size, vk::BufferUsageFlags::TRANSFER_DST)?;
        let image = img.image;
        let (w, h) = (img.width, img.height);
        let region = vk::BufferImageCopy::default().image_subresource(vk::ImageSubresourceLayers::default().aspect_mask(aspect).layer_count(1)).image_extent(vk::Extent3D { width: w, height: h, depth: 1 });
        self.dev
            .gpu
            .one_shot(|dv, cb| {
                let mb = [vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .dst_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)];
                // SAFETY: recording; the image is in the general layout and the buffer is ours.
                unsafe {
                    dv.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb));
                    dv.cmd_copy_image_to_buffer(cb, image, vk::ImageLayout::GENERAL, buf.buffer, &[region]);
                    dv.cmd_pipeline_barrier2(cb, &vk::DependencyInfo::default().memory_barriers(&mb));
                }
            })
            .map_err(|e| RenderError::Device(format!("image readback: {e}")))?;
        Ok(buf.bytes()[..size as usize].to_vec())
    }

    /// Reads back the image of `resource` (a presented plane).
    pub fn read_image(&mut self, resource: ObjectId) -> Result<Option<Image>, RenderError> {
        let Some(img) = self.objects.image(&self.dev, resource) else { return Ok(None) };
        let bpp = bytes_per_pixel(img.format);
        let pixels = self.readback(&img, img.aspect)?;
        Ok(Some(Image { width: img.width, height: img.height, bytes_per_pixel: bpp, pixels }))
    }

    /// Reads back the presented image of `resource` as RGBA8 (the conversion of [`Engine::dump_targets`]: floats clamped to
    /// 0..1, no tone mapping). `None` when the resource is not a texture or its format has no conversion here. Waits for
    /// for the copy on the same queue as the writers.
    pub fn presented_rgba(&mut self, resource: ObjectId) -> Result<Option<Image>, RenderError> {
        let Some(img) = self.objects.image(&self.dev, resource) else { return Ok(None) };
        // A texture made just now (never used in a submission) still needs its move out of the undefined layout.
        let pending = self.objects.take_pending();
        self.uploader.flush(&self.dev, &pending).map_err(RenderError::Device)?;
        let aspect = if img.is_depth { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
        let raw = self.readback(&img, aspect)?;
        Ok(to_rgba8(&img, &raw).map(|pixels| Image { width: img.width, height: img.height, bytes_per_pixel: 4, pixels }))
    }

    /// The Vulkan image of a presented resource, ready to be copied (a texture made just now gets its move out of the
    /// undefined layout first). `None` when the resource is not a texture. The window copies the image from the general
    /// layout on the writers' queue with a GPU memory barrier (`present.rs`).
    pub fn presented_image(&mut self, resource: ObjectId) -> Result<Option<Rc<ImageObj>>, RenderError> {
        let Some(img) = self.objects.image(&self.dev, resource) else { return Ok(None) };
        let pending = self.objects.take_pending();
        self.uploader.flush(&self.dev, &pending).map_err(RenderError::Device)?;
        Ok(Some(img))
    }

    /// Diagnostics (`TESSERA_LIVE_DRAWLOG`): what the presented resource is and, when `content`, how many distinct values it holds.
    pub fn presented_report(&mut self, resource: ObjectId, content: bool) -> String {
        let Some(img) = self.objects.image(&self.dev, resource) else { return format!("presented resource #{:x}: no image can be made for it", resource.index()) };
        let mut s = format!(
            "presented resource #{:x}: {} {}x{} flags {:#x} drawn to {}; textures watched {:?}, converted again {}",
            resource.index(),
            crate::objects::format_label(img.format),
            img.width,
            img.height,
            img.flags,
            img.drawn_to.get(),
            self.uploader.watched(),
            self.uploader.refreshed
        );
        if content {
            s.push_str("; ");
            let line = self.content_line("present", resource, &img);
            s.push_str(&line);
        }
        s
    }

    /// Read the mip-zero colour attachments after the last submission of the present.
    pub(crate) fn log_intermediate_targets(&mut self, present: u64, presented: Option<ObjectId>, content: bool) {
        for id in std::mem::take(&mut self.drawlog_targets) {
            if !content || !crate::drawlog::has_room() || Some(id) == presented {
                continue;
            }
            let report = self.objects.existing_image(id).map_or_else(
                || format!("resource #{:x} has no live image", id.index()),
                |img| self.content_line("present", id, &img),
            );
            crate::drawlog::line(&format!("tessera-draw: p{present} TARGET {report}"));
        }
    }

    /// One `content` line for an image: how many distinct RGBA8 values it holds (as `dump_targets` converts it) and what share of
    /// the pixels differ from the commonest value. The dry run's `TESSERA_DRY_FLOW_CONTENT` reads these lines.
    fn content_line(&self, tag: &str, id: ObjectId, img: &ImageObj) -> String {
        let kind = if img.is_depth { "depth" } else { "color" };
        let aspect = if img.is_depth { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
        let name = format!("{kind}-{:06x}", id.index());
        let label = crate::objects::format_label(img.format);
        if !img.transitioned.get() || img.samples != 1 {
            return format!("content {name} {label} {}x{} unreadable: transitioned={} samples={} at={tag}", img.width, img.height, img.transitioned.get(), img.samples);
        }
        let raw = match self.readback(img, aspect) {
            Ok(r) => r,
            Err(e) => return format!("content {name} {label} {}x{} unreadable: {e} at={tag}", img.width, img.height),
        };
        let Some(rgba) = to_rgba8(img, &raw) else { return format!("content {name} {label} {}x{} unconverted at={tag}", img.width, img.height) };
        let mut counts: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
        for p in rgba.as_chunks::<4>().0 {
            *counts.entry(u32::from_le_bytes(*p)).or_default() += 1;
        }
        let total = (rgba.len() / 4).max(1) as f64;
        let (top, topn) = counts.iter().max_by_key(|(_, n)| **n).map_or((0, 0), |(k, n)| (*k, *n));
        format!("content {name} {label} {}x{} diff={:.5} distinct={} commonest={:08x} at={tag}", img.width, img.height, 1.0 - f64::from(topn) / total, counts.len(), top.swap_bytes())
    }

    /// `content` lines for every target drawn to so far (or only for `watch`, those that exist), tagged `tag`.
    pub fn measure_targets(&mut self, tag: &str, watch: Option<&[ObjectId]>) -> Vec<String> {
        let list: Vec<(ObjectId, Rc<ImageObj>)> = match watch {
            None => self.drawn.iter().map(|(k, v)| (*k, v.clone())).collect(),
            Some(w) => w.iter().filter_map(|id| self.objects.existing_image(*id).map(|i| (*id, i))).collect(),
        };
        list.iter().map(|(id, img)| self.content_line(tag, *id, img)).collect()
    }

    /// Writes every target that was drawn to as a PNG under `dir`: colour as it is (floats clamped to 0..1,
    /// no tone mapping), depth as grey scaled between its smallest and largest value. Returns one line per
    /// file with its name and size.
    pub fn dump_targets(&mut self, dir: &Path) -> Result<Vec<String>, RenderError> {
        let mut out = Vec::new();
        let drawn: Vec<(ObjectId, Rc<ImageObj>)> = self.drawn.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (id, img) in drawn {
            let kind = if img.is_depth { "depth" } else { "color" };
            let aspect = if img.is_depth { vk::ImageAspectFlags::DEPTH } else { vk::ImageAspectFlags::COLOR };
            let raw = match self.readback(&img, aspect) {
                Ok(r) => r,
                Err(e) => {
                    out.push(format!("{kind} {:?}#{}: readback failed: {e}", id.kind(), id.index()));
                    continue;
                }
            };
            let Some(rgba) = to_rgba8(&img, &raw) else {
                out.push(format!("{kind} #{} {} {}x{}: format has no image conversion here", id.index(), crate::objects::format_label(img.format), img.width, img.height));
                continue;
            };
            let name = format!("{kind}-{:06x}-{}-{}x{}", id.index(), crate::objects::format_label(img.format), img.width, img.height);
            let image = Image { width: img.width, height: img.height, bytes_per_pixel: 4, pixels: rgba };
            match crate::png::write_image(dir, &name, &image) {
                Ok(p) => out.push(format!("{} ({}x{}, {})", p.display(), img.width, img.height, crate::objects::format_label(img.format))),
                Err(e) => out.push(format!("{name}: {e}")),
            }
        }
        Ok(out)
    }
}

fn half(h: u16) -> f32 {
    let (s, e, m) = ((h >> 15) & 1, (h >> 10) & 0x1f, u32::from(h & 0x3ff));
    let v = match e {
        0 => (m as f32) * 2f32.powi(-24),
        31 => {
            if m == 0 { f32::INFINITY } else { f32::NAN }
        }
        _ => (1.0 + m as f32 / 1024.0) * 2f32.powi(i32::from(e) - 15),
    };
    if s == 1 { -v } else { v }
}

fn q(v: f32) -> u8 {
    if v.is_nan() { 0 } else { (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8 }
}

/// True when [`Engine::dump_targets`] can write a target of this Vulkan format (colour formats of `to_rgba8`, and depth).
pub fn dump_supported(f: vk::Format) -> bool {
    use vk::Format as F;
    is_depth_format(f)
        || matches!(
            f,
            F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB | F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB | F::R16G16B16A16_SFLOAT | F::R32G32B32A32_SFLOAT | F::A2B10G10R10_UNORM_PACK32 | F::B10G11R11_UFLOAT_PACK32 | F::R16G16_SFLOAT | F::R32_SFLOAT | F::R16_UNORM | F::R16_SFLOAT | F::R8_UNORM | F::R32_UINT
                | F::R8_UINT
                | F::R16_UINT
                | F::R8G8_UNORM
                | F::R32G32_UINT
                | F::R32G32_SFLOAT
                | F::R32G32B32A32_UINT
                | F::B5G5R5A1_UNORM_PACK16
        )
}

/// RGBA8 pixels of an image's bytes, or `None` for a format this does not convert.
fn to_rgba8(img: &ImageObj, raw: &[u8]) -> Option<Vec<u8>> {
    use vk::Format as F;
    let n = (img.width * img.height) as usize;
    let mut out = Vec::with_capacity(n * 4);
    let f32_at = |i: usize| f32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]);
    if is_depth_format(img.format) {
        let v: Vec<f32> = if img.format == vk::Format::D16_UNORM { raw[..n * 2].chunks(2).map(|p| f32::from(u16::from_le_bytes([p[0], p[1]])) / 65535.0).collect() } else { (0..n).map(f32_at).collect() };
        let (lo, hi) = v.iter().filter(|x| x.is_finite()).fold((f32::MAX, f32::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
        let span = (hi - lo).max(f32::MIN_POSITIVE);
        for x in v {
            let g = q((x - lo) / span);
            out.extend([g, g, g, 255]);
        }
        return Some(out);
    }
    match img.format {
        F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB => out.extend_from_slice(&raw[..n * 4]),
        F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB => {
            for p in raw[..n * 4].chunks(4) {
                out.extend([p[2], p[1], p[0], p[3]]);
            }
        }
        F::R16G16B16A16_SFLOAT => {
            for p in raw[..n * 8].chunks(8) {
                let c = |i: usize| half(u16::from_le_bytes([p[2 * i], p[2 * i + 1]]));
                out.extend([q(c(0)), q(c(1)), q(c(2)), 255]);
            }
        }
        F::R32G32B32A32_SFLOAT => {
            for i in 0..n {
                out.extend([q(f32_at(4 * i)), q(f32_at(4 * i + 1)), q(f32_at(4 * i + 2)), 255]);
            }
        }
        F::A2B10G10R10_UNORM_PACK32 => {
            for p in raw[..n * 4].chunks(4) {
                let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                let c = |s: u32| ((v >> s & 0x3ff) as f32 / 1023.0).min(1.0);
                out.extend([q(c(0)), q(c(10)), q(c(20)), 255]);
            }
        }
        F::B10G11R11_UFLOAT_PACK32 => {
            for p in raw[..n * 4].chunks(4) {
                let v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
                let f = |bits: u32, mant: u32, shift: u32| {
                    let e = v >> (shift + mant) & ((1 << (bits - mant)) - 1);
                    let m = (v >> shift) & ((1 << mant) - 1);
                    if e == 0 { m as f32 / (1 << mant) as f32 * 2f32.powi(-14) } else { (1.0 + m as f32 / (1 << mant) as f32) * 2f32.powi(e as i32 - 15) }
                };
                out.extend([q(f(11, 6, 0)), q(f(11, 6, 11)), q(f(10, 5, 22)), 255]);
            }
        }
        F::R16G16_SFLOAT => {
            for p in raw[..n * 4].chunks(4) {
                out.extend([q(half(u16::from_le_bytes([p[0], p[1]]))), q(half(u16::from_le_bytes([p[2], p[3]]))), 0, 255]);
            }
        }
        F::R32_SFLOAT => {
            for i in 0..n {
                let g = q(f32_at(i));
                out.extend([g, g, g, 255]);
            }
        }
        F::R16_UNORM => {
            for p in raw[..n * 2].chunks(2) {
                let g = (u16::from_le_bytes([p[0], p[1]]) >> 8) as u8;
                out.extend([g, g, g, 255]);
            }
        }
        F::R16_SFLOAT => {
            for p in raw[..n * 2].chunks(2) {
                let g = q(half(u16::from_le_bytes([p[0], p[1]])));
                out.extend([g, g, g, 255]);
            }
        }
        F::R8_UNORM => {
            for &g in &raw[..n] {
                out.extend([g, g, g, 255]);
            }
        }
        // Integer formats: each channel is scaled by the largest value of the image (a picture of where the values are, not their meaning).
        F::R8_UINT | F::R16_UINT | F::R32G32_UINT | F::R32G32B32A32_UINT => {
            let (bytes, chans) = match img.format {
                F::R8_UINT => (1, 1),
                F::R16_UINT => (2, 1),
                F::R32G32_UINT => (4, 2),
                _ => (4, 4),
            };
            let at = |p: usize, c: usize| -> u32 {
                let o = (p * chans + c) * bytes;
                (0..bytes).fold(0u32, |a, i| a | u32::from(raw[o + i]) << (8 * i))
            };
            let max = (0..n * chans).map(|i| at(i / chans, i % chans)).max().unwrap_or(1).max(1);
            let g = |v: u32| (u64::from(v) * 255 / u64::from(max)) as u8;
            for p in 0..n {
                match chans {
                    1 => {
                        let v = g(at(p, 0));
                        out.extend([v, v, v, 255]);
                    }
                    2 => out.extend([g(at(p, 0)), g(at(p, 1)), 0, 255]),
                    _ => out.extend([g(at(p, 0)), g(at(p, 1)), g(at(p, 2)), 255]),
                }
            }
        }
        F::R32G32_SFLOAT => {
            for i in 0..n {
                out.extend([q(f32_at(2 * i)), q(f32_at(2 * i + 1)), 0, 255]);
            }
        }
        F::R8G8_UNORM => {
            for p in raw[..n * 2].chunks(2) {
                out.extend([p[0], p[1], 0, 255]);
            }
        }
        F::B5G5R5A1_UNORM_PACK16 => {
            for p in raw[..n * 2].chunks(2) {
                let v = u16::from_le_bytes([p[0], p[1]]);
                let c = |s: u32| ((u32::from(v) >> s & 31) * 255 / 31) as u8;
                out.extend([c(10), c(5), c(0), 255]);
            }
        }
        F::R32_UINT => {
            let max = (0..n).map(|i| u32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]])).max().unwrap_or(1).max(1);
            for i in 0..n {
                let v = u32::from_le_bytes([raw[4 * i], raw[4 * i + 1], raw[4 * i + 2], raw[4 * i + 3]]);
                let g = (u64::from(v) * 255 / u64::from(max)) as u8;
                out.extend([g, g, g, 255]);
            }
        }
        _ => return None,
    }
    Some(out)
}

/// A device error: a lost device or an expired wait is [`RenderError::DeviceLost`], anything else [`RenderError::Device`].
fn lost_or(e: vk::Result, what: &str) -> RenderError {
    if e == vk::Result::ERROR_DEVICE_LOST || e == vk::Result::TIMEOUT {
        RenderError::DeviceLost(format!("{what}: {e}"))
    } else {
        RenderError::Device(format!("{what}: {e}"))
    }
}

fn alloc_cb(d: &ash::Device, pool: vk::CommandPool, record: impl FnOnce(&ash::Device, vk::CommandBuffer)) -> Result<vk::CommandBuffer, RenderError> {
    let e = |what: &str, r: vk::Result| RenderError::Device(format!("{what}: {r}"));
    // SAFETY: the pool is the engine's and is used by one thread only.
    unsafe {
        let cb = d
            .allocate_command_buffers(&vk::CommandBufferAllocateInfo::default().command_pool(pool).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1))
            .map_err(|r| e("allocate command buffer", r))?[0];
        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default().flags(crate::lists::cb_usage())).map_err(|r| e("begin", r))?;
        record(d, cb);
        d.end_command_buffer(cb).map_err(|r| e("end", r))?;
        Ok(cb)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let d = self.dev.dev();
        // SAFETY: the device is idle before anything is destroyed; the objects were made by this renderer.
        unsafe {
            let _ = d.device_wait_idle();
        }
        self.drawn.clear();
        self.slots.clear();
        self.objects.destroy_all(&self.dev);
    }
}

#[allow(dead_code)]
fn _unused(_: &[Rc<ImageObj>]) {
    let _ = record_transitions;
}

#[cfg(test)]
mod tests {
    use super::*;

    use tessera_proto::RecordWriter;
    use tessera_proto::calls::{CopyBufferRegion, Dispatch, DrawInstanced, ExecuteIndirect, ResolveSubresource, SetDescriptorHeaps, Write32BitValueBottomOfPipeX, Write64BitValueBottomOfPipeX};
    use tessera_proto::pack::Items;
    use tessera_proto::queue::CopyPageMappings;

    #[test]
    fn skip_force_defaults_to_safe() {
        for value in [None, Some("safe"), Some("invalid")] {
            assert_eq!(SkipForce::parse(value), SkipForce::Safe);
        }
        assert_eq!(SkipForce::parse(Some("copies")), SkipForce::Copies);
    }

    #[test]
    fn copies_policy_skips_dispatches_and_heap_bound_draws() {
        let mut buf = [0; 32];
        let mut w = RecordWriter::new(&mut buf);
        let heap = ObjectId::new(ObjectKind::DescriptorHeap, 1).unwrap();
        w.push_call(ObjectId::NULL, &Dispatch { x: 1, y: 1, z: 1 }).unwrap();
        w.push_call(ObjectId::NULL, &SetDescriptorHeaps { count: 1, heaps: [heap, ObjectId::NULL] }).unwrap();
        w.push_call(ObjectId::NULL, &DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 }).unwrap();
        let all = [w.as_words()];
        let objects = Objects::default();
        assert_eq!(classify_execute_for_skip(&all, &objects, SkipForce::Safe), Err("Dispatch"));
        assert_eq!(classify_execute_for_skip(&all, &objects, SkipForce::Copies), Ok(SkippedExecute { draws: 1, dispatches: 1, writes: Vec::new() }));
    }

    #[test]
    fn copies_policy_forces_a_recorded_page_mapping() {
        let mut buf = [0; 32];
        let mut w = RecordWriter::new(&mut buf);
        w.push_call(ObjectId::NULL, &CopyPageMappings { timestamp: 0, pool: 0x10000, pool_pages: 1, flags: 0, ranges: Items::Typed(&[]) }).unwrap();
        assert_eq!(classify_execute_for_skip(&[w.as_words()], &Objects::default(), SkipForce::Copies), Err("CopyPageMappings"));
    }

    #[test]
    fn skipped_recordings_keep_bottom_of_pipe_ranges_in_order() {
        let mut first = [0; 32];
        let mut second = [0; 32];
        let mut a = RecordWriter::new(&mut first);
        let mut b = RecordWriter::new(&mut second);
        a.push_call(ObjectId::NULL, &DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 }).unwrap();
        a.push_call(ObjectId::NULL, &Write32BitValueBottomOfPipeX { address: 0x2000, value: 1, flush: 0, flags: 0 }).unwrap();
        b.push_call(ObjectId::NULL, &Write64BitValueBottomOfPipeX { address: 0x1000, value: 2, flush: 0, flags: 0 }).unwrap();
        for force in [SkipForce::Safe, SkipForce::Copies] {
            assert_eq!(
                classify_execute_for_skip(&[a.as_words(), b.as_words()], &Objects::default(), force),
                Ok(SkippedExecute { draws: 1, dispatches: 0, writes: vec![(0x2000, 4), (0x1000, 8)] }),
            );
        }
    }

    #[test]
    fn both_policies_force_copies_and_resolves_but_only_safe_forces_indirect() {
        let mut buf = [0; 32];
        let mut w = RecordWriter::new(&mut buf);
        let src = ObjectId::new(ObjectKind::Resource, 1).unwrap();
        let dst = ObjectId::new(ObjectKind::Resource, 2).unwrap();
        let objects = Objects::default();
        w.push_call(ObjectId::NULL, &CopyBufferRegion { dst, src, dst_offset: 0, src_offset: 0, len: 4 }).unwrap();
        for force in [SkipForce::Safe, SkipForce::Copies] {
            assert_eq!(classify_execute_for_skip(&[&[], w.as_words()], &objects, force), Err("CopyBufferRegion"));
        }
        let mut w = RecordWriter::new(&mut buf);
        w.push_call(ObjectId::NULL, &ResolveSubresource { dst, src, dst_subresource: 0, src_subresource: 0, format: 28 }).unwrap();
        for force in [SkipForce::Safe, SkipForce::Copies] {
            assert_eq!(classify_execute_for_skip(&[w.as_words()], &objects, force), Err("ResolveSubresource"));
        }
        let mut w = RecordWriter::new(&mut buf);
        let sig = ObjectId::new(ObjectKind::CommandSignature, 1).unwrap();
        w.push_call(ObjectId::NULL, &ExecuteIndirect { signature: sig, arguments: src, count: ObjectId::NULL, max_count: 1, arg_offset: 0, count_offset: 0 }).unwrap();
        assert_eq!(classify_execute_for_skip(&[w.as_words()], &objects, SkipForce::Safe), Err("ExecuteIndirect"));
        assert_eq!(classify_execute_for_skip(&[w.as_words()], &objects, SkipForce::Copies), Ok(SkippedExecute { draws: 1, ..Default::default() }));
    }

    #[test]
    fn a_draw_with_a_potentially_writable_heap_forces_its_execute() {
        let mut buf = [0; 32];
        let mut w = RecordWriter::new(&mut buf);
        let heap = ObjectId::new(ObjectKind::DescriptorHeap, 1).unwrap();
        w.push_call(ObjectId::NULL, &SetDescriptorHeaps { count: 1, heaps: [heap, ObjectId::NULL] }).unwrap();
        w.push_call(ObjectId::NULL, &DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 }).unwrap();
        assert_eq!(classify_execute_for_skip(&[w.as_words()], &Objects::default(), SkipForce::Safe), Err("graphics_uav_possible"));
    }

    #[test]
    fn a_release_waits_for_the_submissions_that_were_out_when_it_arrived() {
        let id = |n| ObjectId::new(ObjectKind::Resource, n).unwrap();
        let mut r = RetireList::default();
        r.push(id(1), 3);
        r.push(id(2), 5);
        r.push(id(3), 3);
        assert_eq!(r.take_ready(2), Vec::<ObjectId>::new());
        assert_eq!(r.take_ready(3), vec![id(1), id(3)]);
        assert_eq!(r.len(), 1);
        assert_eq!(r.peak, 3);
        assert_eq!(r.take_ready(9), vec![id(2)]);
        assert!(r.is_empty());
    }
}

#[cfg(test)]
mod fence_tests {
    use super::*;
    use ash::vk::Handle;

    #[test]
    fn slots_rotate_and_wait_only_for_the_oldest_on_reuse() {
        for depth in [2, 3] {
            let mut order = FlightOrder::new(depth);
            for n in 1..=depth as u32 {
                assert_eq!(order.next_slot, n as usize - 1);
                assert_eq!(order.reuse_through(), None);
                order.push(n, vk::Fence::from_raw(u64::from(n)), 0, ());
            }
            assert_eq!(order.next_slot, 0);
            assert_eq!(order.reuse_through(), Some(1));
            assert!(order.take_ready().is_none());
            let mut waited = Vec::new();
            let mut wait = |flight: &Flight<()>| {
                waited.push(flight.fence.as_raw());
                Ok(1)
            };
            order.wait_through(1, &mut wait).unwrap();
            assert_eq!(order.take_ready().unwrap().number, 1);
            assert!(order.take_ready().is_none());
            order.push(depth as u32 + 1, vk::Fence::from_raw(depth as u64 + 1), 0, ());
            assert_eq!(order.next_slot, 1);
            order.wait_through(depth as u32 + 1, wait).unwrap();
            for n in 2..=depth as u32 + 1 {
                assert_eq!(order.take_ready().unwrap().number, n);
            }
            assert_eq!(waited, (1..=depth as u64 + 1).collect::<Vec<_>>());
        }
    }

    #[test]
    fn hazard_hook_waits_before_writing_only_with_a_pending_fence() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let fence = vk::Fence::from_raw(1);
        let log = events.clone();
        let fences = Rc::new(FlightFences {
            query: Box::new(move |f, timeout| {
                assert_eq!(f, fence);
                assert!(timeout.is_some());
                log.borrow_mut().push("wait");
                Ok(true)
            }),
            order: RefCell::new(FlightOrder::new(2)),
            fault: Cell::new(None),
            timeout_ns: Cell::new(u64::MAX),
        });
        let _scope = HazardScope(ACTIVE_FENCES.with(|active| active.replace(Some(fences.clone()))));
        let write = || {
            settle_before_hazard(SettleSite::StageWrite).unwrap();
            events.borrow_mut().push("write");
        };
        write();
        fences.order.borrow_mut().push(1, fence, wall_ns(), PendingSubmission {
            rep: SubmissionReport::default(),
            stamps: TsMarks::new(vk::QueryPool::null(), false),
            commands: Vec::new(),
            readback: None,
        });
        write();
        write();
        assert_eq!(*events.borrow(), ["write", "wait", "write", "write"]);
    }

    #[test]
    fn unset_preserves_submit_ack_wait_and_retire_order() {
        for value in [None, Some("0"), Some("1"), Some("invalid"), Some("2"), Some("3")] {
            let events = RefCell::new(vec!["submit"]);
            let mut order = FlightOrder::new(fence_ring_depth(value));
            order.push(1, vk::Fence::null(), 0, ());
            order.after_submit(
                || events.borrow_mut().push("ack"),
                || events.borrow_mut().push("submit timing"),
                |_| {
                    events.borrow_mut().push("wait");
                    Ok(1)
                },
            ).unwrap();
            if order.take_ready().is_some() {
                events.borrow_mut().push("retire");
            }
            if matches!(value, Some("2" | "3")) {
                assert_eq!(*events.borrow(), ["submit", "ack", "submit timing"]);
            } else {
                assert_eq!(*events.borrow(), ["submit", "ack", "submit timing", "wait", "retire"]);
            }
        }
    }
}
