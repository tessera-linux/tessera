//! The live tee: what the live renderer executed, written as a trace the offline replay reads (plan P2,
//! `docs/research/53` section 5, `docs/trace-format.md` section 16).
//!
//! `TESSERA_LIVE_TEE=<dir>,<first_present>,<n_presents>` arms it; unset, nothing is made and every hook is one
//! thread-local load. Armed, the renderer thread writes one file `<dir>/tee-<unix seconds>-p<first>.tess`:
//!
//! - **Definitions from the first batch on.** Every object and view record the renderer applied without an error
//!   ([`definition`]), in arrival order, releases included, with inline shader bytes turned into shader references and
//!   the containers stored once in Shaders chunks (what `live.rs` `define` does). So the trace holds every definition the
//!   renderer holds at the window start. Memory records of a batch are not written: live ignores them.
//! - **The window.** From the end of present `first_present - 1` to present `first_present + n_presents - 1`: a
//!   `CaptureStart`, then every queue record (`Execute`, `Signal`, `Wait`, `Present`, `CopyPageMappings`) in order. An
//!   `Execute` is written only when the engine ran it (its submission began, [`submission`]); its recordings get new
//!   tags of the tee's own (the shim's tags are not unique over a run) and are written as they came.
//! - **Memory.** At the first submission of the window, a snapshot: every slot the live world shows, with the bytes its
//!   pool page holds (what the GPU reads; a slot with no pool page is mapped with no data, as live shows it). After it,
//!   what the copy stage writes
//!   into the pool ([`copied`]) and unmaps ([`unmapped`]), and the bytes of a slot first named in the window. Each slot
//!   is page id `(address >> 16) + 1`, allocated and mapped with `AllocPages` / `MapPages` before its first data. The
//!   bytes staged during an `Execute` are one epoch, applied by a `MemSync` just before that `Execute`.
//! - **Renderer writes.** Read-back landings into title memory ([`renderer_write`]), in an optional RendererWrites
//!   chunk. The replay applies nothing from it: the next staging copies the landed bytes as an ordinary change.
//!
//! The trace is finished (index, header, flush) when the last present of the window has been written, or when it passes
//! `TESSERA_LIVE_TEE_MAX_GIB` (default 8). A run that ends earlier leaves a valid prefix (no index); the replay reads it.
//!
//! // shortcut: the movie-plane path reads title memory without the copy stage (`textures.rs`); the tee writes the whole
//! slots it covers as page data ([`title_bytes`]). What breaks: in the replay those slots hold the plane bytes, in live
//! their pool pages kept older bytes. Only the plane image reads them in live.
//! // shortcut: the GPU-side state at the window start other than pool memory is not in the trace: image contents
//! (render targets, history buffers, textures converted from older bytes and not refreshed), the host descriptor arrays,
//! the indirect and depth-twin state. The replay rebuilds them from the window's memory and records. A difference
//! between the live picture and the replay of the tee therefore points at such state.
//! // shortcut: a slot the copy stage writes twice in one submission (after a renderer write invalidates it) is one
//! entry per write in the same epoch; the last wins in the replay. Counted in `restaged`.
//! // shortcut: a shared-pool world (`POOL_XMEM`, `LIVE_USE_POOL`) shows pooled slots without the copy stage. The tee
//! refuses such a world at the snapshot and stops.
//! // shortcut: executes the frame skip (`TESSERA_LIVE_SKIP`) or the present limit skips never reach the engine and are
//! not in the trace; the skipped present's `Present` record is.

use crate::world::World;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use tessera_proto::any::AnyCall;
use tessera_proto::calls::Call;
use tessera_proto::chunk::{CHUNK_OPTIONAL, CaptureInfo, ChunkKind, IndexEntry, RendererWriteHeader, ShaderEntryHeader, Totals, encode_index, index_payload_bytes};
use tessera_proto::create::{CreatePipeline, ShaderRef, Subobject, Subobjects, subobject};
use tessera_proto::memory::{AllocPages, MapPages, MemSync, PageEntryHeader, UnmapPages};
use tessera_proto::pack::{Items, Words32};
use tessera_proto::queue::Execute;
use tessera_proto::reader::IoSink;
use tessera_proto::record::{MAX_RECORD_WORDS, OpClass, Record, RecordWriter};
use tessera_proto::trace::TraceHeader;
use tessera_proto::views::{CaptureEnd, CaptureStart};
use tessera_proto::writer::TraceWriter;
use tessera_proto::{ObjectId, Opcode, PAGE_SIZE, RecordReader};

/// The first word of every log line.
pub const PREFIX: &str = "tessera-tee:";
/// Default size limit of a tee file.
pub const DEFAULT_MAX_BYTES: u64 = 8 << 30;
/// A Pages chunk is written when its payload reaches this.
const PAGES_CHUNK_BYTES: usize = 64 << 20;
/// The timeline is written as a chunk when it reaches this many words.
const TIMELINE_CHUNK_WORDS: usize = 512 << 10;

/// What `TESSERA_LIVE_TEE` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeeConfig {
    /// The folder of the file (outside the repository).
    pub dir: PathBuf,
    /// The first present of the window, counting from 1.
    pub first_present: u64,
    /// Presents in the window.
    pub presents: u64,
    /// Bytes after which teeing stops.
    pub max_bytes: u64,
}

impl TeeConfig {
    /// Reads `<dir>,<first_present>,<n_presents>`. `None` (unset or empty) is off.
    pub fn parse(value: Option<&str>, max_gib: Option<&str>) -> Result<Option<TeeConfig>, String> {
        let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else { return Ok(None) };
        let parts: Vec<&str> = v.rsplitn(3, ',').collect();
        let [n, first, dir] = parts[..] else { return Err(format!("TESSERA_LIVE_TEE={v:?} is not <dir>,<first_present>,<n_presents>")) };
        let num = |s: &str, what: &str| s.trim().parse::<u64>().ok().filter(|x| *x > 0).ok_or(format!("TESSERA_LIVE_TEE: {what} {s:?} is not a number above 0"));
        let max_bytes = match max_gib.map(str::trim).filter(|s| !s.is_empty()) {
            None => DEFAULT_MAX_BYTES,
            Some(g) => g.parse::<f64>().ok().filter(|g| *g > 0.0).map(|g| (g * (1u64 << 30) as f64) as u64).ok_or(format!("TESSERA_LIVE_TEE_MAX_GIB={g:?} is not a number above 0"))?,
        };
        if dir.trim().is_empty() {
            return Err("TESSERA_LIVE_TEE names no folder".into());
        }
        Ok(Some(TeeConfig { dir: PathBuf::from(dir.trim()), first_present: num(first, "first present")?, presents: num(n, "present count")?, max_bytes }))
    }
}

