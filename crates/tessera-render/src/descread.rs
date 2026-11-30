//! How much of a view heap one descriptor sync reads (`TESSERA_DESC_READ`, read once).
//!
//! - `whole` (the default, and the behaviour before this module): the sync stages and compares the heap's whole span at every
//!   submission.
//! - `reach`: the sync reads only the 64 KiB parts the submission's own reach touches (the root-table windows of its draws, each
//!   widened by `reach::margin`, `reachstat::SubReach`); a heap-wide reach, or one whose heap has no bounded reach, reads the
//!   whole span. A part that changed outside the reach is left alone: its shadow, its stamp and its host descriptors keep what
//!   they were, so the first later sync whose reach touches the part reads the current bytes, compares them with the shadow of
//!   the last read, and rewrites every slot that differs (a slot that changed twice in between is written once, with the
//!   latest words).
//! - `check`: behaves exactly as `whole`, and also works out what `reach` would have done, and counts it per period in a
//!   `tessera-reach-check:` line (see [`CheckTally`]).
//!
//! **The default stays `whole` until a game run has shown the check line clean** (`miss_slots=0`, and `risk_slots` small, see
//! `docs/STATE.md`). `reach` falls back to `whole` when `TESSERA_ROOT_TABLE_ADDRESS=0`, because that mode reads the table's slot
//! addresses out of the host strides table the sync fills, at slots no window need name.
//!
//! // shortcut: a slot a shader indexes at run time beyond its table's declared extent plus the margin lies outside the
//! reach. Today's sync writes such a slot (a buffer, constant or typed view at every sync; a texture only when the engine's
//! cumulative reach holds it). `reach` mode refreshes it only when a later submission's reach touches its part. What would
//! break: a draw that indexes a slot beyond its window samples or reads a descriptor from the last time its part was read.
//! `check` counts the changed slots of skipped parts that the cumulative reach holds (`risk_slots`) as the nearest thing to
//! that exposure; it cannot see a slot a shader reaches that no window ever named.

use crate::reachstat::{Geometry, SubReach};
use crate::world::{PAGE, World};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Mutex;

/// The first word of the check line, for `grep`.
pub const PREFIX: &str = "tessera-reach-check:";

/// How much of the heap a sync reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The whole span, every sync.
    Whole,
    /// The parts the submission's reach touches.
    Reach,
    /// The whole span, with the counters of what `Reach` would have done.
    Check,
}

/// Reads a mode name; `None` for an unknown one.
pub fn parse_mode(v: &str) -> Option<Mode> {
    match v {
        "whole" => Some(Mode::Whole),
        "reach" => Some(Mode::Reach),
        "check" => Some(Mode::Check),
        _ => None,
    }
}

/// The mode in force (`TESSERA_DESC_READ`, once).
pub fn mode() -> Mode {
    static M: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *M.get_or_init(|| {
        let Ok(v) = std::env::var("TESSERA_DESC_READ") else { return Mode::Whole };
        match parse_mode(&v) {
            Some(Mode::Reach) if !crate::lists::root_table_address_enabled() => {
                eprintln!("tessera: TESSERA_DESC_READ=reach needs the root table address read (TESSERA_ROOT_TABLE_ADDRESS is 0): reading whole heaps");
                Mode::Whole
            }
            Some(m) => m,
            None => {
                eprintln!("tessera: TESSERA_DESC_READ={v} is not whole, reach or check: reading whole heaps");
                Mode::Whole
            }
        }
    })
}

/// The title address ranges `(address, length)` a sync of the heap at `g` reads in `mode`; `sub` is the submission's reach
/// (settled).
pub fn spans(mode: Mode, g: Geometry, sub: &SubReach) -> Vec<(u64, u64)> {
    let total = u64::from(g.count) * u64::from(g.slot_bytes);
    if mode != Mode::Reach || sub.whole {
        return vec![(g.start, total)];
    }
    let (first_page, end) = (g.start / PAGE, g.start + total);
    sub.part_ranges(g)
        .into_iter()
        .filter_map(|(a, b)| {
            let lo = ((first_page + u64::from(a)) * PAGE).max(g.start);
            let hi = ((first_page + u64::from(b)) * PAGE).min(end);
            (lo < hi).then_some((lo, hi - lo))
        })
        .collect()
}

