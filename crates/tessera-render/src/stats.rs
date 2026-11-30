//! Counters and timers (architecture section 7: the replay reports what it did).
//!
//! Times are CPU times of the calling thread (`CLOCK_THREAD_CPUTIME_ID`), so a machine under load does
//! not inflate them the way it inflates wall time (it still slows the cache, so they are not
//! load-proof). Waiting for the GPU or for a worker is counted apart.

use std::fmt;
use tessera_proto::Opcode;

/// CPU nanoseconds the calling thread has used.
pub fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `ts` is valid for writes; the clock id is a constant of this platform.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Wall nanoseconds from a fixed origin.
pub fn wall_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: as above.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// CPU time per stage, in nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageTimes {
    /// Records read and decoded into typed calls.
    pub decode: u64,
    /// Typed calls turned into Vulkan commands, including state tracking and push constants.
    pub translate: u64,
    /// Descriptor mirror: heap records compared and host descriptors rewritten.
    pub descriptors: u64,
    /// Pipelines: shader translation, SPIR-V conversion and `vkCreate*Pipelines` (worker threads), and
    /// the lookups of the replay thread.
    pub pipelines: u64,
    /// Textures: conversion and upload.
    pub textures: u64,
    /// Command buffer submission, bind flush and timestamp readback.
    pub submit: u64,
    /// Memory records and page data applied to the pool.
    pub memory: u64,
    /// Object creation records (resources, images, heaps) applied.
    pub objects: u64,
    /// Reading chunks of the trace file and checking their checksums (not renderer work).
    pub io: u64,
}

impl StageTimes {
    /// Adds `o` to `self`.
    pub fn add(&mut self, o: &StageTimes) {
        self.decode += o.decode;
        self.translate += o.translate;
        self.descriptors += o.descriptors;
        self.pipelines += o.pipelines;
        self.textures += o.textures;
        self.submit += o.submit;
        self.memory += o.memory;
        self.objects += o.objects;
        self.io += o.io;
    }

    /// The sum of every stage.
    pub fn total(&self) -> u64 {
        self.decode + self.translate + self.descriptors + self.pipelines + self.textures + self.submit + self.memory + self.objects + self.io
    }
}

/// What the descriptor mirror did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DescriptorStats {
    /// Heaps looked at.
    pub heaps: u64,
    /// Slots whose 12 bytes were compared with the last copy.
    pub slots_compared: u64,
    /// Slots whose bytes differed.
    pub slots_changed: u64,
    /// Host descriptors written (a changed slot that holds a view).
    pub records_rewritten: u64,
    /// Changed slots that hold no view record.
    pub slots_cleared: u64,
    /// View records whose entry is missing, stale or of a kind this build does not turn into a descriptor.
    pub records_unsupported: u64,
    /// Rewritten records by what they were: 0 constant, 1 shader resource, 2 unordered access, 3 sampler,
    /// 4 console sampler, 5 placed.
    pub kinds: [u64; 6],
    /// Why records were not turned into descriptors, with counts.
    pub reasons: std::collections::BTreeMap<String, u64>,
    /// Nanoseconds of CPU time on the replay thread.
    pub ns: u64,
}

impl DescriptorStats {
    /// Notes one reason.
    pub fn note(&mut self, why: &str) {
        *self.reasons.entry(why.to_string()).or_default() += 1;
    }

    /// Adds `o` to `self`.
    pub fn add(&mut self, o: &DescriptorStats) {
        self.heaps += o.heaps;
        self.slots_compared += o.slots_compared;
        self.slots_changed += o.slots_changed;
        self.records_rewritten += o.records_rewritten;
        self.slots_cleared += o.slots_cleared;
        self.records_unsupported += o.records_unsupported;
        for i in 0..6 {
            self.kinds[i] += o.kinds[i];
        }
        for (k, v) in &o.reasons {
            *self.reasons.entry(k.clone()).or_default() += v;
        }
        self.ns += o.ns;
    }
}