/// True when `dir` holds a checkout of this repository (its policy check and its protocol crate).
fn is_repo_root(dir: &Path) -> bool {
    dir.join("tools/policy-check.sh").is_file() && dir.join("crates/tessera-proto").is_dir()
}

/// The absolute form of `dir`, refused when it lies inside a checkout of this repository (traces hold game data,
/// `docs/policy.md`). The nearest existing ancestor is resolved; nothing is created.
pub fn outside_repo(dir: &Path) -> Result<PathBuf, String> {
    let abs = if dir.is_absolute() { dir.to_path_buf() } else { std::env::current_dir().map_err(|e| e.to_string())?.join(dir) };
    let mut existing = abs.as_path();
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    while !existing.exists() {
        rest.push(existing.file_name().ok_or_else(|| format!("{} has no existing ancestor", abs.display()))?);
        existing = existing.parent().ok_or_else(|| format!("{} has no existing ancestor", abs.display()))?;
    }
    let mut full = existing.canonicalize().map_err(|e| format!("{}: {e}", existing.display()))?;
    for c in rest.iter().rev() {
        full.push(c);
    }
    if let Some(root) = full.ancestors().find(|a| is_repo_root(a)) {
        return Err(format!("{} lies inside the repository at {} (traces stay outside the tree)", full.display(), root.display()));
    }
    // The checkout this library was built from, in case its markers were removed.
    if let Ok(root) = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize()
        && full.starts_with(&root)
    {
        return Err(format!("{} lies inside the repository at {} (traces stay outside the tree)", full.display(), root.display()));
    }
    Ok(full)
}

/// Where the tee is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Definitions are written; the window has not started.
    Before,
    /// Inside the window.
    Window,
    /// The trace is finished (or teeing stopped); nothing more is written.
    Done,
}

/// What the tee counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TeeStats {
    /// Definition records written.
    pub definitions: u64,
    /// Shader containers stored.
    pub shaders: u64,
    /// Executes written.
    pub executes: u64,
    /// Executes seen in the window that the engine did not run.
    pub executes_not_run: u64,
    /// Presents written.
    pub presents: u64,
    /// Slots in the snapshot.
    pub snapshot_slots: u64,
    /// Of them with no pool page (written as zero).
    pub snapshot_dataless: u64,
    /// Page entries written after the snapshot.
    pub pages: u64,
    /// Of them all zero.
    pub zero_pages: u64,
    /// Slots mapped with no page data after the snapshot (shown as zero without a pool page, as live does).
    pub dataless: u64,
    /// Unmaps written.
    pub unmaps: u64,
    /// Slots written a second time in one submission.
    pub restaged: u64,
    /// Slots written from the movie-plane path.
    pub plane_slots: u64,
    /// Read-back landings written.
    pub renderer_writes: u64,
    /// Slots beyond the page-id range (not written).
    pub out_of_range: u64,
}

struct OpenExec {
    object: ObjectId,
    timestamp: u64,
    token: u64,
    flags: u32,
    recordings: Vec<Vec<u64>>,
    ran: bool,
}

/// The tee over any seekable byte sink (a file in use, memory in the tests).
pub struct Tee<W: Write + Seek> {
    cfg: TeeConfig,
    w: TraceWriter<IoSink<W>>,
    index: Vec<IndexEntry>,
    totals: Totals,
    phase: Phase,
    presents_seen: u64,
    timeline: Vec<u64>,
    shaders_seen: HashSet<[u8; 32]>,
    shader_parts: Vec<u8>,
    next_tag: u32,
    epoch: u32,
    epoch_chunks: u32,
    epoch_data: bool,
    open: Option<OpenExec>,
    mem: Vec<u64>,
    pages: Vec<u8>,
    rw: Vec<u8>,
    /// Per slot (`address >> 16`): mapped in the trace now.
    slots: HashMap<u64, bool>,
    in_epoch: HashSet<u64>,
    snapshot_done: bool,
    scratch: Vec<u64>,
    /// Counters.
    pub stats: TeeStats,
    /// Why teeing stopped early, if it did.
    pub stopped: Option<String>,
}

fn is_shader_stage(kind: u32) -> bool {
    matches!(kind, subobject::VS | subobject::PS | subobject::DS | subobject::HS | subobject::GS | subobject::CS | subobject::AS | subobject::MS)
}

fn raw_words<'a>(rec: &Record<'a>) -> impl Iterator<Item = u64> + 'a {
    std::iter::once(rec.header.to_word()).chain(rec.args.iter().copied())
}

fn page_id(slot: u64) -> Option<u32> {
    u32::try_from(slot + 1).ok().filter(|id| *id < u32::MAX)
}

impl<W: Write + Seek> Tee<W> {
    /// Starts a trace on `sink`: the header and the Info chunk. Before the first present the window may already be open
    /// (`first_present` 1).
    pub fn new(sink: W, cfg: TeeConfig) -> std::io::Result<Self> {
        let mut header = TraceHeader::new();
        header.frames_requested = u32::try_from(cfg.presents).unwrap_or(u32::MAX);
        header.created_unix_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let w = TraceWriter::new(IoSink(sink), header)?;
        let mut t = Tee {
            cfg,
            w,
            index: Vec::new(),
            totals: Totals::default(),
            phase: Phase::Before,
            presents_seen: 0,
            timeline: Vec::new(),
            shaders_seen: HashSet::new(),
            shader_parts: Vec::new(),
            next_tag: 1,
            epoch: 1,
            epoch_chunks: 0,
            epoch_data: false,
            open: None,
            mem: Vec::new(),
            pages: Vec::new(),
            rw: Vec::new(),
            slots: HashMap::new(),
            in_epoch: HashSet::new(),
            snapshot_done: false,
            scratch: vec![0u64; MAX_RECORD_WORDS],
            stats: TeeStats::default(),
            stopped: None,
        };
        let info = CaptureInfo { recorder_version: 1, address_bits: 40, title_hash: [0; 32], frames_requested: header.frames_requested, flags: 0, reserved: [0; 2] };
        t.chunk(ChunkKind::Info as u16, 0, 0, &[&info.encode()])?;
        t.maybe_open();
        Ok(t)
    }

    /// Where the tee is.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Bytes written so far.
    pub fn bytes(&self) -> u64 {
        self.w.offset()
    }

