//! The host descriptor buffer and the mirror of the title's descriptor heaps (architecture section 6.4,
//! decision D8, first version).
//!
//! Each shader-visible view heap of the trace gets one host buffer of `count * stride` bytes, laid out as
//! `layout.rs` of `tessera-shaders` defines: slot `i` of the console heap is host slot `i`, `stride`
//! bytes from the start (64 on this driver), and the same bytes are read through every set of the layout
//! that the slot's type allows. After the heap's page data has been applied, [`DescriptorMirror::sync`]
//! compares the first 12 bytes of every console slot with the copy it took last time and rewrites the
//! host descriptor of each slot that differs. Sampler heaps are mirrored the same way into the sampler
//! descriptor buffer.
//!
//! The 12 bytes are VIctory's view record (`docs/trace-format.md` section 9): an entry of the view table,
//! a constant buffer view held whole, or a view of placed memory.
//!
//! # What the description words mean (read in VIctory's `descriptor.rs` and `descriptor/host.rs`, and
//! checked against the first real trace: `docs/research/07-first-real-trace.md`)
//!
//! A shader or unordered access view carries 10 words that are the host's `D3D12_*_VIEW_DESC` struct as
//! laid out in memory, with the format in the console's numbering (the same numbers as DXGI):
//!
//! | | words |
//! |---|---|
//! | SRV, all | 0 format, 1 dimension (1 buffer, 2 1D, 3 1D array, 4 2D, 5 2D array, 6 2D MS, 7 2D MS array, 8 3D, 9 cube, 10 cube array, 11 acceleration structure), 2 component mapping (0x1688 is the default), 3 padding |
//! | SRV buffer | 4 and 5 first element (u64), 6 element count, 7 structure stride, 8 flags (bit 0 raw) |
//! | SRV 2D | 4 most detailed mip, 5 mip levels (0xffffffff: all), 6 plane, 7 min LOD clamp (f32) |
//! | SRV 2D array | 4 most detailed mip, 5 mip levels, 6 first slice, 7 array size, 8 plane, 9 min LOD clamp |
//! | SRV 3D, cube | 4 most detailed mip, 5 mip levels; cube array also 6 first face, 7 cube count |
//! | UAV, all | 0 format, 1 dimension (1 buffer, 2 1D, 3 1D array, 4 2D, 5 2D array, 8 3D), then the union at word 2 |
//! | UAV buffer | 2 and 3 first element, 4 count, 5 stride, 6 and 7 counter offset (u64), 8 flags (bit 0 raw) |
//! | UAV 2D | 2 mip slice, 3 plane; 2D array: 2 mip slice, 3 first slice, 4 array size, 5 plane; 3D: 2 mip slice, 3 first depth slice, 4 depth size |
//!
//! A view of placed memory ([`ViewRecord::Placed`]) has the same 10 words from the shape (`rest` words 0
//! to 9) and the address in the place of view words 10 and 11. A buffer view's first element is counted
//! from that address.
//!
//! // shortcut: render target and depth views use mip 0 and array slice 0 (see `lists.rs`); a shader view
//! of a plane other than 0 is read as plane 0; component mappings other than the default are ignored;
//! min LOD clamps are ignored; multisampled and acceleration-structure views leave the slot empty.

use crate::RenderError;
use crate::device::{HostBuf, RenderDevice, VkLayout};
use crate::objects::{ImageObj, Objects, ViewDef, ViewKey, bytes_per_pixel, has_stencil, vk_format, vk_format_for};
use crate::stats::{DescriptorStats, thread_cpu_ns};
use crate::textures::Uploader;
use crate::world::World;
use ash::vk;
use crate::reach::Reach;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use tessera_proto::create::CreateDescriptorHeap;
use tessera_proto::pack::Words32;
use tessera_proto::views::{PlacedView, ViewRecord, view_kind};
use tessera_proto::{ObjectId, PAGE_SIZE};
use tessera_shaders::Layout;
use victory_shader::emit::{MEMORY_FAULTS, MEMORY_PAGES, SLOT_STRIDES_BYTES, SLOT_STRIDES_COUNT, VIEW_ADDRESSES, VIEW_INTEGER, VIEW_SIGNED};

/// A UAV range larger than this is not given pool pages for its data-less parts.
const MATERIALIZE_CAP: u64 = 128 << 20;

/// The host side of one console descriptor heap.
pub struct HeapMirror {
    /// Title address of slot 0.
    pub start: u64,
    /// Slots.
    pub count: u32,
    /// Console bytes per slot.
    pub slot_bytes: u32,
    /// The descriptor buffer: slots, then the system set.
    pub host: HostBuf,
    /// Offset of the system set in `host`.
    pub system_offset: u64,
    /// The three buffers the system set points at.
    pub system: SystemBufs,
    shadow: Vec<[u32; 3]>,
    /// Per 64 KiB part of the heap's memory: `World::slot_stamp` when the shadow was last compared with it (`u64::MAX`: never,
    /// or the part cannot be stamped). Equal to the stamp now means the compared bytes cannot have changed.
    stamps: Vec<u64>,
    /// Texture slots whose descriptor was not written because no executed draw reaches them yet (`reach.rs`).
    deferred: BTreeMap<usize, [u32; 3]>,
    /// Null descriptors left by a failed write, retained across syncs for the draw log.
    drawlog_errors: BTreeMap<usize, String>,
    /// What `TESSERA_DESC_READ=check` remembers between syncs (`descread.rs`).
    check: crate::descread::ReachCheck,
}

/// `TESSERA_DESC_COMPARE_SKIP=0` compares every part of a heap at every sync (the behaviour before live run 8).
fn compare_skip() -> bool {
    static C: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *C.get_or_init(|| std::env::var("TESSERA_DESC_COMPARE_SKIP").map_or(true, |v| v != "0"))
}

/// The reserved views of the translator (`docs/research/10`): three host buffers per view heap, described in the
/// heap's system set (set 9, bindings 0, 1, 2).
///
/// - `strides` is `t255` (`victory_shader::emit::SLOT_STRIDES`): [`SLOT_STRIDES_COUNT`] dwords, dword `i` the bytes per
///   element of the buffer view in heap slot `i` (structured: its stride; raw: 1; typed: the format's; bits 31 and 30
///   for integer and signed typed formats), then from byte [`VIEW_ADDRESSES`] two dwords per slot, the title address
///   of the view. Written by [`DescriptorMirror::sync`] for every slot it rewrites. Rules taken from VIctory
///   `descriptor/host.rs` (`view_stride`, `view_kind`, `write_view_address`).
/// - `memory` is `t254`, the directory of title memory by address: [`MEMORY_PAGES`] entries of two dwords. All zero:
///   "no host copy of any page". NOT implemented beyond that (see `docs/research/10`).
/// - `faults` is `u253`: [`MEMORY_FAULTS`] dwords the shaders write page numbers to.
pub struct SystemBufs {
    /// `t255`.
    pub strides: HostBuf,
    /// `t254`.
    pub memory: HostBuf,
    /// `u253`.
    pub faults: HostBuf,
}

impl SystemBufs {
    /// The title address recorded for view heap slot `slot` (0 when none).
    pub fn view_address(&self, slot: u64) -> u64 {
        if slot >= u64::from(SLOT_STRIDES_COUNT) {
            return 0;
        }
        let b = self.strides.bytes();
        let at = VIEW_ADDRESSES as usize + 8 * slot as usize;
        u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or([0; 8]))
    }
}

/// A mirrored sampler heap.
pub struct SamplerMirror {
    /// Title address of slot 0.
    pub start: u64,
    /// Slots.
    pub count: u32,
    /// Console bytes per slot.
    pub slot_bytes: u32,
    shadow: Vec<[u32; 3]>,
    /// Every slot got the default sampler once (see `sync_samplers`).
    defaulted: bool,
}

/// The mirror of every heap and the sampler buffer.
pub struct DescriptorMirror {
    heaps: crate::fasthash::FastMap<ObjectId, HeapMirror>,
    sampler_heaps: crate::fasthash::FastMap<ObjectId, SamplerMirror>,
    /// The sampler descriptor buffer.
    pub samplers: HostBuf,
    layout: Arc<VkLayout>,
    sampler_cache: RefCell<HashMap<Vec<u32>, vk::Sampler>>,
    /// Host memory the textures reached by draws take, against the budget.
    pub tex: TexBudget,
}

/// The text of the error that defers a texture slot.
const DEFERRED: &str = "texture slot not reached by an executed draw yet (deferred)";

/// The budget for the host images of textures (`docs/research/12` section 4). Past it a texture's slot stays a null
/// descriptor and is counted; render and depth targets are not charged (they exist whatever the draws sample).
pub struct TexBudget {
    /// Bytes the budget allows (`TESSERA_TEXTURE_BUDGET_GIB`, default 6).
    pub limit: u64,
    /// Bytes charged.
    pub used: Cell<u64>,
    /// Textures charged.
    pub made: Cell<u64>,
    /// Bytes the slots that no shader names itself may charge in all (`TESSERA_BUDGET_SOFT_FRACTION` of the limit, default 0.5;
    /// `TESSERA_BUDGET_TWO_TIER=0` makes it the limit). The rest is kept for the slots a shader names (`docs/research/26`).
    pub soft: u64,
    /// Textures refused for the budget.
    pub over: Cell<u64>,
    /// Bytes the refused textures would have taken.
    pub over_bytes: Cell<u64>,
    charged: RefCell<HashSet<(u64, u32, u64, u32)>>,
    refused: RefCell<HashSet<(u64, u32, u64, u32)>>,
}

