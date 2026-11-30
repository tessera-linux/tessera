//! The copy stage's table of what it has read: per 64 KiB slot, when it was last staged, what its title bytes hashed to, and
//! which page it showed then. The rules that decide whether a slot is read again live here, apart from the memory, so tests
//! drive them with a fake source.
//!
//! # Two clocks
//!
//! - The **submission epoch** (`World::begin_submission`, one per `Execute`): a slot is staged at most once in an epoch.
//! - The **present generation** (`World::begin_present`, one per `Present`): with [`StagePer`] set to `present` for the calling
//!   site, a slot that was read in an earlier submission of the same present, shows the same page as then and was readable is
//!   not read again.
//!
//! // shortcut: the once-per-present rule serves a slot as it was at its first read in the present. A title write to that slot
//! in a later submission of the same present is seen one present late. The counters `reread` and `reread_changed` of
//! `tessera-stage:` say how many slots that would be. Slots the renderer wrote itself ([`SeenTable::invalidate`]), slots that
//! are unreadable, and slots that show another page than at the last read are read again whatever the switch says.
//!
//! # Covered ranges
//!
//! After a staging call every slot of its range is staged in the epoch. The table keeps those ranges as a sorted list of
//! disjoint intervals, so a later call for a range inside one of them answers after one binary search and no slot is visited
//! ([`SeenTable::covered`]). The list is cleared with the epoch. It changes no decision: a slot is covered only when its entry
//! carries the epoch.

use crate::sites::Site;
use std::ops::Range;

/// What the stage knows about one slot. All zero: never staged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// The submission epoch of the last staging (0: never).
    pub epoch: u32,
    /// The present generation of the last read (0: none, or the renderer wrote the slot since).
    pub present: u32,
    /// The page id plus one the slot showed after the last read (0: none).
    pub id: u32,
    /// Counts the changes of what the slot's pool page holds (a copy, a zero page, an unmap, a renderer write).
    pub ver: u32,
    /// Hash of the title bytes of the last copy (0: none, or the slot could not be read).
    pub hash: u64,
}

/// More intervals than this are not kept (the rest of the epoch's calls take the slot-by-slot path).
const MAX_COVERED: usize = 4096;

/// The table.
#[derive(Debug)]
pub struct SeenTable {
    entries: Vec<Seen>,
    epoch: u32,
    present: u32,
    /// Sorted disjoint inclusive intervals of slots staged in this epoch.
    covered: Vec<(u32, u32)>,
    /// Use `covered` (`TESSERA_STAGE_COVER=0` turns it off).
    cover: bool,
}

fn bump(x: u32) -> u32 {
    let n = x.wrapping_add(1);
    if n == 0 { 1 } else { n }
}

impl SeenTable {
    /// An empty table; `cover` turns the covered-range shortcut on.
    pub fn new(cover: bool) -> SeenTable {
        SeenTable { entries: Vec::new(), epoch: 1, present: 1, covered: Vec::new(), cover }
    }

    /// The current submission epoch.
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// The current present generation.
    pub fn present_gen(&self) -> u32 {
        self.present
    }

    /// Starts a submission: every slot is stale again.
    pub fn begin_submission(&mut self) {
        self.epoch = bump(self.epoch);
        self.covered.clear();
    }

    /// Starts a present.
    pub fn begin_present(&mut self) {
        self.present = bump(self.present);
    }

    /// A mapping transition can change the source even when the staged page id stays the same.
    pub fn mappings_changed(&mut self, slots: Range<usize>) {
        let end = slots.end.min(self.entries.len());
        if let Some(entries) = self.entries.get_mut(slots.start..end) {
            for e in entries {
                *e = Seen { ver: e.ver, ..Seen::default() };
            }
            self.covered.clear();
        }
    }

    /// The entry of slot `s` (all zero when none).
    pub fn get(&self, s: usize) -> Seen {
        self.entries.get(s).copied().unwrap_or_default()
    }