/// Counts of what the renderer has been given and what it did with it.
#[derive(Clone, Debug)]
pub struct Stats {
    /// Batches of records handed to the counting renderer of the Wine library (`Renderer::replay_batch`).
    pub batches: u64,
    /// Recordings translated.
    pub recordings: u64,
    /// List records read.
    pub records: u64,
    /// Words read, headers included.
    pub words: u64,
    /// Draw calls (all kinds, indirect included).
    pub draws: u64,
    /// Compute dispatches (all kinds). Mesh dispatches count as draws.
    pub dispatches: u64,
    /// Draws and dispatches that reached the GPU.
    pub issued: u64,
    /// Draws and dispatches dropped (pipeline failed, a heap or a buffer missing, and so on).
    pub dropped: u64,
    /// Calls whose opcode has no translation.
    pub not_translated: u64,
    /// `ExecuteIndirect` calls: counted, not implemented.
    pub execute_indirect: u64,
    /// Times a draw had to wait for its pipeline to be built, and the nanoseconds waited.
    pub pipeline_waits: u64,
    /// Wall nanoseconds spent waiting for pipelines.
    pub pipeline_wait_ns: u64,
    /// Draws and dispatches skipped because their pipeline was not built yet (live mode never waits).
    pub pipeline_unready: u64,
    /// Draws and dispatches the live preflight refused because their input could hang the device.
    pub preflight_refused: u64,
    /// Textures whose layout the converter does not handle, per use.
    pub tiled_unconverted: u64,
    /// Textures converted and uploaded.
    pub textures_uploaded: u64,
    /// Submissions.
    pub submissions: u64,
    /// Root state that did not fit the fixed tables (slot above 31 or constants past dword 23).
    pub root_state_dropped: u64,
    /// Bytes of pixels read back from presented images.
    pub presented_bytes: u64,
    /// Global memory barriers recorded (from resource barriers, clears and copies).
    pub barriers: u64,
    /// Dynamic rendering passes begun.
    pub render_passes: u64,
    /// Calls that have no host meaning in this design and were counted, not translated.
    pub ignored: u64,
    /// Bytes of vertex buffer views named by draws (the whole view, an upper bound of what is read).
    pub bytes_vertex: u64,
    /// Bytes of index data named by indexed draws (count times index size).
    pub bytes_index: u64,
    /// Bytes of constant buffer data named by root constant buffer views and constant buffer descriptors
    /// of bound tables are not known per draw; this counts root constant buffer views by their buffer's size.
    pub bytes_root_cbv: u64,
    /// Indirect commands the GPU may run (the signatures' `max_count` summed over issued `ExecuteIndirect`s).
    pub indirect_commands: u64,
    /// Batched clamp emissions (one barrier pair and a few dispatches for all indirect commands up to the next writer).
    pub clamp_batches: u64,
    /// Indirect commands the batched clamps carried.
    pub clamp_batched_cmds: u64,
    /// Clamp compute dispatches issued (batched and single).
    pub clamp_dispatches: u64,
    /// Indirect commands clamped one by one (a barrier pair and a pass split each).
    pub clamp_single: u64,
    /// Records that were executed, by opcode.
    per_opcode_issued: Vec<u64>,
    /// Records not executed, by opcode and reason.
    pub reasons: std::collections::BTreeMap<(&'static str, String), u64>,
    per_opcode: Vec<u64>,
    per_opcode_dropped: Vec<u64>,
    per_opcode_ignored: Vec<u64>,
}

impl Default for Stats {
    fn default() -> Self {
        Stats {
            batches: 0,
            recordings: 0,
            records: 0,
            words: 0,
            draws: 0,
            dispatches: 0,
            issued: 0,
            dropped: 0,
            not_translated: 0,
            execute_indirect: 0,
            pipeline_waits: 0,
            pipeline_wait_ns: 0,
            pipeline_unready: 0,
            preflight_refused: 0,
            tiled_unconverted: 0,
            textures_uploaded: 0,
            submissions: 0,
            root_state_dropped: 0,
            presented_bytes: 0,
            barriers: 0,
            render_passes: 0,
            ignored: 0,
            bytes_vertex: 0,
            bytes_index: 0,
            bytes_root_cbv: 0,
            indirect_commands: 0,
            clamp_batches: 0,
            clamp_batched_cmds: 0,
            clamp_dispatches: 0,
            clamp_single: 0,
            per_opcode_issued: vec![0; Opcode::ALL.len()],
            reasons: Default::default(),
            per_opcode: vec![0; Opcode::ALL.len()],
            per_opcode_dropped: vec![0; Opcode::ALL.len()],
            per_opcode_ignored: vec![0; Opcode::ALL.len()],
        }
    }
}

impl Stats {
    /// Counts one record.
    #[inline]
    pub fn count(&mut self, op: Opcode, words: u64) {
        self.records += 1;
        self.words += words;
        self.per_opcode[op.dense_index()] += 1;
        match op {
            Opcode::DrawInstanced | Opcode::DrawIndexedInstanced | Opcode::DispatchMesh | Opcode::DispatchMeshX | Opcode::ExecuteIndirect => self.draws += 1,
            Opcode::Dispatch | Opcode::DispatchX => self.dispatches += 1,
            _ => {}
        }
    }

