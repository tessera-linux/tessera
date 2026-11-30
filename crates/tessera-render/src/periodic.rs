//! The native side's own cost per period (`docs/research/36-period-cost.md`).
//!
//! Every N presents (`TESSERA_LIVE_COST_EVERY`, default 60, 0 = off) the live renderer logs one line that starts with
//! [`PREFIX`] and holds the *deltas* since the previous line: counts, bytes and wall milliseconds. Nothing in it is cumulative.
//!
//! The figures come from process-wide atomic counters ([`add`], [`Region`]): a relaxed `fetch_add` per measured step, no lock,
//! no allocation. Values that the engine already keeps (the copy stage's `StageStats`, the draw counts) are copied into a
//! [`Snapshot`] by the caller, so the copy stage itself carries no counter code.
//!
//! The batch is what the live thread does for one queue operation (definitions, `Execute`, `Present`). The parts below are
//! disjoint wall times inside it; `unaccounted_ms` is the batch time minus their sum (it can be a little negative when a part
//! also ran outside the measured steps). Pipeline and shader work runs on worker threads, overlaps the batch and is not in the sum.

use crate::stats::wall_ns;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// The first word of every line this module makes, for `grep`.
pub const PREFIX: &str = "tessera-cost:";
/// The first word of the descriptor-write line, for `grep`.
pub const DESC_PREFIX: &str = "tessera-desc:";
/// Presents per line when the environment says nothing.
pub const DEFAULT_EVERY: u64 = 60;
/// The environment switch: presents per line, 0 for none.
pub const ENV_EVERY: &str = "TESSERA_LIVE_COST_EVERY";

