//! Skipping slots of the copy stage that have been quiet (`TESSERA_LIVE_COPY_SKIP=1`).
//!
//! The copy stage (`world.rs`, `World::stage`) reads every 64 KiB slot a call names, hashes it and compares the hash with
//! the last copy. In the second live run 99 % of the slots read were unchanged (`docs/research/35`). Nothing in the shim
//! sees the title's own CPU writes, and Linux write tracking is per mapping (`docs/knowledge/02-ruled-out.md`, C1), so
//! this filter does not know that a slot was not written. It predicts it: a slot whose last `quiet_min` readings were all
//! unchanged is read again only every `interval` submissions, the interval doubling with each further unchanged reading
//! up to `max_age`. A slot that changes goes back to being read at every submission.
//!
//! // shortcut: a write to a quiet slot is seen up to `max_age` submissions late. What would break: a texture or buffer
//! that the title fills and the GPU reads within `max_age` submissions after a long quiet time is drawn with the old
//! bytes for those submissions. `TESSERA_LIVE_COPY_SKIP_CHECK=1` reads everything and counts how often that happens.
//!
//! A slot is never skipped when it is unreadable, unshown, or shown with a different page id than at its last reading,
//! so remaps and fresh mappings are always read.

/// The knobs of the filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkipConfig {
    /// Skip quiet slots (the copy stage reads fewer).
    pub skip: bool,
    /// Read everything anyway and count the slots the skip would have wrongly skipped.
    pub check: bool,
    /// Consecutive unchanged readings before a slot may be skipped.
    pub quiet_min: u16,
    /// The most submissions a slot goes unread.
    pub max_age: u32,
}

impl Default for SkipConfig {
    fn default() -> Self {
        SkipConfig { skip: false, check: false, quiet_min: 3, max_age: 16 }
    }
}

impl SkipConfig {
    /// `TESSERA_LIVE_COPY_SKIP` (`1`), `TESSERA_LIVE_COPY_SKIP_CHECK` (`1`: reads everything, so it overrides the skip),
    /// `TESSERA_LIVE_COPY_SKIP_QUIET` and `TESSERA_LIVE_COPY_SKIP_MAX_AGE`. Everything is off when none is set.
    pub fn from_env() -> SkipConfig {
        let on = |k: &str| std::env::var(k).is_ok_and(|v| v.trim() == "1");
        let num = |k: &str| std::env::var(k).ok().and_then(|v| v.trim().parse::<u32>().ok());
        let mut c = SkipConfig::default();
        c.check = on("TESSERA_LIVE_COPY_SKIP_CHECK");
        c.skip = on("TESSERA_LIVE_COPY_SKIP") && !c.check;
        if let Some(q) = num("TESSERA_LIVE_COPY_SKIP_QUIET") {
            c.quiet_min = q.clamp(1, 1000) as u16;
        }
        if let Some(a) = num("TESSERA_LIVE_COPY_SKIP_MAX_AGE") {
            c.max_age = a.clamp(1, 1 << 16);
        }
        c
    }

    /// True when the filter does anything.
    pub fn active(&self) -> bool {
        self.skip || self.check
    }
}

/// What the filter has counted (slots, over the whole run).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkipStats {
    /// Slots left unread by the skip.
    pub skipped: u64,
    /// Slots read while the filter was active.
    pub read: u64,
    /// Of them, with bytes different from the last reading (or never read before).
    pub changed: u64,
    /// Check mode: slots the skip would have left unread.
    pub would_skip: u64,
    /// Check mode: of them, found changed. Each one is a stale slot the skip would have shown.
    pub wrong: u64,
}

#[derive(Clone, Copy, Default)]
struct Entry {
    /// Consecutive unchanged readings.
    quiet: u16,
    /// The submission of the last reading.
    last: u32,
    /// The page id (plus one) the slot showed at the last reading; 0 for none or unreadable.
    id: u32,
}

/// Per-slot history and the decision.
pub struct SkipFilter {
    cfg: SkipConfig,
    entries: Vec<Entry>,
    stats: SkipStats,
    /// Slot numbers of the first wrong skips, for the log.
    pub first_wrong: Vec<u32>,
}

impl SkipFilter {
    /// A filter with `cfg`.
    pub fn new(cfg: SkipConfig) -> SkipFilter {
        SkipFilter { cfg, entries: Vec::new(), stats: SkipStats::default(), first_wrong: Vec::new() }
    }

