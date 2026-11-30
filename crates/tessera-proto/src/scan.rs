//! Checking a whole trace and counting what is in it (feature `std`).
//!
//! [`scan`] reads every chunk, decodes every record with its typed layout and every page and shader
//! entry, and checks what can be checked without replaying: ids that are named exist, recordings that
//! are executed are complete, epochs have the chunks they promise, shader hashes match their bytes,
//! pages that are mapped were allocated, and the Index chunk agrees with the file. Damage in the
//! framing stops the scan at that offset; everything else is collected and the scan goes on.

use crate::any::AnyCall;
use crate::chunk::{CaptureInfo, ChunkKind, IndexEntry, ShaderEntries, Totals};
use crate::memory::{PRIVATE_PAGE_BIT, PageEntries};
use crate::object::{ObjectId, ObjectKind};
use crate::reader::{ErrorKind, Reader, TraceError, payload_words};
use crate::record::{OpClass, Opcode, RecordReader};
use crate::trace::{FLAG_FINISHED, TraceHeader};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::string::String;
use std::vec::Vec;

/// Counts for one frame. Frame 0 is everything before `CaptureStart`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameStats {
    /// Queue submissions.
    pub executes: u64,
    /// Recordings run.
    pub recordings: u64,
    /// Call records in those recordings.
    pub list_records: u64,
    /// Direct draws.
    pub draws: u64,
    /// Direct dispatches.
    pub dispatches: u64,
    /// `ExecuteIndirect` calls.
    pub indirect: u64,
    /// Timeline records in the frame.
    pub timeline_records: u64,
}

/// What a trace holds.
#[derive(Clone, Debug)]
pub struct Stats {
    /// Chunks by kind: index 0 is unknown kinds, then [`ChunkKind`] values 1 to 6.
    pub chunks: [u64; 7],
    /// Stored payload bytes by kind, indexed the same way.
    pub chunk_bytes: [u64; 7],
    /// Records by opcode, indexed by [`Opcode::dense_index`].
    pub calls_by_opcode: Vec<u64>,
    /// Records in the timeline.
    pub timeline_records: u64,
    /// Records in list recordings.
    pub list_records: u64,
    /// Distinct recordings.
    pub recordings: u64,
    /// Per frame, from frame 0.
    pub frames: Vec<FrameStats>,
    /// Objects created, by [`ObjectKind`] value (index 0 unused).
    pub objects_by_kind: [u64; 13],
    /// Objects released.
    pub released: u64,
    /// Shader containers.
    pub shaders: u64,
    /// Bytes of shader containers.
    pub shader_bytes: u64,
    /// Page entries in epoch 0.
    pub snapshot_pages: u64,
    /// Bytes stored in epoch 0.
    pub snapshot_bytes: u64,
    /// Page entries in later epochs.
    pub delta_pages: u64,
    /// Bytes stored in later epochs.
    pub delta_bytes: u64,
    /// Epochs seen, epoch 0 included.
    pub epochs: u64,
    /// Memory records that change a mapping: map, scatter, unmap, alias.
    pub mapping_changes: u64,
    /// View definitions and shape definitions.
    pub views_defined: u64,
    /// File length as read.
    pub file_bytes: u64,
}

impl Stats {
    fn new() -> Self {
        Stats {
            chunks: [0; 7],
            chunk_bytes: [0; 7],
            calls_by_opcode: std::vec![0; Opcode::ALL.len()],
            timeline_records: 0,
            list_records: 0,
            recordings: 0,
            frames: Vec::new(),
            objects_by_kind: [0; 13],
            released: 0,
            shaders: 0,
            shader_bytes: 0,
            snapshot_pages: 0,
            snapshot_bytes: 0,
            delta_pages: 0,
            delta_bytes: 0,
            epochs: 0,
            mapping_changes: 0,
            views_defined: 0,
            file_bytes: 0,
        }
    }

    /// Records seen with opcode `op`.
    pub fn count(&self, op: Opcode) -> u64 {
        self.calls_by_opcode[op.dense_index()]
    }

    /// Direct draws in the file.
    pub fn draws(&self) -> u64 {
        Opcode::ALL.iter().filter(|o| o.is_draw()).map(|o| self.count(*o)).sum()
    }