impl TexBudget {
    fn new() -> TexBudget {
        let gib = std::env::var("TESSERA_TEXTURE_BUDGET_GIB").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(6.0);
        let limit = (gib * (1u64 << 30) as f64) as u64;
        let two = std::env::var("TESSERA_BUDGET_TWO_TIER").map_or(true, |v| v != "0");
        let frac = std::env::var("TESSERA_BUDGET_SOFT_FRACTION").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.5).clamp(0.0, 1.0);
        let soft = if two { (limit as f64 * frac) as u64 } else { limit };
        TexBudget { limit, soft, used: Cell::new(0), made: Cell::new(0), over: Cell::new(0), over_bytes: Cell::new(0), charged: RefCell::default(), refused: RefCell::default() }
    }

    /// Charges the host image of texture `c` once; `Some(reason)` when the budget refuses it.
    fn charge(&self, c: &tessera_proto::create::CreateResource, exact: bool) -> Option<String> {
        if c.flags & 3 != 0 {
            return None;
        }
        let key = (c.address, c.format, c.width, c.height);
        if self.charged.borrow().contains(&key) {
            return None;
        }
        let est = crate::reach::host_bytes(c).unwrap_or(0);
        if !exact && self.soft < self.limit && self.used.get() + est > self.soft && self.used.get() + est <= self.limit {
            // Over the share kept for slots a shader names: left for later, when a shader names it (the slot is deferred, not refused).
            return Some(DEFERRED.to_string());
        }
        if self.used.get() + est > self.limit {
            if self.refused.borrow_mut().insert(key) {
                self.over.set(self.over.get() + 1);
                self.over_bytes.set(self.over_bytes.get() + est);
            }
            return Some(format!("texture over the budget of {} bytes (TESSERA_TEXTURE_BUDGET_GIB): the slot stays a null descriptor", self.limit));
        }
        self.charged.borrow_mut().insert(key);
        self.used.set(self.used.get() + est);
        self.made.set(self.made.get() + 1);
        None
    }
}

use std::sync::Arc;

impl DescriptorMirror {
    /// A mirror for heaps laid out as `layout`.
    pub fn new(dev: &RenderDevice, layout: Arc<VkLayout>) -> Result<DescriptorMirror, RenderError> {
        let samplers = dev.host_buffer(layout.sampler_bytes.max(4096), vk::BufferUsageFlags::SAMPLER_DESCRIPTOR_BUFFER_EXT)?;
        samplers.bytes_mut_unchecked().fill(0);
        Ok(DescriptorMirror { heaps: Default::default(), sampler_heaps: Default::default(), samplers, layout, sampler_cache: RefCell::new(HashMap::new()), tex: TexBudget::new() })
    }

    /// The mirror of heap `id`, made on first use.
    pub fn heap(&mut self, dev: &RenderDevice, id: ObjectId, d: &CreateDescriptorHeap) -> Result<&mut HeapMirror, RenderError> {
        if !self.heaps.contains_key(&id) {
            // The host buffer covers every slot of the title's heap. A heap longer than the layout's arrays
            // cannot be mirrored: refuse it by name, so no slot is ever skipped or read past the buffer.
            if d.count > self.layout.heap_count {
                return Err(RenderError::Device(format!(
                    "descriptor heap {id:?} has {} slots and the set layouts hold {} (RenderDevice::set_heap_slots must be called with the largest heap before the first layout)",
                    d.count, self.layout.heap_count
                )));
            }
            // The buffer spans the whole set layout (`heap_count` slots), not only this heap's `count`: a
            // descriptor set bound at offset 0 must lie inside the buffer it is bound from.
            let slots_bytes = u64::from(self.layout.heap_count) * self.layout.stride;
            let system_offset = slots_bytes.next_multiple_of(4096);
            let host = dev.host_buffer(system_offset + self.layout.system_bytes.next_multiple_of(4096), vk::BufferUsageFlags::RESOURCE_DESCRIPTOR_BUFFER_EXT)?;
            host.bytes_mut_unchecked().fill(0);
            // The system set: three real storage buffers (never a null descriptor), zero filled.
            let usage = vk::BufferUsageFlags::STORAGE_BUFFER;
            let system = SystemBufs {
                strides: dev.host_buffer(u64::from(SLOT_STRIDES_BYTES), usage)?,
                memory: dev.host_buffer(u64::from(MEMORY_PAGES) * 8, usage)?,
                faults: dev.host_buffer(u64::from(MEMORY_FAULTS) * 4, usage)?,
            };
            for b in [&system.strides, &system.memory, &system.faults] {
                b.bytes_mut_unchecked().fill(0);
            }
            let size = dev.sizes.storage_buffer;
            for (i, b) in [&system.strides, &system.memory, &system.faults].into_iter().enumerate() {
                let at = (system_offset + self.layout.system_offsets[i]) as usize;
                let info = vk::DescriptorAddressInfoEXT::default().address(b.address).range(b.size).format(vk::Format::UNDEFINED);
                let get = vk::DescriptorGetInfoEXT::default().ty(vk::DescriptorType::STORAGE_BUFFER).data(vk::DescriptorDataEXT { p_storage_buffer: &info });
                // SAFETY: the system set lies inside `host` (its size is computed above from the set layout) and `size` is the descriptor size.
                unsafe { dev.db.get_descriptor(&get, &mut host.bytes_mut_unchecked()[at..at + size]) };
            }
            self.heaps.insert(id, HeapMirror { start: d.start, count: d.count, slot_bytes: d.slot_bytes.max(12), host, system_offset, system, shadow: vec![[0; 3]; d.count as usize], stamps: vec![u64::MAX; (u64::from(d.count) * u64::from(d.slot_bytes.max(12))).div_ceil(crate::world::PAGE) as usize + 1], deferred: BTreeMap::new(), drawlog_errors: BTreeMap::new(), check: Default::default() });
        }
        Ok(self.heaps.get_mut(&id).expect("just inserted"))
    }

    /// The mirror of sampler heap `id`, made on first use.
    pub fn sampler_heap(&mut self, id: ObjectId, d: &CreateDescriptorHeap) -> &mut SamplerMirror {
        self.sampler_heaps.entry(id).or_insert_with(|| SamplerMirror { start: d.start, count: d.count, slot_bytes: d.slot_bytes.max(12), shadow: vec![[0; 3]; d.count as usize], defaulted: false })
    }

    /// The mirror of heap `id`, if it has been made.
    pub fn get(&self, id: ObjectId) -> Option<&HeapMirror> {
        self.heaps.get(&id)
    }

    /// Start and slot count of the sampler heap `id`, if mirrored.
    pub fn sampler_extent(&self, id: ObjectId) -> Option<(u64, u32, u32)> {
        self.sampler_heaps.get(&id).map(|s| (s.start, s.count, s.slot_bytes))
    }

