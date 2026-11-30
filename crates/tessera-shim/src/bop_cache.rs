//! A small table of destinations the guarded bottom-of-pipe store has verified as writable data.
//!
//! The guarded store used to ask `VirtualQuery` before every write (about 455 us a call in the
//! title, docs/research/28-frame-brake.md section 16). An entry here says: a `VirtualQuery` found
//! this part of a 64 KiB slot committed `PAGE_READWRITE` private or mapped memory, and the first
//! guarded exchange into it worked. The exchange stays inside structured exception handling for
//! every store, so an entry that has gone stale (a change the shim was not told of) costs one
//! contained fault, the entry, and a fallback to `WriteProcessMemory`. Nothing here decides
//! whether a store may happen without the exchange.
//!
//! Notices from the host (`hooks::title_memory_changed`) drop the entries they overlap. A query
//! that was under way when an overlapping notice came is not stored when it finishes.
//!
//! Opt-in: `TESSERA_SHIM_BOP_QUERY_CACHE=1`, and only with the guarded path on.

// The Windows build is the only caller; the Linux build keeps the table for its tests.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;

use crate::diag;

/// Entries cover at most one slot of this many bytes (the title's 64 KiB page).
const SLOT_BITS: u32 = 16;
const SLOT: u64 = 1 << SLOT_BITS;
/// Direct-mapped: a slot's place is a hash of its number.
const ENTRIES: usize = 64;
/// Queries under way at once that can still be stored. More are made but not stored.
const PENDING: usize = 4;

#[derive(Clone, Copy)]
struct Entry {
    /// Slot number plus one; 0 is an empty entry.
    tag: u64,
    /// Verified bytes `[lo, hi)`, inside the slot.
    lo: u64,
    hi: u64,
}

const EMPTY: Entry = Entry { tag: 0, lo: 0, hi: 0 };

#[derive(Clone, Copy)]
struct Pending {
    token: u64,
    /// The slot's bytes.
    lo: u64,
    hi: u64,
    /// A notice overlapped the slot after the query began.
    poisoned: bool,
}

pub(crate) struct Table {
    entries: [Entry; ENTRIES],
    pending: [Option<Pending>; PENDING],
    next_token: u64,
}

fn place(slot: u64) -> usize {
    ((slot ^ (slot >> 6) ^ (slot >> 12)) % ENTRIES as u64) as usize
}

fn overlaps(lo: u64, hi: u64, at: u64, len: u64) -> bool {
    // A length of 0 means the whole reservation at `at` (the title's `VirtualFree(.., 0, MEM_RELEASE)`),
    // whose size the notice does not carry: everything.
    len == 0 || (lo < at.saturating_add(len) && at < hi)
}

impl Table {
    pub(crate) const fn new() -> Table {
        Table { entries: [EMPTY; ENTRIES], pending: [None; PENDING], next_token: 1 }
    }

    /// Whether `[address, address + width)` lies in a verified range.
    pub(crate) fn lookup(&self, address: u64, width: u64) -> bool {
        let slot = address >> SLOT_BITS;
        let entry = self.entries[place(slot)];
        entry.tag == slot + 1 && address >= entry.lo && address.saturating_add(width) <= entry.hi
    }

    /// A query for `address` is about to be made. The token goes back to [`Table::finish`]; `None`
    /// when too many are under way (the query is still made, its result is not kept).
    pub(crate) fn begin(&mut self, address: u64) -> Option<u64> {
        let slot = address >> SLOT_BITS;
        let free = self.pending.iter().position(Option::is_none)?;
        let token = self.next_token;
        self.next_token += 1;
        self.pending[free] = Some(Pending { token, lo: slot << SLOT_BITS, hi: (slot << SLOT_BITS) + SLOT, poisoned: false });
        Some(token)
    }

