//! The page table: title address slot (address / 64 KiB) to the pool page it shows.
//!
//! Two levels over the 47-bit user address space. The top level has one entry per 256 MiB (4,096
//! slots), the leaf holds one `u32` per slot. A lookup is two array reads and allocates nothing; a
//! leaf is allocated the first time a slot inside it is set.

use tessera_proto::{PageClass, PageIndex};

const LEAF_BITS: u32 = 12;
const LEAF_LEN: usize = 1 << LEAF_BITS;
/// Slots are below 2^31 (a 47-bit address divided by 64 KiB).
pub(crate) const SLOT_LIMIT: u64 = 1 << 31;
const TOP_LEN: usize = (SLOT_LIMIT >> LEAF_BITS) as usize;

type Leaf = Box<[u32; LEAF_LEN]>;

pub(crate) struct PageTable {
    top: Vec<Option<Leaf>>,
    live: u64,
}

fn pack(class: PageClass, page: PageIndex) -> u32 {
    // Page numbers are below 2^31 - 1 (a pool of 2^31 pages would be 128 TiB).
    ((class as u32) << 31) | (page.0 + 1)
}

fn unpack(v: u32) -> Option<(PageClass, PageIndex)> {
    if v == 0 {
        return None;
    }
    let class = if v >> 31 == 0 { PageClass::S } else { PageClass::V };
    Some((class, PageIndex((v & 0x7fff_ffff) - 1)))
}

impl PageTable {
    pub(crate) fn new() -> PageTable {
        // `vec![None; n]` on an `Option<Box<_>>` is a zeroed allocation: the operating system supplies
        // the pages only when a top entry is first touched.
        PageTable { top: vec![None; TOP_LEN], live: 0 }
    }

    /// The page a slot shows. Slots at or above [`SLOT_LIMIT`] show nothing.
    #[inline]
    pub(crate) fn get(&self, slot: u64) -> Option<(PageClass, PageIndex)> {
        if slot >= SLOT_LIMIT {
            return None;
        }
        let leaf = self.top[(slot >> LEAF_BITS) as usize].as_ref()?;
        unpack(leaf[slot as usize & (LEAF_LEN - 1)])
    }

    /// Sets or clears a slot and returns what it showed before. The slot must be below [`SLOT_LIMIT`].
    pub(crate) fn set(&mut self, slot: u64, value: Option<(PageClass, PageIndex)>) -> Option<(PageClass, PageIndex)> {
        debug_assert!(slot < SLOT_LIMIT);
        let entry = &mut self.top[(slot >> LEAF_BITS) as usize];
        if entry.is_none() && value.is_none() {
            return None;
        }
        let leaf = entry.get_or_insert_with(|| Box::new([0; LEAF_LEN]));
        let cell = &mut leaf[slot as usize & (LEAF_LEN - 1)];
        let old = unpack(*cell);
        *cell = value.map_or(0, |(c, p)| pack(c, p));
        match (old.is_some(), value.is_some()) {
            (false, true) => self.live += 1,
            (true, false) => self.live -= 1,
            _ => {}
        }
        old
    }

    /// How many slots show a page.
    pub(crate) fn live(&self) -> u64 {
        self.live
    }

    /// Every slot that shows a page, in increasing order.
    pub(crate) fn mapped_slots(&self) -> impl Iterator<Item = u64> + '_ {
        self.top.iter().enumerate().filter_map(|(i, l)| l.as_ref().map(|l| (i, l))).flat_map(|(i, leaf)| {
            leaf.iter().enumerate().filter(|&(_, &v)| v != 0).map(move |(j, _)| ((i as u64) << LEAF_BITS) | j as u64)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_clear() {
        let mut t = PageTable::new();
        assert_eq!(t.get(5), None);
        assert_eq!(t.set(5, Some((PageClass::V, PageIndex(0)))), None);
        assert_eq!(t.get(5), Some((PageClass::V, PageIndex(0))));
        let far = (1u64 << 31) - 1;
        t.set(far, Some((PageClass::S, PageIndex(163_839))));
        assert_eq!(t.get(far), Some((PageClass::S, PageIndex(163_839))));
        assert_eq!(t.live(), 2);
        assert_eq!(t.mapped_slots().collect::<Vec<_>>(), vec![5, far]);
        assert_eq!(t.set(5, None), Some((PageClass::V, PageIndex(0))));
        assert_eq!(t.set(6, None), None);
        assert_eq!(t.live(), 1);
        assert_eq!(t.get(SLOT_LIMIT), None);
    }
}
