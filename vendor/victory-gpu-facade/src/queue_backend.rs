//! The backend behind the shim's device in this build: records are counted and thrown away.
//!
//! Differences from `tessera_shim::backend::NullBackend`: it does not keep the chunks (a boot of
//! minutes would hold every definition and queue record in memory), and it counts draws, dispatches,
//! executes and recordings for a log line every 60 presents. `CopyPageMappingsBatchX` is applied by
//! the shim itself through `tessera_shim::hooks` (queue.rs); this backend does not touch it. A fence
//! `Signal` completes at once (`completes_immediately`), as in the null backend.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use tessera_proto::record::{Opcode, RecordReader};
use tessera_shim::backend::{Backend, BackendError, Batch};

#[derive(Default)]
pub struct CountingBackend {
    executes: AtomicU64,
    draws: AtomicU64,
    dispatches: AtomicU64,
    recordings: AtomicU64,
}

impl CountingBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Backend for CountingBackend {
    fn name(&self) -> &'static str {
        "counting-null (facade: records and counts, draws nothing)"
    }

    fn submit(&self, batch: Batch<'_>) -> Result<(), BackendError> {
        for words in [batch.definitions, batch.queue].into_iter().chain(batch.recordings.iter().map(|r| r.words)) {
            for record in RecordReader::new(words) {
                let record = record.map_err(|_| BackendError::InvalidRecords)?;
                if record.opcode.is_draw() {
                    self.draws.fetch_add(1, Relaxed);
                } else if record.opcode.is_dispatch() {
                    self.dispatches.fetch_add(1, Relaxed);
                }
            }
        }
        self.recordings.fetch_add(batch.recordings.len() as u64, Relaxed);
        for record in RecordReader::new(batch.queue).flatten() {
            match record.opcode {
                Opcode::Execute => {
                    self.executes.fetch_add(1, Relaxed);
                }
                Opcode::Present => {
                    let n = crate::count_present();
                    if n == 1 || n.is_multiple_of(60) {
                        tracing::info!(
                            present = n,
                            executes = self.executes.load(Relaxed),
                            recordings = self.recordings.load(Relaxed),
                            draws = self.draws.load(Relaxed),
                            dispatches = self.dispatches.load(Relaxed),
                            "tessera: records so far"
                        );
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn completes_immediately(&self) -> bool {
        true
    }
}