    fn chunk(&mut self, kind: u16, tag: u32, flags: u8, parts: &[&[u8]]) -> std::io::Result<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        let pos = self.w.write_stored(kind, tag, flags, 0, len as u64, parts)?;
        self.index.push(pos.index_entry());
        Ok(())
    }

    fn push<'c, C: Call<'c>>(&mut self, object: ObjectId, call: &C) -> Vec<u64> {
        let mut w = RecordWriter::new(&mut self.scratch);
        match w.push_call(object, call) {
            Ok(()) => w.as_words().to_vec(),
            Err(e) => {
                eprintln!("{PREFIX} a {} record could not be encoded ({e}); left out", C::OPCODE.name());
                Vec::new()
            }
        }
    }

    fn maybe_open(&mut self) {
        if self.phase == Phase::Before && self.presents_seen + 1 >= self.cfg.first_present {
            self.phase = Phase::Window;
            let r = self.push(ObjectId::NULL, &CaptureStart { clock_origin_ns: 0, frames_requested: u32::try_from(self.cfg.presents).unwrap_or(u32::MAX) });
            self.timeline.extend(r);
            self.totals.timeline_records += 1;
            eprintln!("{PREFIX} window opens after present {} ({} presents from present {})", self.presents_seen, self.cfg.presents, self.cfg.first_present);
        }
    }

    /// A failed write stops the tee; the file keeps what was written before.
    fn guard(&mut self, r: std::io::Result<()>) {
        if let Err(e) = r {
            self.stop(format!("write failed: {e}"));
        }
    }

    fn stop(&mut self, why: String) {
        if self.phase != Phase::Done {
            eprintln!("{PREFIX} teeing stops: {why}");
            self.stopped = Some(why);
            self.phase = Phase::Done;
            let _ = self.w.sink_mut().0.flush();
        }
    }

    fn flush_timeline(&mut self) -> std::io::Result<()> {
        if !self.shader_parts.is_empty() {
            let parts = std::mem::take(&mut self.shader_parts);
            self.chunk(ChunkKind::Shaders as u16, 0, 0, &[&parts])?;
        }
        if !self.timeline.is_empty() {
            let bytes: Vec<u8> = self.timeline.iter().flat_map(|w| w.to_le_bytes()).collect();
            self.timeline.clear();
            self.chunk(ChunkKind::Records as u16, 0, 0, &[&bytes])?;
        }
        if self.w.offset() > self.cfg.max_bytes {
            let why = format!("the file passed {} bytes (TESSERA_LIVE_TEE_MAX_GIB)", self.cfg.max_bytes);
            self.finish_inner(Some(why))?;
        }
        Ok(())
    }

    fn timeline_full(&mut self) -> std::io::Result<()> {
        if self.timeline.len() >= TIMELINE_CHUNK_WORDS { self.flush_timeline() } else { Ok(()) }
    }

    /// An object or view record the renderer applied.
    pub fn definition(&mut self, rec: &Record<'_>, call: &AnyCall<'_>) {
        if self.phase == Phase::Done || !matches!(rec.opcode.class(), OpClass::Object | OpClass::View) {
            return;
        }
        let r = self.close_exec();
        self.guard(r);
        if self.phase == Phase::Done {
            return;
        }
        let words = match call {
            AnyCall::CreatePipeline(c) if c.subobjects.iter().flatten().any(|o| is_shader_stage(o.kind) && !o.data.is_empty()) => {
                let mut refs: Vec<ShaderRef> = c.shaders.iter().collect();
                let mut rest: Vec<Subobject<'_>> = Vec::new();
                for o in c.subobjects.iter().flatten() {
                    if is_shader_stage(o.kind) && !o.data.is_empty() {
                        let bytes: Vec<u8> = o.data.iter().collect();
                        let hash: [u8; 32] = *blake3::hash(&bytes).as_bytes();
                        if self.shaders_seen.insert(hash) {
                            let h = ShaderEntryHeader { hash, stage: o.kind, len: bytes.len() as u32 };
                            self.shader_parts.extend_from_slice(&h.encode());
                            self.shader_parts.extend_from_slice(&bytes);
                            self.shader_parts.extend(std::iter::repeat_n(0u8, h.padding()));
                            self.stats.shaders += 1;
                            self.totals.shaders += 1;
                            self.totals.shader_bytes += bytes.len() as u64;
                        }
                        refs.push(ShaderRef { stage: o.kind, hash });
                    } else {
                        rest.push(o);
                    }
                }
                let converted = CreatePipeline { kind: c.kind, root_signature: c.root_signature, shaders: Items::Typed(&refs), subobjects: Subobjects::Typed(&rest) };
                self.push(rec.object(), &converted)
            }
            _ => raw_words(rec).collect(),
        };
        self.timeline.extend(words);
        self.stats.definitions += 1;
        self.totals.timeline_records += 1;
        if rec.opcode.class() == OpClass::Object && rec.opcode != Opcode::ReleaseObject {
            self.totals.objects += 1;
        }
        let r = self.timeline_full();
        self.guard(r);
    }

    /// A queue record of a batch, before the engine acts on it; `recordings` are the batch's.
    pub fn queue(&mut self, rec: &Record<'_>, call: &AnyCall<'_>, recordings: &[(u32, Vec<u64>)]) {
        if self.phase == Phase::Done {
            return;
        }
        let r = self.close_exec();
        self.guard(r);
        match call {
            AnyCall::Present(_) | AnyCall::PresentPlanes(_) => {
                if self.phase == Phase::Window {
                    self.timeline.extend(raw_words(rec));
                    self.totals.timeline_records += 1;
                    self.totals.frames += 1;
                    self.stats.presents += 1;
                }
                self.presents_seen += 1;
                if self.phase == Phase::Window && self.presents_seen >= self.cfg.first_present + self.cfg.presents - 1 {
                    let r = self.finish_inner(None);
                    self.guard(r);
                    return;
                }
                if self.phase == Phase::Window {
                    let r = self.flush_timeline().and_then(|()| self.w.sink_mut().0.flush());
                    self.guard(r);
                }
                self.maybe_open();
            }
            _ if self.phase != Phase::Window => {}
            AnyCall::Execute(e) => {
                let recs = e.recordings.iter().map(|t| recordings.iter().find(|r| r.0 == t).map(|r| r.1.clone())).collect::<Option<Vec<_>>>();
                match recs {
                    Some(recordings) => self.open = Some(OpenExec { object: rec.object(), timestamp: e.timestamp, token: e.token, flags: e.flags, recordings, ran: false }),
                    // Live refuses an Execute whose recordings are not in the batch.
                    None => self.stats.executes_not_run += 1,
                }
            }
            AnyCall::Signal(_) | AnyCall::Wait(_) | AnyCall::CopyPageMappings(_) => {
                self.timeline.extend(raw_words(rec));
                self.totals.timeline_records += 1;
            }
            _ => {}
        }
    }

    /// True when the next [`Tee::submission`] takes the snapshot.
    pub fn wants_snapshot(&self) -> bool {
        self.phase == Phase::Window && !self.snapshot_done
    }

    /// The engine began a submission (the open `Execute` runs). `snapshot` hands every slot the world shows to the
    /// function it is given, with the bytes of its pool page (`None`: no pool page), one slot at a time; it is called
    /// once, at the window's first submission.
    pub fn submission(&mut self, snapshot: impl FnOnce(&mut dyn FnMut(u64, Option<&[u8]>)) -> Result<(), String>) {
        if self.phase != Phase::Window {
            return;
        }
        if let Some(o) = &mut self.open {
            o.ran = true;
        }
        self.in_epoch.clear();
        if !self.snapshot_done {
            self.snapshot_done = true;
            let t = std::time::Instant::now();
            let r = snapshot(&mut |a, bytes| {
                self.stats.snapshot_slots += 1;
                self.stats.snapshot_dataless += u64::from(bytes.is_none());
                self.page(a, bytes);
            });
            match r {
                Ok(()) => {
                    let n = self.stats.snapshot_slots;
                    self.stats.pages = 0;
                    self.stats.zero_pages = 0;
                    self.stats.dataless = 0;
                    self.in_epoch.clear();
                    // The snapshot is its own epoch, applied before the staging of the first submission.
                    let r = self.sync();
                    self.guard(r);
                    eprintln!("{PREFIX} snapshot of {n} slots ({} without a pool page) in {} ms, file at {} MiB", self.stats.snapshot_dataless, t.elapsed().as_millis(), self.w.offset() >> 20);
                }
                Err(why) => self.stop(why),
            }
        }
    }

    fn map_slot(&mut self, slot: u64, id: u32) {
        match self.slots.get(&slot) {
            Some(true) => {}
            seen => {
                if seen.is_none() {
                    let r = self.push(ObjectId::NULL, &AllocPages { first_page: id, count: 1 });
                    self.mem.extend(r);
                    self.totals.memory_records += 1;
                }
                let ids = [id];
                let r = self.push(ObjectId::NULL, &MapPages { address: slot * PAGE_SIZE, pages: Words32::Typed(&ids) });
                self.mem.extend(r);
                self.totals.memory_records += 1;
                self.slots.insert(slot, true);
            }
        }
    }

    /// Page data for the 64 KiB slot of `addr` (`None` or all zero: a zero page).
    fn page(&mut self, addr: u64, bytes: Option<&[u8]>) {
        if self.phase != Phase::Window {
            return;
        }
        let slot = addr / PAGE_SIZE;
        let Some(id) = page_id(slot) else {
            self.stats.out_of_range += 1;
            return;
        };
        if !self.in_epoch.insert(slot) {
            self.stats.restaged += 1;
        }
        self.map_slot(slot, id);
        // A slot without a pool page is shown with none in the replay too: mapped, no entry (a ZERO entry would give it one).
        let Some(bytes) = bytes else {
            self.stats.dataless += 1;
            return;
        };
        let data = Some(bytes).filter(|b| b.len() == PAGE_SIZE as usize && b.iter().any(|x| *x != 0));
        let h = PageEntryHeader { page: id, mask: 0xffff, flags: if data.is_some() { 0 } else { PageEntryHeader::ZERO } };
        self.pages.extend_from_slice(&h.encode());
        if let Some(d) = data {
            self.pages.extend_from_slice(d);
            self.totals.page_bytes += d.len() as u64;
        } else {
            self.stats.zero_pages += 1;
        }
        self.stats.pages += 1;
        self.totals.delta_pages += 1;
        self.epoch_data = true;
        if self.pages.len() >= PAGES_CHUNK_BYTES {
            let r = self.flush_pages();
            self.guard(r);
            // The size limit is also checked here, so the snapshot cannot pass it by more than one Pages chunk.
            if self.phase == Phase::Window && self.w.offset() > self.cfg.max_bytes {
                let why = format!("the file passed {} bytes (TESSERA_LIVE_TEE_MAX_GIB)", self.cfg.max_bytes);
                let r = self.finish_inner(Some(why));
                self.guard(r);
            }
        }
    }

    fn flush_pages(&mut self) -> std::io::Result<()> {
        if self.pages.is_empty() {
            return Ok(());
        }
        let p = std::mem::take(&mut self.pages);
        self.chunk(ChunkKind::Pages as u16, self.epoch, 0, &[&p])?;
        self.epoch_chunks += 1;
        Ok(())
    }

    /// Ends the epoch: its last Pages chunk, its renderer writes, the `MemSync` after its memory records.
    fn sync(&mut self) -> std::io::Result<()> {
        if !self.rw.is_empty() {
            let p = std::mem::take(&mut self.rw);
            self.chunk(ChunkKind::RendererWrites as u16, self.epoch, CHUNK_OPTIONAL, &[&p])?;
        }
        if self.epoch_data {
            self.flush_pages()?;
            let r = self.push(ObjectId::NULL, &MemSync { epoch: self.epoch, chunks: self.epoch_chunks });
            self.mem.extend(r);
            self.totals.memory_records += 1;
            self.epoch += 1;
            self.epoch_chunks = 0;
            self.epoch_data = false;
        }
        let mem = std::mem::take(&mut self.mem);
        self.timeline.extend(mem);
        Ok(())
    }

    /// The copy stage wrote the slot of `addr` (`None`: shown as zero with no pool page).
    pub fn copied(&mut self, addr: u64, bytes: Option<&[u8]>) {
        self.page(addr, bytes);
    }

    /// The copy stage found the slot of `addr` unchanged: written only when the trace does not have the slot yet.
    pub fn unchanged(&mut self, addr: u64, bytes: &[u8]) {
        if self.phase == Phase::Window && !self.slots.contains_key(&(addr / PAGE_SIZE)) {
            self.page(addr, Some(bytes));
        }
    }

    /// The copy stage unmapped the slot of `addr`.
    pub fn unmapped(&mut self, addr: u64) {
        let slot = addr / PAGE_SIZE;
        if self.phase == Phase::Window && self.slots.get(&slot) == Some(&true) {
            let r = self.push(ObjectId::NULL, &UnmapPages { address: slot * PAGE_SIZE, count: 1 });
            self.mem.extend(r);
            self.totals.memory_records += 1;
            self.slots.insert(slot, false);
            self.stats.unmaps += 1;
        }
    }

    /// Whole slots read from title memory outside the copy stage (the movie-plane path).
    pub fn plane_slot(&mut self, addr: u64, bytes: &[u8]) {
        if self.phase == Phase::Window {
            self.stats.plane_slots += 1;
            self.page(addr, Some(bytes));
        }
    }

    /// The renderer stored `bytes` at title address `addr` (a read-back landing).
    pub fn renderer_write(&mut self, addr: u64, bytes: &[u8]) {
        if self.phase != Phase::Window {
            return;
        }
        let h = RendererWriteHeader { address: addr, len: bytes.len() as u64 };
        self.rw.extend_from_slice(&h.encode());
        self.rw.extend_from_slice(bytes);
        self.rw.extend(std::iter::repeat_n(0u8, h.padding()));
        self.stats.renderer_writes += 1;
    }

    /// Writes the open `Execute` if the engine ran it: its recordings, its epoch, then `[memory records, MemSync,
    /// Execute]` in the timeline.
    fn close_exec(&mut self) -> std::io::Result<()> {
        let Some(o) = self.open.take() else { return Ok(()) };
        if !o.ran {
            self.stats.executes_not_run += 1;
            return Ok(());
        }
        let mut tags = Vec::with_capacity(o.recordings.len());
        for words in &o.recordings {
            let tag = self.next_tag;
            self.next_tag += 1;
            tags.push(tag);
            for r in RecordReader::new(words).flatten() {
                self.totals.list_records += 1;
                self.totals.draws += u64::from(r.opcode.is_draw());
                self.totals.dispatches += u64::from(r.opcode.is_dispatch());
            }
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            self.chunk(ChunkKind::Records as u16, tag, 0, &[&bytes])?;
            self.totals.recordings += 1;
        }
        self.sync()?;
        let r = self.push(o.object, &Execute { timestamp: o.timestamp, token: o.token, flags: o.flags, recordings: Words32::Typed(&tags) });
        self.timeline.extend(r);
        self.totals.timeline_records += 1;
        self.totals.executes += 1;
        self.stats.executes += 1;
        self.timeline_full()
    }

    fn finish_inner(&mut self, early: Option<String>) -> std::io::Result<()> {
        if self.phase == Phase::Done {
            return Ok(());
        }
        self.phase = Phase::Done;
        self.sync()?;
        let r = self.push(ObjectId::NULL, &CaptureEnd {});
        self.timeline.extend(r);
        self.totals.timeline_records += 1;
        if !self.shader_parts.is_empty() {
            let parts = std::mem::take(&mut self.shader_parts);
            self.chunk(ChunkKind::Shaders as u16, 0, 0, &[&parts])?;
        }
        let bytes: Vec<u8> = self.timeline.iter().flat_map(|w| w.to_le_bytes()).collect();
        self.timeline.clear();
        self.chunk(ChunkKind::Records as u16, 0, 0, &[&bytes])?;
        self.totals.chunks = self.index.len() as u64;
        // Memory records are timeline records too; they are counted apart until here.
        self.totals.timeline_records += self.totals.memory_records;
        let mut payload = vec![0u8; index_payload_bytes(self.index.len())];
        encode_index(&self.totals, &self.index, &mut payload);
        self.w.header_mut().draws = self.totals.draws;
        self.w.header_mut().frames = self.stats.presents;
        self.w.finish(&payload)?;
        self.w.sink_mut().0.flush()?;
        if let Some(why) = &early {
            eprintln!("{PREFIX} teeing stops: {why}");
        }
        self.stopped = early;
        let s = self.stats;
        eprintln!(
            "{PREFIX} trace finished: {} presents, {} executes ({} not run), {} draws, {} definitions, {} shaders, snapshot {} slots, {} pages after it ({} zero), {} unmaps, {} restaged, {} plane slots, {} renderer writes, {} out of range, {} MiB",
            s.presents, s.executes, s.executes_not_run, self.totals.draws, s.definitions, s.shaders, s.snapshot_slots, s.pages, s.zero_pages, s.unmaps, s.restaged, s.plane_slots, s.renderer_writes, s.out_of_range, self.w.offset() >> 20
        );
        Ok(())
    }

    /// Ends the trace now (the last present of the window was written, or the caller stops).
    pub fn finish(&mut self) -> std::io::Result<()> {
        self.close_exec()?;
        self.finish_inner(None)
    }

    /// The sink, once the trace is finished.
    pub fn into_inner(self) -> W {
        self.w.into_sink().0
    }
}