/// One measured quantity. Counts and bytes are plain. `*Ns` are wall nanoseconds unless stated otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum M {
    // Set by the caller from its own state (not atomics).
    /// Presents seen.
    Presents,
    /// `Execute` records seen.
    Executes,
    /// Presents selected for rendering.
    PresentsRendered,
    /// Presents skipped by the live cadence.
    PresentsSkipped,
    /// Executes omitted in skipped presents.
    ExecutesSkipped,
    /// Executes still run in skipped presents because they may have persistent effects.
    ExecutesForced,
    /// Draw-class records omitted in skipped Executes, including ExecuteIndirect.
    SkippedDraws,
    /// Direct compute-dispatch records omitted in skipped Executes.
    SkippedDispatches,
    /// Renderer thread CPU nanoseconds processing batches in skipped present windows.
    SkippedPresentCpuNs,
    /// Wall clock, nanoseconds.
    WallNs,
    /// Copy stage: slots named.
    CopySlots,
    /// Copy stage: slots whose title bytes were read.
    CopyRead,
    /// Copy stage: slots read and equal to the last copy.
    CopyUnchanged,
    /// Copy stage: slots written into a pool page.
    CopyCopied,
    /// Copy stage: nanoseconds.
    CopyNs,
    /// Copy stage: slots read that an earlier submission of the same present had read.
    CopyReread,
    /// Of them, slots whose title bytes had changed (what once-per-present staging would have served stale).
    CopyRereadChanged,
    /// Copy stage: slots not read because the site stages once per present.
    CopyServed,
    /// Draws (all kinds).
    Draws,
    /// Dispatches.
    Dispatches,
    /// Draws and dispatches that reached the GPU.
    Issued,
    /// GPU timestamp intervals summed over retired submissions.
    GpuNs,
    /// Draws and dispatches dropped.
    Dropped,
    // Atomic counters, added to from the steps themselves.
    /// Whole batches, live thread, wall.
    BatchNs,
    /// Object and view definition records.
    DefsNs,
    /// The scan that starts pipeline builds.
    ScanNs,
    /// Recordings turned into Vulkan commands (copy stage and nothing else taken out).
    RecordNs,
    /// Descriptor mirror, texture conversion, upload and copy stage taken out.
    DescNs,
    /// Descriptor records rewritten.
    DescWrites,
    /// Descriptor slots whose bytes changed.
    DescChanged,
    /// Texture conversions (CPU de-tiling).
    TexConvN,
    /// Their wall nanoseconds.
    TexConvNs,
    /// Converted bytes.
    TexConvBytes,
    /// Texture upload flushes.
    TexUpN,
    /// Their wall nanoseconds (host copy, queue submission and the wait).
    TexUpNs,
    /// Bytes uploaded.
    TexUpBytes,
    /// Page bindings flushed.
    BindNs,
    /// Command buffers made, queue lock taken, `vkQueueSubmit`.
    SubmitNs,
    /// Waiting for the submission's fence.
    FenceNs,
    /// After the wait: fence reset, timestamp read, command pool reset.
    PostNs,
    /// Showing the picture in the window (acquire, copy, present).
    PresentNs,
    /// Reading the picture back and writing it to a file.
    PictureNs,
    /// Applying releases whose submissions finished.
    RetireNs,
    /// Pipeline builds finished (worker threads).
    PipeN,
    /// Their wall nanoseconds, summed over workers.
    PipeNs,
    /// Shader conversions or cache loads (worker threads).
    ShaderN,
    /// Their wall nanoseconds, summed over workers (inside `PipeNs`).
    ShaderNs,
    /// Inside `DescNs`: the comparison of heap memory with the shadow (copy stage taken out).
    DescCmpNs,
    /// Inside `DescNs`: picking and ordering the changed slots.
    DescPrepNs,
    /// Inside `DescNs`: decoding the changed slots and writing their descriptors (texture conversion and copy stage taken out).
    DescWriteNs,
    /// Inside `DescNs`: the texture refresh pass (its own hashing and bookkeeping; copy stage and conversion taken out).
    RefreshNs,
    /// Heap parts (64 KiB) the descriptor comparison looked at.
    DescParts,
    /// Of them, parts skipped because nothing that backs them changed since their last comparison.
    DescPartsSkipped,
    /// Movie planes read from title memory into a staging buffer, and copied in the submission (`textures.rs`).
    PlaneN,
    /// Bytes of title memory they read.
    PlaneBytes,
    /// Their wall nanoseconds (the reads and the buffer pool; the copy runs on the GPU in the submission).
    PlaneNs,
    /// `vkGetDescriptorEXT` calls for buffer descriptors written by the descriptor sync.
    GetBufN,
    /// Their wall nanoseconds (one clock pair per call).
    GetBufNs,
    /// `vkGetDescriptorEXT` calls for sampled and storage image descriptors.
    GetImgN,
    /// Their wall nanoseconds (one clock pair per call).
    GetImgNs,
    /// `ensure_range` calls made by buffer descriptor writes (skipped repeats included).
    EnsureN,
    /// Their wall nanoseconds with the copy stage taken out (`note_gpu_range` and `ensure_bound`); skipped repeats cost none.
    EnsureRestNs,
    /// Distinct (address, range) pairs those calls named, summed over syncs (one count per sync and pair).
    EnsurePairs,
    /// Calls skipped because the pair was already ensured in the same sync (`TESSERA_DESC_ENSURE_DEDUP=1`).
    EnsureSkipped,
    /// Distinct (descriptor type, address, range, format) keys of buffer descriptor writes, summed over syncs.
    DescKeys,
    /// Changed slots whose new descriptor bytes equal the bytes the slot held before the rewrite.
    DescSame,
    /// Ring fences explicitly waited on.
    SettleN,
    /// Wall time inside those waits, included in FenceNs.
    SettleNs,
    /// Ring waits inside stage's inclusive timer.
    SettleInCopyNs,
    /// First observed at slot reuse.
    SettleReuse,
    /// First observed at the copy stage.
    SettleStageWrite,
    /// First observed at another mirror write.
    SettleMirrorWrite,
    /// First observed at a CPU mirror read.
    SettleMirrorRead,
    /// First observed at a descriptor write.
    SettleDescriptors,
    /// First observed at texture upload.
    SettleTextureUpload,
    /// First observed at sparse binds.
    SettleSparseBind,
    /// First observed at the next Execute needs landed copy-back.
    SettleReadback,
    /// First observed at an object release.
    SettleRelease,
    /// First observed at a Signal.
    SettleSignal,
    /// First observed at shutdown.
    SettleShutdown,
    /// First observed at a nonblocking poll.
    SettlePoll,
}