/// The callback of [`PartSource::for_each_part`]: byte offset in the range, length, the bytes or `None`.
pub type PartFn<'a> = dyn FnMut(u64, u64, Option<&[u8]>) + 'a;

/// Where a heap's memory is read from: the world in the renderer, a fake in the tests.
pub trait PartSource {
    /// Calls `f(byte offset in the range, length, bytes or None)` for each part of `[a, a + len)` inside one 64 KiB page.
    fn for_each_part(&self, a: u64, len: u64, f: &mut PartFn<'_>);
}

impl PartSource for World {
    fn for_each_part(&self, a: u64, len: u64, f: &mut PartFn<'_>) {
        World::for_each_part(self, a, len, f);
    }
}

/// What one [`compare`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Compared {
    /// Parts offered to the compare.
    pub parts: u64,
    /// Of them, parts whose stamp showed the bytes unchanged since the last compare.
    pub parts_skipped: u64,
    /// Slots compared with the shadow.
    pub slots_compared: u64,
}

/// Compares the heap's slots in `spans` with `shadow`; each slot that differs is stored in `shadow` and pushed to `changed`.
/// `stamp(a)` is the stamp of the page at title address `a` (`None`: not stampable); `stamps` holds, per part, the stamp at the
/// last compare. With `skip_clean`, a part whose stamp equals the stored one is not compared.
#[allow(clippy::too_many_arguments)]
pub fn compare(
    src: &dyn PartSource,
    stamp: &dyn Fn(u64) -> Option<u64>,
    g: Geometry,
    skip_clean: bool,
    spans: &[(u64, u64)],
    shadow: &mut [[u32; 3]],
    stamps: &mut [u64],
    changed: &mut Vec<(usize, [u32; 3])>,
) -> Compared {
    let mut out = Compared::default();
    let slot_bytes = g.slot_bytes as usize;
    let zero = [0u8; 12];
    for &(a, len) in spans {
        src.for_each_part(a, len, &mut |rel, plen, bytes| {
            // Bytes from the heap's first slot to this piece.
            let off = a + rel - g.start;
            let part = ((g.start + off) / PAGE - g.start / PAGE) as usize;
            let sv = if skip_clean { stamp(g.start + off) } else { None };
            out.parts += 1;
            if let Some(sv) = sv
                && stamps.get(part) == Some(&sv)
            {
                out.parts_skipped += 1;
                return;
            }
            if let Some(slot) = stamps.get_mut(part) {
                *slot = sv.unwrap_or(u64::MAX);
            }
            // Slots that start inside this piece. A slot never straddles a 64 KiB page (32 divides 65536).
            let first = (off as usize).div_ceil(slot_bytes);
            let last = (off as usize + plen as usize) / slot_bytes;
            for (i, sh) in shadow[first..last].iter_mut().enumerate() {
                let slot = first + i;
                let words = match bytes {
                    Some(b) => crate::descriptors::read_words(&b[slot * slot_bytes - off as usize..]),
                    None => crate::descriptors::read_words(&zero),
                };
                out.slots_compared += 1;
                if *sh != words {
                    *sh = words;
                    changed.push((slot, words));
                }
            }
        });
    }
    out
}