    /// Counts one record read from a batch.
    pub fn count_record(&mut self, rec: &tessera_proto::Record<'_>) {
        self.count(rec.opcode, u64::from(rec.header.words));
    }

    /// Notes that a record of `op` was read and not translated.
    #[inline]
    pub fn not_translated(&mut self, op: Opcode) {
        self.not_translated += 1;
        self.per_opcode_dropped[op.dense_index()] += 1;
    }

    /// Notes that a record of `op` ran on the GPU (or was recorded into a command buffer).
    #[inline]
    pub fn issued_op(&mut self, op: Opcode) {
        self.per_opcode_issued[op.dense_index()] += 1;
    }

    /// Notes that a record of `op` was not executed, and why.
    pub fn reason(&mut self, op: Opcode, why: &str) {
        *self.reasons.entry((op.name(), why.to_string())).or_default() += 1;
    }

    /// Records of `op` that were executed.
    pub fn issued_of(&self, op: Opcode) -> u64 {
        self.per_opcode_issued[op.dense_index()]
    }

    /// Notes that a record of `op` was read and has no host meaning (a root signature bind, a hint).
    #[inline]
    pub fn ignored(&mut self, op: Opcode) {
        self.ignored += 1;
        self.per_opcode_ignored[op.dense_index()] += 1;
    }

    /// The opcodes ignored by design, with their counts.
    pub fn ignored_by_opcode(&self) -> Vec<(Opcode, u64)> {
        Opcode::ALL.iter().map(|&o| (o, self.per_opcode_ignored[o.dense_index()])).filter(|&(_, n)| n > 0).collect()
    }

    /// How many records of `op` have been counted.
    pub fn count_of(&self, op: Opcode) -> u64 {
        self.per_opcode[op.dense_index()]
    }

    /// How many records of `op` were counted and not translated.
    pub fn not_translated_of(&self, op: Opcode) -> u64 {
        self.per_opcode_dropped[op.dense_index()]
    }

    /// The opcodes seen at least once with their counts, most frequent first.
    pub fn by_opcode(&self) -> Vec<(Opcode, u64)> {
        let mut v: Vec<_> = Opcode::ALL.iter().map(|&o| (o, self.count_of(o))).filter(|&(_, n)| n > 0).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.name().cmp(b.0.name())));
        v
    }

    /// The opcodes counted and not translated, with their counts.
    pub fn unimplemented(&self) -> Vec<(Opcode, u64)> {
        let mut v: Vec<_> = Opcode::ALL.iter().map(|&o| (o, self.not_translated_of(o))).filter(|&(_, n)| n > 0).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.name().cmp(b.0.name())));
        v
    }

    /// Adds `o` to `self`.
    pub fn add(&mut self, o: &Stats) {
        self.batches += o.batches;
        self.recordings += o.recordings;
        self.records += o.records;
        self.words += o.words;
        self.draws += o.draws;
        self.dispatches += o.dispatches;
        self.issued += o.issued;
        self.dropped += o.dropped;
        self.not_translated += o.not_translated;
        self.execute_indirect += o.execute_indirect;
        self.pipeline_waits += o.pipeline_waits;
        self.pipeline_wait_ns += o.pipeline_wait_ns;
        self.pipeline_unready += o.pipeline_unready;
        self.preflight_refused += o.preflight_refused;
        self.tiled_unconverted += o.tiled_unconverted;
        self.textures_uploaded += o.textures_uploaded;
        self.submissions += o.submissions;
        self.root_state_dropped += o.root_state_dropped;
        self.presented_bytes += o.presented_bytes;
        self.barriers += o.barriers;
        self.render_passes += o.render_passes;
        self.ignored += o.ignored;
        self.bytes_vertex += o.bytes_vertex;
        self.bytes_index += o.bytes_index;
        self.bytes_root_cbv += o.bytes_root_cbv;
        self.indirect_commands += o.indirect_commands;
        self.clamp_batches += o.clamp_batches;
        self.clamp_batched_cmds += o.clamp_batched_cmds;
        self.clamp_dispatches += o.clamp_dispatches;
        self.clamp_single += o.clamp_single;
        for (a, b) in self.per_opcode_issued.iter_mut().zip(&o.per_opcode_issued) {
            *a += b;
        }
        for (k, v) in &o.reasons {
            *self.reasons.entry(k.clone()).or_default() += v;
        }
        for (a, b) in self.per_opcode_ignored.iter_mut().zip(&o.per_opcode_ignored) {
            *a += b;
        }
        for (a, b) in self.per_opcode.iter_mut().zip(&o.per_opcode) {
            *a += b;
        }
        for (a, b) in self.per_opcode_dropped.iter_mut().zip(&o.per_opcode_dropped) {
            *a += b;
        }
    }
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} recordings, {} records ({} words), {} draws, {} dispatches ({} issued, {} dropped)",
            self.recordings, self.records, self.words, self.draws, self.dispatches, self.issued, self.dropped
        )?;
        for (op, n) in self.by_opcode() {
            writeln!(f, "  {:<40} {n}", op.name())?;
        }
        Ok(())
    }
}