/// What first required an in-flight submission to finish. Poll is a completed fence with no wait.
#[derive(Clone, Copy)]
pub(crate) enum SettleSite {
    Reuse,
    StageWrite,
    MirrorWrite,
    MirrorRead,
    Descriptors,
    TextureUpload,
    SparseBind,
    Readback,
    Release,
    Signal,
    Shutdown,
    Poll,
}

impl SettleSite {
    const ALL: [(Self, &'static str); 12] = [
        (Self::Reuse, "reuse"), (Self::StageWrite, "stage_write"), (Self::MirrorWrite, "mirror_write"),
        (Self::MirrorRead, "mirror_read"), (Self::Descriptors, "descriptors"), (Self::TextureUpload, "tex_upload"),
        (Self::SparseBind, "sparse_bind"), (Self::Readback, "readback"), (Self::Release, "release"),
        (Self::Signal, "signal"), (Self::Shutdown, "shutdown"), (Self::Poll, "poll"),
    ];

    fn counter(self) -> M {
        match self {
            Self::Reuse => M::SettleReuse,
            Self::StageWrite => M::SettleStageWrite,
            Self::MirrorWrite => M::SettleMirrorWrite,
            Self::MirrorRead => M::SettleMirrorRead,
            Self::Descriptors => M::SettleDescriptors,
            Self::TextureUpload => M::SettleTextureUpload,
            Self::SparseBind => M::SettleSparseBind,
            Self::Readback => M::SettleReadback,
            Self::Release => M::SettleRelease,
            Self::Signal => M::SettleSignal,
            Self::Shutdown => M::SettleShutdown,
            Self::Poll => M::SettlePoll,
        }
    }

    pub(crate) fn observed(self) {
        add(self.counter(), 1);
    }

    pub(crate) fn waited(self, ns: u64) {
        self.observed();
        add(M::SettleN, 1);
        add(M::SettleNs, ns);
        add(M::FenceNs, ns);
        if matches!(self, Self::StageWrite) {
            add(M::SettleInCopyNs, ns);
        }
    }
}

/// Number of quantities.
pub const COUNT: usize = M::SettlePoll as usize + 1;
/// The first atomic one.
const FIRST_ATOMIC: usize = M::BatchNs as usize;

static CELLS: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];

/// Adds `v` to counter `m`. Callers set the non-atomic ones through [`Snapshot::set`] instead.
#[inline]
pub fn add(m: M, v: u64) {
    debug_assert!(m as usize >= FIRST_ATOMIC);
    CELLS[m as usize].fetch_add(v, Ordering::Relaxed);
}

/// The current value of an atomic counter.
#[inline]
pub fn get(m: M) -> u64 {
    CELLS[m as usize].load(Ordering::Relaxed)
}

/// A step whose wall time goes to `m` when it is dropped (the early `?` returns included).
pub struct Timed(M, u64);

impl Timed {
    /// Starts timing.
    #[inline]
    pub fn new(m: M) -> Timed {
        Timed(m, wall_ns())
    }
}

impl Drop for Timed {
    fn drop(&mut self) {
        add(self.0, wall_ns().saturating_sub(self.1));
    }
}

/// A step that contains other measured steps (the copy stage, texture conversion and upload). Its own time is its wall time
/// minus what those did in the meantime, so the parts of the batch do not overlap. The measured steps all run on the live
/// thread, so the counters change only through this step's own calls.
pub struct Region {
    t: u64,
    nested: u64,
}

impl Region {
    /// Starts; `copy_ns` is the copy stage's total nanoseconds now.
    #[inline]
    pub fn begin(copy_ns: u64) -> Region {
        Region { t: wall_ns(), nested: nested_ns(copy_ns) }
    }