// ---- The renderer thread's tee and the hooks ----

const UNINIT: u8 = 0;
const OFF: u8 = 1;
const BEFORE: u8 = 2;
const WINDOW: u8 = 3;

/// The tee of a run: a buffered file.
type FileTee = Tee<std::io::BufWriter<std::fs::File>>;

thread_local! {
    static STATE: Cell<u8> = const { Cell::new(UNINIT) };
    static TEE: RefCell<Option<FileTee>> = const { RefCell::new(None) };
}

fn state_of(p: Phase) -> u8 {
    match p {
        Phase::Before => BEFORE,
        Phase::Window => WINDOW,
        Phase::Done => OFF,
    }
}

/// Opens the file the environment asks for. `None` when the tee is off or refused (logged).
fn from_env() -> Option<FileTee> {
    let cfg = match TeeConfig::parse(std::env::var("TESSERA_LIVE_TEE").ok().as_deref(), std::env::var("TESSERA_LIVE_TEE_MAX_GIB").ok().as_deref()) {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(e) => {
            eprintln!("{PREFIX} {e}; the tee is off");
            return None;
        }
    };
    let dir = match outside_repo(&cfg.dir) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{PREFIX} refused: {e}; the tee is off");
            return None;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("{PREFIX} {}: {e}; the tee is off", dir.display());
        return None;
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = dir.join(format!("tee-{secs}-p{}.tess", cfg.first_present));
    let file = match std::fs::File::create(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{PREFIX} {}: {e}; the tee is off", path.display());
            return None;
        }
    };
    eprintln!("{PREFIX} writing {} (presents {} to {}, limit {} MiB)", path.display(), cfg.first_present, cfg.first_present + cfg.presents - 1, cfg.max_bytes >> 20);
    match Tee::new(std::io::BufWriter::with_capacity(8 << 20, file), cfg) {
        Ok(t) => Some(t),
        Err(e) => {
            eprintln!("{PREFIX} {}: {e}; the tee is off", path.display());
            None
        }
    }
}