/// An image read back from a presented resource: RGBA8 or the bytes of the format, tightly packed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per pixel.
    pub bytes_per_pixel: u32,
    /// Row by row, top row first.
    pub pixels: Vec<u8>,
}

impl Image {
    /// FNV-1a of the pixel bytes with the size mixed in: a short value to compare images by.
    pub fn checksum(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (u64::from(self.width) << 32 | u64::from(self.height));
        for &b in &self.pixels {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }
}

/// Everything measured about one frame (the timeline from the previous `Present` to this one).
#[derive(Clone, Debug, Default)]
pub struct FrameReport {
    /// Frame number: 0 is everything before the first `Present`... frames count from 1 for the first
    /// `Present` seen.
    pub index: u32,
    /// Counts.
    pub stats: StatsSnapshot,
    /// CPU time per stage on the replay thread.
    pub replay_cpu: StageTimes,
    /// CPU time per stage summed over the worker threads (pipeline building).
    pub worker_cpu: StageTimes,
    /// Descriptor mirror.
    pub descriptors: DescriptorStats,
    /// GPU time of the frame's submissions from timestamp queries, nanoseconds.
    pub gpu_ns: u64,
    /// Submissions whose start and end stamps were read, and those whose were not (their time is missing from `gpu_ns`).
    pub gpu_timed: u64,
    /// See `gpu_timed`.
    pub gpu_untimed: u64,
    /// GPU nanoseconds from the frame's first start stamp to its last end stamp:
    /// includes the idle gaps between submissions (the replay waits for each one and works on the CPU between).
    pub gpu_span_ns: u64,
    /// Wall nanoseconds the replay thread waited for the GPU (fences).
    pub gpu_wait_ns: u64,
    /// Wall nanoseconds of the whole frame on the replay thread.
    pub wall_ns: u64,
    /// The presented image, when images were asked for.
    pub image: Option<Image>,
}

/// The counts of a frame, flattened for printing (the per-opcode table is kept).
#[derive(Clone, Debug, Default)]
pub struct StatsSnapshot {
    /// The whole counter set of the frame.
    pub inner: Option<Box<Stats>>,
}

impl StatsSnapshot {
    /// The counters of the frame.
    pub fn get(&self) -> Stats {
        self.inner.as_deref().cloned().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_per_opcode_and_unimplemented() {
        let mut s = Stats::default();
        s.count(Opcode::DrawInstanced, 5);
        s.count(Opcode::DrawInstanced, 5);
        s.count(Opcode::Dispatch, 4);
        s.count(Opcode::ExecuteIndirect, 9);
        s.not_translated(Opcode::ExecuteIndirect);
        assert_eq!((s.records, s.draws, s.dispatches, s.words), (4, 3, 1, 23));
        assert_eq!(s.count_of(Opcode::DrawInstanced), 2);
        assert_eq!(s.unimplemented(), vec![(Opcode::ExecuteIndirect, 1)]);
        let mut t = Stats::default();
        t.add(&s);
        t.add(&s);
        assert_eq!(t.count_of(Opcode::DrawInstanced), 4);
        assert_eq!(t.not_translated_of(Opcode::ExecuteIndirect), 2);
    }

    #[test]
    fn thread_clock_runs() {
        let a = thread_cpu_ns();
        let mut x = 0u64;
        for i in 0..2_000_000u64 {
            x = x.wrapping_add(std::hint::black_box(i));
        }
        std::hint::black_box(x);
        assert!(thread_cpu_ns() > a);
    }
}
