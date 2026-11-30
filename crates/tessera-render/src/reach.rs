//! Which descriptor slots a draw can reach (`docs/research/12`).
//!
//! The replay used to create, convert and upload an image for every texture view in the view heap at the
//! first heap sync: 36,310 textures and 10.05 GiB of console bytes in frame 1 (research/10). A draw reaches
//! only the slots of the tables bound for it. What is known per draw: the root table handles (heap slot of
//! the table's first descriptor) and, from the shader's own layout, how far into each table the program
//! reads (`UsedResource::table_offset_dwords`). What is not known: the index a shader adds to a table
//! slot at run time, and the bounds of a table array.
//!
//! The rule ([`window`]): a table bound to a draw reaches heap slots `[first, first + extent + margin)`,
//! where `extent` is one past the highest slot offset the shader's layout names in that table and `margin`
//! (default [`DEFAULT_MARGIN`], `TESSERA_TABLE_MARGIN`) covers arrays. A shader whose root layout names the
//! whole resource heap (SM 6.6 dynamic resources) reaches every slot of the bound view heap.
//! // shortcut: a shader that indexes past `extent + margin` reads a slot the replay left empty (a null
//! descriptor, zero bytes), and the picture is wrong there; nothing hangs because a zero descriptor reads
//! as the null descriptor (research/11 section 1, item 4).

use std::collections::{HashMap, HashSet};
use tessera_proto::ObjectId;
use tessera_proto::create::CreateResource;
use victory_shader::native::RootType;
use victory_shader::{Container, FourCC, native_programs};

/// Slots added to the declared extent of a table.
pub const DEFAULT_MARGIN: u32 = 64;

/// Dwords of one console descriptor slot (32 bytes: `table_word` divides handles by 32).
const SLOT_DWORDS: u32 = 8;

/// The table extents of one shader program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tables {
    /// Per root parameter index (below 32): one past the highest slot offset the layout names in that
    /// table, 0 for none.
    pub extent: [u32; 32],
    /// The root layout names the whole resource heap.
    pub heap_wide: bool,
    /// The descriptors the program names in tables: (root parameter index, kind 0 SRV / 1 UAV / 2 CBV, slot offset in the table).
    /// Arrays and indices a shader adds at run time are not enumerated.
    pub used: Vec<(u8, u8, u32)>,
}

/// The table extents of a console shader container, read from its native layout only (no translation).
pub fn tables_of(container: &[u8]) -> Result<Tables, String> {
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)).ok_or("no DXIL part")?;
    let programs = native_programs(part.data).map_err(|e| e.to_string())?;
    let mut t = Tables::default();
    for p in &programs {
        for u in &p.used {
            if u.root == RootType::Table {
                let at = (u.table_offset_dwords / SLOT_DWORDS) + 1;
                let kind = match u.kind {
                    victory_shader::native::ResourceType::Srv => Some(0),
                    victory_shader::native::ResourceType::Uav => Some(1),
                    victory_shader::native::ResourceType::Cbv => Some(2),
                    _ => None,
                };
                if let Some(k) = kind {
                    let e = (u.slot, k, u.table_offset_dwords / SLOT_DWORDS);
                    if !t.used.contains(&e) {
                        t.used.push(e);
                    }
                }
                if let Some(e) = t.extent.get_mut(usize::from(u.slot)) {
                    *e = (*e).max(at);
                }
            }
            if u.root == RootType::ResourceHeap {
                t.heap_wide = true;
            }
        }
        for r in &p.layout {
            if r.root == RootType::ResourceHeap {
                t.heap_wide = true;
            }
        }
    }
    Ok(t)
}

/// The margin in force: `TESSERA_TABLE_MARGIN` or [`DEFAULT_MARGIN`].
pub fn margin() -> u32 {
    static M: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("TESSERA_TABLE_MARGIN").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_MARGIN))
}

/// The slots `[first, first + len)` a table at heap slot `first` reaches for a shader whose layout names
/// `extent` slots in it, with `margin` extra, cut at `heap_slots`.
pub fn window(first: u32, extent: u32, margin: u32, heap_slots: u32) -> (u32, u32) {
    let len = extent.max(1).saturating_add(margin);
    let first = first.min(heap_slots);
    (first, len.min(heap_slots - first))
}