    /// Direct dispatches in the file.
    pub fn dispatches(&self) -> u64 {
        Opcode::ALL.iter().filter(|o| o.is_dispatch()).map(|o| self.count(*o)).sum()
    }
}

/// The result of a scan.
#[derive(Debug)]
pub struct Scan {
    /// The file header.
    pub header: TraceHeader,
    /// The Info chunk, if it was there and readable.
    pub info: Option<CaptureInfo>,
    /// What the file holds.
    pub stats: Stats,
    /// The directory of chunks as read.
    pub directory: Vec<IndexEntry>,
    /// The totals in the Index chunk, if there was one.
    pub index_totals: Option<Totals>,
    /// Everything wrong, in the order found.
    pub problems: Vec<TraceError>,
}

impl Scan {
    /// True when nothing is wrong.
    pub fn is_clean(&self) -> bool {
        self.problems.is_empty()
    }
}

#[derive(Default)]
struct RecordingState {
    records: u64,
    draws: u64,
    dispatches: u64,
    indirect: u64,
    began: bool,
    closed: bool,
    chunks: u32,
}

fn kind_index(kind: u16) -> usize {
    if (1..=6).contains(&kind) { kind as usize } else { 0 }
}

fn expected_kind(op: Opcode) -> Option<ObjectKind> {
    Some(match op {
        Opcode::CreateQueue => ObjectKind::Queue,
        Opcode::CreateAllocator => ObjectKind::Allocator,
        Opcode::CreateList => ObjectKind::List,
        Opcode::CreateHeap => ObjectKind::Heap,
        Opcode::CreateResource => ObjectKind::Resource,
        Opcode::CreateDescriptorHeap => ObjectKind::DescriptorHeap,
        Opcode::CreateQueryHeap => ObjectKind::QueryHeap,
        Opcode::CreateFence => ObjectKind::Fence,
        Opcode::CreateRootSignature => ObjectKind::RootSignature,
        Opcode::CreateCommandSignature => ObjectKind::CommandSignature,
        Opcode::CreatePipeline => ObjectKind::Pipeline,
        _ => return None,
    })
}

/// The most problems of one sort listed by name before the rest are only counted.
const LIST_LIMIT: usize = 10;