    /// The configuration.
    pub fn config(&self) -> SkipConfig {
        self.cfg
    }

    /// The counters.
    pub fn stats(&self) -> SkipStats {
        self.stats
    }

    /// Discards predictions when the title changes the shared mirror's CPU mappings.
    pub fn mappings_changed(&mut self, slots: std::ops::Range<usize>) {
        let end = slots.end.min(self.entries.len());
        if let Some(entries) = self.entries.get_mut(slots.start..end) {
            entries.fill(Entry::default());
        }
    }

    /// Submissions a slot with `quiet` unchanged readings goes unread after a reading.
    fn interval(&self, quiet: u16) -> u32 {
        let extra = u32::from(quiet.saturating_sub(self.cfg.quiet_min)) + 1;
        1u32.checked_shl(extra).unwrap_or(u32::MAX).min(self.cfg.max_age)
    }

    /// True when the slot shown with `id` (page id plus one, 0 for unshown) need not be read in submission `epoch`.
    /// Does not count anything.
    pub fn would_skip(&self, slot: usize, epoch: u32, id: u32) -> bool {
        let Some(e) = self.entries.get(slot) else { return false };
        id != 0 && e.id == id && e.quiet >= self.cfg.quiet_min && epoch.wrapping_sub(e.last) < self.interval(e.quiet)
    }

    /// The skip decision in skip mode: true (and counted) when the slot is left unread.
    pub fn skip(&mut self, slot: usize, epoch: u32, id: u32) -> bool {
        if !self.cfg.skip || !self.would_skip(slot, epoch, id) {
            return false;
        }
        self.stats.skipped += 1;
        true
    }