    /// True when slot `s` was staged in this epoch.
    pub fn staged(&self, s: usize) -> bool {
        self.entries.get(s).is_some_and(|e| e.epoch == self.epoch)
    }

    /// Counts slot `s` as staged in this epoch without reading it, when it has been staged before (the skip of quiet slots).
    pub fn mark_staged(&mut self, s: usize) {
        let epoch = self.epoch;
        if let Some(e) = self.entries.get_mut(s)
            && e.epoch != 0
        {
            e.epoch = epoch;
        }
    }

    /// True when every slot of `[first, last]` is inside one covered interval (so nothing in it needs staging).
    pub fn covered(&self, first: usize, last: usize) -> bool {
        if !self.cover {
            return false;
        }
        let (f, l) = (first as u32, last as u32);
        let i = self.covered.partition_point(|iv| iv.0 <= f);
        i > 0 && self.covered[i - 1].1 >= l
    }

    /// Notes that every slot of `[first, last]` is staged in this epoch.
    pub fn mark_covered(&mut self, first: usize, last: usize) {
        if !self.cover {
            return;
        }
        let (mut lo, mut hi) = (first as u32, last as u32);
        // The first interval that touches or overlaps the new one.
        let i = self.covered.partition_point(|iv| iv.1.saturating_add(1) < lo);
        let mut j = i;
        while j < self.covered.len() && self.covered[j].0 <= hi.saturating_add(1) {
            lo = lo.min(self.covered[j].0);
            hi = hi.max(self.covered[j].1);
            j += 1;
        }
        if i == j && self.covered.len() >= MAX_COVERED {
            return;
        }
        self.covered.splice(i..j, [(lo, hi)]);
    }

    /// The next run of slots to read in `[from, last]`: slots not staged in this epoch, at most `max_run` of them in a row.
    /// With `per_present`, a stale slot that was read in an earlier submission of this present, shows the page `id_of` says it
    /// showed then, and was readable, is counted as staged instead (and `served` grows by one): it is not read again.
    pub fn next_run(&mut self, from: usize, last: usize, max_run: usize, per_present: bool, id_of: &dyn Fn(usize) -> u32, served: &mut u64) -> Option<(usize, usize)> {
        let mut fresh = |t: &mut SeenTable, s: usize| -> bool {
            let e = t.get(s);
            if e.epoch == t.epoch {
                return false;
            }
            if per_present && t.can_serve(s, e, id_of) {
                t.entries[s].epoch = t.epoch;
                *served += 1;
                return false;
            }
            true
        };
        let mut s = from;
        while s <= last && !fresh(self, s) {
            s += 1;
        }
        if s > last {
            return None;
        }
        let mut e = s;
        while e < last && e - s + 1 < max_run && fresh(self, e + 1) {
            e += 1;
        }
        Some((s, e))
    }

    /// Counts consecutive slots that need reads without updating the table or the served count.
    pub fn read_prefix(&self, slots: Range<usize>, per_present: bool, id_of: &dyn Fn(usize) -> u32) -> usize {
        slots.take_while(|&s| {
            let e = self.get(s);
            e.epoch != self.epoch && !(per_present && self.can_serve(s, e, id_of))
        }).count()
    }

    fn can_serve(&self, s: usize, e: Seen, id_of: &dyn Fn(usize) -> u32) -> bool {
        e.present == self.present && e.hash != 0 && e.id != 0 && e.id == id_of(s)
    }

    /// Records the result of reading slot `s`: it shows page id plus one `id`, its title bytes hashed to `hash` (0: none) and the
    /// pool page changed when `changed`.
    pub fn record(&mut self, s: usize, id: u32, hash: u64, changed: bool) {
        if s >= self.entries.len() {
            self.entries.resize(s + 1, Seen::default());
        }
        let (epoch, present) = (self.epoch, self.present);
        let e = &mut self.entries[s];
        e.epoch = epoch;
        e.present = present;
        e.id = id;
        e.hash = hash;
        if changed {
            e.ver = bump(e.ver);
        }
    }