    /// Ends and adds the exclusive time to `m`; `copy_ns` is the copy stage's total nanoseconds now.
    #[inline]
    pub fn end(self, m: M, copy_ns: u64) {
        add(m, exclusive(wall_ns().saturating_sub(self.t), self.nested, nested_ns(copy_ns)));
    }
}

/// `wall` minus the growth of the nested counters from `before` to `after` (never below 0).
fn exclusive(wall: u64, before: u64, after: u64) -> u64 {
    wall.saturating_sub(after.saturating_sub(before))
}

fn nested_ns(copy_ns: u64) -> u64 {
    copy_ns + get(M::TexConvNs) + get(M::TexUpNs) + get(M::SettleNs).saturating_sub(get(M::SettleInCopyNs))
}

/// All quantities at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    v: [u64; COUNT],
}

impl Snapshot {
    /// The atomic counters now; the caller then fills the rest with [`Snapshot::set`].
    pub fn capture() -> Snapshot {
        let mut v = [0u64; COUNT];
        for (i, c) in CELLS.iter().enumerate().skip(FIRST_ATOMIC) {
            v[i] = c.load(Ordering::Relaxed);
        }
        Snapshot { v }
    }

    /// A snapshot of nothing but these values (tests).
    pub fn from_values(values: &[(M, u64)]) -> Snapshot {
        let mut s = Snapshot { v: [0; COUNT] };
        for (m, x) in values {
            s.set(*m, *x);
        }
        s
    }

    /// Sets one value.
    pub fn set(&mut self, m: M, x: u64) {
        self.v[m as usize] = x;
    }

    /// One value.
    pub fn get(&self, m: M) -> u64 {
        self.v[m as usize]
    }

    /// What changed since `earlier`. A value that went down (a counter that restarted) counts as 0.
    pub fn since(&self, earlier: &Snapshot) -> Snapshot {
        let mut v = [0u64; COUNT];
        for (i, x) in v.iter_mut().enumerate() {
            *x = self.v[i].saturating_sub(earlier.v[i]);
        }
        Snapshot { v }
    }
}

/// The reading of the environment switch: `None` or garbage gives the default, `0` gives off.
pub fn parse_every(text: Option<&str>) -> u64 {
    text.and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(DEFAULT_EVERY)
}

/// Presents per line from the environment.
pub fn every_from_env() -> u64 {
    parse_every(std::env::var(ENV_EVERY).ok().as_deref())
}

/// When a line is due and what it holds.
#[derive(Debug)]
pub struct PeriodClock {
    every: u64,
    last: Snapshot,
}

impl PeriodClock {
    /// A clock whose first period starts at `start`; `every` 0 is off.
    pub fn new(every: u64, start: Snapshot) -> PeriodClock {
        PeriodClock { every, last: start }
    }

    /// True when `every` presents passed since the last line.
    pub fn due(&self, presents: u64) -> bool {
        self.every > 0 && presents.saturating_sub(self.last.get(M::Presents)) >= self.every
    }