    /// Compares and rewrites the view heap `id`.
    /// `reach` says which slots executed draws can reach; `fresh` are the ranges of this heap reached since the last sync;
    /// `sub` is the reach of this submission alone, settled (`TESSERA_DESC_READ`, `descread.rs`, decides whether it bounds the read).
    #[allow(clippy::too_many_arguments)]
    pub fn sync(&mut self, dev: &RenderDevice, world: &World, objects: &Objects, uploader: &mut Uploader, id: ObjectId, d: &CreateDescriptorHeap, reach: &Reach, sub: &crate::reachstat::SubReach, fresh: &[(u32, u32)], fresh_exact: &[u32]) -> Result<DescriptorStats, RenderError> {
        let t0 = thread_cpu_ns();
        let stride = self.layout.stride as usize;
        self.heap(dev, id, d)?;
        let Self { heaps, sampler_cache, tex, .. } = self;
        let m = heaps.get_mut(&id).expect("made above");
        let mut st = DescriptorStats { heaps: 1, ..Default::default() };
        let host = m.host.bytes_mut_unchecked();
        let mut changed: Vec<(usize, [u32; 3])> = Vec::new();
        // Compare page by page straight out of the mapped pool pages; a page without bytes reads as zero.
        let (shadow, stamps, start) = (&mut m.shadow, &mut m.stamps, m.start);
        let heap_site = crate::sites::enter(crate::sites::Site::DescHeap);
        let cmp_region = crate::periodic::Region::begin(world.stage_stats().ns);
        let skip_clean = compare_skip();
        let rmode = crate::descread::mode();
        let geo = crate::reachstat::Geometry { start, count: m.count, slot_bytes: m.slot_bytes };
        let spans = crate::descread::spans(rmode, geo, sub);
        let cmp = crate::descread::compare(world, &|a| world.slot_stamp(a), geo, skip_clean, &spans, shadow, stamps, &mut changed);
        st.slots_compared += cmp.slots_compared;
        let (parts, parts_skipped) = (cmp.parts, cmp.parts_skipped);
        drop(heap_site);
        cmp_region.end(crate::periodic::M::DescCmpNs, world.stage_stats().ns);
        if rmode == crate::descread::Mode::Check {
            // `check` read everything; what `reach` would have skipped is counted from the slots found changed.
            let slots: Vec<usize> = changed.iter().map(|c| c.0).collect();
            crate::descread::account(id, &mut m.check, geo, sub, &slots, world.present_gen(), &|s| reach.contains_whole(id) || reach.contains(id, s));
        }
        crate::periodic::add(crate::periodic::M::DescParts, parts);
        crate::periodic::add(crate::periodic::M::DescPartsSkipped, parts_skipped);
        let prep_region = crate::periodic::Region::begin(world.stage_stats().ns);
        st.slots_changed += changed.len() as u64;
        let ctx = Ctx { dev, world, objects, mirror: sampler_cache, reached: Cell::new(true), exact: Cell::new(false), budget: tex, seen: RefCell::new(SyncSeen::new(ensure_dedup_enabled())) };
        // The slot's bytes before the rewrite, for the count of rewrites that changed nothing.
        let mut before: Vec<u8> = Vec::with_capacity(stride);
        // Texture slots that were deferred and are now reached are written now, with the words they had when deferred.
        let mut picked: Vec<usize> = fresh.iter().flat_map(|&(a, b)| m.deferred.range(a as usize..b as usize).map(|(k, _)| *k)).collect();
        // A deferred slot a shader now names itself is written now, whatever window reached it before.
        picked.extend(fresh_exact.iter().map(|&s| s as usize).filter(|s| m.deferred.contains_key(s)));
        picked.sort_unstable();
        picked.dedup();
        if !picked.is_empty() {
            let changed_set: HashSet<usize> = changed.iter().map(|c| c.0).collect();
            for slot in picked {
                if !changed_set.contains(&slot)
                    && let Some(w) = m.deferred.get(&slot)
                {
                    changed.push((slot, *w));
                }
            }
        }
        // Pass 0: the slots that changed or were reached now, by the windows of bound tables. Pass 1, when a shader names the whole
        // resource heap: every slot still deferred, after the others, so the texture budget goes to the windowed ones first.
        // The slots a shader names itself come first, so the budget goes to them before the margin's slots (stable: slot order inside each group).
        // One lookup a slot; the order is that of a stable sort by "not exact" (exact slots first, each group in slot order).
        let (mut ordered, rest): (Vec<_>, Vec<_>) = changed.drain(..).partition(|(s, _)| reach.contains_exact(id, *s as u32));
        ordered.extend(rest);
        let mut first_pass = Some(ordered);
        prep_region.end(crate::periodic::M::DescPrepNs, world.stage_stats().ns);
        let write_region = crate::periodic::Region::begin(world.stage_stats().ns);
        let drawlog = crate::drawlog::enabled();
        for pass in 0..2 {
            let todo: Vec<(usize, [u32; 3])> = if pass == 0 {
                first_pass.take().unwrap_or_default()
            } else if reach.contains_whole(id) {
                m.deferred.iter().map(|(k, w)| (*k, *w)).collect()
            } else {
                break;
            };
        if !todo.is_empty() { crate::submit::settle_before_hazard(crate::periodic::SettleSite::Descriptors)?; }
        for (slot, words) in todo {
            ctx.reached.set(pass == 1 || reach.contains(id, slot as u32));
            ctx.exact.set(reach.contains_exact(id, slot as u32));
            if slot >= m.count as usize || (slot + 1) * stride > host.len() {
                return Err(RenderError::Device(format!(
                    "descriptor heap {id:?}: slot {slot} lies outside the host buffer (heap count {}, buffer {} bytes, stride {stride})",
                    m.count,
                    host.len()
                )));
            }
            let dst = &mut host[slot * stride..(slot + 1) * stride];
            before.clear();
            // The host descriptor buffer is read back only with the counters on: on RADV it is memory type 2, which a CPU
            // read reaches uncached.
            if desc_counters_enabled() {
                before.extend_from_slice(dst);
            }
            dst.fill(0);
            let (stride_word, address) = ViewRecord::decode(words).map_or((0, 0), |r| table_entry(objects, r));
            if slot < SLOT_STRIDES_COUNT as usize {
                let t = m.system.strides.bytes_mut_unchecked();
                t[4 * slot..4 * slot + 4].copy_from_slice(&stride_word.to_le_bytes());
                let at = VIEW_ADDRESSES as usize + 8 * slot;
                t[at..at + 8].copy_from_slice(&address.to_le_bytes());
            }
            if drawlog {
                m.drawlog_errors.remove(&slot);
            }
            match ViewRecord::decode(words) {
                None => {
                    m.deferred.remove(&slot);
                    st.slots_cleared += 1;
                    if words != [0; 3] {
                        // research/13 section 2: the title's allocator links free slots (word 0 is the next free slot or
                        // 0xffffffff), and from slot 163,840 the heap's memory also holds buffer data. Neither is a
                        // descriptor: the slot stays a null descriptor (zero bytes in the host buffer) and the title's
                        // memory is only read, never written.
                        if words[0] == u32::MAX || (slot < 163_840 && words[0] as usize <= m.count as usize) {
                            st.note("slot is a free-list link (null descriptor)");
                        } else {
                            st.note("slot holds buffer data, not a descriptor (null descriptor)");
                        }
                    }
                }
                Some(rec) => match write_descriptor(&ctx, uploader, rec, dst, &mut st) {
                    Ok(()) => {
                        if !before.is_empty() && dst[..] == before[..] {
                            crate::periodic::add(crate::periodic::M::DescSame, 1);
                        }
                        st.records_rewritten += 1;
                        m.deferred.remove(&slot);
                    }
                    Err(why) if why == DEFERRED => {
                        m.deferred.insert(slot, words);
                        st.note(DEFERRED);
                    }
                    Err(why) => {
                        m.deferred.remove(&slot);
                        st.records_unsupported += 1;
                        st.note(&why);
                        if drawlog {
                            m.drawlog_errors.insert(slot, why);
                        }
                    }
                },
            }
        }
        }
        write_region.end(crate::periodic::M::DescWriteNs, world.stage_stats().ns);
        {
            let seen = ctx.seen.borrow();
            crate::periodic::add(crate::periodic::M::EnsurePairs, seen.pairs.len() as u64);
            crate::periodic::add(crate::periodic::M::DescKeys, seen.keys.len() as u64);
        }
        st.ns = thread_cpu_ns() - t0;
        Ok(st)
    }

    /// Describes the slot after sync, including failures from an earlier sync of the same words.
    pub(crate) fn drawlog_slot(&self, objects: &Objects, heap: ObjectId, slot: u32) -> String {
        let Some(mirror) = self.get(heap) else { return "heap has no mirror".into() };
        let index = slot as usize;
        let Some(words) = mirror.shadow.get(index) else { return "slot outside heap".into() };
        let Some(record) = ViewRecord::decode(*words) else { return "null (no view record)".into() };
        let view = drawlog_view(objects, record);
        if mirror.deferred.contains_key(&index) {
            format!("{view}, null (deferred)")
        } else if let Some(reason) = mirror.drawlog_errors.get(&index) {
            format!("{view}, null ({reason})")
        } else {
            format!("{view}, written")
        }
    }

    /// Examples from the unresolved slots currently mirrored, including unchanged slots.
    pub(crate) fn drawlog_unresolved(&self, heap: ObjectId) -> String {
        let Some(mirror) = self.get(heap) else { return String::new() };
        let deferred: Vec<_> = mirror.deferred.keys().take(16).collect();
        let kind5: Vec<_> = mirror.drawlog_errors.iter().filter(|(_, why)| why.as_str() == "view kind 5").map(|(slot, _)| slot).take(16).collect();
        format!("; deferred slots ({} total, first 16) {deferred:?}; unsupported kind 5 slots (first 16) {kind5:?}", mirror.deferred.len())
    }

    /// Compares and rewrites the sampler heap `id` into the sampler descriptor buffer.
    pub fn sync_samplers(&mut self, dev: &RenderDevice, world: &World, objects: &Objects, id: ObjectId, d: &CreateDescriptorHeap) -> Result<DescriptorStats, RenderError> {
        let t0 = thread_cpu_ns();
        let ssize = dev.sizes.sampler.max(1);
        self.sampler_heap(id, d);
        let Self { sampler_heaps, sampler_cache, samplers, tex, .. } = self;
        let m = sampler_heaps.get_mut(&id).expect("made above");
        let mut st = DescriptorStats { heaps: 1, ..Default::default() };
        let slot_bytes = m.slot_bytes as usize;
        let total = u64::from(m.count) * slot_bytes as u64;
        let mut changed: Vec<(usize, [u32; 3])> = Vec::new();
        let zero = [0u8; 12];
        let start = m.start;
        let shadow = &mut m.shadow;
        let heap_site = crate::sites::enter(crate::sites::Site::SamplerHeap);
        world.for_each_part(start, total, |off, len, bytes| {
            let first = (off as usize).div_ceil(slot_bytes);
            let last = (off as usize + len as usize) / slot_bytes;
            for slot in first..last {
                let words = match bytes {
                    Some(b) => read_words(&b[slot * slot_bytes - off as usize..]),
                    None => read_words(&zero),
                };
                st.slots_compared += 1;
                if shadow[slot] != words {
                    shadow[slot] = words;
                    changed.push((slot, words));
                }
            }
        });
        drop(heap_site);
        st.slots_changed += changed.len() as u64;
        if !m.defaulted || !changed.is_empty() { crate::submit::settle_before_hazard(crate::periodic::SettleSite::Descriptors)?; }
        let host = samplers.bytes_mut_unchecked();
        let ctx = Ctx { dev, world, objects, mirror: sampler_cache, reached: Cell::new(true), exact: Cell::new(false), budget: tex, seen: Default::default() };
        // shortcut: the trace's sampler heap memory holds no view record in any slot (measured by `docs/research/10`: 0 of 128
        // slots have a non-zero byte, in all three frames), so which sampler a slot means is not recorded. Every slot of a sampler
        // heap starts as one default sampler (linear filter, linear mip, repeat, no anisotropy) instead of a zero descriptor;
        // a slot that does hold a record replaces it. What breaks: every sampled texture is read with this one sampler.
        if !m.defaulted {
            m.defaulted = true;
            let n = (m.count as usize).min(Layout::SAMPLER_DESCRIPTORS as usize);
            for slot in 0..n {
                if (slot + 1) * ssize > host.len() {
                    break;
                }
                if ctx.default_sampler(&mut host[slot * ssize..(slot + 1) * ssize]).is_err() {
                    break;
                }
            }
            st.note("sampler heap slots start as the default sampler (shortcut)");
        }
        for (slot, words) in changed {
            if (slot + 1) * ssize > host.len() || slot >= Layout::SAMPLER_DESCRIPTORS as usize {
                return Err(RenderError::Device(format!(
                    "sampler heap {id:?}: slot {slot} lies outside the host sampler buffer (heap count {}, {} bytes, sampler descriptor {ssize} bytes, layout array {})",
                    m.count,
                    host.len(),
                    Layout::SAMPLER_DESCRIPTORS
                )));
            }
            let dst = &mut host[slot * ssize..(slot + 1) * ssize];
            dst.fill(0);
            let Some(rec) = ViewRecord::decode(words) else {
                st.slots_cleared += 1;
                // A slot that held a record and now holds none goes back to the default sampler; an empty slot of a heap that
                // never had one already has it.
                if words != [0; 3] {
                    st.note("sampler slot holds bytes that are not a view record");
                }
                let _ = ctx.default_sampler(dst);
                continue;
            };
            let ViewRecord::Entry { index, generation } = rec else {
                st.records_unsupported += 1;
                st.note("sampler slot holds a view of memory");
                continue;
            };
            let Some(v) = objects.view(index, generation) else {
                st.records_unsupported += 1;
                st.note("sampler entry is missing or stale");
                continue;
            };
            match ctx.sampler_descriptor(v, dst) {
                Ok(()) => st.records_rewritten += 1,
                Err(why) => {
                    st.records_unsupported += 1;
                    st.note(&why);
                }
            }
        }
        st.ns = thread_cpu_ns() - t0;
        Ok(st)
    }
}

