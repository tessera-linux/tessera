//! The memory model of the dry replay: which 64 KiB slots of the title's address range show a page, which
//! page ids have bytes in the trace, and the bytes of the pages that hold descriptor heaps. No Vulkan,
//! no pool, no sparse mirror: it applies the same memory records as `replay.rs` `apply_memory` and
//! `world.rs` to a table of slot to page id.
//!
//! Page data is kept only for ids that are shown inside a descriptor heap's address range at some time
//! (found by a first pass over the memory records), because the snapshot is 2.9 GiB and the dry run reads
//! heaps only.

use crate::RenderError;
use crate::tracefile::TraceFile;
use std::collections::{HashMap, HashSet};
use tessera_proto::any::AnyCall;
use tessera_proto::memory::{PIECE_BYTES, PRIVATE_PAGE_BIT, PageEntries, PageEntryHeader, ReserveKind};
use tessera_proto::PAGE_SIZE;

/// What a range of title memory looks like at one point of the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RangeClass {
    /// Outside the address range the memory records map (the replay would refuse it).
    Outside,
    /// No page of the range is shown.
    Unmapped,
    /// Some pages are shown and some are not.
    PartlyUnmapped,
    /// Every page is shown and none has bytes in the trace: the range reads as zero until the GPU writes it.
    NoData,
    /// Every page is shown, some have bytes and some have none.
    PartlyData,
    /// Every page is shown and has bytes in the trace.
    Data,
}

impl RangeClass {
    /// A label for tables.
    pub fn label(self) -> &'static str {
        match self {
            RangeClass::Outside => "outside the mapped range",
            RangeClass::Unmapped => "no page mapped",
            RangeClass::PartlyUnmapped => "some pages unmapped",
            RangeClass::NoData => "mapped, no page has data (reads zero)",
            RangeClass::PartlyData => "mapped, some pages have no data",
            RangeClass::Data => "mapped, every page has data",
        }
    }
}

pub(crate) struct Mem {
    base: u64,
    end: u64,
    slots: Vec<u32>,
    has_data: HashSet<u32>,
    keep: HashSet<u32>,
    bytes: HashMap<u32, Box<[u8]>>,
    heap_ranges: Vec<(u64, u64)>,
    collect: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PageKindBytes {
    pub physical: u64,
    pub private: u64,
    pub no_page: u64,
}

impl Mem {
    pub(crate) fn new(base: u64, end: u64) -> Mem {
        Mem {
            base,
            end,
            slots: vec![0; ((end - base) / PAGE_SIZE) as usize],
            has_data: HashSet::new(),
            keep: HashSet::new(),
            bytes: HashMap::new(),
            heap_ranges: Vec::new(),
            collect: false,
        }
    }

    /// The first pass: ids shown inside `heap_ranges` at any time are noted.
    pub(crate) fn collecting(base: u64, end: u64, heap_ranges: Vec<(u64, u64)>) -> Mem {
        let mut m = Mem::new(base, end);
        m.heap_ranges = heap_ranges;
        m.collect = true;
        m
    }

    /// A model for the real pass that keeps bytes of the ids the first pass named.
    pub(crate) fn with_keep(base: u64, end: u64, keep: HashSet<u32>) -> Mem {
        let mut m = Mem::new(base, end);
        m.keep = keep;
        m
    }

    pub(crate) fn kept_ids(&self) -> HashSet<u32> {
        self.keep.clone()
    }

    fn slot(&self, a: u64) -> Option<usize> {
        (a >= self.base && a < self.end).then(|| ((a - self.base) / PAGE_SIZE) as usize)
    }

    /// True when the page at `a` (a 64 KiB slot start) shares a byte with a kept range. A range that starts
    /// inside a page (the sampler heap starts at 0xa3d5980) keeps that page.
    fn in_heap(&self, a: u64) -> bool {
        let page_end = a.saturating_add(PAGE_SIZE);
        self.heap_ranges.iter().any(|&(s, e)| a < e && s < page_end)
    }