    /// Closes the period at `now` and returns its deltas.
    pub fn take(&mut self, now: Snapshot) -> Snapshot {
        let d = now.since(&self.last);
        self.last = now;
        d
    }
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// The batch time minus the sum of its disjoint parts, in milliseconds.
pub fn unaccounted_ms(d: &Snapshot) -> f64 {
    let parts = d.get(M::DefsNs)
        + d.get(M::ScanNs)
        + d.get(M::RecordNs)
        + d.get(M::CopyNs).saturating_sub(d.get(M::SettleInCopyNs))
        + d.get(M::DescNs)
        + d.get(M::TexConvNs)
        + d.get(M::TexUpNs)
        + d.get(M::PlaneNs)
        + d.get(M::BindNs)
        + d.get(M::SubmitNs)
        + d.get(M::FenceNs)
        + d.get(M::PostNs)
        + d.get(M::PresentNs)
        + d.get(M::PictureNs)
        + d.get(M::RetireNs);
    (d.get(M::BatchNs) as f64 - parts as f64) / 1e6
}

/// The line for one period's deltas `d` (no newline). Keys are `key=value`, in a fixed order; `tools/run-summary.sh` reads them.
pub fn format_line(first_present: u64, d: &Snapshot) -> String {
    let mut s = String::with_capacity(900);
    let g = |m| d.get(m);
    let per_present = |m| g(m) as f64 / g(M::Presents).max(1) as f64;
    let before_record = g(M::SettleReuse) + g(M::SettleReadback) + g(M::SettleRelease) + g(M::SettleSignal);
    let first = SettleSite::ALL.map(|(site, name)| format!("{name}:{}", g(site.counter()))).join(",");
    let _ = write!(
        s,
        "{PREFIX} at_present={} presents={} executes={} wall_ms={:.1} batch_ms={:.1} idle_ms={:.1} \
         copy_ms={:.1} copy_slots={} copy_read={} copy_changed={} copy_bytes={} copy_reread={} copy_reread_changed={} copy_served={} \
         pipe_n={} pipe_ms={:.1} shader_n={} shader_ms={:.1} \
         texconv_n={} texconv_ms={:.1} texconv_bytes={} texup_n={} texup_ms={:.1} texup_bytes={} \
         desc_writes={} desc_changed={} desc_ms={:.1} record_ms={:.1} defs_ms={:.1} scan_ms={:.1} bind_ms={:.1} \
         submit_ms={:.1} fence_ms={:.1} gpu_ms={:.1} settle_n={} settle_ms={:.1} settle_before_record_n={before_record} settle_first={} post_ms={:.1} present_ms={:.1} picture_ms={:.1} retire_ms={:.1} \
         desc_cmp_ms={:.1} desc_prep_ms={:.1} desc_write_ms={:.1} refresh_ms={:.1} desc_parts={} desc_parts_skipped={} \
         draws={} dispatches={} issued={} dropped={} plane_n={} plane_bytes={} plane_ms={:.1} unaccounted_ms={:.1} \
         presents_rendered={} presents_skipped={} executes_skipped={} skip_forced={} skipped_present_cpu_ms={:.1} \
         skipped_draws={} skipped_dispatches={} skipped_draws_per_present={:.1} skipped_dispatches_per_present={:.1}",
        first_present,
        g(M::Presents),
        g(M::Executes),
        ms(g(M::WallNs)),
        ms(g(M::BatchNs)),
        ms(g(M::WallNs)) - ms(g(M::BatchNs)),
        ms(g(M::CopyNs).saturating_sub(g(M::SettleInCopyNs))),
        g(M::CopySlots),
        g(M::CopyRead),
        g(M::CopyRead).saturating_sub(g(M::CopyUnchanged)),
        g(M::CopyCopied) * tessera_proto::PAGE_SIZE,
        g(M::CopyReread),
        g(M::CopyRereadChanged),
        g(M::CopyServed),
        g(M::PipeN),
        ms(g(M::PipeNs)),
        g(M::ShaderN),
        ms(g(M::ShaderNs)),
        g(M::TexConvN),
        ms(g(M::TexConvNs)),
        g(M::TexConvBytes),
        g(M::TexUpN),
        ms(g(M::TexUpNs)),
        g(M::TexUpBytes),
        g(M::DescWrites),
        g(M::DescChanged),
        ms(g(M::DescNs)),
        ms(g(M::RecordNs)),
        ms(g(M::DefsNs)),
        ms(g(M::ScanNs)),
        ms(g(M::BindNs)),
        ms(g(M::SubmitNs)),
        ms(g(M::FenceNs)),
        ms(g(M::GpuNs)),
        g(M::SettleN),
        ms(g(M::SettleNs)),
        first,
        ms(g(M::PostNs)),
        ms(g(M::PresentNs)),
        ms(g(M::PictureNs)),
        ms(g(M::RetireNs)),
        ms(g(M::DescCmpNs)),
        ms(g(M::DescPrepNs)),
        ms(g(M::DescWriteNs)),
        ms(g(M::RefreshNs)),
        g(M::DescParts),
        g(M::DescPartsSkipped),
        g(M::Draws),
        g(M::Dispatches),
        g(M::Issued),
        g(M::Dropped),
        g(M::PlaneN),
        g(M::PlaneBytes),
        ms(g(M::PlaneNs)),
        unaccounted_ms(d),
        g(M::PresentsRendered),
        g(M::PresentsSkipped),
        g(M::ExecutesSkipped),
        g(M::ExecutesForced),
        ms(g(M::SkippedPresentCpuNs)),
        g(M::SkippedDraws),
        g(M::SkippedDispatches),
        per_present(M::SkippedDraws),
        per_present(M::SkippedDispatches),
    );
    s
}

/// The `tessera-desc:` line for one period's deltas `d` (no newline): the cost of writing buffer and image descriptors, split
/// by step. `run-summary.sh` reads the `key=value` pairs.
pub fn format_desc_line(first_present: u64, d: &Snapshot) -> String {
    let g = |m| d.get(m);
    format!(
        "{DESC_PREFIX} at_present={first_present} presents={} get_buf_n={} get_buf_ms={:.1} get_img_n={} get_img_ms={:.1} \
         ensure_n={} ensure_rest_ms={:.1} ensure_pairs={} ensure_skipped={} desc_keys={} desc_same={}",
        g(M::Presents),
        g(M::GetBufN),
        ms(g(M::GetBufNs)),
        g(M::GetImgN),
        ms(g(M::GetImgNs)),
        g(M::EnsureN),
        ms(g(M::EnsureRestNs)),
        g(M::EnsurePairs),
        g(M::EnsureSkipped),
        g(M::DescKeys),
        g(M::DescSame),
    )
}

/// Where submissions were first observed to need finishing, since the start: name and count per site. Read-only, for the HUD.
pub fn settle_sites() -> [(&'static str, u64); 12] {
    SettleSite::ALL.map(|(site, name)| (name, get(site.counter())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desc_line_holds_the_deltas() {
        let d = Snapshot::from_values(&[(M::Presents, 60), (M::GetBufN, 7), (M::GetBufNs, 2_500_000), (M::EnsureN, 9), (M::EnsurePairs, 3), (M::DescSame, 4)]);
        let line = format_desc_line(61, &d);
        assert_eq!(
            line,
            "tessera-desc: at_present=61 presents=60 get_buf_n=7 get_buf_ms=2.5 get_img_n=0 get_img_ms=0.0 ensure_n=9 ensure_rest_ms=0.0 ensure_pairs=3 ensure_skipped=0 desc_keys=0 desc_same=4"
        );
    }

    #[test]
    fn switch_parsing() {
        assert_eq!(parse_every(None), 60);
        assert_eq!(parse_every(Some("0")), 0);
        assert_eq!(parse_every(Some(" 30 ")), 30);
        assert_eq!(parse_every(Some("many")), 60);
    }

    #[test]
    fn period_is_a_delta_not_a_total() {
        let mut clock = PeriodClock::new(60, Snapshot::from_values(&[(M::Presents, 0), (M::CopyNs, 0)]));
        assert!(!clock.due(59));
        assert!(clock.due(60));
        let first = clock.take(Snapshot::from_values(&[(M::Presents, 60), (M::CopyNs, 40_000_000), (M::WallNs, 100_000_000)]));
        assert_eq!((first.get(M::Presents), first.get(M::CopyNs)), (60, 40_000_000));
        // The second period holds only what happened after the first line.
        assert!(!clock.due(119));
        assert!(clock.due(120));
        let second = clock.take(Snapshot::from_values(&[(M::Presents, 120), (M::CopyNs, 45_000_000), (M::WallNs, 300_000_000)]));
        assert_eq!((second.get(M::Presents), second.get(M::CopyNs), second.get(M::WallNs)), (60, 5_000_000, 200_000_000));
    }

    #[test]
    fn off_is_never_due_and_a_restarted_counter_is_zero() {
        let clock = PeriodClock::new(0, Snapshot::from_values(&[]));
        assert!(!clock.due(1_000_000));
        let d = Snapshot::from_values(&[(M::Draws, 5)]).since(&Snapshot::from_values(&[(M::Draws, 9)]));
        assert_eq!(d.get(M::Draws), 0);
    }

    #[test]
    fn line_has_the_prefix_the_deltas_and_the_remainder() {
        let d = Snapshot::from_values(&[
            (M::Presents, 60),
            (M::Executes, 120),
            (M::PresentsRendered, 20),
            (M::PresentsSkipped, 40),
            (M::ExecutesSkipped, 65),
            (M::ExecutesForced, 15),
            (M::SkippedPresentCpuNs, 7_200_000),
            (M::SkippedDraws, 960),
            (M::SkippedDispatches, 150),
            (M::WallNs, 10_000_000_000),
            (M::BatchNs, 9_000_000_000),
            (M::CopyNs, 4_000_000_000),
            (M::CopyRead, 100),
            (M::CopyUnchanged, 90),
            (M::CopyCopied, 3),
            (M::FenceNs, 3_000_000_000),
            (M::RecordNs, 1_500_000_000),
            (M::Draws, 480),
        ]);
        assert!((unaccounted_ms(&d) - 500.0).abs() < 1e-9);
        let line = format_line(61, &d);
        assert!(line.starts_with("tessera-cost: at_present=61 presents=60 executes=120 wall_ms=10000.0 batch_ms=9000.0 idle_ms=1000.0 copy_ms=4000.0"));
        assert!(line.contains(" copy_read=100 copy_changed=10 copy_bytes=196608 "));
        assert!(line.contains(" draws=480 "));
        assert!(line.contains(" plane_n=0 plane_bytes=0 plane_ms=0.0 unaccounted_ms="));
        assert!(line.contains("unaccounted_ms=500.0 presents_rendered=20 presents_skipped=40 executes_skipped=65 skip_forced=15 skipped_present_cpu_ms=7.2 "));
        assert!(line.ends_with("skipped_draws=960 skipped_dispatches=150 skipped_draws_per_present=16.0 skipped_dispatches_per_present=2.5"));
        assert!(!line.contains('\n'));
    }

    #[test]
    fn gpu_ms_is_the_period_delta_and_excluded_from_cpu_time() {
        let mut clock = PeriodClock::new(60, Snapshot::from_values(&[(M::GpuNs, 6_000_000)]));
        let d = clock.take(Snapshot::from_values(&[(M::GpuNs, 8_500_000)]));
        assert!(format_line(61, &d).contains(" gpu_ms=2.5 "));
        assert_eq!(unaccounted_ms(&d), 0.0);
    }

    #[test]
    fn settle_wait_is_reported_without_charging_copy_twice() {
        let d = Snapshot::from_values(&[
            (M::BatchNs, 7_000_000),
            (M::CopyNs, 7_000_000),
            (M::FenceNs, 3_000_000),
            (M::SettleInCopyNs, 3_000_000),
            (M::SettleNs, 3_000_000),
            (M::SettleN, 2),
            (M::SettleStageWrite, 1),
            (M::SettleSignal, 1),
        ]);
        let line = format_line(61, &d);
        assert!(line.contains(" copy_ms=4.0 "));
        assert!(line.contains(" settle_n=2 settle_ms=3.0 settle_before_record_n=1 settle_first=reuse:0,stage_write:1,"));
        assert!(line.contains(",signal:1,"));
        assert_eq!(unaccounted_ms(&d), 0.0);
    }

    #[test]
    fn exclusive_time_takes_nested_time_out() {
        assert_eq!(exclusive(100, 10, 40), 70);
        // Nested time larger than the wall time gives 0, not a wrap-around.
        assert_eq!(exclusive(100, 0, 500), 0);
    }
}