    /// The renderer wrote slots `[first, last]` itself: the next staging reads them whatever the switch says, and their stamp
    /// changes.
    pub fn invalidate(&mut self, first: usize, last: usize) {
        if first >= self.entries.len() {
            return;
        }
        let end = last.min(self.entries.len() - 1);
        for e in &mut self.entries[first..=end] {
            e.present = 0;
            e.ver = bump(e.ver);
        }
    }

    /// What `s` was before a read that is about to happen: the hash of its last copy and, when it was read earlier in this
    /// present (and readable then), the page id it showed.
    pub fn before_read(&self, s: usize) -> (u64, Option<u32>) {
        let e = self.get(s);
        (e.hash, (e.present == self.present && e.hash != 0).then_some(e.id))
    }
}

/// Which sites stage once per present (`TESSERA_STAGE_PER`, `TESSERA_STAGE_PER_PRESENT_SITES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct StagePer {
    mask: u32,
}

impl StagePer {
    /// Once per submission everywhere (the default).
    pub fn submission() -> StagePer {
        StagePer { mask: 0 }
    }

    /// Reads the two switches. `per` is `present` or `submission` (anything else is `submission`); `sites` is a comma list of
    /// site names that narrows `present` to those sites (empty or absent: every site). Names that are not sites are returned
    /// in the second value.
    pub fn parse(per: Option<&str>, sites: Option<&str>) -> (StagePer, Vec<String>) {
        let mut bad = Vec::new();
        if per.map(str::trim) != Some("present") {
            if let Some(p) = per.map(str::trim).filter(|p| !p.is_empty() && *p != "submission") {
                bad.push(format!("TESSERA_STAGE_PER={p}"));
            }
            return (StagePer::submission(), bad);
        }
        let list: Vec<&str> = sites.unwrap_or("").split(',').map(str::trim).filter(|n| !n.is_empty()).collect();
        if list.is_empty() {
            return (StagePer { mask: (1u32 << crate::sites::COUNT) - 1 }, bad);
        }
        let mut mask = 0;
        for n in list {
            match Site::from_name(n) {
                Some(s) => mask |= 1 << s as usize,
                None => bad.push(format!("site {n}")),
            }
        }
        (StagePer { mask }, bad)
    }

    /// From the environment; a bad value is reported once on stderr.
    pub fn from_env() -> StagePer {
        let (p, bad) = StagePer::parse(std::env::var("TESSERA_STAGE_PER").ok().as_deref(), std::env::var("TESSERA_STAGE_PER_PRESENT_SITES").ok().as_deref());
        for b in bad {
            eprintln!("tessera: the copy stage does not know {b}; ignored");
        }
        if p.any() {
            eprintln!("tessera: copy stage once per present for: {}", p.names().join(","));
        }
        p
    }

    /// True when any site stages once per present.
    pub fn any(self) -> bool {
        self.mask != 0
    }

    /// True when calls named `site` stage once per present.
    pub fn applies(self, site: Site) -> bool {
        self.mask >> site as usize & 1 != 0
    }