/// Both heap encodings name the same kind of placed view.
fn placed_view(objects: &Objects, rec: ViewRecord, indexed: bool) -> Option<PlacedView> {
    match rec {
        ViewRecord::Placed { shape, address } => {
            Some(PlacedView::from_shape(objects.shapes.get(&shape)?, address))
        }
        ViewRecord::Entry { index, generation } if indexed => {
            let view = objects.view(index, generation)?;
            if view.kind != view_kind::PLACED || !view.has_desc {
                return None;
            }
            PlacedView::decode(Words32::Typed(&view.desc))
        }
        _ => None,
    }
}

pub(crate) fn indexed_placed_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TESSERA_INDEXED_PLACED_VIEWS").is_none_or(|v| v != "0"))
}

#[cfg(test)]
mod placed_tests {
    use super::*;
    use tessera_proto::views::DefineShape;

    #[test]
    fn indexed_and_compact_placed_views_resolve_identically() {
        let mut objects = Objects::default();
        let mut resource = [0; 14];
        resource[0] = 1;
        resource[4] = 4096;
        let mut rest = [0; 14];
        rest[1] = 1;
        rest[4] = 2;
        rest[7] = 16;
        let shape = DefineShape { shape: 3, unordered: 0, resource_desc: resource, rest };
        objects.shapes.insert(3, shape);
        let address = 0x1_0000_2000;
        let expected = PlacedView::from_shape(&shape, address);
        objects.define_view(7, ViewDef {
            generation: 9, kind: view_kind::PLACED, resource: ObjectId::NULL,
            counter: ObjectId::NULL, desc: expected.encode().into(), has_desc: true,
        });
        let compact = ViewRecord::Placed { shape: 3, address };
        let indexed = ViewRecord::Entry { index: 7, generation: 9 };
        assert_eq!(placed_view(&objects, compact, false), Some(expected));
        assert_eq!(placed_view(&objects, indexed, true), Some(expected));
        assert_eq!(placed_view(&objects, indexed, false), None);
        let stale = ViewRecord::Entry { index: 7, generation: 8 };
        assert_eq!(placed_view(&objects, stale, true), None);
        assert_eq!(table_entry(&objects, compact), (16, address + 32));
        if indexed_placed_enabled() {
            assert_eq!(table_entry(&objects, indexed), (16, address + 32));
        }
    }
}

/// What the `t255` table holds for a slot with record `rec`: the stride word and the title address of its buffer view
/// (or of its acceleration structure). Mirrors VIctory `descriptor/host.rs` `view_stride`, `view_kind`, `view_address`.
// shortcut: a constant buffer view and a texture have stride 0 and address 0, as in VIctory.
fn table_entry(objects: &Objects, rec: ViewRecord) -> (u32, u64) {
    let buffer = |unordered: bool, w: &[u32; 10], base: u64| -> (u32, u64) {
        if w[1] != 1 {
            return (0, 0);
        }
        let (first, stride, flags) = if unordered { (u64::from(w[2]) | u64::from(w[3]) << 32, w[5], w[8]) } else { (u64::from(w[4]) | u64::from(w[5]) << 32, w[7], w[8]) };
        let raw = flags & 1 != 0;
        let fmt = vk_format(w[0]);
        let typed = stride == 0 && !raw;
        let (word, elem) = if stride > 0 {
            (stride, u64::from(stride))
        } else if raw {
            (1, 4)
        } else {
            let e = fmt.map_or(0, typed_element_bytes);
            (e, u64::from(e))
        };
        let kind = if typed {
            match w[0] {
                3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => VIEW_INTEGER,
                4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => VIEW_INTEGER | VIEW_SIGNED,
                _ => 0,
            }
        } else {
            0
        };
        (word | kind, base + first.saturating_mul(elem))
    };
    if let Some(view) = placed_view(objects, rec, indexed_placed_enabled())
        && view.resource[0] == 1
    {
        return buffer(view.unordered, view.prefix(), view.address());
    }
    match rec {
        ViewRecord::Constant { .. } => (0, 0),
        ViewRecord::Entry { index, generation } => {
            let Some(v) = objects.view(index, generation) else { return (0, 0) };
            if !matches!(v.kind, view_kind::SHADER | view_kind::UNORDERED) {
                return (0, 0);
            }
            if v.resource.is_null() {
                // An acceleration structure: its view holds the address.
                return if v.kind == view_kind::SHADER && v.has_desc && v.desc.len() >= 6 && v.desc[1] == 11 { (0, u64::from(v.desc[4]) | u64::from(v.desc[5]) << 32) } else { (0, 0) };
            }
            let Some(res) = objects.resource(v.resource) else { return (0, 0) };
            if res.desc.dimension != 1 {
                return (0, 0);
            }
            let mut w = [0u32; 10];
            if v.has_desc && v.desc.len() >= 10 {
                w.copy_from_slice(&v.desc[..10]);
            } else {
                w[1] = 1;
                w[8] = 1;
            }
            if w[1] == 0 {
                w[1] = 1;
            }
            buffer(v.kind == view_kind::UNORDERED, &w, res.desc.address)
        }
        ViewRecord::Placed { .. } => (0, 0),
    }
}

/// Debugging aid for staged card runs: `TESSERA_NO_TEXTURE_VIEWS=1` leaves every texture view slot empty, so no texture
/// image is made, converted or uploaded by the descriptor sync (render and depth targets still get images when a list binds
/// them). The slot reads as zero bytes.
fn textures_off() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("TESSERA_NO_TEXTURE_VIEWS").is_some())
}

pub(crate) fn read_words(b: &[u8]) -> [u32; 3] {
    [u32::from_le_bytes([b[0], b[1], b[2], b[3]]), u32::from_le_bytes([b[4], b[5], b[6], b[7]]), u32::from_le_bytes([b[8], b[9], b[10], b[11]])]
}

pub(crate) const VIEW_RECORD_BYTES: usize = 12;

/// Resolves the title address from the descriptor bytes rather than a synchronized mirror.
pub(crate) fn record_view_address(objects: &Objects, bytes: &[u8]) -> u64 {
    bytes
        .get(..VIEW_RECORD_BYTES)
        .and_then(|record| ViewRecord::decode(read_words(record)))
        .map_or(0, |record| table_entry(objects, record).1)
}

fn drawlog_view(objects: &Objects, record: ViewRecord) -> String {
    use std::fmt::Write as _;
    match record {
        ViewRecord::Constant { address, size } => format!("constant {address:#x}+{size:#x}"),
        ViewRecord::Entry { index, generation } => {
            let key = format!("view {index}:{generation}");
            let Some(view) = objects.view(index, generation) else { return format!("{key} missing or stale") };
            let mut text = format!("{key} kind {}", view.kind);
            if let Some(placed) = placed_view(objects, record, indexed_placed_enabled()) {
                let _ = write!(text, " placed at {:#x} dimension {} view format {}",
                    placed.address(), placed.resource[0], placed.desc[0]);
            }
            if !view.resource.is_null() {
                let _ = write!(text, " resource #{:x}", view.resource.index());
                if let Some(r) = objects.resource(view.resource) {
                    let _ = write!(text, " dimension {} format {}", r.desc.dimension, r.desc.format);
                }
            }
            if matches!(view.kind, view_kind::SHADER | view_kind::UNORDERED) && view.has_desc && let Some(format) = view.desc.first() {
                let _ = write!(text, " view format {format}");
            }
            text
        }
        ViewRecord::Placed { shape, address } => {
            let text = format!("placed shape {shape} at {address:#x}");
            let Some(s) = objects.shapes.get(&shape) else { return text };
            let text = format!("{text} dimension {} view format {}", s.resource_desc[0], s.rest[0]);
            match objects.placed_alias(address, &s.resource_desc) {
                Some(id) => format!("{text} aliases resource #{:x}", id.index()),
                None => text,
            }
        }
    }
}