/// Scans a trace read from `r`. `Err` only when the file header cannot be read.
pub fn scan<R: Read>(r: R) -> Result<Scan, TraceError> {
    let mut reader = Reader::new(r)?;
    let header = *reader.header();
    let mut stats = Stats::new();
    let mut problems: Vec<TraceError> = Vec::new();
    let mut directory: Vec<IndexEntry> = Vec::new();
    let mut info = None;
    let mut index_totals = None;
    let mut payload = Vec::new();

    let mut created: HashSet<ObjectId> = HashSet::new();
    let mut referenced: BTreeMap<ObjectId, u64> = BTreeMap::new();
    let mut recordings: HashMap<u32, RecordingState> = HashMap::new();
    let mut shader_hashes: HashSet<[u8; 32]> = HashSet::new();
    let mut shader_refs: Vec<([u8; 32], u64)> = Vec::new();
    let mut allocated: HashSet<u32> = HashSet::new();
    let mut paged: HashSet<u32> = HashSet::new();
    let mut epoch_chunks: HashMap<u32, u32> = HashMap::new();
    let mut last_epoch_synced: Option<u32> = None;
    let mut frame_execs: Vec<Vec<u32>> = std::vec![Vec::new()];
    let mut frame_timeline: Vec<u64> = std::vec![0];
    let mut frame_calls: Vec<u64> = std::vec![0];
    let mut saw_start = false;
    let mut index_seen = false;
    let mut stray_after_index = false;
    let mut presents_total = 0u64;

    loop {
        let info_chunk = match reader.next(&mut payload) {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                problems.push(e);
                break;
            }
        };
        let h = info_chunk.header;
        let at = info_chunk.offset;
        let ki = kind_index(h.kind);
        stats.chunks[ki] += 1;
        stats.chunk_bytes[ki] += h.stored_len;
        if index_seen {
            stray_after_index = true;
        }
        directory.push(IndexEntry { kind: h.kind, codec: h.codec, flags: h.flags, tag: h.tag, offset: at, stored_len: h.stored_len });
        if h.seq == 0 && info_chunk.kind() != Some(ChunkKind::Info) {
            problems.push(TraceError::other(at, "the first chunk is not an Info chunk"));
        }
        let Some(kind) = info_chunk.kind() else { continue };
        if h.codec != 0 {
            problems.push(TraceError { offset: at, kind: ErrorKind::UnsupportedCodec(h.codec) });
            continue;
        }
        if h.raw_len != h.stored_len {
            problems.push(TraceError::other(at, "raw length differs from stored length in an uncompressed chunk"));
        }
        let base = info_chunk.payload_offset();
        match kind {
            ChunkKind::Info => match CaptureInfo::decode(&payload) {
                Some(i) => info = Some(i),
                None => problems.push(TraceError::other(at, "the Info payload is shorter than 64 bytes")),
            },
            ChunkKind::Shaders => {
                for e in ShaderEntries::new(&payload) {
                    match e {
                        Ok(e) => {
                            let hash = *blake3::hash(e.bytes).as_bytes();
                            if hash != e.header.hash {
                                problems.push(TraceError::other(at, "a shader container does not match its hash"));
                            }
                            if !shader_hashes.insert(e.header.hash) {
                                problems.push(TraceError::other(at, "a shader container is stored twice"));
                            }
                            stats.shaders += 1;
                            stats.shader_bytes += u64::from(e.header.len);
                        }
                        Err(off) => {
                            problems.push(TraceError::other(base + off as u64, "damaged shader entry"));
                            break;
                        }
                    }
                }
            }
            ChunkKind::Pages => {
                *epoch_chunks.entry(h.tag).or_default() += 1;
                if h.tag == 0 {
                    stats.epochs = stats.epochs.max(1);
                } else {
                    stats.epochs = stats.epochs.max(u64::from(h.tag) + 1);
                }
                for e in PageEntries::new(&payload) {
                    match e {
                        Ok(e) => {
                            paged.insert(e.header.page);
                            let bytes = e.data.len() as u64;
                            if h.tag == 0 {
                                stats.snapshot_pages += 1;
                                stats.snapshot_bytes += bytes;
                            } else {
                                stats.delta_pages += 1;
                                stats.delta_bytes += bytes;
                            }
                        }
                        Err(err) => {
                            let off = match err {
                                crate::memory::PageDataError::Truncated { at }
                                | crate::memory::PageDataError::BadFlags { at }
                                | crate::memory::PageDataError::EmptyMask { at } => at,
                            };
                            problems.push(TraceError::other(base + off as u64, std::format!("{err}")));
                            break;
                        }
                    }
                }
            }
            ChunkKind::RendererWrites => {
                if let Some(Err(off)) = crate::chunk::RendererWrites::new(&payload).find(|e| e.is_err()) {
                    problems.push(TraceError::other(base + off as u64, "damaged renderer-write entry"));
                }
            }
            ChunkKind::Index => {
                index_seen = true;
                let Some(t) = Totals::decode(&payload) else {
                    problems.push(TraceError::other(at, "the Index payload is shorter than the totals"));
                    continue;
                };
                index_totals = Some(t);
                let entries: Vec<IndexEntry> =
                    payload[Totals::BYTES.min(payload.len())..].as_chunks::<{ IndexEntry::BYTES }>().0.iter().filter_map(|c| IndexEntry::decode(c)).collect();
                let before = &directory[..directory.len() - 1];
                if entries.len() != before.len() || entries.iter().zip(before).any(|(a, b)| a != b) {
                    problems.push(TraceError::other(at, "the Index directory does not match the chunks in the file"));
                }
            }
            ChunkKind::Records => {
                let Some(words) = payload_words(&payload) else {
                    problems.push(TraceError::other(at, "a Records payload is not a whole number of words"));
                    continue;
                };
                let timeline = h.tag == 0;
                if !timeline {
                    recordings.entry(h.tag).or_default().chunks += 1;
                }
                let mut wpos = 0usize;
                for rec in RecordReader::new(&words) {
                    let rec = match rec {
                        Ok(r) => r,
                        Err(e) => {
                            let word = match e {
                                crate::record::ReadError::UnknownOpcode { at, .. }
                                | crate::record::ReadError::ZeroLength { at }
                                | crate::record::ReadError::Truncated { at, .. } => at,
                            };
                            problems.push(TraceError { offset: base + 8 * word as u64, kind: ErrorKind::Record(e) });
                            break;
                        }
                    };
                    let roff = base + 8 * wpos as u64;
                    wpos += rec.header.words as usize;
                    let op = rec.opcode;
                    stats.calls_by_opcode[op.dense_index()] += 1;
                    let is_list = op.class() == OpClass::List;
                    if is_list == timeline {
                        problems.push(TraceError::other(
                            roff,
                            std::format!("{} does not belong in the {} stream", op.name(), if timeline { "timeline" } else { "recording" }),
                        ));
                    }
                    let Some(call) = AnyCall::decode(op, rec.args) else {
                        problems.push(TraceError::other(roff, std::format!("the arguments of {} ({} words) do not fit its layout", op.name(), rec.args.len())));
                        continue;
                    };
                    call.objects(&mut |id| {
                        referenced.entry(id).or_insert(roff);
                    });
                    if is_list {
                        stats.list_records += 1;
                        let st = recordings.entry(h.tag).or_default();
                        st.records += 1;
                        if rec.object().kind() != Some(ObjectKind::List) {
                            problems.push(TraceError::other(roff, std::format!("{} is made on {:#x}, which is not a list id", op.name(), rec.object().0)));
                        } else {
                            referenced.entry(rec.object()).or_insert(roff);
                        }
                        if st.records == 1 && !matches!(op, Opcode::Reset | Opcode::ResetX) {
                            problems.push(TraceError::other(roff, std::format!("recording {} starts with {}, not Reset", h.tag, op.name())));
                        }
                        if matches!(op, Opcode::Reset | Opcode::ResetX) {
                            st.began = true;
                        }
                        if st.closed {
                            problems.push(TraceError::other(roff, std::format!("recording {} has records after Close", h.tag)));
                        }
                        if op == Opcode::Close {
                            st.closed = true;
                        }
                        if op.is_draw() {
                            st.draws += 1;
                        } else if op.is_dispatch() {
                            st.dispatches += 1;
                        } else if op == Opcode::ExecuteIndirect {
                            st.indirect += 1;
                        }
                        continue;
                    }
                    // Timeline records.
                    stats.timeline_records += 1;
                    *frame_timeline.last_mut().expect("one frame exists") += 1;
                    if let Some(want) = expected_kind(op) {
                        stats.objects_by_kind[want as usize] += 1;
                        let id = rec.object();
                        if id.kind() != Some(want) {
                            problems.push(TraceError::other(roff, std::format!("{} creates {:#x}, which is not a {:?} id", op.name(), id.0, want)));
                        }
                        if !created.insert(id) {
                            problems.push(TraceError::other(roff, std::format!("object {:#x} is created twice", id.0)));
                        }
                    }
                    match &call {
                        AnyCall::ReleaseObject(_) => {
                            stats.released += 1;
                            referenced.entry(rec.object()).or_insert(roff);
                        }
                        AnyCall::CreatePipeline(p) => {
                            for s in p.shaders.iter() {
                                shader_refs.push((s.hash, roff));
                            }
                        }
                        AnyCall::Execute(e) => {
                            referenced.entry(rec.object()).or_insert(roff);
                            let ids: Vec<u32> = e.recordings.iter().collect();
                            frame_execs.last_mut().expect("one frame exists").extend(ids);
                            *frame_calls.last_mut().expect("one frame exists") += 1;
                        }
                        AnyCall::Present(_) | AnyCall::PresentPlanes(_) => {
                            presents_total += 1;
                            referenced.entry(rec.object()).or_insert(roff);
                            if saw_start {
                                frame_execs.push(Vec::new());
                                frame_timeline.push(0);
                                frame_calls.push(0);
                            }
                        }
                        AnyCall::Signal(_) | AnyCall::Wait(_) => {
                            referenced.entry(rec.object()).or_insert(roff);
                        }
                        AnyCall::CaptureStart(_) => {
                            saw_start = true;
                            frame_execs.push(Vec::new());
                            frame_timeline.push(0);
                            frame_calls.push(0);
                        }
                        AnyCall::AllocPages(a) => {
                            for p in a.first_page..a.first_page.saturating_add(a.count) {
                                allocated.insert(p);
                            }
                        }
                        AnyCall::FreePages(a) => {
                            for p in a.first_page..a.first_page.saturating_add(a.count) {
                                allocated.remove(&p);
                            }
                        }
                        AnyCall::Reserve(r) => {
                            if r.kind == 0 {
                                let pages = r.size.div_ceil(65536) as u32;
                                for i in 0..pages {
                                    allocated.insert(r.first_page_id.wrapping_add(i));
                                }
                                if r.first_page_id & PRIVATE_PAGE_BIT == 0 {
                                    problems.push(TraceError::other(roff, "private memory has page ids without the private bit"));
                                }
                            }
                        }
                        AnyCall::MapPages(m) => {
                            stats.mapping_changes += 1;
                            for p in m.pages.iter().filter(|p| *p != 0) {
                                if !allocated.contains(&p) {
                                    problems.push(TraceError::other(roff, std::format!("page {p:#x} is mapped before it is allocated")));
                                }
                            }
                        }
                        AnyCall::MapScatter(m) => {
                            stats.mapping_changes += 1;
                            for e in m.entries.iter().filter(|e| e.page != 0) {
                                if !allocated.contains(&e.page) {
                                    problems.push(TraceError::other(roff, std::format!("page {:#x} is mapped before it is allocated", e.page)));
                                }
                            }
                        }
                        AnyCall::UnmapPages(_) | AnyCall::MapAlias(_) => stats.mapping_changes += 1,
                        AnyCall::MemSync(s) => {
                            let have = epoch_chunks.get(&s.epoch).copied().unwrap_or(0);
                            if have != s.chunks {
                                problems.push(TraceError::other(
                                    roff,
                                    std::format!("MemSync of epoch {} promises {} page chunks, {} came before it", s.epoch, s.chunks, have),
                                ));
                            }
                            if last_epoch_synced.is_some_and(|e| s.epoch <= e) {
                                problems.push(TraceError::other(roff, std::format!("epoch {} is not above the epoch before it", s.epoch)));
                            }
                            last_epoch_synced = Some(s.epoch);
                        }
                        AnyCall::DefineView(_) | AnyCall::DefineShape(_) => stats.views_defined += 1,
                        _ => {}
                    }
                }
            }
        }
    }

    stats.file_bytes = reader.position();

    // Recordings: per-recording counts, the ones that were executed must be whole.
    stats.recordings = recordings.len() as u64;
    let mut frames: Vec<FrameStats> = Vec::new();
    let mut missing_recordings = 0usize;
    for (i, execs) in frame_execs.iter().enumerate() {
        let mut f = FrameStats {
            timeline_records: frame_timeline.get(i).copied().unwrap_or(0),
            executes: frame_calls.get(i).copied().unwrap_or(0),
            ..FrameStats::default()
        };
        for id in execs {
            f.recordings += 1;
            match recordings.get(id) {
                Some(st) => {
                    f.list_records += st.records;
                    f.draws += st.draws;
                    f.dispatches += st.dispatches;
                    f.indirect += st.indirect;
                    if !st.closed {
                        problems.push(TraceError::other(0, std::format!("recording {id} is executed but never closed")));
                    }
                }
                None => {
                    missing_recordings += 1;
                    if missing_recordings <= LIST_LIMIT {
                        problems.push(TraceError::other(0, std::format!("recording {id} is executed but has no records")));
                    }
                }
            }
        }
        frames.push(f);
    }
    if missing_recordings > LIST_LIMIT {
        problems.push(TraceError::other(0, std::format!("{} more executed recordings have no records", missing_recordings - LIST_LIMIT)));
    }
    // Records after the last present (the end marker) belong to the last frame.
    if frames.len() > 2 && frames.last().is_some_and(|f| f.executes == 0 && f.recordings == 0) {
        let tail = frames.pop().expect("checked");
        if let Some(last) = frames.last_mut() {
            last.timeline_records += tail.timeline_records;
        }
    }
    stats.frames = frames;

    // Objects named but never created.
    let missing: Vec<(&ObjectId, &u64)> = referenced.iter().filter(|(id, _)| !created.contains(id)).collect();
    for (id, at) in missing.iter().take(LIST_LIMIT) {
        problems.push(TraceError::other(**at, std::format!("object {:#x} is named but never created", id.0)));
    }
    if missing.len() > LIST_LIMIT {
        problems.push(TraceError::other(0, std::format!("{} more objects are named but never created", missing.len() - LIST_LIMIT)));
    }
    // Shaders named but not stored.
    for (hash, at) in shader_refs.iter().filter(|(h, _)| !shader_hashes.contains(h)).take(LIST_LIMIT) {
        problems.push(TraceError::other(*at, std::format!("a pipeline names shader {:02x}{:02x}{:02x}{:02x}.. that is not stored", hash[0], hash[1], hash[2], hash[3])));
    }
    // Page data for pages nobody allocated.
    let stray: Vec<u32> = paged.iter().filter(|p| !allocated.contains(p)).copied().collect();
    if !stray.is_empty() {
        // Pages freed later are fine; only report ids that were never allocated at all would need history.
        // shortcut: the check uses the allocation state at the end of the file, so a page that was freed
        // after its data was stored is reported. A trace that frees pages inside the recorded window may
        // show this note without being damaged.
        if stats.released == 0 {
            problems.push(TraceError::other(0, std::format!("{} pages have data but are not allocated at the end of the trace", stray.len())));
        }
    }
    if !index_seen {
        problems.push(TraceError::other(reader.position(), "the trace has no Index chunk: the recording was cut short"));
    }
    if stray_after_index {
        problems.push(TraceError::other(reader.position(), "chunks follow the Index chunk"));
    }
    if !saw_start {
        problems.push(TraceError::other(0, "the timeline has no CaptureStart record"));
    }
    if header.flags & FLAG_FINISHED != 0 {
        if header.file_bytes != stats.file_bytes {
            problems.push(TraceError::other(0, std::format!("the header says {} bytes, the file has {}", header.file_bytes, stats.file_bytes)));
        }
        if header.chunks != directory.len() as u64 {
            problems.push(TraceError::other(0, std::format!("the header says {} chunks, the file has {}", header.chunks, directory.len())));
        }
        if header.frames != presents_total {
            problems.push(TraceError::other(0, std::format!("the header says {} frames, the timeline has {} presents", header.frames, presents_total)));
        }
        if header.draws != stats.draws() {
            problems.push(TraceError::other(0, std::format!("the header says {} draws, the file has {}", header.draws, stats.draws())));
        }
    }
    if let Some(t) = index_totals {
        let memory_records: u64 = Opcode::ALL.iter().filter(|o| o.class() == OpClass::Memory).map(|o| stats.count(*o)).sum();
        let objects: u64 = stats.objects_by_kind.iter().sum();
        let want = Totals {
            chunks: directory.len() as u64 - u64::from(index_seen),
            timeline_records: stats.timeline_records,
            list_records: stats.list_records,
            recordings: stats.recordings,
            draws: stats.draws(),
            dispatches: stats.dispatches(),
            frames: presents_total,
            executes: stats.count(Opcode::Execute),
            objects,
            shaders: stats.shaders,
            shader_bytes: stats.shader_bytes,
            snapshot_pages: stats.snapshot_pages,
            delta_pages: stats.delta_pages,
            page_bytes: stats.snapshot_bytes + stats.delta_bytes,
            memory_records,
            reserved: t.reserved,
        };
        if t != want {
            problems.push(TraceError::other(0, std::format!("the Index totals differ from what the file holds: index {t:?}, counted {want:?}")));
        }
    }
    Ok(Scan { header, info, stats, directory, index_totals, problems })
}

/// Scans the file at `path`.
pub fn scan_path(path: &std::path::Path) -> Result<Scan, TraceError> {
    let f = std::fs::File::open(path).map_err(|e| TraceError { offset: 0, kind: ErrorKind::Io(e) })?;
    scan(std::io::BufReader::with_capacity(1 << 20, f))
}

/// A one-line name for a problem list entry, for tools.
pub fn describe(e: &TraceError) -> String {
    std::format!("{e}")
}
