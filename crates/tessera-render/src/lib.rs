//! The Vulkan renderer (architecture sections 6.3 to 6.5) and the replay driver built on it. It knows
//! nothing about Wine: the Wine unix library and the offline replay tool both link it.
//!
//! - [`device`]: one Vulkan device with every feature the pool and the shader layout need, shared with
//!   the pool; descriptor set layouts.
//! - [`world`]: the title's memory in the replay process: address range, pool pages, mappings.
//! - [`objects`]: the object table built from creation records; buffers and images.
//! - [`lists`]: call records to Vulkan commands with dynamic rendering.
//! - [`descriptors`]: console heap records to the host descriptor buffer (decision D8).
//! - [`pipelines`]: shader containers to SPIR-V to pipelines, built on worker threads.
//! - [`textures`]: console texture layouts to images.
//! - [`submit`]: the [`Engine`]: object creation, submission, GPU timing, readback.
//! - [`compose`]: two presented planes as one image, the console's display rule.
//! - [`replay`]: the timeline driver `tessera-replay` uses.
//! - [`stats`]: counters and timers.
//! - [`scenes`] and [`testkit`]: synthetic traces and the hand-written console shaders they use, all made
//!   of our own data.
//!
//! [`Renderer`] is the older skeleton that the Wine unix library links: it walks batches of records and
//! counts them. The replay uses [`Engine`].

pub mod breakdown;
pub mod clampstat;
pub mod fasthash;
pub mod compose;
mod compose_spirv_frag;
mod compose_spirv_vert;
pub mod depth_twin;
pub mod descriptors;
pub mod drawlog;
pub mod dry;
mod dry_desc;
mod dry_mem;
pub mod iface;
pub mod image_heap;
pub mod indirect;
mod indirect_spirv;
pub mod descread;
pub mod device;
pub mod drops;
pub mod lists;
pub mod live;
pub mod poolstat;
pub mod memprobe;
pub mod objects;
pub mod periodic;
pub mod pipeline_warm;
pub mod pipelines;
pub mod pipestats;
pub mod png;
pub mod present;
mod readhash;
pub mod readback;
pub mod primitive;
pub mod reach;
pub mod reachstat;
pub mod rootwin;
pub mod replay;
pub mod scenes;
pub mod sites;
pub mod skip;
pub mod tee;
pub mod staged;
pub mod stats;
pub mod submit;
pub mod testkit;
pub mod textures;
pub mod tracefile;
pub mod world;

pub use replay::{ReplayOptions, Replayer, RunReport};
pub use submit::Engine;

use stats::Stats;
use tessera_pool::Pool;
use tessera_proto::RecordReader;
use tessera_proto::record::ReadError;

/// What the renderer can fail on.
#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    /// A record batch is damaged. Records before the damage have been counted.
    #[error("damaged record batch: {0}")]
    BadRecords(ReadError),
    /// The feature is not written yet.
    #[error("not implemented: {0}")]
    NotImplemented(&'static str),
    /// The Vulkan device or one of its objects.
    #[error("device: {0}")]
    Device(String),
    /// The device was lost or a submission did not finish in the time allowed (live mode): nothing more can run.
    #[error("device lost: {0}")]
    DeviceLost(String),
    /// Title memory, the pool or the address range.
    #[error("memory: {0}")]
    Memory(String),
    /// The trace is damaged or does not mean what the replay needs.
    #[error("trace: {0}")]
    Trace(String),
}

/// The counting renderer the Wine unix library links.
pub struct Renderer {
    stats: Stats,
}

impl Renderer {
    /// A counting renderer. The pool is not used yet.
    pub fn new(_pool: &Pool) -> Renderer {
        Renderer { stats: Stats::default() }
    }

    /// The counters so far.
    pub fn stats(&self) -> &Stats {
        &self.stats
    }

    /// Walks a batch of records and counts them. Nothing is drawn.
    ///
    /// Returns how many records of this batch were read. If the batch is damaged the records before the
    /// damage stay counted and the error is returned.
    pub fn replay_batch(&mut self, records: &[u64]) -> Result<u64, RenderError> {
        let mut n = 0;
        self.stats.batches += 1;
        for item in RecordReader::new(records) {
            match item {
                Ok(rec) => {
                    self.stats.count_record(&rec);
                    n += 1;
                }
                Err(e) => return Err(RenderError::BadRecords(e)),
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_proto::calls::{DrawInstanced, SetPipelineState};
    use tessera_proto::{ObjectId, ObjectKind, Opcode, RecordWriter};

    /// Needs a GPU for the pool; skips with a printed reason when there is none.
    #[test]
    fn counts_records_per_opcode() {
        let pool = match Pool::new(&tessera_pool::PoolConfig { s_bytes: 1 << 20, ..Default::default() }) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("SKIP counts_records_per_opcode: {e}");
                return;
            }
        };
        let mut r = Renderer::new(&pool);
        let list = ObjectId::new(ObjectKind::List, 1).unwrap();
        let mut buf = [0u64; 64];
        let mut w = RecordWriter::new(&mut buf);
        let draw = DrawInstanced { vertex_count_per_instance: 3, instance_count: 1, start_vertex: 0, start_instance: 0 };
        w.push_call(list, &SetPipelineState { pipeline: ObjectId::new(ObjectKind::Pipeline, 4).unwrap() }).unwrap();
        w.push_call(list, &draw).unwrap();
        w.push_call(list, &draw).unwrap();
        w.push(Opcode::Close, list, &[]).unwrap();
        assert_eq!(r.replay_batch(w.as_words()).unwrap(), 4);
        let s = r.stats();
        assert_eq!(s.count_of(Opcode::DrawInstanced), 2);
        assert_eq!(s.count_of(Opcode::SetPipelineState), 1);
        assert_eq!(s.count_of(Opcode::Close), 1);
        assert_eq!(s.count_of(Opcode::Dispatch), 0);
        assert_eq!((s.records, s.draws, s.batches), (4, 2, 1));
        assert_eq!(s.words, w.len() as u64);
        // A damaged tail is reported and the good records stay counted.
        let mut bad = w.as_words().to_vec();
        bad.push(0xffff);
        assert!(matches!(r.replay_batch(&bad), Err(RenderError::BadRecords(ReadError::UnknownOpcode { .. }))));
        assert_eq!(r.stats().count_of(Opcode::DrawInstanced), 4);
    }
}
