//! `tessera-trace heaps`: replays the page table and the page data of descriptor heaps only, and says what
//! the heap slots hold at the end of the snapshot, at every present and at the end.
//!
//! Output is counts and word statistics of descriptor slots (no asset bytes). `--dump <dir>` writes the
//! raw slots of one heap to `<dir>/heap-<n>-<label>.bin` (outside the repository; game data).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use tessera_proto::any::AnyCall;
use tessera_proto::chunk::ChunkKind;
use tessera_proto::memory::{PRIVATE_PAGE_BIT, PageEntries, PageEntryHeader, PIECE_BYTES, ReserveKind};
use tessera_proto::reader::{Reader, payload_words};
use tessera_proto::record::RecordReader;
use tessera_proto::views::VIEW_TAG;
use tessera_proto::PAGE_SIZE;

/// One descriptor heap as the trace created it.
#[derive(Clone, Copy, Debug)]
pub struct Heap {
    /// Order of creation.
    pub n: usize,
    /// 0 views, 1 samplers, 2 RTV, 3 DSV.
    pub kind: u32,
    /// Slots.
    pub count: u32,
    /// Bit 0 shader visible.
    pub flags: u32,
    /// Bytes per slot.
    pub slot_bytes: u32,
    /// Title address of slot 0.
    pub start: u64,
}

impl Heap {
    fn bytes(&self) -> u64 {
        u64::from(self.count) * u64::from(self.slot_bytes)
    }
    fn label(&self) -> String {
        let k = ["views", "samplers", "rtv", "dsv"].get(self.kind as usize).copied().unwrap_or("?");
        format!("{k}{}", if self.flags & 1 != 0 { "-visible" } else { "-staging" })
    }
}

/// A piece of page data waiting for its page to be kept.
type Piece = (u32, u16, u16, Vec<u8>);

/// Page table and the data of the ids that matter.
#[derive(Default)]
pub struct Mem {
    slots: HashMap<u64, u32>,
    data: HashMap<u32, Vec<u8>>,
    keep: HashSet<u32>,
    watch_slots: HashSet<u64>,
    pending: HashMap<u32, Vec<Piece>>,
}

impl Mem {
    fn map(&mut self, slot: u64, id: u32) {
        if id == 0 {
            self.slots.remove(&slot);
        } else {
            self.slots.insert(slot, id);
            if self.watch_slots.contains(&slot) {
                self.keep.insert(id);
            }
        }
    }

    fn apply(&mut self, call: &AnyCall<'_>) {
        match call {
            AnyCall::Reserve(r) if r.kind == ReserveKind::Private as u32 => {
                for i in 0..r.size.div_ceil(PAGE_SIZE) {
                    self.map(r.address / PAGE_SIZE + i, r.first_page_id + i as u32);
                }
            }
            AnyCall::Release(r) => {
                for i in 0..r.size.div_ceil(PAGE_SIZE) {
                    self.map(r.address / PAGE_SIZE + i, 0);
                }
            }
            AnyCall::MapPages(m) => {
                for (k, id) in m.pages.iter().enumerate() {
                    self.map(m.address / PAGE_SIZE + k as u64, id);
                }
            }
            AnyCall::MapScatter(m) => {
                for e in m.entries.iter() {
                    self.map(e.address / PAGE_SIZE, e.page);
                }
            }
            AnyCall::UnmapPages(u) => {
                for i in 0..u64::from(u.count) {
                    self.map(u.address / PAGE_SIZE + i, 0);
                }
            }
            AnyCall::MapAlias(a) => {
                for k in 0..a.len.div_ceil(PAGE_SIZE) {
                    let id = if a.from == 0 { 0 } else { self.slots.get(&(a.from / PAGE_SIZE + k)).copied().unwrap_or(0) };
                    self.map(a.to / PAGE_SIZE + k, id);
                }
            }
            _ => {}
        }
    }

    fn apply_epoch(&mut self, epoch: u32) {
        for (id, mask, flags, bytes) in self.pending.remove(&epoch).unwrap_or_default() {
            let page = self.data.entry(id).or_insert_with(|| vec![0; PAGE_SIZE as usize]);
            let mut at = 0;
            for piece in 0..16 {
                if mask & (1 << piece) == 0 {
                    continue;
                }
                let dst = &mut page[piece * PIECE_BYTES..(piece + 1) * PIECE_BYTES];
                if flags & PageEntryHeader::ZERO != 0 {
                    dst.fill(0);
                } else {
                    dst.copy_from_slice(&bytes[at..at + PIECE_BYTES]);
                    at += PIECE_BYTES;
                }
            }
        }
    }

