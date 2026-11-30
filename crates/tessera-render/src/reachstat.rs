//! Whether the reach set of a submission could bound the descriptor heap read: two counters per view heap, printed per period as
//! one `tessera-reach:` line (the same period as `tessera-cost:` and `tessera-stage:`, `TESSERA_LIVE_COST_EVERY`).
//!
//! Descriptor sync stages the whole heap span at every submission. The renderer also knows, per submission, the root-table windows
//! its draws can touch (`reach.rs`). This module measures, without the draw log and without reading anything extra:
//!
//! - how many syncs had a heap-wide reach and how many a bounded one, and how large the bounded reaches were, in console
//!   descriptor slots and in 64 KiB copy-stage slots ("parts") against the heap's total;
//! - of the copy-stage slots the stage found changed while the submission staged the heap (the `DescHeap` site), how many lay
//!   inside the submission's reach and how many outside it. A changed part outside the reach is one a reach-bounded read would
//!   skip now and have to pick up later. A part counts as inside when any window of the reach touches it;
//! - of the changed re-reads of a present (`reread_changed`), the spread over the heap's parts.
//!
//! The reach used here is the submission's own: the windows of the translated recordings of that `Execute` (`tr.reach` in
//! `submit.rs`), built with the same `reach::window` rule as the engine's cumulative [`crate::reach::Reach`]. The cumulative
//! set only grows, and once a heap-wide shader ran it answers "whole" for the rest of the run (`cum_whole` counts those syncs).
//!
//! Cost: the stage notes one record per changed part while armed (a relaxed load per slot read, a lock and a push per changed
//! slot); the submission collects one window per reach entry (a push); each sync sorts and merges the windows of its heap and
//! walks the changed parts of the submission. `TESSERA_REACH_STAT=0` turns the notes and the line off.
//!
//! // shortcut: changed parts are noted only while the current site is `DescHeap` (the heap comparison and the root-table
//! reads under that name). A heap part another site (a vertex or root view that lies inside the heap's memory) staged first in
//! the same submission is not counted as changed here, because that site's own counters take it.

use crate::world::PAGE;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use tessera_proto::ObjectId;

/// The first word of the line, for `grep`.
pub const PREFIX: &str = "tessera-reach:";
/// Ranges of changed re-reads the line lists.
pub const MAX_RANGES: usize = 8;

/// `TESSERA_REACH_STAT=0` turns the counters off.
pub fn enabled() -> bool {
    static E: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *E.get_or_init(|| std::env::var("TESSERA_REACH_STAT").map_or(true, |v| v != "0"))
}

static ARMED: AtomicBool = AtomicBool::new(false);
/// Parts found changed since the last [`arm`]: (title address of the copy-stage slot, a changed re-read).
static FOUND: Mutex<Vec<(u64, bool)>> = Mutex::new(Vec::new());
static TALLY: Mutex<BTreeMap<u32, HeapTally>> = Mutex::new(BTreeMap::new());

/// Starts noting changed copy-stage slots of the `DescHeap` site (call at the start of a submission).
pub fn arm() {
    if !enabled() {
        return;
    }
    if let Ok(mut f) = FOUND.lock() {
        f.clear();
    }
    ARMED.store(true, Ordering::Relaxed);
}

/// Stops noting and drops what was not accounted.
pub fn disarm() {
    ARMED.store(false, Ordering::Relaxed);
    if let Ok(mut f) = FOUND.lock() {
        f.clear();
    }
}

/// True between [`arm`] and [`disarm`].
#[inline]
pub fn armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

/// Notes one copy-stage slot at title address `at` that the stage found changed; `reread` when it is a changed re-read.
pub fn note_changed(at: u64, reread: bool) {
    if let Ok(mut f) = FOUND.lock() {
        f.push((at, reread));
    }
}

/// Where a view heap lies in the copy stage's 64 KiB slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Title address of descriptor slot 0.
    pub start: u64,
    /// Console descriptor slots.
    pub count: u32,
    /// Console bytes per descriptor slot.
    pub slot_bytes: u32,
}

impl Geometry {
    /// Copy-stage slots (64 KiB) the heap's span touches.
    pub fn parts(&self) -> u32 {
        let bytes = u64::from(self.count) * u64::from(self.slot_bytes);
        if bytes == 0 { 0 } else { ((self.start % PAGE + bytes - 1) / PAGE + 1) as u32 }
    }

    /// The part that holds descriptor slot `slot`.
    pub fn part_of_slot(&self, slot: u32) -> u32 {
        ((self.start % PAGE + u64::from(slot) * u64::from(self.slot_bytes)) / PAGE) as u32
    }