/// The counters of one view heap for one period, in `check` mode.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckTally {
    /// Syncs.
    pub syncs: u64,
    /// Parts the heap has, summed over syncs, and the parts `reach` would have read.
    pub parts: u64,
    pub parts_read: u64,
    /// Parts `reach` would have skipped that held a changed slot (one count per part per sync), and the changed slots in them.
    pub out_parts: u64,
    pub out_slots: u64,
    /// Of those, the changed slots inside a window of the submission's own reach (a part skipped that holds one is a real
    /// miss), and the parts that held them. Must be 0.
    pub miss_slots: u64,
    pub miss_parts: u64,
    /// Of the changed slots in skipped parts, those the engine's cumulative reach holds (see the module's shortcut), and parts.
    pub risk_slots: u64,
    pub risk_parts: u64,
    /// A part already waiting for a reach changed again.
    pub again: u64,
    /// Parts changed outside the reach that a later sync's reach covered, the syncs they waited (sum, maximum), and the
    /// number that waited exactly one, two to three, four or more syncs.
    pub late: u64,
    pub late_syncs: u64,
    pub late_max: u64,
    pub late_1: u64,
    pub late_2_3: u64,
    pub late_4_up: u64,
    /// Parts still waiting when the present ended.
    pub stale_end: u64,
}

static TALLY: Mutex<BTreeMap<u32, CheckTally>> = Mutex::new(BTreeMap::new());

/// What `check` mode needs to remember about one heap between syncs.
#[derive(Debug, Default)]
pub struct ReachCheck {
    /// Part number to the sync number at which it first changed outside a reach, and has not been covered since.
    pending: HashMap<u32, u64>,
    syncs: u64,
    present: u32,
}

impl ReachCheck {
    /// Accounts one sync into `t`. `changed` are the heap slots this sync found changed (read in full); `sub` is the
    /// submission's reach (settled); `present` the present generation; `cum(slot)` says the engine's cumulative reach holds
    /// the slot.
    pub fn record(&mut self, t: &mut CheckTally, g: Geometry, sub: &SubReach, changed: &[usize], present: u32, cum: &dyn Fn(u32) -> bool) {
        if present != self.present {
            t.stale_end += self.pending.len() as u64;
            self.pending.clear();
            self.present = present;
        }
        self.syncs += 1;
        t.syncs += 1;
        let parts = g.parts();
        let ranges = sub.part_ranges(g);
        let covered = |p: u32| ranges.partition_point(|&(a, _)| a <= p).checked_sub(1).is_some_and(|i| p < ranges[i].1);
        t.parts += u64::from(parts);
        t.parts_read += ranges.iter().map(|&(a, b)| u64::from(b - a)).sum::<u64>();
        // Parts waiting for a reach that this reach covers are read now.
        let now = self.syncs;
        self.pending.retain(|&p, &mut first| {
            if !covered(p) {
                return true;
            }
            let waited = now - first;
            t.late += 1;
            t.late_syncs += waited;
            t.late_max = t.late_max.max(waited);
            match waited {
                1 => t.late_1 += 1,
                2..=3 => t.late_2_3 += 1,
                _ => t.late_4_up += 1,
            }
            false
        });
        // The changed slots of parts the reach does not cover, by part.
        let mut by_part: BTreeMap<u32, (u64, u64, u64)> = BTreeMap::new();
        for &slot in changed {
            let slot = slot as u32;
            let p = g.part_of_slot(slot);
            if covered(p) {
                continue;
            }
            let e = by_part.entry(p).or_default();
            e.0 += 1;
            e.1 += u64::from(sub.contains_slot(slot));
            e.2 += u64::from(cum(slot));
        }
        for (p, (n, miss, risk)) in by_part {
            t.out_parts += 1;
            t.out_slots += n;
            t.miss_slots += miss;
            t.miss_parts += u64::from(miss > 0);
            t.risk_slots += risk;
            t.risk_parts += u64::from(risk > 0);
            // A part already waiting keeps the sync of its first change: the wait counts from there.
            match self.pending.entry(p) {
                std::collections::hash_map::Entry::Occupied(_) => t.again += 1,
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(now);
                }
            }
        }
    }
}

/// Accounts one sync of heap `heap` (view heap index) into the period's tally.
pub fn account(heap: tessera_proto::ObjectId, check: &mut ReachCheck, g: Geometry, sub: &SubReach, changed: &[usize], present: u32, cum: &dyn Fn(u32) -> bool) {
    if let Ok(mut m) = TALLY.lock() {
        check.record(m.entry(heap.index()).or_default(), g, sub, changed, present, cum);
    }
}

