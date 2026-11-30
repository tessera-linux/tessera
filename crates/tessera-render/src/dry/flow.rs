//! The data-flow graph of frame 1 (`TESSERA_DRY_FLOW=1`, `docs/research/26-black-final-image.md`).
//! `TESSERA_DRY_FLOW_SMALL_RGBA32F=1` instead traces small RGBA32F writers and read-back copies across frames.
//!
//! CPU only. Every draw, dispatch, clear and copy of frame 1 is a node. A node WRITES render targets, depth targets,
//! unordered access views, root UAVs and copy destinations; it READS shader views, constant views, root views, copy sources,
//! indirect arguments and the reserved views. Texture accesses are keyed by what the real replay makes the host image of:
//! a resource object (`Tid::Res`: one image per `ObjectId`, `objects.rs` `image`) or a placed view (`Tid::Placed`: one
//! image per address and shape, `objects.rs` `placed_image`). Buffer accesses are keyed by title address (the sparse mirror).
//! Both are also entered per 64 KiB page of title memory, so that a read of one name over memory that another name wrote
//! is found (an alias).
//!
//! Each read becomes an edge with a class (`Ec`): which kind of host data serves it. Descriptor slots are resolved at the
//! sync of their execute, as the real replay does (`sync_heaps`): the slots a shader names statically in its tables
//! (`reach::Tables::used`), through the table handles of the draw. Indices a shader adds at run time are not enumerated
//! (a draw whose shader names the whole resource heap is counted as `wide`).
//!
//! // shortcut: the texture budget is emulated with the real rule (windows of declared extent + 64 slots, charged in slot
//! order at first reach), not run. The emulation's count is printed next to the real run's count for comparison.

use super::{Dry, Ls};
use crate::dry_desc::{Ident, classify};
use crate::dry_mem::RangeClass;
use crate::objects::format_label;
use crate::reach::{host_bytes, window};
use std::collections::{BTreeMap, HashMap, HashSet};
use tessera_proto::create::CreateResource;
use tessera_proto::{ObjectId, PAGE_SIZE};
use victory_shader::native::RootType;

/// The host image of a texture access.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub(super) enum Tid {
    /// The image of a resource object.
    Res(ObjectId),
    /// The image of a placed view: shape and address.
    Placed(crate::dry_desc::PlacedSource, u64),
}

#[derive(Clone, Debug)]
pub(super) enum Tgt {
    Tex { id: Tid, c: CreateResource },
    Buf { addr: u64, len: u64 },
}

#[derive(Clone, Debug)]
pub(super) struct Acc {
    tgt: Tgt,
    how: &'static str,
}

/// A descriptor slot a node names.
#[derive(Clone, Copy, Debug)]
pub(super) struct SlotUse {
    heap: ObjectId,
    slot: u32,
    table: u8,
    offset: u32,
    /// 0 SRV, 1 UAV, 2 CBV.
    kind: u8,
}

/// Which kind of host data serves a read.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub(super) enum Ec {
    /// A host image that an earlier node wrote through the same name.
    #[default]
    HostImageWritten,
    /// A render or depth target image sampled before any node of the frame wrote it, and written later in the frame (a history read).
    HostImageWrittenLater,
    /// A render or depth target image, sampled with no earlier write through its name (it holds nothing but its first contents).
    HostImageNeverWritten,
    /// A view whose host image is a different image from the one that wrote the same title memory earlier.
    AliasedOtherName,
    /// A texture converted on the CPU from title memory that no earlier node wrote.
    CpuConverted,
    /// A texture the conversion refuses (reason in the detail).
    CpuNotConverted,
    /// A converted texture whose memory pages have no bytes in the trace (read as zeros).
    CpuNoData,
    /// A slot left null by the texture budget.
    NullBudget,
    /// A slot left null for another reason (in the detail).
    NullOther,
    /// A buffer range the GPU wrote earlier through the mirror.
    BufWritten,
    /// A buffer range with bytes in the trace and no earlier GPU write.
    BufStatic,
    /// A buffer range some of whose pages have no bytes and that no earlier node wrote: it reads zero.
    BufNoDataNoWriter,
    /// A buffer view over memory an earlier node wrote through an image.
    BufOverImageWrite,
    /// A reserved buffer with no content (t254, u253).
    ReservedZero,
    /// The reserved stride table (t255), filled by the descriptor sync.
    ReservedFilled,
    /// The shader names the whole resource heap: its reads are not enumerated.
    WideHeap,
}

impl Ec {
    fn name(self) -> &'static str {
        match self {
            Ec::HostImageWritten => "host image written earlier (same name)",
            Ec::HostImageWrittenLater => "target image read BEFORE its first write in the frame (history; the replay image is blank)",
            Ec::HostImageNeverWritten => "target image never written in the frame (the console held earlier content; the replay image is blank)",
            Ec::AliasedOtherName => "ALIAS: separate image, memory written under another name",
            Ec::CpuConverted => "CPU-converted from title memory",
            Ec::CpuNotConverted => "texture not converted",
            Ec::CpuNoData => "CPU-converted, pages without data (zeros)",
            Ec::NullBudget => "null slot: texture budget",
            Ec::NullOther => "null slot",
            Ec::BufWritten => "buffer written earlier by the GPU (mirror)",
            Ec::BufStatic => "buffer with data, no GPU writer",
            Ec::BufNoDataNoWriter => "buffer range without data, no GPU writer (zeros)",
            Ec::BufOverImageWrite => "buffer over memory an image wrote",
            Ec::ReservedZero => "reserved buffer, zeros (t254/u253)",
            Ec::ReservedFilled => "reserved buffer t255 (filled)",
            Ec::WideHeap => "wide-heap shader (reads not enumerated)",
        }
    }

    pub(super) fn bad(self) -> bool {
        matches!(
            self,
            Ec::HostImageWrittenLater | Ec::HostImageNeverWritten | Ec::AliasedOtherName | Ec::CpuNotConverted | Ec::CpuNoData | Ec::NullBudget | Ec::NullOther | Ec::BufNoDataNoWriter | Ec::BufOverImageWrite | Ec::ReservedZero
        )
    }
}

/// Which earlier nodes served an edge.
#[derive(Clone, Debug, Default)]
pub(super) enum Prod {
    #[default]
    None,
    /// Every node that wrote this host image before the reader.
    Tid(Tid),
    /// These nodes (the latest, capped).
    Nodes(Vec<u32>),
}

#[derive(Clone, Debug, Default)]
pub(super) struct Edge {
    what: String,
    class: Ec,
    detail: String,
    prod: Prod,
    /// The host image a texture read names.
    tid: Option<Tid>,
    c: Option<CreateResource>,
}