    /// The query for `token` ended. `region` is the verified range `[lo, hi)` around `address`,
    /// and `worked` says the first exchange into it succeeded. Returns whether an entry was stored.
    pub(crate) fn finish(&mut self, token: u64, address: u64, region: (u64, u64), worked: bool) -> bool {
        let Some(index) = self.pending.iter().position(|p| p.is_some_and(|p| p.token == token)) else {
            return false;
        };
        let Some(pending) = self.pending[index].take() else {
            return false;
        };
        if !worked || pending.poisoned || !(region.0 <= address && address < region.1) {
            return false;
        }
        let slot = address >> SLOT_BITS;
        self.entries[place(slot)] = Entry { tag: slot + 1, lo: region.0.max(pending.lo), hi: region.1.min(pending.hi) };
        true
    }

    /// A query ended without a result to keep.
    pub(crate) fn cancel(&mut self, token: u64) {
        if let Some(index) = self.pending.iter().position(|p| p.is_some_and(|p| p.token == token)) {
            self.pending[index] = None;
        }
    }

    /// Drops the entries overlapping `[at, at + len)` (all of them for a length of 0) and marks
    /// the queries under way there. Returns the number of entries dropped.
    pub(crate) fn invalidate(&mut self, at: u64, len: u64) -> usize {
        let mut dropped = 0;
        for entry in &mut self.entries {
            if entry.tag != 0 && overlaps(entry.lo, entry.hi, at, len) {
                *entry = EMPTY;
                dropped += 1;
            }
        }
        for pending in self.pending.iter_mut().flatten() {
            if overlaps(pending.lo, pending.hi, at, len) {
                pending.poisoned = true;
            }
        }
        dropped
    }
}

static TABLE: Mutex<Table> = Mutex::new(Table::new());

fn table() -> std::sync::MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the cache is on (`TESSERA_SHIM_BOP_QUERY_CACHE=1`).
pub(crate) fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TESSERA_SHIM_BOP_QUERY_CACHE").is_some_and(|v| v == "1"))
}

pub(crate) fn lookup(address: u64, width: usize) -> bool {
    table().lookup(address, width as u64)
}

pub(crate) fn begin(address: u64) -> Option<u64> {
    table().begin(address)
}

pub(crate) fn finish(token: Option<u64>, address: u64, region: (u64, u64), worked: bool) {
    if let Some(token) = token {
        table().finish(token, address, region, worked);
    }
}

pub(crate) fn cancel(token: Option<u64>) {
    if let Some(token) = token {
        table().cancel(token);
    }
}

/// Empties the table (tests that free memory without a notice start from here).
#[cfg(test)]
pub(crate) fn clear() {
    table().invalidate(0, 0);
}

/// A store through an entry faulted: the entry goes (and the queries under way on its slot).
pub(crate) fn drop_address(address: u64) {
    let slot = address >> SLOT_BITS;
    let dropped = table().invalidate(slot << SLOT_BITS, SLOT);
    diag::BOP_CACHE_INVALIDATIONS.fetch_add(dropped as u64, Relaxed);
}