    /// The names of the sites it applies to.
    pub fn names(self) -> Vec<&'static str> {
        Site::ALL.iter().filter(|s| self.applies(**s)).map(|s| s.name()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: usize = 4;

    /// A fake title memory: per slot a value (its bytes), a page id shown and a flag for "unreadable". The stage below mirrors
    /// `World::stage` and `stage_run` with the table calls in the same order.
    struct Sim {
        t: SeenTable,
        value: Vec<u64>,
        id: Vec<u32>,
        unreadable: Vec<bool>,
        per: bool,
        /// Reads of title bytes.
        reads: Vec<usize>,
        reread: u64,
        reread_changed: u64,
        served: u64,
        /// What the "pool" holds per slot.
        pool: Vec<u64>,
    }

    impl Sim {
        fn new(n: usize, cover: bool, per: bool) -> Sim {
            Sim { t: SeenTable::new(cover), value: vec![0; n], id: (1..=n as u32).collect(), unreadable: vec![false; n], per, reads: Vec::new(), reread: 0, reread_changed: 0, served: 0, pool: vec![0; n] }
        }

        fn stage(&mut self, first: usize, last: usize) {
            if self.t.covered(first, last) {
                return;
            }
            let ids = self.id.clone();
            let mut s = first;
            while let Some((a, b)) = self.t.next_run(s, last, RUN, self.per, &|x| ids[x], &mut self.served) {
                for si in a..=b {
                    self.reads.push(si);
                    if self.unreadable[si] {
                        self.t.record(si, 0, 0, true);
                        continue;
                    }
                    let h = self.value[si] | 1 << 40;
                    let (prev, earlier) = self.t.before_read(si);
                    if let Some(then) = earlier {
                        self.reread += 1;
                        if then == self.id[si] && prev != h {
                            self.reread_changed += 1;
                        }
                    }
                    let changed = prev != h;
                    if changed {
                        self.pool[si] = self.value[si];
                    }
                    self.t.record(si, self.id[si], h, changed);
                }
                s = b + 1;
            }
            self.t.mark_covered(first, last);
        }
    }

    #[test]
    fn a_slot_is_read_once_per_submission_and_again_in_the_next() {
        let mut s = Sim::new(8, true, false);
        s.stage(0, 5);
        s.stage(2, 3);
        s.stage(0, 7);
        assert_eq!(s.reads.len(), 8);
        s.t.begin_submission();
        s.stage(0, 7);
        assert_eq!(s.reads.len(), 16);
    }

    #[test]
    fn runs_are_cut_at_the_limit_and_at_staged_slots() {
        let mut s = Sim::new(12, false, false);
        s.stage(3, 3);
        let mut served = 0;
        let ids: Vec<u32> = (1..=12).collect();
        let f = |x: usize| ids[x];
        let mut t = std::mem::replace(&mut s.t, SeenTable::new(false));
        assert_eq!(t.next_run(0, 11, RUN, false, &f, &mut served), Some((0, 2)));
        assert_eq!(t.next_run(4, 11, RUN, false, &f, &mut served), Some((4, 7)));
        assert_eq!(t.next_run(8, 11, RUN, false, &f, &mut served), Some((8, 11)));
        assert_eq!(t.next_run(3, 3, RUN, false, &f, &mut served), None);
    }

    #[test]
    fn read_ahead_leaves_present_serves_to_next_run() {
        let mut table = SeenTable::new(true);
        let id_of = |s| s as u32 + 1;
        table.record(6, id_of(6), 1, false);
        table.begin_submission();
        let mut served = 0;
        assert_eq!(table.next_run(0, 9, RUN, true, &id_of, &mut served), Some((0, 3)));
        assert_eq!(table.read_prefix(4..10, true, &id_of), 2);
        assert_eq!(table.read_prefix(4..10, false, &id_of), 6);
        assert!(!table.staged(6));
        assert_eq!(table.next_run(4, 9, RUN, true, &id_of, &mut served), Some((4, 5)));
        assert!(table.staged(6));
        assert_eq!(served, 1);
    }

    #[test]
    fn counters_see_a_rewrite_within_the_present_and_not_one_across_presents() {
        let mut s = Sim::new(4, true, false);
        s.stage(0, 3);
        assert_eq!((s.reread, s.reread_changed), (0, 0));
        s.t.begin_submission();
        s.stage(0, 3);
        assert_eq!((s.reread, s.reread_changed), (4, 0), "four slots read again in the same present, none changed");
        s.value[1] = 7;
        s.t.begin_submission();
        s.stage(0, 3);
        assert_eq!((s.reread, s.reread_changed), (8, 1), "slot 1 changed between two submissions of one present");
        s.t.begin_present();
        s.value[2] = 9;
        s.t.begin_submission();
        s.stage(0, 3);
        assert_eq!((s.reread, s.reread_changed), (8, 1), "the first read of a new present is not a re-read");
    }

    #[test]
    fn once_per_present_serves_the_first_read_and_counts_what_it_serves() {
        let mut s = Sim::new(4, true, true);
        s.value[0] = 1;
        s.stage(0, 3);
        s.t.begin_submission();
        s.value[0] = 2;
        s.stage(0, 3);
        assert_eq!(s.reads.len(), 4, "no second read in the present");
        assert_eq!(s.served, 4);
        assert_eq!(s.pool[0], 1, "the stale value is what the pool holds");
        s.t.begin_present();
        s.t.begin_submission();
        s.stage(0, 3);
        assert_eq!(s.pool[0], 2, "the next present reads it");
        assert_eq!(s.reads.len(), 8);
    }

    #[test]
    fn what_must_be_read_again_is_read_again_whatever_the_switch_says() {
        let mut s = Sim::new(6, true, true);
        s.unreadable[1] = true;
        s.stage(0, 5);
        assert_eq!(s.reads.len(), 6);
        // Slot 1 was unreadable, slot 2 is remapped, slot 3 is written by the renderer.
        s.t.begin_submission();
        s.unreadable[1] = false;
        s.value[1] = 5;
        s.id[2] = 99;
        s.value[2] = 6;
        s.t.invalidate(3, 3);
        s.value[3] = 7;
        s.value[4] = 8;
        s.stage(0, 5);
        assert_eq!(s.reads[6..].to_vec(), vec![1, 2, 3], "unreadable, remapped and renderer-written slots are read; 0, 4 and 5 are not");
        assert_eq!((s.pool[1], s.pool[2], s.pool[3], s.pool[4]), (5, 6, 7, 0));
    }

    #[test]
    fn the_stamp_changes_with_every_change_of_the_page_and_with_a_renderer_write_only() {
        let mut s = Sim::new(2, true, false);
        s.stage(0, 1);
        let v0 = s.t.get(0).ver;
        s.t.begin_submission();
        s.stage(0, 1);
        assert_eq!(s.t.get(0).ver, v0, "an unchanged read leaves the stamp");
        s.value[0] = 3;
        s.t.begin_submission();
        s.stage(0, 1);
        assert_ne!(s.t.get(0).ver, v0);
        let v1 = s.t.get(0).ver;
        s.t.invalidate(0, 0);
        assert_ne!(s.t.get(0).ver, v1);
    }

    #[test]
    fn covered_intervals_merge_and_answer_by_containment() {
        let mut t = SeenTable::new(true);
        t.mark_covered(10, 19);
        t.mark_covered(30, 39);
        t.mark_covered(20, 29);
        assert_eq!(t.covered, vec![(10, 39)]);
        assert!(t.covered(10, 39) && t.covered(15, 15) && t.covered(39, 39));
        assert!(!t.covered(9, 10) && !t.covered(39, 40));
        t.mark_covered(0, 4);
        t.mark_covered(5, 9);
        assert_eq!(t.covered, vec![(0, 39)]);
        t.begin_submission();
        assert!(!t.covered(10, 12));
        assert!(!SeenTable::new(false).covered(0, 0));
    }

    /// The fast path changes no decision: random calls, random writes and remaps, with and without it, read the same slots in
    /// the same order and leave the same pool.
    #[test]
    fn the_covered_shortcut_makes_the_same_decisions() {
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut rnd = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for per in [false, true] {
            let n = 200;
            let mut a = Sim::new(n, true, per);
            let mut b = Sim::new(n, false, per);
            for step in 0..4000 {
                match rnd(40) {
                    0 => {
                        a.t.begin_submission();
                        b.t.begin_submission();
                    }
                    1 if step % 7 == 0 => {
                        a.t.begin_present();
                        b.t.begin_present();
                    }
                    2 => {
                        let (s, v) = (rnd(n), rnd(1000) as u64);
                        a.value[s] = v;
                        b.value[s] = v;
                    }
                    3 => {
                        let (s, v) = (rnd(n), rnd(3) as u32 + 1);
                        a.id[s] = v;
                        b.id[s] = v;
                    }
                    4 => {
                        let s = rnd(n);
                        a.t.invalidate(s, s);
                        b.t.invalidate(s, s);
                    }
                    _ => {
                        let f = rnd(n);
                        let w = if rnd(4) == 0 { 90 } else { 6 };
                        let l = (f + rnd(w)).min(n - 1);
                        a.stage(f, l);
                        b.stage(f, l);
                    }
                }
            }
            assert_eq!(a.reads, b.reads, "per_present={per}");
            assert_eq!(a.pool, b.pool);
            assert_eq!((a.reread, a.reread_changed, a.served), (b.reread, b.reread_changed, b.served));
            assert!(!a.reads.is_empty());
        }
    }

    #[test]
    fn the_switch_parses_present_per_site_and_ignores_the_rest() {
        assert_eq!(StagePer::parse(None, None).0, StagePer::submission());
        assert_eq!(StagePer::parse(Some("submission"), Some("desc_heap")).0, StagePer::submission());
        let (all, bad) = StagePer::parse(Some("present"), None);
        assert!(bad.is_empty() && Site::ALL.iter().all(|s| all.applies(*s)));
        let (some, bad) = StagePer::parse(Some("present"), Some("desc_heap, tex_refresh,nope"));
        assert_eq!(bad, vec!["site nope".to_string()]);
        assert_eq!(some.names(), vec!["desc_heap", "tex_refresh"]);
        assert!(!some.applies(Site::RootSrv));
        assert!(!StagePer::parse(Some("often"), None).0.any());
    }

    /// Cost of the no-op call: `cargo test -p tessera-render --lib --release --offline -- --ignored --nocapture bench_noop`.
    /// The old path is the pre-change code: one `HashMap` lookup per slot of the range, twice (the skip check and the run
    /// search); the new one is `covered`.
    #[test]
    #[ignore = "a benchmark: run with --release --nocapture"]
    fn bench_noop_stage_calls() {
        use std::cell::RefCell;
        use std::collections::HashMap;
        const SLOTS: usize = 3000;
        // Range sizes in slots: what desc_buffer (about 33 on average), root_srv, a view heap and a bind ask for.
        let sizes = [1usize, 2, 4, 33, 120, 608, 2783];
        let calls = 1_000_000usize;
        let mut legacy: HashMap<u32, (u32, u64)> = HashMap::new();
        for s in 0..SLOTS as u32 {
            legacy.insert(s, (5, 1));
        }
        let legacy = RefCell::new(legacy);
        let mut t = SeenTable::new(true);
        for s in 0..SLOTS {
            t.record(s, 1, 1, false);
        }
        t.mark_covered(0, SLOTS - 1);
        for &n in &sizes {
            let starts: Vec<usize> = (0..1024).map(|i| (i * 2654435761usize) % (SLOTS - n + 1)).collect();
            let epoch = 5u32;
            let t0 = std::time::Instant::now();
            let mut acc = 0usize;
            for c in 0..calls {
                let first = starts[c & 1023];
                let last = first + n - 1;
                let fresh = |s: usize| legacy.borrow().get(&(s as u32)).is_none_or(|e| e.0 != epoch);
                for s in first..=last {
                    acc += usize::from(fresh(s));
                }
                let mut s = first;
                while s <= last {
                    if !fresh(s) {
                        s += 1;
                        continue;
                    }
                    acc += 1;
                    s += 1;
                }
            }
            let old = t0.elapsed().as_nanos() as f64 / calls as f64;
            let t1 = std::time::Instant::now();
            for c in 0..calls {
                let first = starts[c & 1023];
                acc += usize::from(!t.covered(first, first + n - 1));
            }
            let new = t1.elapsed().as_nanos() as f64 / calls as f64;
            println!("noop stage call over {n:>5} staged slots: old {old:>9.1} ns, covered {new:>6.1} ns (sink {acc})");
        }
    }
}