struct Ctx<'a> {
    dev: &'a RenderDevice,
    world: &'a World,
    objects: &'a Objects,
    mirror: &'a RefCell<HashMap<Vec<u32>, vk::Sampler>>,
    /// The slot being written is reached by an executed draw.
    reached: Cell<bool>,
    /// A shader names the slot itself (not only its window's margin or the whole heap).
    exact: Cell<bool>,
    budget: &'a TexBudget,
    /// The buffer descriptors written in this sync, for the distinct counts and the `TESSERA_DESC_ENSURE_DEDUP` switch.
    seen: RefCell<SyncSeen>,
}

/// `TESSERA_DESC_COUNTERS=1` turns on the `tessera-desc:` counters (clocks around `vkGetDescriptorEXT` and `ensure_range`,
/// distinct pairs and keys per sync, unchanged host bytes). Off by default: they put clock reads and hash inserts on every
/// descriptor write (about 7.4 million per 60 presents in the live world), which would distort the times they sit beside.
pub(crate) fn desc_counters_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("TESSERA_DESC_COUNTERS").is_ok_and(|v| v.trim() == "1"))
}

/// The switch text `TESSERA_DESC_ENSURE_DEDUP`: only `1` turns it on.
pub(crate) fn parse_ensure_dedup(text: Option<&str>) -> bool {
    text.map(str::trim) == Some("1")
}

/// `TESSERA_DESC_ENSURE_DEDUP` (read once; default off).
fn ensure_dedup_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_ensure_dedup(std::env::var("TESSERA_DESC_ENSURE_DEDUP").ok().as_deref()))
}

type Seen<K> = crate::fasthash::FastSet<K>;

/// What one descriptor sync (one heap, one submission) has written so far.
#[derive(Default)]
struct SyncSeen {
    /// Skip a repeat `ensure_range` of a pair already ensured in this sync.
    dedup: bool,
    /// (address, range) pairs passed to `ensure_range`.
    pairs: Seen<(u64, u64)>,
    /// (descriptor type, address, range, format) keys.
    keys: Seen<(i32, u64, u64, i32)>,
}

impl SyncSeen {
    fn new(dedup: bool) -> SyncSeen {
        SyncSeen { dedup, ..Default::default() }
    }

    /// Records one buffer descriptor write; true when its `ensure_range` can be skipped (dedup is on and the pair was ensured earlier in this sync).
    fn note(&mut self, ty: i32, address: u64, range: u64, format: i32) -> bool {
        self.keys.insert((ty, address, range, format));
        let first = self.pairs.insert((address, range));
        self.dedup && !first
    }
}

fn write_descriptor(ctx: &Ctx<'_>, up: &mut Uploader, rec: ViewRecord, dst: &mut [u8], st: &mut DescriptorStats) -> Result<(), String> {
    if let Some(view) = placed_view(ctx.objects, rec, indexed_placed_enabled()) {
        st.kinds[5] += 1;
        return ctx.placed_descriptor(up, view, dst);
    }
    match rec {
        ViewRecord::Constant { address, size } => {
            st.kinds[0] += 1;
            ctx.buffer_descriptor(vk::DescriptorType::UNIFORM_BUFFER, address, u64::from(size).min(65536 * 16), vk::Format::UNDEFINED, dst, false)
        }
        ViewRecord::Entry { index, generation } => {
            let v = ctx.objects.view(index, generation).ok_or_else(|| "view table entry is missing or stale".to_string())?;
            ctx.entry_descriptor(up, v, dst, st)
        }
        ViewRecord::Placed { .. } => Err("placed view names a shape the trace did not define".into()),
    }
}