    fn map_one(&mut self, at: u64, id: u32) {
        let Some(si) = self.slot(at) else { return };
        if id == 0 {
            self.slots[si] = 0;
            return;
        }
        self.slots[si] = id + 1;
        if self.collect && self.in_heap(at) {
            self.keep.insert(id);
        }
    }

    fn unmap(&mut self, at: u64, count: u64) {
        let Some(si) = self.slot(at) else { return };
        let n = count.min((self.slots.len() - si) as u64) as usize;
        self.slots[si..si + n].fill(0);
    }

    /// The page id shown at `a`.
    pub(crate) fn id_at(&self, a: u64) -> Option<u32> {
        self.slots[self.slot(a)?].checked_sub(1)
    }

    /// Count the bytes of the requested span by mapped page id, even when the trace has no data for that id.
    pub(crate) fn page_kind_bytes(&self, address: u64, len: u64) -> PageKindBytes {
        let mut counts = PageKindBytes { no_page: len, ..Default::default() };
        let mut at = address.max(self.base);
        let end = address.saturating_add(len).min(self.end);
        while at < end {
            let bytes = (PAGE_SIZE - (at - self.base) % PAGE_SIZE).min(end - at);
            if let Some(id) = self.id_at(at) {
                counts.no_page -= bytes;
                if id & PRIVATE_PAGE_BIT != 0 {
                    counts.private += bytes;
                } else {
                    counts.physical += bytes;
                }
            }
            at += bytes;
        }
        counts
    }

    /// Applies one memory record (the same rules as `replay.rs` `apply_memory`). `MemSync` is not handled here.
    pub(crate) fn apply(&mut self, call: &AnyCall<'_>) {
        match call {
            AnyCall::Reserve(x) => {
                if x.kind == ReserveKind::Private as u32 {
                    let n = x.size.div_ceil(PAGE_SIZE) as u32;
                    for k in 0..n {
                        self.map_one(x.address + u64::from(k) * PAGE_SIZE, x.first_page_id + k);
                    }
                }
            }
            AnyCall::Release(x) => self.unmap(x.address, x.size.div_ceil(PAGE_SIZE)),
            AnyCall::MapPages(x) => {
                for (k, id) in x.pages.iter().enumerate() {
                    self.map_one(x.address + k as u64 * PAGE_SIZE, id);
                }
            }
            AnyCall::MapScatter(x) => {
                for e in x.entries.iter() {
                    self.map_one(e.address, e.page);
                }
            }
            AnyCall::UnmapPages(x) => self.unmap(x.address, u64::from(x.count)),
            AnyCall::MapAlias(x) => {
                for k in 0..x.len.div_ceil(PAGE_SIZE) {
                    let from = x.from + k * PAGE_SIZE;
                    let id = if x.from == 0 { Some(0) } else { self.id_at(from) };
                    match id {
                        Some(id) => self.map_one(x.to + k * PAGE_SIZE, id),
                        None => self.unmap(x.to + k * PAGE_SIZE, 1),
                    }
                }
            }
            _ => {}
        }
    }

    /// Notes which ids a Pages chunk gives bytes to, and keeps the bytes of the ids in `keep`.
    pub(crate) fn apply_pages(&mut self, payload: &[u8]) -> Result<u64, RenderError> {
        let mut n = 0;
        for e in PageEntries::new(payload) {
            let e = e.map_err(|e| RenderError::Trace(format!("pages chunk: {e}")))?;
            let h = e.header;
            self.has_data.insert(h.page);
            n += 1;
            if !self.keep.contains(&h.page) {
                continue;
            }
            let page = self.bytes.entry(h.page).or_insert_with(|| vec![0u8; PAGE_SIZE as usize].into_boxed_slice());
            let mut data = e.data;
            for piece in 0..16usize {
                if h.mask >> piece & 1 == 0 {
                    continue;
                }
                let dst = &mut page[piece * PIECE_BYTES..(piece + 1) * PIECE_BYTES];
                if h.flags & PageEntryHeader::ZERO != 0 {
                    dst.fill(0);
                } else {
                    let (now, rest) = data.split_at(PIECE_BYTES);
                    dst.copy_from_slice(now);
                    data = rest;
                }
            }
        }
        Ok(n)
    }