    /// The part that holds title address `a` (`None` outside the heap's parts).
    pub fn part_of_addr(&self, a: u64) -> Option<u32> {
        let p = (a / PAGE).checked_sub(self.start / PAGE)?;
        (p < u64::from(self.parts())).then_some(p as u32)
    }
}

/// The reach of one submission in one view heap, in console descriptor slots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubReach {
    /// A shader names the whole resource heap.
    pub whole: bool,
    ranges: Vec<(u32, u32)>,
}

impl SubReach {
    /// Notes slots `[first, first + len)`.
    pub fn add(&mut self, first: u32, len: u32) {
        if len > 0 {
            self.ranges.push((first, first.saturating_add(len)));
        }
    }

    /// Notes the whole heap.
    pub fn add_whole(&mut self) {
        self.whole = true;
    }

    /// Sorts and merges the windows.
    pub(crate) fn settle(&mut self) {
        self.ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(self.ranges.len());
        for &(s, e) in &self.ranges {
            match merged.last_mut() {
                Some(l) if s <= l.1 => l.1 = l.1.max(e),
                _ => merged.push((s, e)),
            }
        }
        self.ranges = merged;
    }

    /// Descriptor slots reached (after [`SubReach::settle`]; the heap's count when the reach is whole).
    fn slots(&self, count: u32) -> u64 {
        if self.whole {
            return u64::from(count);
        }
        self.ranges.iter().map(|&(s, e)| u64::from(e.min(count).saturating_sub(s.min(count)))).sum()
    }

    /// True when a window of the reach holds descriptor slot `slot` (after [`SubReach::settle`]; a whole reach holds every slot).
    pub(crate) fn contains_slot(&self, slot: u32) -> bool {
        if self.whole {
            return true;
        }
        let i = self.ranges.partition_point(|&(s, _)| s <= slot);
        i > 0 && slot < self.ranges[i - 1].1
    }

    /// The parts the windows touch, as sorted merged `[first, end)` (after [`SubReach::settle`]).
    pub(crate) fn part_ranges(&self, g: Geometry) -> Vec<(u32, u32)> {
        if self.whole {
            return vec![(0, g.parts())];
        }
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(self.ranges.len());
        for &(s, e) in &self.ranges {
            let e = e.min(g.count);
            if s >= e {
                continue;
            }
            let (a, b) = (g.part_of_slot(s), g.part_of_slot(e - 1) + 1);
            match out.last_mut() {
                Some(l) if a <= l.1 => l.1 = l.1.max(b),
                _ => out.push((a, b)),
            }
        }
        out
    }
}

/// The reach of every view heap one submission named.
#[derive(Default)]
pub struct SubmissionReach {
    heaps: HashMap<ObjectId, SubReach>,
}

impl SubmissionReach {
    /// Notes slots `[first, first + len)` of `heap`.
    pub fn add(&mut self, heap: ObjectId, first: u32, len: u32) {
        self.heaps.entry(heap).or_default().add(first, len);
    }

    /// Notes the whole of `heap`.
    pub fn add_whole(&mut self, heap: ObjectId) {
        self.heaps.entry(heap).or_default().add_whole();
    }

    /// Takes the reach of `heap` (empty when the submission named none).
    pub fn take(&mut self, heap: ObjectId) -> SubReach {
        self.heaps.remove(&heap).unwrap_or_default()
    }
}

/// A run of adjacent parts with changed re-reads: first part, last part, events.
pub type RrRange = (u32, u32, u64);

/// The counters of one view heap for one period.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeapTally {
    /// Descriptor slots of the heap (last seen).
    pub heap_slots: u32,
    /// Copy-stage slots of the heap (last seen).
    pub heap_parts: u32,
    /// Syncs done.
    pub syncs: u64,
    /// Syncs whose submission reach was heap-wide.
    pub whole_syncs: u64,
    /// Syncs whose submission reach was a set of windows.
    pub bounded_syncs: u64,
    /// Of them, syncs whose reach was empty.
    pub empty_syncs: u64,
    /// Syncs at which the engine's cumulative reach already counted the heap whole.
    pub cum_whole_syncs: u64,
    /// Bounded reaches: descriptor slots, sum and maximum.
    pub reach_slots_sum: u64,
    pub reach_slots_max: u64,
    /// Bounded reaches: parts touched, sum and maximum.
    pub reach_parts_sum: u64,
    pub reach_parts_max: u64,
    /// Changed parts at heap-wide syncs.
    pub changed_whole: u64,
    /// Changed parts at bounded syncs, inside and outside the reach.
    pub changed_in: u64,
    pub changed_out: u64,
    /// The same for changed re-reads.
    pub rr_whole: u64,
    pub rr_in: u64,
    pub rr_out: u64,
    /// Changed re-reads per part.
    pub rr_hist: Vec<u32>,
}

