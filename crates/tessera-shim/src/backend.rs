//! Queue hand-off and the null backend's trace file.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use tessera_proto::calls::Call;
use tessera_proto::chunk::{CaptureInfo, ChunkKind, Totals, encode_index, index_payload_bytes};
use tessera_proto::object::ObjectId;
use tessera_proto::record::{
    MAX_RECORD_WORDS, OpClass, Opcode, RAW_OPCODE_LIMIT, RecordReader, RecordWriter, WriteError,
};
use tessera_proto::trace::TraceHeader;
use tessera_proto::views::{CaptureEnd, CaptureStart};
use tessera_proto::writer::{Sink, TraceWriter};

use crate::ledger::{LockId, Tracked};

/// A submitted recording. Its words are borrowed for the duration of the call.
pub struct Recording<'a> {
    pub tag: u32,
    pub words: &'a [u64],
}

/// One ordered queue operation with the definitions made before it.
pub struct Batch<'a> {
    pub definitions: &'a [u64],
    pub recordings: &'a [Recording<'a>],
    pub queue: &'a [u64],
}

/// A queue hand-off error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendError {
    NotConnected,
    InvalidRecords,
    RecordTooLarge,
    /// The native renderer lost its device or stopped; nothing more is taken.
    DeviceLost,
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotConnected => "not connected",
            Self::InvalidRecords => "invalid batch records",
            Self::RecordTooLarge => "record too large",
            Self::DeviceLost => "the native renderer is lost",
        })
    }
}

impl std::error::Error for BackendError {}

/// What [`Backend::wait_completed`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    /// Every batch up to this serial has finished.
    Done(u64),
    /// The backend is lost: nothing more will finish.
    Lost,
    /// This backend completes work by itself (or at once); there is nothing to wait for.
    Unsupported,
}

pub trait Backend: Send + Sync {
    fn submit(&self, batch: Batch<'_>) -> Result<(), BackendError>;

    /// As [`Backend::submit`], and the serial number the batch got when its completion comes later (see
    /// [`Backend::wait_completed`]); `None` when the backend completes at once or does not say.
    fn submit_serial(&self, batch: Batch<'_>) -> Result<Option<u64>, BackendError> {
        self.submit(batch).map(|()| None)
    }

    /// Waits until a serial above `after` has completed (or `timeout_ms` has passed) and says how far the completion has
    /// come. Called by the pump thread.
    fn wait_completed(&self, _after: u64, _timeout_ms: u32) -> Completion {
        Completion::Unsupported
    }

    /// True when a shader container needs to cross only once: the first pipeline that uses it carries the bytes, later
    /// ones name it by hash (`ShaderRef`). The null backend keeps its records for a trace file, which needs the bytes
    /// in every pipeline, so it says no.
    fn dedupe_shaders(&self) -> bool {
        false
    }

    /// The title presented a picture: a backend that shows pictures in the title's window looks at the window here. Called
    /// from the title's thread; it must not block.
    fn present_tick(&self) {}

    /// Counters of the backend for the periodic log line.
    fn status_line(&self) -> String {
        String::new()
    }

    fn dump(&self, _: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "backend cannot dump traces",
        ))
    }

    fn completes_immediately(&self) -> bool {
        false
    }

    /// A short name for the device-creation log line.
    fn name(&self) -> &'static str {
        "backend"
    }
}

pub use crate::unix::UnixLibrary;

/// Retains submitted chunks and counts executed commands.
pub struct NullBackend {
    capture: Mutex<Capture>,
}

struct Capture {
    chunks: Vec<(u32, Vec<u64>)>,
    tags: HashSet<u32>,
    counts: [u64; RAW_OPCODE_LIMIT],
    totals: Totals,
    /// Words kept in `chunks`, and the most that may be kept: a boot run goes on for minutes and
    /// every list and definition would otherwise stay in memory. Past the limit the records are
    /// counted but not kept, and the trace cannot be dumped.
    kept_words: u64,
    limit_words: u64,
    truncated: bool,
}