    /// The bytes of `[addr, addr+len)`; `None` pieces (unmapped or no data) are returned as zeros with
    /// the number of bytes that had no data.
    fn read(&self, addr: u64, len: usize) -> (Vec<u8>, usize, usize) {
        let mut out = vec![0u8; len];
        let (mut nodata, mut unmapped) = (0, 0);
        let mut off = 0usize;
        while off < len {
            let a = addr + off as u64;
            let slot = a / PAGE_SIZE;
            let inpage = (a % PAGE_SIZE) as usize;
            let n = (PAGE_SIZE as usize - inpage).min(len - off);
            match self.slots.get(&slot) {
                None => unmapped += n,
                Some(id) => match self.data.get(id) {
                    Some(p) => out[off..off + n].copy_from_slice(&p[inpage..inpage + n]),
                    None => nodata += n,
                },
            }
            off += n;
        }
        (out, nodata, unmapped)
    }
}

fn open(path: &Path) -> Result<Reader<std::io::BufReader<std::fs::File>>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Reader::new(std::io::BufReader::with_capacity(1 << 20, f)).map_err(|e| format!("{}: {e}", path.display()))
}

/// Replays the trace; calls `at(label, mem, heaps)` at CaptureStart, every Present and the end.
pub fn replay(path: &Path, at: &mut dyn FnMut(&str, &Mem, &[Heap])) -> Result<(), String> {
    // Pass 1: heaps, and the page ids that ever show at a heap's address.
    let mut heaps: Vec<Heap> = Vec::new();
    {
        let mut r = open(path)?;
        let mut payload = Vec::new();
        let mut mem = Mem::default();
        while let Ok(Some(c)) = r.next(&mut payload) {
            if c.kind() != Some(ChunkKind::Records) || c.header.codec != 0 || c.header.tag != 0 {
                continue;
            }
            let Some(words) = payload_words(&payload) else { continue };
            for rec in RecordReader::new(&words) {
                let Ok(rec) = rec else { break };
                let Some(call) = AnyCall::decode(rec.opcode, rec.args) else { continue };
                if let AnyCall::CreateDescriptorHeap(h) = &call {
                    let heap = Heap { n: heaps.len(), kind: h.kind, count: h.count, flags: h.flags, slot_bytes: h.slot_bytes, start: h.start };
                    for s in heap.start / PAGE_SIZE..(heap.start + heap.bytes()).div_ceil(PAGE_SIZE) {
                        mem.watch_slots.insert(s);
                        if let Some(&id) = mem.slots.get(&s) {
                            mem.keep.insert(id);
                        }
                    }
                    heaps.push(heap);
                }
                mem.apply(&call);
            }
        }
        // keep what pass 1 saw
        let keep = mem.keep;
        let watch = mem.watch_slots;
        let mut m2 = Mem { keep, watch_slots: watch, ..Default::default() };
        // Pass 2.
        let mut r = open(path)?;
        let mut presents = 0;
        while let Ok(Some(c)) = r.next(&mut payload) {
            match c.kind() {
                Some(ChunkKind::Pages) if c.header.codec == 0 => {
                    for e in PageEntries::new(&payload).flatten() {
                        if m2.keep.contains(&e.header.page) {
                            m2.pending.entry(c.header.tag).or_default().push((e.header.page, e.header.mask, e.header.flags, e.data.to_vec()));
                        }
                    }
                }
                Some(ChunkKind::Records) if c.header.codec == 0 && c.header.tag == 0 => {
                    let Some(words) = payload_words(&payload) else { continue };
                    for rec in RecordReader::new(&words) {
                        let Ok(rec) = rec else { break };
                        let Some(call) = AnyCall::decode(rec.opcode, rec.args) else { continue };
                        match &call {
                            AnyCall::MemSync(m) => m2.apply_epoch(m.epoch),
                            AnyCall::CaptureStart(_) => at("capture-start", &m2, &heaps),
                            AnyCall::Present(_) => {
                                presents += 1;
                                at(&format!("present-{presents}"), &m2, &heaps);
                            }
                            _ => m2.apply(&call),
                        }
                    }
                }
                _ => {}
            }
        }
        at("end", &m2, &heaps);
    }
    Ok(())
}