impl HeapTally {
    /// Accounts one sync: the submission's `reach`, and the parts the stage found changed (part number, changed re-read).
    pub fn record(&mut self, g: Geometry, reach: &mut SubReach, found: &[(u32, bool)], cum_whole: bool) {
        reach.settle();
        let parts = g.parts();
        self.heap_slots = g.count;
        self.heap_parts = parts;
        self.syncs += 1;
        self.cum_whole_syncs += u64::from(cum_whole);
        let pr = reach.part_ranges(g);
        if reach.whole {
            self.whole_syncs += 1;
        } else {
            self.bounded_syncs += 1;
            self.empty_syncs += u64::from(pr.is_empty());
            let slots = reach.slots(g.count);
            let touched: u64 = pr.iter().map(|&(a, b)| u64::from(b - a)).sum();
            self.reach_slots_sum += slots;
            self.reach_slots_max = self.reach_slots_max.max(slots);
            self.reach_parts_sum += touched;
            self.reach_parts_max = self.reach_parts_max.max(touched);
        }
        for &(p, rr) in found {
            if p >= parts {
                continue;
            }
            let inside = pr.partition_point(|&(a, _)| a <= p).checked_sub(1).is_some_and(|i| p < pr[i].1);
            match (reach.whole, inside) {
                (true, _) => {
                    self.changed_whole += 1;
                    self.rr_whole += u64::from(rr);
                }
                (false, true) => {
                    self.changed_in += 1;
                    self.rr_in += u64::from(rr);
                }
                (false, false) => {
                    self.changed_out += 1;
                    self.rr_out += u64::from(rr);
                }
            }
            if rr {
                if self.rr_hist.len() < parts as usize {
                    self.rr_hist.resize(parts as usize, 0);
                }
                self.rr_hist[p as usize] += 1;
            }
        }
    }

    /// The changed re-reads as ranges of adjacent parts `(first, last, events)`, at most [`MAX_RANGES`] (the ones with the most
    /// events, in part order), and what the others held: `(ranges left out, events in them)`.
    pub fn rr_ranges(&self) -> (Vec<RrRange>, (usize, u64)) {
        let mut all: Vec<RrRange> = Vec::new();
        for (p, &n) in self.rr_hist.iter().enumerate() {
            if n == 0 {
                continue;
            }
            match all.last_mut() {
                Some(l) if l.1 + 1 == p as u32 => {
                    l.1 = p as u32;
                    l.2 += u64::from(n);
                }
                _ => all.push((p as u32, p as u32, u64::from(n))),
            }
        }
        if all.len() <= MAX_RANGES {
            return (all, (0, 0));
        }
        let mut order: Vec<usize> = (0..all.len()).collect();
        order.sort_by(|&a, &b| all[b].2.cmp(&all[a].2).then(a.cmp(&b)));
        let rest = &order[MAX_RANGES..];
        let left = (rest.len(), rest.iter().map(|&i| all[i].2).sum());
        let mut keep: Vec<usize> = order[..MAX_RANGES].to_vec();
        keep.sort_unstable();
        (keep.into_iter().map(|i| all[i]).collect(), left)
    }
}

/// Accounts one sync of heap `heap` (view heap index only matters for the line): takes the parts the stage found changed inside the
/// heap's span since [`arm`] and the reach of the submission.
pub fn account(heap: ObjectId, g: Geometry, reach: &mut SubReach, cum_whole: bool) {
    if !armed() {
        return;
    }
    let mut found: Vec<(u32, bool)> = Vec::new();
    if let Ok(mut f) = FOUND.lock() {
        f.retain(|&(a, rr)| match g.part_of_addr(a) {
            Some(p) => {
                found.push((p, rr));
                false
            }
            None => true,
        });
    }
    if let Ok(mut t) = TALLY.lock() {
        t.entry(heap.index()).or_default().record(g, reach, &found, cum_whole);
    }
}

/// The line for the period since the last call, or `None` when no heap was synced. One line; each heap adds a group that starts
/// at its `heap=` token.
pub fn take_line(at_present: u64, presents: u64) -> Option<String> {
    let t = std::mem::take(&mut *TALLY.lock().ok()?);
    format_line(at_present, presents, &t)
}