fn with_tee(f: impl FnOnce(&mut FileTee)) {
    if STATE.with(Cell::get) == UNINIT {
        let t = from_env();
        STATE.with(|s| s.set(t.as_ref().map_or(OFF, |t| state_of(t.phase()))));
        TEE.with(|c| *c.borrow_mut() = t);
    }
    if STATE.with(Cell::get) == OFF {
        return;
    }
    TEE.with(|c| {
        let mut b = c.borrow_mut();
        if let Some(t) = b.as_mut() {
            f(t);
            let s = state_of(t.phase());
            STATE.with(|x| x.set(s));
            if s == OFF {
                // The trace is finished: the file is closed.
                *b = None;
            }
        }
    });
}

/// True inside the window (one thread-local load).
#[inline]
pub fn armed() -> bool {
    STATE.with(Cell::get) == WINDOW
}

/// Hook (`live.rs`): a definition record the renderer applied.
pub fn definition(rec: &Record<'_>, call: &AnyCall<'_>) {
    if STATE.with(Cell::get) != OFF {
        with_tee(|t| t.definition(rec, call));
    }
}

/// Hook (`live.rs`): a queue record of a batch, before the engine acts on it.
pub fn queue(rec: &Record<'_>, call: &AnyCall<'_>, recordings: &[(u32, Vec<u64>)]) {
    if STATE.with(Cell::get) != OFF {
        with_tee(|t| t.queue(rec, call, recordings));
    }
}