/// The host changed or is about to change title memory `[at, at + len)`: freed, decommitted,
/// unmapped, split, replaced, or given new protection by a commit. A length of 0 is a release of
/// the whole reservation at `at`.
pub(crate) fn title_memory_changed(at: usize, len: usize) {
    if !enabled() {
        return;
    }
    diag::BOP_CACHE_NOTICES.fetch_add(1, Relaxed);
    let dropped = table().invalidate(at as u64, len as u64);
    if dropped != 0 {
        diag::BOP_CACHE_INVALIDATIONS.fetch_add(dropped as u64, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 0x7_0000_0000;

    fn stored(table: &mut Table, address: u64, region: (u64, u64)) -> bool {
        let token = table.begin(address).unwrap();
        table.finish(token, address, region, true)
    }

    #[test]
    fn an_entry_covers_the_region_inside_its_slot() {
        let mut t = Table::new();
        assert!(!t.lookup(BASE + 8, 8));
        assert!(stored(&mut t, BASE + 0x2008, (BASE + 0x1000, BASE + 0x4000)));
        assert!(t.lookup(BASE + 0x1000, 8));
        assert!(t.lookup(BASE + 0x3ff8, 8));
        assert!(!t.lookup(BASE + 0xff8, 8), "below the verified region");
        assert!(!t.lookup(BASE + 0x4000, 4), "above it");
        assert!(!t.lookup(BASE + 0x3ffc, 8), "a write that runs past it");
    }

    #[test]
    fn a_large_region_is_cut_at_the_slot() {
        let mut t = Table::new();
        assert!(stored(&mut t, BASE + 0x10, (BASE, BASE + (1 << 30))));
        assert!(t.lookup(BASE + SLOT - 8, 8));
        assert!(!t.lookup(BASE + SLOT, 8), "the next slot has not been verified");
    }

    #[test]
    fn a_failed_exchange_stores_nothing() {
        let mut t = Table::new();
        let token = t.begin(BASE).unwrap();
        assert!(!t.finish(token, BASE, (BASE, BASE + SLOT), false));
        assert!(!t.lookup(BASE, 8));
    }

    #[test]
    fn a_notice_drops_only_what_it_overlaps() {
        let mut t = Table::new();
        for slot in 0..3 {
            let a = BASE + slot * SLOT;
            assert!(stored(&mut t, a, (a, a + SLOT)));
        }
        assert_eq!(t.invalidate(BASE + SLOT + 0x8000, 0x1000), 1);
        assert!(t.lookup(BASE, 8));
        assert!(!t.lookup(BASE + SLOT, 8));
        assert!(t.lookup(BASE + 2 * SLOT, 8));
        // A range that ends exactly where an entry starts does not touch it.
        assert_eq!(t.invalidate(BASE + SLOT, SLOT), 0);
        assert!(t.lookup(BASE + 2 * SLOT, 8));
    }

    #[test]
    fn a_release_notice_drops_everything() {
        let mut t = Table::new();
        for slot in 0..3 {
            let a = BASE + slot * SLOT;
            assert!(stored(&mut t, a, (a, a + SLOT)));
        }
        assert_eq!(t.invalidate(BASE, 0), 3);
        assert!(!t.lookup(BASE, 8));
    }

    #[test]
    fn a_query_overlapped_by_a_notice_is_not_stored() {
        let mut t = Table::new();
        let token = t.begin(BASE + 0x40).unwrap();
        // A notice for another slot does not matter.
        t.invalidate(BASE + 3 * SLOT, SLOT);
        let other = t.begin(BASE + 0x40).unwrap();
        t.invalidate(BASE + 0x8000, 0x1000);
        assert!(!t.finish(token, BASE + 0x40, (BASE, BASE + SLOT), true));
        assert!(!t.finish(other, BASE + 0x40, (BASE, BASE + SLOT), true));
        assert!(!t.lookup(BASE + 0x40, 8));
        let again = t.begin(BASE + 0x40).unwrap();
        assert!(t.finish(again, BASE + 0x40, (BASE, BASE + SLOT), true));
    }

    #[test]
    fn a_query_with_no_free_place_is_still_allowed_but_not_stored() {
        let mut t = Table::new();
        let tokens: Vec<_> = (0..PENDING as u64).map(|i| t.begin(BASE + i * SLOT).unwrap()).collect();
        assert!(t.begin(BASE + 9 * SLOT).is_none());
        t.cancel(tokens[0]);
        assert!(t.begin(BASE + 9 * SLOT).is_some());
    }

    #[test]
    fn a_colliding_slot_replaces_the_entry() {
        let mut t = Table::new();
        let first = BASE >> SLOT_BITS;
        let other_slot = (first + 1..).find(|s| place(*s) == place(first)).unwrap();
        let other = other_slot << SLOT_BITS;
        assert_eq!(place(BASE >> SLOT_BITS), place(other >> SLOT_BITS), "test addresses must collide");
        assert!(stored(&mut t, BASE, (BASE, BASE + SLOT)));
        assert!(stored(&mut t, other, (other, other + SLOT)));
        assert!(t.lookup(other, 8));
        assert!(!t.lookup(BASE, 8), "a lookup compares the slot tag");
    }
}