impl Edge {
    /// The aggregation key of an edge: class and, for nulls, the reason.
    fn key(&self) -> String {
        match self.class {
            Ec::NullOther | Ec::CpuNotConverted => format!("{}: {}", self.class.name(), self.detail),
            c => c.name().to_string(),
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Node {
    id: u32,
    frame: u64,
    exec: u64,
    rec: usize,
    command: usize,
    label: String,
    pipeline: u32,
    /// The node's own first target size or empty.
    size: String,
    dropped: Option<String>,
    writes: Vec<Acc>,
    reads: Vec<Acc>,
    slots: Vec<SlotUse>,
    windows: Vec<(ObjectId, u32, u32)>,
    /// The view heap bound for the node.
    heap: Option<ObjectId>,
    wide: bool,
    reserved: [bool; 3],
    edges: Vec<Edge>,
    constants: BTreeMap<u8, (u32, u32)>,
    roots: BTreeMap<(u8, u8), bool>,
}

impl Node {
    fn touches_small_rgba32f(&self) -> bool {
        let is_small = |a: &Acc| matches!(&a.tgt, Tgt::Tex { c, .. } if c.format == 2 && matches!(c.width, 1 | 5) && c.height == 1);
        self.writes.iter().any(is_small)
            || (self.label.starts_with("copy texture to buffer") && self.reads.iter().any(is_small))
    }
}

const ROOT_VIEW_KINDS: [&str; 3] = ["root SRV", "root UAV", "root CBV"];

/// State of the flow report.
#[derive(Default)]
pub(super) struct Flow {
    pub on: bool,
    pub small_rgba32f: bool,
    pub frame: u64,
    pub command: usize,
    pub nodes: Vec<Node>,
    pending: Vec<u32>,
    pre_reads: Vec<Acc>,
    pub rec: usize,
    pub presented: Vec<ObjectId>,
    tex_writers: HashMap<Tid, Vec<u32>>,
    page_writers: HashMap<u64, Vec<PageWrite>>,
    pub changed: HashMap<ObjectId, Vec<u32>>,
    /// Budget emulation.
    reached: HashMap<ObjectId, Vec<u64>>,
    charged: HashSet<(u64, u32, u64, u32)>,
    refused: HashSet<(u64, u32, u64, u32)>,
    budget_used: u64,
    budget_limit: u64,
    deferred: HashMap<ObjectId, std::collections::BTreeSet<u32>>,
    whole: HashSet<ObjectId>,
    /// Texture resources by address, rebuilt when resources were added (the placed-view alias rule of `Objects::placed_alias`).
    alias_idx: HashMap<u64, Vec<ObjectId>>,
    alias_len: usize,
    /// Slots some shader names itself (`Reach::exact`).
    exact_slots: HashSet<(ObjectId, u32)>,
    /// Bytes the speculative slots may charge in all (the real replay's `TexBudget::soft`).
    budget_soft: u64,
    /// Distinct GPU-writable buffer ranges over 128 MiB (the replay gives data-less pages to no larger one) that hold data-less pages: (address, length).
    uav_big: std::collections::BTreeSet<(u64, u64)>,
    /// Slots left null by the budget at their latest write.
    refused_slots: HashSet<(ObjectId, u32)>,
    /// Distinct textures (budget key) a static slot of a draw names, with their host bytes.
    exact_keys: HashMap<(u64, u32, u64, u32), u64>,
}

impl Flow {
    pub fn new() -> Flow {
        let gib = std::env::var("TESSERA_TEXTURE_BUDGET_GIB").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(6.0);
        let limit = (gib * (1u64 << 30) as f64) as u64;
        let two = std::env::var("TESSERA_BUDGET_TWO_TIER").map_or(true, |v| v != "0");
        let frac = std::env::var("TESSERA_BUDGET_SOFT_FRACTION").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.5).clamp(0.0, 1.0);
        Flow { on: std::env::var_os("TESSERA_DRY_FLOW").is_some_and(|v| v != "0"), small_rgba32f: std::env::var_os("TESSERA_DRY_FLOW_SMALL_RGBA32F").as_deref() == Some(std::ffi::OsStr::new("1")), budget_limit: limit, budget_soft: if two { (limit as f64 * frac) as u64 } else { limit }, ..Default::default() }
    }

    fn active(&self) -> bool {
        self.small_rgba32f || (self.on && self.frame == 0)
    }
}

/// A write entered on a page: node, the image name (none for a buffer), first and last byte.
type PageWrite = (u32, Option<Tid>, u64, u64);

/// An image read aggregated for the chain print: reads, name, record.
type TexRead = (u64, Option<Tid>, Option<CreateResource>);

const PAGE_CAP: u64 = 1 << 15;

fn page_span(addr: u64, len: u64) -> (u64, u64) {
    let first = addr / PAGE_SIZE;
    let last = (addr + len.max(1) - 1) / PAGE_SIZE;
    (first, last.min(first + PAGE_CAP))
}

fn tex_bytes(c: &CreateResource) -> u64 {
    if c.size > 0 { c.size } else { host_bytes(c).unwrap_or(PAGE_SIZE) }
}

fn tex_what(id: Tid, c: &CreateResource) -> String {
    let who = match id {
        Tid::Res(r) => format!("res {:#08x}", r.index()),
        Tid::Placed(crate::dry_desc::PlacedSource::Shape(s), a) => format!("placed shape {s} @{a:#x}"),
        Tid::Placed(crate::dry_desc::PlacedSource::Entry(i, g), a) => format!("placed entry {i}:{g} @{a:#x}"),
    };
    format!("{who} fmt {} {}x{} @{:#x}{}", c.format, c.width, c.height, c.address, if c.flags & 3 != 0 { " target" } else { "" })
}

fn writer_time(reader: &Node, writer: Option<&Node>) -> &'static str {
    match writer {
        Some(writer) if reader.frame == writer.frame => "earlier in same frame",
        Some(_) => "earlier frame",
        None => "no prior recorded writer",
    }
}

impl Dry {
    fn flow_res(&self, id: ObjectId) -> Option<Acc> {
        let c = self.objs.resources.get(&id).copied()?;
        Some(Acc { tgt: Tgt::Tex { id: Tid::Res(id), c }, how: "" })
    }

    fn flow_new(&mut self, label: String, pipeline: ObjectId) -> Node {
        Node { id: self.flow.nodes.len() as u32, frame: self.flow.frame + 1, exec: self.exec_no, rec: self.flow.rec, command: self.flow.command, label, pipeline: pipeline.index(), ..Default::default() }
    }

    fn flow_push(&mut self, n: Node) {
        self.flow.pending.push(n.id);
        self.flow.nodes.push(n);
    }

    /// A copy, clear or memory write.
    pub(super) fn flow_simple(&mut self, label: &str, reads: Vec<Acc>, writes: Vec<Acc>) {
        if !self.flow.active() {
            return;
        }
        let mut n = self.flow_new(label.to_string(), ObjectId::NULL);
        n.reads = reads;
        n.writes = writes;
        self.flow_push(n);
    }

    pub(super) fn flow_tex(&self, id: ObjectId, how: &'static str) -> Vec<Acc> {
        self.flow_res(id).map(|mut a| {
            a.how = how;
            a
        }).into_iter().collect()
    }

    pub(super) fn flow_buf(&self, addr: u64, len: u64, how: &'static str) -> Vec<Acc> {
        vec![Acc { tgt: Tgt::Buf { addr, len: len.max(1) }, how }]
    }

    pub(super) fn flow_pre_read(&mut self, addr: u64, len: u64, how: &'static str) {
        if self.flow.active() {
            let a = self.flow_buf(addr, len, how);
            self.flow.pre_reads.extend(a);
        }
    }

    /// Records a draw or dispatch (called from `finish_draw`).
    pub(super) fn flow_draw(&mut self, ls: &Ls, graphics: bool, call: &str, direct: &str, drop: &Option<String>) {
        if !self.flow.active() {
            return;
        }
        let Some(def) = self.pipelines.get(&ls.pipeline).cloned() else {
            self.flow.pre_reads.clear();
            return;
        };
        let mut n = self.flow_new(format!("{} {call} ({direct})", def.kind), ls.pipeline);
        n.dropped = drop.clone();
        n.reads = std::mem::take(&mut self.flow.pre_reads);
        if graphics {
            for t in ls.rts.iter().flatten() {
                if let Some(mut a) = self.flow_res(t.res) {
                    a.how = "render target";
                    n.writes.push(a);
                }
            }
            if let Some(t) = ls.dsv
                && let Some(mut a) = self.flow_res(t.res)
            {
                a.how = "depth target";
                n.writes.push(a);
            }
            if let Some(t) = ls.rts.iter().flatten().next().or(ls.dsv.as_ref()) {
                n.size = format!("{}x{}", t.w, t.h);
            }
        }
        let root = if graphics { &ls.gfx } else { &ls.cmp };
        let view = ls.view_heap.and_then(|h| self.heaps.get(&h).map(|d| (h, d.start, d.start + u64::from(d.count) * u64::from(d.slot_bytes), u64::from(d.slot_bytes.max(1)))));
        n.heap = view.map(|v| v.0);
        let mut seen: HashSet<(ObjectId, u32, u8)> = HashSet::new();
        for s in &def.shaders {
            let Some(info) = self.info.get(&s.hash) else { continue };
            if info.err.is_some() {
                continue;
            }
            if self.flow.small_rgba32f {
                for &(_, slot, kind, dw) in &info.user_data {
                    if kind == RootType::Constants
                        && dw < super::ROOT_DWORDS as u32
                        && let Some(&set) = root.consts_set.get(usize::from(slot))
                    {
                        let (used, written) = n.constants.entry(slot).or_default();
                        *used |= 1 << dw;
                        *written |= set & (1 << dw);
                    }
                }
            }
            n.wide |= info.tables.heap_wide;
            for &(slot, kind, off) in &info.tables.used {
                let Some((h, start, end, sb)) = view else { continue };
                let handle = root.table.get(usize::from(slot)).copied().unwrap_or(0);
                if handle < start || handle >= end {
                    continue;
                }
                let first = ((handle - start) / sb) as u32;
                if seen.insert((h, first + off, kind)) {
                    n.slots.push(SlotUse { heap: h, slot: first + off, table: slot, offset: off, kind });
                }
            }
            for slot in 0..info.tables.extent.len() {
                let ext = info.tables.extent[slot];
                let (Some((h, start, end, sb)), true) = (view, ext > 0) else { continue };
                let handle = root.table.get(slot).copied().unwrap_or(0);
                if handle >= start && handle < end {
                    n.windows.push((h, ((handle - start) / sb) as u32, ext));
                }
            }
            for &(rv, kind) in &info.rv_kind {
                if rv >= 8 {
                    continue;
                }
                let a = root.view.get(usize::from(rv)).copied().unwrap_or(0);
                let bound = a != 0 && self.contains(a, 1);
                if self.flow.small_rgba32f && n.roots.insert((rv, kind), bound).is_some() {
                    continue;
                }
                if !bound {
                    continue;
                }
                let (start, len) = self.buffers.range(..=a).next_back().filter(|(s, l)| a < **s + **l).map_or((a, PAGE_SIZE), |(s, l)| (*s, *l));
                let rest = (start + len - a).max(1);
                let how = if self.flow.small_rgba32f { ROOT_VIEW_KINDS[usize::from(kind)] } else { "root view" };
                let acc = Acc { tgt: Tgt::Buf { addr: a, len: rest }, how };
                if kind == 1 && rest > (128 << 20) && !matches!(self.mem.range(a, rest), RangeClass::Data) {
                    self.flow.uav_big.insert((a, rest));
                }
                if kind == 1 {
                    if self.flow.small_rgba32f {
                        n.reads.push(acc.clone());
                    }
                    n.writes.push(acc);
                } else {
                    n.reads.push(acc);
                }
            }
            for &rv in &info.root_views {
                let rv = u32::from(rv);
                if (tessera_shaders::Layout::RESERVED_UAV_FAULTS..=tessera_shaders::Layout::RESERVED_SRV_STRIDES).contains(&rv) {
                    n.reserved[(tessera_shaders::Layout::RESERVED_SRV_STRIDES - rv) as usize] = true;
                }
            }
        }
        n.windows.sort_unstable_by_key(|w| (w.0, w.1, w.2));
        n.windows.dedup();
        self.flow_push(n);
    }