fn retain_limit_words() -> u64 {
    // 512 MiB unless TESSERA_SHIM_RETAIN_MB says otherwise.
    let mb = std::env::var("TESSERA_SHIM_RETAIN_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(512);
    mb << 17
}

impl Default for NullBackend {
    fn default() -> Self {
        let mut start = Records::default();
        start
            .push(
                ObjectId::NULL,
                &CaptureStart {
                    clock_origin_ns: 0,
                    frames_requested: 0,
                },
            )
            .expect("marker fits");
        Self {
            capture: Mutex::new(Capture {
                chunks: vec![(0, start.as_slice().to_vec())],
                tags: HashSet::new(),
                counts: {
                    let mut counts = [0; RAW_OPCODE_LIMIT];
                    counts[Opcode::CaptureStart as usize] = 1;
                    counts
                },
                totals: Totals {
                    timeline_records: 1,
                    ..Totals::default()
                },
                kept_words: 0,
                limit_words: retain_limit_words(),
                truncated: false,
            }),
        }
    }
}

impl NullBackend {
    pub fn count(&self, opcode: Opcode) -> u64 {
        self.capture.lock().unwrap().counts[opcode as usize]
    }
}

fn opcodes(words: &[u64]) -> impl Iterator<Item = Result<Opcode, BackendError>> + '_ {
    RecordReader::new(words).map(|r| r.ok().map(|r| r.opcode).ok_or(BackendError::InvalidRecords))
}

impl Capture {
    /// Keeps a chunk unless the limit is reached; returns whether it was kept.
    fn keep(&mut self, tag: u32, words: &[u64]) -> bool {
        if self.truncated || self.kept_words + words.len() as u64 > self.limit_words {
            if !self.truncated {
                self.truncated = true;
                crate::log::shim_log!(
                    "tessera-shim: the null backend keeps no more records ({} MiB kept; TESSERA_SHIM_RETAIN_MB raises the limit); they are counted only and the trace cannot be dumped",
                    self.kept_words >> 17
                );
            }
            return false;
        }
        self.kept_words += words.len() as u64;
        self.chunks.push((tag, words.to_vec()));
        true
    }

    fn timeline(&mut self, words: &[u64]) {
        if words.is_empty() {
            return;
        }
        self.keep(0, words);
        for op in opcodes(words).flatten() {
            self.counts[op as usize] += 1;
            self.totals.timeline_records += 1;
            match op {
                Opcode::Execute => self.totals.executes += 1,
                Opcode::ReleaseObject | Opcode::RegisterPagePool | Opcode::UnregisterPagePool => {}
                _ if op.is_present() => self.totals.frames += 1,
                _ if op.class() == OpClass::Object => self.totals.objects += 1,
                _ if op.class() == OpClass::Memory => self.totals.memory_records += 1,
                _ => {}
            }
        }
    }
}

impl Backend for NullBackend {
    fn submit(&self, batch: Batch<'_>) -> Result<(), BackendError> {
        for words in [batch.definitions, batch.queue]
            .into_iter()
            .chain(batch.recordings.iter().map(|r| r.words))
        {
            for op in opcodes(words) {
                op?;
            }
        }
        let mut capture = self.capture.lock().unwrap();
        capture.timeline(batch.definitions);
        for list in batch.recordings {
            let first = capture.tags.insert(list.tag) && !capture.truncated;
            if first && capture.keep(list.tag, list.words) {
                capture.totals.recordings += 1;
            }
            for op in opcodes(list.words).flatten() {
                capture.counts[op as usize] += 1;
                capture.totals.list_records += u64::from(first);
                capture.totals.draws += u64::from(op.is_draw());
                capture.totals.dispatches += u64::from(op.is_dispatch());
            }
        }
        capture.timeline(batch.queue);
        Ok(())
    }

    fn dump(&self, path: &Path) -> io::Result<()> {
        let capture = self.capture.lock().unwrap();
        if capture.truncated {
            return Err(io::Error::other("the records kept were cut at the retention limit"));
        }
        let mut end = Records::default();
        end.push(ObjectId::NULL, &CaptureEnd {})
            .expect("marker fits");
        let header = TraceHeader {
            draws: capture.totals.draws,
            frames: capture.totals.frames,
            ..TraceHeader::new()
        };
        let info = CaptureInfo {
            recorder_version: 1,
            address_bits: 47,
            title_hash: [0; 32],
            frames_requested: 0,
            flags: 0,
            reserved: [0; 2],
        };
        let mut writer = TraceWriter::new(FileSink(File::create(path)?), header)?;
        let mut index = vec![
            writer
                .write_chunk(ChunkKind::Info, 0, 0, &[&info.encode()])?
                .index_entry(),
        ];
        for (tag, words) in capture
            .chunks
            .iter()
            .map(|(tag, words)| (*tag, words.as_slice()))
            .chain([(0, end.as_slice())])
        {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            index.push(
                writer
                    .write_chunk(ChunkKind::Records, tag, 0, &[&bytes])?
                    .index_entry(),
            );
        }
        let totals = Totals {
            chunks: index.len() as u64,
            timeline_records: capture.totals.timeline_records + 1,
            ..capture.totals
        };
        let mut payload = vec![0; index_payload_bytes(index.len())];
        assert!(encode_index(&totals, &index, &mut payload));
        writer.finish(&payload)?;
        writer.into_sink().0.flush()
    }