    /// Records a reading of the slot in submission `epoch`, shown with `id` (0: unshown). `readable` is false when no byte
    /// could be read. `changed` is false when the hash equals the last copy's. `would` is what `would_skip` said before
    /// the reading (check mode).
    pub fn read(&mut self, slot: usize, epoch: u32, id: u32, readable: bool, changed: bool, would: bool) {
        if self.entries.len() <= slot {
            self.entries.resize(slot + 1, Entry::default());
        }
        self.stats.read += 1;
        self.stats.changed += u64::from(changed);
        if would && self.cfg.check {
            self.stats.would_skip += 1;
            if changed {
                self.stats.wrong += 1;
                if self.first_wrong.len() < 8 {
                    self.first_wrong.push(slot as u32);
                }
            }
        }
        let e = &mut self.entries[slot];
        e.quiet = if changed || !readable { 0 } else { e.quiet.saturating_add(1) };
        e.last = epoch;
        e.id = if readable { id } else { 0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{TitleSource, page_hash, read_slots};
    use tessera_proto::PAGE_SIZE as PAGE;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// Title memory made of whole slots; a slot that is absent cannot be read.
    struct Fake(RefCell<HashMap<u64, Vec<u8>>>);

    impl Fake {
        fn new(slots: &[u64]) -> Fake {
            Fake(RefCell::new(slots.iter().map(|&s| (s, vec![s as u8 + 1; PAGE as usize])).collect()))
        }
        fn write(&self, slot: u64) {
            self.0.borrow_mut().get_mut(&slot).unwrap()[100] ^= 0xff;
        }
    }

    impl TitleSource for Fake {
        fn read(&self, addr: u64, out: &mut [u8]) -> usize {
            let m = self.0.borrow();
            let mut done = 0;
            while done < out.len() {
                let at = addr + done as u64;
                let Some(p) = m.get(&(at / PAGE)) else { break };
                let off = (at % PAGE) as usize;
                let n = (p.len() - off).min(out.len() - done);
                out[done..done + n].copy_from_slice(&p[off..off + n]);
                done += n;
            }
            done
        }
    }

    /// The copy stage's loop over slot numbers, without the pool: one submission names each slot of `slots`.
    struct Sim {
        f: SkipFilter,
        hashes: HashMap<u64, u64>,
        /// Slots whose bytes were read from the source.
        reads: u64,
    }

    impl Sim {
        fn new(cfg: SkipConfig) -> Sim {
            Sim { f: SkipFilter::new(cfg), hashes: HashMap::new(), reads: 0 }
        }
        fn submit(&mut self, src: &Fake, epoch: u32, slots: &[u64]) {
            for &s in slots {
                let id = s as u32 + 1;
                if self.f.skip(s as usize, epoch, id) {
                    continue;
                }
                let would = self.f.would_skip(s as usize, epoch, id);
                let mut buf = vec![0u8; PAGE as usize];
                let how = read_slots(src, s * PAGE, &mut buf);
                self.reads += 1;
                let readable = how[0] != crate::world::Readable::No;
                let (h, _) = page_hash(&buf);
                let prev = self.hashes.insert(s, if readable { h } else { 0 }).unwrap_or(0);
                self.f.read(s as usize, epoch, id, readable, prev != h, would);
            }
        }
    }

    fn cfg(skip: bool, check: bool) -> SkipConfig {
        SkipConfig { skip, check, quiet_min: 2, max_age: 8 }
    }

    #[test]
    fn a_quiet_slot_is_read_less_and_never_later_than_max_age() {
        let src = Fake::new(&[1, 2]);
        let mut sim = Sim::new(cfg(true, false));
        let mut last_read = 0;
        for epoch in 1..=200u32 {
            let before = sim.reads;
            sim.submit(&src, epoch, &[1]);
            if sim.reads > before {
                assert!(epoch - last_read <= 8, "read after {} submissions", epoch - last_read);
                last_read = epoch;
            }
        }
        assert!(sim.reads < 60, "a quiet slot was read {} times in 200 submissions", sim.reads);
        assert_eq!(sim.f.stats().skipped + sim.reads, 200);
    }

    #[test]
    fn a_written_slot_is_seen_within_max_age_and_then_read_every_time() {
        let src = Fake::new(&[1]);
        let mut sim = Sim::new(cfg(true, false));
        for epoch in 1..=60u32 {
            sim.submit(&src, epoch, &[1]);
        }
        src.write(1);
        let mut late = None;
        for epoch in 61..=100u32 {
            let before = sim.f.stats().changed;
            sim.submit(&src, epoch, &[1]);
            if sim.f.stats().changed > before {
                late = Some(epoch - 60);
                break;
            }
        }
        assert!(late.expect("the write is found") <= 8);
        let reads = sim.reads;
        sim.submit(&src, 101, &[1]);
        assert_eq!(sim.reads, reads + 1, "after a change the slot is read at the next submission");
    }

    #[test]
    fn check_mode_reads_everything_and_reports_the_stale_slot() {
        let src = Fake::new(&[1, 2, 3]);
        let mut sim = Sim::new(cfg(false, true));
        for epoch in 1..=40u32 {
            sim.submit(&src, epoch, &[1, 2, 3]);
        }
        assert_eq!(sim.reads, 120, "check mode reads every named slot");
        let s = sim.f.stats();
        assert!(s.would_skip > 0 && s.wrong == 0, "{s:?}");
        src.write(2);
        for epoch in 41..=60u32 {
            sim.submit(&src, epoch, &[1, 2, 3]);
        }
        let s = sim.f.stats();
        assert_eq!(s.wrong, 1, "{s:?}");
        assert_eq!(sim.f.first_wrong, vec![2]);
        assert_eq!(s.skipped, 0);
    }

    #[test]
    fn an_unreadable_slot_a_remapped_slot_and_an_unshown_slot_are_never_skipped() {
        let src = Fake::new(&[1]);
        let mut sim = Sim::new(cfg(true, false));
        for epoch in 1..=30u32 {
            sim.submit(&src, epoch, &[1]);
            sim.submit(&src, epoch, &[9]);
        }
        // Slot 9 is not in the source: every submission reads it.
        assert!(sim.f.entries[9].id == 0 && !sim.f.would_skip(9, 31, 10));
        // Quiet slot 1 shown with another id, or unshown: not skipped.
        assert!(sim.f.would_skip(1, 31, 2));
        assert!(!sim.f.would_skip(1, 31, 3));
        assert!(!sim.f.would_skip(1, 31, 0));
    }

    #[test]
    fn off_by_default() {
        assert!(!SkipConfig::default().active());
        let mut f = SkipFilter::new(SkipConfig::default());
        f.read(0, 1, 1, true, false, false);
        assert!(!f.skip(0, 2, 1));
    }
}