/// The slots reached so far in each heap: sorted, merged ranges, or the whole heap.
#[derive(Default)]
pub struct Reach {
    ranges: HashMap<ObjectId, Vec<(u32, u32)>>,
    whole: HashSet<ObjectId>,
    pending: HashMap<ObjectId, Vec<(u32, u32)>>,
    /// Slots a shader names itself in a table (not the margin and not the whole heap): `docs/research/26`.
    exact: HashMap<ObjectId, HashSet<u32>>,
    exact_pending: HashMap<ObjectId, Vec<u32>>,
}

impl Reach {
    /// Notes slots `[first, first + len)` of `heap` as reached.
    pub fn add(&mut self, heap: ObjectId, first: u32, len: u32) {
        if len > 0 {
            self.pending.entry(heap).or_default().push((first, first + len));
        }
    }

    /// Notes slot `slot` of `heap` as named by a shader's own table layout.
    pub fn add_exact(&mut self, heap: ObjectId, slot: u32) {
        self.exact_pending.entry(heap).or_default().push(slot);
    }

    /// Folds the exact slots added since the last call in; returns, per heap, those not named before (sorted).
    pub fn settle_exact(&mut self) -> HashMap<ObjectId, Vec<u32>> {
        let mut fresh: HashMap<ObjectId, Vec<u32>> = HashMap::new();
        for (heap, slots) in std::mem::take(&mut self.exact_pending) {
            let seen = self.exact.entry(heap).or_default();
            for s in slots {
                if seen.insert(s) {
                    fresh.entry(heap).or_default().push(s);
                }
            }
        }
        for v in fresh.values_mut() {
            v.sort_unstable();
        }
        fresh
    }

    /// True when a shader names `slot` of `heap` itself (call [`Reach::settle_exact`] first).
    pub fn contains_exact(&self, heap: ObjectId, slot: u32) -> bool {
        self.exact.get(&heap).is_some_and(|s| s.contains(&slot))
    }

    /// Notes the whole of `heap` as reached.
    pub fn add_whole(&mut self, heap: ObjectId) {
        self.whole.insert(heap);
    }

    /// Folds what was added since the last call into the sorted ranges; returns the ranges that were not
    /// reached before (so a caller can look only at them).
    pub fn settle(&mut self) -> HashMap<ObjectId, Vec<(u32, u32)>> {
        let mut fresh: HashMap<ObjectId, Vec<(u32, u32)>> = HashMap::new();
        for (heap, new) in std::mem::take(&mut self.pending) {
            let old = self.ranges.entry(heap).or_default();
            for r in new {
                // The part of `r` not already inside `old`.
                let mut at = r.0;
                let mut gaps: Vec<(u32, u32)> = Vec::new();
                for &(s, e) in old.iter() {
                    if e <= at {
                        continue;
                    }
                    if s >= r.1 {
                        break;
                    }
                    if s > at {
                        gaps.push((at, s));
                    }
                    at = at.max(e);
                    if at >= r.1 {
                        break;
                    }
                }
                if at < r.1 {
                    gaps.push((at, r.1));
                }
                if gaps.is_empty() {
                    continue;
                }
                fresh.entry(heap).or_default().extend(gaps);
                old.push(r);
                old.sort_unstable();
                let mut merged: Vec<(u32, u32)> = Vec::with_capacity(old.len());
                for &(s, e) in old.iter() {
                    match merged.last_mut() {
                        Some(l) if s <= l.1 => l.1 = l.1.max(e),
                        _ => merged.push((s, e)),
                    }
                }
                *old = merged;
            }
        }
        fresh
    }

    /// True when the whole of `heap` counts as reached.
    pub fn contains_whole(&self, heap: ObjectId) -> bool {
        self.whole.contains(&heap)
    }

    /// True when `slot` of `heap` lies in a window of a bound table (call [`Reach::settle`] first). A heap marked whole
    /// is not counted here: its slots are written after the windowed ones, so the budget goes to the windowed ones first.
    pub fn contains(&self, heap: ObjectId, slot: u32) -> bool {
        let Some(v) = self.ranges.get(&heap) else { return false };
        let i = v.partition_point(|&(s, _)| s <= slot);
        i > 0 && slot < v[i - 1].1
    }