impl Ctx<'_> {
    fn placed_descriptor(&self, up: &mut Uploader, view: PlacedView, dst: &mut [u8]) -> Result<(), String> {
        let address = view.address();
        let words = &view.resource;
        if words[0] == 1 {
            let len = u64::from(words[4]) | u64::from(words[5]) << 32;
            return self.buffer_view(view.unordered, view.prefix(), address, len, dst);
        }
        if textures_off() {
            return Err("texture views are off (TESSERA_NO_TEXTURE_VIEWS)".into());
        }
        if !self.reached.get() {
            return Err(DEFERRED.into());
        }
        // A placed view over memory the title wrote through a resource shares that resource's image.
        let alias = self.objects.placed_alias(address, words).or_else(|| self.objects.depth_alias(address, words));
        let c = alias.and_then(|id| self.objects.resource(id)).map_or_else(|| Objects::placed_desc(address, words), |r| r.desc);
        if let Some(why) = self.budget.charge(&c, self.exact.get()) {
            return Err(why);
        }
        let img = match alias {
            Some(id) => self.objects.image(self.dev, id).ok_or_else(|| "placed texture: the aliased resource has no image".to_string())?,
            None => self.objects.placed_image(self.dev, address, words).ok_or_else(|| "placed texture: no image could be made".to_string())?,
        };
        up.queue(self.dev, self.world, &img, &c);
        self.image_descriptor(&img, view.unordered, view.prefix(), dst)
    }

    fn buffer_descriptor(&self, ty: vk::DescriptorType, address: u64, range: u64, format: vk::Format, dst: &mut [u8], write: bool) -> Result<(), String> {
        if range == 0 {
            return Err("buffer view of zero bytes".into());
        }
        if !self.world.space.contains(address, range) {
            return Err("buffer view outside the title's mapped range".into());
        }
        let _site = crate::sites::enter(crate::sites::Site::DescBuffer);
        if write && range <= MATERIALIZE_CAP {
            let _ = self.world.materialize(address, range);
        }
        crate::periodic::add(crate::periodic::M::EnsureN, 1);
        // shortcut: with TESSERA_DESC_ENSURE_DEDUP=1 a repeat of an (address, range) pair already ensured earlier in this sync skips the
        // copy stage, `note_gpu_range` and `ensure_bound`. The pair was staged moments ago by the same replay thread, which is the only
        // writer of title memory and of the pool bindings, and `note_gpu_range` and `ensure_bound` are idempotent for the same range.
        // It would break if anything between the two calls changed what the range shows (a page remapped or title bytes rewritten
        // during the sync): the later descriptor would then point at a binding or bytes one call older than the repeat would have made.
        // The `materialize` call above is not skipped.
        let counters = desc_counters_enabled();
        if !counters && !self.seen.borrow().dedup {
            self.world.ensure_range(address, range);
        } else if self.seen.borrow_mut().note(ty.as_raw(), address, range, format.as_raw()) {
            crate::periodic::add(crate::periodic::M::EnsureSkipped, 1);
        } else if counters {
            self.world.ensure_range_timed(address, range, crate::periodic::M::EnsureRestNs);
        } else {
            self.world.ensure_range(address, range);
        }
        let info = vk::DescriptorAddressInfoEXT::default().address(self.world.gpu_address(address)).range(range).format(format);
        let size = match ty {
            vk::DescriptorType::UNIFORM_BUFFER => self.dev.sizes.uniform_buffer,
            vk::DescriptorType::STORAGE_BUFFER => self.dev.sizes.storage_buffer,
            vk::DescriptorType::UNIFORM_TEXEL_BUFFER => self.dev.sizes.uniform_texel_buffer,
            _ => self.dev.sizes.storage_texel_buffer,
        };
        if dst.len() < size {
            return Err("descriptor does not fit the host slot".into());
        }
        let data = match ty {
            vk::DescriptorType::UNIFORM_BUFFER => vk::DescriptorDataEXT { p_uniform_buffer: &info },
            vk::DescriptorType::STORAGE_BUFFER => vk::DescriptorDataEXT { p_storage_buffer: &info },
            vk::DescriptorType::UNIFORM_TEXEL_BUFFER => vk::DescriptorDataEXT { p_uniform_texel_buffer: &info },
            _ => vk::DescriptorDataEXT { p_storage_texel_buffer: &info },
        };
        let get = vk::DescriptorGetInfoEXT::default().ty(ty).data(data);
        // SAFETY: `dst` is at least the descriptor size (checked), `info` outlives the call, and the address
        // names the pool's mirror, which covers the range (checked by `contains`).
        let t = if counters { crate::stats::wall_ns() } else { 0 };
        unsafe { self.dev.db.get_descriptor(&get, &mut dst[..size]) };
        if counters {
            crate::periodic::add(crate::periodic::M::GetBufNs, crate::stats::wall_ns().saturating_sub(t));
            crate::periodic::add(crate::periodic::M::GetBufN, 1);
        }
        Ok(())
    }

    /// A buffer SRV or UAV over `[base, base + len)` described by view words `w`.
    fn buffer_view(&self, unordered: bool, w: &[u32; 10], base: u64, len: u64, dst: &mut [u8]) -> Result<(), String> {
        let (first, num, stride, flags, dim) = if unordered {
            (u64::from(w[2]) | u64::from(w[3]) << 32, u64::from(w[4]), w[5], w[8], w[1])
        } else {
            (u64::from(w[4]) | u64::from(w[5]) << 32, u64::from(w[6]), w[7], w[8], w[1])
        };
        if dim != 1 {
            return Err(format!("a buffer's view with dimension word {dim}"));
        }
        let raw = flags & 1 != 0;
        let fmt = vk_format(w[0]);
        let typed = stride == 0 && !raw;
        let elem = if stride > 0 {
            u64::from(stride)
        } else if raw {
            4
        } else {
            u64::from(typed_element_bytes(fmt.ok_or_else(|| format!("typed buffer view of format {}", w[0]))?))
        };
        let offset = first.saturating_mul(elem);
        if offset >= len.max(1) && len > 0 {
            return Err("buffer view starts past the end of its resource".into());
        }
        let range = if num == 0 { len.saturating_sub(offset) } else { (num * elem).min(len.saturating_sub(offset)) };
        if typed {
            let ty = if unordered { vk::DescriptorType::STORAGE_TEXEL_BUFFER } else { vk::DescriptorType::UNIFORM_TEXEL_BUFFER };
            self.buffer_descriptor(ty, base + offset, range, fmt.unwrap_or(vk::Format::UNDEFINED), dst, unordered)
        } else {
            self.buffer_descriptor(vk::DescriptorType::STORAGE_BUFFER, base + offset, range, vk::Format::UNDEFINED, dst, unordered)
        }
    }

    fn entry_descriptor(&self, up: &mut Uploader, v: &ViewDef, dst: &mut [u8], st: &mut DescriptorStats) -> Result<(), String> {
        match v.kind {
            view_kind::CONSTANT => {
                st.kinds[0] += 1;
                let p = &v.desc;
                if p.len() < 3 {
                    return Err("constant view without its three words".into());
                }
                self.buffer_descriptor(vk::DescriptorType::UNIFORM_BUFFER, u64::from(p[0]) | u64::from(p[1]) << 32, u64::from(p[2]).min(65536 * 16), vk::Format::UNDEFINED, dst, false)
            }
            view_kind::SHADER | view_kind::UNORDERED => {
                let unordered = v.kind == view_kind::UNORDERED;
                st.kinds[if unordered { 2 } else { 1 }] += 1;
                if v.resource.is_null() {
                    return Err(format!("a view with no resource (dimension word {})", v.desc.get(1).copied().unwrap_or(0)));
                }
                let res = self.objects.resource(v.resource).ok_or_else(|| "the view names a resource the trace never created".to_string())?;
                if res.desc.dimension == 1 {
                    let mut w = [0u32; 10];
                    if v.has_desc && v.desc.len() >= 10 {
                        w.copy_from_slice(&v.desc[..10]);
                    } else {
                        w[1] = 1;
                        w[8] = 1; // raw, whole resource
                    }
                    if w[1] == 0 {
                        w[1] = 1;
                    }
                    self.buffer_view(unordered, &w, res.desc.address, res.desc.width, dst)
                } else {
                    if textures_off() {
                        return Err("texture views are off (TESSERA_NO_TEXTURE_VIEWS)".into());
                    }
                    if !self.reached.get() {
                        return Err(DEFERRED.into());
                    }
                    if let Some(why) = self.budget.charge(&res.desc, self.exact.get()) {
                        return Err(why);
                    }
                    let img = self.objects.image(self.dev, v.resource).ok_or_else(|| "texture resource: no image could be made".to_string())?;
                    up.queue(self.dev, self.world, &img, &res.desc);
                    let mut w = [0u32; 10];
                    if v.has_desc && v.desc.len() >= 10 {
                        w.copy_from_slice(&v.desc[..10]);
                    }
                    self.image_descriptor(&img, unordered, &w, dst)
                }
            }
            view_kind::PLACED if indexed_placed_enabled() => Err("invalid indexed placed view payload".into()),
            view_kind::SAMPLER | view_kind::CONSOLE_SAMPLER => Err("a sampler in a view heap".into()),
            other => Err(format!("view kind {other}")),
        }
    }

    fn image_descriptor(&self, img: &Rc<ImageObj>, unordered: bool, w: &[u32; 10], dst: &mut [u8]) -> Result<(), String> {
        // TESSERA_DEPTH_TWIN=1: a UAV of a twinned depth image is a UAV of the twin of the plane it names, in the colour
        // format the title's shaders write (`depth_twin.rs`). Without a twin the view stays refused below.
        if let Some(t) = img.twin.as_deref() {
            if unordered {
                let (plane, format) = crate::depth_twin::uav_plane(w);
                let mut tw = *w;
                tw[0] = format;
                let made = self.image_descriptor(t.image(plane), true, &tw, dst);
                if made.is_ok() {
                    t.arm(plane);
                }
                return made;
            }
            crate::depth_twin::note_srv();
        }
        let dim = w[1];
        let layers_total = img.layers;
        // (type, base mip, mips, base layer, layers)
        let (ty, base_mip, mips, base_layer, layers) = if unordered {
            match dim {
                2 => (vk::ImageViewType::TYPE_1D, w[2], 1, 0, 1),
                3 => (vk::ImageViewType::TYPE_1D_ARRAY, w[2], 1, w[3], w[4].min(layers_total)),
                5 => (vk::ImageViewType::TYPE_2D_ARRAY, w[2], 1, w[3], w[4].min(layers_total.saturating_sub(w[3])).max(1)),
                8 => (vk::ImageViewType::TYPE_3D, w[2], 1, 0, 1),
                0 | 4 => (vk::ImageViewType::TYPE_2D, w[2], 1, 0, 1),
                d => return Err(format!("unordered access view of dimension {d}")),
            }
        } else {
            let levels = |n: u32, base: u32| if n == u32::MAX || n == 0 { img.mips.saturating_sub(base).max(1) } else { n.min(img.mips.saturating_sub(base)).max(1) };
            match dim {
                0 => (if layers_total > 1 { vk::ImageViewType::TYPE_2D_ARRAY } else { vk::ImageViewType::TYPE_2D }, 0, img.mips, 0, layers_total),
                2 => (vk::ImageViewType::TYPE_1D, w[4], levels(w[5], w[4]), 0, 1),
                3 => (vk::ImageViewType::TYPE_1D_ARRAY, w[4], levels(w[5], w[4]), w[6], w[7].min(layers_total.saturating_sub(w[6])).max(1)),
                4 => (vk::ImageViewType::TYPE_2D, w[4], levels(w[5], w[4]), 0, 1),
                5 => (vk::ImageViewType::TYPE_2D_ARRAY, w[4], levels(w[5], w[4]), w[6], w[7].min(layers_total.saturating_sub(w[6])).max(1)),
                8 => (vk::ImageViewType::TYPE_3D, w[4], levels(w[5], w[4]), 0, 1),
                9 => (vk::ImageViewType::CUBE, w[4], levels(w[5], w[4]), 0, 6),
                10 => (vk::ImageViewType::CUBE_ARRAY, w[4], levels(w[5], w[4]), w[6], (w[7] * 6).max(6)),
                d => return Err(format!("shader view of dimension {d} (multisampled or acceleration structure)")),
            }
        };
        if base_mip >= img.mips || base_layer >= layers_total.max(1) {
            return Err("view starts past the image's mips or slices".into());
        }
        let mips = mips.min(img.mips - base_mip);
        // The view format: the view's own when it is the same texel class, else the image's.
        let view_fmt = if w[0] == 0 { None } else { vk_format_for(w[0], img.is_depth) };
        let (format, aspect) = if img.is_depth {
            // A shader view of format 120 (the console's stencil plane of format 118) reads stencil when the twin is on, as 22 and 47 do;
            // the old rule read it as depth.
            let stencil_view = matches!(w[0], 22 | 47) || (w[0] == 120 && crate::depth_twin::enabled());
            (img.format, if unordered { return Err("unordered access view of a depth image".into()) } else if stencil_view && has_stencil(img.format) { vk::ImageAspectFlags::STENCIL } else { vk::ImageAspectFlags::DEPTH })
        } else {
            match view_fmt {
                Some(f) if f != img.format && compatible(f, img.format) => (f, vk::ImageAspectFlags::COLOR),
                _ => (img.format, vk::ImageAspectFlags::COLOR),
            }
        };
        let mut components = image_components(w, unordered, component_mapping_enabled());
        // shortcut: only a view that names format 65 itself is fixed; a view with format 0 on an A8 image keeps the
        // R8 identity (the image does not record its console format), and a UAV of A8 reads and writes red.
        if w[0] == 65 && !unordered && a8_swizzle_enabled() {
            components = a8_components(components);
        }
        let key = ViewKey { format, ty, base_mip, mips, base_layer, layers: layers.max(1), aspect: aspect.as_raw(), components };
        let view = img.view(self.dev, key)?;
        let (dty, size) = if unordered { (vk::DescriptorType::STORAGE_IMAGE, self.dev.sizes.storage_image) } else { (vk::DescriptorType::SAMPLED_IMAGE, self.dev.sizes.sampled_image) };
        if dst.len() < size {
            return Err("descriptor does not fit the host slot".into());
        }
        let info = vk::DescriptorImageInfo::default().image_view(view).image_layout(vk::ImageLayout::GENERAL);
        let data = if unordered { vk::DescriptorDataEXT { p_storage_image: &info } } else { vk::DescriptorDataEXT { p_sampled_image: &info } };
        let get = vk::DescriptorGetInfoEXT::default().ty(dty).data(data);
        // SAFETY: `dst` holds at least the descriptor size and `info` outlives the call.
        let counters = desc_counters_enabled();
        let t = if counters { crate::stats::wall_ns() } else { 0 };
        unsafe { self.dev.db.get_descriptor(&get, &mut dst[..size]) };
        if counters {
            crate::periodic::add(crate::periodic::M::GetImgNs, crate::stats::wall_ns().saturating_sub(t));
            crate::periodic::add(crate::periodic::M::GetImgN, 1);
        }
        Ok(())
    }

    /// Writes the default sampler (linear, linear mip, repeat, no anisotropy) into a sampler descriptor.
    fn default_sampler(&self, dst: &mut [u8]) -> Result<(), String> {
        let key = vec![u32::MAX];
        let cached = self.mirror.borrow().get(&key).copied();
        let sampler = match cached {
            Some(s) => s,
            None => {
                let ci = vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::REPEAT)
                    .address_mode_v(vk::SamplerAddressMode::REPEAT)
                    .address_mode_w(vk::SamplerAddressMode::REPEAT)
                    .max_lod(vk::LOD_CLAMP_NONE);
                // SAFETY: `ci` is valid; the sampler is never destroyed, like the others (the device frees it).
                let s = unsafe { self.dev.dev().create_sampler(&ci, None) }.map_err(|e| format!("vkCreateSampler: {e}"))?;
                self.mirror.borrow_mut().insert(key, s);
                s
            }
        };
        let size = self.dev.sizes.sampler;
        if dst.len() < size {
            return Err("sampler descriptor does not fit".into());
        }
        let get = vk::DescriptorGetInfoEXT::default().ty(vk::DescriptorType::SAMPLER).data(vk::DescriptorDataEXT { p_sampler: &sampler });
        // SAFETY: `dst` holds at least the descriptor size and `sampler` outlives the call.
        unsafe { self.dev.db.get_descriptor(&get, &mut dst[..size]) };
        Ok(())
    }

    fn sampler_descriptor(&self, v: &ViewDef, dst: &mut [u8]) -> Result<(), String> {
        let sampler = self.sampler_for(v)?;
        let size = self.dev.sizes.sampler;
        if dst.len() < size {
            return Err("sampler descriptor does not fit".into());
        }
        let get = vk::DescriptorGetInfoEXT::default().ty(vk::DescriptorType::SAMPLER).data(vk::DescriptorDataEXT { p_sampler: &sampler });
        // SAFETY: `dst` holds at least the descriptor size and `sampler` outlives the call.
        unsafe { self.dev.db.get_descriptor(&get, &mut dst[..size]) };
        Ok(())
    }

    fn sampler_for(&self, v: &ViewDef) -> Result<vk::Sampler, String> {
        let mut key = vec![v.kind];
        key.extend_from_slice(&v.desc);
        if let Some(s) = self.mirror.borrow().get(&key) {
            return Ok(*s);
        }
        let f = |i: usize| f32::from_bits(v.desc.get(i).copied().unwrap_or(0));
        let u = |i: usize| v.desc.get(i).copied().unwrap_or(0);
        // The console's description (27 words) or the host's D3D12_SAMPLER_DESC (13 words).
        type SamplerFields = (bool, bool, bool, u32, u32, [u32; 3], f32, [f32; 4]);
        let (mag, min, aniso_on, aniso, compare, address, bias, border): SamplerFields;
        let console = v.kind == view_kind::CONSOLE_SAMPLER;
        if console {
            if v.desc.len() < 21 {
                return Err("console sampler with fewer than 21 words".into());
            }
            let lin = |x: u32| x == 1 || x == 3;
            (mag, min) = (lin(u(1)), lin(u(2)));
            aniso_on = u(1) >= 2 || u(2) >= 2;
            aniso = u(13);
            compare = u(16);
            address = [u(6), u(7), u(8)];
            bias = f(11);
            border = [f(17), f(18), f(19), f(20)];
        } else {
            if v.desc.len() < 13 {
                return Err("sampler with fewer than 13 words".into());
            }
            let fl = u(0);
            (min, mag) = (fl & 0x10 != 0, fl & 0x04 != 0);
            aniso_on = fl & 0x55 == 0x55;
            aniso = u(5);
            compare = if fl & 0x80 != 0 { u(6) } else { 1 };
            address = [u(1), u(2), u(3)];
            bias = f(4);
            border = [f(7), f(8), f(9), f(10)];
        }
        let am = |m: u32| match m {
            1 => vk::SamplerAddressMode::REPEAT,
            2 => vk::SamplerAddressMode::MIRRORED_REPEAT,
            4 => vk::SamplerAddressMode::CLAMP_TO_BORDER,
            5 => vk::SamplerAddressMode::MIRROR_CLAMP_TO_EDGE,
            _ => vk::SamplerAddressMode::CLAMP_TO_EDGE,
        };
        let compares = (2..=7).contains(&compare);
        let (mip, min_l, max_l) = sampler_mip(&v.desc, console, console_point_mip_enabled());
        let border_color = match (border[0] > 0.5, border[3] > 0.5) {
            (false, false) => vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
            (false, true) => vk::BorderColor::FLOAT_OPAQUE_BLACK,
            (true, _) => vk::BorderColor::FLOAT_OPAQUE_WHITE,
        };
        let filter = |l: bool| if l { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        let ci = vk::SamplerCreateInfo::default()
            .mag_filter(filter(mag || aniso_on))
            .min_filter(filter(min || aniso_on))
            .mipmap_mode(mip)
            .address_mode_u(am(address[0]))
            .address_mode_v(am(address[1]))
            .address_mode_w(am(address[2]))
            .mip_lod_bias(if bias.is_nan() { 0.0 } else { bias.clamp(-16.0, 15.99) })
            .anisotropy_enable(aniso_on)
            .max_anisotropy(aniso.clamp(1, 16) as f32)
            .compare_enable(compares)
            .compare_op(match compare {
                2 => vk::CompareOp::LESS,
                3 => vk::CompareOp::EQUAL,
                4 => vk::CompareOp::LESS_OR_EQUAL,
                5 => vk::CompareOp::GREATER,
                6 => vk::CompareOp::NOT_EQUAL,
                7 => vk::CompareOp::GREATER_OR_EQUAL,
                _ => vk::CompareOp::ALWAYS,
            })
            .min_lod(min_l)
            .max_lod(max_l)
            .border_color(border_color);
        // SAFETY: `ci` is valid; samplers are destroyed with the mirror's device (the replay process ends).
        // shortcut: samplers are never destroyed (a trace defines a few hundred); the device frees them.
        let s = unsafe { self.dev.dev().create_sampler(&ci, None) }.map_err(|e| format!("vkCreateSampler: {e}"))?;
        self.mirror.borrow_mut().insert(key, s);
        Ok(s)
    }
}