    /// Applies the Pages chunks of `epoch` from the file.
    pub(crate) fn mem_sync(&mut self, file: &mut TraceFile, epoch: u32) -> Result<u64, RenderError> {
        let chunks = file.pages.get(&epoch).cloned().unwrap_or_default();
        let mut n = 0;
        for i in chunks {
            let p = file.read_unchecked(i)?;
            n += self.apply_pages(&p)?;
        }
        Ok(n)
    }

    /// What `[a, a + len)` looks like now.
    pub(crate) fn range(&self, a: u64, len: u64) -> RangeClass {
        let len = len.max(1);
        let (Some(first), Some(last)) = (self.slot(a), a.checked_add(len - 1).and_then(|e| self.slot(e))) else { return RangeClass::Outside };
        let (mut unmapped, mut nodata, mut total) = (0u64, 0u64, 0u64);
        for s in first..=last {
            total += 1;
            let v = self.slots[s];
            if v == 0 {
                unmapped += 1;
            } else if !self.has_data.contains(&(v - 1)) {
                nodata += 1;
            }
        }
        if unmapped == total {
            RangeClass::Unmapped
        } else if unmapped > 0 {
            RangeClass::PartlyUnmapped
        } else if nodata == total {
            RangeClass::NoData
        } else if nodata > 0 {
            RangeClass::PartlyData
        } else {
            RangeClass::Data
        }
    }

    /// Calls `f(offset, length, bytes)` for each part of `[a, a + len)` inside one page; `bytes` is `None`
    /// for a page that is not shown or whose bytes were not kept (it reads as zero).
    pub(crate) fn for_each_part(&self, a: u64, len: u64, mut f: impl FnMut(u64, u64, Option<&[u8]>)) {
        let mut at = a;
        let end = a + len;
        while at < end {
            let page_end = (at & !(PAGE_SIZE - 1)) + PAGE_SIZE;
            let to = page_end.min(end);
            let bytes = self.slot(at).and_then(|s| self.slots[s].checked_sub(1)).and_then(|id| self.bytes.get(&id));
            let in_page = (at & (PAGE_SIZE - 1)) as usize;
            f(at - a, to - at, bytes.map(|b| &b[in_page..in_page + (to - at) as usize]));
            at = to;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_kind_bytes_splits_partial_pages_and_holes() {
        let base = PAGE_SIZE;
        let mut mem = Mem::new(base, base + 4 * PAGE_SIZE);
        mem.map_one(base, 1);
        mem.map_one(base + PAGE_SIZE, PRIVATE_PAGE_BIT);
        mem.map_one(base + 3 * PAGE_SIZE, 1);

        // Neither id has captured data, and the last page aliases the first.
        assert_eq!(
            mem.page_kind_bytes(base - 7, 4 * PAGE_SIZE + 12),
            PageKindBytes { physical: 2 * PAGE_SIZE, private: PAGE_SIZE, no_page: PAGE_SIZE + 12 },
        );
        assert_eq!(
            mem.page_kind_bytes(base + PAGE_SIZE - 3, PAGE_SIZE + 8),
            PageKindBytes { physical: 3, private: PAGE_SIZE, no_page: 5 },
        );
        mem.unmap(base + PAGE_SIZE, 1);
        assert_eq!(
            mem.page_kind_bytes(base + PAGE_SIZE - 3, 8),
            PageKindBytes { physical: 3, private: 0, no_page: 5 },
        );
        assert_eq!(mem.page_kind_bytes(base, 0), PageKindBytes::default());
        assert_eq!(mem.page_kind_bytes(u64::MAX - 1, 4).no_page, 4);
    }
}