/// What a slot holds.
#[derive(Default, Clone, Copy, Debug)]
pub struct Tally {
    pub zero: u64,
    pub entry: u64,
    pub constant: u64,
    pub placed: u64,
    pub other: u64,
    pub nodata_slots: u64,
    pub unmapped_slots: u64,
}

fn words(b: &[u8]) -> Vec<u32> {
    b.as_chunks::<4>().0.iter().map(|c| u32::from_le_bytes(*c)).collect()
}

/// Counts the slots of `heap` in `mem`.
pub fn tally(mem: &Mem, heap: &Heap) -> Tally {
    let mut t = Tally::default();
    let sb = heap.slot_bytes as usize;
    let chunk = 4096 / sb.max(1) * sb;
    let total = heap.bytes() as usize;
    let mut off = 0;
    while off < total {
        let n = chunk.min(total - off);
        let (b, nodata, unmapped) = mem.read(heap.start + off as u64, n);
        t.nodata_slots += (nodata / sb) as u64;
        t.unmapped_slots += (unmapped / sb) as u64;
        for s in b.chunks_exact(sb) {
            if s.iter().all(|&x| x == 0) {
                t.zero += 1;
                continue;
            }
            let w = words(&s[..12]);
            if w[0] == VIEW_TAG {
                match w[2] >> 30 {
                    0 => t.entry += 1,
                    1 => t.constant += 1,
                    2 => t.placed += 1,
                    _ => t.other += 1,
                }
            } else {
                t.other += 1;
            }
        }
        off += n;
    }
    t
}