    fn flow_pages(&mut self, node: u32, acc: &Acc) {
        let (first, last, ident, tid, lo, hi) = match &acc.tgt {
            Tgt::Tex { id, c } => {
                let (f, l) = page_span(c.address, tex_bytes(c));
                (f, l, Some(*id), Some(*id), c.address, c.address + tex_bytes(c))
            }
            Tgt::Buf { addr, len } => {
                let (f, l) = page_span(*addr, *len);
                (f, l, None, None, *addr, *addr + *len)
            }
        };
        if let Some(t) = tid {
            let v = self.flow.tex_writers.entry(t).or_default();
            if v.last() != Some(&node) {
                v.push(node);
            }
        }
        for p in first..=last {
            let v = self.flow.page_writers.entry(p).or_default();
            if v.last().map(|e| (e.0, e.2, e.3)) != Some((node, lo, hi)) {
                v.push((node, ident, lo, hi));
            }
        }
    }

    /// Writers of the pages of a range before `before`, for names other than `except`: the latest `cap` nodes and whether any was an image write.
    fn flow_page_writers(&self, addr: u64, len: u64, except: Option<Tid>, before: u32) -> (Vec<u32>, bool) {
        let (first, last) = page_span(addr, len);
        let mut out: Vec<u32> = Vec::new();
        let mut image = false;
        for p in first..=last {
            if let Some(v) = self.flow.page_writers.get(&p) {
                let candidates = if self.flow.small_rgba32f { v.as_slice() } else { &v[v.len().saturating_sub(6)..] };
                for &(n, id, ..) in candidates.iter().rev().filter(|&&(n, id, lo, hi)| {
                    n < before && lo < addr + len.max(1) && addr < hi && (except.is_none() || id != except)
                }).take(6) {
                    out.push(n);
                    image |= id.is_some();
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        if out.len() > 16 {
            out.drain(..out.len() - 16);
        }
        (out, image)
    }

    /// The budget emulation: the rule of `DescriptorMirror::sync` (`descriptors.rs`) with the windows of this execute's
    /// draws (`reach.rs`): changed slots in slot order, then the deferred slots a new window reached; a shader that names the
    /// whole resource heap then writes every slot still deferred. A slot refused by the budget is not retried.
    fn flow_budget(&mut self, pend: &[u32]) {
        let mut wins: Vec<(ObjectId, u32, u32)> = Vec::new();
        let mut whole: HashSet<ObjectId> = HashSet::new();
        for &i in pend {
            let n = &self.flow.nodes[i as usize];
            wins.extend(n.windows.iter().copied());
            if n.wide
                && let Some(h) = n.heap
            {
                whole.insert(h);
            }
        }
        wins.sort_unstable();
        wins.dedup();
        let mut exact_fresh: HashMap<ObjectId, Vec<u32>> = HashMap::new();
        for &i in pend {
            for su in self.flow.nodes[i as usize].slots.clone() {
                if self.flow.exact_slots.insert((su.heap, su.slot)) {
                    exact_fresh.entry(su.heap).or_default().push(su.slot);
                }
            }
        }
        let mut heaps: Vec<ObjectId> = wins.iter().map(|w| w.0).chain(self.flow.changed.keys().copied()).chain(whole.iter().copied()).collect();
        heaps.sort_unstable();
        heaps.dedup();
        for h in heaps {
            let Some(shadow) = self.shadows.remove(&h) else { continue };
            let n = shadow.len() as u32;
            if whole.contains(&h) {
                self.flow.whole.insert(h);
            }
            let mut fresh: Vec<u32> = Vec::new();
            {
                let bits = self.flow.reached.entry(h).or_insert_with(|| vec![0; (n as usize).div_ceil(64) + 1]);
                for &(_, first, ext) in wins.iter().filter(|w| w.0 == h) {
                    let (f, len) = window(first, ext, crate::reach::margin(), n);
                    for s in f..f + len {
                        let (w, b) = ((s / 64) as usize, s % 64);
                        if bits[w] >> b & 1 == 0 {
                            bits[w] |= 1 << b;
                            fresh.push(s);
                        }
                    }
                }
            }
            fresh.sort_unstable();
            let changed = self.flow.changed.get(&h).cloned().unwrap_or_default();
            let changed_set: HashSet<u32> = changed.iter().copied().collect();
            let mut todo: Vec<(u32, bool)> = changed.iter().map(|&s| (s, false)).collect();
            let def = self.flow.deferred.entry(h).or_default().clone();
            todo.extend(fresh.iter().filter(|s| def.contains(s) && !changed_set.contains(s)).map(|&s| (s, false)));
            todo.extend(exact_fresh.get(&h).into_iter().flatten().filter(|s| def.contains(s) && !changed_set.contains(s) && !fresh.contains(s)).map(|&s| (s, false)));
            {
                let ex = &self.flow.exact_slots;
                todo.sort_by_key(|&(s, _)| !ex.contains(&(h, s)));
            }
            let mut second: Vec<(u32, bool)> = Vec::new();
            for pass in 0..2 {
                let list = if pass == 0 {
                    std::mem::take(&mut todo)
                } else if self.flow.whole.contains(&h) {
                    std::mem::take(&mut second)
                } else {
                    break;
                };
                if pass == 1 {
                    // Every slot still deferred, in slot order.
                    let rest: Vec<u32> = self.flow.deferred.get(&h).map(|d| d.iter().copied().collect()).unwrap_or_default();
                    let _ = list;
                    for s in rest {
                        self.flow_budget_slot(h, s, shadow[s as usize], true);
                    }
                    break;
                }
                for (s, _) in list {
                    let reached = self.flow.reached[&h][(s / 64) as usize] >> (s % 64) & 1 != 0;
                    if let Some(&w) = shadow.get(s as usize) {
                        self.flow_budget_slot(h, s, w, reached);
                    }
                }
            }
            self.shadows.insert(h, shadow);
        }
    }

    /// One slot of `DescriptorMirror::sync`: a texture view charges the budget, or is deferred when no window reaches it.
    fn flow_budget_slot(&mut self, h: ObjectId, s: u32, words: [u32; 3], reached: bool) {
        let t = if words == [0; 3] { None } else { self.tex_of(words) };
        let Some(t) = t else {
            self.flow.refused_slots.remove(&(h, s));
            self.flow.deferred.entry(h).or_default().remove(&s);
            return;
        };
        if !reached {
            self.flow.deferred.entry(h).or_default().insert(s);
            return;
        }
        self.flow.deferred.entry(h).or_default().remove(&s);
        self.flow.refused_slots.remove(&(h, s));
        if t.target {
            return;
        }
        let k4 = (t.key.0, t.key.1, t.key.2, t.key.3);
        if self.flow.charged.contains(&k4) {
            return;
        }
        let exact = self.flow.exact_slots.contains(&(h, s));
        if !exact && self.flow.budget_soft < self.flow.budget_limit && self.flow.budget_used + t.host > self.flow.budget_soft && self.flow.budget_used + t.host <= self.flow.budget_limit {
            // Over the share kept for slots a shader names: deferred until one does.
            self.flow.deferred.entry(h).or_default().insert(s);
            return;
        }
        if self.flow.budget_used + t.host > self.flow.budget_limit {
            self.flow.refused.insert(k4);
            self.flow.refused_slots.insert((h, s));
        } else {
            self.flow.charged.insert(k4);
            self.flow.budget_used += t.host;
        }
    }

    /// Resolves the edges of the nodes of the execute that just synced, in trace order, and enters their writes.
    pub(super) fn flow_resolve(&mut self) {
        if !self.flow.active() {
            self.flow.pending.clear();
            return;
        }
        let pend = std::mem::take(&mut self.flow.pending);
        if self.flow.alias_len != self.objs.resources.len() {
            self.flow.alias_len = self.objs.resources.len();
            let mut idx: HashMap<u64, Vec<ObjectId>> = HashMap::new();
            for (id, r) in &self.objs.resources {
                if matches!(r.dimension, 2..=4) && r.address != 0 {
                    idx.entry(r.address).or_default().push(*id);
                }
            }
            for v in idx.values_mut() {
                v.sort_unstable();
            }
            self.flow.alias_idx = idx;
        }
        self.flow_budget(&pend);
        for i in pend {
            let mut n = std::mem::take(&mut self.flow.nodes[i as usize]);
            n.id = i;
            let mut writes = n.writes.clone();
            let reads = n.reads.clone();
            for a in &reads {
                let e = self.flow_read(&n, a);
                n.edges.push(e);
            }
            if n.wide {
                n.edges.push(Edge { what: "resource heap".into(), class: Ec::WideHeap, detail: String::new(), prod: Prod::None, ..Default::default() });
            }
            for (k, r) in n.reserved.into_iter().enumerate() {
                if r {
                    let (what, class) = [("t255", Ec::ReservedFilled), ("t254", Ec::ReservedZero), ("u253", Ec::ReservedZero)][k];
                    n.edges.push(Edge { what: what.into(), class, detail: String::new(), prod: Prod::None, ..Default::default() });
                }
            }
            let slots = n.slots.clone();
            for su in slots {
                if let Some(w) = self.flow_slot(&mut n, su) {
                    writes.push(w);
                }
            }
            for w in &writes {
                self.flow_pages(i, w);
            }
            n.writes = writes;
            self.flow.nodes[i as usize] = n;
        }
        self.flow.changed.clear();
    }

    fn flow_read(&self, n: &Node, a: &Acc) -> Edge {
        match &a.tgt {
            Tgt::Buf { addr, len } => self.flow_buf_edge(n.id, a.how, *addr, *len, false),
            Tgt::Tex { id, c } => self.flow_tex_edge(n.id, a.how, *id, c, None),
        }
    }

    fn flow_buf_edge(&self, node: u32, how: &str, addr: u64, len: u64, cbv: bool) -> Edge {
        let class = self.mem.range(addr, len);
        let (w, image) = self.flow_page_writers(addr, len, None, node);
        let what = format!("{how}{} buffer @{addr:#x}+{len:#x} ({})", if cbv { " CBV" } else { "" }, class.label());
        if !w.is_empty() {
            let c = if image { Ec::BufOverImageWrite } else { Ec::BufWritten };
            return Edge { what, class: c, detail: format!("{} writer node(s), latest {}", w.len(), w.last().copied().unwrap_or(0)), prod: Prod::Nodes(w), ..Default::default() };
        }
        let c = match class {
            RangeClass::Data => Ec::BufStatic,
            RangeClass::Outside | RangeClass::Unmapped | RangeClass::PartlyUnmapped | RangeClass::NoData | RangeClass::PartlyData => Ec::BufNoDataNoWriter,
        };
        Edge { what, class: c, detail: class.label().into(), prod: Prod::None, ..Default::default() }
    }

    /// An edge for a read of the texture `id`.
    fn flow_tex_edge(&self, node: u32, how: &str, id: Tid, c: &CreateResource, conv: Option<(&str, RangeClass)>) -> Edge {
        let mut e = self.flow_tex_edge0(node, how, id, c, conv);
        e.tid = Some(id);
        e.c = Some(*c);
        e
    }

    fn flow_tex_edge0(&self, node: u32, how: &str, id: Tid, c: &CreateResource, conv: Option<(&str, RangeClass)>) -> Edge {
        let what = format!("{how} {}", tex_what(id, c));
        let by_id: Vec<u32> = self.flow.tex_writers.get(&id).map(|v| v.iter().copied().filter(|&w| w < node).collect()).unwrap_or_default();
        if !by_id.is_empty() {
            return Edge { what, class: Ec::HostImageWritten, detail: format!("{} writer nodes", by_id.len()), prod: Prod::Tid(id), ..Default::default() };
        }
        let (w, _) = self.flow_page_writers(c.address, tex_bytes(c), Some(id), node);
        if !w.is_empty() {
            return Edge { what, class: Ec::AliasedOtherName, detail: format!("{} writer node(s) of the same memory under another name, latest {}", w.len(), w.last().copied().unwrap_or(0)), prod: Prod::Nodes(w), ..Default::default() };
        }
        if c.flags & 3 != 0 {
            let mem = self.mem.range(c.address, tex_bytes(c));
            let conv = crate::dry_desc::convert_ok(c);
            return Edge { what, class: Ec::HostImageNeverWritten, detail: format!("memory: {}; conversion: {}", mem.label(), conv), prod: Prod::None, ..Default::default() };
        }
        match conv {
            Some((r, _)) if r != "converted" => Edge { what, class: Ec::CpuNotConverted, detail: r.into(), prod: Prod::None, ..Default::default() },
            Some((_, m)) if !matches!(m, RangeClass::Data) => Edge { what, class: Ec::CpuNoData, detail: m.label().into(), prod: Prod::None, ..Default::default() },
            _ => Edge { what, class: Ec::CpuConverted, detail: String::new(), prod: Prod::None, ..Default::default() },
        }
    }

    /// The edge of one descriptor slot of a node, and the write it makes when it is an unordered access view.
    fn flow_slot(&mut self, n: &mut Node, su: SlotUse) -> Option<Acc> {
        let kinds = ["SRV", "UAV", "CBV"];
        let mut tag = format!("{} slot {} of heap {:#x}", kinds[usize::from(su.kind)], su.slot, su.heap.index());
        if self.flow.small_rgba32f {
            tag.push_str(&format!(" (root table {} + {} slots)", su.table, su.offset));
        }
        let words = self.shadows.get(&su.heap).and_then(|s| s.get(su.slot as usize)).copied().unwrap_or([0; 3]);
        let v = classify(&self.objs, &self.mem, words, false);
        let null = |why: String, class: Ec| Edge { what: tag.clone(), class, detail: why, prod: Prod::None, ..Default::default() };
        if let Some(p) = &v.problem {
            n.edges.push(null(p.clone(), Ec::NullOther));
            return None;
        }
        if words == [0; 3] {
            n.edges.push(null("empty slot (zero words)".into(), Ec::NullOther));
            return None;
        }
        let (Some(ident), Some(c)) = (v.ident, v.res) else {
            // A constant buffer view held whole.
            if let Some((a, l)) = v.range {
                let e = self.flow_buf_edge(n.id, &tag, a, l, true);
                n.edges.push(e);
            }
            return None;
        };
        if c.dimension == 1 {
            let (a, l) = v.range?;
            if self.flow.small_rgba32f && let Ident::Res(id) = ident {
                tag.push_str(&format!(" res {:#08x}", id.index()));
            }
            if v.unordered {
                if l > (128 << 20) && !matches!(self.mem.range(a, l), RangeClass::Data) {
                    self.flow.uav_big.insert((a, l));
                }
                if self.flow.small_rgba32f {
                    n.edges.push(self.flow_buf_edge(n.id, &tag, a, l, false));
                }
                return Some(Acc { tgt: Tgt::Buf { addr: a, len: l }, how: "buffer UAV" });
            }
            let e = self.flow_buf_edge(n.id, &tag, a, l, false);
            n.edges.push(e);
            return None;
        }
        let (mut tid, mut c) = match ident {
            Ident::Res(r) => (Tid::Res(r), c),
            Ident::Placed(s, a) => (Tid::Placed(s, a), c),
        };
        // The fix of research/26: a placed view over memory a written resource owns shares that resource's image.
        if let Ident::Placed(_, a) = ident
            && !std::env::var_os("TESSERA_NO_PLACED_ALIAS").is_some_and(|v| v != "0")
            && let Some(id) = self.flow.alias_idx.get(&a).and_then(|v| v.iter().rev().copied().find(|id| self.objs.resources.get(id).is_some_and(|r| crate::objects::alias_matches(r, &c))))
            && let Some(r) = self.objs.resources.get(&id)
        {
            tid = Tid::Res(id);
            c = *r;
        }
        let conv = v.texture.as_ref().map(|t| (t.conversion.as_str(), t.mem));
        if v.unordered {
            if self.flow.small_rgba32f {
                n.edges.push(self.flow_tex_edge(n.id, &tag, tid, &c, conv));
            }
            return Some(Acc { tgt: Tgt::Tex { id: tid, c }, how: "texture UAV" });
        }
        if let Some(t) = &v.texture
            && !t.is_target
        {
            self.flow.exact_keys.insert((c.address, c.format, c.width, c.height), t.host_bytes);
            if self.flow.refused_slots.contains(&(su.heap, su.slot)) {
                n.edges.push(null("texture over the budget".into(), Ec::NullBudget));
                return None;
            }
        }
        let e = self.flow_tex_edge(n.id, &tag, tid, &c, conv);
        n.edges.push(e);
        None
    }

    /// The nodes that served `e` before node `node`.
    fn flow_prods(&self, e: &Edge, node: u32) -> Vec<u32> {
        match &e.prod {
            Prod::None => Vec::new(),
            Prod::Nodes(v) => v.clone(),
            Prod::Tid(t) => self.flow.tex_writers.get(t).map(|v| v.iter().copied().filter(|&w| w < node).collect()).unwrap_or_default(),
        }
    }

    /// Breadth-first closure backwards from `start`: (node, depth).
    fn flow_closure(&self, start: &[u32]) -> Vec<(u32, u32)> {
        let mut depth: HashMap<u32, u32> = HashMap::new();
        let mut q: std::collections::VecDeque<u32> = std::collections::VecDeque::new();
        for &s in start {
            depth.insert(s, 0);
            q.push_back(s);
        }
        let mut out = Vec::new();
        while let Some(x) = q.pop_front() {
            let d = depth[&x];
            out.push((x, d));
            for e in &self.flow.nodes[x as usize].edges {
                for p in self.flow_prods(e, x) {
                    if let std::collections::hash_map::Entry::Vacant(v) = depth.entry(p) {
                        v.insert(d + 1);
                        q.push_back(p);
                    }
                }
            }
        }
        out
    }

    /// Why the node was dropped, for the pass dump.
    pub(super) fn node_dropped(&self, id: u32) -> Option<String> {
        self.flow.nodes.get(id as usize).and_then(|n| n.dropped.clone())
    }

    /// The edges of a node as (bad, text), for the pass dump.
    pub(super) fn node_edge_lines(&self, id: u32) -> Vec<(bool, String)> {
        self.flow.nodes.get(id as usize).map_or(Vec::new(), |n| n.edges.iter().map(|e| (e.class.bad(), format!("{}: {} [{}]", e.what, e.class.name(), e.detail))).collect())
    }

    fn node_text(&self, n: &Node) -> String {
        format!("node {} exec {} rec {} {} {} pipeline {:#x}", n.id, n.exec, n.rec, n.label, n.size, n.pipeline)
    }

    /// The report (called from `summary`).
    pub(super) fn flow_report(&mut self) {
        if self.flow.small_rgba32f {
            let mut out = vec!["== small RGBA32F flow across frames ==".into()];
            let content = HashMap::new();
            for n in &self.flow.nodes {
                if n.touches_small_rgba32f() {
                    self.flow_node(&mut out, &content, n);
                }
            }
            self.flow_nodes(&mut out, &content);
            for line in out {
                self.line(line);
            }
            return;
        }
        if !self.flow.on {
            return;
        }
        // An image read before its first write that is written later in the frame.
        for i in 0..self.flow.nodes.len() {
            for j in 0..self.flow.nodes[i].edges.len() {
                let e = &self.flow.nodes[i].edges[j];
                if e.class == Ec::HostImageNeverWritten
                    && let Some(t) = e.tid
                    && let Some(first) = self.flow.tex_writers.get(&t).and_then(|v| v.iter().copied().find(|&w| w > i as u32))
                {
                    let e = &mut self.flow.nodes[i].edges[j];
                    e.class = Ec::HostImageWrittenLater;
                    e.detail = format!("first written by node {first}");
                }
            }
        }
        let mut out: Vec<String> = vec![String::new(), "== data flow of frame 1 (TESSERA_DRY_FLOW) ==".into()];
        let nn = self.flow.nodes.len();
        let edges: usize = self.flow.nodes.iter().map(|n| n.edges.len()).sum();
        out.push(format!("nodes {nn}, edges {edges}; texture budget emulation (limit {:.2} GiB): {} distinct textures refused ({} slots null at the end), {:.2} GiB charged; the real run (run C) printed 24,620 refused: compare", self.flow.budget_limit as f64 / (1u64 << 30) as f64, self.flow.refused.len(), self.flow.refused_slots.len(), self.flow.budget_used as f64 / (1u64 << 30) as f64));
        let exact: u64 = self.flow.exact_keys.values().sum();
        out.push(format!("textures named by a static slot of some draw: {} distinct, {:.2} GiB host estimate (budget {:.2} GiB): {}", self.flow.exact_keys.len(), exact as f64 / (1u64 << 30) as f64, self.flow.budget_limit as f64 / (1u64 << 30) as f64, if exact <= self.flow.budget_limit { "they fit; the budget is refusing textures only because speculative slots were charged first" } else { "they do not fit" }));
        out.push(format!("GPU-writable buffer ranges over 128 MiB with data-less pages (the replay does not give those pages to the GPU, so writes there are dropped): {} distinct{}", self.flow.uav_big.len(), self.flow.uav_big.iter().take(6).map(|(a, l)| format!(" @{a:#x}+{l:#x}")).collect::<String>()));
        let mut by_class: BTreeMap<String, u64> = BTreeMap::new();
        for n in &self.flow.nodes {
            for e in &n.edges {
                *by_class.entry(format!("{}{}", if e.class.bad() { "BAD  " } else { "ok   " }, e.key())).or_default() += 1;
            }
        }
        {
            // Distinct target images read before any write in the frame, by what the title memory under them holds.
            let mut imgs: BTreeMap<Tid, (String, u64)> = BTreeMap::new();
            for n in &self.flow.nodes {
                for e in &n.edges {
                    if matches!(e.class, Ec::HostImageNeverWritten | Ec::HostImageWrittenLater)
                        && let Some(t) = e.tid
                    {
                        let k = e.detail.split(';').take(2).collect::<Vec<_>>().join(";");
                        imgs.entry(t).or_insert((k, 0)).1 += 1;
                    }
                }
            }
            let mut by: BTreeMap<String, (u64, u64)> = BTreeMap::new();
            for (k, n) in imgs.values() {
                let e = by.entry(k.clone()).or_default();
                e.0 += 1;
                e.1 += n;
            }
            out.push(format!("target images read before any write in the frame: {} distinct; by the state of the title memory under them (images, reads):", imgs.len()));
            for (k, v) in by {
                out.push(format!("  {:>5} images {:>7} reads  {k}", v.0, v.1));
            }
        }
        {
            // Alias edges: the reader's name and the name that wrote the memory.
            let mut al: BTreeMap<(String, String), u64> = BTreeMap::new();
            for n in &self.flow.nodes {
                for e in &n.edges {
                    if let (Ec::AliasedOtherName, Some(c), Prod::Nodes(v)) = (e.class, e.c, &e.prod) {
                        let writer = v.last().and_then(|&w| {
                            self.flow.nodes[w as usize].writes.iter().find_map(|a| match &a.tgt {
                                Tgt::Tex { id, c: wc } if wc.address < c.address + tex_bytes(&c) && c.address < wc.address + tex_bytes(wc) => Some(tex_what(*id, wc)),
                                Tgt::Buf { addr, len } if *addr < c.address + tex_bytes(&c) && c.address < *addr + *len => Some(format!("buffer @{addr:#x}+{len:#x}")),
                                _ => None,
                            })
                        });
                        let reader = e.tid.map_or(String::new(), |t| tex_what(t, &c));
                        *al.entry((reader, writer.unwrap_or_else(|| "?".into()))).or_default() += 1;
                    }
                }
            }
            out.push(format!("alias edges by (reader image <- latest writer of the same memory): {} distinct pairs", al.len()));
            let mut v: Vec<_> = al.into_iter().collect();
            v.sort_by_key(|x| std::cmp::Reverse(x.1));
            for ((r, w), n) in v.into_iter().take(14) {
                out.push(format!("  {n:>5}  {r}  <-  {w}"));
            }
        }
        out.push("edges by class over the whole frame:".into());
        for (k, v) in &by_class {
            out.push(format!("  {v:>8}  {k}"));
        }
        // Content measures from a replay run.
        let content = load_content();
        // The target of the chain.
        let target = std::env::var("TESSERA_DRY_FLOW_TARGET").ok().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()).map(|i| {
            self.flow.presented.iter().copied().chain(self.flow.tex_writers.keys().filter_map(|t| if let Tid::Res(r) = t { Some(*r) } else { None })).find(|r| r.index() == i).unwrap_or(ObjectId::NULL)
        });
        let targets: Vec<ObjectId> = match target {
            Some(t) if !t.is_null() => vec![t],
            _ => self.flow.presented.clone(),
        };
        for t in targets {
            self.flow_chain(&mut out, t, &content);
        }
        for t in self.flow.presented.clone() {
            self.flow_images(&mut out, Tid::Res(t), &content);
        }
        self.flow_nodes(&mut out, &content);
        self.flow_passes(&mut out, &content);
        self.flow_explain(&mut out, &content);
        for l in out {
            self.line(l);
        }
    }

    fn flow_chain(&self, out: &mut Vec<String>, t: ObjectId, content: &HashMap<u32, Content>) {
        let tid = Tid::Res(t);
        let Some(c) = self.objs.resources.get(&t).copied() else {
            out.push(format!("chain: resource {:#x} is not known", t.index()));
            return;
        };
        out.push(String::new());
        out.push(format!("-- chain backwards from {} ({} measured: {})", tex_what(tid, &c), if content.is_empty() { "no content file" } else { "content file" }, content.get(&t.index()).map_or("not in the file".to_string(), |x| x.text())));
        let writers = self.flow.tex_writers.get(&tid).cloned().unwrap_or_default();
        out.push(format!("   writers of this image in frame 1 (by name): {} nodes{}", writers.len(), writers.last().map_or(String::new(), |l| format!(", last {}", self.node_text(&self.flow.nodes[*l as usize])))));
        let (aliased, _) = self.flow_page_writers(c.address, tex_bytes(&c), Some(tid), u32::MAX);
        if !aliased.is_empty() {
            out.push(format!("   ALSO written under other names over the same memory by {} node(s), latest: {}", aliased.len(), self.node_text(&self.flow.nodes[*aliased.last().unwrap_or(&0) as usize])));
        }
        if writers.is_empty() {
            out.push("   no node writes this image under its own name: the replay's image is never drawn to.".into());
            return;
        }
        let cl = self.flow_closure(&writers);
        let max_d = cl.iter().map(|x| x.1).max().unwrap_or(0);
        out.push(format!("   closure: {} of {} nodes, depth {max_d}", cl.len(), self.flow.nodes.len()));
        // Per depth: nodes, passes, edges by class.
        let mut firsts: Vec<(u32, u32, String, String)> = Vec::new();
        for d in 0..=max_d.min(40) {
            let at: Vec<u32> = cl.iter().filter(|x| x.1 == d).map(|x| x.0).collect();
            if at.is_empty() {
                continue;
            }
            let mut labels: BTreeMap<String, u64> = BTreeMap::new();
            let mut classes: BTreeMap<String, u64> = BTreeMap::new();
            let mut execs: BTreeMap<u64, u64> = BTreeMap::new();
            for &x in &at {
                let n = &self.flow.nodes[x as usize];
                *labels.entry(format!("{} {}", n.label, n.size)).or_default() += 1;
                *execs.entry(n.exec).or_default() += 1;
                for e in &n.edges {
                    *classes.entry(format!("{}{}", if e.class.bad() { "BAD " } else { "ok  " }, e.key())).or_default() += 1;
                    if e.class.bad() {
                        firsts.push((d, x, e.what.clone(), format!("{} [{}]", e.key(), e.detail)));
                    }
                }
            }
            let top: Vec<String> = { let mut v: Vec<_> = labels.into_iter().collect(); v.sort_by_key(|x| std::cmp::Reverse(x.1)); v.into_iter().take(4).map(|(k, n)| format!("{k} x{n}")).collect() };
            out.push(format!("   depth {d}: {} nodes in executes {:?}; mostly {}", at.len(), execs.iter().take(8).collect::<Vec<_>>(), top.join("; ")));
            for (k, v) in classes {
                out.push(format!("        {v:>7}  {k}"));
            }
        }
        firsts.sort_by_key(|f| (f.0, f.1));
        out.push("   the nearest wrong edges to the presented image (first 12 by depth, then node order):".into());
        for (d, x, what, why) in firsts.iter().take(12) {
            out.push(format!("      depth {d}: {} reads {what}: {why}", self.node_text(&self.flow.nodes[*x as usize])));
        }
        let mut early: Vec<&(u32, u32, String, String)> = firsts.iter().collect();
        early.sort_by_key(|f| (f.1, f.0));
        out.push("   the earliest wrong edges in time on the chain (first 12):".into());
        for (d, x, what, why) in early.iter().take(12) {
            out.push(format!("      depth {d}: {} reads {what}: {why}", self.node_text(&self.flow.nodes[*x as usize])));
        }
    }

    /// The chain at the level of images: each image, who wrote it, and which images and buffers those writers read, with the class of each read.
    fn flow_images(&self, out: &mut Vec<String>, root: Tid, content: &HashMap<u32, Content>) {
        out.push(String::new());
        out.push("-- chain by image (breadth first from the presented image; BAD marks a read the replay serves wrongly or not at all)".into());
        let max_items: usize = std::env::var("TESSERA_DRY_FLOW_ITEMS").ok().and_then(|v| v.parse().ok()).unwrap_or(70);
        let mut seen: HashSet<Tid> = HashSet::new();
        let mut q: std::collections::VecDeque<(Tid, u32)> = std::collections::VecDeque::new();
        q.push_back((root, 0));
        seen.insert(root);
        let mut printed = 0;
        while let Some((t, d)) = q.pop_front() {
            if printed >= max_items {
                out.push(format!("   ... {} more images not printed (TESSERA_DRY_FLOW_ITEMS)", q.len() + 1));
                break;
            }
            printed += 1;
            let writers = self.flow.tex_writers.get(&t).cloned().unwrap_or_default();
            let cres = match t {
                Tid::Res(r) => self.objs.resources.get(&r).copied(),
                Tid::Placed(..) => None,
            }
            .or_else(|| writers.first().and_then(|&w| self.flow.nodes[w as usize].writes.iter().find_map(|a| if let Tgt::Tex { id, c } = &a.tgt { (*id == t).then_some(*c) } else { None })));
            let head = cres.map_or(format!("{t:?}"), |c| tex_what(t, &c));
            let m = if let Tid::Res(r) = t { content.get(&r.index()).map_or("content ?".to_string(), |m| m.text()) } else { "content ?".into() };
            let mut spots: Vec<(u64, usize)> = writers.iter().map(|&w| (self.flow.nodes[w as usize].exec, self.flow.nodes[w as usize].rec)).collect();
            spots.dedup();
            let sp: Vec<String> = spots.iter().take(6).map(|(e, r)| format!("{e}.{r}")).collect();
            out.push(format!("{}[{d}] {head}: {m}; written by {} nodes (exec.rec {}{})", "  ".repeat(d.min(6) as usize), writers.len(), sp.join(" "), if spots.len() > 6 { " ..." } else { "" }));
            let pad = "  ".repeat(d.min(6) as usize + 1);
            let mut texes: BTreeMap<(String, Ec), TexRead> = BTreeMap::new();
            let mut others: BTreeMap<String, u64> = BTreeMap::new();
            let mut alias_nodes: Vec<u32> = Vec::new();
            for &w in &writers {
                for e in &self.flow.nodes[w as usize].edges {
                    match (e.tid, e.c) {
                        (Some(t2), Some(c2)) => {
                            let k = (tex_what(t2, &c2), e.class);
                            let en = texes.entry(k).or_insert((0, Some(t2), Some(c2)));
                            en.0 += 1;
                            if e.class == Ec::AliasedOtherName
                                && let Prod::Nodes(v) = &e.prod
                            {
                                alias_nodes.extend(v.iter().rev().take(2));
                            }
                        }
                        _ => *others.entry(format!("{}{}", if e.class.bad() { "BAD " } else { "ok  " }, e.key())).or_default() += 1,
                    }
                }
            }
            let mut rows: Vec<_> = texes.into_iter().collect();
            rows.sort_by_key(|r| (!r.0.1.bad(), std::cmp::Reverse(r.1.0)));
            for ((what, class), (n, t2, _)) in rows.iter().take(16) {
                let mm = match t2 { Some(Tid::Res(r)) => content.get(&r.index()).map_or(String::new(), |m| format!(" [{}]", m.text())), _ => String::new() };
                out.push(format!("{pad}reads {} {what}: {}{mm} x{n}", if class.bad() { "BAD" } else { "ok " }, class.name()));
            }
            if rows.len() > 16 {
                out.push(format!("{pad}... {} more image reads", rows.len() - 16));
            }
            for (k, v) in others.iter().filter(|(k, _)| k.starts_with("BAD")) {
                out.push(format!("{pad}reads {k} x{v}"));
            }
            let okn: u64 = others.iter().filter(|(k, _)| !k.starts_with("BAD")).map(|(_, v)| *v).sum();
            if okn > 0 {
                out.push(format!("{pad}reads (ok, not images) x{okn}"));
            }
            for ((_, class), (_, t2, _)) in rows {
                if let Some(t2) = t2
                    && matches!(class, Ec::HostImageWritten)
                    && seen.insert(t2)
                {
                    q.push_back((t2, d + 1));
                }
            }
            alias_nodes.sort_unstable();
            alias_nodes.dedup();
            for a in alias_nodes {
                for w in &self.flow.nodes[a as usize].writes {
                    if let Tgt::Tex { id, .. } = &w.tgt
                        && seen.insert(*id)
                    {
                        q.push_back((*id, d + 1));
                    }
                }
            }
        }
    }

    /// Per recording (exec.rec): what it reads and writes among the dumped images, by measured content, and its broken edges.
    fn flow_passes(&self, out: &mut Vec<String>, content: &HashMap<u32, Content>) {
        if content.is_empty() {
            return;
        }
        out.push(String::new());
        out.push("== passes in time order: images read and written, by measured content (live = more than one value, flat = one value, ? = not dumped) ==".into());
        out.push("   exec.rec  nodes  reads live/flat/?   writes live/flat/?   bad edges (null, alias, zeros, history, budget)  kinds".into());
        let mut groups: BTreeMap<(u64, usize), Vec<&Node>> = BTreeMap::new();
        for n in &self.flow.nodes {
            groups.entry((n.exec, n.rec)).or_default().push(n);
        }
        let class_of = |t: Tid| -> usize {
            match t {
                Tid::Res(r) => content.get(&r.index()).map_or(2, |m| usize::from(m.flat())),
                Tid::Placed(..) => 2,
            }
        };
        for ((e, r), ns) in groups {
            let (mut rd, mut wr): (HashSet<Tid>, HashSet<Tid>) = (HashSet::new(), HashSet::new());
            let mut bad: BTreeMap<&'static str, u64> = BTreeMap::new();
            let mut kinds: BTreeMap<String, u64> = BTreeMap::new();
            for n in &ns {
                *kinds.entry(n.label.split(' ').take(2).collect::<Vec<_>>().join(" ")).or_default() += 1;
                for e in &n.edges {
                    if let (Some(t), true) = (e.tid, matches!(e.class, Ec::HostImageWritten | Ec::HostImageWrittenLater | Ec::HostImageNeverWritten | Ec::AliasedOtherName)) {
                        rd.insert(t);
                    }
                    if e.class.bad() {
                        let k = match e.class {
                            Ec::NullOther | Ec::CpuNotConverted => "null",
                            Ec::NullBudget => "budget",
                            Ec::AliasedOtherName => "alias",
                            Ec::HostImageNeverWritten | Ec::HostImageWrittenLater => "history",
                            _ => "zeros",
                        };
                        *bad.entry(k).or_default() += 1;
                    }
                }
                for w in &n.writes {
                    if let Tgt::Tex { id, .. } = &w.tgt {
                        wr.insert(*id);
                    }
                }
            }
            let cnt = |s: &HashSet<Tid>| {
                let mut c = [0u32; 3];
                for t in s {
                    c[class_of(*t)] += 1;
                }
                c
            };
            let (a, b) = (cnt(&rd), cnt(&wr));
            let k: Vec<String> = kinds.into_iter().map(|(k, v)| format!("{k} x{v}")).collect();
            out.push(format!("   {e:>2}.{r:<3} {:>6}  {:>3}/{:>3}/{:>3}   {:>3}/{:>3}/{:>3}   {:>4} {:>4} {:>5} {:>5} {:>5}  {}", ns.len(), a[0], a[1], a[2], b[0], b[1], b[2], bad.get("null").unwrap_or(&0), bad.get("alias").unwrap_or(&0), bad.get("zeros").unwrap_or(&0), bad.get("history").unwrap_or(&0), bad.get("budget").unwrap_or(&0), k.join(", ")));
        }
    }

    /// `TESSERA_DRY_FLOW_NODES=9580,9579`: every edge of those nodes, with the content of the images they read.
    fn flow_nodes(&self, out: &mut Vec<String>, content: &HashMap<u32, Content>) {
        let Ok(v) = std::env::var("TESSERA_DRY_FLOW_NODES") else { return };
        let mut ids: Vec<usize> = Vec::new();
        for t in v.split(',').map(str::trim) {
            if let Some((e, r)) = t.split_once('.') {
                if let (Ok(e), Ok(r)) = (e.parse::<u64>(), r.parse::<usize>()) {
                    ids.extend(self.flow.nodes.iter().filter(|n| n.exec == e && n.rec == r).map(|n| n.id as usize));
                }
            } else if let Ok(i) = t.parse::<usize>() {
                ids.push(i);
            }
        }
        for id in ids {
            let Some(n) = self.flow.nodes.get(id) else { continue };
            self.flow_node(out, content, n);
        }
    }

    fn flow_node(&self, out: &mut Vec<String>, content: &HashMap<u32, Content>, n: &Node) {
        out.push(String::new());
        let location = if self.flow.small_rgba32f {
            format!("frame {} command {} ", n.frame, n.command)
        } else {
            String::new()
        };
        out.push(format!("-- {location}{}{}", self.node_text(n), n.dropped.as_ref().map_or(String::new(), |d| format!(" DROPPED: {d}"))));
        for w in &n.writes {
            match &w.tgt {
                Tgt::Tex { id, c } => out.push(format!("   writes ({}) {}", w.how, tex_what(*id, c))),
                Tgt::Buf { addr, len } => out.push(format!("   writes ({}) buffer @{addr:#x}+{len:#x}", w.how)),
            }
        }
        for (&slot, &(used, written)) in &n.constants {
            out.push(format!("   root constants slot {slot}: {} of {} used dwords set in this recording", written.count_ones(), used.count_ones()));
        }
        for (&(slot, kind), &bound) in &n.roots {
            out.push(format!("   {} slot {slot}: {}", ROOT_VIEW_KINDS[usize::from(kind)], if bound { "bound" } else { "unset or outside mapped range" }));
        }
        for e in &n.edges {
            let prods = self.flow_prods(e, n.id);
            let who = if self.flow.small_rgba32f {
                match prods.last() {
                    Some(&id) => {
                        let writer = &self.flow.nodes[id as usize];
                        let drop = if writer.dropped.is_some() { " DROPPED" } else { "" };
                        format!(" ({}; frame {} exec {} rec {} command {}{drop})", writer_time(n, Some(writer)), writer.frame, writer.exec, writer.rec, writer.command)
                    }
                    None => format!(" ({})", writer_time(n, None)),
                }
            } else {
                match &e.prod {
                    Prod::Tid(Tid::Res(r)) => format!(" image {:#08x}: {}", r.index(), content.get(&r.index()).map_or("content ?".to_string(), |m| m.text())),
                    _ => String::new(),
                }
            };
            out.push(format!("   {} {}: {} [{}] from {} node(s), latest {}{who}", if e.class.bad() { "BAD" } else { "ok " }, e.what, e.class.name(), e.detail, prods.len(), prods.last().map_or("-".to_string(), |p| p.to_string())));
        }
    }

    /// For every target written in frame 1: its content (if a content file is given) against its broken inputs.
    fn flow_explain(&self, out: &mut Vec<String>, content: &HashMap<u32, Content>) {
        let mut targets: Vec<ObjectId> = self.flow.tex_writers.keys().filter_map(|t| if let Tid::Res(r) = t { Some(*r) } else { None }).filter(|r| self.objs.resources.get(r).is_some_and(|c| c.flags & 3 != 0)).collect();
        targets.sort();
        out.push(String::new());
        out.push(format!("== targets written in frame 1 by name: {} (flat = measured by the replay's content lines, {}) ==", targets.len(), if content.is_empty() { "NO content file: set TESSERA_DRY_FLOW_CONTENT" } else { "file read" }));
        // class -> (flat targets with the class in own writers' edges, flat with it in the closure, non flat own, non flat closure)
        let mut tab: BTreeMap<String, [u64; 4]> = BTreeMap::new();
        let (mut flat_n, mut live_n, mut flat_clean, mut flat_direct_clean) = (0u64, 0u64, 0u64, 0u64);
        let mut rows: Vec<String> = Vec::new();
        // Readers of each image by name: (exec.rec) -> nodes, and how many readers are wide-heap shaders.
        let mut readers: HashMap<Tid, BTreeMap<(u64, usize), u64>> = HashMap::new();
        for n in &self.flow.nodes {
            for e in &n.edges {
                if let Some(t) = e.tid {
                    *readers.entry(t).or_default().entry((n.exec, n.rec)).or_default() += 1;
                }
            }
        }
        let wide_by_pass: BTreeMap<(u64, usize), u64> = self.flow.nodes.iter().filter(|n| n.wide).fold(BTreeMap::new(), |mut m, n| {
            *m.entry((n.exec, n.rec)).or_default() += 1;
            m
        });
        out.push(format!("wide-heap nodes (their reads are not enumerated) by exec.rec: {}", wide_by_pass.iter().map(|((e, r), n)| format!("{e}.{r}:{n}")).collect::<Vec<_>>().join(" ")));
        for t in &targets {
            let w = self.flow.tex_writers.get(&Tid::Res(*t)).cloned().unwrap_or_default();
            let direct: HashSet<String> = w.iter().flat_map(|&x| self.flow.nodes[x as usize].edges.iter().filter(|e| e.class.bad()).map(|e| e.key())).collect();
            let cl = self.flow_closure(&w);
            let closure: HashSet<String> = cl.iter().flat_map(|&(x, _)| self.flow.nodes[x as usize].edges.iter().filter(|e| e.class.bad()).map(|e| e.key())).collect();
            let m = content.get(&t.index());
            let flat = m.is_some_and(|m| m.flat());
            if m.is_some() {
                if flat {
                    flat_n += 1;
                    if closure.is_empty() {
                        flat_clean += 1;
                    }
                    if direct.is_empty() {
                        flat_direct_clean += 1;
                    }
                } else {
                    live_n += 1;
                }
            }
            if m.is_some() {
                for k in &closure {
                    let e = tab.entry(k.clone()).or_default();
                    if flat { e[1] += 1 } else { e[3] += 1 }
                }
                for k in &direct {
                    let e = tab.entry(k.clone()).or_default();
                    if flat { e[0] += 1 } else { e[2] += 1 }
                }
            }
            let c = self.objs.resources[t];
            let mut d: Vec<String> = direct.into_iter().collect();
            d.sort();
            let rd = readers.get(&Tid::Res(*t)).map_or("none".to_string(), |m| format!("{} nodes in {}", m.values().sum::<u64>(), m.keys().take(8).map(|(e, r)| format!("{e}.{r}")).collect::<Vec<_>>().join(" ")));
            rows.push(format!("  {:#08x} {} {}x{} writers {:>4} closure {:>5} nodes  {}  readers by name: {rd}  own-bad: {}", t.index(), format_label(crate::objects::vk_format_for(c.format, c.flags & 2 != 0).unwrap_or(ash::vk::Format::UNDEFINED)), c.width, c.height, w.len(), cl.len(), m.map_or("content ?".to_string(), |m| m.text()), if d.is_empty() { "none".to_string() } else { d.join(" | ") }));
        }
        if !content.is_empty() {
            out.push(format!("flat targets {flat_n}, with content {live_n}; flat with NO bad edge in their whole closure {flat_clean}; flat with no bad edge at their own writers {flat_direct_clean}"));
            out.push("broken edge class: [flat: own writers / closure] [with content: own writers / closure]".into());
            for (k, v) in &tab {
                out.push(format!("  [{:>3} / {:>3}] [{:>3} / {:>3}]  {k}", v[0], v[1], v[2], v[3]));
            }
        }
        out.extend(rows);
    }
}

/// What the replay printed for one dumped target (`content` lines).
pub(super) struct Content {
    diff: f64,
    distinct: u64,
}

impl Content {
    fn flat(&self) -> bool {
        self.distinct <= 1
    }
    fn text(&self) -> String {
        format!("{} distinct values, {:.4} of pixels differ from the commonest", self.distinct, self.diff)
    }
}

/// Reads `TESSERA_DRY_FLOW_CONTENT`: lines `content <kind>-<index hex> <format> <w>x<h> diff=<f> distinct=<n>`, as the replay prints them.
fn load_content() -> HashMap<u32, Content> {
    let mut m = HashMap::new();
    let Ok(p) = std::env::var("TESSERA_DRY_FLOW_CONTENT") else { return m };
    let Ok(text) = std::fs::read_to_string(&p) else {
        eprintln!("tessera-dry: cannot read {p}");
        return m;
    };
    for l in text.lines() {
        let Some(rest) = l.strip_prefix("content ") else { continue };
        if let Ok(at) = std::env::var("TESSERA_DRY_FLOW_AT")
            && !rest.split_whitespace().any(|t| t.strip_prefix("at=") == Some(at.as_str()))
        {
            continue;
        }
        let mut it = rest.split_whitespace();
        let Some(name) = it.next() else { continue };
        let Some(idx) = name.rsplit('-').next().and_then(|h| u32::from_str_radix(h, 16).ok()) else { continue };
        let (mut diff, mut distinct) = (1.0, 2);
        for t in it {
            if let Some(v) = t.strip_prefix("diff=") {
                diff = v.parse().unwrap_or(1.0);
            }
            if let Some(v) = t.strip_prefix("distinct=") {
                distinct = v.parse().unwrap_or(2);
            }
        }
        m.insert(idx, Content { diff, distinct });
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_rgba32f_selection_and_prior_frames() {
        assert!(!Flow::default().active());
        let mut flow = Flow { frame: 1, on: true, ..Default::default() };
        assert!(!flow.active());
        flow.small_rgba32f = true;
        assert!(flow.active());

        let texture = Acc {
            tgt: Tgt::Tex {
                id: Tid::Res(ObjectId(1)),
                c: crate::objects::resource_from_words(0, &[3, 0, 0, 0, 5, 0, 1, 0x10001, 2, 1, 0, 0, 1, 0]),
            },
            how: "render target",
        };
        let writer = Node { frame: 1, writes: vec![texture.clone()], ..Default::default() };
        let copy = Node { frame: 2, label: "copy texture to buffer".into(), reads: vec![texture], ..Default::default() };
        assert!(writer.touches_small_rgba32f());
        assert!(copy.touches_small_rgba32f());
        assert!(!Node { label: "draw".into(), ..copy.clone() }.touches_small_rgba32f());
        assert_eq!(writer_time(&copy, Some(&writer)), "earlier frame");
        assert_eq!(writer_time(&copy, Some(&Node { frame: 2, ..Default::default() })), "earlier in same frame");
        assert_eq!(writer_time(&copy, None), "no prior recorded writer");
    }
}