fn console_point_mip_enabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*OFF.get_or_init(|| std::env::var_os("TESSERA_CONSOLE_POINT_MIP").is_some_and(|v| v == "0"))
}

fn sampler_mip(words: &[u32], console: bool, point_mip: bool) -> (vk::SamplerMipmapMode, f32, f32) {
    // Word 3 selects the console mip filter. Linear filtering and enabled point selection use the LOD range.
    let (linear, use_range, min_bits, max_bits) = if console {
        let filter = words[3];
        (filter == 2, filter == 2 || (filter == 1 && point_mip), words[9], words[10])
    } else {
        (words[0] & 1 != 0, true, words[11], words[12])
    };
    let finite_lod = |bits, fallback| {
        let value = f32::from_bits(bits);
        if value.is_nan() { fallback } else { value.clamp(-1000.0, 1000.0) }
    };
    let min = finite_lod(min_bits, 0.0);
    let max = if use_range { finite_lod(max_bits, min).max(min) } else { min };
    let mode = if linear { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST };
    (mode, min, max)
}

#[cfg(test)]
mod sampler_mip_tests {
    use super::*;
    use tessera_proto::{
        calls::Call,
        pack::{ArgWriter, Words32},
        views::DefineView,
    };
    use vk::SamplerMipmapMode as Mip;

    #[test]
    fn console_sampler_reads_mip_and_lod_from_the_wire() {
        let mut description = [0u32; 27];
        description[2..5].copy_from_slice(&[3, u32::from_le_bytes([1, 0, 0, 0]), 2]);
        description[9..11].copy_from_slice(&[1.25f32.to_bits(), 4.5f32.to_bits()]);
        let view = DefineView {
            index: 2,
            generation: 1,
            kind: view_kind::CONSOLE_SAMPLER,
            resource: ObjectId::NULL,
            counter: ObjectId::NULL,
            has_desc: 1,
            payload: Words32::Typed(&description),
        };
        let mut buf = [0; 32];
        let mut writer = ArgWriter::new(&mut buf);
        view.encode(&mut writer).unwrap();
        let len = writer.finish();
        let view = DefineView::decode(&buf[..len]).unwrap();
        let decoded: Vec<_> = view.payload.iter().collect();
        let (mip, min, max) = sampler_mip(&decoded, view.kind == view_kind::CONSOLE_SAMPLER, true);
        assert_eq!((mip.as_raw(), min, max), (Mip::NEAREST.as_raw(), 1.25, 4.5));
    }

    #[test]
    fn only_disabled_console_mip_selection_clamps_to_min_lod() {
        let mut description = [0u32; 27];
        description[9..11].copy_from_slice(&[1.0f32.to_bits(), 5.0f32.to_bits()]);
        for (filter, point_mip, expected_mode, expected_max) in [
            (0, true, Mip::NEAREST, 1.0),
            (1, true, Mip::NEAREST, 5.0),
            (1, false, Mip::NEAREST, 1.0),
            (2, false, Mip::LINEAR, 5.0),
            (2, true, Mip::LINEAR, 5.0),
        ] {
            description[3] = filter;
            let (mode, min, max) = sampler_mip(&description, true, point_mip);
            assert_eq!((mode.as_raw(), min, max), (expected_mode.as_raw(), 1.0, expected_max));
        }
        description[11..13].copy_from_slice(&[2.0f32.to_bits(), 6.0f32.to_bits()]);
        let (mode, min, max) = sampler_mip(&description, false, false);
        assert_eq!((mode.as_raw(), min, max), (Mip::NEAREST.as_raw(), 2.0, 6.0));
    }
}