/// The line for the period since the last call, or `None` when `check` mode synced nothing.
pub fn take_line(at_present: u64, presents: u64) -> Option<String> {
    let t = std::mem::take(&mut *TALLY.lock().ok()?);
    format_line(at_present, presents, &t)
}

/// The text of the line for the tallies of one period (one line; each heap adds a group that starts at its `heap=` token).
pub fn format_line(at_present: u64, presents: u64, tallies: &BTreeMap<u32, CheckTally>) -> Option<String> {
    if tallies.is_empty() {
        return None;
    }
    let mut s = format!("{PREFIX} at_present={at_present} presents={presents}");
    for (idx, t) in tallies {
        let _ = write!(
            s,
            " heap=#{idx:x} syncs={} parts={} parts_read={} out_parts={} out_slots={} miss_parts={} miss_slots={} risk_parts={} risk_slots={} again={} late={} late_syncs={}/{} late_1={} late_2_3={} late_4_up={} stale_end={}",
            t.syncs, t.parts, t.parts_read, t.out_parts, t.out_slots, t.miss_parts, t.miss_slots, t.risk_parts, t.risk_slots, t.again, t.late, t.late_syncs, t.late_max, t.late_1, t.late_2_3, t.late_4_up, t.stale_end
        );
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOT: u32 = 32;
    const PER_PART: u32 = (PAGE as u32) / SLOT;
    const START: u64 = 0x10_0000_0000;

    /// A heap of 16 parts, page aligned.
    fn geometry() -> Geometry {
        Geometry { start: START, count: 16 * PER_PART, slot_bytes: SLOT }
    }

    /// The title memory of the heap: one 64 KiB page per part, and a log of the parts read.
    struct Fake {
        pages: std::cell::RefCell<Vec<Vec<u8>>>,
        read: std::cell::RefCell<Vec<u64>>,
        stamps: std::cell::RefCell<Vec<u64>>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake { pages: std::cell::RefCell::new(vec![vec![0u8; PAGE as usize]; 16]), read: Default::default(), stamps: std::cell::RefCell::new(vec![1; 16]) }
        }
        /// The title writes word 0 of heap slot `slot` (its stamp changes).
        fn set(&self, slot: u32, w: u32) {
            let (p, i) = ((slot / PER_PART) as usize, (slot % PER_PART) as usize);
            self.pages.borrow_mut()[p][i * SLOT as usize..i * SLOT as usize + 4].copy_from_slice(&w.to_le_bytes());
            self.stamps.borrow_mut()[p] += 1;
        }
        fn take_read(&self) -> Vec<u64> {
            std::mem::take(&mut *self.read.borrow_mut())
        }
        fn stamp(&self, a: u64) -> Option<u64> {
            Some(self.stamps.borrow()[((a - START) / PAGE) as usize])
        }
    }

    impl PartSource for Fake {
        fn for_each_part(&self, a: u64, len: u64, f: &mut PartFn<'_>) {
            let pages = self.pages.borrow();
            let mut at = a;
            while at < a + len {
                let to = (((at / PAGE) + 1) * PAGE).min(a + len);
                let p = ((at - START) / PAGE) as usize;
                self.read.borrow_mut().push(p as u64);
                let o = (at % PAGE) as usize;
                f(at - a, to - at, Some(&pages[p][o..o + (to - at) as usize]));
                at = to;
            }
        }
    }

    /// One heap's state across syncs, driven as `sync` drives it.
    struct Heap {
        shadow: Vec<[u32; 3]>,
        stamps: Vec<u64>,
        check: ReachCheck,
        tally: CheckTally,
    }

    impl Heap {
        fn new() -> Heap {
            Heap { shadow: vec![[0; 3]; (16 * PER_PART) as usize], stamps: vec![u64::MAX; 17], check: ReachCheck::default(), tally: CheckTally::default() }
        }
        /// One sync in `mode`; returns the changed slots and the parts read.
        fn sync(&mut self, f: &Fake, mode: Mode, mut sub: SubReach, present: u32) -> (Vec<usize>, Vec<u64>) {
            let g = geometry();
            sub.settle();
            let sp = spans(mode, g, &sub);
            let mut changed = Vec::new();
            compare(f, &|a| f.stamp(a), g, true, &sp, &mut self.shadow, &mut self.stamps, &mut changed);
            let slots: Vec<usize> = changed.iter().map(|c| c.0).collect();
            if mode == Mode::Check {
                self.check.record(&mut self.tally, g, &sub, &slots, present, &|_| false);
            }
            (slots, f.take_read())
        }
    }

    /// A reach of two windows: slots 0..100 (part 0) and part 5's slots 10..20.
    fn two_windows() -> SubReach {
        let mut r = SubReach::default();
        r.add(0, 100);
        r.add(5 * PER_PART + 10, 10);
        r
    }

    #[test]
    fn mode_names() {
        assert_eq!(parse_mode("whole"), Some(Mode::Whole));
        assert_eq!(parse_mode("reach"), Some(Mode::Reach));
        assert_eq!(parse_mode("check"), Some(Mode::Check));
        assert_eq!(parse_mode("x"), None);
    }

    #[test]
    fn spans_are_whole_for_whole_check_and_heap_wide_and_page_ranges_for_reach() {
        let g = geometry();
        let total = 16 * PAGE;
        let mut r = two_windows();
        r.settle();
        assert_eq!(spans(Mode::Whole, g, &r), vec![(START, total)]);
        assert_eq!(spans(Mode::Check, g, &r), vec![(START, total)]);
        assert_eq!(spans(Mode::Reach, g, &r), vec![(START, PAGE), (START + 5 * PAGE, PAGE)]);
        let mut w = two_windows();
        w.add_whole();
        w.settle();
        assert_eq!(spans(Mode::Reach, g, &w), vec![(START, total)]);
        // An empty reach reads nothing.
        let mut e = SubReach::default();
        e.settle();
        assert!(spans(Mode::Reach, g, &e).is_empty());
        // A heap that starts inside a page: the first span starts at the heap, the last ends at its end.
        let u = Geometry { start: START + 0x3000, count: 2 * PER_PART, slot_bytes: SLOT };
        let mut r = SubReach::default();
        r.add(0, 1);
        r.add(2 * PER_PART - 1, 1);
        r.settle();
        assert_eq!(u.parts(), 3);
        assert_eq!(spans(Mode::Reach, u, &r), vec![(START + 0x3000, PAGE - 0x3000), (START + 2 * PAGE, 0x3000)]);
    }

    #[test]
    fn a_part_changed_inside_the_reach_is_read_and_its_slot_found_in_both_modes() {
        for mode in [Mode::Whole, Mode::Reach] {
            let (f, mut h) = (Fake::new(), Heap::new());
            h.sync(&f, mode, two_windows(), 0);
            f.set(7, 0xabc);
            let (changed, read) = h.sync(&f, mode, two_windows(), 0);
            assert_eq!(changed, vec![7], "{mode:?}");
            assert_eq!(h.shadow[7][0], 0xabc);
            assert!(read.contains(&0));
            assert_eq!(read.len(), if mode == Mode::Whole { 16 } else { 2 }, "{mode:?}");
        }
    }

    #[test]
    fn a_part_changed_outside_the_reach_is_left_and_picked_up_later_with_the_latest_bytes() {
        let (f, mut h) = (Fake::new(), Heap::new());
        h.sync(&f, Mode::Reach, two_windows(), 0);
        // Part 9 changes, twice, while the reach is parts 0 and 5.
        f.set(9 * PER_PART + 3, 1);
        let (changed, read) = h.sync(&f, Mode::Reach, two_windows(), 0);
        assert!(changed.is_empty() && !read.contains(&9));
        f.set(9 * PER_PART + 3, 2);
        f.set(9 * PER_PART + 4, 3);
        let (changed, read) = h.sync(&f, Mode::Reach, two_windows(), 0);
        assert!(changed.is_empty() && !read.contains(&9));
        assert_eq!(h.shadow[(9 * PER_PART + 3) as usize][0], 0, "the shadow keeps the last read");
        // A sync whose reach covers part 9 finds both slots, with the latest words.
        let mut later = SubReach::default();
        later.add(9 * PER_PART, 8);
        let (changed, read) = h.sync(&f, Mode::Reach, later, 0);
        assert_eq!(read, vec![9]);
        assert_eq!(changed, vec![(9 * PER_PART + 3) as usize, (9 * PER_PART + 4) as usize]);
        assert_eq!((h.shadow[(9 * PER_PART + 3) as usize][0], h.shadow[(9 * PER_PART + 4) as usize][0]), (2, 3));
        // Nothing is left to find: whole mode would now find nothing either.
        let (changed, _) = h.sync(&f, Mode::Whole, SubReach::default(), 0);
        assert!(changed.is_empty());
    }

    #[test]
    fn reach_then_whole_ends_in_the_same_shadow_as_whole_alone() {
        let (f, mut a, mut b) = (Fake::new(), Heap::new(), Heap::new());
        for (slot, w) in [(3u32, 1u32), (6 * PER_PART, 2), (15 * PER_PART + 1, 3), (6 * PER_PART, 4)] {
            f.set(slot, w);
            a.sync(&f, Mode::Reach, two_windows(), 0);
            b.sync(&f, Mode::Whole, two_windows(), 0);
        }
        let mut all = SubReach::default();
        all.add_whole();
        a.sync(&f, Mode::Reach, all, 0);
        assert_eq!(a.shadow, b.shadow);
    }

    #[test]
    fn a_heap_wide_reach_reads_everything() {
        let (f, mut h) = (Fake::new(), Heap::new());
        let mut r = SubReach::default();
        r.add_whole();
        f.set(14 * PER_PART + 9, 5);
        let (changed, read) = h.sync(&f, Mode::Reach, r, 0);
        assert_eq!(read.len(), 16);
        assert_eq!(changed, vec![(14 * PER_PART + 9) as usize]);
    }

    #[test]
    #[allow(clippy::needless_range_loop)]
    fn whole_mode_reads_the_same_parts_and_slots_as_the_loop_it_replaced() {
        // The loop of `sync` before this module, run on the same memory.
        let f = Fake::new();
        for (s, w) in [(0u32, 9u32), (PER_PART + 2, 8), (15 * PER_PART + 2047, 7)] {
            f.set(s, w);
        }
        let g = geometry();
        let total = u64::from(g.count) * u64::from(g.slot_bytes);
        let mut shadow = vec![[0u32; 3]; g.count as usize];
        let mut old = Vec::new();
        f.for_each_part(g.start, total, &mut |off, len, bytes| {
            let first = (off as usize).div_ceil(32);
            let last = (off as usize + len as usize) / 32;
            for slot in first..last {
                let w = crate::descriptors::read_words(&bytes.unwrap()[slot * 32 - off as usize..]);
                if shadow[slot] != w {
                    shadow[slot] = w;
                    old.push((slot, w));
                }
            }
        });
        f.take_read();
        let mut h = Heap::new();
        let mut new = Vec::new();
        let sp = spans(Mode::Whole, g, &SubReach::default());
        let c = compare(&f, &|a| f.stamp(a), g, true, &sp, &mut h.shadow, &mut h.stamps, &mut new);
        assert_eq!(new, old);
        assert_eq!(h.shadow, shadow);
        assert_eq!((c.parts, c.parts_skipped, c.slots_compared), (16, 0, u64::from(g.count)));
        // The stamp skip: nothing changed, every part is skipped.
        let c = compare(&f, &|a| f.stamp(a), g, true, &sp, &mut h.shadow, &mut h.stamps, &mut new);
        assert_eq!((c.parts, c.parts_skipped, c.slots_compared), (16, 16, 0));
    }

    #[test]
    fn check_counts_a_constructed_miss_and_the_risk_of_the_cumulative_reach() {
        let g = geometry();
        // A consistent reach covers its own slots: nothing is skipped that a window holds.
        let mut sub = SubReach::default();
        sub.add(3 * PER_PART + 5, 1);
        sub.settle();
        let (mut c, mut t) = (ReachCheck::default(), CheckTally::default());
        c.record(&mut t, g, &sub, &[(3 * PER_PART + 5) as usize], 0, &|_| false);
        assert_eq!((t.out_parts, t.miss_slots), (0, 0));
        // A constructed miss: a window past the heap's end drops out of the parts, but holds the changed slot. The counter
        // sees a changed slot of a skipped part that a window of the submission names.
        let past = g.count + 10;
        let mut bad = SubReach::default();
        bad.add(past, 5);
        bad.settle();
        let mut t = CheckTally::default();
        c.record(&mut t, g, &bad, &[past as usize], 0, &|_| false);
        assert_eq!((t.out_parts, t.out_slots, t.miss_parts, t.miss_slots), (1, 1, 1, 1));
        // Risk: a changed slot in a skipped part that the cumulative reach holds.
        let mut none = SubReach::default();
        none.settle();
        let mut t = CheckTally::default();
        let cum_slot = 3 * PER_PART + 5;
        c.record(&mut t, g, &none, &[cum_slot as usize, (4 * PER_PART) as usize], 0, &|s| s == cum_slot);
        assert_eq!((t.out_parts, t.out_slots, t.miss_slots, t.risk_slots, t.risk_parts), (2, 2, 0, 1, 1));
    }

    #[test]
    fn check_counts_a_late_pickup_a_repeat_and_what_is_left_at_the_end_of_the_present() {
        let (f, mut h) = (Fake::new(), Heap::new());
        h.sync(&f, Mode::Check, two_windows(), 1);
        // Part 9 changes outside the reach (sync 2), changes again (sync 3), and is covered at sync 5: it waited 3 syncs.
        f.set(9 * PER_PART, 1);
        h.sync(&f, Mode::Check, two_windows(), 1);
        f.set(9 * PER_PART + 1, 2);
        h.sync(&f, Mode::Check, two_windows(), 1);
        h.sync(&f, Mode::Check, two_windows(), 1);
        let mut cover = SubReach::default();
        cover.add(9 * PER_PART, 4);
        h.sync(&f, Mode::Check, cover, 1);
        let t = h.tally.clone();
        assert_eq!((t.syncs, t.out_parts, t.out_slots, t.again), (5, 2, 2, 1));
        assert_eq!((t.late, t.late_syncs, t.late_max, t.late_2_3, t.late_1, t.late_4_up), (1, 3, 3, 1, 0, 0));
        assert_eq!((t.miss_slots, t.miss_parts, t.stale_end), (0, 0, 0));
        // Part 12 changes outside every reach and the present ends.
        f.set(12 * PER_PART, 3);
        h.sync(&f, Mode::Check, two_windows(), 1);
        h.sync(&f, Mode::Check, two_windows(), 2);
        assert_eq!(h.tally.stale_end, 1);
        // Seven syncs: five of two parts, the cover sync of one part, and the last of two.
        assert_eq!((h.tally.syncs, h.tally.parts, h.tally.parts_read), (7, 7 * 16, 2 + 2 + 2 + 2 + 1 + 2 + 2));
    }

    #[test]
    fn the_line_has_one_group_per_heap_and_no_newline() {
        let mut m = BTreeMap::new();
        m.insert(
            2,
            CheckTally { syncs: 5, parts: 80, parts_read: 10, out_parts: 2, out_slots: 2, risk_slots: 1, risk_parts: 1, again: 1, late: 1, late_syncs: 3, late_max: 3, late_2_3: 1, stale_end: 1, ..Default::default() },
        );
        let line = format_line(61, 60, &m).expect("a line");
        assert_eq!(
            line,
            "tessera-reach-check: at_present=61 presents=60 heap=#2 syncs=5 parts=80 parts_read=10 out_parts=2 out_slots=2 miss_parts=0 miss_slots=0 risk_parts=1 risk_slots=1 again=1 late=1 late_syncs=3/3 late_1=0 late_2_3=1 late_4_up=0 stale_end=1"
        );
        assert!(format_line(1, 60, &BTreeMap::new()).is_none());
    }
}