/// Hook (`World::begin_submission`): a submission begins. The first one in the window takes the snapshot of `world`.
pub fn submission(world: &World) {
    if !armed() {
        return;
    }
    // The wait for the GPU happens outside the tee's borrow, so nothing it calls can reach a hook while the tee is borrowed.
    let mut want = false;
    with_tee(|t| want = t.wants_snapshot());
    let ready = if !want {
        Ok(())
    } else if !world.readback_ok() {
        Err("the live world is not a private copy-stage world (a shared pool shows pooled slots without the copy stage); the tee does not support it".to_string())
    } else {
        crate::submit::settle_before_hazard(crate::periodic::SettleSite::MirrorRead).map_err(|e| format!("waiting for the GPU before the snapshot: {e}"))
    };
    with_tee(|t| t.submission(|put| ready.map(|()| snapshot(world, put))));
}

/// Hands every slot `world` shows to `put`, with the bytes of its pool page (read after the GPU work in flight finished).
fn snapshot(world: &World, put: &mut dyn FnMut(u64, Option<&[u8]>)) {
    let base = world.space.title_base;
    for s in 0..world.space.span / PAGE_SIZE {
        let a = base + s * PAGE_SIZE;
        if world.id_at(a).is_some() {
            put(a, world.read_gpu(a, PAGE_SIZE).as_deref());
        }
    }
}

/// Hook (copy stage): the slot of `addr` was written with `bytes` (`None`: shown as zero without a pool page).
pub fn copied(addr: u64, bytes: Option<&[u8]>) {
    if armed() {
        with_tee(|t| t.copied(addr, bytes));
    }
}

/// Hook (copy stage): the slot of `addr` was read and found unchanged.
pub fn unchanged(addr: u64, bytes: &[u8]) {
    if armed() {
        with_tee(|t| t.unchanged(addr, bytes));
    }
}

/// Hook (copy stage): the slot of `addr` was unmapped.
pub fn unmapped(addr: u64) {
    if armed() {
        with_tee(|t| t.unmapped(addr));
    }
}

/// Hook (`textures.rs`, movie planes): title memory `[addr, addr + len)` was read without the copy stage. The whole slots
/// it covers are read again from title memory and written.
pub fn title_bytes(world: &World, addr: u64, len: u64) {
    if !armed() || len == 0 {
        return;
    }
    let mut buf = vec![0u8; PAGE_SIZE as usize];
    let first = addr / PAGE_SIZE;
    let last = (addr + len - 1) / PAGE_SIZE;
    for s in first..=last {
        world.read_title(s * PAGE_SIZE, &mut buf);
        with_tee(|t| t.plane_slot(s * PAGE_SIZE, &buf));
    }
}