fn component_mapping_enabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*OFF.get_or_init(|| std::env::var_os("TESSERA_SRV_COMPONENT_MAPPING").is_some_and(|v| v == "0"))
}

fn a8_swizzle_enabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*OFF.get_or_init(|| std::env::var_os("TESSERA_A8_SWIZZLE").is_some_and(|v| v == "0"))
}

/// Format 65 (A8_UNORM) is kept in an R8 image; a D3D read of it gives (0, 0, 0, a). This composes that base swizzle
/// with the view's own mapping: a selector of alpha reads the stored red, red, green and blue read zero.
fn a8_components(view: [vk::ComponentSwizzle; 4]) -> [vk::ComponentSwizzle; 4] {
    use vk::ComponentSwizzle as C;
    let base = [C::ZERO, C::ZERO, C::ZERO, C::R];
    std::array::from_fn(|i| match view[i] {
        C::IDENTITY => base[i],
        C::R | C::G | C::B => C::ZERO,
        C::A => C::R,
        other => other,
    })
}

fn image_components(words: &[u32; 10], unordered: bool, enabled: bool) -> [vk::ComponentSwizzle; 4] {
    use vk::ComponentSwizzle as C;
    // Decode the four three-bit selectors in word 2 when the SRV has component mapping enabled.
    let mapping = words[2];
    if unordered || !enabled || mapping & (1 << 12) == 0 || mapping == 0x1688 {
        return [C::IDENTITY; 4];
    }
    [0, 3, 6, 9].map(|shift| match (mapping >> shift) & 7 {
        0 => C::R,
        1 => C::G,
        2 => C::B,
        3 => C::A,
        4 => C::ZERO,
        5 => C::ONE,
        _ => C::IDENTITY,
    })
}

#[cfg(test)]
mod component_mapping_tests {
    use super::*;
    use tessera_proto::{
        calls::Call,
        pack::{ArgWriter, Words32},
        views::DefineView,
    };
    use vk::ComponentSwizzle as C;

    #[test]
    fn srv_component_mapping_uses_the_third_wire_word() {
        // Both producers preserve the console words in DefineView.
        let mut description = [0u32; 10];
        description[..4].copy_from_slice(&[61, 4, u32::from_le_bytes([2, 27, 0, 0]), 0]);
        let view = DefineView {
            index: 1,
            generation: 1,
            kind: view_kind::SHADER,
            resource: ObjectId::NULL,
            counter: ObjectId::NULL,
            has_desc: 1,
            payload: Words32::Typed(&description),
        };
        let mut buf = [0; 32];
        let mut writer = ArgWriter::new(&mut buf);
        view.encode(&mut writer).unwrap();
        let len = writer.finish();
        let view = DefineView::decode(&buf[..len]).unwrap();
        let decoded = std::array::from_fn(|i| view.payload.get(i).unwrap());
        assert_eq!(image_components(&decoded, false, true).map(C::as_raw), [C::B, C::R, C::ZERO, C::ONE].map(C::as_raw));
    }

    #[test]
    fn srv_component_mapping_preserves_identity_for_uavs_and_default_views() {
        let mut description = [0; 10];
        let identity = [C::IDENTITY.as_raw(); 4];
        assert_eq!(image_components(&description, false, true).map(C::as_raw), identity);
        description[2] = 0x1688;
        assert_eq!(image_components(&description, false, true).map(C::as_raw), identity);
        description[2] = 1 << 12;
        assert_eq!(image_components(&description, false, true).map(C::as_raw), [C::R.as_raw(); 4]);
        assert_eq!(image_components(&description, true, true).map(C::as_raw), identity);
        assert_eq!(image_components(&description, false, false).map(C::as_raw), identity);
    }

    #[test]
    fn a8_reads_its_red_byte_as_alpha_and_zero_colour() {
        assert_eq!(a8_components([C::IDENTITY; 4]).map(C::as_raw), [C::ZERO, C::ZERO, C::ZERO, C::R].map(C::as_raw));
        // A view mapping (a, a, a, one) on A8 gives the stored byte in every colour channel and one in alpha.
        assert_eq!(a8_components([C::A, C::A, C::A, C::ONE]).map(C::as_raw), [C::R, C::R, C::R, C::ONE].map(C::as_raw));
        assert_eq!(a8_components([C::R, C::ZERO, C::B, C::A]).map(C::as_raw), [C::ZERO, C::ZERO, C::ZERO, C::R].map(C::as_raw));
    }
}

/// True when two formats have the same texel size and block shape (a view may use one on the other).
fn compatible(a: vk::Format, b: vk::Format) -> bool {
    let class = |f: vk::Format| -> (u32, bool) {
        let bc = matches!(
            f,
            vk::Format::BC1_RGBA_UNORM_BLOCK | vk::Format::BC1_RGBA_SRGB_BLOCK | vk::Format::BC2_UNORM_BLOCK | vk::Format::BC2_SRGB_BLOCK | vk::Format::BC3_UNORM_BLOCK | vk::Format::BC3_SRGB_BLOCK
                | vk::Format::BC4_UNORM_BLOCK | vk::Format::BC4_SNORM_BLOCK | vk::Format::BC5_UNORM_BLOCK | vk::Format::BC5_SNORM_BLOCK | vk::Format::BC6H_UFLOAT_BLOCK | vk::Format::BC6H_SFLOAT_BLOCK
                | vk::Format::BC7_UNORM_BLOCK | vk::Format::BC7_SRGB_BLOCK
        );
        let bytes = match f {
            vk::Format::BC1_RGBA_UNORM_BLOCK | vk::Format::BC1_RGBA_SRGB_BLOCK | vk::Format::BC4_UNORM_BLOCK | vk::Format::BC4_SNORM_BLOCK => 8,
            _ if bc => 16,
            _ => typed_element_bytes(f),
        };
        (bytes, bc)
    };
    class(a) == class(b)
}

/// Bytes of one element of a typed buffer or texel of a format.
pub fn typed_element_bytes(f: vk::Format) -> u32 {
    use vk::Format as F;
    match f {
        F::R32G32B32A32_SFLOAT | F::R32G32B32A32_UINT | F::R32G32B32A32_SINT => 16,
        F::R32G32B32_SFLOAT | F::R32G32B32_UINT | F::R32G32B32_SINT => 12,
        F::R16G16B16A16_SFLOAT | F::R16G16B16A16_UNORM | F::R16G16B16A16_UINT | F::R16G16B16A16_SNORM | F::R16G16B16A16_SINT | F::R32G32_SFLOAT | F::R32G32_UINT | F::R32G32_SINT => 8,
        F::R8_UNORM | F::R8_UINT | F::R8_SNORM | F::R8_SINT => 1,
        F::R8G8_UNORM | F::R8G8_UINT | F::R8G8_SNORM | F::R8G8_SINT | F::R16_SFLOAT | F::R16_UNORM | F::R16_UINT | F::R16_SNORM | F::R16_SINT | F::D16_UNORM | F::B5G6R5_UNORM_PACK16 | F::B5G5R5A1_UNORM_PACK16 => 2,
        _ => bytes_per_pixel(f).max(4),
    }
}

/// The 64 KiB page size, re-exported for the callers that size heaps.
pub const PAGE: u64 = PAGE_SIZE;

#[cfg(test)]
mod drawlog_tests {
    use super::*;

    #[test]
    fn names_the_view_kind_and_resource_only_for_the_matching_generation() {
        let mut objects = Objects::default();
        let resource = ObjectId::new(tessera_proto::ObjectKind::Resource, 0xa).unwrap();
        objects.define_view(3, ViewDef {
            generation: 2,
            kind: view_kind::PLACED,
            resource,
            counter: ObjectId::NULL,
            desc: Vec::new(),
            has_desc: false,
        });
        assert_eq!(drawlog_view(&objects, ViewRecord::Entry { index: 3, generation: 2 }), "view 3:2 kind 5 resource #a");
        assert_eq!(drawlog_view(&objects, ViewRecord::Entry { index: 3, generation: 1 }), "view 3:1 missing or stale");
    }
}

#[cfg(test)]
mod ensure_dedup_tests {
    use super::*;

    #[test]
    fn switch_is_on_only_for_one() {
        assert!(!parse_ensure_dedup(None));
        assert!(parse_ensure_dedup(Some("1")));
        assert!(parse_ensure_dedup(Some(" 1 ")));
        assert!(!parse_ensure_dedup(Some("0")));
        assert!(!parse_ensure_dedup(Some("yes")));
        assert!(!parse_ensure_dedup(Some("")));
    }

    #[test]
    fn repeat_pair_is_skipped_only_with_dedup_on() {
        let mut on = SyncSeen::new(true);
        assert!(!on.note(6, 0x1000, 64, 0));
        // Same pair, other type and format: the pair repeats, the key is new.
        assert!(on.note(7, 0x1000, 64, 5));
        assert!(!on.note(6, 0x1000, 128, 0));
        assert!(!on.note(6, 0x2000, 64, 0));
        assert_eq!((on.pairs.len(), on.keys.len()), (3, 4));
        let mut off = SyncSeen::new(false);
        assert!(!off.note(6, 0x1000, 64, 0));
        assert!(!off.note(6, 0x1000, 64, 0));
        assert_eq!((off.pairs.len(), off.keys.len()), (1, 1));
    }
}