/// The text of the line for the tallies of one period.
pub fn format_line(at_present: u64, presents: u64, tallies: &BTreeMap<u32, HeapTally>) -> Option<String> {
    if tallies.is_empty() {
        return None;
    }
    let mut s = format!("{PREFIX} at_present={at_present} presents={presents}");
    for (idx, t) in tallies {
        let (ranges, (left, left_events)) = t.rr_ranges();
        let _ = write!(
            s,
            " heap=#{idx:x} heap_slots={} parts={} syncs={} whole={} bounded={} empty={} cum_whole={} reach_slots={}/{} reach_parts={}/{} changed_whole={} changed_in={} changed_out={} rr_whole={} rr_in={} rr_out={} rr_ranges=",
            t.heap_slots,
            t.heap_parts,
            t.syncs,
            t.whole_syncs,
            t.bounded_syncs,
            t.empty_syncs,
            t.cum_whole_syncs,
            t.reach_slots_sum,
            t.reach_slots_max,
            t.reach_parts_sum,
            t.reach_parts_max,
            t.changed_whole,
            t.changed_in,
            t.changed_out,
            t.rr_whole,
            t.rr_in,
            t.rr_out
        );
        if ranges.is_empty() {
            s.push('-');
        }
        for (i, (a, b, n)) in ranges.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            if a == b {
                let _ = write!(s, "{a}:{n}");
            } else {
                let _ = write!(s, "{a}-{b}:{n}");
            }
        }
        let _ = write!(s, " rr_rest={left}/{left_events}");
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_proto::ObjectKind;

    /// 608 parts of 2,048 console slots (32 bytes each), page aligned.
    fn geometry() -> Geometry {
        Geometry { start: 0x10_0000_0000, count: 608 * 2048, slot_bytes: 32 }
    }

    fn two_windows() -> SubReach {
        let mut r = SubReach::default();
        // Parts 0 and 10 (the second window starts inside part 10 and ends inside part 10).
        r.add(0, 100);
        r.add(10 * 2048 + 5, 200);
        r
    }

    #[test]
    fn geometry_counts_parts_for_aligned_and_unaligned_heaps() {
        let g = geometry();
        assert_eq!(g.parts(), 608);
        assert_eq!(g.part_of_slot(2047), 0);
        assert_eq!(g.part_of_slot(2048), 1);
        assert_eq!(g.part_of_addr(g.start + 3 * PAGE + 7), Some(3));
        assert_eq!(g.part_of_addr(g.start + 608 * PAGE), None);
        assert_eq!(g.part_of_addr(g.start - 1), None);
        // Starting 0x3000 into a part, the same bytes spill into one more part.
        let u = Geometry { start: g.start + 0x3000, ..g };
        assert_eq!(u.parts(), 609);
        assert_eq!(u.part_of_slot(0), 0);
        assert_eq!(u.part_of_slot((PAGE as u32 - 0x3000) / 32), 1);
    }

    #[test]
    fn a_reach_of_two_windows_splits_changed_parts_into_inside_and_outside() {
        let g = geometry();
        let mut t = HeapTally::default();
        let mut r = two_windows();
        // Changed parts: 0 and 10 inside; 11 and 300 outside (300 is a changed re-read).
        t.record(g, &mut r, &[(0, false), (10, false), (11, false), (300, true)], false);
        assert_eq!((t.syncs, t.whole_syncs, t.bounded_syncs, t.empty_syncs), (1, 0, 1, 0));
        assert_eq!((t.reach_slots_sum, t.reach_slots_max), (300, 300));
        assert_eq!((t.reach_parts_sum, t.reach_parts_max), (2, 2));
        assert_eq!((t.changed_in, t.changed_out, t.changed_whole), (2, 2, 0));
        assert_eq!((t.rr_in, t.rr_out, t.rr_whole), (0, 1, 0));
        assert_eq!((t.heap_slots, t.heap_parts), (608 * 2048, 608));
    }

    #[test]
    fn a_heap_wide_reach_counts_every_changed_part_as_whole() {
        let g = geometry();
        let mut t = HeapTally::default();
        let mut r = two_windows();
        r.add_whole();
        t.record(g, &mut r, &[(0, false), (300, true), (9999, true)], true);
        assert_eq!((t.syncs, t.whole_syncs, t.bounded_syncs, t.cum_whole_syncs), (1, 1, 0, 1));
        // A part number past the heap is dropped.
        assert_eq!((t.changed_whole, t.changed_in, t.changed_out, t.rr_whole), (2, 0, 0, 1));
        assert_eq!((t.reach_slots_sum, t.reach_parts_sum), (0, 0));
    }

    #[test]
    fn an_empty_bounded_reach_puts_every_changed_part_outside() {
        let mut t = HeapTally::default();
        let mut r = SubReach::default();
        t.record(geometry(), &mut r, &[(1, false), (2, true)], false);
        assert_eq!((t.bounded_syncs, t.empty_syncs, t.changed_in, t.changed_out, t.rr_out), (1, 1, 0, 2, 1));
    }

    #[test]
    fn overlapping_windows_are_merged_and_parts_are_not_counted_twice() {
        let g = geometry();
        let mut r = SubReach::default();
        // Three windows in part 4 and the start of part 5, one apart in part 7.
        r.add(4 * 2048, 100);
        r.add(4 * 2048 + 50, 100);
        r.add(5 * 2048 - 10, 20);
        r.add(7 * 2048, 1);
        let mut t = HeapTally::default();
        t.record(g, &mut r, &[(5, false), (6, false)], false);
        assert_eq!((t.reach_parts_sum, t.reach_slots_sum), (3, 171));
        assert_eq!((t.changed_in, t.changed_out), (1, 1));
    }

    #[test]
    fn changed_rereads_group_into_adjacent_ranges_and_the_line_shows_the_most_counted_eight() {
        let g = geometry();
        let mut t = HeapTally::default();
        let mut r = SubReach::default();
        r.add_whole();
        // Part 20 twice, 21 once, 22 once (one range, 4 events); 100 and 102 on their own.
        t.record(g, &mut r, &[(20, true), (21, true), (22, true), (20, true), (100, true), (102, true)], false);
        assert_eq!(t.rr_ranges(), (vec![(20, 22, 4), (100, 100, 1), (102, 102, 1)], (0, 0)));
        // Ten single-part ranges: the line keeps the eight with the most events, in part order.
        let mut u = HeapTally::default();
        let found: Vec<(u32, bool)> = (0..10).map(|i| (i * 2, true)).chain([(4, true), (6, true)]).collect();
        let mut r = SubReach::default();
        r.add_whole();
        u.record(g, &mut r, &found, false);
        let (ranges, left) = u.rr_ranges();
        assert_eq!(ranges.len(), MAX_RANGES);
        assert_eq!(left, (2, 2));
        assert_eq!(ranges[1], (2, 2, 1));
        assert_eq!(ranges[2], (4, 4, 2));
        assert!(ranges.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn the_line_has_one_group_per_heap_and_no_newline() {
        let g = geometry();
        let mut t = HeapTally::default();
        let mut r = two_windows();
        t.record(g, &mut r, &[(0, false), (11, true), (12, true), (300, true)], false);
        let mut w = SubReach::default();
        w.add_whole();
        t.record(g, &mut w, &[(5, false)], true);
        let mut m = BTreeMap::new();
        m.insert(ObjectId::new(ObjectKind::DescriptorHeap, 2).unwrap().index(), t);
        let line = format_line(61, 60, &m).expect("a line");
        assert_eq!(
            line,
            "tessera-reach: at_present=61 presents=60 heap=#2 heap_slots=1245184 parts=608 syncs=2 whole=1 bounded=1 empty=0 cum_whole=1 reach_slots=300/300 reach_parts=2/2 changed_whole=1 changed_in=1 changed_out=3 rr_whole=0 rr_in=0 rr_out=3 rr_ranges=11-12:2,300:1 rr_rest=0/0"
        );
        assert!(!line.contains('\n'));
        assert!(format_line(1, 60, &BTreeMap::new()).is_none());
    }

    #[test]
    fn account_takes_only_the_parts_inside_the_heap_and_leaves_the_rest() {
        let g = geometry();
        let heap = ObjectId::new(ObjectKind::DescriptorHeap, 7).unwrap();
        let _ = take_line(0, 0);
        ARMED.store(true, Ordering::Relaxed);
        FOUND.lock().unwrap().clear();
        note_changed(g.start + 2 * PAGE, true);
        note_changed(g.start + 700 * PAGE, false);
        let mut r = SubReach::default();
        r.add(0, 10);
        account(heap, g, &mut r, false);
        assert_eq!(FOUND.lock().unwrap().len(), 1);
        let line = take_line(1, 1).expect("a line");
        assert!(line.contains(" heap=#7 ") && line.contains(" changed_out=1 ") && line.contains(" rr_ranges=2:1 "), "{line}");
        disarm();
        assert!(!armed());
    }
}