/// `tessera-trace heaps <file> [--dump DIR]`
pub fn run(file: &Path, dump: Option<&Path>) -> Result<(), String> {
    let mut seen = 0usize;
    let mut first_other: BTreeMap<usize, usize> = BTreeMap::new();
    let _ = &mut first_other;
    replay(file, &mut |label, mem, heaps| {
        if seen == 0 {
            println!("heaps ({}):", heaps.len());
            for h in heaps {
                let pages: Vec<u32> = (h.start / PAGE_SIZE..(h.start + h.bytes()).div_ceil(PAGE_SIZE)).filter_map(|s| mem.slots.get(&s).copied()).collect();
                let private = pages.iter().filter(|p| **p & PRIVATE_PAGE_BIT != 0).count();
                println!(
                    "  heap {:>2} {:<16} count {:>8} slot {:>3} start {:#x} bytes {:>10} pages mapped {} private {}",
                    h.n,
                    h.label(),
                    h.count,
                    h.slot_bytes,
                    h.start,
                    h.bytes(),
                    pages.len(),
                    private
                );
            }
        }
        seen += 1;
        println!("at {label}:");
        for h in heaps.iter().filter(|h| h.kind <= 1) {
            let t = tally(mem, h);
            println!(
                "  heap {:>2} {:<16} zero {:>8} vVIE-entry {:>8} constant {:>8} placed {:>8} other {:>8} (no-data slots {}, unmapped slots {})",
                h.n, h.label(), t.zero, t.entry, t.constant, t.placed, t.other, t.nodata_slots, t.unmapped_slots
            );
            if let Some(dir) = dump
                && label == "present-1"
            {
                let (b, _, _) = mem.read(h.start, h.bytes() as usize);
                let p = dir.join(format!("heap-{}-{}.bin", h.n, h.label()));
                let _ = std::fs::write(p, b);
            }
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Root signatures and descriptor tables bound to draws.

/// A descriptor table parameter: its ranges `(type 0 SRV 1 UAV 2 CBV 3 sampler, count or u32::MAX, offset in table)`.
#[derive(Clone, Debug, Default)]
pub struct Table {
    pub ranges: Vec<(u32, u32, u32)>,
}

impl Table {
    /// Slots the table spans from its handle; `None` when a range is unbounded.
    pub fn extent(&self) -> Option<u32> {
        let mut end = 0u32;
        let mut next = 0u32;
        for &(_, n, off) in &self.ranges {
            if n == u32::MAX {
                return None;
            }
            let at = if off == u32::MAX { next } else { off };
            next = at + n;
            end = end.max(next);
        }
        Some(end)
    }
    pub fn has_sampler(&self) -> bool {
        self.ranges.iter().any(|r| r.0 == 3)
    }
}

/// A parsed root signature: parameter list (`None` for non-table parameters) and static sampler count.
#[derive(Clone, Debug, Default)]
pub struct RootSig {
    pub version: u32,
    pub params: Vec<(u32, Option<Table>)>,
    pub statics: u32,
    pub flags: u32,
    pub ok: bool,
}

fn rd(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
}

/// Parses a serialized root signature (the `RTS0` payload: version, counts, offsets).
pub fn parse_root(b: &[u8]) -> RootSig {
    if b.get(..4) == Some(b"DXBC") {
        // A DXBC container: 4 magic, 16 hash, version, size, chunk count, chunk offsets.
        let n = rd(b, 28).unwrap_or(0) as usize;
        for i in 0..n {
            let Some(off) = rd(b, 32 + 4 * i).map(|o| o as usize) else { break };
            if b.get(off..off + 4) == Some(b"RTS0") {
                let size = rd(b, off + 4).unwrap_or(0) as usize;
                if let Some(p) = b.get(off + 8..off + 8 + size) {
                    return parse_root(p);
                }
            }
        }
        return RootSig::default();
    }
    let mut rs = RootSig::default();
    let (Some(version), Some(np), Some(po), Some(ns), Some(_so), Some(flags)) = (rd(b, 0), rd(b, 4), rd(b, 8), rd(b, 12), rd(b, 16), rd(b, 20)) else {
        return rs;
    };
    rs.version = version;
    rs.statics = ns;
    rs.flags = flags;
    let rsize = if version == 2 { 24 } else { 20 };
    for i in 0..np as usize {
        let p = po as usize + i * 12;
        let (Some(ty), Some(off)) = (rd(b, p), rd(b, p + 8)) else { return rs };
        if ty == 0 {
            let (Some(n), Some(ro)) = (rd(b, off as usize), rd(b, off as usize + 4)) else { return rs };
            let mut t = Table::default();
            for k in 0..n as usize {
                let q = ro as usize + k * rsize;
                let (Some(rt), Some(cnt)) = (rd(b, q), rd(b, q + 4)) else { return rs };
                let off_in = if version == 2 { rd(b, q + 20) } else { rd(b, q + 16) };
                t.ranges.push((rt, cnt, off_in.unwrap_or(u32::MAX)));
            }
            rs.params.push((ty, Some(t)));
        } else {
            rs.params.push((ty, None));
        }
    }
    rs.ok = true;
    rs
}

/// Everything the lists of a trace say about descriptor tables.
#[derive(Default)]
pub struct TableUse {
    pub roots: BTreeMap<u32, RootSig>,
    pub root_blob_len: BTreeMap<u32, usize>,
    /// Per frame (1-based): draw-class records.
    pub draws: BTreeMap<usize, u64>,
    /// Per frame: draws that had at least one table handle inside the sampler heap.
    pub draws_with_sampler_table: BTreeMap<usize, u64>,
    /// Per frame: draws with at least one sampler-range table parameter in the bound root signature.
    pub draws_with_sampler_param: BTreeMap<usize, u64>,
    /// Per frame: draws with a root signature that has static samplers.
    pub draws_with_statics: BTreeMap<usize, u64>,
    /// Per frame: sampler heap slot `handle` -> uses.
    pub sampler_handles: BTreeMap<usize, BTreeMap<u64, u64>>,
    /// Per frame: view heap slots referenced by tables (bounded extent only) as slot sets.
    pub view_slots: BTreeMap<usize, HashSet<u32>>,
    /// Per frame: (table handle in view heap, unbounded) draws.
    pub unbounded_view_tables: BTreeMap<usize, u64>,
    /// Per frame: table handles in neither heap.
    pub stray_handles: BTreeMap<usize, u64>,
    /// Per frame: draws whose pipeline names no root signature or an unknown one.
    pub draws_without_root: BTreeMap<usize, u64>,
    /// Per frame: sampler-range parameter bound with no table handle set (slot never set in the recording).
    pub sampler_param_unset: BTreeMap<usize, u64>,
    /// Pipelines: id -> root signature id.
    pub pipeline_root: HashMap<u32, u32>,
}

/// Scans the trace's lists.
pub fn scan_tables(path: &Path, heaps: &[Heap]) -> Result<TableUse, String> {
    let mut u = TableUse::default();
    let view = heaps.iter().find(|h| h.kind == 0 && h.flags & 1 != 0).copied();
    let samp = heaps.iter().find(|h| h.kind == 1 && h.flags & 1 != 0).copied();
    // Pass A: timeline: root signatures, pipelines, execute order, presents.
    let mut rec_frame: HashMap<u32, usize> = HashMap::new();
    let mut frame = 1usize;
    {
        let mut r = open(path)?;
        let mut payload = Vec::new();
        while let Ok(Some(c)) = r.next(&mut payload) {
            if c.kind() != Some(ChunkKind::Records) || c.header.codec != 0 || c.header.tag != 0 {
                continue;
            }
            let Some(words) = payload_words(&payload) else { continue };
            for rec in RecordReader::new(&words) {
                let Ok(rec) = rec else { break };
                let Some(call) = AnyCall::decode(rec.opcode, rec.args) else { continue };
                match &call {
                    AnyCall::CreateRootSignature(c) => {
                        let bytes: Vec<u8> = c.blob.iter().collect();
                        u.root_blob_len.insert(rec.object().0, bytes.len());
                        u.roots.insert(rec.object().0, parse_root(&bytes));
                    }
                    AnyCall::CreatePipeline(p) => {
                        u.pipeline_root.insert(rec.object().0, p.root_signature.0);
                    }
                    AnyCall::Execute(e) => {
                        for id in e.recordings.iter() {
                            rec_frame.insert(id, frame);
                        }
                    }
                    AnyCall::Present(_) => frame += 1,
                    _ => {}
                }
            }
        }
    }
    // Pass B: the recordings.
    let mut r = open(path)?;
    let mut payload = Vec::new();
    let mut cur: Option<u32> = None;
    // state per (compute?) : root signature id (from pipeline), handles by slot
    let mut st: [(u32, HashMap<u32, u64>); 2] = [(0, HashMap::new()), (0, HashMap::new())];
    let mut pipe_root: [u32; 2] = [0, 0];
    while let Ok(Some(c)) = r.next(&mut payload) {
        if c.kind() != Some(ChunkKind::Records) || c.header.codec != 0 || c.header.tag == 0 {
            continue;
        }
        if cur != Some(c.header.tag) {
            cur = Some(c.header.tag);
            st = [(0, HashMap::new()), (0, HashMap::new())];
            pipe_root = [0, 0];
        }
        let fr = rec_frame.get(&c.header.tag).copied().unwrap_or(0);
        let Some(words) = payload_words(&payload) else { continue };
        for rec in RecordReader::new(&words) {
            let Ok(rec) = rec else { break };
            let Some(call) = AnyCall::decode(rec.opcode, rec.args) else { continue };
            let compute_op = |op: tessera_proto::record::Opcode| {
                use tessera_proto::record::Opcode as O;
                matches!(op, O::Dispatch | O::DispatchX)
            };
            match &call {
                AnyCall::SetGraphicsRootSignature(s) => st[0].0 = s.root_signature.0,
                AnyCall::SetComputeRootSignature(s) => st[1].0 = s.root_signature.0,
                AnyCall::SetPipelineState(p) => {
                    let root = u.pipeline_root.get(&p.pipeline.0).copied().unwrap_or(0);
                    // a compute pipeline may be set as the compute one; the draw decides which state it reads.
                    pipe_root = [root, root];
                }
                AnyCall::SetGraphicsRootDescriptorTable(t) => {
                    st[0].1.insert(t.slot, t.handle);
                }
                AnyCall::SetComputeRootDescriptorTable(t) => {
                    st[1].1.insert(t.slot, t.handle);
                }
                _ => {
                    let op = rec.opcode;
                    let is_exec = matches!(call, AnyCall::ExecuteIndirect(_));
                    if !(op.is_draw_or_dispatch() || is_exec) {
                        continue;
                    }
                    let k = usize::from(compute_op(op));
                    // ExecuteIndirect: unknown kind; use graphics state if it has handles, else compute.
                    let k = if is_exec && st[0].1.is_empty() { 1 } else { k };
                    *u.draws.entry(fr).or_default() += 1;
                    let root_id = if pipe_root[k] != 0 { pipe_root[k] } else { st[k].0 };
                    let Some(rs) = u.roots.get(&root_id).filter(|r| r.ok) else {
                        *u.draws_without_root.entry(fr).or_default() += 1;
                        continue;
                    };
                    if rs.statics > 0 {
                        *u.draws_with_statics.entry(fr).or_default() += 1;
                    }
                    let mut any_param = false;
                    let mut any_handle = false;
                    for (slot, (_, t)) in rs.params.iter().enumerate() {
                        let Some(t) = t else { continue };
                        let handle = st[k].1.get(&(slot as u32)).copied();
                        if t.has_sampler() {
                            any_param = true;
                            if handle.is_none() {
                                *u.sampler_param_unset.entry(fr).or_default() += 1;
                            }
                        }
                        let Some(h) = handle else { continue };
                        if let Some(s) = samp.filter(|s| h >= s.start && h < s.start + s.bytes()) {
                            any_handle = true;
                            *u.sampler_handles.entry(fr).or_default().entry((h - s.start) / u64::from(s.slot_bytes)).or_default() += 1;
                        } else if let Some(v) = view.filter(|v| h >= v.start && h < v.start + v.bytes()) {
                            let first = ((h - v.start) / u64::from(v.slot_bytes)) as u32;
                            match t.extent() {
                                Some(n) => {
                                    let set = u.view_slots.entry(fr).or_default();
                                    for s in first..first.saturating_add(n).min(v.count) {
                                        set.insert(s);
                                    }
                                }
                                None => *u.unbounded_view_tables.entry(fr).or_default() += 1,
                            }
                        } else {
                            *u.stray_handles.entry(fr).or_default() += 1;
                        }
                    }
                    if any_param {
                        *u.draws_with_sampler_param.entry(fr).or_default() += 1;
                    }
                    if any_handle {
                        *u.draws_with_sampler_table.entry(fr).or_default() += 1;
                    }
                }
            }
        }
    }
    Ok(u)
}

/// `tessera-trace tables <file>`
pub fn run_tables(file: &Path) -> Result<(), String> {
    let mut heaps_v: Vec<Heap> = Vec::new();
    let mut frame_mem: Vec<(String, Vec<Tally>)> = Vec::new();
    let _ = &mut frame_mem;
    replay(file, &mut |_, _, h| {
        if heaps_v.is_empty() {
            heaps_v = h.to_vec();
        }
    })?;
    let u = scan_tables(file, &heaps_v)?;
    println!("root signatures: {}", u.roots.len());
    let mut shapes: BTreeMap<(u32, usize, u32, usize), u64> = BTreeMap::new();
    for (id, r) in &u.roots {
        let samp_params = r.params.iter().filter(|p| p.1.as_ref().is_some_and(Table::has_sampler)).count();
        *shapes.entry((r.version, r.params.len(), r.statics, samp_params)).or_default() += 1;
        let _ = id;
    }
    println!("  (version, params, static samplers, sampler-range table params) -> signatures");
    for (k, n) in &shapes {
        println!("  {k:?} -> {n}");
    }
    println!("  unparsed: {}", u.roots.values().filter(|r| !r.ok).count());
    let rng: BTreeMap<u32, u64> = u.roots.values().flat_map(|r| r.params.iter()).filter_map(|p| p.1.as_ref()).flat_map(|t| t.ranges.iter()).fold(BTreeMap::new(), |mut m, r| {
        *m.entry(r.0).or_default() += 1;
        m
    });
    println!("  table range types over all signatures (0 SRV, 1 UAV, 2 CBV, 3 sampler): {rng:?}");
    let ptypes: BTreeMap<u32, u64> = u.roots.values().flat_map(|r| r.params.iter()).fold(BTreeMap::new(), |mut m, p| {
        *m.entry(p.0).or_default() += 1;
        m
    });
    println!("  root parameter types (0 table, 1 constants, 2 CBV, 3 SRV, 4 UAV): {ptypes:?}");
    for fr in 0..=3usize {
        let g = |m: &BTreeMap<usize, u64>| m.get(&fr).copied().unwrap_or(0);
        if g(&u.draws) == 0 {
            continue;
        }
        println!("frame {fr}: draw-class records {}", g(&u.draws));
        println!("  with a root signature that has static samplers: {}", g(&u.draws_with_statics));
        println!("  with a sampler-range table parameter: {}", g(&u.draws_with_sampler_param));
        println!("  with a table handle inside the sampler heap: {}", g(&u.draws_with_sampler_table));
        println!("  sampler-range parameter with no handle set in the recording: {}", g(&u.sampler_param_unset));
        println!("  no usable root signature: {}", g(&u.draws_without_root));
        println!("  unbounded view tables: {}, handles in neither heap: {}", g(&u.unbounded_view_tables), g(&u.stray_handles));
        if let Some(m) = u.sampler_handles.get(&fr) {
            println!("  sampler heap slots named by table handles: {} distinct, {} uses", m.len(), m.values().sum::<u64>());
            let mut v: Vec<_> = m.iter().collect();
            v.sort();
            println!("  (slot: uses) {}", v.iter().map(|(s, n)| format!("{s}:{n}")).collect::<Vec<_>>().join(" "));
        }
        if let Some(s) = u.view_slots.get(&fr) {
            println!("  view heap slots covered by bounded tables: {}", s.len());
        }
    }
    // The slots frame 1's bounded tables cover, classified by the memory at the end of frame 1.
    if let Some(set) = u.view_slots.get(&1) {
        let set = set.clone();
        let v = heaps_v.iter().find(|h| h.kind == 0 && h.flags & 1 != 0).copied();
        if let Some(v) = v {
            replay(file, &mut |label, mem, _| {
                if label != "present-1" {
                    return;
                }
                let mut c: BTreeMap<String, u64> = BTreeMap::new();
                let mut pats: BTreeMap<String, (u64, u32)> = BTreeMap::new();
                for &slot in &set {
                    let (b, nodata, _) = mem.read(v.start + u64::from(slot) * 32, 32);
                    let w = words(&b);
                    let key = if nodata > 0 {
                        "no data".to_string()
                    } else if w.iter().all(|&x| x == 0) {
                        "zero".to_string()
                    } else if w[0] == VIEW_TAG {
                        match w[2] >> 30 {
                            0 => "vVIE entry",
                            1 => "vVIE constant",
                            2 => "vVIE placed",
                            _ => "vVIE ?",
                        }
                        .to_string()
                    } else if w[1..].iter().all(|&x| x == 0) {
                        "free-list link (only word 0)".to_string()
                    } else {
                        let m: String = w.iter().map(|&x| if x != 0 { '1' } else { '0' }).collect();
                        let e = pats.entry(m).or_insert((0, slot));
                        e.0 += 1;
                        "other".to_string()
                    };
                    *c.entry(key).or_default() += 1;
                }
                println!("frame 1 table-covered view slots at {label}: {c:?}");
                let mut p: Vec<_> = pats.into_iter().collect();
                p.sort_by_key(|a| std::cmp::Reverse(a.1.0));
                for (m, (n, first)) in p.iter().take(12) {
                    let (b, _, _) = mem.read(v.start + u64::from(*first) * 32, 32);
                    println!("  other pattern {m}: {n} slots, first slot {first}: {:x?}", words(&b));
                }
            })?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Write32/64BitValueBottomOfPipeX and the page table.

/// `tessera-trace writes <file>`: where the bottom-of-pipe writes go and what the page table says then.
pub fn run_writes(file: &Path) -> Result<(), String> {
    // Pass A: the writes of every recording.
    let mut by_rec: HashMap<u32, Vec<(u64, u8)>> = HashMap::new();
    {
        let mut r = open(file)?;
        let mut payload = Vec::new();
        while let Ok(Some(c)) = r.next(&mut payload) {
            if c.kind() != Some(ChunkKind::Records) || c.header.codec != 0 || c.header.tag == 0 {
                continue;
            }
            let Some(words) = payload_words(&payload) else { continue };
            for rec in RecordReader::new(&words) {
                let Ok(rec) = rec else { break };
                match AnyCall::decode(rec.opcode, rec.args) {
                    Some(AnyCall::Write32BitValueBottomOfPipeX(w)) => by_rec.entry(c.header.tag).or_default().push((w.address, 32)),
                    Some(AnyCall::Write64BitValueBottomOfPipeX(w)) => by_rec.entry(c.header.tag).or_default().push((w.address, 64)),
                    _ => {}
                }
            }
        }
    }
    let total: usize = by_rec.values().map(Vec::len).sum();
    println!("writes in recordings: {total} in {} recordings", by_rec.len());
    let mut interest: HashSet<u64> = HashSet::new();
    for v in by_rec.values() {
        for &(a, _) in v {
            interest.insert(a / PAGE_SIZE);
        }
    }
    // Pass B: the timeline.
    let mut mem = Mem::default();
    let mut hist: HashMap<u64, Vec<String>> = HashMap::new();
    let (mut mapped, mut unmapped) = (0u64, 0u64);
    let mut bad: BTreeMap<u64, (u64, u32)> = BTreeMap::new(); // address -> (count, frame)
    let mut frame = 1u32;
    let mut r = open(file)?;
    let mut payload = Vec::new();
    let mut event = 0u64;
    let mut capture_start_event = 0u64;
    let mut alloc_state: HashMap<u64, bool> = HashMap::new();
    let _ = &mut alloc_state;
    while let Ok(Some(c)) = r.next(&mut payload) {
        if c.kind() != Some(ChunkKind::Records) || c.header.codec != 0 || c.header.tag != 0 {
            continue;
        }
        let Some(words) = payload_words(&payload) else { continue };
        for rec in RecordReader::new(&words) {
            let Ok(rec) = rec else { break };
            let Some(call) = AnyCall::decode(rec.opcode, rec.args) else { continue };
            event += 1;
            // history of the slots of interest
            let touched: Vec<(u64, String)> = match &call {
                AnyCall::Reserve(r) => (0..r.size.div_ceil(PAGE_SIZE)).map(|i| (r.address / PAGE_SIZE + i, format!("#{event} Reserve kind {} id {:#x}", r.kind, r.first_page_id + i as u32))).collect(),
                AnyCall::Release(r) => (0..r.size.div_ceil(PAGE_SIZE)).map(|i| (r.address / PAGE_SIZE + i, format!("#{event} Release"))).collect(),
                AnyCall::MapPages(m) => m.pages.iter().enumerate().map(|(k, id)| (m.address / PAGE_SIZE + k as u64, format!("#{event} MapPages id {id:#x}"))).collect(),
                AnyCall::MapScatter(m) => m.entries.iter().map(|e| (e.address / PAGE_SIZE, format!("#{event} MapScatter id {:#x}", e.page))).collect(),
                AnyCall::UnmapPages(u) => (0..u64::from(u.count)).map(|i| (u.address / PAGE_SIZE + i, format!("#{event} UnmapPages"))).collect(),
                AnyCall::MapAlias(a) => (0..a.len.div_ceil(PAGE_SIZE)).map(|k| (a.to / PAGE_SIZE + k, format!("#{event} MapAlias from {:#x}", a.from))).collect(),
                _ => Vec::new(),
            };
            for (s, what) in touched {
                if interest.contains(&s) {
                    hist.entry(s).or_default().push(what);
                }
            }
            match &call {
                AnyCall::CaptureStart(_) => capture_start_event = event,
                AnyCall::Present(_) => frame += 1,
                AnyCall::Execute(e) => {
                    for id in e.recordings.iter() {
                        for &(a, _) in by_rec.get(&id).map(Vec::as_slice).unwrap_or(&[]) {
                            if mem.slots.contains_key(&(a / PAGE_SIZE)) {
                                mapped += 1;
                            } else {
                                unmapped += 1;
                                let e = bad.entry(a).or_insert((0, frame));
                                e.0 += 1;
                            }
                        }
                    }
                }
                _ => mem.apply(&call),
            }
        }
    }
    println!("at execute time: {mapped} writes to mapped pages, {unmapped} to unmapped pages; capture start was timeline event #{capture_start_event}");
    println!("distinct unmapped addresses: {}", bad.len());
    let mut slots: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
    for (a, (n, _)) in &bad {
        slots.entry(a / PAGE_SIZE).or_default().push((*a, *n));
    }
    for (s, v) in &slots {
        println!("slot {:#x} (address {:#x}): addresses {:?}", s, s * PAGE_SIZE, v.iter().map(|(a, n)| format!("{a:#x}x{n}")).collect::<Vec<_>>());
        match hist.get(s) {
            None => println!("    no memory record ever touched this slot"),
            Some(h) => println!("    memory records touching the slot: {} ({:?} ... {:?})", h.len(), h.first(), h.last()),
        }
        // neighbours: nearest mapped slot below and above at the end
        let below = (1..=64u64).find(|d| mem.slots.contains_key(&(s - d)));
        let above = (1..=64u64).find(|d| mem.slots.contains_key(&(s + d)));
        println!("    nearest mapped slot at the end: {:?} below, {:?} above (in slots, within 64)", below, above);
    }
    Ok(())
}