    fn completes_immediately(&self) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "null"
    }
}

struct FileSink(File);

impl Sink for FileSink {
    type Error = io::Error;

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.write_all(bytes)
    }

    fn patch(&mut self, offset: u64, bytes: &[u8]) -> io::Result<bool> {
        let end = self.0.stream_position()?;
        self.0.seek(SeekFrom::Start(offset))?;
        self.0.write_all(bytes)?;
        self.0.seek(SeekFrom::Start(end))?;
        Ok(true)
    }
}

/// Words held by every [`Records`] buffer now (command lists, the definitions waiting, the spare): the shim's own memory for
/// records, for the periodic log line.
pub(crate) static RECORD_WORDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn words_added(n: u64) {
    RECORD_WORDS.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    THREAD_WORDS.with(|w| w.set(w.get() + n as i64));
}

fn words_removed(n: u64) {
    RECORD_WORDS.fetch_sub(n, std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    THREAD_WORDS.with(|w| w.set(w.get() - n as i64));
}

#[cfg(test)]
thread_local! {
    /// Net words of record buffers made on this thread (a test measures its own thread, the global count has the other tests in it).
    pub(crate) static THREAD_WORDS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Owned storage for the proto writer, which takes a slice of initialized words.
#[derive(Default)]
pub(crate) struct Records {
    storage: Vec<u64>,
    used: usize,
}

impl Drop for Records {
    fn drop(&mut self) {
        words_removed(self.storage.len() as u64);
    }
}

impl Records {
    pub(crate) fn with_words(words: usize) -> Self {
        words_added(words as u64);
        Self {
            storage: vec![0; words],
            used: 0,
        }
    }

    /// Sets the storage length, keeping the global count right.
    fn resize_storage(&mut self, len: usize) {
        let before = self.storage.len();
        self.storage.resize(len, 0);
        if len >= before {
            words_added((len - before) as u64);
        } else {
            words_removed((before - len) as u64);
        }
    }

    pub(crate) fn push<'a>(
        &mut self,
        id: ObjectId,
        call: &impl Call<'a>,
    ) -> Result<(), BackendError> {
        loop {
            let limit = self.storage.len().min(self.used + MAX_RECORD_WORDS);
            let mut writer = RecordWriter::new(&mut self.storage[self.used..limit]);
            match writer.push_call(id, call) {
                Ok(()) => {
                    self.used += writer.len();
                    return Ok(());
                }
                Err(WriteError::Full { .. }) if limit - self.used < MAX_RECORD_WORDS => {
                    let capacity = self.storage.len().saturating_mul(2).max(64);
                    self.resize_storage(capacity.min(self.used + MAX_RECORD_WORDS));
                }
                Err(_) => return Err(BackendError::RecordTooLarge),
            }
        }
    }

    /// Words written so far.
    pub(crate) fn used_words(&self) -> usize {
        self.used
    }

    pub(crate) fn as_slice(&self) -> &[u64] {
        &self.storage[..self.used]
    }

    pub(crate) fn extend(&mut self, words: &[u64]) {
        let end = self.used + words.len();
        if end > self.storage.len() {
            self.resize_storage(end);
        }
        self.storage[self.used..end].copy_from_slice(words);
        self.used = end;
    }

    pub(crate) fn clear(&mut self) {
        self.used = 0;
    }

    /// Gives back storage beyond `words` (after `clear`): a buffer that once held a large burst does not keep it.
    pub(crate) fn shrink_to(&mut self, words: usize) {
        let len = words.max(self.used);
        if self.storage.len() > len {
            let before = self.storage.len();
            self.storage.truncate(len);
            self.storage.shrink_to(len);
            words_removed((before - len) as u64);
        }
    }
}

pub(crate) struct Context {
    pub newer: bool,
    pub backend: Box<dyn Backend>,
    pub state: Tracked<Definitions>,
    /// Orders the submissions: the definitions of a later batch must arrive after those of an earlier one although the
    /// definitions lock is not held while the backend works.
    order: Tracked<()>,
    pub(crate) completions: crate::completion::Completions,
    pump: Mutex<Option<Pump>>,
    start: Instant,
    recording: std::sync::atomic::AtomicU32,
}

struct Pump {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
pub(crate) struct Definitions {
    pub pending: Records,
    /// An empty buffer to swap in while the batch's definitions are with the backend.
    spare: Records,
    /// Containers of shaders already sent in a pipeline definition (only with a backend that dedupes them).
    pub shaders_seen: std::collections::HashSet<[u8; 32]>,
    /// How many view definitions have been made: the next one's table index. The records themselves are not kept (they go to the
    /// backend in `pending`): keeping each one made the shim retain about 10 MiB a frame in the world (research/28).
    pub views_made: u32,
    /// Identical view definitions share the index of the first (`view_dedup.rs`).
    pub views: crate::view_dedup::ViewDedup,
    /// Constant buffer views and views of placed memory written whole into their slots (`view_inline.rs`), and per-kind counters.
    pub inline: crate::view_inline::ViewInline,
    pub page_pools: Vec<Option<(u64, u32)>>,
}

/// Definitions buffers keep at most this many words (8 MiB) after a batch.
const KEEP_WORDS: usize = 1 << 20;

impl Context {
    pub(crate) fn new(newer: bool, backend: Box<dyn Backend>) -> Self {
        Self {
            newer,
            backend,
            state: Tracked::with_default(LockId::State),
            order: Tracked::new(LockId::Order, ()),
            completions: crate::completion::Completions::new(),
            pump: Mutex::new(None),
            start: Instant::now(),
            recording: std::sync::atomic::AtomicU32::new(1),
        }
    }

    pub(crate) fn timestamp(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    pub(crate) fn next_recording(&self) -> u32 {
        self.recording
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Hands the definitions made so far and this queue operation to the backend, and returns the serial the backend gave
    /// (when it completes later). The definitions lock is not held while the backend works: another thread may create
    /// objects meanwhile, and its definitions go in the next batch. On an error the definitions stay for the next one.
    pub(crate) fn submit(
        &self,
        recordings: &[Recording<'_>],
        queue: &[u64],
    ) -> Result<Option<u64>, BackendError> {
        let _order = self.order.lock();
        let mut taken = {
            let mut st = self.state.lock();
            let spare = std::mem::take(&mut st.spare);
            std::mem::replace(&mut st.pending, spare)
        };
        let result = self.backend.submit_serial(Batch {
            definitions: taken.as_slice(),
            recordings,
            queue,
        });
        let mut st = self.state.lock();
        match result {
            Ok(serial) => {
                taken.clear();
                taken.shrink_to(KEEP_WORDS);
                st.spare = taken;
                Ok(serial)
            }
            Err(e) => {
                // Put the definitions back in front of what came meanwhile.
                let newer = std::mem::replace(&mut st.pending, taken);
                st.pending.extend(newer.as_slice());
                Err(e)
            }
        }
    }

    /// Starts the thread that completes fences when the backend reports finished batches (a backend that completes by itself
    /// has none). `self` must stay at this address until it is dropped (the device allocation does).
    pub(crate) fn start_pump(&self) {
        if self.backend.completes_immediately() {
            return;
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let me = self as *const Context as usize;
        let spawned = std::thread::Builder::new().name("tessera-shim pump".into()).spawn(move || {
            // SAFETY: `Context::drop` sets the flag and joins this thread before the context's memory goes.
            let ctx = unsafe { &*(me as *const Context) };
            let mut last = 0u64;
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                match ctx.backend.wait_completed(last, 100) {
                    Completion::Done(done) => {
                        if done > last {
                            last = done;
                            ctx.complete(done);
                        }
                    }
                    Completion::Lost => {
                        // Nothing will finish any more: complete everything so that the title does not wait for ever.
                        ctx.complete(u64::MAX);
                        break;
                    }
                    Completion::Unsupported => break,
                }
            }
        });
        match spawned {
            Ok(thread) => *self.pump.lock().unwrap_or_else(|e| e.into_inner()) = Some(Pump { stop, thread: Some(thread) }),
            Err(e) => crate::log::shim_log!("tessera-shim: could not start the completion thread: {e}"),
        }
    }

    /// Everything up to `serial` has finished: sets the fences and applies the writes of those batches.
    pub(crate) fn complete(&self, serial: u64) {
        self.completions.complete(serial, |item| crate::queue::apply_item(self, item));
    }

    /// Keeps `item` until `serial` completes.
    pub(crate) fn register(&self, serial: u64, item: crate::completion::Item) {
        self.completions.register(serial, item, |item| crate::queue::apply_item(self, item));
    }

    /// The memory the shim itself holds for the periodic log line.
    pub(crate) fn memory_line(&self) -> String {
        let words = RECORD_WORDS.load(std::sync::atomic::Ordering::Relaxed);
        let st = self.state.lock();
        let (made, freed) = (
            crate::list::LISTS_MADE.load(std::sync::atomic::Ordering::Relaxed),
            crate::list::LISTS_FREED.load(std::sync::atomic::Ordering::Relaxed),
        );
        format!(
            "shim retains: resource memory zero-filled {} MiB, record buffers {} MiB (pending definitions {} MiB used), shader hashes {}; containers sent {} ({} MiB), named by hash {} (saved {} MiB), completions waiting {}; lists alive {} (made {}, freed {}), view definitions made {} (seen {}, hits {}, map entries {}, past the cap {}); view kinds (seen/hits/table entries/inline/unfit) {}; inline views: constant {}, placed {}, padding left out {}, shapes held {} (made {}, found again {}, refused when full {}, placed views with a padding word set {}); {}",
            crate::definitions::MEMORY_BYTES.load(std::sync::atomic::Ordering::Relaxed) >> 20,
            (words * 8) >> 20,
            (st.pending.as_slice().len() * 8) >> 20,
            st.shaders_seen.len(),
            crate::pipelines::SHADERS_SENT.load(std::sync::atomic::Ordering::Relaxed),
            crate::pipelines::SHADER_BYTES_SENT.load(std::sync::atomic::Ordering::Relaxed) >> 20,
            crate::pipelines::SHADERS_REUSED.load(std::sync::atomic::Ordering::Relaxed),
            crate::pipelines::SHADER_BYTES_SAVED.load(std::sync::atomic::Ordering::Relaxed) >> 20,
            self.completions.waiting(),
            made.saturating_sub(freed),
            made,
            freed,
            st.views_made,
            st.views.seen,
            st.views.hits,
            st.views.entries(),
            st.views.fallbacks,
            kind_line(&st.inline),
            if st.inline.constant { "on" } else { "off" },
            if st.inline.placed { "on" } else { "off" },
            if st.inline.padding { "yes" } else { "no" },
            st.inline.shapes(),
            st.inline.shapes(),
            st.inline.shape_hits,
            st.inline.shape_full,
            st.inline.padding_set,
            crate::ledger::recorded_line(),
        )
    }
}

/// `name a/b/c/d/e` for every kind that was seen (`view_inline.rs` `KindStats`).
fn kind_line(inline: &crate::view_inline::ViewInline) -> String {
    let parts: Vec<String> = crate::view_inline::KIND_NAMES
        .iter()
        .zip(&inline.stats)
        .filter(|(_, s)| s.seen != 0)
        .map(|(name, s)| format!("{name} {}/{}/{}/{}/{}", s.seen, s.hits, s.entries, s.inline, s.unfit))
        .collect();
    if parts.is_empty() { "none".into() } else { parts.join(", ") }
}

impl Drop for Context {
    fn drop(&mut self) {
        if let Some(mut pump) = self.pump.lock().unwrap_or_else(|e| e.into_inner()).take() {
            pump.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(t) = pump.thread.take() {
                let _ = t.join();
            }
        }
        // The fences waiting belong to a device that is going away.
        self.completions.leak();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_proto::calls::Close;

    #[test]
    fn records_past_the_limit_are_counted_but_not_kept_and_the_trace_cannot_be_dumped() {
        let null = NullBackend::default();
        null.capture.lock().unwrap().limit_words = 4;
        let mut words = Records::default();
        for _ in 0..8 {
            words.push(ObjectId::NULL, &Close {}).unwrap();
        }
        let batch = || Batch {
            definitions: &[],
            recordings: &[],
            queue: words.as_slice(),
        };
        null.submit(batch()).unwrap();
        null.submit(batch()).unwrap();
        assert_eq!(null.count(Opcode::Close), 16);
        let capture = null.capture.lock().unwrap();
        assert!(capture.truncated);
        assert!(capture.kept_words <= 4);
        drop(capture);
        assert!(null.dump(Path::new("/nonexistent/never-written")).is_err());
    }
}