/// Hook (`readback.rs`): the renderer stored `bytes` at title address `addr`.
pub fn renderer_write(addr: u64, bytes: &[u8]) {
    if armed() {
        with_tee(|t| t.renderer_write(addr, bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracefile::TraceFile;
    use std::io::Cursor;
    use tessera_proto::calls::{Close, DrawInstanced, Reset};
    use tessera_proto::create::{CreateAllocator, CreateFence, CreateList, CreateQueue, CreateRootSignature, PIPELINE_STREAM};
    use tessera_proto::memory::PageEntries;
    use tessera_proto::pack::Blob;
    use tessera_proto::queue::{Present, PresentPlanes, Signal};
    use tessera_proto::{ObjectKind, scan::scan};

    fn id(kind: ObjectKind, i: u32) -> ObjectId {
        ObjectId::new(kind, i).unwrap()
    }

    fn words<'c, C: Call<'c>>(object: ObjectId, call: &C) -> Vec<u64> {
        let mut buf = vec![0u64; 4096];
        let mut w = RecordWriter::new(&mut buf);
        w.push_call(object, call).unwrap();
        w.as_words().to_vec()
    }

    fn defs(t: &mut Tee<Cursor<Vec<u8>>>, recs: &[Vec<u64>]) {
        for r in recs {
            for rec in RecordReader::new(r) {
                let rec = rec.unwrap();
                t.definition(&rec, &AnyCall::decode(rec.opcode, rec.args).unwrap());
            }
        }
    }

    fn queue(t: &mut Tee<Cursor<Vec<u8>>>, w: &[u64], recordings: &[(u32, Vec<u64>)]) {
        for rec in RecordReader::new(w) {
            let rec = rec.unwrap();
            t.queue(&rec, &AnyCall::decode(rec.opcode, rec.args).unwrap(), recordings);
        }
    }

    const SHADER: &[u8] = b"tessera tee test: placeholder shader text, ours";
    const A: u64 = 0x1_0000_0000;

    fn queue_obj() -> ObjectId {
        id(ObjectKind::Queue, 1)
    }

    fn list() -> ObjectId {
        id(ObjectKind::List, 1)
    }

    fn recording(instances: u32) -> Vec<u64> {
        let alloc = id(ObjectKind::Allocator, 1);
        let pipe = id(ObjectKind::Pipeline, 1);
        let mut v = words(list(), &Reset { allocator: alloc, pipeline: pipe });
        v.extend(words(list(), &DrawInstanced { vertex_count_per_instance: 3, instance_count: instances, start_vertex: 0, start_instance: 0 }));
        v.extend(words(list(), &Close {}));
        v
    }

    fn execute(tag: u32) -> Vec<u64> {
        words(queue_obj(), &Execute { timestamp: 1, token: 0, flags: 0, recordings: Words32::Typed(&[tag]) })
    }

    fn present() -> Vec<u64> {
        words(queue_obj(), &Present { timestamp: 2, planes: Items::Typed(&[]) })
    }

    fn page_of(b: u8) -> Vec<u8> {
        vec![b; PAGE_SIZE as usize]
    }

    fn first_defs() -> Vec<Vec<u64>> {
        let root = id(ObjectKind::RootSignature, 1);
        let subs = [Subobject { kind: subobject::VS, data: Blob::Typed(SHADER) }, Subobject { kind: subobject::SAMPLE_MASK, data: Blob::Typed(&[0xff; 4]) }];
        vec![
            words(id(ObjectKind::Fence, 1), &CreateFence { initial: 0, flags: 0, address: 0 }),
            words(queue_obj(), &CreateQueue { kind: 0, priority: 0, flags: 0, nodes: 0, pipe: 0, queue: 0, extended: 0 }),
            words(id(ObjectKind::Allocator, 1), &CreateAllocator { kind: 0 }),
            words(root, &CreateRootSignature { blob: Blob::Typed(b"tessera tee test root signature") }),
            words(id(ObjectKind::Pipeline, 1), &CreatePipeline { kind: PIPELINE_STREAM, root_signature: root, shaders: Items::Typed(&[]), subobjects: Subobjects::Typed(&subs) }),
            words(list(), &CreateList { kind: 0, allocator: id(ObjectKind::Allocator, 1), pipeline: id(ObjectKind::Pipeline, 1) }),
        ]
    }

    fn cfg(first: u64, n: u64) -> TeeConfig {
        TeeConfig { dir: PathBuf::from("/nonexistent"), first_present: first, presents: n, max_bytes: DEFAULT_MAX_BYTES }
    }

    /// Three live presents; the window is presents 2 and 3. Present 2: one Execute that runs (snapshot of two slots, a copy, an
    /// unchanged known slot, an unchanged new slot, an unmap, a landing). Present 3: a new definition, an Execute that runs
    /// with the same shim tag again, one that does not run, a Signal.
    fn two_present_sequence() -> (Vec<u8>, TeeStats) {
        let mut t = Tee::new(Cursor::new(Vec::new()), cfg(2, 2)).unwrap();
        assert_eq!(t.phase(), Phase::Before);
        defs(&mut t, &first_defs());
        let r1 = recording(1);
        queue(&mut t, &execute(7), &[(7, r1.clone())]);
        t.submission(|_| panic!("no snapshot before the window"));
        t.copied(A, Some(&page_of(9)));
        queue(&mut t, &present(), &[]);
        assert_eq!(t.phase(), Phase::Window);
        // Present 2.
        let r2 = recording(2);
        queue(&mut t, &execute(7), &[(7, r2.clone())]);
        t.submission(|put| {
            put(A, Some(&page_of(1)));
            put(A + PAGE_SIZE, None);
            put(A + 4 * PAGE_SIZE, Some(&page_of(0)));
            Ok(())
        });
        t.copied(A + 2 * PAGE_SIZE, Some(&page_of(3)));
        t.unchanged(A, &page_of(5));
        t.unchanged(A + 3 * PAGE_SIZE, &page_of(4));
        t.unmapped(A + PAGE_SIZE);
        t.renderer_write(A + 0x40, b"landed");
        queue(&mut t, &present(), &[]);
        // Present 3.
        defs(&mut t, &[words(id(ObjectKind::Allocator, 2), &CreateAllocator { kind: 0 })]);
        let r3 = recording(3);
        queue(&mut t, &execute(7), &[(7, r3.clone())]);
        t.submission(|_| panic!("one snapshot only"));
        t.copied(A, Some(&page_of(6)));
        t.copied(A + 5 * PAGE_SIZE, None);
        queue(&mut t, &execute(7), &[(7, r3.clone())]);
        queue(&mut t, &words(queue_obj(), &Signal { timestamp: 3, fence: id(ObjectKind::Fence, 1), value: 1 }), &[]);
        // What the shim sends.
        queue(&mut t, &words(queue_obj(), &PresentPlanes { timestamp: 4, planes: Items::Typed(&[]) }), &[]);
        assert_eq!(t.phase(), Phase::Done);
        // Nothing after the window is written.
        queue(&mut t, &execute(7), &[(7, r1)]);
        t.copied(A, Some(&page_of(8)));
        let stats = t.stats;
        (t.into_inner().into_inner(), stats)
    }

    fn timeline(file: &mut TraceFile) -> Vec<(Opcode, Vec<u64>)> {
        let mut out = Vec::new();
        for ti in file.timeline.clone() {
            let w = tessera_proto::reader::payload_words(&file.read(ti).unwrap()).unwrap();
            for r in RecordReader::new(&w) {
                let r = r.unwrap();
                out.push((r.opcode, r.args.to_vec()));
            }
        }
        out
    }

    #[test]
    fn a_two_present_window_reads_back_as_the_records_and_memory_it_was_given() {
        let (bytes, stats) = two_present_sequence();
        let s = scan(bytes.as_slice()).unwrap();
        assert!(s.is_clean(), "{:?}", s.problems);
        assert_eq!((stats.presents, stats.executes, stats.executes_not_run), (2, 2, 1));
        assert_eq!((stats.snapshot_slots, stats.snapshot_dataless, stats.unmaps, stats.renderer_writes, stats.dataless), (3, 1, 1, 1, 1));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.tess");
        std::fs::write(&path, &bytes).unwrap();
        let mut f = TraceFile::open(&path).unwrap();
        assert!(f.damaged.is_none());
        assert_eq!(f.header.frames, 2);
        // The shader is stored once, and the pipeline names it by hash.
        let hash = *blake3::hash(SHADER).as_bytes();
        assert_eq!(f.shaders.get(&hash).map(|b| b.as_slice()), Some(SHADER));
        let tl = timeline(&mut f);
        let ops: Vec<Opcode> = tl.iter().map(|r| r.0).filter(|o| !matches!(o, Opcode::AllocPages | Opcode::MapPages | Opcode::UnmapPages)).collect();
        use Opcode::*;
        assert_eq!(ops, vec![CreateFence, CreateQueue, CreateAllocator, CreateRootSignature, CreatePipeline, CreateList, CaptureStart, MemSync, MemSync, Execute, Present, CreateAllocator, MemSync, Execute, Signal, PresentPlanes, CaptureEnd]);
        let pipe = tl.iter().find(|r| r.0 == CreatePipeline).unwrap();
        let AnyCall::CreatePipeline(p) = AnyCall::decode(CreatePipeline, &pipe.1).unwrap() else { unreachable!() };
        assert_eq!(p.shaders.iter().collect::<Vec<_>>(), vec![ShaderRef { stage: subobject::VS, hash }]);
        assert_eq!(p.subobjects.iter().flatten().count(), 1);
        // The executes name new tags; each tag holds the words the batch gave.
        let tags: Vec<u32> = tl.iter().filter(|r| r.0 == Execute).map(|r| match AnyCall::decode(Execute, &r.1) {
            Some(AnyCall::Execute(e)) => e.recordings.iter().next().unwrap(),
            _ => unreachable!(),
        }).collect();
        assert_eq!(tags, vec![1, 2]);
        assert_eq!(f.recording_words(1).unwrap(), recording(2));
        assert_eq!(f.recording_words(2).unwrap(), recording(3));
        // Memory: the snapshot (epoch 1), the first execute's staging (epoch 2), the second's (epoch 3).
        let page = |f: &mut TraceFile, e: u32| -> Vec<(u32, u16, Vec<u8>)> {
            let mut v = Vec::new();
            for i in f.pages.get(&e).cloned().unwrap_or_default() {
                let p = f.read(i).unwrap();
                v.extend(PageEntries::new(&p).map(|x| x.unwrap()).map(|x| (x.header.page, x.header.flags, x.data.to_vec())));
            }
            v
        };
        let id_of = |a: u64| (a / PAGE_SIZE + 1) as u32;
        assert_eq!(page(&mut f, 1), vec![(id_of(A), 0, page_of(1)), (id_of(A + 4 * PAGE_SIZE), PageEntryHeader::ZERO, vec![])]);
        assert_eq!(page(&mut f, 2), vec![(id_of(A + 2 * PAGE_SIZE), 0, page_of(3)), (id_of(A + 3 * PAGE_SIZE), 0, page_of(4))]);
        assert_eq!(page(&mut f, 3), vec![(id_of(A), 0, page_of(6))]);
        assert!(!f.pages.contains_key(&4));
        // The landing is in its own optional chunk.
        let rw: Vec<_> = f.dir.iter().filter(|d| d.header.kind == ChunkKind::RendererWrites as u16).copied().collect();
        assert_eq!(rw.len(), 1);
        assert_eq!(rw[0].header.flags & CHUNK_OPTIONAL, CHUNK_OPTIONAL);
        // The replay's pre-scan finds the memory range.
        let sc = crate::replay::prescan(&mut f).unwrap();
        assert_eq!((sc.min, sc.max), (A, A + 6 * PAGE_SIZE));
    }

    #[test]
    fn the_dry_replay_reads_a_teed_trace() {
        let (bytes, _) = two_present_sequence();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.tess");
        std::fs::write(&path, &bytes).unwrap();
        let r = crate::dry::run_frames(&path, None).unwrap();
        for l in &r.lines {
            eprintln!("{l}");
        }
        // The walk saw both executes of the window (two draws). Its summary counts `Present` records only, not the
        // `PresentPlanes` of present 3 (dry.rs).
        assert!(r.lines.iter().any(|l| l.starts_with("summary: executes 2, presents 1, draws 2,")), "{:?}", r.lines);
    }

    #[test]
    fn the_window_bounds_are_the_presents_asked_for() {
        // Window at present 1, one present: open from the start, finished at the first present.
        let mut t = Tee::new(Cursor::new(Vec::new()), cfg(1, 1)).unwrap();
        assert_eq!(t.phase(), Phase::Window);
        defs(&mut t, &first_defs());
        queue(&mut t, &execute(3), &[(3, recording(1))]);
        t.submission(|_| Ok(()));
        queue(&mut t, &present(), &[]);
        assert_eq!((t.phase(), t.stats.executes, t.stats.presents), (Phase::Done, 1, 1));
        // A run that never reaches the window: definitions only, no CaptureStart, no executes.
        let mut t = Tee::new(Cursor::new(Vec::new()), cfg(5, 2)).unwrap();
        defs(&mut t, &first_defs());
        for _ in 0..3 {
            queue(&mut t, &execute(3), &[(3, recording(1))]);
            t.submission(|_| panic!("outside the window"));
            t.copied(A, Some(&page_of(1)));
            queue(&mut t, &present(), &[]);
        }
        assert_eq!((t.phase(), t.stats.executes, t.stats.pages), (Phase::Before, 0, 0));
        // The fifth present opens it: after present 4.
        queue(&mut t, &present(), &[]);
        assert_eq!(t.phase(), Phase::Window);
        t.finish().unwrap();
        let bytes = t.into_inner().into_inner();
        let s = scan(bytes.as_slice()).unwrap();
        assert!(s.is_clean(), "{:?}", s.problems);
        assert_eq!(s.stats.count(Opcode::Execute), 0);
        assert_eq!(s.stats.count(Opcode::CaptureStart), 1);
    }

    #[test]
    fn the_size_limit_stops_teeing_with_a_finished_file() {
        let mut c = cfg(1, 100);
        c.max_bytes = 1 << 20;
        let mut t = Tee::new(Cursor::new(Vec::new()), c).unwrap();
        defs(&mut t, &first_defs());
        let mut k = 0u64;
        while t.phase() == Phase::Window {
            queue(&mut t, &execute(3), &[(3, recording(1))]);
            t.submission(|_| Ok(()));
            for s in 0..4 {
                t.copied(A + s * PAGE_SIZE, Some(&page_of(k as u8 + 1)));
            }
            queue(&mut t, &present(), &[]);
            k += 1;
            assert!(k < 50);
        }
        assert!(t.stopped.is_some());
        let bytes = t.into_inner().into_inner();
        let s = scan(bytes.as_slice()).unwrap();
        assert!(s.is_clean(), "{:?}", s.problems);
        assert!(bytes.len() < 2 << 20);
    }

    #[test]
    fn off_makes_no_tee_and_bad_values_are_refused() {
        assert_eq!(TeeConfig::parse(None, None), Ok(None));
        assert_eq!(TeeConfig::parse(Some(" "), None), Ok(None));
        assert!(TeeConfig::parse(Some("/x,0,3"), None).is_err());
        assert!(TeeConfig::parse(Some("/x,3"), None).is_err());
        assert!(TeeConfig::parse(Some("/x,1,2"), Some("-1")).is_err());
        let c = TeeConfig::parse(Some("/a,b/dir,900,3"), Some("0.5")).unwrap().unwrap();
        assert_eq!((c.dir, c.first_present, c.presents, c.max_bytes), (PathBuf::from("/a,b/dir"), 900, 3, 1 << 29));
        // A thread whose environment names no tee is never armed and creates nothing.
        std::thread::spawn(|| {
            assert!(!armed());
            renderer_write(0, b"x");
            copied(A, None);
            assert_eq!(STATE.with(Cell::get), UNINIT, "the hooks of the window do not read the environment");
            if std::env::var_os("TESSERA_LIVE_TEE").is_none() {
                let w = present();
                let rec = RecordReader::new(&w).next().unwrap().unwrap();
                super::queue(&rec, &AnyCall::decode(rec.opcode, rec.args).unwrap(), &[]);
                assert_eq!(STATE.with(Cell::get), OFF);
            }
            assert!(TEE.with(|t| t.borrow().is_none()));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_folder_inside_the_repository_is_refused() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(outside_repo(here).is_err());
        assert!(outside_repo(&here.join("not/made/yet")).is_err());
        let d = tempfile::tempdir().unwrap();
        let ok = outside_repo(&d.path().join("tee")).unwrap();
        assert!(ok.ends_with("tee"));
        assert!(!d.path().join("tee").exists(), "nothing is created");
    }
}