    /// Slots reached in `heap` (the whole heap counts as `heap_slots`).
    pub fn reached_slots(&self, heap: ObjectId, heap_slots: u32) -> u64 {
        if self.whole.contains(&heap) {
            return u64::from(heap_slots);
        }
        self.ranges.get(&heap).map_or(0, |v| v.iter().map(|&(s, e)| u64::from(e - s)).sum())
    }
}

/// Bytes the host image of a texture takes after conversion: every mip of every layer in the console
/// format's own block layout (the linear rows `textures.rs` uploads), as an estimate of VRAM (the driver's
/// tiled layout can be larger by padding; unmeasured). `None` for a format with no console layout.
pub fn host_bytes(c: &CreateResource) -> Option<u64> {
    let f = victory_formats::texture::format(c.format)?;
    let layers = if c.dimension == 4 { 1 } else { u64::from(c.depth_or_array_size.max(1)) };
    let depth3 = if c.dimension == 4 { u64::from(c.depth_or_array_size.max(1)) } else { 1 };
    let max_mips = 64 - c.width.max(u64::from(c.height)).max(depth3).leading_zeros();
    let mips = c.mip_levels.clamp(1, max_mips.max(1));
    let mut total = 0u64;
    for m in 0..mips {
        let w = (c.width >> m).max(1).div_ceil(u64::from(f.block));
        let h = (u64::from(c.height.max(1)) >> m).max(1).div_ceil(u64::from(f.block));
        let d = (depth3 >> m).max(1);
        total += w * h * d * u64::from(f.bytes);
    }
    Some(total * layers)
}

/// Bytes of a render or depth target image of host format `vk`: every mip of every layer.
pub fn target_bytes(c: &CreateResource, vk: ash::vk::Format) -> u64 {
    let bpp = match vk {
        ash::vk::Format::D32_SFLOAT_S8_UINT => 8,
        f => u64::from(crate::objects::bytes_per_pixel(f)),
    };
    let layers = if c.dimension == 4 { 1 } else { u64::from(c.depth_or_array_size.max(1)) };
    let depth3 = if c.dimension == 4 { u64::from(c.depth_or_array_size.max(1)) } else { 1 };
    let max_mips = 64 - c.width.max(u64::from(c.height)).max(depth3).leading_zeros();
    let mips = c.mip_levels.clamp(1, max_mips.max(1));
    let mut total = 0u64;
    for m in 0..mips {
        total += (c.width >> m).max(1) * (u64::from(c.height.max(1)) >> m).max(1) * (depth3 >> m).max(1) * bpp * u64::from(c.sample_count.max(1));
    }
    total * layers
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_proto::ObjectKind;

    fn heap() -> ObjectId {
        ObjectId::new(ObjectKind::DescriptorHeap, 1).unwrap()
    }

    #[test]
    fn window_is_cut_at_the_heap() {
        assert_eq!(window(10, 3, 64, 1000), (10, 67));
        assert_eq!(window(990, 3, 64, 1000), (990, 10));
        assert_eq!(window(2000, 3, 64, 1000), (1000, 0));
        assert_eq!(window(5, 0, 0, 1000), (5, 1));
    }

    #[test]
    fn reach_merges_and_reports_only_new_slots() {
        let mut r = Reach::default();
        r.add(heap(), 10, 10);
        r.add(heap(), 15, 10);
        let fresh = r.settle();
        assert_eq!(fresh[&heap()].iter().map(|&(s, e)| e - s).sum::<u32>(), 15);
        assert!(r.contains(heap(), 10) && r.contains(heap(), 24) && !r.contains(heap(), 25) && !r.contains(heap(), 9));
        r.add(heap(), 20, 10);
        let fresh = r.settle();
        assert_eq!(fresh[&heap()], vec![(25, 30)]);
        r.add(heap(), 12, 3);
        assert!(r.settle().is_empty());
        assert_eq!(r.reached_slots(heap(), 100), 20);
        r.add_whole(heap());
        assert!(r.contains_whole(heap()) && !r.contains(heap(), 99));
    }
}
